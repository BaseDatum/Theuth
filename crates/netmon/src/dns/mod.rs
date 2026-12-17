//! DNS sources per OS (`DnsSource` impls), the "fishy" heuristics ([`heuristics`], Part B §2.5) and the
//! registrable-domain helper ([`psl`]). Lane `dns` owns this module except `windows*.rs` (lane `win`).
//!
//! - macOS: [`macos`] — the mDNSResponder unified log (`log stream` live, `log show` history); names hashed.
//! - Linux: [`linux`] — systemd-resolved's query monitor when permitted, else resolvers + statistics only.
//! - Windows: `windows.rs` (lane `win`).

use std::net::IpAddr;

use crate::observe::{DnsSource, Observers};

pub mod heuristics;
pub mod linux;
pub mod macos;
pub mod psl;
pub mod supervise;
#[cfg(target_os = "windows")]
mod windows;

pub use heuristics::{Analyzer, MemoryHistory};

/// The seen-set of registrable domains behind the "newly seen domain" finding (core's store implements it over
/// `netmon.sqlite` `seen`; [`MemoryHistory`] for tests and one-shot calls).
pub trait DomainHistory: Send + Sync {
    /// When `registrable` was first seen (unix ms), if ever.
    fn first_seen(&self, registrable: &str) -> Option<i64>;
    /// Note that `registrable` was seen at `ts` (keeps the earliest).
    fn record(&self, registrable: &str, ts: i64);
}

/// This OS's DNS sources (empty where none exists, and on iOS).
// TODO(int): the Windows arm — lane `win` adds its sources here (today `add_sources` calls `windows::add`).
pub fn platform_sources() -> Vec<Box<dyn DnsSource>> {
    #[allow(unused_mut)]
    let mut v: Vec<Box<dyn DnsSource>> = Vec::new();
    #[cfg(target_os = "macos")]
    v.push(Box::new(macos::MacLogSource::new()));
    #[cfg(target_os = "linux")]
    v.push(Box::new(linux::ResolvedSource::new()));
    v
}

/// Add this OS's DNS sources to `o` (called by [`crate::observe::platform`]).
pub(crate) fn add_sources(o: &mut Observers) {
    #[cfg(target_os = "windows")]
    windows::add(o);
    o.dns.extend(platform_sources());
}

/// The resolvers this machine is configured to use: `scutil --dns` on macOS, `/etc/resolv.conf` plus
/// systemd-resolved's upstreams on Linux. Plain DNS to any other server is a bypass.
pub fn system_resolvers() -> Vec<IpAddr> {
    #[allow(unused_mut)]
    let mut v: Vec<IpAddr> = Vec::new();
    #[cfg(target_os = "macos")]
    if let Ok((text, _)) = supervise::run_bounded(
        "/usr/sbin/scutil",
        &["--dns"],
        std::time::Duration::from_secs(5),
    ) {
        v.extend(scutil_servers(&text));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") {
        v.extend(linux::resolv_conf_servers(&text));
    }
    #[cfg(target_os = "linux")]
    if let Ok(text) = std::fs::read_to_string("/run/systemd/resolve/resolv.conf") {
        v.extend(linux::resolv_conf_servers(&text));
    }
    v.sort();
    v.dedup();
    v
}

/// `nameserver[0] : 192.168.8.53` lines of `scutil --dns`.
pub fn scutil_servers(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter(|l| l.trim_start().starts_with("nameserver["))
        .filter_map(|l| l.split_once(':').map(|(_, a)| a.trim()))
        .filter_map(|a| a.split('%').next()?.parse().ok())
        .collect()
}

/// Now, unix ms.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scutil_nameservers_parse() {
        let t = "resolver #1\n  search domain[0] : lan\n  nameserver[0] : 192.168.8.53\n  nameserver[1] : fe80::1%en0\n";
        assert_eq!(
            scutil_servers(t),
            [
                "192.168.8.53".parse::<IpAddr>().unwrap(),
                "fe80::1".parse().unwrap()
            ]
        );
    }
}
