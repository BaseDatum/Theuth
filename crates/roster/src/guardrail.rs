//! Flag-only behavioral guardrail detectors:
//!
//! 1. **Pacer**: a subagent whose last `N = 3` completed turns each called no tool except
//!    sleep (`asyncio.sleep` in a `python` cell, a `python` cell whose only awaited tools
//!    are `sleep` / `remind_me_in`, or direct `sleep` / `remind_me_in`) or no tool at all,
//!    AND whose final reply is under 10 words.
//! 2. **Spawn loop**: a parent session that spawns more than 5 children (`>= 6`) within a
//!    rolling 60-minute window whose briefs are near-identical.
//!
//! Near-identical brief measure (chosen to be O(len) and dependency-free):
//! normalise each brief by lowercasing ASCII, collapsing every contiguous run of digits to
//! `#`, and collapsing runs of whitespace to a single space. Two normalised briefs are
//! considered near-identical if either:
//! - their first 200 characters match (catches identical short briefs and long briefs with
//!   a shared boilerplate prefix), OR
//! - their whitespace-token set Jaccard similarity is `>= 0.9` (exact integer check
//!   `10 * |A ∩ B| >= 9 * |A ∪ B|`, catching briefs that vary slightly in their header or
//!   reorder sentences).
//!
//! **Flag-only invariant**: detections ONLY raise a single deduplicated owner Attention item
//! per subject (keyed by stable id `guardrail:pacer:<session>` or
//! `guardrail:spawn_loop:<parent>`). They NEVER pause an agent, refuse a call, or stop any
//! session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use agent::TurnToolCall;
use runtime::SessionId;

use crate::desk::Shared;
use crate::limits::{WINDOW_MINS, WINDOW_MS};

/// Consecutive qualifying completed turns required to flag a subagent as a pacer.
pub const PACER_TURN_THRESHOLD: usize = 3;

/// Strict upper bound on word count for a pacer turn's final reply (`words < 10`).
pub const PACER_MAX_WORDS: usize = 10;

/// Maximum near-identical spawns allowed per parent in one rolling hour before flagging
/// ("more than 5", so the 6th triggers).
pub const SPAWN_LOOP_THRESHOLD: usize = 5;

/// Prefix length (in Unicode scalar chars) compared after normalisation.
const BRIEF_PREFIX_COMPARE_CHARS: usize = 200;

/// Preview length (in Unicode scalar chars) included in Attention evidence.
const EVIDENCE_PREVIEW_CHARS: usize = 80;

/// Which guardrail detector fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GuardrailKind {
    /// Subagent completed `N = 3` consecutive sleep-only / no-tool turns with short replies.
    Pacer,
    /// Parent spawned more than 5 near-identical children within one hour.
    SpawnLoop,
}

impl GuardrailKind {
    /// Canonical snake_case identifier used in stable Attention item ids.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pacer => "pacer",
            Self::SpawnLoop => "spawn_loop",
        }
    }

    /// Short "Why here" base reason label for Attention scoring (`score.rs`).
    #[must_use]
    pub const fn reason_text(self) -> &'static str {
        match self {
            Self::Pacer => "pacer pattern",
            Self::SpawnLoop => "spawn loop",
        }
    }

    /// Parse the detector kind from a `guardrail:<detector>:<scope>` Attention item id.
    #[must_use]
    pub fn from_attention_id(id: &str) -> Option<Self> {
        let rest = id.strip_prefix("guardrail:")?;
        match rest.split(':').next()? {
            "pacer" => Some(Self::Pacer),
            "spawn_loop" => Some(Self::SpawnLoop),
            _ => None,
        }
    }
}

/// Active flag-only guardrail alert rendered as a single owner Attention item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardrailAlert {
    /// Stable deduplication id (`guardrail:pacer:<session>` or `guardrail:spawn_loop:<parent>`).
    pub id: String,
    /// Which detector fired.
    pub kind: GuardrailKind,
    /// Attributed roster agent name, when the subject belongs to one.
    pub agent: Option<String>,
    /// Subject session (the subagent for [`GuardrailKind::Pacer`], the parent for [`GuardrailKind::SpawnLoop`]).
    pub session: SessionId,
    /// Human-readable Attention title naming the subject and headline evidence.
    pub title: String,
    /// Human-readable Attention detail with concrete evidence (turn count + sample reply, or
    /// brief prefix + spawn count).
    pub detail: String,
    /// Timestamp (ms since epoch) when this alert was first raised (stable across repeats).
    pub at_ms: u64,
}

