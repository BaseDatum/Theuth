//! Plain-language approval explanations (single and grouped) using the approval helper model
//! (`ModelRole::Approval`, `CallKind::ApprovalExplain`; design doc 239 §A–§B).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use kameo::actor::ActorRef;
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tools::{
    ApprovalExplainMode, ApprovalExplainState, ApprovalExplained, ApprovalId, ApprovalOutlier,
    ApprovalRequested, ApprovalUxSettings, Risk,
};

/// Timeout for every explanation side call (single or group).
pub const EXPLAIN_TIMEOUT: Duration = Duration::from_secs(6);
/// Token cap for a single-approval explanation (+40 tokens for 248 §6.2 `on_allow`/`on_deny`).
pub const SINGLE_MAX_TOKENS: u32 = 220;
/// Token cap for a group explanation (summary + outlier list).
pub const GROUP_MAX_TOKENS: u32 = 450;
/// Maximum characters kept from the session's last user message for prompt context.
pub const LAST_USER_MAX_CHARS: usize = 300;
/// Maximum args lines per single approval included in prompts.
const MAX_SINGLE_ARGS_LINES: usize = 16;
/// Maximum args lines per member included in a group prompt.
const MAX_GROUP_MEMBER_LINES: usize = 4;
/// Maximum members expanded in full inside a group prompt (rest are counted).
const MAX_GROUP_PROMPT_MEMBERS: usize = 40;

/// Source label shown muted on single approval cards.
pub const SINGLE_SOURCE: &str = "approval model";
/// Source label shown muted on group approval cards.
pub const GROUP_SOURCE: &str = "approval model · 1 call";

/// How `explain_approvals` should explain the requested approvals.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ExplainRequestMode {
    /// One title-model call summarizing the group + picking out outliers.
    #[default]
    Group,
    /// One title-model call per approval id.
    Each,
}

/// Request payload for `explain_approvals`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ExplainApprovalsRequest {
    /// Pending approval UUIDs to explain (in display order; outlier indices refer to this order).
    pub approval_ids: Vec<ApprovalId>,
    /// When `mode == Group`, the group id that `ApprovalExplained.id` / `group_id` will carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub group_id: Option<String>,
    /// `group` (one call + outliers) or `each` (one call per id).
    #[serde(default)]
    pub mode: ExplainRequestMode,
    /// When `true` (Retry or explicit "Explain" button), bypass `skip_obvious` and any cached failure.
    #[serde(default)]
    pub force: bool,
}

/// Supervisor message (`ask` → `bool`) triggered by the `explain_approvals` RPC.
#[derive(Clone, Debug)]
pub struct ExplainApprovals(pub ExplainApprovalsRequest);

/// Internal `Session` actor message: run a cancellable short title-model side call.
#[derive(Debug)]
pub(crate) struct ExplainSideCall {
    pub system: String,
    pub user: String,
    pub budget: Duration,
    pub max_tokens: u32,
    pub cancel: CancellationToken,
}

/// Context passed into single- and group-explanation prompt builders.
#[derive(Clone, Debug, Default)]
pub struct ExplainContext {
    /// Working directory of the session, if known.
    pub cwd: Option<String>,
    /// Session title, if known.
    pub session_title: Option<String>,
    /// Scrubbed, truncated last user message in the session, if any.
    pub last_user_message: Option<String>,
}

/// Parsed single-approval explanation from the title model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleExplanation {
    /// One plain-language sentence describing the call.
    pub text: String,
    /// Optional short caution label (e.g. `"Public"`, `"Deletes"`).
    pub caution: Option<String>,
    /// 248 §6.2: plain-language consequence if allowed.
    pub on_allow: Option<String>,
    /// 248 §6.2: plain-language consequence if denied.
    pub on_deny: Option<String>,
}

/// Parsed group explanation from the title model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupExplanation {
    /// One plain-language sentence summarizing the group.
    pub text: String,
    /// Optional group-level caution label.
    pub caution: Option<String>,
    /// Outlier calls picked out from the group.
    pub outliers: Vec<ApprovalOutlier>,
}

