//! Meetings & Briefs RPC store helpers, event reducers, and formatting utilities.
//!
//! Ports `crates/desktop/ui/src/store/meeting.ts`, `lib/detection.ts`, `lib/calendar.ts`,
//! `lib/segment-select.ts`, and `lib/meeting-project.ts`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rune::Tx;

use crate::app::{Route, State};
use crate::bg;
use crate::composer::attach::{AttachKind, AttachRef};
use crate::library::router::{ViewHost, navigate_in_host};
use crate::status::NoticeItem;
use crate::status::NoticeKind;
use crate::status::store::push_notice;
use crate::viewers::meetings::{ReleasePrompt, UpcomingPrompt, sync_timer};
use crate::wire;
use crate::wire::methods;
use crate::wire::types::{
    AgentEvent, Brief, BriefEvent, BriefSource, CachedBrief, CachedBriefPut, CalendarEvent,
    CaptureFault, CaptureHealth, CaptureStatus, Cleared, Degradation, Detection, EditOp,
    EnrollTarget, EventMatch, EventRef, MeetingCalEvent, MeetingEvent, MeetingManifest,
    MeetingSource, MeetingState, MeetingSummary, MeetingTranscript, MemoryMode, Permission,
    PostStage, Segment, StartMeeting, Suggestion, Support, Track, Utterance,
};

/// Legal consent sentence shown on StartForm and DetectionBanner (`lib/detection.ts`).
pub const LAWFUL: &str =
    "You are responsible for ensuring this recording is lawful and any required consent has been given.";

/// Mode descriptions for the StartForm context mode segmented picker.
pub fn meeting_mode_desc(mode: MemoryMode) -> &'static str {
    match mode {
        MemoryMode::Log => "Full meeting transcript kept in context; compacts when the window fills.",
        MemoryMode::Epochs => "Summarizes older meeting turns into epochs while keeping recent speech verbatim.",
        MemoryMode::Endless => "Continuous memory across long meetings with automatic recall.",
    }
}

/// Frozen seam entry point: refresh meetings list, live status, detection, and briefs cache.
pub fn refresh(s: &mut State) {
    fetch_status(s);
    fetch_detection(s);
    fetch_list(s);
    fetch_cached_briefs(s);
    fetch_brief_tags(s);
}

// ---------------------------------------------------------------------------
// Wall-clock & RFC 3339 date/time formatting (zero subprocesses)
// ---------------------------------------------------------------------------

/// Current wall-clock epoch milliseconds.
pub fn wall_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Format elapsed recording milliseconds as `hh:mm:ss` (`hhmmss` in React).
pub fn hhmmss(ms: u64) -> String {
    let total = ms / 1000;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Format elapsed recording milliseconds as `mm:ss` (or `h:mm:ss` if >= 1 hour).
pub fn mmss(ms: u64) -> String {
    let total = ms / 1000;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Human duration matching `MeetingList.tsx` (`"45m"`, `"1h 12m"`, `"< 1m"`).
pub fn format_duration(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return String::new();
    };
    let mins = ms / 60_000;
    if mins == 0 {
        let secs = ms / 1000;
        if secs == 0 {
            return "< 1m".to_owned();
        }
        return format!("{secs}s");
    }
    let h = mins / 60;
    let m = mins % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// Short speech duration for EnrollDialog & selection bar (`"12.4 s"`, `"1m 05s"`).
pub fn format_speech_ms(ms: u64) -> String {
    if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        let total = ms / 1000;
        format!("{}m {:02}s", total / 60, total % 60)
    }
}

/// Parse an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.fff][Z|+HH:MM|-HH:MM]`) to UTC epoch ms.
pub fn parse_rfc3339_ms(iso: &str) -> Option<i64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;

    let mut rest = &s[19..];
    let mut frac_ms: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_end = after_dot
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_dot.len());
        let frac = &after_dot[..digits_end];
        if !frac.is_empty() {
            let mut scaled = 0i64;
            for (i, b) in frac.bytes().take(3).enumerate() {
                let digit = (b - b'0') as i64;
                let mult = match i {
                    0 => 100,
                    1 => 10,
                    _ => 1,
                };
                scaled += digit * mult;
            }
            frac_ms = scaled;
        }
        rest = &after_dot[digits_end..];
    }

    let tz_offset_ms: i64 = if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let th: i64 = rest.get(1..3)?.parse().ok()?;
        let tm: i64 = rest.get(4..6)?.parse().ok()?;
        sign * ((th * 60 + tm) * 60_000)
    } else {
        0
    };

    let days = days_from_civil(y, mo, d);
    let utc_ms = (((days * 24 + h) * 60 + mi) * 60 + sec) * 1000 + frac_ms - tz_offset_ms;
    Some(utc_ms)
}

/// Format UTC epoch ms as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`) for `CalendarEvents` range queries.
pub fn format_rfc3339_utc(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let h = sod / 3600;
    let m = (sod % 3600) / 60;
    let s = sod % 60;
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Format an RFC 3339 timestamp in local time (`Mon DD, HH:MM` or `HH:MM`).
pub fn format_local_datetime(iso: &str) -> String {
    let Some(utc_ms) = parse_rfc3339_ms(iso) else {
        return iso.to_owned();
    };
    let local_ms = utc_ms + bg::local_utc_offset_ms(utc_ms);
    let secs = local_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let h = sod / 3600;
    let mi = (sod % 3600) / 60;
    let mon = month_abbr(mo);

    let now_ms = wall_now_ms() as i64;
    let now_local = now_ms + bg::local_utc_offset_ms(now_ms);
    let (ny, _, _) = civil_from_days(now_local.div_euclid(86_400_000));
    if y == ny {
        format!("{mon} {d}, {h:02}:{mi:02}")
    } else {
        format!("{mon} {d}, {y} {h:02}:{mi:02}")
    }
}

/// Format an RFC 3339 timestamp as local `HH:MM`.
pub fn format_local_hm(iso: &str) -> String {
    let Some(utc_ms) = parse_rfc3339_ms(iso) else {
        return String::new();
    };
    let local_ms = utc_ms + bg::local_utc_offset_ms(utc_ms);
    let sod = local_ms.div_euclid(1000).rem_euclid(86_400);
    let h = sod / 3600;
    let mi = (sod % 3600) / 60;
    format!("{h:02}:{mi:02}")
}

/// Format relative age for `BriefCard` (`"just now"`, `"5m ago"`, `"3h ago"`, `"2d ago"`).
pub fn format_age(iso: &str) -> String {
    let Some(ts) = parse_rfc3339_ms(iso) else {
        return String::new();
    };
    let now = wall_now_ms() as i64;
    let diff_s = (now - ts).max(0) / 1000;
    if diff_s < 60 {
        "just now".to_owned()
    } else if diff_s < 3600 {
        format!("{}m ago", diff_s / 60)
    } else if diff_s < 86_400 {
        format!("{}h ago", diff_s / 3600)
    } else if diff_s < 86_400 * 30 {
        format!("{}d ago", diff_s / 86_400)
    } else {
        format_local_datetime(iso)
    }
}

fn month_abbr(mo: i64) -> &'static str {
    match mo {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "?",
    }
}

/// Howard Hinnant's civil-to-days algorithm (UTC days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

// ---------------------------------------------------------------------------
// Calendar helpers (`lib/calendar.ts`)
// ---------------------------------------------------------------------------

/// Format a calendar event time span (`HH:MM–HH:MM`).
pub fn event_span(start: &str, end: &str) -> String {
    let s = format_local_hm(start);
    let e = format_local_hm(end);
    if s.is_empty() && e.is_empty() {
        String::new()
    } else if e.is_empty() {
        s
    } else {
        format!("{s}\u{2013}{e}")
    }
}

/// Compact one-line summary for a calendar event (`Title · HH:MM–HH:MM · N attendees`).
pub fn event_line(ev: &EventRef) -> String {
    let mut parts = Vec::new();
    if !ev.title.trim().is_empty() {
        parts.push(ev.title.trim().to_owned());
    }
    let span = event_span(&ev.start, &ev.end);
    if !span.is_empty() {
        parts.push(span);
    }
    let others = ev.attendees.iter().filter(|a| !a.is_me).count();
    if others == 1 {
        if let Some(a) = ev.attendees.iter().find(|a| !a.is_me) {
            parts.push(a.name.clone());
        }
    } else if others > 1 {
        parts.push(format!("{others} attendees"));
    }
    parts.join(" \u{00B7} ")
}

/// One choice rendered by `EventSwitcher` (`choices()` in `lib/calendar.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventChoice {
    pub id: String,
    pub title: String,
    pub start: String,
    pub end: String,
    pub subtitle: String,
}

