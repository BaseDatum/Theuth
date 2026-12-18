//! Design 248 §3: deterministic Attention lane assignment, effort palette hashing,
//! `why_here` text, and the total order rule (§3.4).
//!
//! Replaces the hidden weighted score of 207 (§7):
//! - Lanes top to bottom: `stopped` → `when_you_can` → `digest`.
//! - Within a lane: efforts with more agents waiting first, then the effort waiting longest.
//! - Within an effort: the request waiting longest first.
//! - Ties: oldest request id.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::attention::{AttentionItem, AttentionKind, AttentionLane, StopOutcome};

/// 207 §3.2 (reused by 248 §3.1/§7): the base class of an item, with id-prefix overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseClass {
    /// The item stops an agent until the user acts.
    StopsAgent,
    /// A mesh notice (node, home).
    Mesh,
    /// Yours to do (review, hire, blocked, a paused budget).
    Yours,
    /// An artifact shown to you.
    Shown,
    /// A notice (budget at 80 %, the restart notice).
    Notice,
    /// A session stopped failed or timed out.
    StoppedFailed,
    /// A session stopped otherwise.
    Stopped,
    /// Answered by your double.
    Double,
}

/// 207 §3.2 (reused by 248 §3.1): the class of `item`.
#[must_use]
pub fn base_class(item: &AttentionItem) -> BaseClass {
    use AttentionKind as K;
    use BaseClass::*;
    let id = item.id.as_str();
    match item.kind {
        K::Approval | K::Ask | K::Secret | K::Handoff | K::Decision | K::ContactFirst => StopsAgent,
        // T-25: a contact's drop is yours to read; nobody waits behind it.
        K::ContactMail => Yours,
        K::Resume => {
            if id.starts_with("resume:boot:") || id.starts_with("watchdog:") {
                Notice
            } else {
                StopsAgent
            }
        }
        K::Node | K::Home => Mesh,
        K::Blocked => {
            if id.starts_with("autoresearch:launch:") {
                StopsAgent
            } else if left_decision(item) {
                Notice
            } else {
                Yours
            }
        }
        K::Review | K::Hire => Yours,
        K::Budget => {
            if id.starts_with("guardrail:") {
                Notice
            } else if id.starts_with("limit:") || paused_budget(item) {
                Yours
            } else {
                Notice
            }
        }
        // 205: a live page beside a chat is shown to you, like an artifact.
        K::Show | K::WebView => Shown,
        K::Finished => match item.stop.as_ref().map(|s| s.outcome) {
            Some(StopOutcome::Failed | StopOutcome::TimedOut) => StoppedFailed,
            _ => Stopped,
        },
        K::Double => Double,
        // 216 §10.2: an approval card is yours to press; a `plugin-notify:` item is a notice.
        K::Plugin if id.starts_with("plugin:") => Yours,
        K::Plugin => Notice,
        // New mail is yours to read or hand off; nobody waits behind it.
        K::Mail => Yours,
    }
}

fn paused_budget(item: &AttentionItem) -> bool {
    item.detail
        .as_deref()
        .is_some_and(|d| d.starts_with("paused") || d.starts_with("wakes held"))
}

/// 207 E3: a `blocked:<task>` item whose only blockers were left to the agent.
#[must_use]
pub fn left_decision(item: &AttentionItem) -> bool {
    item.kind == AttentionKind::Blocked
        && item.id.starts_with("blocked:")
        && item.detail.as_deref() == Some(crate::attention::LEFT_DECISION)
}

