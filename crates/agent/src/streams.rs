//! Session-level parallel stream bookkeeping (design doc 238, generalized to any log-mode session).
//!
//! Shared by both Roster desk streams and ordinary log-mode chat streams:
//! - Stream registry (`register_stream` / `unregister_stream` / `live_streams_of` / auto labels)
//! - Opening `<stream>` notice and closing `<stream sN done>` notice
//! - Sibling-note tool-call classification, file-touch overlap tracking, and per-turn batching
//! - Stream-end summary formatting and ledger entry formatting

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use runtime::SessionId;

/// 238 D5: one qualifying event buffered during a stream's turn for sibling-note fan-out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteClause {
    /// Sent to every other live stream of the root session.
    Broadcast(String),
    /// Sent only to live streams that have also touched this normalized path.
    FileTouch(PathBuf),
}

/// Live stream metadata stored in [`StreamRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamMeta {
    /// Root session id (stream 0 — a desk or a regular log-mode chat).
    pub root: SessionId,
    /// Episode stream label (`"s1"`, `"s2"`, …).
    pub label: String,
    /// Bare agent name when the root session is a desk; `None` for a normal chat.
    pub agent: Option<String>,
}

/// One live parallel stream tracked by [`StreamRegistry`].
#[derive(Clone, Debug)]
pub struct LiveStream {
    /// Root session id (stream 0).
    pub root: SessionId,
    /// Episode stream label (`"s1"`, `"s2"`, …).
    pub label: String,
    /// Bare agent name for desk streams; `None` for normal chats.
    pub agent: Option<String>,
    /// Completed turns in this stream.
    pub turns: u32,
    /// Direct session USD spend snapshot when the stream started (for stream-end cost delta).
    pub start_cost_usd: f64,
    /// Qualifying clauses buffered during the current turn, flushed at `TurnFinished`.
    pub pending_notes: Vec<NoteClause>,
    /// Whether `Agents` should automatically close this stream when its turn finishes with no live
    /// children (true for chat / `fork_stream_send` streams; false for Roster-managed desk streams
    /// whose wake/nudge judgment decides when to close).
    pub auto_end: bool,
}

/// Formatted outputs produced when a parallel stream closes.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamCloseOutput {
    /// Root session id (stream 0).
    pub root: SessionId,
    /// Stream label (`"s1"`, `"s2"`, …).
    pub label: String,
    /// Total completed turns in the stream.
    pub turns: u32,
    /// Direct spend delta in USD.
    pub cost_usd: f64,
    /// Closed summary line for the shared desk/session ledger.
    pub ledger_text: String,
    /// Passive `<stream sN done> …` note delivered to stream 0.
    pub done_note: String,
}

#[derive(Clone, Debug)]
struct RootStreams {
    /// Next stream number for this root session (starts at 1).
    next_stream_n: u32,
    /// Live parallel streams keyed by stream session id.
    streams: HashMap<SessionId, LiveStream>,
    /// Stream 0's qualifying clauses buffered during its current turn.
    pending_notes: Vec<NoteClause>,
    /// Normalized file path → live streams (including stream 0) that touched it.
    file_touches: HashMap<PathBuf, HashSet<SessionId>>,
    /// In-flight tool calls `call_id → (session, tool_name, args)`.
    active_calls: HashMap<String, (SessionId, String, serde_json::Value)>,
}

impl Default for RootStreams {
    fn default() -> Self {
        Self {
            next_stream_n: 1,
            streams: HashMap::new(),
            pending_notes: Vec::new(),
            file_touches: HashMap::new(),
            active_calls: HashMap::new(),
        }
    }
}

/// Session-level registry tracking live parallel streams, sibling notes, and file-touch overlaps
/// for any log-mode root session (desk or chat).
#[derive(Clone, Debug, Default)]
pub struct StreamRegistry {
    roots: HashMap<SessionId, RootStreams>,
    /// Reverse index `stream_id → root_id` for O(1) lookup on events.
    stream_to_root: HashMap<SessionId, SessionId>,
}

impl StreamRegistry {
    /// Next auto-assigned stream number (`1` for `"s1"`, etc.) for `root`.
    pub fn next_stream_n(&self, root: SessionId) -> u32 {
        self.roots.get(&root).map_or(1, |r| r.next_stream_n)
    }