/// Merge matched event, alternatives, fetched candidates, and currently linked event without duplicates.
pub fn switcher_choices(
    matched: Option<&EventMatch>,
    candidates: &[MeetingCalEvent],
    current: Option<&EventRef>,
) -> Vec<EventChoice> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    let push_ref = |ev: &EventRef, seen: &mut BTreeSet<String>, out: &mut Vec<EventChoice>| {
        if seen.insert(ev.id.clone()) {
            let mut sub = Vec::new();
            let span = event_span(&ev.start, &ev.end);
            if !span.is_empty() {
                sub.push(span);
            }
            let others = ev.attendees.iter().filter(|a| !a.is_me).count();
            if others > 0 {
                sub.push(format!(
                    "{others} attendee{}",
                    if others == 1 { "" } else { "s" }
                ));
            }
            out.push(EventChoice {
                id: ev.id.clone(),
                title: if ev.title.trim().is_empty() {
                    "Untitled event".to_owned()
                } else {
                    ev.title.clone()
                },
                start: ev.start.clone(),
                end: ev.end.clone(),
                subtitle: sub.join(" \u{00B7} "),
            });
        }
    };

    if let Some(cur) = current {
        push_ref(cur, &mut seen, &mut out);
    }
    if let Some(m) = matched {
        push_ref(&m.event, &mut seen, &mut out);
        for alt in &m.alternatives {
            push_ref(alt, &mut seen, &mut out);
        }
    }
    for c in candidates {
        if c.cancelled || c.all_day {
            continue;
        }
        if seen.insert(c.id.clone()) {
            let mut sub = Vec::new();
            let span = event_span(&c.start, &c.end);
            if !span.is_empty() {
                sub.push(span);
            }
            let others = c.attendees.iter().filter(|a| !a.is_me).count();
            if others > 0 {
                sub.push(format!(
                    "{others} attendee{}",
                    if others == 1 { "" } else { "s" }
                ));
            }
            out.push(EventChoice {
                id: c.id.clone(),
                title: if c.title.trim().is_empty() {
                    "Untitled event".to_owned()
                } else {
                    c.title.clone()
                },
                start: c.start.clone(),
                end: c.end.clone(),
                subtitle: sub.join(" \u{00B7} "),
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Segment selection helpers (`lib/segment-select.ts`)
// ---------------------------------------------------------------------------

/// Whether segments are eligible for voice enrollment (`Track::System` only).
/// Returns `Ok(total_speech_ms)` or `Err(reason)`.
pub fn can_enroll(segments: &[Segment], selected_ids: &BTreeSet<u32>) -> Result<u64, &'static str> {
    if selected_ids.is_empty() {
        return Err("Select at least one segment");
    }
    let mut speech_ms = 0u64;
    let mut found = 0usize;
    for seg in segments {
        if selected_ids.contains(&seg.id) {
            if seg.track == Track::Mic {
                return Err("Your own microphone segments cannot be enrolled as another speaker");
            }
            found += 1;
            speech_ms = speech_ms.saturating_add(seg.t1_ms.saturating_sub(seg.t0_ms));
        }
    }
    if found == 0 {
        return Err("No matching segments selected");
    }
    if speech_ms < 500 {
        return Err("Select at least 0.5 s of speech to enroll");
    }
    Ok(speech_ms)
}

/// Whether the selected segments form a contiguous run of >= 2 segments in transcript order.
pub fn can_merge(segments: &[Segment], selected_ids: &BTreeSet<u32>) -> Option<Vec<u32>> {
    if selected_ids.len() < 2 {
        return None;
    }
    let mut indices = Vec::with_capacity(selected_ids.len());
    let mut ordered_ids = Vec::with_capacity(selected_ids.len());
    for (idx, seg) in segments.iter().enumerate() {
        if selected_ids.contains(&seg.id) {
            indices.push(idx);
            ordered_ids.push(seg.id);
        }
    }
    if indices.len() < 2 {
        return None;
    }
    for w in indices.windows(2) {
        if w[1] != w[0] + 1 {
            return None;
        }
    }
    Some(ordered_ids)
}

/// Toggle one segment id, or select an inclusive range when `shift` is held (`lib/segment-select.ts`).
pub fn toggle_select(
    segments: &[Segment],
    selected: &mut BTreeSet<u32>,
    anchor: &mut Option<u32>,
    seg_id: u32,
    shift: bool,
) {
    if shift {
        if let Some(anc) = *anchor {
            let pos_a = segments.iter().position(|s| s.id == anc);
            let pos_b = segments.iter().position(|s| s.id == seg_id);
            if let (Some(a), Some(b)) = (pos_a, pos_b) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                for seg in &segments[lo..=hi] {
                    selected.insert(seg.id);
                }
                return;
            }
        }
    }
    if !selected.remove(&seg_id) {
        selected.insert(seg_id);
        *anchor = Some(seg_id);
    } else if *anchor == Some(seg_id) {
        *anchor = selected.iter().next_back().copied();
    }
}

// ---------------------------------------------------------------------------
// State / degradation / capture labels
// ---------------------------------------------------------------------------

pub fn state_label(state: &MeetingState) -> &'static str {
    match state {
        MeetingState::Idle => "Idle",
        MeetingState::Starting => "Starting",
        MeetingState::Recording => "Recording",
        MeetingState::Paused => "Paused",
        MeetingState::Stopping => "Stopping",
        MeetingState::Post(PostStage::Transcribing) => "Transcribing",
        MeetingState::Post(PostStage::Diarizing) => "Diarizing",
        MeetingState::Post(PostStage::Aligning) => "Aligning",
        MeetingState::Review => "Review",
        MeetingState::Summarizing => "Summarizing",
        MeetingState::Done => "Done",
        MeetingState::Failed => "Failed",
    }
}

pub fn brief_source_label(source: BriefSource) -> &'static str {
    match source {
        BriefSource::Auto => "auto",
        BriefSource::Tap => "tapped",
        BriefSource::Request => "requested",
        BriefSource::Deeper => "deeper",
        BriefSource::Typed => "typed",
        BriefSource::Cache => "cache",
        BriefSource::Oracle => "oracle",
    }
}

pub fn degradation_label(d: &Degradation) -> String {
    match d {
        Degradation::MicNoAec => "No echo cancellation — headphones recommended".to_owned(),
        Degradation::SttDown(Track::Mic) => "Live mic transcription stopped".to_owned(),
        Degradation::SttDown(Track::System) => "Live system transcription stopped".to_owned(),
        Degradation::ModelDown => "Meeting assistant model unavailable".to_owned(),
        Degradation::DiskLow => "Low disk space (< 500 MB free)".to_owned(),
        Degradation::NearMaxLength => "Approaching maximum recording length".to_owned(),
        Degradation::PermissionDenied(Permission::Microphone) => {
            "Microphone permission denied".to_owned()
        }
        Degradation::PermissionDenied(Permission::AudioCapture) => {
            "System audio permission denied".to_owned()
        }
        Degradation::NoNote => "Meeting note unavailable".to_owned(),
        Degradation::DiarizationDown => {
            "Live speaker labels unavailable (post-pass will diarize)".to_owned()
        }
        Degradation::SystemAudioFallback { reason, .. } => format!(
            "Recording all system audio (app tap fallback: {})",
            capture_fault_label(*reason)
        ),
    }
}

pub fn capture_fault_label(f: CaptureFault) -> &'static str {
    match f {
        CaptureFault::Stalled => "audio stream stalled",
        CaptureFault::Silent => "track silent",
        CaptureFault::PermissionDenied => "permission denied",
        CaptureFault::Failed => "stream failed",
    }
}

/// Build an alert banner message if either mic or system capture health is degraded/lost/recovering.
pub fn capture_warning_message(cap: &CaptureStatus) -> Option<(bool, String)> {
    let mut parts = Vec::new();
    let mut severe = false;
    for (label, health) in [("Microphone", &cap.mic), ("System audio", &cap.system)] {
        match health {
            CaptureHealth::Ok => {}
            CaptureHealth::Recovering { reason, .. } => {
                parts.push(format!(
                    "{label} recovering ({})",
                    capture_fault_label(*reason)
                ));
            }
            CaptureHealth::Lost { reason, .. } => {
                severe = true;
                parts.push(format!("{label} lost ({})", capture_fault_label(*reason)));
            }
            CaptureHealth::Degraded { reason } => {
                parts.push(format!(
                    "{label} degraded ({})",
                    capture_fault_label(*reason)
                ));
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some((severe, parts.join(" \u{00B7} ")))
    }
}

/// Collect sorted unique project names from the sidebar picker store + meetings list.
pub fn all_project_names(s: &State) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in &s.pickers.projects {
        if !p.name.trim().is_empty() {
            set.insert(p.name.clone());
        }
    }
    for m in &s.viewers.meetings.meetings {
        if let Some(p) = &m.project {
            if !p.trim().is_empty() {
                set.insert(p.clone());
            }
        }
    }
    set.into_iter().collect()
}

/// Export a meeting's summary + transcript as clean markdown (`Actions` Export / Copy / Send to chat).
pub fn format_meeting_markdown(
    manifest: &MeetingManifest,
    summary: Option<&str>,
    transcript: Option<&MeetingTranscript>,
) -> String {
    let title = manifest
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| manifest.event.as_ref().map(|e| e.title.as_str()))
        .unwrap_or(&manifest.id);
    let mut out = String::new();
    out.push_str(&format!("# {title}\n\n"));
    out.push_str(&format!(
        "- Started: {}\n",
        format_local_datetime(&manifest.started_at)
    ));
    if let Some(dur) = manifest.duration_ms {
        out.push_str(&format!("- Duration: {}\n", format_duration(Some(dur))));
    }
    if let Some(proj) = &manifest.project {
        out.push_str(&format!("- Project: {proj}\n"));
    }
    if let Some(sum) = summary.filter(|s| !s.trim().is_empty()) {
        out.push_str("\n## Summary\n\n");
        out.push_str(sum.trim());
        out.push('\n');
    }
    if let Some(tr) = transcript {
        if !tr.segments.is_empty() {
            let names: BTreeMap<&str, &str> = tr
                .speakers
                .iter()
                .map(|sp| (sp.id.as_str(), sp.name.as_str()))
                .collect();
            out.push_str("\n## Transcript\n\n");
            for seg in &tr.segments {
                let sp = names.get(seg.speaker.as_str()).copied().unwrap_or(&seg.speaker);
                out.push_str(&format!(
                    "- **[{}]** *{}*: {}\n",
                    hhmmss(seg.t0_ms),
                    sp,
                    seg.text.trim()
                ));
            }
        }
    }
    out
}

