//! Dynamic runtime loader for system `libpcap` / `Npcap` (`wpcap.dll`) with zero link-time dependency
//! (design 251 Part C D2-1, lane `L2-capture-tools`).

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
use std::ffi::{CStr, CString, c_char, c_int, c_void};
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
use std::ptr;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
use std::sync::{Arc, Mutex};

use netcap_proto::Iface;

/// One packet read from a dynamic libpcap handle.
#[derive(Debug, Clone)]
pub struct RawPacket {
    /// Capture timestamp, unix nanoseconds.
    pub ts_ns: u64,
    /// On-wire length.
    pub orig_len: u32,
    /// Captured bytes (`<= snaplen`).
    pub data: Vec<u8>,
}

/// Capture statistics from `pcap_stats`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PcapStats {
    /// Packets received by filter.
    pub recv: u64,
    /// Packets dropped by kernel.
    pub drop: u64,
    /// Packets dropped by interface/driver.
    pub ifdrop: u64,
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
const PCAP_ERRBUF_SIZE: usize = 256;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
const PCAP_IF_UP: u32 = 0x0000_0002;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
const PCAP_IF_RUNNING: u32 = 0x0000_0004;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
const PCAP_NETMASK_UNKNOWN: u32 = 0xffff_ffff;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
const PCAP_ERROR_BREAK: c_int = -2;

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[repr(C)]
struct PcapT {
    _private: [u8; 0],
}

