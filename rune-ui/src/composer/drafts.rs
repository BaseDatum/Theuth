//! Port of `crates/desktop/ui/src/lib/drafts.ts` (in-memory persistence semantics),
//! plus prompt suffix and queued-steer data structures used across `composer`.

use std::collections::HashMap;

use crate::composer::pastes::{Pastes, Shelf};
use crate::new_chat::pickers::NewChatSelection;
use crate::wire::types::{CreateSessionOptions, MemoryMode, Retention};

/// Key used for the NewChat composer draft (mirrors `''` in `lib/drafts.ts`).
pub const NEW_CHAT_DRAFT_KEY: &str = "";

/// One composer draft: text, held pastes/chips, and an optional in-flight/failed
/// `client_id` (`70 SEND-NEVER-LOSES`: retries reuse this id so the engine dedupes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub text: String,
    pub pastes: Pastes,
    pub unsent: Option<String>,
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.pastes.is_empty()
    }
}

/// An empty chat created on a remote machine whose first message failed: resending
/// that exact `input` goes back into `session` instead of creating an orphan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftReuse {
    pub session: String,
    pub engine: String,
    pub cwd: Option<String>,
    pub input: String,
}

/// Prompt suffix scope (`lib/suffixes.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SuffixScope {
    Once,
    Always,
}

/// Active prompt suffix attached to a chat or draft (`lib/suffixes.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suffix {
    pub id: String,
    pub name: String,
    pub text: String,
    pub scope: SuffixScope,
}

/// Append a prompt suffix to `body` (matching `lib/suffixes.ts` `withSuffix`).
pub fn with_suffix(body: &str, suffix: Option<&str>) -> String {
    let Some(s) = suffix.map(str::trim).filter(|s| !s.is_empty()) else {
        return body.to_string();
    };
    if body.is_empty() {
        s.to_string()
    } else {
        format!("{body}\n\n{s}")
    }
}

/// One queued steer input shown in `QueuedChips` above the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedInputItem {
    pub id: String,
    pub text: String,
    pub defer: bool,
    pub held: bool,
    pub files: Vec<String>,
}

/// In-memory draft store keyed by draft key (`""` = NewChat, session id = Session).
///
/// Mirrors `useDrafts` (`lib/drafts.ts`) without browser `localStorage` (in-memory across
/// route transitions and remounts within the app lifetime).
#[derive(Clone, Debug, Default)]
pub struct DraftStore {
    pub by: HashMap<String, Draft>,
    /// Per-draft undo shelf for `Paste::Text` blocks whose tokens were removed.
    pub shelves: HashMap<String, Shelf>,
    /// Parked skills per session (in order, deduplicated; mirrors `useSkillDraft`).
    pub parked_skills: HashMap<String, Vec<String>>,
    /// Active prompt suffix per draft/session key.
    pub suffixes: HashMap<String, Suffix>,
    /// Remote session retained for retry after a failed first send (`sendFirstElsewhere`).
    pub reuse: Option<DraftReuse>,
}

impl DraftStore {
    pub fn get(&self, key: &str) -> Draft {
        self.by.get(key).cloned().unwrap_or_default()
    }

    pub fn get_ref(&self, key: &str) -> Option<&Draft> {
        self.by.get(key)
    }

    /// Store `draft` under `key`; clears `unsent` automatically when the draft is emptied.
    pub fn set(&mut self, key: &str, mut draft: Draft) {
        if draft.is_empty() {
            draft.unsent = None;
            self.by.remove(key);
        } else {
            self.by.insert(key.to_string(), draft);
        }
    }

    pub fn set_text(&mut self, key: &str, text: String) {
        let mut draft = self.get(key);
        draft.text = text;
        self.set(key, draft);
    }

    pub fn set_pastes(&mut self, key: &str, pastes: Pastes) {
        let mut draft = self.get(key);
        draft.pastes = pastes;
        self.set(key, draft);
    }

    pub fn shelf_mut(&mut self, key: &str) -> &mut Shelf {
        self.shelves.entry(key.to_string()).or_default()
    }

    pub fn clear_shelf(&mut self, key: &str) {
        self.shelves.remove(key);
    }

    /// Clear text, pastes, unsent flag, and undo shelf for `key`.
    pub fn clear(&mut self, key: &str) {
        self.by.remove(key);
        self.shelves.remove(key);
    }

    /// Mark `key`'s draft as in-flight with `client_id` (`70 SEND-NEVER-LOSES`).
    pub fn mark_sending(&mut self, key: &str, client_id: String) {
        let mut draft = self.get(key);
        draft.unsent = Some(client_id);
        self.set(key, draft);
    }

    /// Engine acked `sent_text`: drop the sent prefix and held pastes, preserving anything
    /// the user typed while the send was in flight (`lib/drafts.ts` `acked`).
    pub fn acked(&mut self, key: &str, sent_text: &str) -> String {
        let cur = self.get(key);
        let next = if let Some(rest) = cur.text.strip_prefix(sent_text) {
            Draft {
                text: rest.to_string(),
                pastes: Pastes::new(),
                unsent: None,
            }
        } else {
            Draft {
                text: cur.text,
                pastes: cur.pastes,
                unsent: None,
            }
        };
        let remaining = next.text.clone();
        self.set(key, next);
        self.clear_shelf(key);
        remaining
    }

