//! Occasional one-line `<nudge>` listing pending `remind_me_in` timers for the
//! current session, in the style of the `set_status` nudge (`crate::status`).
//!
//! Emitted into the model's context via `Turn::note("nudge", ...)` at turn
//! boundaries (`round == 0`) and every `N` tool calls mid-turn, throttled so an
//! unchanged pending set is never repeated on consecutive model calls.

use chrono::{DateTime, TimeZone, Utc};

/// Maximum number of pending reminders listed in full before `+N more`.
pub const MAX_LISTED: usize = 5;
/// Maximum character length of each reminder's message preview (including `…`).
pub const PREVIEW_MAX: usize = 30;
/// Default tool-call cadence for mid-turn reminder nudges when `status_every` is 0.
pub const DEFAULT_EVERY_TOOL_CALLS: u32 = 8;
/// Minimum model calls between identical reminder nudges so an unchanged set is
/// never repeated on consecutive calls.
pub const MIN_UNCHANGED_CALLS: u32 = 2;
/// Turn boundaries (`round == 0`) skipped while the pending set is unchanged
/// before re-nudging at a turn boundary.
pub const UNCHANGED_TURN_COOLDOWN: u32 = 3;

/// One pending reminder to summarize in a nudge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReminder {
    /// Session-local reminder id (e.g. `r9`).
    pub id: String,
    /// Scheduled fire time, Unix seconds.
    pub fires_at: i64,
    /// Message that will be delivered as `<reminder>`.
    pub message: String,
}

impl From<tools::reminder::PendingReminderView> for PendingReminder {
    fn from(v: tools::reminder::PendingReminderView) -> Self {
        Self {
            id: v.id,
            fires_at: v.fires_at,
            message: v.message,
        }
    }
}

impl From<crate::store::ReminderRow> for PendingReminder {
    fn from(r: crate::store::ReminderRow) -> Self {
        Self {
            id: r.id,
            fires_at: r.fires_at,
            message: r.message,
        }
    }
}

/// Per-session cadence and throttle state for the pending-reminders `<nudge>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReminderNudgeState {
    /// Tool calls since the last reminder nudge (or since `remind_me_in` /
    /// `cancel_reminder` was called).
    pub tool_calls_since: u32,
    /// Model calls since the last reminder nudge.
    pub calls_since_nudge: u32,
    /// Consecutive turn boundaries (`round == 0`) skipped while the pending set
    /// remained identical to [`Self::last_fingerprint`].
    pub unchanged_turns_since: u32,
    /// Sorted `(id, fires_at)` of the pending set at the last emitted nudge.
    /// `None` before the first nudge or once the pending set became empty.
    pub last_fingerprint: Option<Vec<(String, i64)>>,
    /// Round index already processed in the current turn (guards `Round::Retry`).
    pub turn_round_checked: Option<u32>,
}

impl ReminderNudgeState {
    /// Call at the start of each turn (`Turn::drive`).
    pub fn begin_turn(&mut self) {
        self.turn_round_checked = None;
    }

    /// Clear the last-nudged fingerprint after compaction so the agent sees its
    /// pending reminders again in the fresh epoch.
    pub fn on_compacted(&mut self) {
        self.last_fingerprint = None;
        self.unchanged_turns_since = 0;
    }

    /// Account for a completed tool batch (or Python cell's inner calls).
    /// Calling `remind_me_in` or `cancel_reminder` resets the mid-turn counter
    /// so we do not immediately nudge right after the model managed reminders.
    pub fn record_tool_calls(&mut self, counted: u32, touched_reminder: bool) {
        if touched_reminder {
            self.tool_calls_since = 0;
        } else {
            self.tool_calls_since = self.tool_calls_since.saturating_add(counted);
        }
    }

    /// Advance per-round state once per distinct round of the current turn.
    /// Returns `true` when the caller should query pending reminders and invoke
    /// [`Self::evaluate`]; returns `false` on a retried round or an ordinary
    /// mid-turn round below cadence (avoiding unnecessary queries).
    pub fn begin_round(&mut self, round: u32, every_tool_calls: u32) -> bool {
        if self.turn_round_checked == Some(round) {
            return false;
        }
        self.turn_round_checked = Some(round);
        self.calls_since_nudge = self.calls_since_nudge.saturating_add(1);
        round == 0 || (every_tool_calls > 0 && self.tool_calls_since >= every_tool_calls)
    }