/// Attach a meeting reference to the active chat composer and navigate to chat.
pub fn attach_meeting_to_chat(s: &mut State, meeting_id: &str, title: &str, meta: &str, tx: &mut Tx) {
    s.attach.add_ref(AttachRef {
        kind: AttachKind::Meeting,
        id: meeting_id.to_owned(),
        title: title.to_owned(),
        meta: meta.to_owned(),
    });
    push_toast(s, NoticeKind::Info, format!("Attached \"{title}\" to chat"));
    if matches!(s.route, Route::View(_)) {
        crate::app::navigate(s, Route::NewChat, tx);
    }
}

/// Show a transient status toast via `status::store::push_notice`.
pub fn push_toast(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    let now = wall_now_ms();
    push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind,
            text: text.into(),
            detail: None,
            created_ms: now,
            expires_ms: Some(now + 4000),
            action_label: None,
            cancel_label: None,
        },
    );
}

// ---------------------------------------------------------------------------
// RPC fetchers
// ---------------------------------------------------------------------------

pub fn fetch_status(s: &mut State) {
    s.rpc.call::<methods::MeetingStatus>((), |s, res, tx| {
        if let Ok(st) = res {
            let m = &mut s.viewers.meetings;
            let live_id = st.meeting.clone();
            let was_id = m.active_meeting.clone();
            m.live_state = st.state.clone();
            m.active_meeting = st.meeting.clone();
            m.active_session = st.session.clone();
            m.elapsed_ms = st.elapsed_ms;
            m.elapsed_at_ms = wall_now_ms();
            m.last_tick_sec = st.elapsed_ms / 1000;
            m.degraded = st.degraded.clone();
            m.capture = Some(st.capture.clone());
            m.topics = st.topics.clone();
            m.cursor = st.cursor.clone();
            m.approval_waiting = st.approval_waiting;
            m.supported = st.supported.clone();
            if st.detection.is_some() {
                m.detection = st.detection.clone();
            }
            m.status = Some(st);
            sync_timer(s, tx);
            if let Some(mid) = live_id {
                if was_id.as_deref() != Some(mid.as_str()) {
                    fetch_live_utterances(s, &mid);
                    fetch_meeting_briefs(s, &mid);
                }
            }
        }
    });
}

pub fn fetch_detection(s: &mut State) {
    s.rpc.call::<methods::MeetingDetection>((), |s, res, _tx| {
        if let Ok(det) = res {
            s.viewers.meetings.detection = det;
        }
    });
}

pub fn fetch_list(s: &mut State) {
    s.viewers.meetings.list_loading = true;
    s.viewers.meetings.list_error = None;
    let project_param = match s.viewers.meetings.list_project_filter.as_str() {
        "__all__" | "__unfiled__" => None,
        other => Some(other.to_owned()),
    };
    s.rpc
        .call::<methods::MeetingList>((Some(200), project_param), |s, res, _tx| {
            let m = &mut s.viewers.meetings;
            m.list_loading = false;
            m.list_loaded = true;
            match res {
                Ok(list) => {
                    m.meetings = list;
                    m.list_error = None;
                }
                Err(e) => {
                    m.list_error = Some(e.message);
                }
            }
        });
}

pub fn fetch_meeting_bundle(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    s.viewers.meetings.detail_loading.insert(mid.clone());
    s.viewers.meetings.detail_errors.remove(&mid);
    fetch_meeting(s, &mid);
    fetch_meeting_briefs(s, &mid);
    fetch_live_utterances(s, &mid);
}

pub fn fetch_meeting(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    let mid_cb = mid.clone();
    s.rpc
        .call::<methods::MeetingGet>((mid,), move |s, res, tx| {
            s.viewers.meetings.detail_loading.remove(&mid_cb);
            match res {
                Ok(manifest) => {
                    let st = manifest.state.clone();
                    let session_id = manifest.session.clone();
                    let note_id = manifest.note.clone();
                    s.viewers.meetings.manifests.insert(mid_cb.clone(), manifest);
                    s.viewers.meetings.detail_errors.remove(&mid_cb);
                    if !session_id.is_empty() {
                        crate::session::ensure_loaded(s, &session_id);
                    }
                    if let Some(ref nid) = note_id
                        && !nid.is_empty()
                    {
                        crate::doc_sync::ensure_open(s, nid, tx);
                    }
                    // Fetch transcript + summary for post-recording states.
                    if matches!(
                        st,
                        MeetingState::Review | MeetingState::Summarizing | MeetingState::Done
                    ) {
                        fetch_transcript(s, &mid_cb);
                        if matches!(st, MeetingState::Done | MeetingState::Review) {
                            fetch_summary(s, &mid_cb);
                        }
                    }
                }
                Err(e) => {
                    s.viewers.meetings.detail_errors.insert(mid_cb, e.message);
                }
            }
        });
}

pub fn fetch_transcript(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    let mid_cb = mid.clone();
    s.rpc
        .call::<methods::MeetingTranscript>((mid,), move |s, res, _tx| {
            if let Ok(tr) = res {
                s.viewers.meetings.transcripts.insert(mid_cb, tr);
                s.viewers.meetings.bump_review();
            }
        });
}

pub fn fetch_summary(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    let mid_cb = mid.clone();
    s.rpc
        .call::<methods::MeetingSummary>((mid,), move |s, res, _tx| {
            if let Ok(md) = res {
                if !md.trim().is_empty() {
                    s.viewers.meetings.summaries.insert(mid_cb, md);
                }
            }
        });
}

pub fn fetch_meeting_briefs(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    let mid_cb = mid.clone();
    s.rpc
        .call::<methods::MeetingBriefs>((mid,), move |s, res, _tx| {
            if let Ok(list) = res {
                if s.viewers.meetings.active_meeting.as_deref() == Some(mid_cb.as_str()) {
                    s.viewers.meetings.briefs = list.clone();
                }
                s.viewers.meetings.meeting_briefs.insert(mid_cb, list);
            }
        });
}

pub fn fetch_live_utterances(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    let mid_cb = mid.clone();
    s.rpc
        .call::<methods::MeetingLive>((mid,), move |s, res, _tx| {
            if let Ok(list) = res {
                if s.viewers.meetings.active_meeting.as_deref() == Some(mid_cb.as_str()) {
                    s.viewers.meetings.utterances = list.clone();
                }
                s.viewers.meetings.live_logs.insert(mid_cb, list);
            }
        });
}

pub fn fetch_speakers(s: &mut State) {
    s.viewers.meetings.speakers_loaded = true;
    s.rpc.call::<methods::MeetingSpeakers>((), |s, res, _tx| {
        if let Ok(list) = res {
            s.viewers.meetings.speakers = list;
        }
    });
}

pub fn fetch_suggestions(s: &mut State, meeting_id: &str) {
    let mid = meeting_id.to_owned();
    s.viewers.meetings.suggestions_loading.insert(mid.clone());
    let mid_cb = mid.clone();
    s.rpc
        .call::<methods::MeetingSuggestSpeakers>((mid,), move |s, res, _tx| {
            s.viewers.meetings.suggestions_loading.remove(&mid_cb);
            match res {
                Ok(list) => {
                    let count = list.len();
                    s.viewers.meetings.suggestions.insert(mid_cb, list);
                    if count == 0 {
                        push_toast(s, NoticeKind::Info, "No speaker name suggestions found");
                    }
                }
                Err(e) => {
                    s.viewers.meetings.review_error = Some(e.message);
                }
            }
        });
}

pub fn fetch_processes(s: &mut State) {
    s.viewers.meetings.processes_loading = true;
    s.rpc.call::<methods::MeetingProcesses>((), |s, res, _tx| {
        s.viewers.meetings.processes_loading = false;
        if let Ok(list) = res {
            s.viewers.meetings.processes = list;
        }
    });
}

