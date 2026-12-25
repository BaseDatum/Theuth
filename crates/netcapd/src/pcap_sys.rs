//! Dynamic runtime `libpcap` / `Npcap` loader inside `theuth-netcapd`
//! (design 251 Part C D2-1, lane `L3-netcapd-helper`).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
#[cfg(any(unix, windows))]
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ptr;
use std::sync::{Arc, RwLock};

use netcap_proto::Iface;

const PCAP_ERRBUF_SIZE: usize = 256;
const PCAP_NETMASK_UNKNOWN: u32 = 0xffff_ffff;
const PCAP_IF_LOOPBACK: u32 = 0x0000_0001;
const PCAP_IF_UP: u32 = 0x0000_0002;
const PCAP_IF_RUNNING: u32 = 0x0000_0004;
const PCAP_ERROR_BREAK: c_int = -2;
const READ_TIMEOUT_MS: c_int = 200;

/// One packet read from a dynamic libpcap handle.
#[derive(Debug, Clone)]
pub struct RawPacket {
    /// Capture timestamp, unix nanoseconds.
    pub ts_ns: u64,
    /// On-wire length.
    pub orig_len: u32,
    /// Captured bytes.
    pub data: Vec<u8>,
}

/// Capture drop counters from `pcap_stats`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PcapStats {
    /// Packets received.
    pub recv: u64,
    /// Packets dropped by kernel.
    pub drop: u64,
    /// Packets dropped by interface.
    pub ifdrop: u64,
}

#[repr(C)]
struct PcapT {
    _private: [u8; 0],
}

#[cfg(unix)]
type Timeval = libc::timeval;

#[cfg(windows)]
#[repr(C)]
struct Timeval {
    tv_sec: i32,
    tv_usec: i32,
}

#[cfg(not(any(unix, windows)))]
#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i64,
}

#[repr(C)]
struct PcapPkthdr {
    ts: Timeval,
    caplen: u32,
    len: u32,
}

// `struct pcap_pkthdr` ABI: 64-bit Unix `timeval` is 16 bytes (macOS pads its i32 `tv_usec`), Npcap's is two i32s.
#[cfg(all(unix, target_pointer_width = "64"))]
const _: () = assert!(
    std::mem::size_of::<PcapPkthdr>() == 24 && std::mem::offset_of!(PcapPkthdr, caplen) == 16
);
#[cfg(windows)]
const _: () = assert!(
    std::mem::size_of::<PcapPkthdr>() == 16 && std::mem::offset_of!(PcapPkthdr, caplen) == 8
);

#[repr(C)]
struct BpfProgram {
    bf_len: u32,
    bf_insns: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct PcapStat {
    ps_recv: u32,
    ps_drop: u32,
    ps_ifdrop: u32,
    #[cfg(windows)]
    ps_capt: u32,
}

#[repr(C)]
struct PcapAddr {
    next: *mut PcapAddr,
    addr: *const c_void,
    netmask: *const c_void,
    broadaddr: *const c_void,
    dstaddr: *const c_void,
}

#[repr(C)]
struct PcapIf {
    next: *mut PcapIf,
    name: *const c_char,
    description: *const c_char,
    addresses: *mut PcapAddr,
    flags: u32,
}

type PcapCreateFn = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut PcapT;
type PcapSetIntFn = unsafe extern "C" fn(*mut PcapT, c_int) -> c_int;
type PcapActivateFn = unsafe extern "C" fn(*mut PcapT) -> c_int;
type PcapCompileFn =
    unsafe extern "C" fn(*mut PcapT, *mut BpfProgram, *const c_char, c_int, u32) -> c_int;
type PcapSetFilterFn = unsafe extern "C" fn(*mut PcapT, *mut BpfProgram) -> c_int;
type PcapFreeCodeFn = unsafe extern "C" fn(*mut BpfProgram);
type PcapNextExFn =
    unsafe extern "C" fn(*mut PcapT, *mut *const PcapPkthdr, *mut *const u8) -> c_int;
type PcapDatalinkFn = unsafe extern "C" fn(*mut PcapT) -> c_int;
type PcapStatsFn = unsafe extern "C" fn(*mut PcapT, *mut PcapStat) -> c_int;
type PcapBreakloopFn = unsafe extern "C" fn(*mut PcapT);
type PcapCloseFn = unsafe extern "C" fn(*mut PcapT);
type PcapGeterrFn = unsafe extern "C" fn(*mut PcapT) -> *const c_char;
type PcapFindAllDevsFn = unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int;
type PcapFreeAllDevsFn = unsafe extern "C" fn(*mut PcapIf);

struct DynLib(*mut c_void);

// SAFETY: OS dynamic library handles are process-wide handles safe to share across threads.
unsafe impl Send for DynLib {}
// SAFETY: OS dynamic library handles are process-wide handles safe to share across threads.
unsafe impl Sync for DynLib {}

impl Drop for DynLib {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        #[cfg(unix)]
        // SAFETY: `self.0` was returned by `dlopen`.
        unsafe {
            libc::dlclose(self.0);
        }
        #[cfg(windows)]
        // SAFETY: `self.0` was returned by `LoadLibraryW`.
        unsafe {
            windows_sys::Win32::Foundation::FreeLibrary(self.0);
        }
    }
}