    /// Restore an offline-held send back into the box ahead of anything typed since,
    /// flagged `unsent` so the Retry banner shows (`Composer.tsx` lines 1540-1548).
    pub fn restore_failed_held(
        &mut self,
        key: &str,
        sent_text: &str,
        pastes: Pastes,
        client_id: String,
    ) -> String {
        let cur = self.get(key);
        let merged_text = if cur.text.is_empty() {
            sent_text.to_string()
        } else {
            format!("{sent_text}\n\n{}", cur.text)
        };
        let mut merged_pastes = pastes;
        for (k, v) in cur.pastes {
            merged_pastes.insert(k, v);
        }
        let next = Draft {
            text: merged_text.clone(),
            pastes: merged_pastes,
            unsent: Some(client_id),
        };
        self.set(key, next);
        merged_text
    }

    /// Move an unsent NewChat draft onto a newly created session so Retry lands there.
    pub fn move_draft(&mut self, from_key: &str, to_key: &str) {
        if let Some(draft) = self.by.remove(from_key) {
            self.set(to_key, draft);
        }
        if let Some(shelf) = self.shelves.remove(from_key) {
            self.shelves.insert(to_key.to_string(), shelf);
        }
    }

    /// Park a skill on `session` without duplicating an already-parked skill.
    pub fn park_skill(&mut self, session: &str, name: String) {
        let list = self.parked_skills.entry(session.to_string()).or_default();
        if !list.iter().any(|s| s == &name) {
            list.push(name);
        }
    }

    /// Remove one parked skill from `session`.
    pub fn remove_parked_skill(&mut self, session: &str, name: &str) {
        if let Some(list) = self.parked_skills.get_mut(session) {
            list.retain(|s| s != name);
            if list.is_empty() {
                self.parked_skills.remove(session);
            }
        }
    }

    /// Take and clear all parked skills for `session` (`sendParked`).
    pub fn take_parked_skills(&mut self, session: &str) -> Vec<String> {
        self.parked_skills.remove(session).unwrap_or_default()
    }

    pub fn parked_skills_for(&self, session: &str) -> &[String] {
        self.parked_skills
            .get(session)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Spend a `SuffixScope::Once` suffix after a successful send; keep `Always`.
    pub fn spend_once_suffix(&mut self, key: &str) {
        if let Some(s) = self.suffixes.get(key)
            && s.scope == SuffixScope::Once
        {
            self.suffixes.remove(key);
        }
    }

    /// Carry an `Always` suffix from the NewChat draft onto its newly created session.
    pub fn carry_suffix(&mut self, from_key: &str, to_session: &str) {
        if let Some(s) = self.suffixes.remove(from_key)
            && s.scope == SuffixScope::Always
        {
            self.suffixes.insert(to_session.to_string(), s);
        }
    }

    /// Spend draft-level reuse state once a new session send finishes.
    pub fn spend_new_chat(&mut self) {
        self.reuse = None;
    }
}

/// True when `harness` names an external ACP harness (`lib/sessionCaps.ts` `isHarnessSession`).
pub fn is_harness_session(harness: Option<&str>) -> bool {
    harness.is_some_and(|h| !h.trim().is_empty())
}

/// Decide whether `create_session` is needed (versus plain `new_session()`), and build
/// `CreateSessionOptions` matching `Composer.tsx` `createOptions()` + `lib/drafts.ts`
/// `openDraftSession()`.
///
/// - External harnesses suppress native-only options (`private` retention, `memory`, `profiles`).
/// - Private native sessions downgrade `MemoryMode::Log` to `MemoryMode::Epochs`.
/// - Returns `None` when every option and model/effort pick is at default (`new_session()`).
pub fn build_create_options(
    sel: &NewChatSelection,
    model: Option<String>,
    effort: Option<String>,
) -> Option<CreateSessionOptions> {
    let harness = sel
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string);
    let has_harness = harness.is_some();
    let priv_mode = !has_harness && sel.private;
    let memory = if has_harness {
        None
    } else if priv_mode && matches!(sel.memory, Some(MemoryMode::Log)) {
        Some(MemoryMode::Epochs)
    } else {
        sel.memory.clone()
    };
    let profiles = if has_harness {
        None
    } else {
        sel.profiles
            .as_ref()
            .filter(|p| !p.is_empty())
            .cloned()
    };

    let has_any = priv_mode
        || sel.project.is_some()
        || memory.is_some()
        || has_harness
        || sel.environments.is_some()
        || profiles.is_some()
        || sel.engine.is_some()
        || sel.cwd.is_some()
        || model.is_some()
        || effort.is_some();

    if !has_any {
        return None;
    }

    let mut opts = CreateSessionOptions::default();
    opts.retention = Some(if priv_mode {
        Retention::Private
    } else {
        Retention::Durable
    });
    opts.project = sel.project.clone();
    opts.view = if priv_mode {
        sel.view.clone().or_else(|| Some(local_view_id()))
    } else {
        None
    };
    opts.model = model;
    opts.effort = effort;
    opts.harness = harness;
    opts.memory = memory;
    opts.environments = sel.environments.clone();
    opts.profiles = profiles;
    opts.engine = sel.engine.clone();
    opts.cwd = sel.cwd.clone();
    Some(opts)
}

/// Stable per-process client view id required for private roots (`lib/private.ts` `VIEW`).
fn local_view_id() -> String {
    use std::sync::OnceLock;
    static VIEW_ID: OnceLock<String> = OnceLock::new();
    VIEW_ID
        .get_or_init(|| format!("rune-view-{}", std::process::id()))
        .clone()
}