pub fn fetch_permissions(s: &mut State) {
    s.rpc.call::<methods::MeetingPermissions>((), |s, res, _tx| {
        if let Ok(p) = res {
            s.viewers.meetings.permissions = Some(p);
        }
    });
}

pub fn fetch_templates(s: &mut State) {
    s.rpc.call::<methods::MeetingTemplates>((), |s, res, _tx| {
        if let Ok(list) = res {
            s.viewers.meetings.templates = list;
        }
    });
}

pub fn fetch_settings(s: &mut State) {
    s.rpc.call::<methods::MeetingSettingsGet>((), |s, res, _tx| {
        if let Ok(cfg) = res {
            let m = &mut s.viewers.meetings;
            if !m.settings_loaded {
                if m.start_project.is_none() {
                    m.start_project = cfg.project.clone();
                }
                if m.start_model.is_none() {
                    m.start_model = cfg.model.clone();
                }
                if m.start_effort.is_none() {
                    m.start_effort = cfg.effort.clone();
                }
                if m.start_template.is_none() && !cfg.template.is_empty() {
                    m.start_template = Some(cfg.template.clone());
                }
                m.settings_loaded = true;
            }
            m.settings = Some(cfg);
        }
    });
}

pub fn fetch_calendar_events_for_start(s: &mut State) {
    let now = wall_now_ms() as i64;
    let from = format_rfc3339_utc(now - 30 * 60_000);
    let to = format_rfc3339_utc(now + 4 * 3600_000);
    s.viewers.meetings.calendar_error = None;
    s.rpc
        .call::<methods::CalendarEvents>((from, to), |s, res, _tx| {
            let m = &mut s.viewers.meetings;
            m.calendar_loaded = true;
            match res {
                Ok(list) => {
                    m.calendar_events = list;
                    m.calendar_error = None;
                }
                Err(e) => {
                    m.calendar_error = Some(e.message);
                }
            }
        });
}

pub fn fetch_event_switcher_candidates(s: &mut State, anchor_iso: Option<&str>, cache_key: &str) {
    if s.viewers.meetings.switcher_loading
        || s.viewers.meetings.switcher_loaded_key.as_deref() == Some(cache_key)
    {
        return;
    }
    let center = anchor_iso
        .and_then(parse_rfc3339_ms)
        .unwrap_or_else(|| wall_now_ms() as i64);
    let from = format_rfc3339_utc(center - 2 * 3600_000);
    let to = format_rfc3339_utc(center + 4 * 3600_000);
    s.viewers.meetings.switcher_loading = true;
    s.viewers.meetings.switcher_error = None;
    let ck = cache_key.to_owned();
    s.rpc
        .call::<methods::CalendarEvents>((from, to), move |s, res, _tx| {
            let m = &mut s.viewers.meetings;
            m.switcher_loading = false;
            match res {
                Ok(list) => {
                    m.switcher_candidates = list;
                    m.switcher_error = None;
                    m.switcher_loaded_key = Some(ck);
                }
                Err(e) => {
                    m.switcher_error = Some(e.message);
                }
            }
        });
}

pub fn fetch_cached_briefs(s: &mut State) {
    let q = s.viewers.meetings.brief_query.trim().to_owned();
    let tag = s.viewers.meetings.brief_tag_filter.clone();
    s.viewers.meetings.cached_briefs_loading = true;
    s.viewers.meetings.cached_briefs_error = None;

    if q.chars().count() >= 2 {
        s.rpc
            .call::<methods::BriefSearch>((q, Some(100)), |s, res, _tx| {
                let m = &mut s.viewers.meetings;
                m.cached_briefs_loading = false;
                m.cached_briefs_loaded = true;
                match res {
                    Ok(mut list) => {
                        if let Some(ref tf) = m.brief_tag_filter {
                            list.retain(|b| b.tags.iter().any(|t| t == tf));
                        }
                        m.cached_briefs = list;
                        m.cached_briefs_error = None;
                    }
                    Err(e) => {
                        m.cached_briefs_error = Some(e.message);
                    }
                }
            });
    } else {
        s.rpc
            .call::<methods::BriefList>((tag, Some(200)), |s, res, _tx| {
                let m = &mut s.viewers.meetings;
                m.cached_briefs_loading = false;
                m.cached_briefs_loaded = true;
                match res {
                    Ok(list) => {
                        m.cached_briefs = list;
                        m.cached_briefs_error = None;
                    }
                    Err(e) => {
                        m.cached_briefs_error = Some(e.message);
                    }
                }
            });
    }
}

pub fn fetch_brief_tags(s: &mut State) {
    s.rpc.call::<methods::BriefTags>((), |s, res, _tx| {
        if let Ok(tags) = res {
            s.viewers.meetings.brief_tags = tags;
        }
    });
}

// ---------------------------------------------------------------------------
// RPC mutations
// ---------------------------------------------------------------------------

pub fn start_meeting_from_form(s: &mut State, host: ViewHost) {
    let m = &mut s.viewers.meetings;
    if m.start_busy {
        return;
    }
    m.start_busy = true;
    m.start_error = None;

    let title = m.start_title_edit.text.trim().to_owned();
    let context = m.start_context_edit.text.trim().to_owned();
    let req = StartMeeting {
        consent: Some(true),
        title: if title.is_empty() { None } else { Some(title) },
        context: if context.is_empty() {
            None
        } else {
            Some(context)
        },
        process: m.start_process_pid,
        project: m.start_project.clone(),
        event: m.start_event_id.clone(),
        session_model: m.start_model.clone(),
        session_effort: if m.start_model.is_some() {
            m.start_effort.clone()
        } else {
            None
        },
        template: m.start_template.clone(),
        memory: m.start_memory,
        source: Some(if let Some(ev) = &m.start_event_id {
            MeetingSource::Calendar { event: ev.clone() }
        } else {
            MeetingSource::Manual
        }),
    };

    s.rpc
        .call::<methods::MeetingStart>((req,), move |s, res, tx| {
            s.viewers.meetings.start_busy = false;
            match res {
                Ok(started) => {
                    s.viewers.meetings.start_title.clear();
                    s.viewers.meetings.start_title_edit.clear();
                    s.viewers.meetings.start_context_edit.clear();
                    s.viewers.meetings.start_event_id = None;
                    s.viewers.meetings.active_meeting = Some(started.meeting.clone());
                    s.viewers.meetings.active_session = Some(started.session.clone());
                    s.viewers.meetings.live_state = MeetingState::Recording;
                    s.viewers.meetings.elapsed_ms = 0;
                    s.viewers.meetings.elapsed_at_ms = wall_now_ms();
                    sync_timer(s, tx);
                    fetch_list(s);
                    let path = format!("/meetings/{}", started.meeting);
                    navigate_in_host(s, &host, &path, tx);
                }
                Err(e) => {
                    s.viewers.meetings.start_error = Some(e.message);
                }
            }
        });
}

pub fn start_meeting_from_detection(s: &mut State, host: ViewHost) {
    let Some(det) = s.viewers.meetings.detection.clone() else {
        return;
    };
    if s.viewers.meetings.detection_busy {
        return;
    }
    s.viewers.meetings.detection_busy = true;
    s.viewers.meetings.detection_error = None;
    let req = StartMeeting {
        consent: Some(true),
        process: Some(det.app.pid),
        project: det.project.clone(),
        event: det.event.as_ref().map(|e| e.event.id.clone()),
        title: det.event.as_ref().map(|e| e.event.title.clone()),
        source: Some(MeetingSource::Detected {
            app_id: det.app_id.clone(),
        }),
        ..StartMeeting::default()
    };
    s.rpc
        .call::<methods::MeetingStart>((req,), move |s, res, tx| {
            s.viewers.meetings.detection_busy = false;
            match res {
                Ok(started) => {
                    s.viewers.meetings.detection = None;
                    s.viewers.meetings.active_meeting = Some(started.meeting.clone());
                    s.viewers.meetings.active_session = Some(started.session.clone());
                    s.viewers.meetings.live_state = MeetingState::Recording;
                    s.viewers.meetings.elapsed_ms = 0;
                    s.viewers.meetings.elapsed_at_ms = wall_now_ms();
                    sync_timer(s, tx);
                    fetch_list(s);
                    let path = format!("/meetings/{}", started.meeting);
                    navigate_in_host(s, &host, &path, tx);
                }
                Err(e) => {
                    s.viewers.meetings.detection_error = Some(e.message);
                }
            }
        });
}

pub fn dismiss_detection(s: &mut State, app_id: String, never: bool) {
    s.viewers.meetings.detection_busy = true;
    s.rpc
        .call::<methods::MeetingDetectionDismiss>((app_id, never), |s, res, _tx| {
            s.viewers.meetings.detection_busy = false;
            match res {
                Ok(()) => {
                    s.viewers.meetings.detection = None;
                    s.viewers.meetings.detection_error = None;
                }
                Err(e) => {
                    s.viewers.meetings.detection_error = Some(e.message);
                }
            }
        });
}