struct PcapVtable {
    _lib: DynLib,
    pcap_create: PcapCreateFn,
    pcap_set_snaplen: PcapSetIntFn,
    pcap_set_promisc: PcapSetIntFn,
    pcap_set_timeout: PcapSetIntFn,
    pcap_set_immediate_mode: Option<PcapSetIntFn>,
    pcap_activate: PcapActivateFn,
    pcap_compile: PcapCompileFn,
    pcap_setfilter: PcapSetFilterFn,
    pcap_freecode: PcapFreeCodeFn,
    pcap_next_ex: PcapNextExFn,
    pcap_datalink: PcapDatalinkFn,
    pcap_stats: PcapStatsFn,
    pcap_breakloop: PcapBreakloopFn,
    pcap_close: PcapCloseFn,
    pcap_geterr: PcapGeterrFn,
    pcap_findalldevs: PcapFindAllDevsFn,
    pcap_freealldevs: PcapFreeAllDevsFn,
}

impl PcapVtable {
    unsafe fn err_string(&self, p: *mut PcapT) -> String {
        // SAFETY: caller guarantees `p` is a live `pcap_t`.
        let ptr = unsafe { (self.pcap_geterr)(p) };
        if ptr.is_null() {
            "unknown libpcap error".into()
        } else {
            // SAFETY: `pcap_geterr` returns a NUL-terminated string owned by `p`.
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }
}

#[derive(Clone, Copy)]
struct RawPcap(*mut PcapT);

// SAFETY: `pcap_t` is accessed exclusively via `PcapHandle` (`next_packet` / `stats` / `drop`) and
// concurrent `pcap_breakloop` which libpcap explicitly documents as thread-safe; `RwLock` prevents
// `pcap_close` from racing with any in-flight call.
unsafe impl Send for RawPcap {}
// SAFETY: see above.
unsafe impl Sync for RawPcap {}

/// Handle to dynamically loaded system `libpcap` / `Npcap`.
#[derive(Clone)]
pub struct PcapLib {
    vt: Arc<PcapVtable>,
}

/// Thread-safe handle allowing another thread to call [`PcapHandle::breakloop`] safely.
#[derive(Clone)]
pub struct PcapBreaker {
    vt: Arc<PcapVtable>,
    raw: Arc<RwLock<Option<RawPcap>>>,
}

impl PcapBreaker {
    /// Break an in-flight `next_packet` / capture loop safely.
    pub fn breakloop(&self) {
        let guard = self
            .raw
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(RawPcap(ptr)) = *guard {
            // SAFETY: `ptr` is open for the duration of the read lock and `pcap_breakloop` is thread-safe.
            unsafe {
                (self.vt.pcap_breakloop)(ptr);
            }
        }
    }
}

/// Active live capture handle.
pub struct PcapHandle {
    vt: Arc<PcapVtable>,
    raw: Arc<RwLock<Option<RawPcap>>>,
}

impl Drop for PcapHandle {
    fn drop(&mut self) {
        let mut guard = self
            .raw
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(RawPcap(ptr)) = guard.take() {
            // SAFETY: exclusive write lock guarantees no concurrent `breakloop` or read is in progress.
            unsafe {
                (self.vt.pcap_close)(ptr);
            }
        }
    }
}

fn c_errbuf_to_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(unix)]
fn open_dynlib() -> Result<DynLib, String> {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &[
        "/usr/lib/libpcap.A.dylib",
        "libpcap.A.dylib",
        "libpcap.dylib",
    ];
    #[cfg(target_os = "linux")]
    const CANDIDATES: &[&str] = &["libpcap.so.1", "libpcap.so.0.8", "libpcap.so"];
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    const CANDIDATES: &[&str] = &["libpcap.so.1", "libpcap.so"];

    let mut last_err = String::new();
    for path in CANDIDATES {
        let Ok(cpath) = CString::new(*path) else {
            continue;
        };
        // SAFETY: `cpath` is a valid NUL-terminated path.
        let handle = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            return Ok(DynLib(handle));
        }
        // SAFETY: `dlerror` returns a NUL-terminated static or thread-local message or null.
        let err_ptr = unsafe { libc::dlerror() };
        if !err_ptr.is_null() {
            last_err = unsafe { CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned();
        }
    }
    Err(format!("failed to load libpcap dynamically: {last_err}"))
}

