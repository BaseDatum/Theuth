//! The `Microsoft-Windows-DNS-Client/Operational` event log as a [`DnsSource`] named `dns_client_log`: every
//! completed query (event 3008) with the asking process, read unelevated with `EvtQuery`.
//!
//! Measured on Windows 11 build 26200: the channel is **disabled by default**; enabling it needs an administrator
//! once (`wevtutil sl Microsoft-Windows-DNS-Client/Operational /e:true`); reading it does not — its channel ACL
//! grants read to interactive users (`IU`), administrators and Event Log Readers, so the desktop engine in the
//! user's session reads it without elevation (a non-admin ssh session would not). The log is 1 MiB, circular.

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, GetLastError,
};
use windows_sys::Win32::System::EventLog::{
    EVT_HANDLE, EVT_VARIANT, EvtChannelConfigEnabled, EvtClose, EvtGetChannelConfigProperty,
    EvtNext, EvtOpenChannelConfig, EvtQuery, EvtQueryChannelPath, EvtQueryForwardDirection,
    EvtQueryReverseDirection, EvtRender, EvtRenderEventXml,
};

use super::etw::{
    DnsClientParser, EV_QUERY_COMPLETED, EV_SERVER_RESPONSE, XmlEvent, records_from_xml,
};
use super::proc::ProcTable;
use crate::observe::DnsSource;
use crate::types::DnsEvent;

/// Source name.
pub(super) const NAME: &str = "dns_client_log";
/// The channel.
pub(super) const CHANNEL: &str = "Microsoft-Windows-DNS-Client/Operational";
/// The one admin command that turns the channel on.
pub(super) const ENABLE_CMD: &str = "wevtutil sl Microsoft-Windows-DNS-Client/Operational /e:true";
/// How often the channel's enabled flag (and a cleared log) is re-checked.
const RECHECK: Duration = Duration::from_secs(30);
/// Most events read per poll.
const MAX_PER_POLL: usize = 5000;

/// Channel state as last checked.
#[derive(Debug, Clone, PartialEq)]
enum State {
    Unknown,
    Enabled,
    Disabled,
    Unreadable(String),
}

/// The `dns_client_log` source.
pub(super) struct DnsClientLog {
    procs: ProcTable,
    /// The DNS client cache is not listed to this (unelevated) process.
    cache_hidden: bool,
    parser: DnsClientParser,
    /// Last `EventRecordID` read; `None` until the first poll.
    cursor: Option<u64>,
    state: State,
    checked: Option<Instant>,
}

impl DnsClientLog {
    pub(super) fn new(cache_hidden: bool) -> Self {
        Self {
            procs: ProcTable::new(),
            cache_hidden,
            parser: DnsClientParser::default(),
            cursor: None,
            state: State::Unknown,
            checked: None,
        }
    }