impl GuardrailAlert {
    /// Stable Attention item id for one `(kind, session)` subject.
    #[must_use]
    pub fn attention_id(kind: GuardrailKind, session: SessionId) -> String {
        format!("guardrail:{}:{session}", kind.as_str())
    }
}

#[derive(Clone, Debug)]
struct PacerTurnSample {
    sleep_only_or_none: bool,
    word_count: usize,
    sample_reply: String,
}

#[derive(Clone, Debug)]
struct SpawnBriefEntry {
    at_ms: u64,
    norm: String,
}

#[derive(Default)]
struct State {
    /// Last `PACER_TURN_THRESHOLD` completed turns per subagent session.
    pacer_turns: HashMap<SessionId, VecDeque<PacerTurnSample>>,
    /// Rolling 60-minute spawn briefs per parent session.
    spawn_briefs: HashMap<SessionId, VecDeque<SpawnBriefEntry>>,
    /// Deduplicated active alerts, keyed by stable `GuardrailAlert::id`.
    alerts: HashMap<String, GuardrailAlert>,
}

/// Shared in-memory guardrail detector state (flag-only, never pauses or stops).
#[derive(Default)]
pub struct GuardrailTracker {
    state: Mutex<State>,
}

impl GuardrailTracker {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Record one completed turn of a subagent at `now_ms`.
    ///
    /// Returns `Some(alert)` the FIRST time this subagent triggers pacer detection, and
    /// `None` if it does not qualify or has already been flagged (deduped by stable id).
    #[allow(clippy::too_many_arguments)]
    pub fn record_completed_turn_at(
        &self,
        shared: &Shared,
        session: SessionId,
        lineage: &[SessionId],
        is_subagent: bool,
        tools: &[TurnToolCall],
        reply: &str,
        now_ms: u64,
    ) -> Option<GuardrailAlert> {
        if !is_subagent {
            return None;
        }
        let sleep_only_or_none = tools.is_empty() || tools.iter().all(is_sleep_only_tool);
        let word_count = reply.split_whitespace().count();
        let sample_reply = single_line_preview(reply, EVIDENCE_PREVIEW_CHARS);

        let mut st = self.lock();
        let history = st.pacer_turns.entry(session).or_default();
        if history.len() >= PACER_TURN_THRESHOLD {
            history.pop_front();
        }
        history.push_back(PacerTurnSample {
            sleep_only_or_none,
            word_count,
            sample_reply,
        });

        if history.len() < PACER_TURN_THRESHOLD
            || !history
                .iter()
                .all(|t| t.sleep_only_or_none && t.word_count < PACER_MAX_WORDS)
        {
            return None;
        }

        let sample = history
            .back()
            .map(|t| t.sample_reply.clone())
            .unwrap_or_default();

        let id = GuardrailAlert::attention_id(GuardrailKind::Pacer, session);
        if st.alerts.contains_key(&id) {
            return None;
        }
        let agent = lineage.iter().find_map(|s| shared.agent_of(*s));
        let who = match &agent {
            Some(a) => format!("subagent of `{a}` (session:{session})"),
            None => format!("subagent session:{session}"),
        };
        let title = format!("Pacer detected: {who} ({PACER_TURN_THRESHOLD} sleep-only turns)");
        let detail = format!(
            "last {PACER_TURN_THRESHOLD} completed turns called only sleep/no tools with replies \
             under {PACER_MAX_WORDS} words (sample reply: \"{sample}\"); flag only — inspect or \
             stop manually"
        );
        let alert = GuardrailAlert {
            id: id.clone(),
            kind: GuardrailKind::Pacer,
            agent,
            session,
            title,
            detail,
            at_ms: now_ms,
        };
        st.alerts.insert(id, alert.clone());
        Some(alert)
    }

