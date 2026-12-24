//! Dynamic runtime `libpcap` / `Npcap` loader inside `theuth-netcapd`
//! (design 251 Part C D2-1, lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use netcap_proto::Iface;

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

/// Handle to dynamically loaded system `libpcap` / `Npcap`.
pub struct PcapLib {
    _private: (),
}

/// Active live capture handle.
pub struct PcapHandle {
    _private: (),
}

impl PcapLib {
    /// Load OS `libpcap` dynamically (`libpcap.A.dylib` on macOS, `libpcap.so.1`/`.0.8`/`.so` on Linux,
    /// `Npcap\wpcap.dll` on Windows).
    pub fn load() -> Result<Self, String> {
        todo!("lane L3-netcapd-helper")
    }

    /// Enumerate capture interfaces via `pcap_findalldevs`.
    pub fn list_ifaces(&self) -> Result<Vec<Iface>, String> {
        todo!("lane L3-netcapd-helper")
    }

    /// Open a live capture handle (`iface` may be `"pktap,en0"` or `"pktap,all"` on macOS).
    pub fn open_live(
        &self,
        _iface: &str,
        _snaplen: u32,
        _bpf: Option<&str>,
    ) -> Result<PcapHandle, String> {
        todo!("lane L3-netcapd-helper")
    }
}

impl PcapHandle {
    /// Data link type (`pcap_datalink`, e.g. `258` for `DLT_PKTAP`).
    pub fn datalink(&self) -> u16 {
        todo!("lane L3-netcapd-helper")
    }

    /// Read next packet: `Ok(Some(pkt))`, `Ok(None)` on timeout, `Err` on EOF/break/error.
    pub fn next_packet(&mut self) -> Result<Option<RawPacket>, String> {
        todo!("lane L3-netcapd-helper")
    }

    /// Kernel/driver drop counters.
    pub fn stats(&self) -> PcapStats {
        todo!("lane L3-netcapd-helper")
    }

    /// Break the capture loop (`pcap_breakloop`).
    pub fn breakloop(&self) {
        todo!("lane L3-netcapd-helper")
    }
}