    /// Next auto-assigned stream label (`"s1"`, `"s2"`, …) for `root`, advancing past `min_n`.
    pub fn next_label(&self, root: SessionId, min_n: u32) -> String {
        let n = self.next_stream_n(root).max(min_n).max(1);
        format!("s{n}")
    }

    /// Register a newly forked live parallel stream under `root`.
    pub fn register_stream(
        &mut self,
        stream: SessionId,
        root: SessionId,
        label: impl Into<String>,
        agent: Option<String>,
        start_cost_usd: f64,
        auto_end: bool,
    ) {
        let label = label.into();
        let entry = self.roots.entry(root).or_default();
        if let Some(n) = parse_stream_num(&label) {
            entry.next_stream_n = entry.next_stream_n.max(n.saturating_add(1));
        }
        entry.streams.insert(
            stream,
            LiveStream {
                root,
                label,
                agent,
                turns: 0,
                start_cost_usd,
                pending_notes: Vec::new(),
                auto_end,
            },
        );
        self.stream_to_root.insert(stream, root);
    }

    /// Remove `stream` from the live registry, cleaning up its file-touch and in-flight call state.
    pub fn unregister_stream(&mut self, stream: SessionId) -> Option<LiveStream> {
        let root = self.stream_to_root.remove(&stream)?;
        let entry = self.roots.get_mut(&root)?;
        let removed = entry.streams.remove(&stream);
        entry.file_touches.retain(|_, set| {
            set.remove(&stream);
            !set.is_empty()
        });
        entry.active_calls.retain(|_, (s, _, _)| *s != stream);
        if entry.streams.is_empty() {
            entry.pending_notes.clear();
            entry.file_touches.clear();
            entry.active_calls.clear();
        }
        removed
    }

    /// Remove a root session and all of its tracked streams (e.g. on session deletion).
    pub fn forget_session(&mut self, session: SessionId) {
        if self.stream_to_root.contains_key(&session) {
            self.unregister_stream(session);
        }
        if let Some(entry) = self.roots.remove(&session) {
            for sid in entry.streams.keys() {
                self.stream_to_root.remove(sid);
            }
        }
    }

    /// Metadata for a live stream, if registered.
    pub fn stream_meta(&self, stream: SessionId) -> Option<StreamMeta> {
        let root = *self.stream_to_root.get(&stream)?;
        let st = self.roots.get(&root)?.streams.get(&stream)?;
        Some(StreamMeta {
            root: st.root,
            label: st.label.clone(),
            agent: st.agent.clone(),
        })
    }

    /// Full live stream state for `stream`, if registered.
    pub fn get_stream(&self, stream: SessionId) -> Option<&LiveStream> {
        let root = *self.stream_to_root.get(&stream)?;
        self.roots.get(&root)?.streams.get(&stream)
    }

    /// Whether `stream` is registered as an auto-ending stream managed by `Agents`.
    pub fn is_auto_end_stream(&self, stream: SessionId) -> bool {
        self.get_stream(stream).is_some_and(|s| s.auto_end)
    }

    /// Root session owning `session` when `session` is either stream 0 with live streams or a live
    /// parallel stream itself.
    pub fn active_root_for(&self, session: SessionId) -> Option<SessionId> {
        if let Some(&root) = self.stream_to_root.get(&session) {
            return Some(root);
        }
        self.roots
            .get(&session)
            .filter(|r| !r.streams.is_empty())
            .map(|_| session)
    }