    /// Record one child spawn brief from `parent` at `now_ms`.
    ///
    /// Returns `Some(alert)` the FIRST time `parent` exceeds [`SPAWN_LOOP_THRESHOLD`] (`> 5`,
    /// i.e. `>= 6`) near-identical spawns in the rolling 60-minute window, and `None`
    /// otherwise or when already flagged (deduped by stable id).
    pub fn record_spawn_brief_at(
        &self,
        shared: &Shared,
        parent: SessionId,
        lineage: &[SessionId],
        brief: &str,
        now_ms: u64,
    ) -> Option<GuardrailAlert> {
        let norm = normalize_brief(brief);
        let mut st = self.lock();
        let window = st.spawn_briefs.entry(parent).or_default();
        while window
            .front()
            .is_some_and(|e| now_ms.saturating_sub(e.at_ms) >= WINDOW_MS)
        {
            window.pop_front();
        }
        window.push_back(SpawnBriefEntry {
            at_ms: now_ms,
            norm: norm.clone(),
        });

        let matching = window
            .iter()
            .filter(|e| briefs_near_identical(&e.norm, &norm))
            .count();
        if matching <= SPAWN_LOOP_THRESHOLD {
            return None;
        }

        let id = GuardrailAlert::attention_id(GuardrailKind::SpawnLoop, parent);
        if st.alerts.contains_key(&id) {
            return None;
        }

        let agent = lineage.iter().find_map(|s| shared.agent_of(*s));
        let who = match &agent {
            Some(a) => format!("`{a}` (session:{parent})"),
            None => format!("session:{parent}"),
        };
        let prefix = single_line_preview(brief, EVIDENCE_PREVIEW_CHARS);
        let title = format!(
            "Spawn loop detected: {who} ({matching} near-identical spawns in {WINDOW_MINS}m)"
        );
        let detail = format!(
            "{matching} near-identical child spawns in last {WINDOW_MINS}m (brief prefix: \
             \"{prefix}\"); flag only — inspect or stop manually"
        );
        let alert = GuardrailAlert {
            id: id.clone(),
            kind: GuardrailKind::SpawnLoop,
            agent,
            session: parent,
            title,
            detail,
            at_ms: now_ms,
        };
        st.alerts.insert(id, alert.clone());
        Some(alert)
    }

    /// Snapshot of all active guardrail alerts, sorted deterministically by stable id.
    #[must_use]
    pub fn alerts(&self) -> Vec<GuardrailAlert> {
        let mut out: Vec<GuardrailAlert> = self.lock().alerts.values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }
}

/// Whether one tool call counts as sleep-only for pacer detection:
/// - direct `sleep` or `remind_me_in`
/// - a `python` cell whose awaited inner tools are all `sleep` / `remind_me_in`, OR a
///   `python` cell with no inner tool calls whose code invokes sleep (`asyncio.sleep`,
///   `time.sleep`, `sleep(`, or `remind_me_in(`).
#[must_use]
pub fn is_sleep_only_tool(call: &TurnToolCall) -> bool {
    if matches!(call.name.as_str(), "sleep" | "remind_me_in") {
        return true;
    }
    if call.name == "python" {
        if !call.inner_calls.is_empty() {
            return call
                .inner_calls
                .iter()
                .all(|n| matches!(n.as_str(), "sleep" | "remind_me_in"));
        }
        return call.code.as_deref().is_some_and(python_code_is_sleep_only);
    }
    false
}

fn python_code_is_sleep_only(code: &str) -> bool {
    let lower = code.to_ascii_lowercase();
    lower.contains("asyncio.sleep")
        || lower.contains("time.sleep")
        || lower.contains("sleep(")
        || lower.contains("remind_me_in(")
}

/// Normalise a spawn brief for cheap similarity comparison:
/// lowercase ASCII, replace every contiguous ASCII digit run with `#`, and collapse
/// whitespace runs to a single space (trimmed).
#[must_use]
pub fn normalize_brief(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_ws = true;
    let mut in_digits = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            in_digits = false;
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else if ch.is_ascii_digit() {
            in_ws = false;
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            in_ws = false;
            in_digits = false;
            out.push(ch.to_ascii_lowercase());
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Whether two already-normalised briefs are near-identical:
/// their first 200 characters match OR their whitespace token-set Jaccard is `>= 0.9`.
#[must_use]
pub fn briefs_near_identical(a: &str, b: &str) -> bool {
    if a.is_empty() && b.is_empty() {
        return true;
    }
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let pa: String = a.chars().take(BRIEF_PREFIX_COMPARE_CHARS).collect();
    let pb: String = b.chars().take(BRIEF_PREFIX_COMPARE_CHARS).collect();
    if pa == pb {
        return true;
    }
    let set_a: HashSet<&str> = a.split_whitespace().collect();
    let set_b: HashSet<&str> = b.split_whitespace().collect();
    let inter = set_a.intersection(&set_b).count();
    let union = set_a.len() + set_b.len() - inter;
    union > 0 && inter * 10 >= union * 9
}

fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(max_chars).collect();
    if collapsed.chars().count() > max_chars {
        out.push('…');
    }
    out
}
