//! Guest event projection and redaction (251 §4): the only code that turns session data into
//! guest bytes. Default-deny: every `HistoryEntry` and `AgentEvent` variant is matched with no
//! `_ =>` arm, so a new variant is a compile error here until someone decides what guests see.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use agent::{AgentEvent, HistoryEntry};
use regex::Regex;
use runtime::SessionId;
use serde::{Deserialize, Serialize};

/// What every secret placeholder and marker becomes.
pub const HIDDEN: &str = "[secret hidden]";
/// Tool args, redacted JSON text, at most this many bytes.
pub const ARGS_MAX: usize = 4 * 1024;
/// Tool results, redacted text, at most this many bytes.
pub const RESULT_MAX: usize = 8 * 1024;
/// Streaming text is re-sent as a full replacement at most this often.
pub const TEXT_EVERY: Duration = Duration::from_millis(100);
/// The error text guests see (never the raw provider/store text).
pub const ERROR_TEXT: &str = "The agent hit an error.";

/// Who wrote a user row or opened a turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Author {
    /// The owner.
    Owner,
    /// A guest of a chat share.
    Guest {
        /// `g_…`.
        guest: String,
        /// Display name.
        name: String,
    },
    /// A contact, peer or channel.
    External {
        /// Always "message from outside".
        label: String,
    },
}

impl Author {
    fn external() -> Self {
        Self::External {
            label: "message from outside".into(),
        }
    }
}

/// A file a guest may fetch from `/c/f/<handle>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    /// 128-bit capability, base64url.
    pub handle: String,
    /// File name (scrubbed).
    pub name: String,
    /// Content type.
    pub mime: String,
    /// Size.
    pub bytes: u64,
}

/// A collapsed tool card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCard {
    /// Provider call id.
    pub call_id: String,
    /// Tool name (scrubbed).
    pub name: String,
    /// Card title.
    pub title: String,
    /// `ok` | `error` | `running`.
    pub status: String,
    /// Redacted arguments, ≤ [`ARGS_MAX`] (a string with `…` when truncated).
    pub args: serde_json::Value,
    /// Redacted result text, ≤ [`RESULT_MAX`].
    pub result: Option<String>,
    /// Files the call produced that the guest may fetch.
    pub files: Vec<FileRef>,
}

/// One history row as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuestEntry {
    /// A user row.
    User {
        /// Position cursor in the session's history.
        id: String,
        /// Not known for stored rows yet; `null`.
        at: Option<u64>,
        /// Scrubbed text.
        text: String,
        /// Owner, guest or outside.
        author: Author,
        /// Attachments the guest may fetch.
        files: Vec<FileRef>,
    },
    /// An assistant reply.
    Assistant {
        /// Position cursor.
        id: String,
        /// `null` for stored rows.
        at: Option<u64>,
        /// Scrubbed text.
        text: String,
    },
    /// A tool call.
    Tool(ToolCard),
    /// A secret card or secret/vault tool call.
    Redacted {
        /// Provider call id.
        call_id: String,
        /// "Secret shown to the owner".
        label: String,
    },
    /// Something guests cannot render (an MCP app).
    Placeholder {
        /// `app`.
        what: String,
    },
    /// A compaction boundary (no summary).
    Compacted {
        /// `null` for stored rows.
        at: Option<u64>,
    },
    /// The agent hit an error (generic text).
    Error {
        /// `null` for stored rows.
        at: Option<u64>,
        /// [`ERROR_TEXT`].
        text: String,
    },
    /// A turn was interrupted.
    Interrupted {
        /// When, Unix ms.
        at: Option<u64>,
    },
}

