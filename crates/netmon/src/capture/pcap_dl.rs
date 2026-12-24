//! Dynamic runtime loader for system `libpcap` / `Npcap` (`wpcap.dll`) with zero link-time dependency
//! (design 251 Part C D2-1, lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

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

/// Handle to a dynamically loaded `libpcap` / `wpcap.dll` library.
pub struct PcapLib {
    _private: (),
}

/// Active capture session opened through [`PcapLib`].
pub struct PcapHandle {
    _private: (),
}

impl PcapLib {
    /// Attempt to load the OS's `libpcap` (`libpcap.A.dylib` on macOS, `libpcap.so.1`/`.0.8`/`.so` on Linux,
    /// `Npcap\wpcap.dll` on Windows). Returns `Err` cleanly when absent.
    pub fn load() -> Result<Self, String> {
        todo!("lane L2-capture-tools")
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
        todo!("lane L2-capture-tools")
    }

    /// Open and activate a live capture handle on `iface`, applying `snaplen` and optional `bpf` filter.
    pub fn open_live(
        &self,
        _iface: &str,
        _snaplen: u32,
        _bpf: Option<&str>,
    ) -> Result<PcapHandle, String> {
        todo!("lane L2-capture-tools")
    }
}

impl PcapHandle {
    /// Data link type (`pcap_datalink`).
    pub fn datalink(&self) -> u32 {
        todo!("lane L2-capture-tools")
    }

    /// Read the next packet: `Ok(Some(pkt))`, `Ok(None)` on read timeout, `Err` on EOF/break/failure.
    pub fn next_packet(&mut self) -> Result<Option<RawPacket>, String> {
        todo!("lane L2-capture-tools")
    }

    /// Kernel/interface drop counters (`pcap_stats`).
    pub fn stats(&self) -> PcapStats {
        todo!("lane L2-capture-tools")
    }

    /// Signal the capture loop to break (`pcap_breakloop`).
    pub fn breakloop(&self) {
        todo!("lane L2-capture-tools")
    }
}