    /// Decide whether to emit a nudge for `pending` on `round` and format it.
    /// Assumes [`Self::begin_round`] returned `true` for this `round`.
    pub fn evaluate<Tz: TimeZone>(
        &mut self,
        pending: &[PendingReminder],
        round: u32,
        every_tool_calls: u32,
        now: DateTime<Tz>,
    ) -> Option<String>
    where
        Tz::Offset: std::fmt::Display,
    {
        if pending.is_empty() {
            self.reset_empty();
            return None;
        }
        let fp = fingerprint(pending);
        let unchanged = self.last_fingerprint.as_deref() == Some(fp.as_slice());
        let tool_due = every_tool_calls > 0 && self.tool_calls_since >= every_tool_calls;

        let should_emit = if round == 0 {
            if !unchanged || (tool_due && self.calls_since_nudge >= MIN_UNCHANGED_CALLS) {
                true
            } else {
                self.unchanged_turns_since = self.unchanged_turns_since.saturating_add(1);
                self.unchanged_turns_since >= UNCHANGED_TURN_COOLDOWN
                    && self.calls_since_nudge >= MIN_UNCHANGED_CALLS
            }
        } else {
            tool_due && (!unchanged || self.calls_since_nudge >= MIN_UNCHANGED_CALLS)
        };

        if !should_emit {
            return None;
        }

        let text = format_nudge(pending, now)?;
        self.last_fingerprint = Some(fp);
        self.tool_calls_since = 0;
        self.calls_since_nudge = 0;
        self.unchanged_turns_since = 0;
        Some(text)
    }

    fn reset_empty(&mut self) {
        self.last_fingerprint = None;
        self.tool_calls_since = 0;
        self.calls_since_nudge = 0;
        self.unchanged_turns_since = 0;
    }
}

/// Mid-turn tool-call cadence derived from `status_every`, falling back to
/// [`DEFAULT_EVERY_TOOL_CALLS`] when status nudges are disabled (`0`).
pub fn effective_every(status_every: u32) -> u32 {
    if status_every == 0 {
        DEFAULT_EVERY_TOOL_CALLS
    } else {
        status_every
    }
}

/// Format the one-line nudge body (without `<nudge>` wrapper) for `pending`
/// relative to `now`'s timezone and date. Returns `None` when `pending` is empty.
pub fn format_nudge<Tz: TimeZone>(pending: &[PendingReminder], now: DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    if pending.is_empty() {
        return None;
    }
    let mut sorted: Vec<&PendingReminder> = pending.iter().collect();
    sorted.sort_by(|a, b| a.fires_at.cmp(&b.fires_at).then_with(|| a.id.cmp(&b.id)));

    let mut items: Vec<String> = sorted
        .iter()
        .take(MAX_LISTED)
        .map(|r| {
            let when = format_fire_time(r.fires_at, &now);
            let prev = preview(&r.message, PREVIEW_MAX);
            if prev.is_empty() {
                format!("{} (fires {when})", r.id)
            } else {
                format!("{} (fires {when}, \"{prev}\")", r.id)
            }
        })
        .collect();
    if sorted.len() > MAX_LISTED {
        items.push(format!("+{} more", sorted.len() - MAX_LISTED));
    }
    let noun = if sorted.len() == 1 {
        "reminder"
    } else {
        "reminders"
    };
    Some(format!(
        "{} {noun} pending: {}. Cancel any that no longer apply with cancel_reminder.",
        sorted.len(),
        items.join(", "),
    ))
}

fn fingerprint(pending: &[PendingReminder]) -> Vec<(String, i64)> {
    let mut fp: Vec<(String, i64)> = pending.iter().map(|r| (r.id.clone(), r.fires_at)).collect();
    fp.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    fp
}