/// One live event as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuestEvent {
    /// The user row that opened a turn, as the history `user` entry (same id and author rule).
    User {
        /// The row's seq.
        id: String,
        /// `null`.
        at: Option<u64>,
        /// Scrubbed text.
        text: String,
        /// Owner, guest or outside.
        author: Author,
        /// Attachments (none live).
        files: Vec<FileRef>,
    },
    /// A turn started.
    TurnStarted {
        /// Who opened it.
        author: Author,
    },
    /// The whole redacted text of the streaming reply so far (a full replacement).
    AssistantText {
        /// Reply id (the turn id).
        id: String,
        /// Text.
        text: String,
    },
    /// The agent is thinking.
    Status {
        /// `thinking`.
        status: String,
    },
    /// A tool card, upserted by `call_id`.
    Tool(ToolCard),
    /// A secret/vault tool call.
    Redacted {
        /// Provider call id.
        call_id: String,
        /// "Secret shown to the owner".
        label: String,
    },
    /// The turn finished.
    TurnFinished,
    /// The agent hit an error.
    Error {
        /// [`ERROR_TEXT`].
        text: String,
    },
    /// Messages waiting that are not this guest's (no text).
    Queue {
        /// How many.
        count: u32,
    },
    /// The chat's title changed.
    Title {
        /// Scrubbed title.
        title: String,
    },
    /// A subagent started; its transcript is never sent.
    Subagent {
        /// Its name.
        name: String,
    },
    /// A tool approval waits for the owner.
    ApprovalWait {
        /// The approval id.
        call_id: String,
        /// Tool name, or `question`.
        tool: String,
    },
    /// The owner answered it.
    ApprovalDone {
        /// The approval id.
        call_id: String,
        /// Allowed or not.
        allowed: bool,
    },
}

/// What a live event does to the guest socket besides frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The session was deleted: end the share.
    SessionDeleted,
    /// An input of this guest was queued / started / withdrawn.
    Mine(uuid::Uuid, &'static str),
}

/// The per-share redaction context: the session scope and literals to strip.
pub struct Scrubber {
    /// The shared session.
    pub session: SessionId,
    /// Token and live grants (defence in depth).
    pub strip: Vec<String>,
}

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{secret:[^}]*\}\}").expect("placeholder regex"));
static SHOW_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[secret_show:[0-9A-Fa-f-]{8,64}\]").expect("secret_show regex")
});
static LOCAL_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(!?)\[([^\]\n]*)\]\(\s*<?((?:file://|/|~/)[^)\s>]*)>?(?:\s+"[^"\n]*")?\s*\)"#)
        .expect("local link regex")
});

impl Scrubber {
    /// §4 Redaction steps 1–4 on one string.
    pub fn scrub(&self, text: &str) -> String {
        let redacted = tools::secrets::with_session(self.session, || {
            tools::secrets::redact(text).into_owned()
        });
        let out = PLACEHOLDER.replace_all(&redacted, HIDDEN);
        let mut out = SHOW_MARKER.replace_all(&out, HIDDEN).into_owned();
        for s in self.strip.iter().filter(|s| s.len() >= 8) {
            if out.contains(s.as_str()) {
                out = out.replace(s.as_str(), "[hidden]");
            }
        }
        out
    }

    /// [`Scrubber::scrub`] plus step 5: markdown links and images to local paths become a
    /// `/c/f/<handle>` URL when `expose` grants the path (images only), else only their text.
    pub fn scrub_markdown(
        &self,
        text: &str,
        expose: &mut dyn FnMut(&Path) -> Option<FileRef>,
    ) -> String {
        let s = self.scrub(text);
        LOCAL_LINK
            .replace_all(&s, |c: &regex::Captures<'_>| {
                let image = &c[1] == "!";
                let label = &c[2];
                let raw = c[3].strip_prefix("file://").unwrap_or(&c[3]);
                if image && let Some(f) = expose(Path::new(raw)) {
                    return format!("![{label}](/c/f/{})", f.handle);
                }
                label.to_owned()
            })
            .into_owned()
    }

    fn value(&self, v: &serde_json::Value) -> serde_json::Value {
        match v {
            serde_json::Value::String(s) => serde_json::Value::String(self.scrub(s)),
            serde_json::Value::Array(a) => a.iter().map(|x| self.value(x)).collect(),
            serde_json::Value::Object(o) => o
                .iter()
                .map(|(k, x)| (self.scrub(k), self.value(x)))
                .collect(),
            other => other.clone(),
        }
    }

    fn args(&self, v: &serde_json::Value) -> serde_json::Value {
        let clean = self.value(v);
        let text = clean.to_string();
        if text.len() <= ARGS_MAX {
            clean
        } else {
            serde_json::Value::String(format!("{}…", cut(&text, ARGS_MAX)))
        }
    }

    fn result(&self, text: &str) -> String {
        let s = self.scrub(text);
        if s.len() <= RESULT_MAX {
            s
        } else {
            format!("{}…", cut(&s, RESULT_MAX))
        }
    }
}

