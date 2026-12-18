//! The Windows DNS client cache (`MSFT_DNSClientCache` in `root/StandardCimv2`, what `Get-DnsClientCache` and
//! `ipconfig /displaydns` show) as a [`DnsSource`] named `dns_client_cache`.
//!
//! Measured on Windows 11 build 26200: the cache lists only to an elevated token (unelevated, WMI and
//! `ipconfig /displaydns` return nothing, no error), and the older `DnsGetCacheDataTable` export fails even
//! elevated (it is a wrapper of `DnsGetCacheDataTableEx`; `ipconfig` now uses `DnsGetCacheRecords`). So this source
//! is added only when theuth runs elevated. Entries carry no process and no query time: an entry becomes a
//! [`DnsEvent`] when it first appears in a snapshot (snapshots every [`POLL_EVERY`]), timed at that snapshot.
//! The enumeration is occasionally empty for a moment (measured), so an entry is forgotten only when its TTL
//! runs out, never because one snapshot missed it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::etw::{normalise_name, status_name, type_name};
use crate::observe::DnsSource;
use crate::types::{DnsEvent, DnsTransport};

/// Source name.
pub(super) const NAME: &str = "dns_client_cache";
/// Snapshot period (the actor ticks every second; one WMI enumeration costs a few ms).
pub(super) const POLL_EVERY: Duration = Duration::from_secs(2);
/// Seen entries remembered at most (oldest-expiring forgotten first when over).
const MAX_SEEN: usize = 20_000;

/// One `MSFT_DNSClientCache` row (one resource record of one cache entry).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct CacheRow {
    /// The name that was looked up.
    pub entry: String,
    /// Record type number.
    pub r#type: u32,
    /// `0` or a `DNS_ERROR_*` status for negative entries.
    #[serde(default)]
    pub status: u32,
    /// `1` answer, `2` authority, `3` additional.
    #[serde(default)]
    pub section: u32,
    /// Remaining TTL, seconds.
    #[serde(default)]
    pub time_to_live: u32,
    /// Record data as text.
    #[serde(default)]
    pub data: Option<String>,
}

/// The rows of one (entry, record type) cache entry, folded.
#[derive(Debug, Default)]
struct Group {
    answers: Vec<String>,
    ttl: Option<u32>,
    status: u32,
}