#[cfg(all(unix, not(target_os = "ios")))]
#[repr(C)]
struct Timeval {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct Timeval {
    tv_sec: i32,
    tv_usec: i32,
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[repr(C)]
struct PcapPkthdr {
    ts: Timeval,
    caplen: u32,
    len: u32,
}

// `struct pcap_pkthdr` ABI: 64-bit Unix `timeval` is 16 bytes (macOS pads its i32 `tv_usec`), Npcap's is two i32s.
#[cfg(all(unix, not(target_os = "ios"), target_pointer_width = "64"))]
const _: () = assert!(
    std::mem::size_of::<PcapPkthdr>() == 24 && std::mem::offset_of!(PcapPkthdr, caplen) == 16
);
#[cfg(target_os = "windows")]
const _: () = assert!(
    std::mem::size_of::<PcapPkthdr>() == 16 && std::mem::offset_of!(PcapPkthdr, caplen) == 8
);

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[repr(C)]
struct BpfProgram {
    bf_len: u32,
    bf_insns: *mut c_void,
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[repr(C)]
struct PcapStat {
    ps_recv: u32,
    ps_drop: u32,
    ps_ifdrop: u32,
    #[cfg(target_os = "windows")]
    _bs_capt: u32,
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[repr(C)]
struct PcapAddr {
    next: *mut PcapAddr,
    addr: *mut c_void,
    netmask: *mut c_void,
    broadaddr: *mut c_void,
    dstaddr: *mut c_void,
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[repr(C)]
struct PcapIf {
    next: *mut PcapIf,
    name: *mut c_char,
    description: *mut c_char,
    addresses: *mut PcapAddr,
    flags: u32,
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnFindAllDevs = unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnFreeAllDevs = unsafe extern "C" fn(*mut PcapIf);
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnCreate = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut PcapT;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnSetInt = unsafe extern "C" fn(*mut PcapT, c_int) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnActivate = unsafe extern "C" fn(*mut PcapT) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnCompile =
    unsafe extern "C" fn(*mut PcapT, *mut BpfProgram, *const c_char, c_int, u32) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnSetFilter = unsafe extern "C" fn(*mut PcapT, *mut BpfProgram) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnFreeCode = unsafe extern "C" fn(*mut BpfProgram);
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnDatalink = unsafe extern "C" fn(*mut PcapT) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnNextEx = unsafe extern "C" fn(*mut PcapT, *mut *mut PcapPkthdr, *mut *const u8) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnStats = unsafe extern "C" fn(*mut PcapT, *mut PcapStat) -> c_int;
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnBreakLoop = unsafe extern "C" fn(*mut PcapT);
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnClose = unsafe extern "C" fn(*mut PcapT);
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
type FnGetErr = unsafe extern "C" fn(*mut PcapT) -> *const c_char;

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
struct PcapFns {
    pcap_findalldevs: FnFindAllDevs,
    pcap_freealldevs: FnFreeAllDevs,
    pcap_create: FnCreate,
    pcap_set_snaplen: FnSetInt,
    pcap_set_promisc: FnSetInt,
    pcap_set_timeout: FnSetInt,
    pcap_set_buffer_size: FnSetInt,
    pcap_set_immediate_mode: Option<FnSetInt>,
    pcap_activate: FnActivate,
    pcap_compile: FnCompile,
    pcap_setfilter: FnSetFilter,
    pcap_freecode: FnFreeCode,
    pcap_datalink: FnDatalink,
    pcap_next_ex: FnNextEx,
    pcap_stats: FnStats,
    pcap_breakloop: FnBreakLoop,
    pcap_close: FnClose,
    pcap_geterr: FnGetErr,
}

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::FreeLibrary;
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
struct LibHandle {
    handle: *mut c_void,
    fns: PcapFns,
}

// SAFETY: The dynamic library handle and resolved C function pointers are process-global and safe
// to share across threads for as long as the `Arc<LibHandle>` remains alive.
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe impl Send for LibHandle {}
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe impl Sync for LibHandle {}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
impl Drop for LibHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            #[cfg(all(unix, not(target_os = "ios")))]
            // SAFETY: `self.handle` was returned by `dlopen` and is closed once on final drop.
            unsafe {
                libc::dlclose(self.handle);
            }
            #[cfg(target_os = "windows")]
            // SAFETY: `self.handle` was returned by `LoadLibraryW` and is freed once on final drop.
            unsafe {
                FreeLibrary(self.handle);
            }
        }
    }
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[derive(Clone, Copy)]
struct RawPcapPtr(*mut PcapT);

// SAFETY: Access to `RawPcapPtr` is synchronized via the `Mutex<Option<RawPcapPtr>>` inside
// `PcapBreaker` and cleared before `pcap_close` runs.
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe impl Send for RawPcapPtr {}

/// Thread-safe handle allowing another thread to invoke `pcap_breakloop` without racing `pcap_close`.
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
#[derive(Clone)]
pub(crate) struct PcapBreaker {
    lib: Arc<LibHandle>,
    ptr: Arc<Mutex<Option<RawPcapPtr>>>,
}

#[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
#[derive(Clone)]
pub(crate) struct PcapBreaker;

impl PcapBreaker {
    /// Wake any thread blocked inside `pcap_next_ex` if the handle is still open.
    pub(crate) fn breakloop(&self) {
        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            let guard = self.ptr.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(raw) = *guard {
                // SAFETY: `raw.0` is valid while held under the breaker mutex (cleared prior to `pcap_close`),
                // and `pcap_breakloop` is safe to invoke from another thread.
                unsafe {
                    (self.lib.fns.pcap_breakloop)(raw.0);
                }
            }
        }
    }
}

/// Handle to a dynamically loaded `libpcap` / `wpcap.dll` library.
pub struct PcapLib {
    #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
    lib: Arc<LibHandle>,
    #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
    _private: (),
}

/// Active capture session opened through [`PcapLib`].
pub struct PcapHandle {
    #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
    lib: Arc<LibHandle>,
    #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
    handle: *mut PcapT,
    #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
    breaker_ptr: Arc<Mutex<Option<RawPcapPtr>>>,
    #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
    _private: (),
}

// SAFETY: `PcapHandle` uniquely owns its `pcap_t` handle; mutable packet reading requires `&mut self`,
// and `PcapBreaker` synchronizes cross-thread `pcap_breakloop` against `Drop::drop`.
#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe impl Send for PcapHandle {}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
impl Drop for PcapHandle {
    fn drop(&mut self) {
        {
            let mut guard = self.breaker_ptr.lock().unwrap_or_else(|p| p.into_inner());
            *guard = None;
        }
        if !self.handle.is_null() {
            // SAFETY: No concurrent `pcap_breakloop` can occur now that `breaker_ptr` is `None`;
            // `self.handle` is closed exactly once here.
            unsafe {
                (self.lib.fns.pcap_close)(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
fn open_library() -> Result<*mut c_void, String> {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &["/usr/lib/libpcap.A.dylib", "libpcap.dylib"];
    #[cfg(not(target_os = "macos"))]
    const CANDIDATES: &[&str] = &["libpcap.so.1", "libpcap.so.0.8", "libpcap.so"];

    for name in CANDIDATES {
        let Ok(c_name) = CString::new(*name) else {
            continue;
        };
        // SAFETY: `c_name` is a valid NUL-terminated string.
        let handle = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            return Ok(handle);
        }
    }
    Err(format!(
        "could not dynamically load libpcap (tried {})",
        CANDIDATES.join(", ")
    ))
}

#[cfg(target_os = "windows")]
fn open_library() -> Result<*mut c_void, String> {
    const CANDIDATES: &[&str] = &[r"C:\Windows\System32\Npcap\wpcap.dll", "wpcap.dll"];
    for name in CANDIDATES {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 path.
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if !handle.is_null() {
            return Ok(handle);
        }
    }
    Err("could not dynamically load Npcap (wpcap.dll not found)".into())
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
fn lookup_raw_symbol(handle: *mut c_void, name: &str) -> Option<*const c_void> {
    let c_name = CString::new(name).ok()?;
    #[cfg(all(unix, not(target_os = "ios")))]
    // SAFETY: `handle` is an active `dlopen` handle and `c_name` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, c_name.as_ptr()) as *const c_void };
    #[cfg(target_os = "windows")]
    // SAFETY: `handle` is an active `LoadLibraryW` module handle and `c_name` is NUL-terminated.
    let ptr = unsafe { GetProcAddress(handle, c_name.as_ptr().cast::<u8>()) }
        .map_or(std::ptr::null(), |f| f as *const c_void);
    (!ptr.is_null()).then_some(ptr)
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe fn resolve_fn<F: Copy>(handle: *mut c_void, name: &str) -> Result<F, String> {
    let ptr = lookup_raw_symbol(handle, name)
        .ok_or_else(|| format!("libpcap symbol `{name}` not found"))?;
    debug_assert_eq!(
        std::mem::size_of::<F>(),
        std::mem::size_of::<*const c_void>()
    );
    // SAFETY: Caller supplies the exact C function pointer signature matching `name`, and
    // function pointers have the same size as `*const c_void` on supported Unix/Windows targets.
    Ok(unsafe { std::mem::transmute_copy::<*const c_void, F>(&ptr) })
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe fn resolve_opt_fn<F: Copy>(handle: *mut c_void, name: &str) -> Option<F> {
    let ptr = lookup_raw_symbol(handle, name)?;
    debug_assert_eq!(
        std::mem::size_of::<F>(),
        std::mem::size_of::<*const c_void>()
    );
    // SAFETY: Same ABI guarantees as `resolve_fn`.
    Some(unsafe { std::mem::transmute_copy::<*const c_void, F>(&ptr) })
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
fn close_raw_library(handle: *mut c_void) {
    if !handle.is_null() {
        #[cfg(all(unix, not(target_os = "ios")))]
        // SAFETY: `handle` was returned by `dlopen`.
        unsafe {
            libc::dlclose(handle);
        }
        #[cfg(target_os = "windows")]
        // SAFETY: `handle` was returned by `LoadLibraryW`.
        unsafe {
            FreeLibrary(handle);
        }
    }
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
fn c_buf_to_string(buf: &[c_char]) -> String {
    // SAFETY: `buf` is a NUL-terminated error buffer filled by libpcap (or zero-initialized).
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
unsafe fn pcap_error_string(fns: &PcapFns, handle: *mut PcapT) -> String {
    // SAFETY: `handle` is an open `pcap_t`.
    let p = unsafe { (fns.pcap_geterr)(handle) };
    if p.is_null() {
        "unknown libpcap error".into()
    } else {
        // SAFETY: `pcap_geterr` returns a valid NUL-terminated string owned by `handle`.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
unsafe fn sockaddr_to_ip(addr: *const c_void) -> Option<IpAddr> {
    if addr.is_null() {
        return None;
    }
    // SAFETY: `addr` points to a `sockaddr` allocated by `pcap_findalldevs`.
    let sa = unsafe { &*(addr.cast::<libc::sockaddr>()) };
    match i32::from(sa.sa_family) {
        libc::AF_INET => {
            // SAFETY: Family is `AF_INET`, so `addr` points to `libc::sockaddr_in`.
            let sin = unsafe { &*(addr.cast::<libc::sockaddr_in>()) };
            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                sin.sin_addr.s_addr,
            ))))
        }
        libc::AF_INET6 => {
            // SAFETY: Family is `AF_INET6`, so `addr` points to `libc::sockaddr_in6`.
            let sin6 = unsafe { &*(addr.cast::<libc::sockaddr_in6>()) };
            Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
        }
        _ => None,
    }
}

#[cfg(target_os = "windows")]
unsafe fn sockaddr_to_ip(addr: *const c_void) -> Option<IpAddr> {
    #[repr(C)]
    struct WinSockAddr {
        sa_family: u16,
    }
    #[repr(C)]
    struct WinSockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }
    #[repr(C)]
    struct WinSockAddrIn6 {
        sin6_family: u16,
        sin6_port: u16,
        sin6_flowinfo: u32,
        sin6_addr: [u8; 16],
        sin6_scope_id: u32,
    }
    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 23;

    if addr.is_null() {
        return None;
    }
    // SAFETY: `addr` points to a WinSock `SOCKADDR` allocated by `pcap_findalldevs`.
    let sa = unsafe { &*(addr.cast::<WinSockAddr>()) };
    match sa.sa_family {
        AF_INET => {
            // SAFETY: Family is `AF_INET`.
            let sin = unsafe { &*(addr.cast::<WinSockAddrIn>()) };
            Some(IpAddr::V4(Ipv4Addr::from(sin.sin_addr)))
        }
        AF_INET6 => {
            // SAFETY: Family is `AF_INET6`.
            let sin6 = unsafe { &*(addr.cast::<WinSockAddrIn6>()) };
            Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr)))
        }
        _ => None,
    }
}

impl PcapLib {
    /// Attempt to load the OS's `libpcap` (`libpcap.A.dylib` on macOS, `libpcap.so.1`/`.0.8`/`.so` on Linux,
    /// `Npcap\wpcap.dll` on Windows). Returns `Err` cleanly when absent.
    pub fn load() -> Result<Self, String> {
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            Err("libpcap is not available on this platform".into())
        }

        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            let handle = open_library()?;
            let load_fns = || -> Result<PcapFns, String> {
                // SAFETY: Every symbol name matches its libpcap C ABI signature above.
                unsafe {
                    Ok(PcapFns {
                        pcap_findalldevs: resolve_fn(handle, "pcap_findalldevs")?,
                        pcap_freealldevs: resolve_fn(handle, "pcap_freealldevs")?,
                        pcap_create: resolve_fn(handle, "pcap_create")?,
                        pcap_set_snaplen: resolve_fn(handle, "pcap_set_snaplen")?,
                        pcap_set_promisc: resolve_fn(handle, "pcap_set_promisc")?,
                        pcap_set_timeout: resolve_fn(handle, "pcap_set_timeout")?,
                        pcap_set_buffer_size: resolve_fn(handle, "pcap_set_buffer_size")?,
                        pcap_set_immediate_mode: resolve_opt_fn(handle, "pcap_set_immediate_mode"),
                        pcap_activate: resolve_fn(handle, "pcap_activate")?,
                        pcap_compile: resolve_fn(handle, "pcap_compile")?,
                        pcap_setfilter: resolve_fn(handle, "pcap_setfilter")?,
                        pcap_freecode: resolve_fn(handle, "pcap_freecode")?,
                        pcap_datalink: resolve_fn(handle, "pcap_datalink")?,
                        pcap_next_ex: resolve_fn(handle, "pcap_next_ex")?,
                        pcap_stats: resolve_fn(handle, "pcap_stats")?,
                        pcap_breakloop: resolve_fn(handle, "pcap_breakloop")?,
                        pcap_close: resolve_fn(handle, "pcap_close")?,
                        pcap_geterr: resolve_fn(handle, "pcap_geterr")?,
                    })
                }
            };
            match load_fns() {
                Ok(fns) => Ok(Self {
                    lib: Arc::new(LibHandle { handle, fns }),
                }),
                Err(e) => {
                    close_raw_library(handle);
                    Err(e)
                }
            }
        }
    }

    /// Short backend label for this OS (`"bpf"` on macOS, `"libpcap"` on Linux, `"npcap"` on Windows).
    pub fn backend_name(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "bpf"
        } else if cfg!(target_os = "windows") {
            "npcap"
        } else {
            "libpcap"
        }
    }

    /// Enumerate capture interfaces via `pcap_findalldevs`.
    pub fn list_ifaces(&self) -> Result<Vec<Iface>, String> {
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            Err("libpcap is not available on this platform".into())
        }

        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            let mut alldevs: *mut PcapIf = ptr::null_mut();
            let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
            // SAFETY: `alldevs` and `errbuf` are valid output buffers for `pcap_findalldevs`.
            let rc = unsafe { (self.lib.fns.pcap_findalldevs)(&mut alldevs, errbuf.as_mut_ptr()) };
            if rc != 0 {
                return Err(format!(
                    "pcap_findalldevs failed: {}",
                    c_buf_to_string(&errbuf)
                ));
            }
            let mut out = Vec::new();
            let mut cur = alldevs;
            while !cur.is_null() {
                // SAFETY: `cur` is a valid node in the linked list returned by `pcap_findalldevs`.
                let dev = unsafe { &*cur };
                let name = if dev.name.is_null() {
                    String::new()
                } else {
                    // SAFETY: `dev.name` is a NUL-terminated interface name.
                    unsafe { CStr::from_ptr(dev.name) }
                        .to_string_lossy()
                        .into_owned()
                };
                let description = if dev.description.is_null() {
                    None
                } else {
                    // SAFETY: `dev.description` is a NUL-terminated string.
                    let s = unsafe { CStr::from_ptr(dev.description) }
                        .to_string_lossy()
                        .into_owned();
                    (!s.is_empty()).then_some(s)
                };
                let mut addrs = Vec::new();
                let mut ap = dev.addresses;
                while !ap.is_null() {
                    // SAFETY: `ap` is a valid node in the interface's address list.
                    let addr_node = unsafe { &*ap };
                    if let Some(ip) = unsafe { sockaddr_to_ip(addr_node.addr) } {
                        let text = ip.to_string();
                        if !addrs.contains(&text) {
                            addrs.push(text);
                        }
                    }
                    ap = addr_node.next;
                }
                let up = (dev.flags & (PCAP_IF_UP | PCAP_IF_RUNNING)) != 0;
                let linktype = if name == "lo" || name == "lo0" { 0 } else { 1 };
                if !name.is_empty() {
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
                // SAFETY: `alldevs` was allocated by `pcap_findalldevs`.
                unsafe {
                    (self.lib.fns.pcap_freealldevs)(alldevs);
                }
            }
            Ok(out)
        }
    }