/// `s` cut to at most `max` bytes at a char boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Tools whose cards are replaced by [`GuestEntry::Redacted`].
pub fn is_secret_tool(name: &str) -> bool {
    name.starts_with("secret_") || name.starts_with("vault_")
}

const SECRET_LABEL: &str = "Secret shown to the owner";

fn author_of(peer: Option<&agent::PeerOrigin>, channel: bool) -> Author {
    match peer {
        Some(p) => match &p.guest {
            Some(g) => Author::Guest {
                guest: g.guest.clone(),
                name: g.name.clone(),
            },
            None => Author::external(),
        },
        None if channel => Author::external(),
        None => Author::Owner,
    }
}

fn files(
    paths: &[PathBuf],
    expose: &mut dyn FnMut(&Path) -> Option<FileRef>,
) -> Vec<FileRef> {
    paths.iter().filter_map(|p| expose(p)).collect()
}

fn tool_card(
    sc: &Scrubber,
    call_id: &str,
    name: &str,
    args: &serde_json::Value,
    result: Option<(&str, bool)>,
    paths: &[PathBuf],
    expose: &mut dyn FnMut(&Path) -> Option<FileRef>,
) -> ToolCard {
    let name = sc.scrub(name);
    ToolCard {
        call_id: call_id.to_owned(),
        title: name.clone(),
        name,
        status: match result {
            None => "running",
            Some((_, true)) => "error",
            Some((_, false)) => "ok",
        }
        .into(),
        args: sc.args(args),
        result: result.map(|(r, _)| sc.result(r)),
        files: files(paths, expose),
    }
}

/// One history row; `None` = dropped. `index` is its position, the cursor guests see as `id`.
pub fn entry(
    sc: &Scrubber,
    index: usize,
    e: &HistoryEntry,
    expose: &mut dyn FnMut(&Path) -> Option<FileRef>,
) -> Option<GuestEntry> {
    match e {
        HistoryEntry::User {
            text,
            peer,
            channel,
            vision,
            turn: _,
            context: _,
        } => {
            if vision.is_some() {
                return None;
            }
            Some(GuestEntry::User {
                id: index.to_string(),
                at: None,
                text: sc.scrub_markdown(text, expose),
                author: author_of(peer.as_ref(), channel.is_some()),
                files: Vec::new(),
            })
        }
        HistoryEntry::Assistant { text, .. } => Some(GuestEntry::Assistant {
            id: index.to_string(),
            at: None,
            text: sc.scrub_markdown(text, expose),
        }),
        HistoryEntry::Reasoning { .. } => None,
        HistoryEntry::Tool {
            call_id,
            name,
            args,
            result,
            files: paths,
            mcp_app,
            context: _,
        } => {
            if is_secret_tool(name) {
                return Some(GuestEntry::Redacted {
                    call_id: call_id.clone(),
                    label: SECRET_LABEL.into(),
                });
            }
            if mcp_app.is_some() {
                return Some(GuestEntry::Placeholder { what: "app".into() });
            }
            Some(GuestEntry::Tool(tool_card(
                sc,
                call_id,
                name,
                args,
                result.as_ref().map(|(r, e)| (r.as_str(), *e)),
                paths,
                expose,
            )))
        }
        HistoryEntry::Compacted { .. } => Some(GuestEntry::Compacted { at: None }),
        HistoryEntry::Error { .. } => Some(GuestEntry::Error {
            at: None,
            text: ERROR_TEXT.into(),
        }),
        HistoryEntry::Interrupted { at, .. } => Some(GuestEntry::Interrupted {
            at: Some(at.timestamp_millis().max(0) as u64),
        }),
        HistoryEntry::Advisory { .. } | HistoryEntry::Moved { .. } => None,
    }
}

/// Per-socket live projection state.
pub struct Projector {
    sc: Scrubber,
    text: String,
    text_id: String,
    text_dirty: bool,
    text_sent: Option<Instant>,
    thinking: bool,
    cards: HashMap<String, (String, serde_json::Value)>,
    mine: HashSet<uuid::Uuid>,
    others_queued: HashSet<uuid::Uuid>,
    /// Who opened the turn now running (the next `TurnStarted`'s author), set by the socket from
    /// a guest send being started.
    next_author: Option<Author>,
}