/// Design 248 §3.1: which lane `item` sits in. Pure function of `base_class`, kind/id,
/// and waiting state (`blocks` / `task`).
///
/// - **Stopped (`stopped`)**: an agent or task is waiting on this answer now (`approval`,
///   `ask`, `secret`, `handoff`, `decision`, `contact_first`, `resume:<session>`,
///   `autoresearch:launch:*`, `home`/`node` with tasks waiting).
/// - **When you can (`when_you_can`)**: yours to act on, nobody idle behind it (`review`,
///   `hire`, `blocked` on you, `budget` paused/limit, `plugin:*` approvals, `finished`
///   failed/timed out, `node` without waiting tasks).
/// - **Since you looked (`digest`)**: information only (`finished` clean/cancelled, `show`,
///   `web_view`, `double`, notices: `resume:boot:*`, `watchdog:*`, `guardrail:*`, budget
///   at 80 %, `plugin-notify:*`, decisions left to the agent).
#[must_use]
pub fn lane(item: &AttentionItem) -> AttentionLane {
    match base_class(item) {
        BaseClass::StopsAgent => AttentionLane::Stopped,
        BaseClass::Mesh => {
            if item.kind == AttentionKind::Home
                || item.blocks > 0
                || !item.waiting_behind.is_empty()
                || item.task.is_some()
            {
                AttentionLane::Stopped
            } else {
                AttentionLane::WhenYouCan
            }
        }
        BaseClass::Yours | BaseClass::StoppedFailed => AttentionLane::WhenYouCan,
        BaseClass::Shown | BaseClass::Notice | BaseClass::Stopped | BaseClass::Double => {
            AttentionLane::Digest
        }
    }
}

/// 207 §3.2: short label for an item's base kind; first matching row wins.
#[must_use]
pub fn base_text(item: &AttentionItem) -> &'static str {
    use AttentionKind as K;
    let id = item.id.as_str();
    if item.kind == K::Finished {
        return match item.stop.as_ref().map(|s| s.outcome) {
            None | Some(StopOutcome::Finished) => "finished",
            Some(StopOutcome::Failed) => "failed",
            Some(StopOutcome::Cancelled) => "cancelled",
            Some(StopOutcome::TimedOut) => "timed out",
        };
    }
    if id.starts_with("autoresearch:launch:") {
        return "launch waits for your press";
    }
    if id.starts_with("resume:boot:") {
        return "restart notice";
    }
    if id.starts_with("watchdog:") {
        return "watchdog recovery";
    }
    if id.starts_with("misplaced:") {
        return "agent elsewhere";
    }
    if id.starts_with("routine_unpinned:") {
        return "unpinned routine";
    }
    if id.starts_with("contact_roster:") {
        return "mesh alert";
    }
    if id.starts_with("guardrail:") {
        return crate::guardrail::GuardrailKind::from_attention_id(id)
            .map_or("guardrail", crate::guardrail::GuardrailKind::reason_text);
    }
    match item.kind {
        K::Home => "machine offline",
        K::Budget if id.starts_with("limit:") && paused_budget(item) => "limit paused",
        K::Budget if id.starts_with("limit:") => "limit exceeded",
        K::Budget if paused_budget(item) => "budget paused",
        K::Budget => "budget at 80 %",
        K::Approval => "approval",
        K::Ask => "question",
        K::Secret => "secret request",
        K::Handoff => "hand-off",
        K::Decision => "decision",
        K::Resume => "interrupted turn",
        K::ContactFirst => "first contact",
        K::ContactMail => "contact drop",
        K::Node => "engine unreachable",
        K::Review => "review",
        K::Hire => "hire",
        K::Blocked if left_decision(item) => "decision left to the agent",
        K::Blocked => "blocked task",
        K::Show => "shown to you",
        K::WebView => "web page",
        K::Double => "answered by your double",
        K::Finished => "finished",
        K::Plugin if id.starts_with("plugin:") => "plugin approval",
        K::Plugin => "plugin notice",
        K::Mail if id.starts_with("mail-burst:") => "new emails",
        K::Mail => "new email",
    }
}