    /// All live parallel streams belonging to `root`, sorted by label then id.
    pub fn live_streams_of(&self, root: SessionId) -> Vec<(String, SessionId)> {
        let Some(entry) = self.roots.get(&root) else {
            return Vec::new();
        };
        let mut out: Vec<(String, SessionId)> = entry
            .streams
            .iter()
            .map(|(&id, st)| (st.label.clone(), id))
            .collect();
        out.sort_by(|a, b| {
            parse_stream_num(&a.0)
                .cmp(&parse_stream_num(&b.0))
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.0.cmp(&b.1.0))
        });
        out
    }

    /// Sibling list for a stream under `root`, starting with `("s0", root)` followed by every other
    /// live stream (excluding `exclude`).
    pub fn live_siblings_of(
        &self,
        root: SessionId,
        exclude: SessionId,
        extra: &[(String, SessionId)],
    ) -> Vec<(String, SessionId)> {
        let mut seen: HashSet<SessionId> = HashSet::new();
        let mut others: Vec<(String, SessionId)> = Vec::new();
        for (lbl, id) in self
            .live_streams_of(root)
            .into_iter()
            .chain(extra.iter().cloned())
        {
            if id != root && id != exclude && seen.insert(id) {
                others.push((lbl, id));
            }
        }
        others.sort_by(|a, b| {
            parse_stream_num(&a.0)
                .cmp(&parse_stream_num(&b.0))
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.0.cmp(&b.1.0))
        });
        let mut out = Vec::with_capacity(1 + others.len());
        out.push(("s0".to_owned(), root));
        out.extend(others);
        out
    }

    /// Build the opening `<stream>` notice for a registered `stream`.
    pub fn notice_for(
        &self,
        stream: SessionId,
        extra_siblings: &[(String, SessionId)],
    ) -> Option<String> {
        let st = self.get_stream(stream)?;
        let siblings = self.live_siblings_of(st.root, stream, extra_siblings);
        Some(stream_notice(
            st.agent.as_deref(),
            &st.label,
            st.root,
            &siblings,
        ))
    }

    /// Record an in-flight tool call on a session belonging to an active stream group.
    pub fn on_tool_call_started(
        &mut self,
        session: SessionId,
        call_id: String,
        name: String,
        args: serde_json::Value,
    ) {
        let Some(root) = self.active_root_for(session) else {
            return;
        };
        if let Some(entry) = self.roots.get_mut(&root)
            && !entry.streams.is_empty()
        {
            entry.active_calls.insert(call_id, (session, name, args));
        }
    }

    /// Classify a finished tool call into a sibling-note clause and record file touches.
    /// Returns the removed `(tool_name, args)` if the call succeeded on an active stream group.
    pub fn on_tool_call_finished(
        &mut self,
        session: SessionId,
        call_id: &str,
        is_error: bool,
    ) -> Option<(String, serde_json::Value)> {
        let root = self.active_root_for(session)?;
        let entry = self.roots.get_mut(&root)?;
        let (_, tool_name, args) = entry.active_calls.remove(call_id)?;
        if is_error || entry.streams.is_empty() {
            return None;
        }
        if let Some(clause) = classify_note_clause(&tool_name, &args) {
            if let NoteClause::FileTouch(ref path) = clause {
                entry
                    .file_touches
                    .entry(path.clone())
                    .or_default()
                    .insert(session);
            }
            if root == session {
                entry.pending_notes.push(clause);
            } else if let Some(st) = entry.streams.get_mut(&session) {
                st.pending_notes.push(clause);
            }
        }
        Some((tool_name, args))
    }

    /// Increment the completed-turn counter for `stream` and return the updated count.
    pub fn record_turn_finished(&mut self, stream: SessionId) -> Option<u32> {
        let root = *self.stream_to_root.get(&stream)?;
        let st = self.roots.get_mut(&root)?.streams.get_mut(&stream)?;
        st.turns = st.turns.saturating_add(1);
        Some(st.turns)
    }

    /// Flush buffered sibling-note clauses from `src` (either stream 0 or a live stream) to every
    /// other live stream of its root session, producing at most one `<sibling …>` note per target.
    pub fn take_sibling_notes(&mut self, src: SessionId) -> Vec<(SessionId, String)> {
        let Some(root) = self.active_root_for(src) else {
            return Vec::new();
        };
        let Some(entry) = self.roots.get_mut(&root) else {
            return Vec::new();
        };
        entry.active_calls.retain(|_, (s, _, _)| *s != src);
        let clauses = if root == src {
            std::mem::take(&mut entry.pending_notes)
        } else if let Some(st) = entry.streams.get_mut(&src) {
            std::mem::take(&mut st.pending_notes)
        } else {
            return Vec::new();
        };
        if clauses.is_empty() || entry.streams.is_empty() {
            return Vec::new();
        }
        let src_label = if root == src {
            "s0".to_owned()
        } else {
            entry
                .streams
                .get(&src)
                .map(|st| st.label.clone())
                .unwrap_or_else(|| "s?".to_owned())
        };
        let mut targets: Vec<SessionId> = Vec::with_capacity(entry.streams.len());
        if root != src {
            targets.push(root);
        }
        for &sid in entry.streams.keys() {
            if sid != src {
                targets.push(sid);
            }
        }
        build_sibling_notes(&src_label, &clauses, &targets, &entry.file_touches)
    }

    /// End a live parallel stream: remove it from the registry and build the formatted close
    /// outputs (ledger entry + `<stream sN done>` note for stream 0).
    pub fn finish_stream(
        &mut self,
        stream: SessionId,
        summary: &str,
        end_cost_usd: f64,
    ) -> Option<StreamCloseOutput> {
        let removed = self.unregister_stream(stream)?;
        let cost_usd = (end_cost_usd - removed.start_cost_usd).max(0.0);
        Some(build_stream_close_output(
            removed.root,
            &removed.label,
            summary,
            removed.turns,
            cost_usd,
        ))
    }
}