/// System prompt for single-approval plain-language explanation.
pub const SINGLE_SYSTEM: &str = "\
You explain a single pending tool call for a human approver in ONE plain-language sentence.
State what the call actually does — never give a safety verdict, recommendation, or 'approve/deny' advice.
If the call reaches beyond the local workspace or carries an external/destructive consequence (e.g. public exposure, production system, deleting data, writing outside the repo, network/credentials), also emit a short 1-3 word `caution` label (such as \"Public\", \"Production\", \"Outside this repo\", \"Deletes\", \"Network\").
Also include brief one-clause `on_allow` and `on_deny` strings stating what happens in each case.
Reply with a single compact JSON object and nothing else:
{\"text\": \"One plain sentence.\", \"caution\": null, \"on_allow\": \"What happens if allowed.\", \"on_deny\": \"What happens if denied.\"}
or with a caution label:
{\"text\": \"One plain sentence.\", \"caution\": \"Deletes\", \"on_allow\": \"What happens if allowed.\", \"on_deny\": \"What happens if denied.\"}";

/// System prompt for grouped-approval plain-language explanation + outlier detection.
pub const GROUP_SYSTEM: &str = "\
You summarize a batch of pending calls to the SAME tool for a human approver.
Write ONE plain-language sentence describing what the batch does as a whole (never give a safety verdict or 'approve/deny' advice).
Inspect every indexed call carefully: if any call does NOT fit the routine pattern of the batch (for example deletes files, hits production/network/outside the repo, changes permissions, or runs an unusual subcommand), list it in `outliers` by its exact 0-based `index`, with a one-sentence `text` and short 1-3 word `caution` label.
Reply with a single compact JSON object and nothing else:
{\"text\": \"One plain sentence summarizing the group.\", \"caution\": null, \"outliers\": [{\"index\": 2, \"caution\": \"Deletes\", \"text\": \"Deletes temporary build artifacts.\"}]}
If all calls fit the pattern, return an empty `outliers` array.";

/// Build the user prompt for a single approval explanation. All arguments are formatted via
/// [`tools::describe_approval_args`] (which scrubs secret values and preserves placeholders).
#[must_use]
pub fn build_single_prompt(req: &ApprovalRequested, ctx: &ExplainContext) -> String {
    let mut out = String::new();
    out.push_str(&format!("Tool: {}\n", req.tool));
    out.push_str(&format!("Risk: {}\n", req.risk.as_str()));
    if let Some(cwd) = ctx.cwd.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "Working directory: {}\n",
            tools::secrets::redact(cwd)
        ));
    }
    if let Some(title) = ctx.session_title.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!("Session: {}\n", tools::secrets::redact(title)));
    }
    if let Some(msg) = ctx.last_user_message.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "User request: {}\n",
            truncate_clean(msg, LAST_USER_MAX_CHARS)
        ));
    }
    let lines = tools::describe_approval_args(&req.tool, &req.args);
    out.push_str("Arguments:\n");
    if lines.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for line in lines.iter().take(MAX_SINGLE_ARGS_LINES) {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
        if lines.len() > MAX_SINGLE_ARGS_LINES {
            out.push_str(&format!(
                "  ... (+{} more lines)\n",
                lines.len() - MAX_SINGLE_ARGS_LINES
            ));
        }
    }
    out
}

/// Build the user prompt for a group explanation. Members are numbered by 0-based index matching
/// `requests` order so outlier indices map directly back to `ApprovalId`s.
#[must_use]
pub fn build_group_prompt(requests: &[ApprovalRequested], ctx: &ExplainContext) -> String {
    let mut out = String::new();
    if let Some(first) = requests.first() {
        out.push_str(&format!(
            "Tool: {} ({} calls, risk: {})\n",
            first.tool,
            requests.len(),
            first.risk.as_str()
        ));
    }
    if let Some(cwd) = ctx.cwd.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "Working directory: {}\n",
            tools::secrets::redact(cwd)
        ));
    }
    if let Some(title) = ctx.session_title.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!("Session: {}\n", tools::secrets::redact(title)));
    }
    if let Some(msg) = ctx.last_user_message.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "User request: {}\n",
            truncate_clean(msg, LAST_USER_MAX_CHARS)
        ));
    }
    out.push_str("Calls:\n");
    for (idx, req) in requests.iter().take(MAX_GROUP_PROMPT_MEMBERS).enumerate() {
        let lines = tools::describe_approval_args(&req.tool, &req.args);
        let summary = if lines.is_empty() {
            "(no args)".to_owned()
        } else {
            lines
                .iter()
                .take(MAX_GROUP_MEMBER_LINES)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ")
        };
        out.push_str(&format!("[{idx}] {summary}\n"));
    }
    if requests.len() > MAX_GROUP_PROMPT_MEMBERS {
        out.push_str(&format!(
            "... (+{} more calls omitted)\n",
            requests.len() - MAX_GROUP_PROMPT_MEMBERS
        ));
    }
    out
}