pub fn set_detection_event(s: &mut State, event_id: Option<String>) {
    s.rpc
        .call::<methods::MeetingDetectionSetEvent>((event_id,), |s, res, _tx| {
            if let Ok(det) = res {
                s.viewers.meetings.detection = det;
            }
        });
}

pub fn pause_meeting(s: &mut State, tx: &mut Tx) {
    // Freeze elapsed clock immediately and cancel timer on pause.
    let elapsed = s.viewers.meetings.current_elapsed_ms();
    s.viewers.meetings.elapsed_ms = elapsed;
    s.viewers.meetings.elapsed_at_ms = wall_now_ms();
    s.viewers.meetings.live_state = MeetingState::Paused;
    sync_timer(s, tx);
    s.rpc.call::<methods::MeetingPause>((), |s, res, tx| {
        if let Err(e) = res {
            push_toast(s, NoticeKind::Error, format!("Pause failed: {}", e.message));
            fetch_status(s);
        }
        sync_timer(s, tx);
    });
}

pub fn resume_meeting(s: &mut State, tx: &mut Tx) {
    s.viewers.meetings.elapsed_at_ms = wall_now_ms();
    s.viewers.meetings.live_state = MeetingState::Recording;
    sync_timer(s, tx);
    s.rpc.call::<methods::MeetingResume>((), |s, res, tx| {
        if let Err(e) = res {
            push_toast(s, NoticeKind::Error, format!("Resume failed: {}", e.message));
            fetch_status(s);
        }
        sync_timer(s, tx);
    });
}

pub fn stop_meeting(s: &mut State, tx: &mut Tx) {
    let elapsed = s.viewers.meetings.current_elapsed_ms();
    s.viewers.meetings.elapsed_ms = elapsed;
    s.viewers.meetings.elapsed_at_ms = wall_now_ms();
    s.viewers.meetings.live_state = MeetingState::Stopping;
    s.viewers.meetings.release_prompt = None;
    s.viewers.meetings.release_busy = false;
    sync_timer(s, tx);
    s.rpc.call::<methods::MeetingStop>((), |s, res, tx| {
        if let Err(e) = res {
            push_toast(s, NoticeKind::Error, format!("Stop failed: {}", e.message));
            fetch_status(s);
        } else {
            fetch_list(s);
        }
        sync_timer(s, tx);
    });
}

pub fn delete_meeting(s: &mut State, meeting_id: String, navigate_after: Option<ViewHost>) {
    s.viewers.meetings.list_deleting = true;
    s.viewers.meetings.detail_action_busy = Some("delete".to_owned());
    let mid_cb = meeting_id.clone();
    s.rpc
        .call::<methods::MeetingDelete>((meeting_id,), move |s, res, tx| {
            let m = &mut s.viewers.meetings;
            m.list_deleting = false;
            m.list_delete_target = None;
            m.detail_delete_confirm = None;
            m.detail_action_busy = None;
            match res {
                Ok(()) => {
                    m.meetings.retain(|row| row.id != mid_cb);
                    m.manifests.remove(&mid_cb);
                    m.transcripts.remove(&mid_cb);
                    m.summaries.remove(&mid_cb);
                    m.meeting_briefs.remove(&mid_cb);
                    m.live_logs.remove(&mid_cb);
                    push_toast(s, NoticeKind::Done, "Meeting deleted");
                    if let Some(host) = navigate_after {
                        navigate_in_host(s, &host, "/meetings", tx);
                    }
                }
                Err(e) => {
                    push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Delete failed: {}", e.message),
                    );
                }
            }
        });
}

pub fn set_meeting_project(s: &mut State, meeting_id: String, project: Option<String>) {
    let mid_cb = meeting_id.clone();
    s.rpc
        .call::<methods::MeetingSetProject>((meeting_id, project), move |s, res, _tx| match res {
            Ok(manifest) => {
                let proj = manifest.project.clone();
                s.viewers.meetings.manifests.insert(mid_cb.clone(), manifest);
                if let Some(row) = s
                    .viewers
                    .meetings
                    .meetings
                    .iter_mut()
                    .find(|r| r.id == mid_cb)
                {
                    row.project = proj;
                }
                s.viewers.meetings.inferred_chip_dismissed.insert(mid_cb);
            }
            Err(e) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Could not set project: {}", e.message),
                );
            }
        });
}

pub fn create_project_and_assign(
    s: &mut State,
    name: String,
    meeting_id: Option<String>,
) {
    let trimmed = name.trim().to_owned();
    if trimmed.is_empty() || s.viewers.meetings.project_chip_creating {
        return;
    }
    s.viewers.meetings.project_chip_creating = true;
    let created_name = trimmed.clone();
    s.rpc.call::<methods::ProjectCreate>(
        (trimmed, None, None, None, None, None),
        move |s, res, _tx| {
            s.viewers.meetings.project_chip_creating = false;
            match res {
                Ok(proj) => {
                    if !s.pickers.projects.iter().any(|p| p.name == proj.name) {
                        s.pickers.projects.push(proj.clone());
                    }
                    if let Some(mid) = meeting_id {
                        set_meeting_project(s, mid, Some(proj.name));
                    } else {
                        s.viewers.meetings.start_project = Some(proj.name);
                    }
                }
                Err(e) => {
                    push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Could not create project \"{created_name}\": {}", e.message),
                    );
                }
            }
        },
    );
}

pub fn set_meeting_event(s: &mut State, meeting_id: String, event_id: Option<String>) {
    let mid_cb = meeting_id.clone();
    s.rpc
        .call::<methods::MeetingSetEvent>((meeting_id, event_id), move |s, res, _tx| match res {
            Ok(manifest) => {
                s.viewers.meetings.manifests.insert(mid_cb, manifest);
            }
            Err(e) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Could not link event: {}", e.message),
                );
            }
        });
}

pub fn set_meeting_speakers_used(s: &mut State, meeting_id: String, used_speakers: bool) {
    let mid_cb = meeting_id.clone();
    s.rpc.call::<methods::MeetingSetSpeakers>(
        (meeting_id, used_speakers),
        move |s, res, _tx| match res {
            Ok(manifest) => {
                s.viewers.meetings.manifests.insert(mid_cb, manifest);
            }
            Err(e) => {
                s.viewers.meetings.review_error = Some(e.message);
            }
        },
    );
}

pub fn edit_transcript(s: &mut State, meeting_id: String, ops: Vec<EditOp>) {
    s.viewers.meetings.review_busy = true;
    s.viewers.meetings.review_error = None;
    let is_reviewed = ops.iter().any(|op| matches!(op, EditOp::Reviewed));
    let mid_cb = meeting_id.clone();
    s.rpc
        .call::<methods::MeetingEdit>((meeting_id, ops), move |s, res, _tx| {
            s.viewers.meetings.review_busy = false;
            match res {
                Ok(tr) => {
                    s.viewers.meetings.transcripts.insert(mid_cb.clone(), tr);
                    s.viewers.meetings.review_selected.clear();
                    s.viewers.meetings.review_anchor = None;
                    s.viewers.meetings.review_editing_seg = None;
                    s.viewers.meetings.review_words_seg = None;
                    s.viewers.meetings.review_renaming_speaker = None;
                    s.viewers.meetings.review_enrolling_speaker = None;
                    s.viewers.meetings.bump_review();
                    if is_reviewed {
                        fetch_meeting(s, &mid_cb);
                        push_toast(s, NoticeKind::Done, "Transcript marked reviewed");
                    }
                }
                Err(e) => {
                    s.viewers.meetings.review_error = Some(e.message);
                }
            }
        });
}

pub fn enroll_segments(
    s: &mut State,
    meeting_id: String,
    segments: Vec<u32>,
    target: EnrollTarget,
    from_dialog: bool,
) {
    if from_dialog {
        s.viewers.meetings.enroll_busy = true;
        s.viewers.meetings.enroll_error = None;
    } else {
        s.viewers.meetings.review_busy = true;
        s.viewers.meetings.review_error = None;
    }
    let mid_cb = meeting_id.clone();
    s.rpc.call::<methods::MeetingSpeakerEnroll>(
        (meeting_id, segments, target),
        move |s, res, _tx| {
            s.viewers.meetings.enroll_busy = false;
            s.viewers.meetings.review_busy = false;
            match res {
                Ok(enrolled) => {
                    let pname = enrolled.profile.name.clone();
                    let used = format_speech_ms(enrolled.speech_ms);
                    s.viewers
                        .meetings
                        .transcripts
                        .insert(mid_cb.clone(), enrolled.transcript);
                    if let Some(existing) = s
                        .viewers
                        .meetings
                        .speakers
                        .iter_mut()
                        .find(|p| p.id == enrolled.profile.id)
                    {
                        *existing = enrolled.profile;
                    } else {
                        s.viewers.meetings.speakers.push(enrolled.profile);
                    }
                    s.viewers.meetings.enroll_open = false;
                    s.viewers.meetings.enroll_conflict = None;
                    s.viewers.meetings.enroll_error = None;
                    s.viewers.meetings.review_selected.clear();
                    s.viewers.meetings.review_anchor = None;
                    s.viewers.meetings.bump_review();
                    push_toast(s, NoticeKind::Done, format!("Enrolled {pname} ({used})"));
                }
                Err(e) => {
                    if from_dialog {
                        // Detect duplicate-name conflict to offer "Add to <Name> instead".
                        let typed = s.viewers.meetings.enroll_name.text.trim().to_lowercase();
                        let conflict = s
                            .viewers
                            .meetings
                            .speakers
                            .iter()
                            .find(|p| p.name.trim().to_lowercase() == typed)
                            .cloned();
                        if conflict.is_some() {
                            s.viewers.meetings.enroll_conflict = conflict;
                        } else {
                            s.viewers.meetings.enroll_error = Some(e.message);
                        }
                    } else {
                        s.viewers.meetings.review_error = Some(e.message);
                    }
                }
            }
        },
    );
}