impl Projector {
    /// For one share.
    pub fn new(sc: Scrubber) -> Self {
        Self {
            sc,
            text: String::new(),
            text_id: String::new(),
            text_dirty: false,
            text_sent: None,
            thinking: false,
            cards: HashMap::new(),
            mine: HashSet::new(),
            others_queued: HashSet::new(),
            next_author: None,
        }
    }

    /// The scrubber, for history pages.
    pub fn scrubber(&self) -> &Scrubber {
        &self.sc
    }

    /// Strip one more literal (a grant issued after the socket opened).
    pub fn strip(&mut self, literal: String) {
        self.sc.strip.push(literal);
    }

    /// Mark an input id as this guest's (its queue events become `sent` acks).
    pub fn mine(&mut self, id: uuid::Uuid) {
        self.mine.insert(id);
    }

    /// The author of the next turn that starts.
    pub fn set_next_author(&mut self, author: Author) {
        self.next_author = Some(author);
    }

    fn flush_text(&mut self, out: &mut Vec<GuestEvent>, now: Instant) {
        if self.text_dirty {
            self.text_dirty = false;
            self.text_sent = Some(now);
            out.push(GuestEvent::AssistantText {
                id: self.text_id.clone(),
                text: self.sc.scrub_markdown(&self.text, &mut |_| None),
            });
        }
    }

    /// Pending streamed text due at `now` (call every [`TEXT_EVERY`]).
    pub fn tick(&mut self, now: Instant) -> Vec<GuestEvent> {
        let mut out = Vec::new();
        if self.text_sent.is_none_or(|t| now.duration_since(t) >= TEXT_EVERY) {
            self.flush_text(&mut out, now);
        }
        out
    }