/// Clean a user message string for prompt context (strip clock prefix, redact secrets, truncate).
#[must_use]
pub fn scrub_last_user_message(raw: &str) -> String {
    let stripped = crate::clock::strip(raw);
    let redacted = tools::secrets::redact(stripped);
    truncate_clean(&redacted, LAST_USER_MAX_CHARS)
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Strip markdown code fences (```json ... ```) and surrounding whitespace.
fn strip_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = match rest.find('\n') {
        Some(i) => &rest[i + 1..],
        None => rest,
    };
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

/// Extract the first `{ ... }` JSON object slice from `raw`, if any.
fn extract_json_object(raw: &str) -> Option<&str> {
    let s = strip_fences(raw);
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end <= start {
        return None;
    }
    Some(&s[start..=end])
}

fn clean_sentence(s: &str) -> Option<String> {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn clean_caution(c: Option<&str>) -> Option<String> {
    let s = c?.trim().trim_end_matches(':').trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("null") {
        None
    } else {
        Some(s.to_owned())
    }
}

#[derive(Deserialize)]
struct RawSingle {
    text: Option<String>,
    caution: Option<String>,
    on_allow: Option<String>,
    on_deny: Option<String>,
}

/// Leniently parse a single-approval explanation response. Accepts JSON (`{"text", "caution", "on_allow", "on_deny"}`)
/// optionally inside markdown code fences, or falls back to a plain single-line sentence
/// (recognizing `Caution: <label> — <sentence>` / `<LABEL>: <sentence>`).
#[must_use]
pub fn parse_single_response(raw: &str) -> Option<SingleExplanation> {
    if let Some(json_slice) = extract_json_object(raw)
        && let Ok(parsed) = serde_json::from_str::<RawSingle>(json_slice)
        && let Some(text) = parsed.text.as_deref().and_then(clean_sentence)
    {
        return Some(SingleExplanation {
            text,
            caution: clean_caution(parsed.caution.as_deref()),
            on_allow: parsed.on_allow.as_deref().and_then(clean_sentence),
            on_deny: parsed.on_deny.as_deref().and_then(clean_sentence),
        });
    }

    // Fallback: first non-empty line after stripping fences.
    let stripped = strip_fences(raw);
    let first_line = stripped
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('{') && !l.starts_with('}'))?;

    // Check for known caution prefixes like "Public: ...", "Deletes — ...", "Production - ...".
    if let Some((prefix, rest)) = split_caution_prefix(first_line)
        && let Some(text) = clean_sentence(rest)
    {
        return Some(SingleExplanation {
            text,
            caution: Some(prefix),
            on_allow: None,
            on_deny: None,
        });
    }

    clean_sentence(first_line).map(|text| SingleExplanation {
        text,
        caution: None,
        on_allow: None,
        on_deny: None,
    })
}

fn split_caution_prefix(line: &str) -> Option<(String, &str)> {
    const KNOWN: &[&str] = &[
        "Public",
        "Production",
        "Outside this repo",
        "Deletes",
        "Network",
        "Credentials",
        "Secrets",
        "System",
        "Warning",
    ];
    for label in KNOWN {
        let lower_line = line.to_ascii_lowercase();
        let lower_label = label.to_ascii_lowercase();
        if let Some(after) = lower_line.strip_prefix(&lower_label) {
            let offset = label.len();
            let rest = &line[offset..];
            let sep_rest = rest
                .strip_prefix(':')
                .or_else(|| rest.strip_prefix(" — "))
                .or_else(|| rest.strip_prefix(" - "))
                .or_else(|| rest.strip_prefix("—"));
            if let Some(body) = sep_rest
                && !after.is_empty()
            {
                return Some(((*label).to_owned(), body));
            }
        }
    }
    None
}

#[derive(Deserialize)]
struct RawOutlier {
    index: Option<i64>,
    text: Option<String>,
    caution: Option<String>,
}

#[derive(Deserialize)]
struct RawGroup {
    text: Option<String>,
    caution: Option<String>,
    #[serde(default)]
    outliers: Vec<RawOutlier>,
}

/// Leniently parse a group explanation response and resolve valid 0-based outlier indices to exact
/// [`ApprovalId`]s from `approval_ids`. Out-of-range, negative, or duplicate indices are safely
/// dropped. When `explain_flagged` is `false`, outlier texts are cleared to empty string (or
/// omitted if no outliers should carry per-call explanations — the outlier index & caution stay
/// intact so the UI can still flag the row).
#[must_use]
pub fn parse_group_response(
    raw: &str,
    approval_ids: &[ApprovalId],
    explain_flagged: bool,
) -> Option<GroupExplanation> {
    if let Some(json_slice) = extract_json_object(raw)
        && let Ok(parsed) = serde_json::from_str::<RawGroup>(json_slice)
        && let Some(text) = parsed.text.as_deref().and_then(clean_sentence)
    {
        let mut seen = HashSet::new();
        let mut outliers = Vec::new();
        for o in parsed.outliers {
            let Some(raw_idx) = o.index else {
                continue;
            };
            let Ok(idx) = usize::try_from(raw_idx) else {
                continue;
            };
            let Some(&approval_id) = approval_ids.get(idx) else {
                continue;
            };
            if !seen.insert(idx) {
                continue;
            }
            let outlier_text = if explain_flagged {
                o.text
                    .as_deref()
                    .and_then(clean_sentence)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            outliers.push(ApprovalOutlier {
                index: idx as u32,
                approval_id,
                text: outlier_text,
                caution: clean_caution(o.caution.as_deref()),
            });
        }
        return Some(GroupExplanation {
            text,
            caution: clean_caution(parsed.caution.as_deref()),
            outliers,
        });
    }

    // Fallback: treat as a plain summary sentence with no outliers.
    parse_single_response(raw).map(|s| GroupExplanation {
        text: s.text,
        caution: s.caution,
        outliers: Vec::new(),
    })
}

/// Decide whether an incoming approval is eligible for UI same-tool grouping (and should therefore
/// wait briefly or rely on group explanation when `group_similar` is on and `explain_mode == Group`).
/// Hard safety invariants: destructive, always_ask, human_only, secret_reads, `share_publish` and
/// `chat_share` are NEVER grouped.
#[must_use]
pub fn is_groupable_approval(req: &ApprovalRequested, settings: &ApprovalUxSettings) -> bool {
    if !settings.group_similar {
        return false;
    }
    if req.risk == Risk::Destructive
        || req.always_ask
        || req.human_only
        || !req.secret_reads.is_empty()
        || req.tool == "share_publish"
        || req.tool == "chat_share"
    {
        return false;
    }
    matches!(req.risk, Risk::ReadOnly | Risk::Mutating)
}

/// Map a side-call error string to the concise user-facing error text shown on State 5 cards.
#[must_use]
pub fn format_explain_error(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        "model timed out".to_owned()
    } else if lower.contains("no session") || lower.contains("no model") {
        "no model configured".to_owned()
    } else {
        "model unavailable".to_owned()
    }
}

/// Helper to build an [`ApprovalExplained`] event for a single approval.
#[must_use]
pub fn single_event(
    id: ApprovalId,
    session: SessionId,
    state: ApprovalExplainState,
    text: Option<String>,
    caution: Option<String>,
    error: Option<String>,
    source: Option<String>,
) -> ApprovalExplained {
    ApprovalExplained {
        id: id.0.to_string(),
        session,
        group_id: None,
        state,
        text,
        caution,
        error,
        source,
        outliers: Vec::new(),
        on_allow: None,
        on_deny: None,
    }
}

/// Helper to build an [`ApprovalExplained`] event for an approval group.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn group_event(
    group_id: String,
    session: SessionId,
    state: ApprovalExplainState,
    text: Option<String>,
    caution: Option<String>,
    error: Option<String>,
    source: Option<String>,
    outliers: Vec<ApprovalOutlier>,
) -> ApprovalExplained {
    ApprovalExplained {
        id: group_id.clone(),
        session,
        group_id: Some(group_id),
        state,
        text,
        caution,
        error,
        source,
        outliers,
        on_allow: None,
        on_deny: None,
    }
}