fn format_fire_time<Tz: TimeZone>(fires_at: i64, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(utc) = DateTime::<Utc>::from_timestamp(fires_at, 0) else {
        return fires_at.to_string();
    };
    let local = utc.with_timezone(&now.timezone());
    if local.date_naive() == now.date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// Normalize whitespace to single spaces and truncate to at most `max` Unicode
/// scalar values, appending `…` when truncated.
fn preview(message: &str, max: usize) -> String {
    let norm: String = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.chars().count() <= max {
        return norm;
    }
    let head: String = norm.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn tz() -> FixedOffset {
        // UTC-08:00 (fixed offset so tests are independent of host timezone).
        FixedOffset::west_opt(8 * 3600).unwrap()
    }

    fn dt(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<FixedOffset> {
        tz().with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    fn rem(id: &str, at: DateTime<FixedOffset>, message: &str) -> PendingReminder {
        PendingReminder {
            id: id.to_owned(),
            fires_at: at.timestamp(),
            message: message.to_owned(),
        }
    }

    fn step(
        state: &mut ReminderNudgeState,
        pending: &[PendingReminder],
        round: u32,
        every: u32,
        now: DateTime<FixedOffset>,
    ) -> Option<String> {
        if !state.begin_round(round, every) {
            return None;
        }
        state.evaluate(pending, round, every, now)
    }

    #[test]
    fn format_empty_is_none() {
        let now = dt(2026, 12, 4, 15, 0);
        assert_eq!(format_nudge(&[], now), None);
    }

    #[test]
    fn format_single_same_day_and_plural_sorted_by_fire_time() {
        let now = dt(2026, 12, 4, 15, 0);
        let r9 = rem("r9", dt(2026, 12, 4, 15, 42), "check gate j1191");
        assert_eq!(
            format_nudge(std::slice::from_ref(&r9), now).as_deref(),
            Some(
                "1 reminder pending: r9 (fires 15:42, \"check gate j1191\"). Cancel any that no longer apply with cancel_reminder."
            )
        );

        let r12 = rem("r12", dt(2026, 12, 4, 16, 5), "ping release");
        // Passed in reverse order; output sorts soonest first.
        let out = format_nudge(&[r12, r9], now).unwrap();
        assert_eq!(
            out,
            "2 reminders pending: r9 (fires 15:42, \"check gate j1191\"), r12 (fires 16:05, \"ping release\"). Cancel any that no longer apply with cancel_reminder."
        );
        assert!(!out.contains('\n'), "must stay one line: {out}");
    }

    #[test]
    fn format_includes_date_when_not_today() {
        let now = dt(2026, 12, 4, 23, 30);
        let tomorrow = rem("r3", dt(2026, 12, 5, 9, 15), "morning deploy");
        assert_eq!(
            format_nudge(&[tomorrow], now).as_deref(),
            Some(
                "1 reminder pending: r3 (fires 2026-12-05 09:15, \"morning deploy\"). Cancel any that no longer apply with cancel_reminder."
            )
        );
    }

    #[test]
    fn format_truncates_utf8_safely_and_collapses_newlines() {
        let now = dt(2026, 12, 4, 15, 0);
        // Multi-byte chars + newlines: must stay single-line and <= PREVIEW_MAX chars.
        let msg = "check\n  gate\t𐍈𐌰𐌱 café résumé naïve über-long-message-here";
        let r = rem("r1", dt(2026, 12, 4, 15, 10), msg);
        let out = format_nudge(&[r], now).unwrap();
        assert!(!out.contains('\n'), "{out}");
        let start = out.find('"').unwrap() + 1;
        let end = out.rfind('"').unwrap();
        let preview = &out[start..end];
        assert!(preview.ends_with('…'), "preview={preview:?}");
        assert!(
            preview.chars().count() <= PREVIEW_MAX,
            "len={} preview={preview:?}",
            preview.chars().count()
        );
        assert!(preview.starts_with("check gate 𐍈𐌰𐌱 café"), "{preview:?}");

        // Empty/whitespace message omits empty quotes cleanly.
        let blank = rem("r2", dt(2026, 12, 4, 15, 20), "  \n\t ");
        assert_eq!(
            format_nudge(&[blank], now).as_deref(),
            Some(
                "1 reminder pending: r2 (fires 15:20). Cancel any that no longer apply with cancel_reminder."
            )
        );
    }

    #[test]
    fn format_caps_at_five_with_plus_n_more() {
        let now = dt(2026, 12, 4, 15, 0);
        let list: Vec<PendingReminder> = (1..=7)
            .map(|i| {
                rem(
                    &format!("r{i}"),
                    dt(2026, 12, 4, 15, i * 5),
                    &format!("task {i}"),
                )
            })
            .collect();
        let out = format_nudge(&list, now).unwrap();
        assert!(
            out.starts_with("7 reminders pending: r1 (fires 15:05, \"task 1\")"),
            "{out}"
        );
        assert!(
            out.contains("r5 (fires 15:25, \"task 5\"), +2 more."),
            "{out}"
        );
        assert!(!out.contains("r6"), "{out}");
        assert!(!out.contains("r7"), "{out}");
    }

    #[test]
    fn cadence_turn_boundary_and_unchanged_throttle() {
        let now = dt(2026, 12, 4, 15, 0);
        let r1 = rem("r1", dt(2026, 12, 4, 15, 42), "check gate");
        let r2 = rem("r2", dt(2026, 12, 4, 16, 0), "check logs");
        let mut s = ReminderNudgeState::default();

        // Turn 1: empty -> no nudge.
        s.begin_turn();
        assert_eq!(step(&mut s, &[], 0, 8, now), None);
        // Model calls remind_me_in in round 0 -> resets tool counter; round 1 does not nudge.
        s.record_tool_calls(1, true);
        assert_eq!(step(&mut s, std::slice::from_ref(&r1), 1, 8, now), None);

        // Turn 2 round 0 (turn boundary): r1 is new -> nudges!
        s.begin_turn();
        let n1 = step(&mut s, std::slice::from_ref(&r1), 0, 8, now);
        assert!(n1.is_some(), "must nudge at first turn boundary with r1");
        // Retried round 0 is idempotent (no duplicate nudge).
        assert_eq!(step(&mut s, std::slice::from_ref(&r1), 0, 8, now), None);

        // Turn 3 & Turn 4 round 0: unchanged -> throttled (no consecutive repeat).
        s.begin_turn();
        assert_eq!(step(&mut s, std::slice::from_ref(&r1), 0, 8, now), None);
        s.begin_turn();
        assert_eq!(step(&mut s, std::slice::from_ref(&r1), 0, 8, now), None);

        // Turn 5 round 0: reaches UNCHANGED_TURN_COOLDOWN (3) -> nudges again.
        s.begin_turn();
        assert!(
            step(&mut s, std::slice::from_ref(&r1), 0, 8, now).is_some(),
            "re-nudges after cooldown"
        );

        // Turn 6 round 0: immediately after, still unchanged -> throttled.
        s.begin_turn();
        assert_eq!(step(&mut s, std::slice::from_ref(&r1), 0, 8, now), None);

        // Turn 7 round 0: pending set changed (r2 added) -> nudges immediately.
        s.begin_turn();
        let n2 = step(&mut s, &[r1, r2], 0, 8, now).unwrap();
        assert!(n2.starts_with("2 reminders pending:"), "{n2}");

        // Turn 8 round 0: all cleared -> no nudge and state resets.
        s.begin_turn();
        assert_eq!(step(&mut s, &[], 0, 8, now), None);
        assert_eq!(s.last_fingerprint, None);
    }

    #[test]
    fn cadence_mid_turn_every_n_and_no_consecutive_repeat() {
        let now = dt(2026, 12, 4, 15, 0);
        let r1 = rem("r1", dt(2026, 12, 4, 15, 42), "check gate");
        let list = [r1];
        let mut s = ReminderNudgeState::default();

        // Turn 1 starts with r1 already pending -> nudges at round 0.
        s.begin_turn();
        assert!(step(&mut s, &list, 0, 3, now).is_some());

        // 1 tool call per round with every = 3: rounds 1 & 2 stay silent, round 3 nudges.
        s.record_tool_calls(1, false);
        assert_eq!(step(&mut s, &list, 1, 3, now), None);
        s.record_tool_calls(1, false);
        assert_eq!(step(&mut s, &list, 2, 3, now), None);
        s.record_tool_calls(1, false);
        assert!(step(&mut s, &list, 3, 3, now).is_some());

        // Parallel batch of 5 tool calls on round 3 -> round 4 is the immediately
        // next call with unchanged set, so it is throttled; round 5 fires.
        s.record_tool_calls(5, false);
        assert_eq!(
            step(&mut s, &list, 4, 3, now),
            None,
            "never repeat identical nudge on consecutive calls"
        );
        s.record_tool_calls(1, false);
        assert!(step(&mut s, &list, 5, 3, now).is_some());
    }

    #[test]
    fn effective_every_falls_back_when_status_every_zero() {
        assert_eq!(effective_every(0), DEFAULT_EVERY_TOOL_CALLS);
        assert_eq!(effective_every(5), 5);
    }
}