    /// Open and activate a live capture handle on `iface`, applying `snaplen` and optional `bpf` filter.
    pub fn open_live(
        &self,
        iface: &str,
        snaplen: u32,
        bpf: Option<&str>,
    ) -> Result<PcapHandle, String> {
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            let _ = (iface, snaplen, bpf);
            Err("libpcap is not available on this platform".into())
        }

        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            let c_iface = CString::new(iface)
                .map_err(|_| format!("interface name `{iface}` contains NUL byte"))?;
            let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
            let fns = &self.lib.fns;

            // SAFETY: `c_iface` and `errbuf` are valid C arguments to `pcap_create`.
            let handle = unsafe { (fns.pcap_create)(c_iface.as_ptr(), errbuf.as_mut_ptr()) };
            if handle.is_null() {
                return Err(format!(
                    "pcap_create({iface}) failed: {}",
                    c_buf_to_string(&errbuf)
                ));
            }

            let snap = snaplen.clamp(64, i32::MAX as u32) as c_int;
            // SAFETY: `handle` is an unactivated `pcap_t` returned by `pcap_create`.
            unsafe {
                (fns.pcap_set_snaplen)(handle, snap);
                (fns.pcap_set_promisc)(handle, 0);
                (fns.pcap_set_timeout)(handle, 150);
                (fns.pcap_set_buffer_size)(handle, 2_000_000);
                if let Some(set_immediate) = fns.pcap_set_immediate_mode {
                    set_immediate(handle, 1);
                }
            }