/// Tracks in-flight explanation tasks and their cancellation tokens so deciding an approval
/// immediately aborts any in-flight title-model call (State 6) and suppresses stale events.
#[derive(Default)]
pub struct ExplainTracker {
    /// Active single-approval cancellation tokens by approval id.
    single_cancels: HashMap<ApprovalId, CancellationToken>,
    /// Active group cancellation tokens by group id, along with the member ids in that group.
    group_cancels: HashMap<String, (CancellationToken, Vec<ApprovalId>)>,
    /// Recently resolved approval ids so late tasks never emit stale `Ready`/`Failed`.
    resolved: HashSet<ApprovalId>,
}

impl ExplainTracker {
    /// Register a new single-approval explanation token, cancelling any prior in-flight one for `id`.
    pub fn start_single(&mut self, id: ApprovalId) -> CancellationToken {
        self.resolved.remove(&id);
        if let Some(prev) = self.single_cancels.remove(&id) {
            prev.cancel();
        }
        let token = CancellationToken::new();
        self.single_cancels.insert(id, token.clone());
        token
    }

    /// Register a new group explanation token, cancelling any prior in-flight one for `group_id`.
    pub fn start_group(&mut self, group_id: String, members: Vec<ApprovalId>) -> CancellationToken {
        if let Some((prev, _)) = self.group_cancels.remove(&group_id) {
            prev.cancel();
        }
        let token = CancellationToken::new();
        self.group_cancels
            .insert(group_id, (token.clone(), members));
        token
    }

    /// Cancel any in-flight single explanation for `id` (and any group explanation whose members are
    /// now all resolved). Returns `true` if an in-flight single explanation was cancelled.
    pub fn on_resolved(&mut self, id: ApprovalId) -> bool {
        self.resolved.insert(id);
        let cancelled_single = if let Some(tok) = self.single_cancels.remove(&id) {
            tok.cancel();
            true
        } else {
            false
        };
        let mut cancel_groups = Vec::new();
        for (gid, (tok, members)) in &self.group_cancels {
            if members.contains(&id) && members.iter().all(|m| self.resolved.contains(m)) {
                tok.cancel();
                cancel_groups.push(gid.clone());
            }
        }
        for gid in cancel_groups {
            self.group_cancels.remove(&gid);
        }
        cancelled_single
    }

    /// Remove a finished single token if it is still the active one.
    pub fn finish_single(&mut self, id: ApprovalId, token: &CancellationToken) {
        if let Some(cur) = self.single_cancels.get(&id)
            && cur.is_cancelled() == token.is_cancelled()
        {
            self.single_cancels.remove(&id);
        }
    }

    /// Remove a finished group token.
    pub fn finish_group(&mut self, group_id: &str) {
        self.group_cancels.remove(group_id);
    }

    /// True if `id` was resolved.
    #[must_use]
    pub fn is_resolved(&self, id: ApprovalId) -> bool {
        self.resolved.contains(&id)
    }

    /// True if every member in `members` has been resolved.
    #[must_use]
    pub fn all_resolved(&self, members: &[ApprovalId]) -> bool {
        !members.is_empty() && members.iter().all(|m| self.resolved.contains(m))
    }
}