    /// Whether the channel is enabled right now (`None` when its configuration cannot be read).
    pub(super) fn channel_enabled() -> Option<bool> {
        let path = wide(CHANNEL);
        // SAFETY: `path` is NUL-terminated and outlives the call; the handle is closed below.
        let h = unsafe { EvtOpenChannelConfig(0, path.as_ptr(), 0) };
        if h == 0 {
            return None;
        }
        let _close = Handle(h);
        // EVT_VARIANT plus slack; a boolean property fits in the variant itself.
        let mut buf = [0u64; 8];
        let mut used = 0u32;
        // SAFETY: `buf` is writable for its byte length, which is what we pass.
        let ok = unsafe {
            EvtGetChannelConfigProperty(
                h,
                EvtChannelConfigEnabled,
                0,
                std::mem::size_of_val(&buf) as u32,
                buf.as_mut_ptr().cast::<EVT_VARIANT>(),
                &mut used,
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: the call succeeded, so `buf` holds an EVT_VARIANT of type EvtVarTypeBoolean.
        let v = unsafe { &*buf.as_ptr().cast::<EVT_VARIANT>() };
        // SAFETY: `BooleanVal` is the active member for a boolean property.
        Some(unsafe { v.Anonymous.BooleanVal } != 0)
    }

    fn recheck(&mut self) {
        if self.checked.is_some_and(|t| t.elapsed() < RECHECK) {
            return;
        }
        self.checked = Some(Instant::now());
        self.state = match Self::channel_enabled() {
            Some(true) | None => State::Enabled,
            Some(false) => State::Disabled,
        };
        // A cleared log restarts record ids at 1: follow it.
        if let (Some(cur), Ok(newest)) = (self.cursor, newest_record_id())
            && newest.unwrap_or(0) < cur
        {
            self.cursor = newest;
        }
    }

    /// Parse `evs` with `parser`, naming each query's process.
    fn to_events(
        procs: &mut ProcTable,
        parser: &mut DnsClientParser,
        evs: Vec<XmlEvent>,
    ) -> Vec<DnsEvent> {
        let mut out = Vec::new();
        let mut refreshed = false;
        for e in evs {
            if let Some((pid, mut ev)) = parser.ingest(&e.record, NAME) {
                if !refreshed {
                    procs.refresh();
                    refreshed = true;
                }
                ev.proc_ = procs.get(pid);
                out.push(ev);
            }
        }
        out
    }
}

impl DnsSource for DnsClientLog {
    fn name(&self) -> &'static str {
        NAME
    }

    fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>> {
        self.recheck();
        if self.state == State::Disabled && self.cursor.is_some() {
            return Ok(Vec::new());
        }
        let cursor = match self.cursor {
            Some(c) => c,
            None => match newest_record_id() {
                Ok(newest) => {
                    // Start at the end: older events are `history`'s business, not news.
                    self.cursor = Some(newest.unwrap_or(0));
                    return Ok(Vec::new());
                }
                Err(e) => {
                    self.state = State::Unreadable(format!("{e:#}"));
                    return Err(e);
                }
            },
        };
        let q = format!(
            "*[System[(EventID={EV_QUERY_COMPLETED} or EventID={EV_SERVER_RESPONSE}) and EventRecordID > {cursor}]]"
        );
        let evs = match query(&q, false, MAX_PER_POLL) {
            Ok(evs) => evs,
            Err(e) => {
                self.state = State::Unreadable(format!("{e:#}"));
                return Err(e);
            }
        };
        if let Some(max) = evs.iter().filter_map(|e| e.record_id).max() {
            self.cursor = Some(max.max(cursor));
        }
        Ok(Self::to_events(&mut self.procs, &mut self.parser, evs))
    }

    /// Completed queries of the last `window` still in the log (it is circular, 1 MiB by default).
    fn history(&mut self, window: Duration) -> anyhow::Result<Vec<DnsEvent>> {
        let ms = window.as_millis().min(u128::from(u32::MAX));
        let q = format!(
            "*[System[(EventID={EV_QUERY_COMPLETED} or EventID={EV_SERVER_RESPONSE}) and \
             TimeCreated[timediff(@SystemTime) <= {ms}]]]"
        );
        let evs = query(&q, false, usize::MAX)?;
        Ok(Self::to_events(
            &mut self.procs,
            &mut DnsClientParser::default(),
            evs,
        ))
    }

    fn blind_spots(&self) -> Vec<String> {
        let mut v = Vec::new();
        match &self.state {
            State::Disabled => v.push(format!(
                "DNS queries per process: the Windows DNS-Client Operational log is off; an administrator turns it \
                 on once with `{ENABLE_CMD}` (reading it then needs no elevation)"
            )),
            State::Unreadable(e) => v.push(format!(
                "DNS queries per process: the Windows DNS-Client Operational log cannot be read ({e}); it is \
                 readable from an interactive session or by members of Event Log Readers"
            )),
            State::Unknown | State::Enabled => {}
        }
        v.push(
            "DNS resolved inside an application bypasses the Windows DNS client and is not seen: Chromium \
             browsers' built-in resolver (Edge, Chrome: measured, a headless Edge showed only its `wpad` lookup, not \
             the page's host) and DNS-over-HTTPS (Firefox, Chrome secure DNS)"
                .to_owned(),
        );
        v.push("DNS record TTLs (the Windows DNS-Client log does not carry them)".to_owned());
        if self.cache_hidden {
            v.push(
                "the Windows DNS client cache: Windows lists it only to an elevated process and theuth is not \
                 elevated"
                    .to_owned(),
            );
        }
        v
    }
}

/// The newest record id in the channel (`None` when empty).
fn newest_record_id() -> anyhow::Result<Option<u64>> {
    Ok(query("*", true, 1)?.first().and_then(|e| e.record_id))
}

/// Run an XPath query on [`CHANNEL`] and render up to `max` events.
fn query(xpath: &str, newest_first: bool, max: usize) -> anyhow::Result<Vec<XmlEvent>> {
    let path = wide(CHANNEL);
    let q = wide(xpath);
    let dir = if newest_first {
        EvtQueryReverseDirection
    } else {
        EvtQueryForwardDirection
    };
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let rs = unsafe { EvtQuery(0, path.as_ptr(), q.as_ptr(), EvtQueryChannelPath | dir) };
    if rs == 0 {
        // SAFETY: plain FFI call.
        let err = unsafe { GetLastError() };
        anyhow::bail!(
            "EvtQuery failed: {}",
            std::io::Error::from_raw_os_error(err as i32)
        );
    }
    let _rs = Handle(rs);
    let mut out = Vec::new();
    let mut buf: Vec<u16> = vec![0; 8192];
    'outer: while out.len() < max {
        let mut handles = [0isize; 64];
        let mut returned = 0u32;
        // SAFETY: `handles` has room for the 64 we ask for.
        let ok = unsafe {
            EvtNext(
                rs,
                handles.len() as u32,
                handles.as_mut_ptr(),
                1000,
                0,
                &mut returned,
            )
        };
        if ok == 0 {
            // SAFETY: plain FFI call.
            let err = unsafe { GetLastError() };
            if err == ERROR_NO_MORE_ITEMS {
                break;
            }
            anyhow::bail!(
                "EvtNext failed: {}",
                std::io::Error::from_raw_os_error(err as i32)
            );
        }
        let got: Vec<Handle> = handles[..returned as usize]
            .iter()
            .map(|h| Handle(*h))
            .collect();
        for h in &got {
            if out.len() >= max {
                break 'outer;
            }
            if let Some(xml) = render(h.0, &mut buf) {
                out.extend(records_from_xml(&xml));
            }
        }
    }
    Ok(out)
}

