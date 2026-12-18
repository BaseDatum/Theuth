//! Observation without capture (251 C3): the source traits the [`crate::NetmonActor`] polls every tick, and
//! [`platform`] choosing this OS's implementations.
//!
//! Each OS module (`macos/`, `linux/`, `windows/`) fills its own `add(&mut Observers)`; DNS sources are added by
//! [`crate::dns::add_sources`]. Sources that wrap a long-running process (`nettop`, `log stream`, `resolvectl
//! monitor`) own a supervised child with restart backoff and a CPU watchdog and stop when dropped.

use crate::types::{DnsEvent, IfaceCounters, ProcBytes, SocketRow};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

/// Most socket rows kept per snapshot.
pub const MAX_SOCKETS: usize = 50_000;
/// Most DNS events kept in memory (older ones live in `netmon.sqlite`).
pub const MAX_DNS_EVENTS_MEM: usize = 100_000;

/// The OS connection table (polled every second).
pub trait SocketSource: Send {
    /// Source name reported in `sources` (`socket_table`, `proc_net`, `iphlpapi`).
    fn name(&self) -> &'static str;
    /// Every socket visible right now.
    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>>;
    /// What this source cannot see, as plain sentences.
    fn blind_spots(&self) -> Vec<String>;
}

/// Per-process byte counters (polled every second).
pub trait ProcBytesSource: Send {
    /// Source name reported in `sources` (`nettop`, `etw_kernel_network`, `ebpf`).
    fn name(&self) -> &'static str;
    /// Counters since the last poll (cumulative values; the actor computes deltas).
    fn poll(&mut self) -> anyhow::Result<Vec<ProcBytes>>;
    /// What this source cannot see.
    fn blind_spots(&self) -> Vec<String>;
}

/// Interface counters (polled every second).
pub trait IfaceSource: Send {
    /// Current counters of every interface.
    fn poll(&mut self) -> anyhow::Result<Vec<IfaceCounters>>;
}

/// A resolver log or other DNS stream; drained every tick.
pub trait DnsSource: Send {
    /// Source name reported in `sources` (`mdns_log`, `resolved_monitor`, `etw_dns_client`).
    fn name(&self) -> &'static str;
    /// Events since the last poll.
    fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>>;
    /// What this source cannot see.
    fn blind_spots(&self) -> Vec<String>;
    /// Events the OS kept from the last `window` (e.g. `log show --last`), for one-shot callers that have no
    /// running actor; sources without OS history return nothing. (Added by lane `dns`, additive.)
    fn history(&mut self, window: std::time::Duration) -> anyhow::Result<Vec<DnsEvent>> {
        let _ = window;
        Ok(Vec::new())
    }
}

/// Every source available on this machine.
#[derive(Default)]
pub struct Observers {
    /// Connection tables.
    pub sockets: Vec<Box<dyn SocketSource>>,
    /// Per-process byte counters.
    pub proc_bytes: Vec<Box<dyn ProcBytesSource>>,
    /// Interface counters.
    pub ifaces: Vec<Box<dyn IfaceSource>>,
    /// DNS sources.
    pub dns: Vec<Box<dyn DnsSource>>,
}

impl Observers {
    /// Names of every source, for `sources` in tool results.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sockets.iter().map(|s| s.name().to_owned()).collect();
        v.extend(self.proc_bytes.iter().map(|s| s.name().to_owned()));
        v.extend(self.dns.iter().map(|s| s.name().to_owned()));
        v
    }

    /// Blind spots of every source.
    pub fn blind_spots(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sockets.iter().flat_map(|s| s.blind_spots()).collect();
        v.extend(self.proc_bytes.iter().flat_map(|s| s.blind_spots()));
        v.extend(self.dns.iter().flat_map(|s| s.blind_spots()));
        v
    }
}

/// This OS's observers (empty where none is implemented, and always on iOS).
pub fn platform() -> Observers {
    #[allow(unused_mut)]
    let mut o = Observers::default();
    #[cfg(target_os = "macos")]
    macos::add(&mut o);
    #[cfg(target_os = "linux")]
    linux::add(&mut o);
    #[cfg(target_os = "windows")]
    windows::add(&mut o);
    crate::dns::add_sources(&mut o);
    o
}