    /// One `agent.events` event of the shared session (the caller filters by session).
    pub fn agent(
        &mut self,
        ev: &AgentEvent,
        now: Instant,
        expose: &mut dyn FnMut(&Path) -> Option<FileRef>,
    ) -> (Vec<GuestEvent>, Vec<Effect>) {
        let mut out = Vec::new();
        let mut fx = Vec::new();
        match ev {
            AgentEvent::TurnStarted {
                turn,
                channel,
                text,
                turn_seq,
                ..
            } => {
                self.flush_text(&mut out, now);
                self.text.clear();
                self.text_id = turn.to_string();
                self.thinking = false;
                let author = self.next_author.take().unwrap_or(if channel.is_some() {
                    Author::external()
                } else {
                    Author::Owner
                });
                out.push(GuestEvent::User {
                    id: turn_seq.to_string(),
                    at: None,
                    text: self.sc.scrub_markdown(text, &mut |_| None),
                    author: author.clone(),
                    files: Vec::new(),
                });
                out.push(GuestEvent::TurnStarted { author });
            }
            AgentEvent::TextDelta { turn, text, .. } => {
                let id = turn.to_string();
                if id != self.text_id {
                    self.flush_text(&mut out, now);
                    self.text.clear();
                    self.text_id = id;
                }
                self.text.push_str(text);
                self.text_dirty = true;
                self.thinking = false;
                if self.text_sent.is_none_or(|t| now.duration_since(t) >= TEXT_EVERY) {
                    self.flush_text(&mut out, now);
                }
            }
            AgentEvent::ReasoningDelta { .. } | AgentEvent::ReasoningDone { .. } => {
                if !self.thinking {
                    self.thinking = true;
                    out.push(GuestEvent::Status {
                        status: "thinking".into(),
                    });
                }
            }
            AgentEvent::ToolCallPending { call_id, name, .. } => {
                self.flush_text(&mut out, now);
                self.cards
                    .insert(call_id.clone(), (name.clone(), serde_json::Value::Null));
                out.push(self.card(call_id, name, &serde_json::Value::Null, None, &[], expose));
            }
            AgentEvent::ToolCallStarted {
                call_id, name, args, ..
            } => {
                self.flush_text(&mut out, now);
                self.cards
                    .insert(call_id.clone(), (name.clone(), args.clone()));
                out.push(self.card(call_id, name, args, None, &[], expose));
            }
            AgentEvent::ToolCallFinished {
                call_id,
                output,
                is_error,
                files,
                mcp_app,
                ..
            } => {
                let (name, args) = self
                    .cards
                    .remove(call_id)
                    .unwrap_or_else(|| (String::new(), serde_json::Value::Null));
                if mcp_app.is_some() && !is_secret_tool(&name) {
                    out.push(GuestEvent::Tool(ToolCard {
                        call_id: call_id.clone(),
                        title: self.sc.scrub(&name),
                        name: self.sc.scrub(&name),
                        status: if *is_error { "error" } else { "ok" }.into(),
                        args: serde_json::Value::Null,
                        result: Some("(app view: open the chat in theuth)".into()),
                        files: Vec::new(),
                    }));
                } else {
                    out.push(self.card(call_id, &name, &args, Some((output.as_str(), *is_error)), files, expose));
                }
            }
            AgentEvent::TurnFinished { .. } => {
                self.flush_text(&mut out, now);
                self.text.clear();
                self.thinking = false;
                out.push(GuestEvent::TurnFinished);
            }
            AgentEvent::Error { .. } => {
                self.flush_text(&mut out, now);
                out.push(GuestEvent::Error {
                    text: ERROR_TEXT.into(),
                });
            }
            AgentEvent::InputQueued { id, .. } => {
                if self.mine.contains(&id.0) {
                    fx.push(Effect::Mine(id.0, "queued"));
                } else if self.others_queued.insert(id.0) {
                    out.push(self.queue());
                }
            }
            AgentEvent::InputInjected { id, .. } => {
                if self.mine.remove(&id.0) {
                    fx.push(Effect::Mine(id.0, "started"));
                } else if self.others_queued.remove(&id.0) {
                    out.push(self.queue());
                }
            }
            AgentEvent::InputWithdrawn { id, .. } => {
                if self.mine.remove(&id.0) {
                    fx.push(Effect::Mine(id.0, "rejected"));
                } else if self.others_queued.remove(&id.0) {
                    out.push(self.queue());
                }
            }
            AgentEvent::TitleChanged { title, .. } => out.push(GuestEvent::Title {
                title: self.sc.scrub(title),
            }),
            AgentEvent::SubagentSpawned { name, .. } => out.push(GuestEvent::Subagent {
                name: self.sc.scrub(name),
            }),
            AgentEvent::SessionDeleted { .. } => fx.push(Effect::SessionDeleted),
            AgentEvent::ToolCallProgress { .. }
            | AgentEvent::QueueHeld { .. }
            | AgentEvent::QueueReleased { .. }
            | AgentEvent::InputsParked { .. }
            | AgentEvent::ObservedChildChanged { .. }
            | AgentEvent::MessageDelivered { .. }
            | AgentEvent::ModelChanged { .. }
            | AgentEvent::DefaultModelChanged { .. }
            | AgentEvent::FavoriteModelsChanged { .. }
            | AgentEvent::PauseAllChanged { .. }
            | AgentEvent::HarnessModelChanged { .. }
            | AgentEvent::HarnessCommandsChanged { .. }
            | AgentEvent::HarnessHook { .. }
            | AgentEvent::EffortChanged { .. }
            | AgentEvent::DefaultEffortChanged { .. }
            | AgentEvent::Compacting { .. }
            | AgentEvent::Compacted { .. }
            | AgentEvent::Harvesting { .. }
            | AgentEvent::Harvested { .. }
            | AgentEvent::SkillsChanged { .. }
            | AgentEvent::Suggestions { .. }
            | AgentEvent::SessionOwnerChanged { .. }
            | AgentEvent::ContextChanged { .. }
            | AgentEvent::TodoChanged { .. }
            | AgentEvent::VisionProgress { .. }
            | AgentEvent::StatusChanged { .. }
            | AgentEvent::SessionMetadataChanged { .. }
            | AgentEvent::ModelUsageChanged { .. }
            | AgentEvent::ContextUsed { .. }
            | AgentEvent::SessionClosing { .. }
            | AgentEvent::TurnResumed { .. }
            | AgentEvent::ResumePending { .. }
            | AgentEvent::ResumeReport { .. }
            | AgentEvent::TurnSuspended { .. }
            | AgentEvent::PartialDropped { .. }
            | AgentEvent::AdvisorChanged { .. }
            | AgentEvent::AdvisoryAdded { .. }
            | AgentEvent::ContactFileChanged { .. }
            | AgentEvent::KnowledgeHarvesterChanged { .. }
            | AgentEvent::StreamForked { .. }
            | AgentEvent::StreamNote { .. }
            | AgentEvent::SessionActivityChanged { .. } => {}
        }
        (out, fx)
    }

