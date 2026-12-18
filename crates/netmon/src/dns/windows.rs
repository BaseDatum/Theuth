//! Windows DNS sources (lane `win`), no capture and no helper:
//!
//! - `dns_client_log` ([`evtlog`]): the `Microsoft-Windows-DNS-Client/Operational` event log, completed queries
//!   with the asking process, readable unelevated once an administrator has enabled the channel;
//! - `dns_client_cache` ([`cache`]): the DNS client cache, added only when theuth runs elevated (Windows 11
//!   24H2+ lists it only to administrators — measured on build 26200).
//!
//! The phase-2 helper's `etw_dns` stream (251 C4 `kind 3` Records of the same provider) goes through the same
//! parser ([`etw::DnsClientParser`]).

#[path = "windows_cache.rs"]
mod cache;
#[path = "windows_etw.rs"]
mod etw;
#[path = "windows_evtlog.rs"]
mod evtlog;

use crate::observe::DnsSource;
use crate::observe::windows::proc;

/// The Windows DNS sources: the DNS-Client Operational log always, the DNS client cache only when elevated.
pub(super) fn sources() -> Vec<Box<dyn DnsSource>> {
    let elevated = proc::is_elevated();
    let mut v: Vec<Box<dyn DnsSource>> = vec![Box::new(evtlog::DnsClientLog::new(!elevated))];
    if elevated {
        v.push(Box::new(cache::DnsClientCache::new()));
    }
    v
}

/// Now, unix ms.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// P50 proof run: the last 15 minutes from every Windows DNS source (`history`, what one-shot `net_dns` reads).
#[cfg(test)]
#[test]
#[ignore = "proof run on a real Windows machine; prints live data"]
fn windows_dns_proof() {
    let window = std::time::Duration::from_secs(900);
    let mut log = evtlog::DnsClientLog::new(!proc::is_elevated());
    println!(
        "channel enabled: {:?}",
        evtlog::DnsClientLog::channel_enabled()
    );
    let evs = log.history(window).unwrap();
    println!(
        "dns_client_log events (15m): {}",
        serde_json::to_string_pretty(&evs).unwrap()
    );
    if proc::is_elevated() {
        let evs = cache::DnsClientCache::new().history(window).unwrap();
        println!(
            "dns_client_cache events: {}",
            serde_json::to_string_pretty(&evs).unwrap()
        );
    }
    println!(
        "blind_spots: {}",
        serde_json::to_string_pretty(&log.blind_spots()).unwrap()
    );
}