/// Parse `"sN"` → `Some(N)` (`N >= 1`).
pub fn parse_stream_num(label: &str) -> Option<u32> {
    label
        .strip_prefix('s')
        .and_then(|rest| rest.parse::<u32>().ok())
        .filter(|&n| n >= 1)
}

/// 238 D9: volatile `<stream>` notice injected into a parallel stream's first input (never into
/// the system prompt, so the stream's system/tools prefix stays byte-identical to stream 0 for
/// prompt-cache hits).
///
/// When `agent_name` is `Some(name)` (a desk stream), names the desk and reminds the stream never
/// to write the desk journal. When `None` (a non-desk log-mode chat), uses session wording.
pub fn stream_notice(
    agent_name: Option<&str>,
    label: &str,
    root_session: SessionId,
    live_siblings: &[(String, SessionId)],
) -> String {
    let siblings = if live_siblings.is_empty() {
        format!("s0 (session:{root_session})")
    } else {
        live_siblings
            .iter()
            .map(|(lbl, id)| format!("{lbl} (session:{id})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match agent_name {
        Some(agent) => format!(
            "<stream>\nYou are parallel stream `{label}` of agent `{agent}`'s desk (stream 0 is `s0`, \
             `session:{root_session}`). Live sibling streams: {siblings}. You share this desk's log \
             (`log_search(scope=\"desk\")`), desk-level ledger, and knowledge bundle; reach siblings directly \
             with `send_message` / `discover_peers` when coordinating. Never write the desk journal (only `s0` \
             writes the journal) — finish your assigned request and stop.\n</stream>"
        ),
        None => format!(
            "<stream>\nYou are parallel stream `{label}` of this session (stream 0 is `s0`, \
             `session:{root_session}`). Live sibling streams: {siblings}. You share this session's log \
             (`log_search(scope=\"desk\")`), shared ledger, and knowledge bundle; reach siblings directly \
             with `send_message` / `discover_peers` when coordinating — finish your assigned request and stop.\n</stream>"
        ),
    }
}

/// 238 D11: `<stream sN done> …` summary note delivered to stream 0 when a parallel stream closes.
pub fn stream_done_notice(label: &str, summary: &str, turns: u32, cost_usd: f64) -> String {
    format!("<stream {label} done> {summary}, {turns} turns, ${cost_usd:.2}")
}

/// Build the sanitized ledger text and `<stream sN done>` note for a closing stream.
pub fn build_stream_close_output(
    root: SessionId,
    label: &str,
    summary: &str,
    turns: u32,
    cost_usd: f64,
) -> StreamCloseOutput {
    let summary_clean = sanitize_note_clause(summary);
    let summary_final = if summary_clean.is_empty() {
        "done".to_owned()
    } else {
        summary_clean
    };
    let ledger_text = format!("[{label}] {summary_final}, {turns} turns, ${cost_usd:.2}");
    let done_note = stream_done_notice(label, &summary_final, turns, cost_usd);
    StreamCloseOutput {
        root,
        label: label.to_owned(),
        turns,
        cost_usd,
        ledger_text,
        done_note,
    }
}

/// 238 D5: build at most one passive `<sibling …>` note per target from `clauses`, filtering
/// [`NoteClause::FileTouch`] to targets that have also touched the same normalized path.
pub fn build_sibling_notes(
    src_label: &str,
    clauses: &[NoteClause],
    targets: &[SessionId],
    file_touches: &HashMap<PathBuf, HashSet<SessionId>>,
) -> Vec<(SessionId, String)> {
    let mut out = Vec::new();
    for &target in targets {
        let mut seen: HashSet<String> = HashSet::new();
        let mut parts: Vec<String> = Vec::new();
        for clause in clauses {
            if parts.len() >= 4 {
                break;
            }
            let raw = match clause {
                NoteClause::Broadcast(s) => s.clone(),
                NoteClause::FileTouch(path) => {
                    if file_touches
                        .get(path)
                        .is_some_and(|set| set.contains(&target))
                    {
                        format!("touched {}", path.display())
                    } else {
                        continue;
                    }
                }
            };
            let sanitized = sanitize_note_clause(&raw);
            if !sanitized.is_empty() && seen.insert(sanitized.clone()) {
                parts.push(sanitized);
            }
        }
        if !parts.is_empty() {
            let body = cap_chars(&parts.join("; "), 240);
            out.push((target, format!("<sibling {src_label}> {body}")));
        }
    }
    out
}

/// 238 D5: classify a finished (non-error) tool call into at most one sibling-note clause.
pub fn classify_note_clause(name: &str, args: &serde_json::Value) -> Option<NoteClause> {
    let str_arg = |keys: &[&str]| -> Option<&str> {
        keys.iter()
            .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match name {
        "task_checkout" => {
            let id = str_arg(&["task", "id"])?;
            Some(NoteClause::Broadcast(format!("checked out {id}")))
        }
        "task_move" => {
            let id = str_arg(&["task", "id"])?;
            let state = str_arg(&["state"])?;
            if matches!(state, "done" | "review" | "blocked" | "cancelled") {
                Some(NoteClause::Broadcast(format!("{id} → {state}")))
            } else {
                None
            }
        }
        "ledger" => {
            let op = str_arg(&["op"])?;
            if !matches!(op, "add" | "close" | "replace" | "accept") {
                return None;
            }
            let section = str_arg(&["section"]);
            let text = str_arg(&["text", "id"]).unwrap_or(op);
            let short = cap_chars(text, 80);
            if section == Some("decisions") {
                Some(NoteClause::Broadcast(format!("decision: {short}")))
            } else {
                let sec = section.unwrap_or(op);
                Some(NoteClause::Broadcast(format!("ledger {sec}: {short}")))
            }
        }
        "ask_user" => {
            let q = str_arg(&["question", "text"]).or_else(|| {
                args.get("questions")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|q| q.get("question"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })?;
            Some(NoteClause::Broadcast(format!(
                "decision: {}",
                cap_chars(q, 80)
            )))
        }
        "task_note" => {
            let text = str_arg(&["text", "note"])?;
            let lower = text.to_ascii_lowercase();
            let is_decision = lower.contains("decision:")
                || lower.contains("decided")
                || lower.contains("choice:")
                || lower.contains("chose ");
            if is_decision {
                Some(NoteClause::Broadcast(format!(
                    "decision: {}",
                    cap_chars(text, 80)
                )))
            } else {
                None
            }
        }
        "knowledge_put" => {
            let target = str_arg(&["id", "slug", "title"])?;
            Some(NoteClause::Broadcast(format!(
                "knowledge {}",
                cap_chars(target, 80)
            )))
        }
        "slack_send" | "signal_send" | "telegram_send" | "whatsapp_send" | "imessage_send"
        | "email_send" | "message_user" => {
            let target = str_arg(&["to", "channel", "recipient"]).unwrap_or(name);
            Some(NoteClause::Broadcast(format!(
                "sent to {}",
                cap_chars(target, 60)
            )))
        }
        "send_message" => {
            let to = str_arg(&["to"])?;
            if to.starts_with("peer:") || to.starts_with("contact:") {
                Some(NoteClause::Broadcast(format!(
                    "sent to {}",
                    cap_chars(to, 60)
                )))
            } else {
                None
            }
        }
        "edit" | "write_file" | "move_text" | "copy_text" | "indent" | "apply_patch" => {
            extract_file_touch_path(args).map(NoteClause::FileTouch)
        }
        _ => None,
    }
}

/// 238 D5: extract and normalize a file path from file-editing tool arguments.
pub fn extract_file_touch_path(args: &serde_json::Value) -> Option<PathBuf> {
    if let Some(p) = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(normalize_path(p));
    }
    if let Some(patch) = args
        .get("patch")
        .or_else(|| args.get("input"))
        .and_then(|v| v.as_str())
    {
        for line in patch.lines() {
            let trimmed = line.trim();
            for prefix in [
                "*** Update File:",
                "*** Add File:",
                "*** Delete File:",
                "+++ b/",
                "+++ ",
            ] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let p = rest.trim();
                    if !p.is_empty() && p != "/dev/null" {
                        return Some(normalize_path(p));
                    }
                }
            }
        }
        if let Some((p, _)) = crate::endless::ledger::artefact_of(patch) {
            return Some(normalize_path(&p));
        }
    }
    None
}

/// Normalize a file path for overlap matching (strips `.` segments and redundant slashes).
pub fn normalize_path(raw: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in Path::new(raw.trim()).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(c.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Single-line sanitization with `<`/`>` escaped via [`crate::endless_ext::quoted`].
pub fn sanitize_note_clause(raw: &str) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::endless_ext::quoted(&single_line)
}

/// Truncate `s` to at most `max_chars` Unicode scalar values.
pub fn cap_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_stream_notice_and_done_notice_format() {
        let s0 = SessionId::new();
        let s1 = SessionId::new();
        let s2 = SessionId::new();
        let mut reg = StreamRegistry::default();
        reg.register_stream(s1, s0, "s1", None, 0.0, true);
        reg.register_stream(s2, s0, "s2", None, 0.0, true);

        let notice = reg.notice_for(s2, &[]).expect("notice for s2");
        assert!(notice.starts_with("<stream>\nYou are parallel stream `s2` of this session"));
        assert!(notice.contains(&format!("s0 (session:{s0})")), "{notice}");
        assert!(notice.contains(&format!("s1 (session:{s1})")), "{notice}");
        assert!(!notice.contains(&format!("s2 (session:{s2})")), "{notice}");
        assert!(notice.ends_with("\n</stream>"));
        assert!(crate::is_harness_opener(&notice));

        reg.record_turn_finished(s1);
        let closed = reg
            .finish_stream(s1, "checked staging deploy", 0.04)
            .expect("closed output");
        assert_eq!(closed.root, s0);
        assert_eq!(closed.label, "s1");
        assert_eq!(closed.turns, 1);
        assert_eq!(
            closed.done_note,
            "<stream s1 done> checked staging deploy, 1 turns, $0.04"
        );
        assert_eq!(
            closed.ledger_text,
            "[s1] checked staging deploy, 1 turns, $0.04"
        );
    }

    #[test]
    fn registry_batches_sibling_notes_and_filters_file_overlap() {
        let s0 = SessionId::new();
        let s1 = SessionId::new();
        let mut reg = StreamRegistry::default();
        reg.register_stream(s1, s0, "s1", None, 0.0, true);

        // s0 touches deploy/certs.yaml
        reg.on_tool_call_started(
            s0,
            "c0".into(),
            "edit".into(),
            serde_json::json!({"path": "./deploy/certs.yaml"}),
        );
        reg.on_tool_call_finished(s0, "c0", false);

        // s1 edits overlapping path, edits private path, puts knowledge, and fails one tool call.
        reg.on_tool_call_started(
            s1,
            "c1".into(),
            "edit".into(),
            serde_json::json!({"file_path": "deploy/certs.yaml"}),
        );
        reg.on_tool_call_finished(s1, "c1", false);
        reg.on_tool_call_started(
            s1,
            "c2".into(),
            "write_file".into(),
            serde_json::json!({"path": "private/s1-only.txt"}),
        );
        reg.on_tool_call_finished(s1, "c2", false);
        reg.on_tool_call_started(
            s1,
            "c3".into(),
            "knowledge_put".into(),
            serde_json::json!({"id": "facts/tls"}),
        );
        reg.on_tool_call_finished(s1, "c3", false);
        reg.on_tool_call_started(
            s1,
            "c-err".into(),
            "knowledge_put".into(),
            serde_json::json!({"id": "facts/bad"}),
        );
        reg.on_tool_call_finished(s1, "c-err", true);

        let notes = reg.take_sibling_notes(s1);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, s0);
        assert!(notes[0].1.starts_with("<sibling s1> "));
        assert!(
            notes[0].1.contains("touched deploy/certs.yaml"),
            "{}",
            notes[0].1
        );
        assert!(notes[0].1.contains("knowledge facts/tls"), "{}", notes[0].1);
        assert!(!notes[0].1.contains("s1-only.txt"), "{}", notes[0].1);
        assert!(!notes[0].1.contains("facts/bad"), "{}", notes[0].1);
    }
}