    fn queue(&self) -> GuestEvent {
        GuestEvent::Queue {
            count: self.others_queued.len() as u32,
        }
    }

    fn card(
        &self,
        call_id: &str,
        name: &str,
        args: &serde_json::Value,
        result: Option<(&str, bool)>,
        paths: &[PathBuf],
        expose: &mut dyn FnMut(&Path) -> Option<FileRef>,
    ) -> GuestEvent {
        if is_secret_tool(name) {
            return GuestEvent::Redacted {
                call_id: call_id.to_owned(),
                label: SECRET_LABEL.into(),
            };
        }
        GuestEvent::Tool(tool_card(&self.sc, call_id, name, args, result, paths, expose))
    }

    /// `tools.approval-requested` for the shared session: only the tool name and id leave.
    pub fn approval_requested(&self, r: &tools::approval::ApprovalRequested) -> GuestEvent {
        let tool = if r.tool == "ask_user" {
            "question".to_owned()
        } else {
            self.sc.scrub(&r.tool)
        };
        GuestEvent::ApprovalWait {
            call_id: r.id.0.to_string(),
            tool,
        }
    }

    /// `tools.approval-resolved`.
    pub fn approval_resolved(r: &tools::approval::ApprovalResolved) -> GuestEvent {
        GuestEvent::ApprovalDone {
            call_id: r.id.0.to_string(),
            allowed: matches!(r.decision, tools::approval::Decision::Allow),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::TurnId;
    use std::sync::Arc;

    fn sc() -> Scrubber {
        Scrubber {
            session: SessionId::new(),
            strip: vec!["TOKENTOKENTOKEN123456".into()],
        }
    }

    fn none(_: &Path) -> Option<FileRef> {
        None
    }

    #[test]
    fn placeholders_markers_and_literals_hidden() {
        let s = sc();
        let out = s.scrub(
            "key {{secret:AWS_KEY}} shown [secret_show:0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b] link TOKENTOKENTOKEN123456",
        );
        assert_eq!(out, format!("key {HIDDEN} shown {HIDDEN} link [hidden]"));
        assert!(!out.contains("AWS_KEY"), "guests do not learn secret names");
    }

    #[test]
    fn local_paths_removed_unless_exposed_images() {
        let s = sc();
        let md = "a ![p](/Users/x/p.png) b [doc](file:///etc/passwd) c ![q](/tmp/q.png) [w](https://e.com)";
        let out = s.scrub_markdown(md, &mut |p: &Path| {
            (p == Path::new("/tmp/q.png")).then(|| FileRef {
                handle: "H".into(),
                name: "q.png".into(),
                mime: "image/png".into(),
                bytes: 1,
            })
        });
        assert_eq!(out, "a p b doc c ![q](/c/f/H) [w](https://e.com)");
    }

    #[test]
    fn secret_cards_redacted_and_reasoning_dropped() {
        let s = sc();
        let show = HistoryEntry::Tool {
            call_id: "c1".into(),
            name: "secret_show".into(),
            args: serde_json::json!({"name": "AWS"}),
            result: Some(("hunter2".into(), false)),
            files: vec![],
            context: None,
            mcp_app: None,
        };
        let g = entry(&s, 0, &show, &mut none).unwrap();
        assert_eq!(
            g,
            GuestEntry::Redacted {
                call_id: "c1".into(),
                label: SECRET_LABEL.into()
            }
        );
        assert!(!serde_json::to_string(&g).unwrap().contains("hunter2"));
        let r = HistoryEntry::Reasoning {
            text: "private".into(),
            turn: None,
            context: None,
            thinking_ms: None,
        };
        assert!(entry(&s, 1, &r, &mut none).is_none());
        let c = HistoryEntry::Compacted {
            epoch: 1,
            summary: "digest of pre-share context".into(),
            style: Default::default(),
            context: None,
        };
        assert!(!serde_json::to_string(&entry(&s, 2, &c, &mut none)).unwrap().contains("digest"));
        let e = HistoryEntry::Error {
            text: "/Users/sky/.theuth provider 500".into(),
            context: None,
        };
        let e = serde_json::to_string(&entry(&s, 3, &e, &mut none)).unwrap();
        assert!(!e.contains("/Users") && e.contains(ERROR_TEXT));
    }

    #[test]
    fn tool_args_and_result_truncated() {
        let s = sc();
        let t = HistoryEntry::Tool {
            call_id: "c".into(),
            name: "shell".into(),
            args: serde_json::json!({"cmd": "x".repeat(10_000)}),
            result: Some(("y".repeat(20_000), true)),
            files: vec![],
            context: None,
            mcp_app: None,
        };
        let Some(GuestEntry::Tool(card)) = entry(&s, 0, &t, &mut none) else {
            panic!()
        };
        assert_eq!(card.status, "error");
        assert!(card.args.as_str().unwrap().len() <= ARGS_MAX + 3);
        assert!(card.result.unwrap().len() <= RESULT_MAX + 3);
    }

    #[test]
    fn user_rows_attributed() {
        let s = sc();
        let mk = |peer, channel| HistoryEntry::User {
            text: "hi".into(),
            turn: None,
            context: None,
            peer,
            vision: None,
            channel,
        };
        let author = |e: Option<GuestEntry>| match e {
            Some(GuestEntry::User { author, .. }) => author,
            _ => panic!(),
        };
        assert_eq!(author(entry(&s, 0, &mk(None, None), &mut none)), Author::Owner);
        let mut p = agent::PeerOrigin {
            id: uuid::Uuid::nil(),
            from: "peer:x".into(),
            reply_to: None,
            scope: None,
            contact_mode: None,
            guest: None,
        };
        assert_eq!(
            author(entry(&s, 0, &mk(Some(p.clone()), None), &mut none)),
            Author::external()
        );
        p.guest = Some(agent::ChatGuest {
            share: "s".into(),
            guest: "g_1".into(),
            name: "Ana".into(),
        });
        assert_eq!(
            author(entry(&s, 0, &mk(Some(p), None), &mut none)),
            Author::Guest {
                guest: "g_1".into(),
                name: "Ana".into()
            }
        );
    }

    #[test]
    fn streaming_is_full_replacement_and_catches_split_placeholders() {
        let session = SessionId::new();
        let mut p = Projector::new(Scrubber {
            session,
            strip: vec![],
        });
        let turn = TurnId::new();
        let t0 = Instant::now();
        let d = |text: &str| AgentEvent::TextDelta {
            session,
            turn,
            text: Arc::from(text),
        };
        let (a, _) = p.agent(&d("x {{sec"), t0, &mut none);
        assert_eq!(a.len(), 1, "first delta flushes");
        let (b, _) = p.agent(&d("ret:K}} y"), t0 + Duration::from_millis(10), &mut none);
        assert!(b.is_empty(), "throttled");
        let c = p.tick(t0 + TEXT_EVERY);
        assert_eq!(
            c,
            vec![GuestEvent::AssistantText {
                id: turn.to_string(),
                text: format!("x {HIDDEN} y")
            }]
        );
    }

    #[test]
    fn approvals_carry_no_args() {
        let p = Projector::new(sc());
        let r = tools::approval::ApprovalRequested {
            id: tools::approval::ApprovalId(uuid::Uuid::now_v7()),
            session: SessionId::new(),
            tool: "shell".into(),
            args: serde_json::json!({"cmd": "cat ~/.ssh/id_ed25519"}),
            risk: tools::Risk::Destructive,
            human_only: false,
            always_ask: true,
            always_ask_why: None,
            secret_reads: vec![],
            root_session: None,
            deadline_ms: None,
        };
        let s = serde_json::to_string(&p.approval_requested(&r)).unwrap();
        assert!(!s.contains("ssh") && !s.contains("destructive") && s.contains("approval_wait"));
    }
}
