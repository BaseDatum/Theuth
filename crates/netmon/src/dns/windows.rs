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