pub fn summarize_meeting(s: &mut State, meeting_id: String) {
    s.viewers.meetings.detail_action_busy = Some("summarize".to_owned());
    let mid_cb = meeting_id.clone();
    s.rpc
        .call::<methods::MeetingSummarize>((meeting_id,), move |s, res, _tx| {
            s.viewers.meetings.detail_action_busy = None;
            match res {
                Ok(()) => {
                    if let Some(mf) = s.viewers.meetings.manifests.get_mut(&mid_cb) {
                        mf.state = MeetingState::Summarizing;
                    }
                    push_toast(s, NoticeKind::Info, "Summarizing meeting…");
                }
                Err(e) => {
                    push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Summarize failed: {}", e.message),
                    );
                }
            }
        });
}

pub fn retry_post_pipeline(s: &mut State, meeting_id: String) {
    s.viewers.meetings.detail_action_busy = Some("retry".to_owned());
    s.viewers.meetings.detail_rerun_confirm = None;
    let mid_cb = meeting_id.clone();
    s.rpc
        .call::<methods::MeetingPostRetry>((meeting_id,), move |s, res, _tx| {
            s.viewers.meetings.detail_action_busy = None;
            match res {
                Ok(()) => {
                    if let Some(mf) = s.viewers.meetings.manifests.get_mut(&mid_cb) {
                        mf.state = MeetingState::Post(PostStage::Transcribing);
                        mf.failure = None;
                    }
                    push_toast(s, NoticeKind::Info, "Post-processing pipeline restarted");
                }
                Err(e) => {
                    push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Pipeline restart failed: {}", e.message),
                    );
                }
            }
        });
}

pub fn send_live_request(s: &mut State) {
    let text = s.viewers.meetings.request_edit.text.trim().to_owned();
    if text.is_empty() || s.viewers.meetings.request_busy {
        return;
    }
    s.viewers.meetings.request_busy = true;
    s.viewers.meetings.request_draft = text.clone();
    s.rpc
        .call::<methods::MeetingRequest>((text,), |s, res, _tx| {
            s.viewers.meetings.request_busy = false;
            match res {
                Ok(()) => {
                    s.viewers.meetings.request_edit.clear();
                    s.viewers.meetings.request_draft.clear();
                }
                Err(e) => {
                    push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Request failed: {}", e.message),
                    );
                }
            }
        });
}

/// Padding on each side of a segment clip so clipped boundary consonants are heard (`PAD_MS` in `lib/segment-audio.ts`).
const SEGMENT_AUDIO_PAD_MS: u64 = 150;

struct SegmentAudioPlayer {
    seq: u64,
    child: Option<Child>,
    temp_path: Option<PathBuf>,
}

static SEGMENT_PLAYER: OnceLock<Mutex<SegmentAudioPlayer>> = OnceLock::new();

fn segment_player() -> &'static Mutex<SegmentAudioPlayer> {
    SEGMENT_PLAYER.get_or_init(|| {
        Mutex::new(SegmentAudioPlayer {
            seq: 0,
            child: None,
            temp_path: None,
        })
    })
}

fn current_segment_seq() -> u64 {
    segment_player()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .seq
}

fn stop_segment_player_locked(p: &mut SegmentAudioPlayer) {
    p.seq = p.seq.wrapping_add(1);
    if let Some(mut child) = p.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(path) = p.temp_path.take() {
        let _ = std::fs::remove_file(path);
    }
}

/// Stop any active or pending transcript segment audio playback and clean up its temp file.
pub fn stop_segment_audio(s: &mut State) {
    {
        let mut p = segment_player().lock().unwrap_or_else(|e| e.into_inner());
        stop_segment_player_locked(&mut p);
    }
    if s.viewers.meetings.review_playing_seg.is_some()
        || s.viewers.meetings.review_playing_loading.is_some()
    {
        s.viewers.meetings.review_playing_seg = None;
        s.viewers.meetings.review_playing_loading = None;
        s.viewers.meetings.bump_review();
    }
}

/// Decode `payload` (either an existing local file path or base64 WAV, with optional data-URI
/// header) into a playable path plus whether it is a temporary file that must be removed on stop.
fn prepare_segment_audio_file(payload: &str, seq: u64) -> Result<(PathBuf, bool), String> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Err("empty audio response".to_owned());
    }
    if !trimmed.contains('\n') && !trimmed.contains('\r') && Path::new(trimmed).is_file() {
        return Ok((PathBuf::from(trimmed), false));
    }
    let b64 = if trimmed.starts_with("data:") {
        trimmed
            .split_once(";base64,")
            .map(|(_, rest)| rest)
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let decoded = if b64.bytes().any(|b| b.is_ascii_whitespace()) {
        let compact: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD.decode(&compact)
    } else {
        base64::engine::general_purpose::STANDARD.decode(b64)
    }
    .map_err(|e| format!("invalid audio data: {e}"))?;
    if decoded.is_empty() {
        return Err("empty decoded audio".to_owned());
    }
    let tmp_path = std::env::temp_dir().join(format!(
        "theuth-segment-audio-{}-{seq}.wav",
        std::process::id()
    ));
    std::fs::write(&tmp_path, &decoded)
        .map_err(|e| format!("failed to stage audio file: {e}"))?;
    Ok((tmp_path, true))
}

#[cfg(target_os = "macos")]
fn spawn_segment_audio_child(path: &Path) -> Result<Child, String> {
    Command::new("afplay")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to start afplay: {e}"))
}

#[cfg(not(target_os = "macos"))]
fn spawn_segment_audio_child(path: &Path) -> Result<Child, String> {
    let mut last_err = "no native audio player available".to_owned();
    for bin in ["paplay", "aplay"] {
        match Command::new(bin)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(e) => last_err = format!("failed to start {bin}: {e}"),
        }
    }
    Err(last_err)
}

fn report_segment_audio_error(seq: u64, msg: String) {
    if let Some(handle) = bg::handle() {
        handle.update(move |s, _tx| {
            if current_segment_seq() != seq {
                return;
            }
            s.viewers.meetings.review_playing_loading = None;
            s.viewers.meetings.review_playing_seg = None;
            s.viewers.meetings.bump_review();
            push_toast(
                s,
                NoticeKind::Error,
                format!("Could not play this segment: {msg}"),
            );
        });
    }
}