            // SAFETY: `handle` is configured and ready for `pcap_activate`.
            let rc = unsafe { (fns.pcap_activate)(handle) };
            if rc < 0 {
                let err = unsafe { pcap_error_string(fns, handle) };
                // SAFETY: Closing failed handle once.
                unsafe {
                    (fns.pcap_close)(handle);
                }
                return Err(format!("pcap_activate({iface}) failed ({rc}): {err}"));
            }

            if let Some(expr) = bpf.map(str::trim).filter(|s| !s.is_empty()) {
                let c_expr = match CString::new(expr) {
                    Ok(s) => s,
                    Err(_) => {
                        // SAFETY: Closing handle on invalid filter string.
                        unsafe {
                            (fns.pcap_close)(handle);
                        }
                        return Err("BPF filter contains NUL byte".into());
                    }
                };
                let mut prog = BpfProgram {
                    bf_len: 0,
                    bf_insns: ptr::null_mut(),
                };
                // SAFETY: `handle` is activated and `prog`/`c_expr` are valid.
                let compile_rc = unsafe {
                    (fns.pcap_compile)(handle, &mut prog, c_expr.as_ptr(), 1, PCAP_NETMASK_UNKNOWN)
                };
                if compile_rc < 0 {
                    let err = unsafe { pcap_error_string(fns, handle) };
                    // SAFETY: Closing handle on compile failure.
                    unsafe {
                        (fns.pcap_close)(handle);
                    }
                    return Err(format!("invalid BPF filter `{expr}`: {err}"));
                }
                // SAFETY: `prog` was populated by `pcap_compile`.
                let set_rc = unsafe { (fns.pcap_setfilter)(handle, &mut prog) };
                // SAFETY: Free compiled BPF bytecode regardless of `pcap_setfilter` outcome.
                unsafe {
                    (fns.pcap_freecode)(&mut prog);
                }
                if set_rc < 0 {
                    let err = unsafe { pcap_error_string(fns, handle) };
                    // SAFETY: Closing handle on filter install failure.
                    unsafe {
                        (fns.pcap_close)(handle);
                    }
                    return Err(format!("pcap_setfilter({expr}) failed: {err}"));
                }
            }