#[cfg(windows)]
fn open_dynlib() -> Result<DynLib, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let npcap_path = format!(r"{sys_root}\System32\Npcap\wpcap.dll");
    let candidates = [npcap_path.as_str(), "wpcap.dll"];

    for cand in candidates {
        let wide: Vec<u16> = OsStr::new(cand)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if !handle.is_null() {
            return Ok(DynLib(handle));
        }
    }
    Err(format!(
        "failed to load Npcap wpcap.dll: {}",
        std::io::Error::last_os_error()
    ))
}

#[cfg(not(any(unix, windows)))]
fn open_dynlib() -> Result<DynLib, String> {
    Err("dynamic libpcap loading is not supported on this OS".into())
}

#[cfg(unix)]
unsafe fn load_raw_sym(lib: &DynLib, name: &str) -> Option<*const c_void> {
    let cname = CString::new(name).ok()?;
    // SAFETY: `lib.0` is an open `dlopen` handle and `cname` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(lib.0, cname.as_ptr()) };
    (!ptr.is_null()).then_some(ptr.cast_const())
}

#[cfg(windows)]
unsafe fn load_raw_sym(lib: &DynLib, name: &str) -> Option<*const c_void> {
    let cname = CString::new(name).ok()?;
    // SAFETY: `lib.0` is an open `HMODULE` and `cname` is NUL-terminated.
    let sym = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetProcAddress(lib.0, cname.as_ptr().cast())
    };
    sym.map(|f| f as *const c_void)
}

#[cfg(not(any(unix, windows)))]
unsafe fn load_raw_sym(_lib: &DynLib, _name: &str) -> Option<*const c_void> {
    None
}