pub fn request_segment_audio(s: &mut State, meeting_id: String, seg: &Segment) {
    if s.viewers.meetings.review_playing_seg == Some(seg.id)
        || s.viewers.meetings.review_playing_loading == Some(seg.id)
    {
        stop_segment_audio(s);
        return;
    }

    let seq = {
        let mut p = segment_player().lock().unwrap_or_else(|e| e.into_inner());
        stop_segment_player_locked(&mut p);
        p.seq
    };
    let seg_id = seg.id;
    s.viewers.meetings.review_playing_seg = None;
    s.viewers.meetings.review_playing_loading = Some(seg_id);
    s.viewers.meetings.bump_review();

    let p0 = seg.t0_ms.saturating_sub(SEGMENT_AUDIO_PAD_MS);
    let p1 = seg.t1_ms.saturating_add(SEGMENT_AUDIO_PAD_MS);

    s.rpc.call::<methods::MeetingSegmentAudio>(
        (meeting_id, seg.track, p0, p1),
        move |s, res, _tx| {
            if current_segment_seq() != seq {
                return;
            }
            match res {
                Ok(payload) => {
                    let spawned = std::thread::Builder::new()
                        .name("theuth-seg-audio".to_owned())
                        .spawn(move || {
                            if current_segment_seq() != seq {
                                return;
                            }
                            let (play_path, is_temp) =
                                match prepare_segment_audio_file(&payload, seq) {
                                    Ok(v) => v,
                                    Err(err) => {
                                        report_segment_audio_error(seq, err);
                                        return;
                                    }
                                };

                            if rune::is_headless() {
                                if is_temp {
                                    let _ = std::fs::remove_file(&play_path);
                                }
                                if let Some(handle) = bg::handle() {
                                    handle.update(move |s, _tx| {
                                        if current_segment_seq() != seq {
                                            return;
                                        }
                                        s.viewers.meetings.review_playing_loading = None;
                                        s.viewers.meetings.review_playing_seg = None;
                                        s.viewers.meetings.bump_review();
                                    });
                                }
                                return;
                            }

                            if current_segment_seq() != seq {
                                if is_temp {
                                    let _ = std::fs::remove_file(&play_path);
                                }
                                return;
                            }

                            let mut child = match spawn_segment_audio_child(&play_path) {
                                Ok(c) => c,
                                Err(err) => {
                                    if is_temp {
                                        let _ = std::fs::remove_file(&play_path);
                                    }
                                    report_segment_audio_error(seq, err);
                                    return;
                                }
                            };

                            {
                                let mut p =
                                    segment_player().lock().unwrap_or_else(|e| e.into_inner());
                                if p.seq != seq {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    if is_temp {
                                        let _ = std::fs::remove_file(&play_path);
                                    }
                                    return;
                                }
                                p.child = Some(child);
                                p.temp_path = is_temp.then_some(play_path);
                            }

                            if let Some(handle) = bg::handle() {
                                handle.update(move |s, _tx| {
                                    if current_segment_seq() != seq {
                                        return;
                                    }
                                    s.viewers.meetings.review_playing_loading = None;
                                    s.viewers.meetings.review_playing_seg = Some(seg_id);
                                    s.viewers.meetings.bump_review();
                                });
                            }

                            loop {
                                std::thread::sleep(Duration::from_millis(40));
                                let finished = {
                                    let mut p =
                                        segment_player().lock().unwrap_or_else(|e| e.into_inner());
                                    if p.seq != seq {
                                        return;
                                    }
                                    match p.child.as_mut() {
                                        Some(child) => match child.try_wait() {
                                            Ok(Some(_status)) => {
                                                p.child = None;
                                                if let Some(tmp) = p.temp_path.take() {
                                                    let _ = std::fs::remove_file(tmp);
                                                }
                                                true
                                            }
                                            Ok(None) => false,
                                            Err(_) => {
                                                if let Some(mut c) = p.child.take() {
                                                    let _ = c.kill();
                                                    let _ = c.wait();
                                                }
                                                if let Some(tmp) = p.temp_path.take() {
                                                    let _ = std::fs::remove_file(tmp);
                                                }
                                                true
                                            }
                                        },
                                        None => true,
                                    }
                                };
                                if finished {
                                    if let Some(handle) = bg::handle() {
                                        handle.update(move |s, _tx| {
                                            if current_segment_seq() == seq
                                                && s.viewers.meetings.review_playing_seg
                                                    == Some(seg_id)
                                            {
                                                s.viewers.meetings.review_playing_seg = None;
                                                s.viewers.meetings.bump_review();
                                            }
                                        });
                                    }
                                    return;
                                }
                            }
                        });
                    if let Err(e) = spawned {
                        s.viewers.meetings.review_playing_loading = None;
                        s.viewers.meetings.review_playing_seg = None;
                        s.viewers.meetings.bump_review();
                        push_toast(
                            s,
                            NoticeKind::Error,
                            format!("Could not play this segment: {e}"),
                        );
                    }
                }
                Err(e) => {
                    s.viewers.meetings.review_playing_loading = None;
                    s.viewers.meetings.review_playing_seg = None;
                    s.viewers.meetings.bump_review();
                    push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Could not play this segment: {}", e.message),
                    );
                }
            }
        },
    );
}

pub fn save_brief_from_editor(s: &mut State) {
    let m = &mut s.viewers.meetings;
    if m.brief_editor_busy {
        return;
    }
    let title = m.brief_editor_title.text.trim().to_owned();
    let bullets: Vec<String> = m
        .brief_editor_bullets
        .text
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '\u{2022}']).trim())
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    let aliases: Vec<String> = m
        .brief_editor_aliases
        .text
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .collect();
    let tags: Vec<String> = m
        .brief_editor_tags
        .text
        .split(',')
        .map(|t| t.trim().trim_start_matches('#').trim())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();

    if title.is_empty() {
        m.brief_editor_error = Some("Title is required.".to_owned());
        return;
    }
    if bullets.is_empty() {
        m.brief_editor_error = Some("Add at least one bullet.".to_owned());
        return;
    }
    let aliases = if aliases.is_empty() {
        vec![title.clone()]
    } else {
        aliases
    };

    let put = CachedBriefPut {
        id: m.editing_brief_id.clone(),
        title,
        bullets,
        aliases,
        tags: Some(tags),
    };
    m.brief_editor_busy = true;
    m.brief_editor_error = None;

    s.rpc
        .call::<methods::BriefPut>((put,), |s, res, _tx| {
            let m = &mut s.viewers.meetings;
            m.brief_editor_busy = false;
            match res {
                Ok(saved) => {
                    if let Some(slot) = m.cached_briefs.iter_mut().find(|b| b.id == saved.id) {
                        *slot = saved;
                    } else {
                        m.cached_briefs.insert(0, saved);
                    }
                    m.brief_editor_open = false;
                    m.editing_brief_id = None;
                    m.brief_editor_error = None;
                    fetch_brief_tags(s);
                    push_toast(s, NoticeKind::Done, "Brief saved");
                }
                Err(e) => {
                    m.brief_editor_error = Some(e.message);
                }
            }
        });
}

pub fn delete_cached_brief(s: &mut State, brief_id: String) {
    let bid_cb = brief_id.clone();
    s.rpc
        .call::<methods::BriefDelete>((brief_id,), move |s, res, _tx| match res {
            Ok(()) => {
                s.viewers
                    .meetings
                    .cached_briefs
                    .retain(|b| b.id != bid_cb);
                fetch_brief_tags(s);
                push_toast(s, NoticeKind::Done, "Brief deleted");
            }
            Err(e) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Delete brief failed: {}", e.message),
                );
            }
        });
}

/// Open the BriefEditor modal either blank (new brief) or prefilled from an existing `CachedBrief`.
pub fn open_brief_editor(s: &mut State, brief: Option<&CachedBrief>) {
    let m = &mut s.viewers.meetings;
    m.brief_editor_error = None;
    m.brief_editor_busy = false;
    m.brief_editor_open = true;
    match brief {
        Some(b) => {
            m.editing_brief_id = Some(b.id.clone());
            m.brief_editor_title.replace_text(&b.title);
            m.brief_editor_bullets.replace_text(&b.bullets.join("\n"));
            m.brief_editor_aliases.replace_text(&b.aliases.join(", "));
            m.brief_editor_tags.replace_text(&b.tags.join(", "));
        }
        None => {
            m.editing_brief_id = None;
            m.brief_editor_title.clear();
            m.brief_editor_bullets.clear();
            m.brief_editor_aliases.clear();
            m.brief_editor_tags.clear();
        }
    }
}

/// Open the EnrollDialog modal for a set of segment ids.
pub fn open_enroll_dialog(
    s: &mut State,
    meeting_id: &str,
    segments: Vec<u32>,
    speech_ms: u64,
    initial_name: Option<&str>,
) {
    let m = &mut s.viewers.meetings;
    m.enroll_open = true;
    m.enroll_meeting_id = Some(meeting_id.to_owned());
    m.enroll_segments = segments;
    m.enroll_speech_ms = speech_ms;
    m.enroll_name
        .replace_text(initial_name.unwrap_or(""));
    m.enroll_entity.clear();
    m.enroll_busy = false;
    m.enroll_error = None;
    m.enroll_conflict = None;
}

// ---------------------------------------------------------------------------
// Live wire event reducer (`store/meeting.ts`)
// ---------------------------------------------------------------------------

pub fn handle_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    match ev {
        wire::Event::MeetingEvents(me) => handle_meeting_event(s, me),
        wire::Event::MeetingBriefs(be) => match be {
            BriefEvent::BriefChanged { .. } => {
                if s.viewers.meetings.cached_briefs_loaded {
                    fetch_cached_briefs(s);
                    fetch_brief_tags(s);
                }
            }
        },
        wire::Event::MeetingCalendar(ce) => match ce {
            CalendarEvent::SourcesChanged | CalendarEvent::EventKit { .. } => {
                s.viewers.meetings.switcher_loaded_key = None;
                if s.viewers.meetings.calendar_loaded {
                    fetch_calendar_events_for_start(s);
                }
            }
        },
        wire::Event::AgentEvents(ae) => handle_agent_activity(s, ae),
        _ => {}
    }
}

