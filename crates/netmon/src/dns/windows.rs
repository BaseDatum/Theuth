//! Windows DNS sources (lane `win`), no capture and no helper:
//!
//! - `dns_client_log` ([`evtlog`]): the `Microsoft-Windows-DNS-Client/Operational` event log, completed queries
//!   with the asking process, readable unelevated once an administrator has enabled the channel;
//! - `dns_client_cache` ([`cache`]): the DNS client cache, added only when theuth runs elevated (Windows 11
//!   24H2+ lists it only to administrators — measured on build 26200).
//!
//! The phase-2 helper's `etw_dns` stream (251 C4 `kind 3` Records of the same provider) goes through the same
//! parser ([`etw::DnsClientParser`]).

use crate::observe::Observers;

#[path = "windows_cache.rs"]
mod cache;
#[path = "windows_etw.rs"]
mod etw;
#[path = "windows_evtlog.rs"]
mod evtlog;
// The process lookups are shared with `observe::windows`, which is private to `observe`.
// TODO(int): make `observe::windows` (and its `proc`) `pub(crate)` and `use` it here instead of loading it twice.
#[allow(clippy::duplicate_mod, reason = "observe::windows is private to observe; see the TODO above")]
#[path = "../observe/windows/proc.rs"]
mod proc;

/// Add the Windows DNS sources to `o`.
pub(super) fn add(o: &mut Observers) {
    let elevated = proc::is_elevated();
    o.dns.push(Box::new(evtlog::DnsClientLog::new(!elevated)));
    if elevated {
        o.dns.push(Box::new(cache::DnsClientCache::new()));
    }
}

/// Now, unix ms.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// P50 proof run: the last 15 minutes from every Windows DNS source (`read_window`, what one-shot `net_dns` reads).
#[cfg(test)]
#[test]
#[ignore = "proof run on a real Windows machine; prints live data"]
fn windows_dns_proof() {
    let window = std::time::Duration::from_secs(900);
    let mut log = evtlog::DnsClientLog::new(!proc::is_elevated());
    println!("channel enabled: {:?}", evtlog::DnsClientLog::channel_enabled());
    let evs = log.read_window(window).unwrap();
    println!("dns_client_log events (15m): {}", serde_json::to_string_pretty(&evs).unwrap());
    if proc::is_elevated() {
        let evs = cache::DnsClientCache::new().read_window(window).unwrap();
        println!("dns_client_cache events: {}", serde_json::to_string_pretty(&evs).unwrap());
    }
    use crate::observe::DnsSource;
    println!("blind_spots: {}", serde_json::to_string_pretty(&log.blind_spots()).unwrap());
}