unsafe fn req_sym<T: Copy>(lib: &DynLib, name: &str) -> Result<T, String> {
    let Some(ptr) = (unsafe { load_raw_sym(lib, name) }) else {
        return Err(format!("libpcap missing required symbol {name}"));
    };
    // SAFETY: caller specifies the exact C ABI function pointer type for `name`.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

unsafe fn opt_sym<T: Copy>(lib: &DynLib, name: &str) -> Option<T> {
    let ptr = unsafe { load_raw_sym(lib, name) }?;
    // SAFETY: caller specifies the exact C ABI function pointer type for `name`.
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

#[cfg(unix)]
unsafe fn sockaddr_to_string(sa: *const c_void) -> Option<String> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` points to a valid `libc::sockaddr` owned by `pcap_findalldevs`.
    let family = unsafe { (*(sa.cast::<libc::sockaddr>())).sa_family as c_int };
    match family {
        libc::AF_INET => {
            // SAFETY: `sa_family == AF_INET` implies `sockaddr_in`.
            let sin = unsafe { &*(sa.cast::<libc::sockaddr_in>()) };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            Some(ip.to_string())
        }
        libc::AF_INET6 => {
            // SAFETY: `sa_family == AF_INET6` implies `sockaddr_in6`.
            let sin6 = unsafe { &*(sa.cast::<libc::sockaddr_in6>()) };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            Some(ip.to_string())
        }
        _ => None,
    }
}

#[cfg(windows)]
unsafe fn sockaddr_to_string(sa: *const c_void) -> Option<String> {
    if sa.is_null() {
        return None;
    }
    #[repr(C)]
    struct WinSockaddr {
        sa_family: u16,
    }
    #[repr(C)]
    struct WinSockaddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
    }
    #[repr(C)]
    struct WinSockaddrIn6 {
        sin6_family: u16,
        sin6_port: u16,
        sin6_flowinfo: u32,
        sin6_addr: [u8; 16],
    }

    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 23;

    // SAFETY: `sa` points to a valid Windows `SOCKADDR` owned by `pcap_findalldevs`.
    let family = unsafe { (*(sa.cast::<WinSockaddr>())).sa_family };
    match family {
        AF_INET => {
            // SAFETY: `AF_INET` implies `SOCKADDR_IN`.
            let sin = unsafe { &*(sa.cast::<WinSockaddrIn>()) };
            Some(Ipv4Addr::from(sin.sin_addr).to_string())
        }
        AF_INET6 => {
            // SAFETY: `AF_INET6` implies `SOCKADDR_IN6`.
            let sin6 = unsafe { &*(sa.cast::<WinSockaddrIn6>()) };
            Some(Ipv6Addr::from(sin6.sin6_addr).to_string())
        }
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
unsafe fn sockaddr_to_string(_sa: *const c_void) -> Option<String> {
    None
}

impl PcapLib {
    /// Load OS `libpcap` dynamically (`libpcap.A.dylib` on macOS, `libpcap.so.1`/`.0.8`/`.so` on Linux,
    /// `Npcap\wpcap.dll` on Windows).
    pub fn load() -> Result<Self, String> {
        let lib = open_dynlib()?;
        // SAFETY: loading standard C ABI `libpcap` symbols from the opened library.
        let vt = unsafe {
            PcapVtable {
                pcap_create: req_sym(&lib, "pcap_create")?,
                pcap_set_snaplen: req_sym(&lib, "pcap_set_snaplen")?,
                pcap_set_promisc: req_sym(&lib, "pcap_set_promisc")?,
                pcap_set_timeout: req_sym(&lib, "pcap_set_timeout")?,
                pcap_set_immediate_mode: opt_sym(&lib, "pcap_set_immediate_mode"),
                pcap_activate: req_sym(&lib, "pcap_activate")?,
                pcap_compile: req_sym(&lib, "pcap_compile")?,
                pcap_setfilter: req_sym(&lib, "pcap_setfilter")?,
                pcap_freecode: req_sym(&lib, "pcap_freecode")?,
                pcap_next_ex: req_sym(&lib, "pcap_next_ex")?,
                pcap_datalink: req_sym(&lib, "pcap_datalink")?,
                pcap_stats: req_sym(&lib, "pcap_stats")?,
                pcap_breakloop: req_sym(&lib, "pcap_breakloop")?,
                pcap_close: req_sym(&lib, "pcap_close")?,
                pcap_geterr: req_sym(&lib, "pcap_geterr")?,
                pcap_findalldevs: req_sym(&lib, "pcap_findalldevs")?,
                pcap_freealldevs: req_sym(&lib, "pcap_freealldevs")?,
                _lib: lib,
            }
        };
        Ok(Self { vt: Arc::new(vt) })
    }

    /// Enumerate capture interfaces via `pcap_findalldevs`.
    pub fn list_ifaces(&self) -> Result<Vec<Iface>, String> {
        let mut alldevs: *mut PcapIf = ptr::null_mut();
        let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
        // SAFETY: valid out-pointer and `PCAP_ERRBUF_SIZE` buffer.
        let rc = unsafe { (self.vt.pcap_findalldevs)(&mut alldevs, errbuf.as_mut_ptr()) };
        if rc != 0 {
            return Err(format!(
                "pcap_findalldevs failed: {}",
                c_errbuf_to_string(&errbuf)
            ));
        }

        let mut out = Vec::new();
        let mut cur = alldevs;
        // SAFETY: walking the linked list allocated by `pcap_findalldevs` before freeing it below.
        unsafe {
            while !cur.is_null() {
                let dev = &*cur;
                if !dev.name.is_null() {
                    let name = CStr::from_ptr(dev.name).to_string_lossy().into_owned();
                    let description = if dev.description.is_null() {
                        None
                    } else {
                        let d = CStr::from_ptr(dev.description)
                            .to_string_lossy()
                            .into_owned();
                        (!d.is_empty()).then_some(d)
                    };
                    let mut addrs = Vec::new();
                    let mut a = dev.addresses;
                    while !a.is_null() {
                        if let Some(ip) = sockaddr_to_string((*a).addr) {
                            addrs.push(ip);
                        }
                        a = (*a).next;
                    }
                    let is_loopback =
                        (dev.flags & PCAP_IF_LOOPBACK) != 0 || name == "lo" || name == "lo0";
                    let linktype = if is_loopback { 0 } else { 1 };
                    let up = (dev.flags & (PCAP_IF_UP | PCAP_IF_RUNNING)) != 0;
                    out.push(Iface {
                        name,
                        description,
                        linktype,
                        addrs,
                        up,
                    });
                }
                cur = dev.next;
            }
            if !alldevs.is_null() {
                (self.vt.pcap_freealldevs)(alldevs);
            }
        }
        Ok(out)
    }

    /// Open a live capture handle (`iface` may be `"pktap,en0"` or `"pktap,all"` on macOS).
    pub fn open_live(
        &self,
        iface: &str,
        snaplen: u32,
        bpf: Option<&str>,
    ) -> Result<PcapHandle, String> {
        let c_iface =
            CString::new(iface).map_err(|_| format!("invalid interface name {iface:?}"))?;
        let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
        // SAFETY: `c_iface` is NUL-terminated and `errbuf` has `PCAP_ERRBUF_SIZE` bytes.
        let p = unsafe { (self.vt.pcap_create)(c_iface.as_ptr(), errbuf.as_mut_ptr()) };
        if p.is_null() {
            return Err(format!(
                "pcap_create({iface}) failed: {}",
                c_errbuf_to_string(&errbuf)
            ));
        }

        let snap = if snaplen == 0 {
            65535
        } else {
            snaplen.min(i32::MAX as u32) as c_int
        };

        // SAFETY: `p` is an unactivated `pcap_t` returned by `pcap_create`.
        unsafe {
            let _ = (self.vt.pcap_set_snaplen)(p, snap);
            let _ = (self.vt.pcap_set_promisc)(p, 0);
            let _ = (self.vt.pcap_set_timeout)(p, READ_TIMEOUT_MS);
            if let Some(set_imm) = self.vt.pcap_set_immediate_mode {
                let _ = set_imm(p, 1);
            }
            let act = (self.vt.pcap_activate)(p);
            if act < 0 {
                let err = self.vt.err_string(p);
                (self.vt.pcap_close)(p);
                return Err(format!("pcap_activate({iface}) failed ({act}): {err}"));
            }
        }

        if let Some(expr) = bpf.map(str::trim).filter(|s| !s.is_empty()) {
            let c_expr = CString::new(expr).map_err(|_| {
                // SAFETY: closing handle before returning error.
                unsafe {
                    (self.vt.pcap_close)(p);
                }
                format!("invalid BPF filter {expr:?}")
            })?;
            let mut prog = BpfProgram {
                bf_len: 0,
                bf_insns: ptr::null_mut(),
            };
            // SAFETY: `p` is an activated `pcap_t` and `c_expr` is NUL-terminated.
            let compiled = unsafe {
                (self.vt.pcap_compile)(p, &mut prog, c_expr.as_ptr(), 1, PCAP_NETMASK_UNKNOWN)
            };
            if compiled != 0 {
                // SAFETY: reading error and closing live `pcap_t`.
                let err = unsafe {
                    let s = self.vt.err_string(p);
                    (self.vt.pcap_close)(p);
                    s
                };
                return Err(format!("pcap_compile({expr:?}) failed: {err}"));
            }
            // SAFETY: `prog` was compiled by `pcap_compile`.
            let applied = unsafe { (self.vt.pcap_setfilter)(p, &mut prog) };
            // SAFETY: freeing compiled BPF bytecode.
            unsafe {
                (self.vt.pcap_freecode)(&mut prog);
            }
            if applied != 0 {
                // SAFETY: reading error and closing live `pcap_t`.
                let err = unsafe {
                    let s = self.vt.err_string(p);
                    (self.vt.pcap_close)(p);
                    s
                };
                return Err(format!("pcap_setfilter({expr:?}) failed: {err}"));
            }
        }

        Ok(PcapHandle {
            vt: Arc::clone(&self.vt),
            raw: Arc::new(RwLock::new(Some(RawPcap(p)))),
        })
    }
}

impl PcapHandle {
    /// Obtain a thread-safe breaker to interrupt [`Self::next_packet`] from another thread.
    pub fn breaker(&self) -> PcapBreaker {
        PcapBreaker {
            vt: Arc::clone(&self.vt),
            raw: Arc::clone(&self.raw),
        }
    }

    /// Data link type (`pcap_datalink`, e.g. `258` for `DLT_PKTAP`).
    pub fn datalink(&self) -> u16 {
        let guard = self
            .raw
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(RawPcap(p)) = *guard else {
            return 0;
        };
        // SAFETY: `p` is an activated `pcap_t`.
        let dlt = unsafe { (self.vt.pcap_datalink)(p) };
        u16::try_from(dlt).unwrap_or(0)
    }

    /// Read next packet: `Ok(Some(pkt))`, `Ok(None)` on timeout, `Err` on EOF/break/error.
    pub fn next_packet(&mut self) -> Result<Option<RawPacket>, String> {
        let guard = self
            .raw
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(RawPcap(p)) = *guard else {
            return Err("capture handle closed".into());
        };
        let mut hdr_ptr: *const PcapPkthdr = ptr::null();
        let mut data_ptr: *const u8 = ptr::null();
        // SAFETY: `p` is activated and out-pointers are valid.
        let rc = unsafe { (self.vt.pcap_next_ex)(p, &mut hdr_ptr, &mut data_ptr) };
        match rc {
            1 => {
                if hdr_ptr.is_null() || data_ptr.is_null() {
                    return Ok(None);
                }
                // SAFETY: `pcap_next_ex == 1` guarantees valid `hdr_ptr` and `caplen` bytes at `data_ptr`.
                let (ts_ns, orig_len, data) = unsafe {
                    let hdr = &*hdr_ptr;
                    let sec = u64::try_from(hdr.ts.tv_sec).unwrap_or(0);
                    let usec = u64::try_from(hdr.ts.tv_usec).unwrap_or(0);
                    let ts_ns = sec
                        .saturating_mul(1_000_000_000)
                        .saturating_add(usec.saturating_mul(1_000));
                    let caplen = hdr.caplen as usize;
                    let bytes = std::slice::from_raw_parts(data_ptr, caplen).to_vec();
                    (ts_ns, hdr.len, bytes)
                };
                Ok(Some(RawPacket {
                    ts_ns,
                    orig_len,
                    data,
                }))
            }
            0 => Ok(None),
            PCAP_ERROR_BREAK => Err("capture stopped".into()),
            _ => {
                // SAFETY: `p` is open.
                let err = unsafe { self.vt.err_string(p) };
                Err(format!("pcap_next_ex failed ({rc}): {err}"))
            }
        }
    }

    /// Kernel/driver drop counters.
    pub fn stats(&self) -> PcapStats {
        let guard = self
            .raw
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(RawPcap(p)) = *guard else {
            return PcapStats::default();
        };
        let mut st = PcapStat::default();
        // SAFETY: `p` is activated and `st` is writable.
        let rc = unsafe { (self.vt.pcap_stats)(p, &mut st) };
        if rc != 0 {
            return PcapStats::default();
        }
        PcapStats {
            recv: u64::from(st.ps_recv),
            drop: u64::from(st.ps_drop),
            ifdrop: u64::from(st.ps_ifdrop),
        }
    }

    /// Break the capture loop (`pcap_breakloop`).
    pub fn breakloop(&self) {
        let guard = self
            .raw
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(RawPcap(p)) = *guard {
            // SAFETY: `p` is open and `pcap_breakloop` is thread-safe.
            unsafe {
                (self.vt.pcap_breakloop)(p);
            }
        }
    }
}