/// 207 §3.3: `1:42`, `12:05`, `1:02:03` for a span in ms (floored to seconds).
#[must_use]
pub fn countdown(ms: u64) -> String {
    let s = ms / 1000;
    let h = s / 3600;
    if h > 0 {
        format!("{h}:{:02}:{:02}", s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Design 248 §3.2: stable 10-colour palette slot (`0..10`) hashed from an effort id (FNV-1a 32-bit).
#[must_use]
pub fn effort_hue(effort_id: &str) -> u8 {
    let mut h: u32 = 2_166_136_261;
    for b in effort_id.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16_777_619);
    }
    (h % 10) as u8
}

/// Short human span for `why_here`: `"<1 min"`, `"11 min"`, `"2 h"`, `"1 d"`.
#[must_use]
pub fn wait_span(ms: u64) -> String {
    let mins = ms / 60_000;
    if mins < 1 {
        "<1 min".to_owned()
    } else if mins < 60 {
        format!("{mins} min")
    } else if mins < 24 * 60 {
        format!("{} h", mins / 60)
    } else {
        format!("{} d", mins / (24 * 60))
    }
}

/// Effective wait timestamp of `item` (smaller = waiting longer).
#[must_use]
pub fn wait_since(item: &AttentionItem) -> u64 {
    item.waiting_since_ms.unwrap_or(item.at_ms)
}

/// Number of agents directly or transitively stopped on this item.
#[must_use]
pub fn agents_waiting_on(item: &AttentionItem) -> u32 {
    let behind = item.blocks.max(item.waiting_behind.len() as u32);
    let item_lane = item.lane.unwrap_or_else(|| lane(item));
    match item_lane {
        AttentionLane::Stopped => 1u32.saturating_add(behind),
        AttentionLane::WhenYouCan | AttentionLane::Digest => behind,
    }
}

/// Design 248 §6.1: one-line explanation of why `item` sits where it does
/// (e.g. `"stops 2 agents · 11 min"` for lane 1, `"40 min"` for lane 2, base label for digest).
#[must_use]
pub fn why_here(item: &AttentionItem, now_ms: u64) -> String {
    let item_lane = item.lane.unwrap_or_else(|| lane(item));
    let elapsed = now_ms.saturating_sub(wait_since(item));
    let span = wait_span(elapsed);
    match item_lane {
        AttentionLane::Stopped => {
            let n = agents_waiting_on(item);
            let unit = if n == 1 { "agent" } else { "agents" };
            format!("stops {n} {unit} \u{b7} {span}")
        }
        AttentionLane::WhenYouCan => span,
        AttentionLane::Digest => base_text(item).to_owned(),
    }
}

/// Stable effort grouping key for ordering (§3.2 / §3.4).
fn effort_key(item: &AttentionItem) -> &str {
    item.effort
        .as_ref()
        .map(|e| e.id.as_str())
        .or(item.root_session.as_deref())
        .or(item.session.as_deref())
        .unwrap_or(item.id.as_str())
}

#[derive(Default)]
struct EffortStats {
    /// Distinct sessions stopped in this effort (askers + waiting_behind).
    sessions: HashSet<String>,
    /// Extra blocks counted when `blocks > waiting_behind.len()` (e.g. direct test inputs).
    extra_blocks: u32,
    /// Earliest `wait_since` across all items in the effort (smaller = waiting longer).
    longest_wait_since: u64,
}

impl EffortStats {
    fn agents_waiting(&self) -> u32 {
        (self.sessions.len() as u32).saturating_add(self.extra_blocks)
    }
}

/// Design 248 §3.4: total order of the Attention list:
/// 1. Lanes top to bottom (`stopped` → `when_you_can` → `digest`).
/// 2. Within a lane, efforts with more agents waiting first, then the effort waiting longest.
/// 3. Within an effort, the request waiting longest first.
/// 4. Ties: oldest request id (`id` ascending).
pub fn order(items: &mut [AttentionItem]) {
    let mut stats: HashMap<(u8, String), EffortStats> = HashMap::new();
    for item in items.iter() {
        let l = item.lane.unwrap_or_else(|| lane(item));
        let key = (l.rank(), effort_key(item).to_owned());
        let entry = stats.entry(key).or_insert_with(|| EffortStats {
            sessions: HashSet::new(),
            extra_blocks: 0,
            longest_wait_since: u64::MAX,
        });
        entry.longest_wait_since = entry.longest_wait_since.min(wait_since(item));
        if l == AttentionLane::Stopped {
            let asker_key = item
                .session
                .as_deref()
                .unwrap_or(item.id.as_str())
                .to_owned();
            entry.sessions.insert(asker_key);
        }
        for w in &item.waiting_behind {
            entry.sessions.insert(w.session.clone());
        }
        let excess = item.blocks.saturating_sub(item.waiting_behind.len() as u32);
        entry.extra_blocks = entry.extra_blocks.saturating_add(excess);
    }

    items.sort_by(|a, b| cmp_with_stats(a, b, &stats));
}

fn cmp_with_stats(
    a: &AttentionItem,
    b: &AttentionItem,
    stats: &HashMap<(u8, String), EffortStats>,
) -> Ordering {
    let la = a.lane.unwrap_or_else(|| lane(a)).rank();
    let lb = b.lane.unwrap_or_else(|| lane(b)).rank();
    la.cmp(&lb)
        .then_with(|| {
            let ea = effort_key(a);
            let eb = effort_key(b);
            if ea == eb {
                return Ordering::Equal;
            }
            let sa = stats.get(&(la, ea.to_owned()));
            let sb = stats.get(&(lb, eb.to_owned()));
            let wa = sa.map_or(0, EffortStats::agents_waiting);
            let wb = sb.map_or(0, EffortStats::agents_waiting);
            wb.cmp(&wa)
                .then_with(|| {
                    let ta = sa.map_or(u64::MAX, |s| s.longest_wait_since);
                    let tb = sb.map_or(u64::MAX, |s| s.longest_wait_since);
                    ta.cmp(&tb)
                })
                .then_with(|| ea.as_bytes().cmp(eb.as_bytes()))
        })
        .then_with(|| wait_since(a).cmp(&wait_since(b)))
        .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::{AttentionEffort, AttentionStop, EffortKind, WaitingAgent};
    use AttentionKind as K;

    const NOW: u64 = 1_795_269_600_000;

    fn it(id: &str, kind: AttentionKind, ago_ms: u64) -> AttentionItem {
        let mut i = AttentionItem::new(id.into(), kind, "t".into(), None, NOW - ago_ms);
        i.lane = Some(lane(&i));
        i
    }

    fn effort(id: &str, name: &str) -> AttentionEffort {
        AttentionEffort {
            id: id.into(),
            name: name.into(),
            kind: EffortKind::Root,
            project: None,
            hue: effort_hue(id),
        }
    }

    #[test]
    fn lane_assignment_matches_design_248_section_3_1() {
        // Lane 1 — Stopped on you
        assert_eq!(
            lane(&it("approval:1", K::Approval, 0)),
            AttentionLane::Stopped
        );
        assert_eq!(lane(&it("ask:1", K::Ask, 0)), AttentionLane::Stopped);
        assert_eq!(lane(&it("secret:1", K::Secret, 0)), AttentionLane::Stopped);
        assert_eq!(
            lane(&it("handoff:1", K::Handoff, 0)),
            AttentionLane::Stopped
        );
        assert_eq!(
            lane(&it("decision:t:d", K::Decision, 0)),
            AttentionLane::Stopped
        );
        assert_eq!(
            lane(&it("contact_first:maria:cal", K::ContactFirst, 0)),
            AttentionLane::Stopped
        );
        assert_eq!(
            lane(&it("resume:s1:t1", K::Resume, 0)),
            AttentionLane::Stopped
        );
        assert_eq!(
            lane(&it("autoresearch:launch:x:1", K::Blocked, 0)),
            AttentionLane::Stopped
        );
        assert_eq!(lane(&it("node:lab", K::Home, 0)), AttentionLane::Stopped);
        assert_eq!(
            lane(&it("misplaced:t1", K::Home, 0)),
            AttentionLane::Stopped
        );

        // Node with waiting tasks/blocks → Stopped; unreachable node without waiting tasks → WhenYouCan
        let mut node_blocking = it("node:studio", K::Node, 0);
        node_blocking.blocks = 1;
        assert_eq!(lane(&node_blocking), AttentionLane::Stopped);
        assert_eq!(
            lane(&it("node:studio", K::Node, 0)),
            AttentionLane::WhenYouCan
        );

        // Lane 2 — When you can
        assert_eq!(
            lane(&it("review:t1", K::Review, 0)),
            AttentionLane::WhenYouCan
        );
        assert_eq!(
            lane(&it("hire:docs", K::Hire, 0)),
            AttentionLane::WhenYouCan
        );
        assert_eq!(
            lane(&it("blocked:t1", K::Blocked, 0)),
            AttentionLane::WhenYouCan
        );
        assert_eq!(
            lane(&it("plugin:foo:a:b:1", K::Plugin, 0)),
            AttentionLane::WhenYouCan
        );
        let mut paused = it("budget:ops", K::Budget, 0);
        paused.detail = Some("paused at the cap".into());
        assert_eq!(lane(&paused), AttentionLane::WhenYouCan);
        assert_eq!(
            lane(&it("limit:ops:max_spawns_per_hour", K::Budget, 0)),
            AttentionLane::WhenYouCan
        );
        let mut failed = it("finished:s:1", K::Finished, 0);
        failed.stop = Some(AttentionStop {
            outcome: StopOutcome::Failed,
            reason: "error".into(),
            error: Some("boom".into()),
        });
        assert_eq!(lane(&failed), AttentionLane::WhenYouCan);
        let mut timed_out = it("finished:s:2", K::Finished, 0);
        timed_out.stop = Some(AttentionStop {
            outcome: StopOutcome::TimedOut,
            reason: "timed_out".into(),
            error: None,
        });
        assert_eq!(lane(&timed_out), AttentionLane::WhenYouCan);

        // Lane 3 — Since you looked (Digest)
        let mut clean = it("finished:s:3", K::Finished, 0);
        clean.stop = Some(AttentionStop {
            outcome: StopOutcome::Finished,
            reason: "end_turn".into(),
            error: None,
        });
        assert_eq!(lane(&clean), AttentionLane::Digest);
        assert_eq!(lane(&it("show:c1", K::Show, 0)), AttentionLane::Digest);
        assert_eq!(
            lane(&it("web_view:w1", K::WebView, 0)),
            AttentionLane::Digest
        );
        assert_eq!(lane(&it("double:d1", K::Double, 0)), AttentionLane::Digest);
        assert_eq!(
            lane(&it("resume:boot:123", K::Resume, 0)),
            AttentionLane::Digest
        );
        assert_eq!(
            lane(&it("watchdog:s1", K::Resume, 0)),
            AttentionLane::Digest
        );
        assert_eq!(
            lane(&it("guardrail:pacer:s1", K::Budget, 0)),
            AttentionLane::Digest
        );
        let mut warn80 = it("budget:analyst", K::Budget, 0);
        warn80.detail = Some("at 80 %: the cap pauses it".into());
        assert_eq!(lane(&warn80), AttentionLane::Digest);
        assert_eq!(
            lane(&it("plugin-notify:foo:1", K::Plugin, 0)),
            AttentionLane::Digest
        );
        let mut left = it("blocked:t2", K::Blocked, 0);
        left.detail = Some(crate::attention::LEFT_DECISION.into());
        assert_eq!(lane(&left), AttentionLane::Digest);
    }

    #[test]
    fn order_follows_design_248_section_3_4() {
        // Effort A: 2 requests (s1 + Test runner waiting behind = 2, plus s2 = 3 distinct agents), longest wait 11 min
        let mut a_old = it("approval:01", K::Approval, 11 * 60_000);
        a_old.session = Some("s-build".into());
        a_old.effort = Some(effort("root:vault", "Vault redesign"));
        a_old.waiting_behind = vec![WaitingAgent {
            session: "s-test".into(),
            role: "Test runner".into(),
            status: None,
        }];
        a_old.blocks = 1;

        let mut a_new = it("ask:02", K::Ask, 5 * 60_000);
        a_new.session = Some("s-mig".into());
        a_new.effort = Some(effort("root:vault", "Vault redesign"));

        // Effort B: 2 agents waiting (Release captain + CI watcher), longest wait 3 min
        let mut b_only = it("approval:03", K::Approval, 3 * 60_000);
        b_only.session = Some("s-rel".into());
        b_only.effort = Some(effort("root:release", "Release v2.44"));
        b_only.waiting_behind = vec![WaitingAgent {
            session: "s-ci".into(),
            role: "CI watcher".into(),
            status: None,
        }];
        b_only.blocks = 1;

        // Effort C: 1 agent waiting, waited 20 min (older than A & B, but fewer agents waiting!)
        let mut c_old = it("secret:04", K::Secret, 20 * 60_000);
        c_old.session = Some("s-chan".into());
        c_old.effort = Some(effort("root:channel", "Channel setup"));

        // Effort D: 1 agent waiting, waited 2 min (same agents waiting as C, shorter wait → after C)
        let mut d_new = it("ask:05", K::Ask, 2 * 60_000);
        d_new.session = Some("s-quick".into());
        d_new.effort = Some(effort("root:quick", "Quick ask"));

        // Lane 2 (When you can): oldest first (all 0 agents waiting)
        let mut l2_old = it("hire:docs", K::Hire, 120 * 60_000);
        l2_old.effort = Some(effort("desk:eng-lead", "eng-lead desk"));
        let mut l2_new = it("review:t1", K::Review, 30 * 60_000);
        l2_new.effort = Some(effort("item:scraper", "Listing scraper"));

        // Lane 3 (Digest)
        let mut l3 = it("show:s1", K::Show, 240 * 60_000);
        l3.effort = Some(effort("root:digest", "Digest"));

        // Start in scrambled order and verify exact §3.4 order.
        let mut list = vec![
            l3.clone(),
            d_new.clone(),
            l2_new.clone(),
            a_new.clone(),
            c_old.clone(),
            l2_old.clone(),
            b_only.clone(),
            a_old.clone(),
        ];
        order(&mut list);
        let ids: Vec<&str> = list.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                // Lane 1: Effort A (3 agents), oldest request first inside Effort A
                "approval:01",
                "ask:02",
                // Lane 1: Effort B (2 agents)
                "approval:03",
                // Lane 1: Effort C (1 agent, 20m) before Effort D (1 agent, 2m)
                "secret:04",
                "ask:05",
                // Lane 2: oldest wait first
                "hire:docs",
                "review:t1",
                // Lane 3: digest last
                "show:s1",
            ]
        );
    }

    #[test]
    fn deadline_does_not_reorder_items() {
        // Shorter wait with an imminent deadline must NOT jump ahead of a longer wait in the same effort.
        let mut older = it("approval:older", K::Approval, 10 * 60_000);
        older.session = Some("s1".into());
        older.effort = Some(effort("root:e", "E"));

        let mut imminent = it("approval:imminent", K::Approval, 2 * 60_000);
        imminent.session = Some("s1".into());
        imminent.effort = Some(effort("root:e", "E"));
        imminent.deadline_ms = Some(NOW + 30_000);

        let mut items = vec![imminent, older];
        order(&mut items);
        assert_eq!(items[0].id, "approval:older");
        assert_eq!(items[1].id, "approval:imminent");
    }

    #[test]
    fn ties_break_by_oldest_request_id() {
        let mut a = it("approval:019a-a", K::Approval, 5 * 60_000);
        a.effort = Some(effort("root:same", "Same"));
        let mut b = it("approval:019a-b", K::Approval, 5 * 60_000);
        b.effort = Some(effort("root:same", "Same"));

        let mut items = vec![b, a];
        order(&mut items);
        assert_eq!(items[0].id, "approval:019a-a");
        assert_eq!(items[1].id, "approval:019a-b");
    }

    #[test]
    fn why_here_formats_lane_and_wait_span() {
        let mut ap = it("approval:1", K::Approval, 11 * 60_000);
        ap.blocks = 1;
        assert_eq!(why_here(&ap, NOW), "stops 2 agents · 11 min");

        let single = it("ask:1", K::Ask, 60_000);
        assert_eq!(why_here(&single, NOW), "stops 1 agent · 1 min");

        let rev = it("review:t1", K::Review, 40 * 60_000);
        assert_eq!(why_here(&rev, NOW), "40 min");

        let show = it("show:1", K::Show, 60_000);
        assert_eq!(why_here(&show, NOW), "shown to you");
    }

    #[test]
    fn effort_hue_is_stable_and_in_ten_colour_palette() {
        let h1 = effort_hue("root:vault");
        let h2 = effort_hue("root:vault");
        assert_eq!(h1, h2);
        assert!(h1 < 10);
    }

    #[test]
    fn guardrail_items_name_the_detector_and_land_in_digest() {
        let pacer = it("guardrail:pacer:s-1", K::Budget, 0);
        assert_eq!(base_class(&pacer), BaseClass::Notice);
        assert_eq!(base_text(&pacer), "pacer pattern");
        assert_eq!(lane(&pacer), AttentionLane::Digest);

        let spawn_loop = it("guardrail:spawn_loop:s-2", K::Budget, 0);
        assert_eq!(base_class(&spawn_loop), BaseClass::Notice);
        assert_eq!(base_text(&spawn_loop), "spawn loop");
        assert_eq!(lane(&spawn_loop), AttentionLane::Digest);
    }
}