/// One event as XML.
fn render(ev: EVT_HANDLE, buf: &mut Vec<u16>) -> Option<String> {
    for _ in 0..2 {
        let mut used = 0u32;
        let mut count = 0u32;
        // SAFETY: `buf` is writable for the byte size passed.
        let ok = unsafe {
            EvtRender(
                0,
                ev,
                EvtRenderEventXml,
                (buf.len() * 2) as u32,
                buf.as_mut_ptr().cast(),
                &mut used,
                &mut count,
            )
        };
        if ok != 0 {
            let chars = (used as usize / 2).min(buf.len());
            let s = String::from_utf16_lossy(&buf[..chars]);
            return Some(s.trim_end_matches('\0').to_owned());
        }
        // SAFETY: plain FFI call.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        buf.resize(used as usize / 2 + 1, 0);
    }
    None
}

/// Closes an event-log handle on drop.
struct Handle(EVT_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: the handle came from the event-log API and is closed once.
            unsafe { EvtClose(self.0) };
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_log_polls_and_explains_itself() {
        let mut src = DnsClientLog::new(true);
        // First poll positions the cursor at the end; the second reads what came after.
        assert!(src.poll().unwrap().is_empty());
        src.poll().unwrap();
        let spots = src.blind_spots();
        if DnsClientLog::channel_enabled() == Some(false) {
            assert!(spots.iter().any(|s| s.contains(ENABLE_CMD)), "{spots:?}");
        }
        assert!(spots.iter().any(|s| s.contains("elevated")), "{spots:?}");
        // A window read works whether or not the channel is on.
        src.history(Duration::from_secs(900)).unwrap();
    }
}