            let breaker_ptr = Arc::new(Mutex::new(Some(RawPcapPtr(handle))));
            Ok(PcapHandle {
                lib: Arc::clone(&self.lib),
                handle,
                breaker_ptr,
            })
        }
    }
}

impl PcapHandle {
    /// Obtain a thread-safe breaker that can unblock `next_packet` from another thread.
    pub(crate) fn breaker(&self) -> PcapBreaker {
        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            PcapBreaker {
                lib: Arc::clone(&self.lib),
                ptr: Arc::clone(&self.breaker_ptr),
            }
        }
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            PcapBreaker
        }
    }

    /// Data link type (`pcap_datalink`).
    pub fn datalink(&self) -> u32 {
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            0
        }

        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            // SAFETY: `self.handle` is an active `pcap_t`.
            let dl = unsafe { (self.lib.fns.pcap_datalink)(self.handle) };
            dl.max(0) as u32
        }
    }

    /// Read the next packet: `Ok(Some(pkt))`, `Ok(None)` on read timeout, `Err` on EOF/break/failure.
    pub fn next_packet(&mut self) -> Result<Option<RawPacket>, String> {
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            Err("libpcap is not available on this platform".into())
        }

        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            let mut hdr_ptr: *mut PcapPkthdr = ptr::null_mut();
            let mut data_ptr: *const u8 = ptr::null();
            // SAFETY: `self.handle` is uniquely owned here and output pointers are valid.
            let rc =
                unsafe { (self.lib.fns.pcap_next_ex)(self.handle, &mut hdr_ptr, &mut data_ptr) };
            match rc {
                1 => {
                    if hdr_ptr.is_null() || data_ptr.is_null() {
                        return Err("pcap_next_ex returned null packet pointer".into());
                    }
                    // SAFETY: When `pcap_next_ex` returns 1, `hdr_ptr` and `data_ptr` point to
                    // valid capture buffers for `caplen` bytes until the next `pcap_next_ex`.
                    let hdr = unsafe { &*hdr_ptr };
                    let caplen = hdr.caplen as usize;
                    let data = unsafe { std::slice::from_raw_parts(data_ptr, caplen) }.to_vec();
                    let sec = u64::try_from(hdr.ts.tv_sec).unwrap_or(0);
                    let usec = u64::try_from(hdr.ts.tv_usec).unwrap_or(0);
                    let ts_ns = sec
                        .saturating_mul(1_000_000_000)
                        .saturating_add(usec.saturating_mul(1_000));
                    Ok(Some(RawPacket {
                        ts_ns,
                        orig_len: hdr.len,
                        data,
                    }))
                }
                0 => Ok(None),
                PCAP_ERROR_BREAK => Err("capture interrupted by breakloop".into()),
                -1 => {
                    let err = unsafe { pcap_error_string(&self.lib.fns, self.handle) };
                    Err(format!("pcap_next_ex error: {err}"))
                }
                other => Err(format!("pcap_next_ex ended ({other})")),
            }
        }
    }

    /// Kernel/interface drop counters (`pcap_stats`).
    pub fn stats(&self) -> PcapStats {
        #[cfg(not(any(all(unix, not(target_os = "ios")), target_os = "windows")))]
        {
            PcapStats::default()
        }

        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            let mut st = PcapStat {
                ps_recv: 0,
                ps_drop: 0,
                ps_ifdrop: 0,
                #[cfg(target_os = "windows")]
                _bs_capt: 0,
            };
            // SAFETY: `self.handle` is active and `st` is properly initialized.
            let rc = unsafe { (self.lib.fns.pcap_stats)(self.handle, &mut st) };
            if rc == 0 {
                PcapStats {
                    recv: u64::from(st.ps_recv),
                    drop: u64::from(st.ps_drop),
                    ifdrop: u64::from(st.ps_ifdrop),
                }
            } else {
                PcapStats::default()
            }
        }
    }

    /// Signal the capture loop to break (`pcap_breakloop`).
    pub fn breakloop(&self) {
        #[cfg(any(all(unix, not(target_os = "ios")), target_os = "windows"))]
        {
            // SAFETY: `self.handle` is open while `&self` is borrowed.
            unsafe {
                (self.lib.fns.pcap_breakloop)(self.handle);
            }
        }
    }
}