fn handle_meeting_event(s: &mut State, ev: &MeetingEvent) {
    match ev {
        MeetingEvent::Started {
            meeting,
            session,
            ..
        } => {
            let m = &mut s.viewers.meetings;
            m.active_meeting = Some(meeting.clone());
            m.active_session = Some(session.clone());
            m.live_state = MeetingState::Recording;
            m.elapsed_ms = 0;
            m.elapsed_at_ms = wall_now_ms();
            m.last_tick_sec = 0;
            m.utterances.clear();
            m.partial_mic = None;
            m.partial_system = None;
            m.briefs.clear();
            m.topics.clear();
            m.degraded.clear();
            m.oracle_decisions.clear();
            m.oracle_deciding = false;
            m.release_prompt = None;
            m.detection = None;
            fetch_list(s);
            fetch_meeting(s, meeting);
        }
        MeetingEvent::State {
            meeting,
            state,
            degraded,
        } => {
            let m = &mut s.viewers.meetings;
            let now = wall_now_ms();
            if m.active_meeting.as_deref() == Some(meeting.as_str()) || m.active_meeting.is_none() {
                if m.live_state == MeetingState::Recording && *state != MeetingState::Recording {
                    m.elapsed_ms = m.current_elapsed_ms();
                }
                m.elapsed_at_ms = now;
                m.live_state = state.clone();
                m.degraded = degraded.clone();
                if let MeetingState::Post(stage) = state {
                    m.post_stage = Some(*stage);
                }
                if matches!(
                    state,
                    MeetingState::Idle | MeetingState::Done | MeetingState::Failed | MeetingState::Review
                ) {
                    m.mic_rms = 0.0;
                    m.system_rms = 0.0;
                    m.partial_mic = None;
                    m.partial_system = None;
                    m.release_prompt = None;
                }
            }
            if let Some(mf) = m.manifests.get_mut(meeting) {
                mf.state = state.clone();
                mf.degraded = degraded.clone();
            }
            if let Some(row) = m.meetings.iter_mut().find(|r| r.id == *meeting) {
                row.state = state.clone();
            }
            if matches!(
                state,
                MeetingState::Review | MeetingState::Done | MeetingState::Failed
            ) {
                fetch_meeting(s, meeting);
                fetch_list(s);
            }
        }
        MeetingEvent::Level {
            meeting,
            mic_rms,
            system_rms,
        } => {
            let m = &mut s.viewers.meetings;
            if m.active_meeting.as_deref() == Some(meeting.as_str()) {
                m.mic_rms = *mic_rms;
                m.system_rms = *system_rms;
            }
        }
        MeetingEvent::Utterance {
            meeting,
            track,
            t0_ms,
            t1_ms,
            text,
            r#final,
            request,
            speaker,
        } => {
            let u = Utterance {
                request: *request,
                speaker: speaker.clone(),
                t0_ms: *t0_ms,
                t1_ms: *t1_ms,
                text: text.clone(),
                track: *track,
            };
            let m = &mut s.viewers.meetings;
            let is_active = m.active_meeting.as_deref() == Some(meeting.as_str());
            if *r#final {
                if is_active {
                    match track {
                        Track::Mic => m.partial_mic = None,
                        Track::System => m.partial_system = None,
                    }
                    upsert_utterance(&mut m.utterances, u.clone());
                }
                let log = m.live_logs.entry(meeting.clone()).or_default();
                upsert_utterance(log, u);
            } else if is_active {
                match track {
                    Track::Mic => m.partial_mic = Some(u),
                    Track::System => m.partial_system = Some(u),
                }
            }
        }
        MeetingEvent::TopicAdded { meeting, topic } => {
            let m = &mut s.viewers.meetings;
            if m.active_meeting.as_deref() == Some(meeting.as_str()) {
                if let Some(slot) = m.topics.iter_mut().find(|t| t.id == topic.id) {
                    *slot = topic.clone();
                } else {
                    m.topics.push(topic.clone());
                }
            }
        }
        MeetingEvent::TopicRemoved { meeting, topic, .. } => {
            let m = &mut s.viewers.meetings;
            if m.active_meeting.as_deref() == Some(meeting.as_str()) {
                m.topics.retain(|t| t.id != *topic);
            }
        }
        MeetingEvent::Brief { meeting, brief } => {
            let m = &mut s.viewers.meetings;
            if m.active_meeting.as_deref() == Some(meeting.as_str()) {
                if !m.briefs.iter().any(|b| b.id == brief.id) {
                    m.briefs.push(brief.clone());
                }
                m.cursor = Some(brief.id.clone());
            }
            let entry = m.meeting_briefs.entry(meeting.clone()).or_default();
            if !entry.iter().any(|b| b.id == brief.id) {
                entry.push(brief.clone());
            }
        }
        MeetingEvent::Listening { meeting, held } => {
            if s.viewers.meetings.active_meeting.as_deref() == Some(meeting.as_str()) {
                s.viewers.meetings.listening = *held;
            }
        }
        MeetingEvent::ApprovalWaiting { meeting, waiting } => {
            if s.viewers.meetings.active_meeting.as_deref() == Some(meeting.as_str()) {
                s.viewers.meetings.approval_waiting = *waiting;
            }
        }
        MeetingEvent::PostProgress {
            meeting,
            stage,
            pct,
        } => {
            let m = &mut s.viewers.meetings;
            m.post_stage = Some(*stage);
            m.post_pct = *pct;
            if let Some(mf) = m.manifests.get_mut(meeting) {
                mf.state = MeetingState::Post(*stage);
            }
        }
        MeetingEvent::ReviewReady { meeting } => {
            fetch_meeting(s, meeting);
            fetch_transcript(s, meeting);
            fetch_list(s);
        }
        MeetingEvent::Summarized { meeting, title } => {
            if let Some(mf) = s.viewers.meetings.manifests.get_mut(meeting) {
                mf.title = Some(title.clone());
                mf.state = MeetingState::Done;
            }
            if let Some(row) = s
                .viewers
                .meetings
                .meetings
                .iter_mut()
                .find(|r| r.id == *meeting)
            {
                row.title = Some(title.clone());
                row.state = MeetingState::Done;
            }
            fetch_summary(s, meeting);
            fetch_meeting(s, meeting);
        }
        MeetingEvent::Deleted { meeting } => {
            let m = &mut s.viewers.meetings;
            m.meetings.retain(|r| r.id != *meeting);
            m.manifests.remove(meeting);
            m.transcripts.remove(meeting);
            m.summaries.remove(meeting);
            m.meeting_briefs.remove(meeting);
            m.live_logs.remove(meeting);
            if m.active_meeting.as_deref() == Some(meeting.as_str()) {
                m.active_meeting = None;
                m.active_session = None;
                m.live_state = MeetingState::Idle;
            }
        }
        MeetingEvent::OracleDeciding { meeting, .. } => {
            if s.viewers.meetings.active_meeting.as_deref() == Some(meeting.as_str()) {
                s.viewers.meetings.oracle_deciding = true;
            }
        }
        MeetingEvent::OracleDecision { meeting, decision } => {
            let m = &mut s.viewers.meetings;
            if m.active_meeting.as_deref() == Some(meeting.as_str()) {
                m.oracle_deciding = false;
                if let Some(slot) = m
                    .oracle_decisions
                    .iter_mut()
                    .find(|d| d.batch_id == decision.batch_id)
                {
                    *slot = decision.clone();
                } else {
                    m.oracle_decisions.push(decision.clone());
                }
            }
        }
        MeetingEvent::Detected(det) => {
            s.viewers.meetings.detection = Some(det.clone());
            s.viewers.meetings.detection_error = None;
        }
        MeetingEvent::DetectionCleared { app_id, .. } => {
            if s.viewers
                .meetings
                .detection
                .as_ref()
                .is_some_and(|d| d.app_id == *app_id)
            {
                s.viewers.meetings.detection = None;
            }
        }
        MeetingEvent::AppReleased {
            meeting,
            app,
            released_for_s,
        } => {
            s.viewers.meetings.release_prompt = Some(ReleasePrompt {
                meeting: meeting.clone(),
                app: app.clone(),
                released_for_s: *released_for_s,
            });
        }
        MeetingEvent::Upcoming {
            event,
            project,
            brief,
        } => {
            s.viewers.meetings.upcoming = Some(UpcomingPrompt {
                event: event.clone(),
                project: project.clone(),
                brief: brief.clone(),
            });
        }
        MeetingEvent::Capture { meeting, capture } => {
            if s.viewers.meetings.active_meeting.as_deref() == Some(meeting.as_str()) {
                s.viewers.meetings.capture = Some(capture.clone());
            }
        }
    }
}

fn upsert_utterance(list: &mut Vec<Utterance>, u: Utterance) {
    // Live diarization emits a second final event with the same (track, t0_ms) carrying `speaker`.
    if let Some(existing) = list
        .iter_mut()
        .rev()
        .take(32)
        .find(|e| e.track == u.track && e.t0_ms == u.t0_ms)
    {
        *existing = u;
    } else {
        list.push(u);
    }
}

fn handle_agent_activity(s: &mut State, ae: &AgentEvent) {
    let Some(active_sid) = s.viewers.meetings.active_session.as_deref() else {
        return;
    };
    match ae {
        AgentEvent::TurnStarted { session, .. } if session == active_sid => {
            s.viewers.meetings.activity = Some("Thinking…".to_owned());
        }
        AgentEvent::ToolCallPending { session, name, .. }
        | AgentEvent::ToolCallStarted { session, name, .. }
            if session == active_sid =>
        {
            s.viewers.meetings.activity = Some(format!("Using {name}…"));
        }
        AgentEvent::TurnFinished { session, .. } if session == active_sid => {
            s.viewers.meetings.activity = None;
        }
        _ => {}
    }
}