/// Check if an approval should be skipped for automatic explanation according to `settings`.
#[must_use]
pub fn should_skip_auto_single(
    req: &ApprovalRequested,
    settings: &ApprovalUxSettings,
    force: bool,
) -> Option<ApprovalExplainState> {
    if !force && settings.explain_mode == ApprovalExplainMode::Off {
        return None;
    }
    if !force && settings.skip_obvious && tools::is_obvious_approval(&req.tool, &req.args, req.risk)
    {
        return Some(ApprovalExplainState::Obvious);
    }
    None
}

/// Resolve the live [`ApprovalUxSettings`] from the registered `ToolRegistry` actor, falling back
/// to defaults if the registry is not running.
pub async fn current_settings() -> ApprovalUxSettings {
    match ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR) {
        Ok(Some(reg)) => reg
            .ask(tools::GetApprovalUxSettings)
            .await
            .unwrap_or_default(),
        _ => ApprovalUxSettings::default(),
    }
}

/// Run the full single-approval explanation lifecycle (States 1–6) using `invoke` as the model
/// runner and `publish` as the event sink. Used both by `Agents` (wired to `Session::ExplainSideCall`
/// and `rt.publish`) and by unit tests.
pub async fn execute_single_explain<F, Fut, P, PFut>(
    req: ApprovalRequested,
    ctx: ExplainContext,
    settings: ApprovalUxSettings,
    force: bool,
    tracker: std::sync::Arc<tokio::sync::Mutex<ExplainTracker>>,
    invoke: F,
    mut publish: P,
) where
    F: FnOnce(String, String, Duration, u32, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
    P: FnMut(ApprovalExplained) -> PFut,
    PFut: std::future::Future<Output = ()>,
{
    let session = req.root_session.unwrap_or(req.session);
    if !force && settings.explain_mode == ApprovalExplainMode::Off {
        return;
    }
    if !force && settings.skip_obvious && tools::is_obvious_approval(&req.tool, &req.args, req.risk)
    {
        publish(single_event(
            req.id,
            session,
            ApprovalExplainState::Obvious,
            None,
            None,
            None,
            None,
        ))
        .await;
        return;
    }

    let cancel = {
        let mut guard = tracker.lock().await;
        if guard.is_resolved(req.id) {
            return;
        }
        guard.start_single(req.id)
    };

    publish(single_event(
        req.id,
        session,
        ApprovalExplainState::Explaining,
        None,
        None,
        None,
        Some(SINGLE_SOURCE.to_owned()),
    ))
    .await;

    let prompt = build_single_prompt(&req, &ctx);
    let reply = invoke(
        SINGLE_SYSTEM.to_owned(),
        prompt,
        EXPLAIN_TIMEOUT,
        SINGLE_MAX_TOKENS,
        cancel.clone(),
    )
    .await;

    let still_active = {
        let mut guard = tracker.lock().await;
        let resolved = guard.is_resolved(req.id);
        guard.finish_single(req.id, &cancel);
        !resolved && !cancel.is_cancelled()
    };
    if !still_active {
        return;
    }

    match reply {
        Ok(raw) => match parse_single_response(&raw) {
            Some(parsed) => {
                let mut ev = single_event(
                    req.id,
                    session,
                    ApprovalExplainState::Ready,
                    Some(parsed.text),
                    parsed.caution,
                    None,
                    Some(SINGLE_SOURCE.to_owned()),
                );
                ev.on_allow = parsed.on_allow;
                ev.on_deny = parsed.on_deny;
                publish(ev).await;
            }
            None => {
                publish(single_event(
                    req.id,
                    session,
                    ApprovalExplainState::Failed,
                    None,
                    None,
                    Some("empty explanation".to_owned()),
                    Some(SINGLE_SOURCE.to_owned()),
                ))
                .await;
            }
        },
        Err(err) => {
            if cancel.is_cancelled() {
                return;
            }
            publish(single_event(
                req.id,
                session,
                ApprovalExplainState::Failed,
                None,
                None,
                Some(format_explain_error(&err)),
                Some(SINGLE_SOURCE.to_owned()),
            ))
            .await;
        }
    }
}

/// Run the full group-approval explanation lifecycle (States 1, 2/3 with outliers, 5, 6).
#[allow(clippy::too_many_arguments)]
pub async fn execute_group_explain<F, Fut, P, PFut>(
    group_id: String,
    requests: Vec<ApprovalRequested>,
    ctx: ExplainContext,
    settings: ApprovalUxSettings,
    force: bool,
    tracker: std::sync::Arc<tokio::sync::Mutex<ExplainTracker>>,
    invoke: F,
    mut publish: P,
) where
    F: FnOnce(String, String, Duration, u32, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
    P: FnMut(ApprovalExplained) -> PFut,
    PFut: std::future::Future<Output = ()>,
{
    let Some(first) = requests.first() else {
        return;
    };
    if !force && settings.explain_mode == ApprovalExplainMode::Off {
        return;
    }
    let session = first.root_session.unwrap_or(first.session);
    let ids: Vec<ApprovalId> = requests.iter().map(|r| r.id).collect();

    let cancel = {
        let mut guard = tracker.lock().await;
        if guard.all_resolved(&ids) {
            return;
        }
        guard.start_group(group_id.clone(), ids.clone())
    };

    publish(group_event(
        group_id.clone(),
        session,
        ApprovalExplainState::Explaining,
        None,
        None,
        None,
        Some(GROUP_SOURCE.to_owned()),
        Vec::new(),
    ))
    .await;

    let prompt = build_group_prompt(&requests, &ctx);
    let reply = invoke(
        GROUP_SYSTEM.to_owned(),
        prompt,
        EXPLAIN_TIMEOUT,
        GROUP_MAX_TOKENS,
        cancel.clone(),
    )
    .await;

    let still_active = {
        let mut guard = tracker.lock().await;
        let all_done = guard.all_resolved(&ids);
        guard.finish_group(&group_id);
        !all_done && !cancel.is_cancelled()
    };
    if !still_active {
        return;
    }

    match reply {
        Ok(raw) => match parse_group_response(&raw, &ids, settings.explain_flagged) {
            Some(parsed) => {
                publish(group_event(
                    group_id,
                    session,
                    ApprovalExplainState::Ready,
                    Some(parsed.text),
                    parsed.caution,
                    None,
                    Some(GROUP_SOURCE.to_owned()),
                    parsed.outliers,
                ))
                .await;
            }
            None => {
                publish(group_event(
                    group_id,
                    session,
                    ApprovalExplainState::Failed,
                    None,
                    None,
                    Some("empty explanation".to_owned()),
                    Some(GROUP_SOURCE.to_owned()),
                    Vec::new(),
                ))
                .await;
            }
        },
        Err(err) => {
            if cancel.is_cancelled() {
                return;
            }
            publish(group_event(
                group_id,
                session,
                ApprovalExplainState::Failed,
                None,
                None,
                Some(format_explain_error(&err)),
                Some(GROUP_SOURCE.to_owned()),
                Vec::new(),
            ))
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Mutex;
    use uuid::Uuid;

    fn sample_req(tool: &str, args: serde_json::Value, risk: Risk) -> ApprovalRequested {
        ApprovalRequested {
            id: ApprovalId(Uuid::new_v4()),
            session: SessionId(Uuid::new_v4()),
            tool: tool.to_owned(),
            args,
            risk,
            human_only: false,
            always_ask: false,
            always_ask_why: None,
            secret_reads: Vec::new(),
            root_session: None,
            deadline_ms: None,
            requested_by: None,
        }
    }

    #[test]
    fn single_prompt_includes_context_and_redacted_args() {
        let req = sample_req(
            "shell",
            json!({ "command": "curl -H 'Authorization: Bearer {{secret:API_KEY}}' https://api.example.com" }),
            Risk::Mutating,
        );
        let ctx = ExplainContext {
            cwd: Some("/Users/sky/repo".to_owned()),
            session_title: Some("Deploy service".to_owned()),
            last_user_message: Some("Check the staging health endpoint".to_owned()),
        };
        let prompt = build_single_prompt(&req, &ctx);
        assert!(prompt.contains("Tool: shell"));
        assert!(prompt.contains("Risk: mutating"));
        assert!(prompt.contains("Working directory: /Users/sky/repo"));
        assert!(prompt.contains("Session: Deploy service"));
        assert!(prompt.contains("User request: Check the staging health endpoint"));
        assert!(prompt.contains("{{secret:API_KEY}}"));
    }

    #[test]
    fn parse_single_handles_json_fences_and_caution_prefixes() {
        let fenced = "```json\n{\"text\": \"Deletes every file in /tmp/cache.\", \"caution\": \"Deletes\"}\n```";
        let parsed = parse_single_response(fenced).expect("should parse fenced json");
        assert_eq!(parsed.text, "Deletes every file in /tmp/cache.");
        assert_eq!(parsed.caution.as_deref(), Some("Deletes"));

        let plain_null = r#"{"text": "Runs the test suite for crates/tools.", "caution": null}"#;
        let parsed = parse_single_response(plain_null).expect("should parse null caution");
        assert_eq!(parsed.text, "Runs the test suite for crates/tools.");
        assert_eq!(parsed.caution, None);

        let fallback = "Public: Publishes the workspace directory to a public URL.";
        let parsed = parse_single_response(fallback).expect("should parse prefix fallback");
        assert_eq!(
            parsed.text,
            "Publishes the workspace directory to a public URL."
        );
        assert_eq!(parsed.caution.as_deref(), Some("Public"));
    }

    #[test]
    fn parse_group_maps_valid_outlier_indices_and_drops_invalid_or_duplicate() {
        let ids: Vec<ApprovalId> = (0..4).map(|_| ApprovalId(Uuid::new_v4())).collect();
        let raw = r#"```json
        {
            "text": "Runs cargo test across workspace crates.",
            "caution": null,
            "outliers": [
                {"index": 2, "caution": "Deletes", "text": "Removes the target directory."},
                {"index": 2, "caution": "Deletes", "text": "Duplicate index should be dropped."},
                {"index": 99, "caution": "Network", "text": "Out of bounds."},
                {"index": -1, "caution": "Public", "text": "Negative index."}
            ]
        }
        ```"#;
        let parsed = parse_group_response(raw, &ids, true).expect("should parse group");
        assert_eq!(parsed.text, "Runs cargo test across workspace crates.");
        assert_eq!(parsed.caution, None);
        assert_eq!(parsed.outliers.len(), 1);
        assert_eq!(parsed.outliers[0].index, 2);
        assert_eq!(parsed.outliers[0].approval_id, ids[2]);
        assert_eq!(parsed.outliers[0].caution.as_deref(), Some("Deletes"));
        assert_eq!(parsed.outliers[0].text, "Removes the target directory.");

        let no_text = parse_group_response(raw, &ids, false).expect("should parse group");
        assert_eq!(no_text.outliers.len(), 1);
        assert_eq!(no_text.outliers[0].approval_id, ids[2]);
        assert_eq!(no_text.outliers[0].text, "");
        assert_eq!(no_text.outliers[0].caution.as_deref(), Some("Deletes"));
    }

    #[test]
    fn groupable_enforces_hard_safety_invariants() {
        let settings = ApprovalUxSettings::default();
        let mut req = sample_req("shell", json!({"command": "cargo test"}), Risk::Mutating);
        assert!(is_groupable_approval(&req, &settings));

        req.risk = Risk::Destructive;
        assert!(!is_groupable_approval(&req, &settings));

        req.risk = Risk::Mutating;
        req.always_ask = true;
        assert!(!is_groupable_approval(&req, &settings));

        req.always_ask = false;
        req.human_only = true;
        assert!(!is_groupable_approval(&req, &settings));

        req.human_only = false;
        req.tool = "share_publish".to_owned();
        assert!(!is_groupable_approval(&req, &settings));
    }

    #[tokio::test]
    async fn single_explain_respects_off_obvious_and_force() {
        let req = sample_req("read_file", json!({"path": "src/lib.rs"}), Risk::ReadOnly);
        let tracker = Arc::new(Mutex::new(ExplainTracker::default()));

        // explain_mode == Off skips everything when force == false
        let off = ApprovalUxSettings {
            explain_mode: ApprovalExplainMode::Off,
            ..Default::default()
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let evs = events.clone();
        execute_single_explain(
            req.clone(),
            ExplainContext::default(),
            off,
            false,
            tracker.clone(),
            |_, _, _, _, _| async { Ok(r#"{"text":"should not run"}"#.to_owned()) },
            move |e| {
                let evs = evs.clone();
                async move { evs.lock().await.push(e) }
            },
        )
        .await;
        assert!(events.lock().await.is_empty());

        // skip_obvious emits Obvious without calling the model
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_c = called.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let evs = events.clone();
        execute_single_explain(
            req.clone(),
            ExplainContext::default(),
            ApprovalUxSettings::default(),
            false,
            tracker.clone(),
            move |_, _, _, _, _| {
                called_c.store(true, std::sync::atomic::Ordering::SeqCst);
                async { Ok(r#"{"text":"should not run"}"#.to_owned()) }
            },
            move |e| {
                let evs = evs.clone();
                async move { evs.lock().await.push(e) }
            },
        )
        .await;
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        let got = events.lock().await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, ApprovalExplainState::Obvious);

        // force: true bypasses skip_obvious
        let events = Arc::new(Mutex::new(Vec::new()));
        let evs = events.clone();
        execute_single_explain(
            req,
            ExplainContext::default(),
            ApprovalUxSettings::default(),
            true,
            tracker,
            |_, _, _, _, _| async {
                Ok(r#"{"text":"Reads src/lib.rs.","caution":null}"#.to_owned())
            },
            move |e| {
                let evs = evs.clone();
                async move { evs.lock().await.push(e) }
            },
        )
        .await;
        let got = events.lock().await;
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].state, ApprovalExplainState::Explaining);
        assert_eq!(got[1].state, ApprovalExplainState::Ready);
        assert_eq!(got[1].text.as_deref(), Some("Reads src/lib.rs."));
        assert_eq!(got[1].source.as_deref(), Some(SINGLE_SOURCE));
    }

    #[tokio::test]
    async fn single_explain_cancels_on_resolve_and_suppresses_stale_ready() {
        let req = sample_req(
            "shell",
            json!({"command": "curl https://example.com"}),
            Risk::Mutating,
        );
        let id = req.id;
        let tracker = Arc::new(Mutex::new(ExplainTracker::default()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let evs = events.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (cancelled_tx, cancelled_rx) = tokio::sync::oneshot::channel();

        let task = tokio::spawn(execute_single_explain(
            req,
            ExplainContext::default(),
            ApprovalUxSettings::default(),
            false,
            tracker.clone(),
            move |_, _, _, _, cancel| async move {
                let _ = started_tx.send(());
                cancel.cancelled().await;
                let _ = cancelled_tx.send(true);
                // Even if the runner somehow returned Ok after cancel, no stale Ready may emit.
                Ok(r#"{"text":"Stale explanation."}"#.to_owned())
            },
            move |e| {
                let evs = evs.clone();
                async move { evs.lock().await.push(e) }
            },
        ));

        started_rx.await.unwrap();
        let was_inflight = tracker.lock().await.on_resolved(id);
        assert!(was_inflight);
        assert!(cancelled_rx.await.unwrap());
        task.await.unwrap();

        let got = events.lock().await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, ApprovalExplainState::Explaining);
    }

    #[tokio::test]
    async fn single_explain_timeout_emits_failed_with_timed_out_message() {
        let req = sample_req(
            "shell",
            json!({"command": "curl https://example.com"}),
            Risk::Mutating,
        );
        let tracker = Arc::new(Mutex::new(ExplainTracker::default()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let evs = events.clone();

        execute_single_explain(
            req,
            ExplainContext::default(),
            ApprovalUxSettings::default(),
            false,
            tracker,
            |_, _, _, _, _| async { Err("timed out".to_owned()) },
            move |e| {
                let evs = evs.clone();
                async move { evs.lock().await.push(e) }
            },
        )
        .await;

        let got = events.lock().await;
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].state, ApprovalExplainState::Explaining);
        assert_eq!(got[1].state, ApprovalExplainState::Failed);
        assert_eq!(got[1].error.as_deref(), Some("model timed out"));
    }

    #[tokio::test]
    async fn group_explain_emits_outliers_and_cancels_when_all_members_resolve() {
        let reqs = vec![
            sample_req(
                "shell",
                json!({"command": "cargo test -p tools"}),
                Risk::Mutating,
            ),
            sample_req(
                "shell",
                json!({"command": "cargo test -p agent"}),
                Risk::Mutating,
            ),
            sample_req("shell", json!({"command": "rm -rf target"}), Risk::Mutating),
        ];
        let outlier_id = reqs[2].id;
        let tracker = Arc::new(Mutex::new(ExplainTracker::default()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let evs = events.clone();

        execute_group_explain(
            "group:root:shell:mutating:1".to_owned(),
            reqs.clone(),
            ExplainContext::default(),
            ApprovalUxSettings::default(),
            false,
            tracker.clone(),
            |_, _, _, _, _| async {
                Ok(r#"{"text":"Runs cargo tests across crates.","caution":null,"outliers":[{"index":2,"caution":"Deletes","text":"Deletes the target build directory."}]}"#.to_owned())
            },
            move |e| {
                let evs = evs.clone();
                async move { evs.lock().await.push(e) }
            },
        )
        .await;

        let got = events.lock().await;
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].state, ApprovalExplainState::Explaining);
        assert_eq!(
            got[0].group_id.as_deref(),
            Some("group:root:shell:mutating:1")
        );
        assert_eq!(got[1].state, ApprovalExplainState::Ready);
        assert_eq!(got[1].source.as_deref(), Some(GROUP_SOURCE));
        assert_eq!(got[1].outliers.len(), 1);
        assert_eq!(got[1].outliers[0].approval_id, outlier_id);
        assert_eq!(got[1].outliers[0].caution.as_deref(), Some("Deletes"));
        drop(got);

        // Resolving all members cancels an in-flight group explanation.
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (cancelled_tx, cancelled_rx) = tokio::sync::oneshot::channel();
        let events2 = Arc::new(Mutex::new(Vec::new()));
        let evs2 = events2.clone();
        let ids: Vec<ApprovalId> = reqs.iter().map(|r| r.id).collect();
        let task = tokio::spawn(execute_group_explain(
            "group:root:shell:mutating:2".to_owned(),
            reqs,
            ExplainContext::default(),
            ApprovalUxSettings::default(),
            false,
            tracker.clone(),
            move |_, _, _, _, cancel| async move {
                let _ = started_tx.send(());
                cancel.cancelled().await;
                let _ = cancelled_tx.send(true);
                Ok(r#"{"text":"stale"}"#.to_owned())
            },
            move |e| {
                let evs2 = evs2.clone();
                async move { evs2.lock().await.push(e) }
            },
        ));
        started_rx.await.unwrap();
        for id in ids {
            tracker.lock().await.on_resolved(id);
        }
        assert!(cancelled_rx.await.unwrap());
        task.await.unwrap();
        let got2 = events2.lock().await;
        assert_eq!(got2.len(), 1);
        assert_eq!(got2[0].state, ApprovalExplainState::Explaining);
    }

    #[test]
    fn parse_single_response_extracts_on_allow_and_on_deny() {
        let raw = r#"{"text":"Deletes target/ for a clean rebuild.","caution":"Deletes","on_allow":"Rebuilds cleanly; waiting tests resume.","on_deny":"Build fixer stops and reports back."}"#;
        let parsed = parse_single_response(raw).expect("valid single explanation");
        assert_eq!(parsed.text, "Deletes target/ for a clean rebuild.");
        assert_eq!(parsed.caution.as_deref(), Some("Deletes"));
        assert_eq!(
            parsed.on_allow.as_deref(),
            Some("Rebuilds cleanly; waiting tests resume.")
        );
        assert_eq!(
            parsed.on_deny.as_deref(),
            Some("Build fixer stops and reports back.")
        );
    }
}