/// Group a snapshot into one event per (entry, record type), timed `now_ms`.
///
/// Answer-section rows give the answers. An AAAA entry whose only data is `::` is how Windows caches "no AAAA"
/// (measured: `github.com` and `ipv4only.arpa`, the latter with its SOA in the authority section) and becomes
/// `nodata`; negative entries (`Status` ≠ 0) give their status as the response code.
pub(super) fn cache_events(rows: &[CacheRow], now_ms: i64) -> Vec<DnsEvent> {
    let mut groups: BTreeMap<(String, u32), Group> = BTreeMap::new();
    for r in rows {
        if r.section != 1 && r.status == 0 {
            continue;
        }
        let g = groups
            .entry((normalise_name(&r.entry), r.r#type))
            .or_default();
        if r.status != 0 {
            g.status = r.status;
        }
        g.ttl = Some(g.ttl.map_or(r.time_to_live, |t| t.min(r.time_to_live)));
        let data = r.data.as_deref().unwrap_or("").trim().trim_end_matches('.');
        if !data.is_empty() && !g.answers.iter().any(|a| a == data) {
            g.answers.push(data.to_owned());
        }
    }
    groups
        .into_iter()
        .map(
            |(
                (name, t),
                Group {
                    mut answers,
                    ttl,
                    status,
                },
            )| {
                let mut rcode = status_name(u64::from(status));
                if status == 0
                    && t == 28
                    && answers.iter().all(|a| a == "::")
                    && !answers.is_empty()
                {
                    answers.clear();
                    rcode = status_name(9501);
                }
                DnsEvent {
                    ts: now_ms,
                    proc_: None,
                    name: Some(name),
                    name_hash: None,
                    qtype: Some(type_name(u64::from(t))),
                    rcode: Some(rcode),
                    answers,
                    ttl,
                    resolver: None,
                    transport: DnsTransport::Unknown,
                    source: NAME.to_owned(),
                }
            },
        )
        .collect()
}

/// Remembers which cache entries were already reported, until their TTL runs out.
#[derive(Debug, Default)]
pub(super) struct SeenEntries {
    expiry: HashMap<(String, String, Vec<String>), i64>,
}

impl SeenEntries {
    /// The events of `snapshot` not reported before (or whose earlier report has expired); remembers them.
    pub(super) fn fresh(&mut self, snapshot: Vec<DnsEvent>, now_ms: i64) -> Vec<DnsEvent> {
        self.expiry.retain(|_, until| *until > now_ms);
        let mut out = Vec::new();
        for ev in snapshot {
            let key = (
                ev.name.clone().unwrap_or_default(),
                ev.qtype.clone().unwrap_or_default(),
                ev.answers.clone(),
            );
            if self.expiry.contains_key(&key) {
                continue;
            }
            // Keep at least one poll period, so a TTL-0 entry is not reported on every snapshot.
            let ttl_ms = i64::from(ev.ttl.unwrap_or(0)) * 1000;
            let poll_ms = i64::try_from(POLL_EVERY.as_millis()).unwrap_or(2000);
            self.expiry.insert(key, now_ms + ttl_ms.max(poll_ms));
            out.push(ev);
        }
        if self.expiry.len() > MAX_SEEN {
            let mut by_expiry: Vec<i64> = self.expiry.values().copied().collect();
            by_expiry.sort_unstable();
            let cut = by_expiry[self.expiry.len() - MAX_SEEN];
            self.expiry.retain(|_, until| *until >= cut);
        }
        out
    }
}

thread_local! {
    /// One WMI connection per polling thread (`WMIConnection` is `!Send`; COM is per thread).
    static WMI: RefCell<Option<wmi::WMIConnection>> = const { RefCell::new(None) };
}

/// Read the cache once (on the calling thread).
pub(super) fn snapshot() -> anyhow::Result<Vec<CacheRow>> {
    WMI.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(wmi::WMIConnection::with_namespace_path(
                "root\\StandardCimv2",
            )?);
        }
        let con = slot.as_ref().expect("set above");
        let rows = con.raw_query::<CacheRow>(
            "SELECT Entry, Type, Status, Section, TimeToLive, Data FROM MSFT_DNSClientCache",
        );
        if rows.is_err() {
            *slot = None;
        }
        Ok(rows?)
    })
}

/// The `dns_client_cache` source.
pub(super) struct DnsClientCache {
    seen: SeenEntries,
    last: Option<Instant>,
}

impl DnsClientCache {
    pub(super) fn new() -> Self {
        Self {
            seen: SeenEntries::default(),
            last: None,
        }
    }
}

impl DnsSource for DnsClientCache {
    fn name(&self) -> &'static str {
        NAME
    }

    fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>> {
        if self.last.is_some_and(|t| t.elapsed() < POLL_EVERY) {
            return Ok(Vec::new());
        }
        self.last = Some(Instant::now());
        let now = super::now_ms();
        Ok(self.seen.fresh(cache_events(&snapshot()?, now), now))
    }

    /// Everything in the cache now, timed now (entries are at most their TTL old; the cache keeps no query time).
    fn history(&mut self, _window: Duration) -> anyhow::Result<Vec<DnsEvent>> {
        Ok(cache_events(&snapshot()?, super::now_ms()))
    }

    fn blind_spots(&self) -> Vec<String> {
        vec![format!(
            "DNS client cache: no process attribution and no query time (an entry is reported when a snapshot \
             first shows it, every {} s); entries that expire between snapshots are missed",
            POLL_EVERY.as_secs()
        )]
    }
}

#[cfg(test)]
#[path = "windows_cache_tests.rs"]
mod tests;
