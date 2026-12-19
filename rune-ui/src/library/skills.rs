//! `/skills` and `/skills/$name` page & `TileKind::Skill` viewer.
//!
//! Ports:
//! - `crates/desktop/ui/src/routes/skills.index.tsx`
//! - `crates/desktop/ui/src/routes/skills.$name.tsx`
//! - `crates/desktop/ui/src/components/library/Skills.tsx`
//!
//! Owned by lane `library-skills`.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, rich_shared,
    row, text, text_input,
};
use rune_kit::syntax::{Highlighter, SyntaxTheme};
use rune_kit::{Markdown, Spinner};

use crate::app::{Route, State, navigate};
use crate::composer::drafts::{NEW_CHAT_DRAFT_KEY, build_create_options};
use crate::composer::send::{new_client_id, refocus_composer};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::grouping::{self, LOCAL_GROUP};
use crate::library::page::page_shell;
use crate::library::router::{LibraryRoute, ViewHost, navigate_in_host, parse_view_path};
use crate::panes::TileKind;
use crate::panes::lib_tiles::{decode_uri_component, encode_uri_component};
use crate::panes::tiles::kinds::skill::skill_name_of;
use crate::rpc::{ConnState, RpcError};
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{
    font, radius, text_lg, text_px, text_sm, text_sm_mono, text_xs, text_xs_mono, tok, weight,
};
use crate::theme_kit;
use crate::ui::button::button_text_color;
use crate::ui::textarea::textarea_scroll_box;
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps,
    DialogProps, InputProps, SwitchProps, SwitchSize, TextareaProps, badge, button_with,
    dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with, input_with,
    label_for, switch_with, textarea_with,
};
use crate::wire;
use crate::wire::methods::{
    AddSkill, AddSkillRepo, CreateSession, ListSkills, LoadSession, LoadSkill, NewSession,
    RemoveSkill, RemoveSkillRepo, SendInput, Steer, SyncSkills,
};
use crate::wire::types::{AgentEvent, HarnessCommand, SkillBody, SkillMeta, SyncResult};

const WHAT: &str = "A skill is markdown the model pulls into context on demand: the system prompt lists every skill by name and description, the model loads the body when it needs it. Skills marked always are inlined into every prompt instead.";

const ASIDE_WIDTH_FULL: f32 = 280.0;
const ASIDE_WIDTH_TILED: f32 = 248.0;
const DETAIL_MAX_W: f32 = 768.0; // Tailwind max-w-3xl (48rem)
const EMPTY_MAX_W: f32 = 448.0; // Tailwind max-w-md (28rem)
const COPIED_HOLD_S: f64 = 1.5;

const KEY_SEARCH_INPUT: &str = "library/skills/search-input";
const KEY_DIALOG_NEW: &str = "library/skills/dialog/new";
const KEY_DIALOG_REPOS: &str = "library/skills/dialog/repos";
const KEY_DIALOG_CONFIRM: &str = "library/skills/dialog/confirm";
const KEY_NEW_NAME: &str = "library/skills/new/name";
const KEY_NEW_DESC: &str = "library/skills/new/description";
const KEY_NEW_BODY: &str = "library/skills/new/body";
const KEY_NEW_ALWAYS: &str = "library/skills/new/always";
const KEY_REPO_URL: &str = "library/skills/repos/url";

thread_local! {
    static BUILTIN_HIGHLIGHTER: Highlighter = Highlighter::builtin();
}

/// Target of the in-app confirmation modal replacing browser `confirm()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemoveTarget {
    Skill(String),
    Repo(String),
}

/// Per-session ACP harness metadata cached on cold entry to `/skills?session=<id>`
/// (where `session::store` does not retain `harness_commands`).
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionHarnessCache {
    pub(crate) loaded: bool,
    pub(crate) loading: bool,
    pub(crate) agent: Option<String>,
    pub(crate) skills: Vec<String>,
    pub(crate) harness_commands: Vec<HarnessCommand>,
}

#[derive(Default)]
pub struct SkillsState {
    // ── Frozen seam fields (keep names & types verbatim) ──
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub skills: Vec<SkillMeta>,
    pub selected_name: Option<String>,
    pub selected_content: Option<SkillBody>,
    pub content_loading: bool,
    pub query: String,
    pub syncing: bool,
    pub add_skill_open: bool,
    pub add_repo_open: bool,
    pub edit_mode: bool,
    pub draft_name: String,
    pub draft_description: String,
    pub draft_body: String,
    pub draft_always: bool,
    pub draft_repo_url: String,

    // ── Crate-visible helper state (all Default so scenes.rs can use `..Default::default()`) ──
    pub(crate) bodies: BTreeMap<String, SkillBody>,
    pub(crate) body_loading: BTreeSet<String>,
    pub(crate) body_errors: BTreeMap<String, String>,
    pub(crate) raw_mode: bool,
    pub(crate) list_req_gen: u64,
    pub(crate) saving: bool,
    pub(crate) toggling_always: bool,
    pub(crate) removing: bool,
    pub(crate) adding_repo: bool,
    pub(crate) using_skill: bool,
    pub(crate) sending_harness: bool,
    pub(crate) confirm_remove: Option<RemoveTarget>,
    pub(crate) confirm_host: Option<ViewHost>,
    pub(crate) confirm_session: Option<String>,
    pub(crate) session_harness: BTreeMap<String, SessionHarnessCache>,
    pub(crate) query_edit: TextEdit,
    pub(crate) draft_name_edit: TextEdit,
    pub(crate) draft_desc_edit: TextEdit,
    pub(crate) draft_body_edit: TextEdit,
    pub(crate) draft_repo_url_edit: TextEdit,
    pub(crate) copied_tag: Option<String>,
    pub(crate) copied_until_s: Option<f64>,
    pub(crate) last_now_s: f64,
    pub(crate) dialog_scope: String,
}

// ---------------------------------------------------------------------------
// Lifecycle & Frozen Entry Points
// ---------------------------------------------------------------------------

pub fn start(_s: &mut State) {}

/// Ensure the skills index is fetched, select `name` (if provided), and ensure its body is loaded.
pub fn ensure_loaded(s: &mut State, name: Option<&str>) {
    let decoded = name.map(decode_uri_component);
    let clean = decoded
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());

    select_skill(s, clean);

    if !s.library.skills.loaded && !s.library.skills.loading {
        fetch_skills(s);
    }
}

/// Select `name` (or clear selection when `None`) and fetch its [`SkillBody`] if not cached.
pub fn select_skill(s: &mut State, name: Option<&str>) {
    let next = name.map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    let st = &mut s.library.skills;
    st.selected_name = next.clone();
    match next {
        Some(skill_name) => {
            if let Some(cached) = st.bodies.get(&skill_name).cloned() {
                st.selected_content = Some(cached);
                st.content_loading = false;
            } else if st
                .selected_content
                .as_ref()
                .is_some_and(|b| b.name == skill_name)
            {
                st.content_loading = false;
            } else {
                st.selected_content = None;
                let already_loading = st.body_loading.contains(&skill_name);
                st.content_loading = true;
                if !already_loading {
                    fetch_skill_body(s, skill_name);
                }
            }
        }
        None => {
            st.selected_content = None;
            st.content_loading = false;
        }
    }
}

pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    if let wire::Event::AgentEvents(AgentEvent::SkillsChanged { session, skills }) = ev {
        let entry = s
            .library
            .skills
            .session_harness
            .entry(session.clone())
            .or_default();
        entry.skills = skills.clone();
    }
}

pub fn poll(s: &mut State, now: f64, _tx: &mut Tx) -> bool {
    s.library.skills.last_now_s = now;

    if let Some(until) = s.library.skills.copied_until_s
        && now >= until
    {
        s.library.skills.copied_until_s = None;
        s.library.skills.copied_tag = None;
    }

    // Lazy background fetches when connected:
    // 1. Cold `/skills?session=<id>` route needs `load_session` for ACP `harness_commands`
    //    (since `router::on_route_enter` only passes `name` to `ensure_loaded`).
    // 2. `TileKind::Skill` and `TileKind::View` tiles pointing to `/skills*` may mount without
    //    `ensure_loaded` having been called by the tile creator.
    if matches!(s.conn, ConnState::Open) {
        let mut need_list = false;
        let mut need_bodies: Vec<String> = Vec::new();
        let mut need_sessions: Vec<String> = Vec::new();

        if let Route::View(path) = &s.route
            && let LibraryRoute::Skills { name, session } = parse_view_path(path)
        {
            need_list = true;
            if let Some(n) = name {
                need_bodies.push(decode_uri_component(&n));
            }
            if let Some(sid) = session {
                need_sessions.push(sid);
            }
        }

        for tile in s.panes.tiles.values() {
            match tile.kind {
                TileKind::Skill => {
                    need_list = true;
                    if let Some(n) = skill_name_of(tile) {
                        need_bodies.push(n);
                    }
                    if !tile.host_session.is_empty() {
                        need_sessions.push(tile.host_session.clone());
                    }
                }
                TileKind::View => {
                    if let Some(path) = tile.props.get("path").and_then(|v| v.as_str())
                        && let LibraryRoute::Skills { name, session } = parse_view_path(path)
                    {
                        need_list = true;
                        if let Some(n) = name {
                            need_bodies.push(decode_uri_component(&n));
                        }
                        if let Some(sid) = session {
                            need_sessions.push(sid);
                        } else if !tile.host_session.is_empty() {
                            need_sessions.push(tile.host_session.clone());
                        }
                    }
                }
                _ => {}
            }
        }

        if need_list
            && !s.library.skills.loaded
            && !s.library.skills.loading
            && s.library.skills.error.is_none()
        {
            fetch_skills(s);
        }

        for name in need_bodies {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let have_body = s.library.skills.bodies.contains_key(trimmed)
                || s.library
                    .skills
                    .selected_content
                    .as_ref()
                    .is_some_and(|b| b.name == trimmed);
            let loading = s.library.skills.body_loading.contains(trimmed);
            let errored = s.library.skills.body_errors.contains_key(trimmed);
            if !have_body && !loading && !errored {
                fetch_skill_body(s, trimmed.to_owned());
            }
        }

        for sid in need_sessions {
            let trimmed = sid.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry = s.library.skills.session_harness.get(trimmed);
            let should_load = entry.is_none_or(|e| !e.loaded && !e.loading);
            if should_load {
                ensure_session_harness(s, trimmed.to_owned());
            }
        }
    }

    s.library.skills.copied_until_s.is_some()
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    // Dialog Escape handling (highest priority).
    if k.key == Key::Escape {
        if s.library.skills.confirm_remove.is_some() {
            close_confirm_remove(s);
            return true;
        }
        if s.library.skills.add_skill_open {
            close_add_skill_dialog(s);
            return true;
        }
        if s.library.skills.add_repo_open {
            close_add_repo_dialog(s);
            return true;
        }
    }

    // Only handle list keyboard navigation when full-window `/skills` is active and no modal is open.
    if s.library.skills.add_skill_open
        || s.library.skills.add_repo_open
        || s.library.skills.confirm_remove.is_some()
    {
        return false;
    }

    let (active_name, active_session) = match &s.route {
        Route::View(path) => match parse_view_path(path) {
            LibraryRoute::Skills { name, session } => {
                (name.map(|n| decode_uri_component(&n)), session)
            }
            _ => return false,
        },
        _ => return false,
    };

    if k.mods.cmd || k.mods.ctrl || k.mods.alt {
        return false;
    }

    // Don't hijack Up/Down when typing inside an unrelated input other than the search box.
    if let Some(focused) = tx.focused()
        && focused != KEY_SEARCH_INPUT
        && !focused.starts_with("library/skills/row/")
    {
        return false;
    }

    match k.key {
        Key::Down | Key::Up => {
            let flat = flattened_visible_skills(&s.library.skills.skills, &s.library.skills.query);
            if flat.is_empty() {
                return false;
            }
            let current = active_name
                .as_deref()
                .or(s.library.skills.selected_name.as_deref());
            let next_idx = match current.and_then(|cur| flat.iter().position(|n| n == cur)) {
                Some(idx) => {
                    if k.key == Key::Down {
                        (idx + 1).min(flat.len() - 1)
                    } else {
                        idx.saturating_sub(1)
                    }
                }
                None => {
                    if k.key == Key::Down {
                        0
                    } else {
                        flat.len() - 1
                    }
                }
            };
            let target = flat[next_idx].clone();
            let path = skill_route_path(Some(&target), active_session.as_deref());
            navigate_in_host(s, &ViewHost::FullWindow, &path, tx);
            true
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// RPC Helpers & Mutations
// ---------------------------------------------------------------------------

fn fetch_skills(s: &mut State) {
    s.library.skills.loading = true;
    s.library.skills.error = None;
    s.library.skills.list_req_gen = s.library.skills.list_req_gen.wrapping_add(1);
    let req_gen = s.library.skills.list_req_gen;

    s.rpc.call::<ListSkills>((), move |s, res, _tx| {
        if s.library.skills.list_req_gen != req_gen {
            return;
        }
        s.library.skills.loading = false;
        match res {
            Ok(skills) => {
                s.library.skills.skills = skills;
                s.library.skills.loaded = true;
                s.library.skills.error = None;
            }
            Err(err) => {
                s.library.skills.error = Some(error_text(&err));
            }
        }
    });
}

fn fetch_skill_body(s: &mut State, name: String) {
    if name.trim().is_empty() {
        return;
    }
    s.library.skills.body_loading.insert(name.clone());
    s.library.skills.body_errors.remove(&name);
    if s.library.skills.selected_name.as_deref() == Some(name.as_str()) {
        s.library.skills.content_loading = true;
    }

    let key_name = name.clone();
    s.rpc.call::<LoadSkill>((name,), move |s, res, _tx| {
        let st = &mut s.library.skills;
        st.body_loading.remove(&key_name);
        match res {
            Ok(body) => {
                st.body_errors.remove(&key_name);
                st.bodies.insert(key_name.clone(), body.clone());
                if st.selected_name.as_deref() == Some(key_name.as_str()) {
                    st.selected_content = Some(body);
                    st.content_loading = false;
                }
            }
            Err(err) => {
                st.body_errors.insert(key_name.clone(), error_text(&err));
                if st.selected_name.as_deref() == Some(key_name.as_str()) {
                    st.content_loading = false;
                }
            }
        }
    });
}

fn ensure_session_harness(s: &mut State, session_id: String) {
    {
        let entry = s
            .library
            .skills
            .session_harness
            .entry(session_id.clone())
            .or_default();
        if entry.loaded || entry.loading {
            return;
        }
        entry.loading = true;
    }

    let sid = session_id.clone();
    s.rpc
        .call::<LoadSession>((session_id, None, Some(1), None), move |s, res, _tx| {
            let entry = s
                .library
                .skills
                .session_harness
                .entry(sid)
                .or_default();
            entry.loading = false;
            entry.loaded = true;
            if let Ok(page) = res {
                entry.agent = page.agent;
                entry.skills = page.skills;
                entry.harness_commands = page.harness_commands;
            }
        });
}

fn submit_save_skill(s: &mut State, session: Option<String>, host: ViewHost) {
    let st = &mut s.library.skills;
    if st.saving {
        return;
    }
    let name = st.draft_name.trim().to_owned();
    let description = st.draft_description.trim().to_owned();
    let body = st.draft_body.clone();
    let always = st.draft_always;
    if name.is_empty() || body.trim().is_empty() {
        return;
    }

    let was_edit = st.edit_mode;
    st.saving = true;

    s.rpc.call::<AddSkill>(
        (name, description, body, always),
        move |s, res, tx| {
            s.library.skills.saving = false;
            match res {
                Ok(saved) => {
                    let saved_name = saved.name.clone();
                    reset_draft(s);
                    close_add_skill_dialog(s);
                    // Invalidate cached body so detail reloads fresh markdown from disk.
                    s.library.skills.bodies.remove(&saved_name);
                    s.library.skills.body_errors.remove(&saved_name);
                    fetch_skills(s);
                    fetch_skill_body(s, saved_name.clone());
                    let path = skill_route_path(Some(&saved_name), session.as_deref());
                    navigate_in_host(s, &host, &path, tx);
                    push_skill_notice(
                        s,
                        NoticeKind::Done,
                        if was_edit {
                            format!("Updated skill {saved_name}")
                        } else {
                            format!("Saved skill {saved_name}")
                        },
                        None,
                    );
                }
                Err(err) => {
                    push_skill_notice(s, NoticeKind::Error, error_text(&err), None);
                }
            }
        },
    );
}

fn toggle_always(s: &mut State, skill: SkillMeta, body_text: String) {
    if s.library.skills.toggling_always || !grouping::is_editable(&skill) {
        return;
    }
    let next_always = !skill.always;
    let skill_name = skill.name.clone();
    s.library.skills.toggling_always = true;

    s.rpc.call::<AddSkill>(
        (
            skill.name,
            skill.description,
            strip_frontmatter(&body_text).to_owned(),
            next_always,
        ),
        move |s, res, _tx| {
            s.library.skills.toggling_always = false;
            match res {
                Ok(updated) => {
                    if let Some(existing) = s
                        .library
                        .skills
                        .skills
                        .iter_mut()
                        .find(|item| item.name == updated.name)
                    {
                        *existing = updated;
                    }
                    s.library.skills.bodies.remove(&skill_name);
                    fetch_skills(s);
                    fetch_skill_body(s, skill_name.clone());
                }
                Err(err) => {
                    push_skill_notice(s, NoticeKind::Error, error_text(&err), None);
                }
            }
        },
    );
}

fn execute_remove(s: &mut State) {
    let Some(target) = s.library.skills.confirm_remove.clone() else {
        return;
    };
    if s.library.skills.removing {
        return;
    }
    let host = s
        .library
        .skills
        .confirm_host
        .clone()
        .unwrap_or(ViewHost::FullWindow);
    let session = s.library.skills.confirm_session.clone();
    s.library.skills.removing = true;

    match target {
        RemoveTarget::Skill(name) => {
            let removed_name = name.clone();
            s.rpc
                .call::<RemoveSkill>((name,), move |s, res, tx| {
                    s.library.skills.removing = false;
                    close_confirm_remove(s);
                    match res {
                        Ok(()) => {
                            s.library.skills.bodies.remove(&removed_name);
                            s.library.skills.body_errors.remove(&removed_name);
                            let was_selected =
                                s.library.skills.selected_name.as_deref() == Some(&removed_name);
                            s.library
                                .skills
                                .skills
                                .retain(|item| item.name != removed_name);
                            if was_selected {
                                select_skill(s, None);
                                let path = skill_route_path(None, session.as_deref());
                                navigate_in_host(s, &host, &path, tx);
                            }
                            fetch_skills(s);
                            push_skill_notice(
                                s,
                                NoticeKind::Done,
                                format!("Removed skill {removed_name}"),
                                None,
                            );
                        }
                        Err(err) => {
                            push_skill_notice(s, NoticeKind::Error, error_text(&err), None);
                        }
                    }
                });
        }
        RemoveTarget::Repo(repo) => {
            let removed_repo = repo.clone();
            s.rpc
                .call::<RemoveSkillRepo>((repo,), move |s, res, tx| {
                    s.library.skills.removing = false;
                    close_confirm_remove(s);
                    match res {
                        Ok(()) => {
                            let selected_in_repo = s.library.skills.selected_name.as_deref().is_some_and(
                                |sel| {
                                    s.library.skills.skills.iter().any(|item| {
                                        item.name == sel
                                            && item.repo.as_deref() == Some(removed_repo.as_str())
                                    })
                                },
                            );
                            let removed_names: Vec<String> = s
                                .library
                                .skills
                                .skills
                                .iter()
                                .filter(|item| item.repo.as_deref() == Some(removed_repo.as_str()))
                                .map(|item| item.name.clone())
                                .collect();
                            for n in &removed_names {
                                s.library.skills.bodies.remove(n);
                                s.library.skills.body_errors.remove(n);
                            }
                            s.library
                                .skills
                                .skills
                                .retain(|item| item.repo.as_deref() != Some(removed_repo.as_str()));
                            if selected_in_repo {
                                select_skill(s, None);
                                let path = skill_route_path(None, session.as_deref());
                                navigate_in_host(s, &host, &path, tx);
                            }
                            fetch_skills(s);
                            push_skill_notice(
                                s,
                                NoticeKind::Done,
                                format!("Removed repo {removed_repo}"),
                                None,
                            );
                        }
                        Err(err) => {
                            push_skill_notice(s, NoticeKind::Error, error_text(&err), None);
                        }
                    }
                });
        }
    }
}

fn submit_add_repo(s: &mut State) {
    if s.library.skills.adding_repo {
        return;
    }
    let url = s.library.skills.draft_repo_url.trim().to_owned();
    if url.is_empty() {
        return;
    }
    s.library.skills.adding_repo = true;

    s.rpc
        .call::<AddSkillRepo>((url, None), move |s, res, _tx| {
            s.library.skills.adding_repo = false;
            match res {
                Ok(added) => {
                    s.library.skills.draft_repo_url.clear();
                    s.library.skills.draft_repo_url_edit = TextEdit::new("");
                    fetch_skills(s);
                    push_skill_notice(
                        s,
                        NoticeKind::Done,
                        format!("Added {} skills", added.len()),
                        None,
                    );
                }
                Err(err) => {
                    push_skill_notice(s, NoticeKind::Error, error_text(&err), None);
                }
            }
        });
}

fn trigger_sync(s: &mut State) {
    if s.library.skills.syncing {
        return;
    }
    s.library.skills.syncing = true;

    s.rpc.call::<SyncSkills>((), move |s, res, _tx| {
        s.library.skills.syncing = false;
        match res {
            Ok(results) => {
                notify_sync_results(s, &results);
                s.library.skills.bodies.clear();
                fetch_skills(s);
                if let Some(selected) = s.library.skills.selected_name.clone() {
                    fetch_skill_body(s, selected);
                }
            }
            Err(err) => {
                push_skill_notice(s, NoticeKind::Error, error_text(&err), None);
            }
        }
    });
}

/// Port of `components/settings/shared.tsx:toastSync` for `SyncSkills`.
fn notify_sync_results(s: &mut State, results: &[SyncResult]) {
    if results.is_empty() {
        push_skill_notice(s, NoticeKind::Info, "No skill repos to sync.", None);
        return;
    }
    let errors: Vec<String> = results
        .iter()
        .filter(|r| r.status.starts_with("error:"))
        .map(|r| format!("{}: {}", r.name, r.status))
        .collect();
    if !errors.is_empty() {
        push_skill_notice(
            s,
            NoticeKind::Error,
            "Skill sync had errors",
            Some(errors.join("; ")),
        );
        return;
    }
    let updated: Vec<&str> = results
        .iter()
        .filter(|r| r.status == "updated")
        .map(|r| r.name.as_str())
        .collect();
    if !updated.is_empty() {
        push_skill_notice(
            s,
            NoticeKind::Done,
            format!("Updated {}", updated.join(", ")),
            None,
        );
    } else {
        push_skill_notice(s, NoticeKind::Info, "Already up to date.", None);
    }
}

/// Port of `components/chat/slash.ts:draftSkill` — park `skill_name` on `session` (or create a
/// new session when `session` is `None`), navigate to it, and focus the composer.
fn use_skill(s: &mut State, skill_name: String, session: Option<String>, tx: &mut Tx) {
    if s.library.skills.using_skill {
        return;
    }
    if let Some(sid) = session.filter(|id| !id.trim().is_empty()) {
        s.composer.drafts.park_skill(&sid, skill_name);
        navigate(s, Route::Session(sid), tx);
        refocus_composer(s, tx);
        return;
    }

    s.library.skills.using_skill = true;
    let sel = s.pickers.selection();
    let model = s.meta.selected_model();
    let effort = s.meta.selected_effort();
    match build_create_options(&sel, model, effort) {
        Some(opts) => {
            s.rpc.call::<CreateSession>((opts,), move |s, res, tx| {
                s.library.skills.using_skill = false;
                match res {
                    Ok(open) => finish_draft_skill(s, open.session, skill_name, tx),
                    Err(err) => push_skill_notice(s, NoticeKind::Error, error_text(&err), None),
                }
            });
        }
        None => {
            s.rpc.call::<NewSession>((), move |s, res, tx| {
                s.library.skills.using_skill = false;
                match res {
                    Ok(id) => finish_draft_skill(s, id, skill_name, tx),
                    Err(err) => push_skill_notice(s, NoticeKind::Error, error_text(&err), None),
                }
            });
        }
    }
}

fn finish_draft_skill(s: &mut State, id: String, skill_name: String, tx: &mut Tx) {
    s.composer.drafts.park_skill(&id, skill_name);
    s.composer.drafts.carry_suffix(NEW_CHAT_DRAFT_KEY, &id);
    s.composer.drafts.set_text(&id, String::new());
    s.composer.drafts.spend_new_chat();
    navigate(s, Route::Session(id), tx);
    refocus_composer(s, tx);
}

/// Port of `Skills.tsx:69-73` + `slash.ts:sendRaw`: send an ACP harness command verbatim
/// (`/<command>` or `/skill:<name>`) to `session`, bypassing theuth's `/skill:` parking.
fn send_harness_command(s: &mut State, session: String, command: String) {
    if s.library.skills.sending_harness || session.trim().is_empty() {
        return;
    }
    let payload = format!("/{command}");
    let running = crate::session::store::session_meta(&session)
        .live_turn
        .is_some();
    let client_id = new_client_id();
    s.library.skills.sending_harness = true;

    let sid = session.clone();
    let sent_text = payload.clone();
    if running {
        s.rpc.call::<Steer>(
            (session, payload, Some(client_id), Vec::new(), None),
            move |s, res, tx| {
                s.library.skills.sending_harness = false;
                match res {
                    Ok(_) => {
                        crate::session::store::mark_sent(&sid, sent_text);
                        navigate(s, Route::Session(sid), tx);
                    }
                    Err(err) => push_skill_notice(s, NoticeKind::Error, error_text(&err), None),
                }
            },
        );
    } else {
        s.rpc.call::<SendInput>(
            (Some(session), payload, Vec::new(), None, Some(client_id)),
            move |s, res, tx| {
                s.library.skills.sending_harness = false;
                match res {
                    Ok(target_sid) => {
                        crate::session::store::mark_sent(&target_sid, sent_text);
                        navigate(s, Route::Session(target_sid), tx);
                    }
                    Err(err) => push_skill_notice(s, NoticeKind::Error, error_text(&err), None),
                }
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Dialog & Draft Helpers
// ---------------------------------------------------------------------------

fn host_scope(host: &ViewHost) -> String {
    match host {
        ViewHost::FullWindow => String::new(),
        ViewHost::Tile { tile_id, .. } => format!(":tile:{tile_id}"),
    }
}

fn open_new_skill_dialog(s: &mut State, host: &ViewHost) {
    reset_draft(s);
    let scope = host_scope(host);
    s.library.skills.edit_mode = false;
    s.library.skills.add_skill_open = true;
    s.library.skills.dialog_scope = scope.clone();
    s.ui.open(format!("{KEY_DIALOG_NEW}{scope}"));
}

fn open_edit_skill_dialog(s: &mut State, skill: &SkillMeta, body_text: &str, host: &ViewHost) {
    let clean_body = strip_frontmatter(body_text).to_owned();
    let scope = host_scope(host);
    let st = &mut s.library.skills;
    st.edit_mode = true;
    st.draft_name = skill.name.clone();
    st.draft_description = skill.description.clone();
    st.draft_body = clean_body.clone();
    st.draft_always = skill.always;
    st.draft_name_edit = TextEdit::new(&skill.name);
    st.draft_desc_edit = TextEdit::new(&skill.description);
    st.draft_body_edit = TextEdit::new(&clean_body);
    st.add_skill_open = true;
    st.dialog_scope = scope.clone();
    s.ui.open(format!("{KEY_DIALOG_NEW}{scope}"));
}

fn close_add_skill_dialog(s: &mut State) {
    let scope = s.library.skills.dialog_scope.clone();
    s.library.skills.add_skill_open = false;
    s.library.skills.edit_mode = false;
    s.ui.close(KEY_DIALOG_NEW);
    if !scope.is_empty() {
        s.ui.close(&format!("{KEY_DIALOG_NEW}{scope}"));
    }
}

fn open_repos_dialog(s: &mut State, host: &ViewHost) {
    let scope = host_scope(host);
    s.library.skills.add_repo_open = true;
    s.library.skills.dialog_scope = scope.clone();
    s.ui.open(format!("{KEY_DIALOG_REPOS}{scope}"));
}

fn close_add_repo_dialog(s: &mut State) {
    let scope = s.library.skills.dialog_scope.clone();
    s.library.skills.add_repo_open = false;
    s.ui.close(KEY_DIALOG_REPOS);
    if !scope.is_empty() {
        s.ui.close(&format!("{KEY_DIALOG_REPOS}{scope}"));
    }
}

fn open_confirm_remove(
    s: &mut State,
    target: RemoveTarget,
    host: ViewHost,
    session: Option<String>,
) {
    let scope = host_scope(&host);
    s.library.skills.confirm_remove = Some(target);
    s.library.skills.confirm_host = Some(host);
    s.library.skills.confirm_session = session;
    s.library.skills.dialog_scope = scope.clone();
    s.ui.open(format!("{KEY_DIALOG_CONFIRM}{scope}"));
}

fn close_confirm_remove(s: &mut State) {
    let scope = s.library.skills.dialog_scope.clone();
    s.library.skills.confirm_remove = None;
    s.library.skills.confirm_host = None;
    s.library.skills.confirm_session = None;
    s.ui.close(KEY_DIALOG_CONFIRM);
    if !scope.is_empty() {
        s.ui.close(&format!("{KEY_DIALOG_CONFIRM}{scope}"));
    }
}

fn reset_draft(s: &mut State) {
    let st = &mut s.library.skills;
    st.draft_name.clear();
    st.draft_description.clear();
    st.draft_body.clear();
    st.draft_always = false;
    st.draft_name_edit = TextEdit::new("");
    st.draft_desc_edit = TextEdit::new("");
    st.draft_body_edit = TextEdit::new("");
}

fn mark_copied(s: &mut State, tag: String, value: String, tx: &mut Tx) {
    tx.copy(value);
    let now = s.library.skills.last_now_s;
    s.library.skills.copied_tag = Some(tag);
    s.library.skills.copied_until_s = Some(now + COPIED_HOLD_S);
}

fn is_copied(s: &State, tag: &str) -> bool {
    s.library.skills.copied_tag.as_deref() == Some(tag)
        && s.library.skills.copied_until_s.is_some()
}

fn sync_edit_from_backing<'a>(edit: &'a mut TextEdit, backing: &str) -> &'a mut TextEdit {
    if edit.text != backing {
        *edit = TextEdit::new(backing);
    }
    edit
}

fn push_skill_notice(s: &mut State, kind: NoticeKind, text: impl Into<String>, detail: Option<String>) {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let created = now_ms();
    push_notice(
        s,
        NoticeItem {
            id: format!("skills:{n}"),
            kind,
            text: text.into(),
            detail,
            created_ms: created,
            expires_ms: Some(created.saturating_add(4_500)),
            action_label: None,
            cancel_label: None,
        },
    );
}

fn error_text(err: &RpcError) -> String {
    let s = err.to_string();
    if s.trim().is_empty() {
        "Request failed.".to_owned()
    } else {
        s
    }
}

fn skill_route_path(name: Option<&str>, session: Option<&str>) -> String {
    let base = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("/skills/{}", encode_uri_component(n)),
        None => "/skills".to_owned(),
    };
    match session.map(str::trim).filter(|sid| !sid.is_empty()) {
        Some(sid) => format!("{base}?session={}", encode_uri_component(sid)),
        None => base,
    }
}

fn flattened_visible_skills(skills: &[SkillMeta], query: &str) -> Vec<String> {
    grouping::group_skills(skills, query)
        .into_iter()
        .flat_map(|g| g.skills.into_iter().map(|s| s.name))
        .collect()
}

/// Strip leading YAML frontmatter (`---\n...\n---\n`) matching `Skills.tsx:301`.
fn strip_frontmatter(src: &str) -> &str {
    let rest = if let Some(r) = src.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = src.strip_prefix("---\n") {
        r
    } else {
        return src;
    };

    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            return &rest[offset..];
        }
    }
    src
}

/// Build the full raw markdown (including YAML frontmatter if the backend already stripped it)
/// for the Raw source view.
fn build_raw_markdown(skill: Option<&SkillMeta>, body: &str) -> String {
    if body.starts_with("---\n") || body.starts_with("---\r\n") {
        return body.to_owned();
    }
    let Some(meta) = skill else {
        return body.to_owned();
    };
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("name: {}\n", meta.name));
    if !meta.description.is_empty() {
        out.push_str(&format!("description: {}\n", meta.description));
    }
    if meta.always {
        out.push_str("always: true\n");
    }
    out.push_str("---\n\n");
    out.push_str(body);
    out
}

fn str_hash(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn resolve_body<'a>(st: &'a SkillsState, name: &str) -> Option<&'a SkillBody> {
    st.bodies
        .get(name)
        .or_else(|| st.selected_content.as_ref().filter(|b| b.name == name))
}

fn session_loaded_skills(s: &State, session: Option<&str>) -> Vec<String> {
    let Some(sid) = session.map(str::trim).filter(|id| !id.is_empty()) else {
        return Vec::new();
    };
    let meta = crate::session::store::session_meta(sid);
    if !meta.skills.is_empty() {
        return meta.skills;
    }
    s.library
        .skills
        .session_harness
        .get(sid)
        .map(|c| c.skills.clone())
        .unwrap_or_default()
}

fn session_agent_and_harness(
    s: &State,
    session: Option<&str>,
) -> (Option<String>, Vec<HarnessCommand>) {
    let Some(sid) = session.map(str::trim).filter(|id| !id.is_empty()) else {
        return (None, Vec::new());
    };
    let cached = s.library.skills.session_harness.get(sid);
    let agent = crate::session::store::session_meta(sid)
        .agent
        .or_else(|| cached.and_then(|c| c.agent.clone()));
    let cmds = cached
        .map(|c| c.harness_commands.clone())
        .unwrap_or_default();
    (agent, cmds)
}

// ---------------------------------------------------------------------------
// Public Views
// ---------------------------------------------------------------------------

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    name: Option<&str>,
    session: Option<&str>,
    host: &ViewHost,
) -> El {
    let decoded_name = name.map(decode_uri_component);
    let clean_route_name = decoded_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());

    let effective_session = session
        .map(str::trim)
        .filter(|sid| !sid.is_empty())
        .or_else(|| host.host_session());

    // Single-skill viewer when hosted inside `TileKind::Skill` (`components/tiles/kinds/skill.tsx`).
    let is_skill_tile = matches!(
        host,
        ViewHost::Tile { tile_id, .. }
            if s.panes
                .tiles
                .get(tile_id)
                .is_some_and(|t| t.kind == TileKind::Skill)
    );
    if is_skill_tile {
        return view_single_skill_tile(s, cx, clean_route_name, effective_session, host);
    }

    // Master-detail `/skills` and `/skills/:name` view.
    let active_name = clean_route_name.or(s.library.skills.selected_name.as_deref());
    let st = &s.library.skills;
    let t = tok(cx);
    let sync_ink = button_text_color(t, ButtonVariant::Ghost);

    let sync_icon = if st.syncing {
        let kit = theme_kit::kit(cx);
        Spinner::new()
            .size(14.0)
            .color(sync_ink)
            .essential(true)
            .build(&kit)
    } else {
        icons::refresh_cw(14.0, sync_ink)
    };

    let repos_host = host.clone();
    let new_host = host.clone();
    let actions = vec![
        button_with(
            cx,
            ButtonContent::IconText {
                icon: sync_icon,
                text: if st.syncing {
                    "Syncing".to_owned()
                } else {
                    "Sync".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key("library/skills/action/sync")
                .has_svg(true)
                .disabled(st.syncing)
                .a11y_label("Sync skill repos"),
        )
        .help("Pull latest changes from all skill repos")
        .on_press(|s: &mut State, _tx| trigger_sync(s)),
        button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::folder_git_2(14.0, sync_ink),
                text: "Repos".to_owned(),
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key("library/skills/action/repos")
                .has_svg(true)
                .a11y_label("Manage skill repos"),
        )
        .on_press(move |s: &mut State, _tx| open_repos_dialog(s, &repos_host)),
        button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::plus(14.0, sync_ink),
                text: "New skill".to_owned(),
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key("library/skills/action/new")
                .has_svg(true)
                .a11y_label("Create new skill"),
        )
        .on_press(move |s: &mut State, _tx| open_new_skill_dialog(s, &new_host)),
    ];

    let aside = view_aside(s, cx, active_name, effective_session, host);
    let main = view_main(s, cx, active_name, effective_session, host);

    let split = row()
        .key("library/skills/split")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(aside)
        .child(main);

    let shell = page_shell(s, cx, host, "Skills", actions, split);

    // Attach portaled dialogs as siblings so `dialog_with` can mount into `OVERLAY_MODALS`.
    let session_owned = effective_session.map(str::to_owned);
    let scope = host_scope(host);
    col()
        .key(format!("library/skills/root{scope}"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(shell)
        .child(view_new_skill_dialog(s, cx, session_owned.clone(), host.clone()))
        .child(view_repos_dialog(s, cx, session_owned, host.clone()))
        .child(view_confirm_remove_dialog(s, cx, host))
}

/// Standalone rendered skill markdown body (`export function SkillBody` in `Skills.tsx`).
/// Shared between the `/skills/:name` detail pane, `TileKind::Skill`, and transcript cards.
pub fn view_skill_body(s: &State, cx: &mut Cx<State>, name: &str) -> El {
    let meta = s.library.skills.skills.iter().find(|m| m.name == name);
    view_skill_body_inner(s, cx, name, meta, false)
}

// ---------------------------------------------------------------------------
// Single-Skill Tile View (`TileKind::Skill`)
// ---------------------------------------------------------------------------

fn view_single_skill_tile(
    s: &State,
    cx: &mut Cx<State>,
    name: Option<&str>,
    session: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let scope = host_scope(host);
    let Some(skill_name) = name else {
        return col()
            .key(format!("library/skills/tile/empty{scope}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No skill selected.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    };

    let shown = s.library.skills.skills.iter().find(|m| m.name == skill_name);

    let inner = if let Some(skill) = shown {
        view_skill_detail(s, cx, skill, session, host, true)
    } else {
        // Metadata hasn't loaded yet or skill is referenced by name only (like transcript cards):
        // show compact name header + direct SkillBody.
        let st = &s.library.skills;
        let outline_ink = button_text_color(t, ButtonVariant::Outline);
        let slash_pill = view_slash_pill(s, cx, skill_name);
        let body_text = resolve_body(st, skill_name)
            .map(|b| strip_frontmatter(&b.body).to_owned())
            .unwrap_or_default();
        let copy_tag = format!("prompt:{skill_name}");
        let copied_prompt = is_copied(s, &copy_tag);

        let copy_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if copied_prompt {
                    icons::check(14.0, t.status_success_fg)
                } else {
                    icons::copy(14.0, outline_ink)
                },
                text: if copied_prompt {
                    "Copied".to_owned()
                } else {
                    "Copy prompt".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("library/skills/tile/copy/{skill_name}{scope}"))
                .has_svg(true)
                .disabled(body_text.is_empty()),
        )
        .on_press(move |s: &mut State, tx| {
            mark_copied(s, copy_tag.clone(), body_text.clone(), tx);
        });

        let raw_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if st.raw_mode {
                    icons::eye(14.0, outline_ink)
                } else {
                    icons::code(14.0, outline_ink)
                },
                text: if st.raw_mode {
                    "Rendered".to_owned()
                } else {
                    "Raw".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("library/skills/tile/raw-toggle/{skill_name}{scope}"))
                .has_svg(true),
        )
        .on_press(|s: &mut State, _tx| {
            s.library.skills.raw_mode = !s.library.skills.raw_mode;
        });

        col()
            .key(format!("library/skills/tile/raw/{skill_name}{scope}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .items_center()
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w_full()
                    .max_w(DETAIL_MAX_W)
                    .px(24.0)
                    .py(16.0)
                    .gap(12.0)
                    .child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .items_center()
                            .flex_wrap()
                            .gap(8.0)
                            .child(
                                text(skill_name.to_owned())
                                    .font(text_lg(weight::SEMIBOLD))
                                    .color(t.fg_primary)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .truncate(),
                            )
                            .child(slash_pill)
                            .child(copy_btn)
                            .child(raw_btn),
                    )
                    .child(el().w_full().h(1.0).fill(t.border_subtle))
                    .child(view_skill_body_inner(s, cx, skill_name, None, st.raw_mode)),
            )
    };

    let session_owned = session.map(str::to_owned);
    col()
        .key(format!("library/skills/tile/root/{skill_name}{scope}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(inner)
        .child(view_new_skill_dialog(s, cx, session_owned, host.clone()))
}

// ---------------------------------------------------------------------------
// Left Pane (Search + Sync + ACP Harness + Grouped Skill List)
// ---------------------------------------------------------------------------

fn view_aside(
    s: &State,
    cx: &mut Cx<State>,
    active_name: Option<&str>,
    session: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let st = &s.library.skills;
    let aside_w = if host.is_tiled() {
        ASIDE_WIDTH_TILED
    } else {
        ASIDE_WIDTH_FULL
    };

    // Search input + compact Sync button
    let search_bar = view_search_bar(s, cx);

    // Build scrollable list children
    let mut list_children: Vec<El> = Vec::new();

    if st.loading && !st.loaded {
        list_children.push(
            col()
                .key("library/skills/list/skeleton")
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .child(
                    el().w_frac(0.66)
                        .h(32.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2),
                )
                .child(
                    el().w_frac(0.50)
                        .h(32.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2),
                ),
        );
    }

    if let Some(err) = &st.error {
        list_children.push(
            col()
                .key("library/skills/list/error")
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .child(
                    text(err.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        "Retry",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key("library/skills/list/retry"),
                    )
                    .on_press(|s: &mut State, _tx| fetch_skills(s)),
                ),
        );
    }

    let groups = grouping::group_skills(&st.skills, &st.query);
    let (agent, harness_cmds) = session_agent_and_harness(s, session);
    let harness = if agent.is_some() && !harness_cmds.is_empty() {
        Some(grouping::split_harness_commands(&harness_cmds, &st.query))
    } else {
        None
    };
    let harness_rows = harness
        .as_ref()
        .map_or(0, |h| h.skills.len() + h.commands.len());

    if st.loaded && st.skills.is_empty() && st.error.is_none() {
        list_children.push(
            col()
                .key("library/skills/list/empty")
                .w_full()
                .padding(12.0)
                .gap(12.0)
                .child(
                    text("No skills yet.")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_secondary)
                        .wrap(),
                )
                .child(
                    text(WHAT)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                )
                .child(
                    text("Write one with New skill, or add a git repo of skills under Repos.")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    } else if !st.skills.is_empty() && groups.is_empty() && harness_rows == 0 {
        list_children.push(
            col()
                .key("library/skills/list/no-match")
                .w_full()
                .padding(12.0)
                .child(
                    text(format!("No skill matches \u{201c}{}\u{201d}.", st.query.trim()))
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    }

    // ACP child harness skills & commands section (shown first when active, matching Skills.tsx:119-153)
    if let (Some(agent_name), Some(h)) = (agent.as_deref(), harness.as_ref())
        && harness_rows > 0
        && let Some(sid) = session
    {
        list_children.push(view_harness_section(cx, agent_name, sid, h, st.sending_harness));
    }

    // Grouped installed skills (Local first, then cloned repos alphabetically)
    let loaded_in_chat = session_loaded_skills(s, session);
    for group in groups {
        list_children.push(view_skill_group(
            cx,
            &group,
            active_name,
            session,
            host,
            &loaded_in_chat,
        ));
    }

    let list_scroll = col()
        .key("library/skills/aside/scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .scroll(ScrollSpec::default())
        .children(list_children);

    col()
        .key("library/skills/aside")
        .w(aside_w)
        .shrink_by(0.0)
        .h_full()
        .min_h(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
        .child(search_bar)
        .child(list_scroll)
}

fn view_search_bar(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let st = &s.library.skills;
    let fallback_edit;
    let edit_ref = if st.query_edit.text == st.query {
        &st.query_edit
    } else {
        fallback_edit = TextEdit::new(&st.query);
        &fallback_edit
    };

    let has_query = !st.query.is_empty();

    let field = text_input(edit_ref)
        .key(KEY_SEARCH_INPUT)
        .grow(1.0)
        .min_w(0.0)
        .font(text_sm(weight::NORMAL))
        .color(t.fg_primary)
        .placeholder("Search skills", t.fg_tertiary)
        .label("Search skills")
        .on_edit(|s: &mut State| {
            let backing = s.library.skills.query.clone();
            sync_edit_from_backing(&mut s.library.skills.query_edit, &backing)
        })
        .on_input_change(|s: &mut State, _tx| {
            s.library.skills.query = s.library.skills.query_edit.text.clone();
        })
        .on_input_key(|s: &mut State, k: &KeyEvent, _tx| {
            if k.key == Key::Escape && !s.library.skills.query.is_empty() {
                s.library.skills.query.clear();
                s.library.skills.query_edit = TextEdit::new("");
                return true;
            }
            false
        });

    let mut search_box = row()
        .key("library/skills/search-box")
        .grow(1.0)
        .min_w(0.0)
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(10.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(icons::search(15.0, t.fg_tertiary))
        .child(field);

    if has_query {
        let clear_btn = el()
            .key("library/skills/search-clear")
            .role("button")
            .label("Clear search")
            .w(20.0)
            .h(20.0)
            .center()
            .radius(radius::FULL)
            .hover_fill(t.bg_layer_3)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(icons::x(12.0, t.fg_tertiary))
            .on_press(|s: &mut State, tx| {
                s.library.skills.query.clear();
                s.library.skills.query_edit = TextEdit::new("");
                tx.focus(KEY_SEARCH_INPUT, false);
            });
        search_box = search_box.child(clear_btn);
    }

    let sync_ink = button_text_color(t, ButtonVariant::Ghost);
    let sync_icon = if st.syncing {
        let kit = theme_kit::kit(cx);
        Spinner::new()
            .size(14.0)
            .color(sync_ink)
            .essential(true)
            .build(&kit)
    } else {
        icons::refresh_cw(14.0, sync_ink)
    };

    let sync_btn = button_with(
        cx,
        ButtonContent::Icon(sync_icon),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key("library/skills/aside/sync")
            .disabled(st.syncing)
            .a11y_label("Sync skills"),
    )
    .help("Sync skill repos")
    .on_press(|s: &mut State, _tx| trigger_sync(s));

    row()
        .key("library/skills/search-bar")
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .items_center()
        .child(search_box)
        .child(sync_btn)
}

fn view_harness_section(
    cx: &mut Cx<State>,
    agent: &str,
    session_id: &str,
    harness: &grouping::HarnessSplit,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let mut children: Vec<El> = Vec::new();

    if !harness.skills.is_empty() {
        children.push(
            row()
                .w_full()
                .px(10.0)
                .pt(8.0)
                .pb(4.0)
                .gap(4.0)
                .items_center()
                .child(
                    text("Harness skills")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(format!("\u{00b7} loaded by {agent}"))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                ),
        );

        for (sname, desc) in &harness.skills {
            let sid = session_id.to_owned();
            let cmd = format!("skill:{sname}");
            let mut row_el = col()
                .key(format!("library/skills/harness-skill/{sname}"))
                .role("button")
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(2.0)
                .radius(radius::SM)
                .help(format!("send /skill:{sname} to {agent}"))
                .child(
                    text(sname.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(
                    text(desc.clone())
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .truncate(),
                );
            if disabled {
                row_el = row_el.dim(0.5);
            } else {
                row_el = row_el
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .on_press(move |s: &mut State, _tx| {
                        send_harness_command(s, sid.clone(), cmd.clone());
                    });
            }
            children.push(row_el);
        }
    }

    if !harness.commands.is_empty() {
        children.push(
            el().w_full()
                .px(10.0)
                .pt(8.0)
                .pb(4.0)
                .child(
                    text("Commands")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        );

        for cmd in &harness.commands {
            let sid = session_id.to_owned();
            let cmd_name = cmd.name.clone();
            let mut header = row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(
                    text(cmd.name.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                );
            if let Some(hint) = &cmd.hint
                && !hint.is_empty()
            {
                header = header.child(
                    text(hint.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                );
            }

            let mut row_el = col()
                .key(format!("library/skills/harness-cmd/{}", cmd.name))
                .role("button")
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(2.0)
                .radius(radius::SM)
                .help(format!("send /{} to {agent}", cmd.name))
                .child(header)
                .child(
                    text(cmd.description.clone())
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .truncate(),
                );
            if disabled {
                row_el = row_el.dim(0.5);
            } else {
                row_el = row_el
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .on_press(move |s: &mut State, _tx| {
                        send_harness_command(s, sid.clone(), cmd_name.clone());
                    });
            }
            children.push(row_el);
        }
    }

    col()
        .key("library/skills/harness-section")
        .w_full()
        .px(8.0)
        .pb(8.0)
        .children(children)
}

fn view_skill_group(
    cx: &mut Cx<State>,
    group: &grouping::SkillGroup,
    active_name: Option<&str>,
    session: Option<&str>,
    host: &ViewHost,
    loaded_in_chat: &[String],
) -> El {
    let t = tok(cx);
    let title = if group.source == LOCAL_GROUP {
        "Local"
    } else {
        group.source.as_str()
    };

    let mut rows: Vec<El> = Vec::with_capacity(group.skills.len() + 1);
    rows.push(
        el().w_full()
            .px(10.0)
            .pt(8.0)
            .pb(4.0)
            .child(
                text(title.to_owned())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_tertiary),
            ),
    );

    for skill in &group.skills {
        let is_selected = active_name == Some(skill.name.as_str());
        let is_in_chat = loaded_in_chat.iter().any(|n| n == &skill.name);
        let nav_path = skill_route_path(Some(&skill.name), session);
        let nav_host = host.clone();

        let mut top_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .child(
                text(skill.name.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            );

        if is_in_chat {
            top_row = top_row.child(
                text("\u{25cf}")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_accent)
                    .help("In this chat"),
            );
        }

        if skill.always {
            top_row = top_row.child(badge(cx, "always", BadgeVariant::Secondary));
        }

        let mut item = col()
            .key(format!("library/skills/row/{}", skill.name))
            .role("button")
            .label(skill.name.clone())
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(8.0)
            .gap(2.0)
            .radius(10.0)
            .fill(if is_selected {
                t.bg_layer_2
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.bg_layer_2)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(top_row);

        if !skill.description.is_empty() {
            item = item.child(
                text(skill.description.clone())
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .truncate(),
            );
        }

        item = item.on_press(move |s: &mut State, tx| {
            navigate_in_host(s, &nav_host, &nav_path, tx);
        });

        rows.push(item);
    }

    col()
        .key(format!("library/skills/group/{}", group.source))
        .w_full()
        .px(8.0)
        .pb(8.0)
        .gap(2.0)
        .children(rows)
}

// ---------------------------------------------------------------------------
// Right Pane (Detail, Not-Found, Loading, Empty Prompt)
// ---------------------------------------------------------------------------

fn view_main(
    s: &State,
    cx: &mut Cx<State>,
    active_name: Option<&str>,
    session: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let st = &s.library.skills;

    let shown = active_name.and_then(|n| st.skills.iter().find(|item| item.name == n));

    if let Some(skill) = shown {
        return view_skill_detail(s, cx, skill, session, host, false);
    }

    if let Some(missing) = active_name {
        if !st.loaded && st.loading {
            let kit = theme_kit::kit(cx);
            return col()
                .key("library/skills/main/loading")
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .center()
                .gap(8.0)
                .child(
                    Spinner::new()
                        .size(16.0)
                        .color(t.fg_tertiary)
                        .essential(true)
                        .build(&kit),
                )
                .child(
                    text("Loading skill\u{2026}")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
        }

        let back_host = host.clone();
        let back_path = skill_route_path(None, session);
        return col()
            .key(format!("library/skills/main/not-found/{missing}"))
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .gap(12.0)
            .child(
                text(format!("No skill named \u{201c}{missing}\u{201d}."))
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .align(Align::Center),
            )
            .child(
                button_with(
                    cx,
                    "Back to skills",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key("library/skills/not-found/back"),
                )
                .on_press(move |s: &mut State, tx| {
                    navigate_in_host(s, &back_host, &back_path, tx);
                }),
            );
    }

    let prompt = if !st.skills.is_empty() {
        "Pick a skill."
    } else {
        WHAT
    };

    col()
        .key("library/skills/main/empty")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .child(
            el().max_w(EMPTY_MAX_W).child(
                text(prompt)
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .align(Align::Center)
                    .wrap(),
            ),
        )
}

fn view_skill_detail(
    s: &State,
    cx: &mut Cx<State>,
    skill: &SkillMeta,
    session: Option<&str>,
    host: &ViewHost,
    compact_tile: bool,
) -> El {
    let t = tok(cx);
    let st = &s.library.skills;
    let editable = grouping::is_editable(skill);
    let repo_path = grouping::repo_dir(skill);
    let body_opt = resolve_body(st, &skill.name);
    let body_text = body_opt.map(|b| b.body.clone()).unwrap_or_default();

    let outline_ink = button_text_color(t, ButtonVariant::Outline);
    let ghost_ink = button_text_color(t, ButtonVariant::Ghost);

    // ── Header Title + Slash-Command Pill + Source Badge ──
    let slash_pill = view_slash_pill(s, cx, &skill.name);
    let source_badge = match &skill.repo {
        Some(repo) => badge(cx, repo.clone(), BadgeVariant::Outline),
        None => badge(cx, "local", BadgeVariant::Secondary),
    };

    let title_group = row()
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .child(
            text(skill.name.clone())
                .font(text_lg(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(slash_pill)
        .child(source_badge);

    // ── Header Actions ──
    let mut action_btns: Vec<El> = Vec::new();

    // Use / Open in New Chat
    let use_name = skill.name.clone();
    let use_session = session.map(str::to_owned);
    let use_label = if session.is_some() {
        "Use"
    } else {
        "Open in New Chat"
    };
    action_btns.push(
        button_with(
            cx,
            use_label,
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("library/skills/detail/use/{}", skill.name))
                .disabled(st.using_skill),
        )
        .help(if session.is_some() {
            "Park this skill in the current chat's composer"
        } else {
            "Start a new chat with this skill parked in the composer"
        })
        .on_press(move |s: &mut State, tx| {
            use_skill(s, use_name.clone(), use_session.clone(), tx);
        }),
    );

    // Copy prompt
    let copy_tag = format!("prompt:{}", skill.name);
    let copied_prompt = is_copied(s, &copy_tag);
    let copy_payload = if !body_text.is_empty() {
        strip_frontmatter(&body_text).to_owned()
    } else {
        skill.description.clone()
    };
    action_btns.push(
        button_with(
            cx,
            ButtonContent::IconText {
                icon: if copied_prompt {
                    icons::check(14.0, t.status_success_fg)
                } else {
                    icons::copy(14.0, outline_ink)
                },
                text: if copied_prompt {
                    "Copied".to_owned()
                } else {
                    "Copy prompt".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("library/skills/detail/copy/{}", skill.name))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx| {
            mark_copied(s, copy_tag.clone(), copy_payload.clone(), tx);
        }),
    );

    // Raw / Rendered toggle
    action_btns.push(
        button_with(
            cx,
            ButtonContent::IconText {
                icon: if st.raw_mode {
                    icons::eye(14.0, outline_ink)
                } else {
                    icons::code(14.0, outline_ink)
                },
                text: if st.raw_mode {
                    "Rendered".to_owned()
                } else {
                    "Raw".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("library/skills/detail/raw-toggle/{}", skill.name))
                .has_svg(true),
        )
        .help(if st.raw_mode {
            "Switch to rendered markdown"
        } else {
            "Inspect raw frontmatter and markdown source"
        })
        .on_press(|s: &mut State, _tx| {
            s.library.skills.raw_mode = !s.library.skills.raw_mode;
        }),
    );

    // Edit (for editable local `<name>.md` skills)
    if editable {
        let edit_skill = skill.clone();
        let edit_body = body_text.clone();
        let edit_host = host.clone();
        action_btns.push(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::pencil(14.0, outline_ink),
                    text: "Edit".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("library/skills/detail/edit/{}", skill.name))
                    .has_svg(true)
                    .disabled(body_opt.is_none()),
            )
            .on_press(move |s: &mut State, _tx| {
                open_edit_skill_dialog(s, &edit_skill, &edit_body, &edit_host);
            }),
        );
    }

    // Reveal file
    if !skill.path.is_empty() {
        let reveal_path = skill.path.clone();
        action_btns.push(
            button_with(
                cx,
                "Reveal file",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("library/skills/detail/reveal/{}", skill.name)),
            )
            .on_press(move |s: &mut State, tx| {
                if let Err(err) = tx.reveal_path(Path::new(&reveal_path)) {
                    push_skill_notice(
                        s,
                        NoticeKind::Error,
                        format!("Could not reveal file: {err:?}"),
                        None,
                    );
                }
            }),
        );
    }

    // Open repo (for repo skills)
    if let Some(dir) = repo_path {
        action_btns.push(
            button_with(
                cx,
                "Open repo",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("library/skills/detail/open-repo/{}", skill.name)),
            )
            .on_press(move |s: &mut State, tx| {
                if let Err(err) = tx.open_path(Path::new(&dir)) {
                    push_skill_notice(
                        s,
                        NoticeKind::Error,
                        format!("Could not open repo folder: {err:?}"),
                        None,
                    );
                }
            }),
        );
    }

    // Remove (local skill or repo)
    if !compact_tile {
        let remove_target = match &skill.repo {
            Some(repo) => RemoveTarget::Repo(repo.clone()),
            None => RemoveTarget::Skill(skill.name.clone()),
        };
        let remove_label = match &skill.repo {
            Some(repo) => format!("Remove repo {repo}"),
            None => format!("Remove {}", skill.name),
        };
        let remove_tip = match &skill.repo {
            Some(repo) => format!("Remove repo {repo}"),
            None => "Remove skill".to_owned(),
        };
        let remove_host = host.clone();
        let remove_session = session.map(str::to_owned);
        action_btns.push(
            button_with(
                cx,
                ButtonContent::Icon(icons::trash_2(14.0, ghost_ink)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                    .key(format!("library/skills/detail/remove/{}", skill.name))
                    .disabled(st.removing)
                    .a11y_label(remove_label),
            )
            .help(remove_tip)
            .on_press(move |s: &mut State, _tx| {
                open_confirm_remove(
                    s,
                    remove_target.clone(),
                    remove_host.clone(),
                    remove_session.clone(),
                );
            }),
        );
    }

    let header_row = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .flex_wrap()
        .gap(8.0)
        .child(title_group)
        .child(row().items_center().flex_wrap().gap(6.0).children(action_btns));

    // ── Metadata 2-Column Definition List (`dl`) ──
    let meta_rows = view_metadata_dl(cx, skill, editable, body_opt.is_some(), st.toggling_always, body_text);

    // ── Full Detail Column ──
    let mut content_col = col()
        .key(format!("library/skills/detail/inner/{}", skill.name))
        .w_full()
        .max_w(DETAIL_MAX_W)
        .px(24.0)
        .py(16.0)
        .child(header_row);

    if !skill.description.is_empty() {
        content_col = content_col.child(
            el().w_full().mt(4.0).child(
                text(skill.description.clone())
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            ),
        );
    }

    content_col = content_col
        .child(meta_rows)
        .child(el().w_full().h(1.0).my(16.0).fill(t.border_subtle))
        .child(view_skill_body_inner(
            s,
            cx,
            &skill.name,
            Some(skill),
            st.raw_mode,
        ));

    let mut detail = col()
        .key(format!("library/skills/detail/{}", skill.name))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec::default())
        .child(content_col);

    if compact_tile {
        detail = detail.w_full();
    }

    detail
}

fn view_slash_pill(s: &State, cx: &mut Cx<State>, name: &str) -> El {
    let t = tok(cx);
    let slash_cmd = format!("/{name}");
    let tag = format!("slash:{name}");
    let copied = is_copied(s, &tag);

    let pill_icon = if copied {
        icons::check(12.0, t.status_success_fg)
    } else {
        icons::copy(12.0, t.fg_tertiary)
    };

    row()
        .key(format!("library/skills/slash-pill/{name}"))
        .role("button")
        .label(format!("Copy {slash_cmd}"))
        .help(if copied {
            "Copied!".to_owned()
        } else {
            format!("Copy {slash_cmd}")
        })
        .items_center()
        .gap(4.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_2)
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(
            text(slash_cmd.clone())
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(pill_icon)
        .on_press(move |s: &mut State, tx| {
            mark_copied(s, tag.clone(), slash_cmd.clone(), tx);
        })
}

fn view_metadata_dl(
    cx: &mut Cx<State>,
    skill: &SkillMeta,
    editable: bool,
    body_ready: bool,
    toggling: bool,
    body_text: String,
) -> El {
    let t = tok(cx);
    let dt_w = 88.0;

    let dl_row = |label: &'static str, value: El| -> El {
        row()
            .w_full()
            .min_w(0.0)
            .items_start()
            .gap(16.0)
            .child(
                el().w(dt_w).shrink_by(0.0).child(
                    text(label)
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
            )
            .child(el().grow(1.0).min_w(0.0).child(value))
    };

    let always_disabled = !editable || !body_ready || toggling;
    let always_skill = skill.clone();
    let always_switch = switch_with(
        cx,
        format!("library/skills/always/{}", skill.name),
        skill.always,
        SwitchProps::default()
            .size(SwitchSize::Sm)
            .disabled(always_disabled)
            .a11y_label("Inline into every system prompt"),
    )
    .on_press(move |s: &mut State, _tx| {
        if !always_disabled {
            toggle_always(s, always_skill.clone(), body_text.clone());
        }
    });

    let mut always_hint = if skill.always {
        "inlined into every system prompt".to_owned()
    } else {
        "listed; loaded on demand".to_owned()
    };
    if !editable {
        always_hint.push_str(if skill.repo.is_some() {
            " \u{00b7} change it upstream and sync"
        } else {
            " \u{00b7} edit SKILL.md directly"
        });
    }

    let always_val = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .child(always_switch)
        .child(
            text(always_hint)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    let source_val = match &skill.repo {
        Some(repo) => badge(cx, repo.clone(), BadgeVariant::Outline),
        None => text("local")
            .font(text_px(13.0, 18.0, weight::NORMAL))
            .color(t.fg_primary),
    };

    col()
        .key(format!("library/skills/meta-dl/{}", skill.name))
        .w_full()
        .mt(16.0)
        .gap(6.0)
        .child(dl_row(
            "name",
            text(skill.name.clone())
                .font(text_px(13.0, 18.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_primary)
                .selectable(true),
        ))
        .child(dl_row(
            "description",
            text(skill.description.clone())
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_primary)
                .wrap(),
        ))
        .child(dl_row("always", always_val))
        .child(dl_row("source", source_val))
        .child(dl_row(
            "path",
            text(skill.path.clone())
                .font(text_px(13.0, 18.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_secondary)
                .wrap_anywhere()
                .selectable(true),
        ))
}

// ---------------------------------------------------------------------------
// Skill Markdown / Raw Source Body
// ---------------------------------------------------------------------------

fn view_skill_body_inner(
    s: &State,
    cx: &mut Cx<State>,
    name: &str,
    meta: Option<&SkillMeta>,
    raw_mode: bool,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let st = &s.library.skills;

    if let Some(err) = st.body_errors.get(name) {
        let retry_name = name.to_owned();
        return col()
            .key(format!("library/skills/body/error/{name}"))
            .w_full()
            .gap(8.0)
            .child(
                text(err.clone())
                    .font(text_sm(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap(),
            )
            .child(
                button_with(
                    cx,
                    "Retry",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("library/skills/body/retry/{name}")),
                )
                .on_press(move |s: &mut State, _tx| fetch_skill_body(s, retry_name.clone())),
            );
    }

    let body = resolve_body(st, name);
    let is_loading = st.body_loading.contains(name)
        || (st.selected_name.as_deref() == Some(name) && st.content_loading);

    let Some(body) = body else {
        if is_loading {
            let kit = theme_kit::kit(cx);
            return row()
                .key(format!("library/skills/body/loading/{name}"))
                .w_full()
                .py(12.0)
                .gap(8.0)
                .items_center()
                .child(
                    Spinner::new()
                        .size(14.0)
                        .color(t.fg_tertiary)
                        .essential(true)
                        .build(&kit),
                )
                .child(
                    text("Loading skill body\u{2026}")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
        }
        return col().key(format!("library/skills/body/empty/{name}")).w_full();
    };

    let content_el = if raw_mode {
        let raw_src = build_raw_markdown(meta, &body.body);
        let h = str_hash(&raw_src);
        let len = raw_src.len();
        rune::memo(
            format!("library/skills/body/raw/{name}"),
            (h, len, dark),
            || {
                let kit = theme_kit::kit(cx);
                let syn_theme = SyntaxTheme::from_kit(&kit);
                let spans = BUILTIN_HIGHLIGHTER
                    .with(|hl| hl.shared_spans(Some("markdown"), &raw_src, &syn_theme, 0));
                let code_style = text_sm_mono(weight::NORMAL);
                let code_el = if spans.is_empty() {
                    text(raw_src.clone())
                        .font(code_style)
                        .color(t.fg_primary)
                        .wrap()
                        .selectable(true)
                } else {
                    rich_shared(raw_src.clone(), spans)
                        .font(code_style)
                        .color(t.fg_primary)
                        .wrap()
                        .selectable(true)
                };
                col()
                    .w_full()
                    .min_w(0.0)
                    .padding(14.0)
                    .radius(radius::MD)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(code_el)
            },
        )
    } else {
        let stripped = strip_frontmatter(&body.body);
        let h = str_hash(stripped);
        let len = stripped.len();
        let md_owned = stripped.to_owned();
        rune::memo(
            format!("library/skills/body/md/{name}"),
            (h, len, dark),
            || {
                let kit = theme_kit::kit(cx);
                col()
                    .w_full()
                    .min_w(0.0)
                    .child(Markdown::new(md_owned).selectable(true).build(&kit))
            },
        )
    };

    let mut out = col()
        .key(format!("library/skills/body/{name}"))
        .w_full()
        .min_w(0.0)
        .pb(24.0)
        .child(content_el);

    if !body.files.is_empty() {
        out = out.child(
            el().w_full().mt(16.0).child(
                text(format!("Files: {}", body.files.join(", ")))
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap()
                    .selectable(true),
            ),
        );
    }

    out
}

// ---------------------------------------------------------------------------
// Dialogs: New / Edit Skill, Skill Repos, Confirm Remove
// ---------------------------------------------------------------------------

fn view_new_skill_dialog(
    s: &State,
    cx: &mut Cx<State>,
    session: Option<String>,
    host: ViewHost,
) -> El {
    let t = tok(cx);
    let st = &s.library.skills;
    let scope = host_scope(&host);
    let dialog_key = format!("{KEY_DIALOG_NEW}{scope}");
    let open = st.add_skill_open && st.dialog_scope == scope;
    let edit_mode = st.edit_mode;
    let ready = !st.draft_name.trim().is_empty() && !st.draft_body.trim().is_empty();

    let name_fallback;
    let name_edit_ref = if st.draft_name_edit.text == st.draft_name {
        &st.draft_name_edit
    } else {
        name_fallback = TextEdit::new(&st.draft_name);
        &name_fallback
    };

    let desc_fallback;
    let desc_edit_ref = if st.draft_desc_edit.text == st.draft_description {
        &st.draft_desc_edit
    } else {
        desc_fallback = TextEdit::new(&st.draft_description);
        &desc_fallback
    };

    let body_fallback;
    let body_edit_ref = if st.draft_body_edit.text == st.draft_body {
        &st.draft_body_edit
    } else {
        body_fallback = TextEdit::new(&st.draft_body);
        &body_fallback
    };

    let submit_session_1 = session.clone();
    let submit_host_1 = host.clone();
    let name_input = input_with(
        cx,
        KEY_NEW_NAME,
        name_edit_ref,
        InputProps::default()
            .placeholder("lowercase, digits, . _ -")
            .disabled(edit_mode)
            .autofocus(!edit_mode)
            .a11y_label("Skill name"),
    )
    .on_edit(|s: &mut State| {
        let backing = s.library.skills.draft_name.clone();
        sync_edit_from_backing(&mut s.library.skills.draft_name_edit, &backing)
    })
    .on_input_change(|s: &mut State, _tx| {
        s.library.skills.draft_name = s.library.skills.draft_name_edit.text.clone();
    })
    .on_submit(move |s: &mut State, _tx| {
        submit_save_skill(s, submit_session_1.clone(), submit_host_1.clone());
    });

    let submit_session_2 = session.clone();
    let submit_host_2 = host.clone();
    let desc_input = input_with(
        cx,
        KEY_NEW_DESC,
        desc_edit_ref,
        InputProps::default()
            .placeholder("One line the model reads to decide when to load it")
            .a11y_label("Skill description"),
    )
    .on_edit(|s: &mut State| {
        let backing = s.library.skills.draft_description.clone();
        sync_edit_from_backing(&mut s.library.skills.draft_desc_edit, &backing)
    })
    .on_input_change(|s: &mut State, _tx| {
        s.library.skills.draft_description = s.library.skills.draft_desc_edit.text.clone();
    })
    .on_submit(move |s: &mut State, _tx| {
        submit_save_skill(s, submit_session_2.clone(), submit_host_2.clone());
    });

    let body_props = TextareaProps::default()
        .placeholder("Markdown instructions")
        .min_height(220.0)
        .max_height(340.0)
        .autofocus(edit_mode)
        .a11y_label("Skill body");

    let submit_session_3 = session.clone();
    let submit_host_3 = host.clone();
    let body_field = textarea_with(cx, KEY_NEW_BODY, body_edit_ref, body_props.clone().plain(true))
        .font(text_px(13.0, 20.0, weight::NORMAL).family(font::MONO))
        .on_edit(|s: &mut State| {
            let backing = s.library.skills.draft_body.clone();
            sync_edit_from_backing(&mut s.library.skills.draft_body_edit, &backing)
        })
        .on_input_change(|s: &mut State, _tx| {
            s.library.skills.draft_body = s.library.skills.draft_body_edit.text.clone();
        })
        .on_submit(move |s: &mut State, _tx| {
            submit_save_skill(s, submit_session_3.clone(), submit_host_3.clone());
        });
    let body_box = textarea_scroll_box(cx, KEY_NEW_BODY, body_field, &body_props);

    let always_row = row()
        .key("library/skills/new/always-row")
        .w_full()
        .items_center()
        .gap(8.0)
        .child(
            switch_with(
                cx,
                KEY_NEW_ALWAYS,
                st.draft_always,
                SwitchProps::default().a11y_label("Always inline into every system prompt"),
            )
            .on_press(|s: &mut State, _tx| {
                s.library.skills.draft_always = !s.library.skills.draft_always;
            }),
        )
        .child(
            text("Always: inline into every system prompt instead of listing it")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_primary)
                .wrap()
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State, _tx| {
                    s.library.skills.draft_always = !s.library.skills.draft_always;
                }),
        );

    let title_key = format!("{dialog_key}/title");
    let desc_key = format!("{dialog_key}/desc");

    let footer = dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Default)
                    .key("library/skills/new/cancel"),
            )
            .on_press(|s: &mut State, _tx| close_add_skill_dialog(s)),
            button_with(
                cx,
                if st.saving { "Saving\u{2026}" } else { "Save" },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Default)
                    .key("library/skills/new/save")
                    .disabled(!ready || st.saving)
                    .default_button(true),
            )
            .on_press(move |s: &mut State, _tx| {
                submit_save_skill(s, session.clone(), host.clone());
            }),
        ],
        DialogFooterProps::default(),
    );

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some(&title_key),
                if edit_mode { "Edit skill" } else { "New skill" },
            ),
            dialog_description(
                cx,
                Some(&desc_key),
                "Saved as a markdown file under skills/; the model sees it from its next call.",
            ),
        ]))
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label_for(cx, "Name", KEY_NEW_NAME))
                .child(name_input),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label_for(cx, "Description", KEY_NEW_DESC))
                .child(desc_input),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label_for(cx, "Body", KEY_NEW_BODY))
                .child(body_box),
        )
        .child(always_row)
        .child(footer);

    dialog_with(
        cx,
        dialog_key,
        open,
        content,
        DialogProps::default()
            .max_width(640.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|s, _tx| close_add_skill_dialog(s)),
    )
}

fn view_repos_dialog(
    s: &State,
    cx: &mut Cx<State>,
    session: Option<String>,
    host: ViewHost,
) -> El {
    let t = tok(cx);
    let st = &s.library.skills;
    let scope = host_scope(&host);
    let dialog_key = format!("{KEY_DIALOG_REPOS}{scope}");
    let open = st.add_repo_open && st.dialog_scope == scope;

    let url_fallback;
    let url_edit_ref = if st.draft_repo_url_edit.text == st.draft_repo_url {
        &st.draft_repo_url_edit
    } else {
        url_fallback = TextEdit::new(&st.draft_repo_url);
        &url_fallback
    };

    let url_ready = !st.draft_repo_url.trim().is_empty();

    let url_input = input_with(
        cx,
        KEY_REPO_URL,
        url_edit_ref,
        InputProps::default()
            .placeholder("Git URL of a skills repo")
            .autofocus(true)
            .a11y_label("Git URL of a skills repo"),
    )
    .grow(1.0)
    .min_w(0.0)
    .on_edit(|s: &mut State| {
        let backing = s.library.skills.draft_repo_url.clone();
        sync_edit_from_backing(&mut s.library.skills.draft_repo_url_edit, &backing)
    })
    .on_input_change(|s: &mut State, _tx| {
        s.library.skills.draft_repo_url = s.library.skills.draft_repo_url_edit.text.clone();
    })
    .on_submit(|s: &mut State, _tx| submit_add_repo(s));

    let add_form = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(url_input)
        .child(
            button_with(
                cx,
                if st.adding_repo {
                    "Adding\u{2026}"
                } else {
                    "Add repo"
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Default)
                    .key("library/skills/repos/add")
                    .disabled(!url_ready || st.adding_repo),
            )
            .on_press(|s: &mut State, _tx| submit_add_repo(s)),
        );

    // Derive sorted unique repos and counts (matching `Skills.tsx:393`).
    let mut repo_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for skill in &st.skills {
        if let Some(repo) = skill.repo.as_deref() {
            *repo_counts.entry(repo).or_insert(0) += 1;
        }
    }

    let ghost_ink = button_text_color(t, ButtonVariant::Ghost);
    let repos_body = if repo_counts.is_empty() {
        el().w_full().child(
            text("No repos yet.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        )
    } else {
        let mut items: Vec<El> = Vec::with_capacity(repo_counts.len());
        for (idx, (repo_name, count)) in repo_counts.into_iter().enumerate() {
            let repo_owned = repo_name.to_owned();
            let rm_host = host.clone();
            let rm_session = session.clone();
            let mut row_el = row()
                .key(format!("library/skills/repos/item/{repo_name}"))
                .w_full()
                .min_w(0.0)
                .py(8.0)
                .gap(12.0)
                .items_center()
                .child(
                    text(repo_name.to_owned())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(format!("{count} skills"))
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::trash_2(14.0, ghost_ink)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                            .key(format!("library/skills/repos/remove/{repo_name}"))
                            .disabled(st.removing)
                            .a11y_label(format!("Remove repo {repo_name}")),
                    )
                    .help(format!("Remove repo {repo_name}"))
                    .on_press(move |s: &mut State, _tx| {
                        open_confirm_remove(
                            s,
                            RemoveTarget::Repo(repo_owned.clone()),
                            rm_host.clone(),
                            rm_session.clone(),
                        );
                    }),
                );
            if idx > 0 {
                row_el = row_el.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
            }
            items.push(row_el);
        }
        col().w_full().children(items)
    };

    let outline_ink = button_text_color(t, ButtonVariant::Outline);
    let sync_icon = if st.syncing {
        let kit = theme_kit::kit(cx);
        Spinner::new()
            .size(14.0)
            .color(outline_ink)
            .essential(true)
            .build(&kit)
    } else {
        icons::refresh_cw(14.0, outline_ink)
    };

    let title_key = format!("{dialog_key}/title");
    let desc_key = format!("{dialog_key}/desc");

    let footer = dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: sync_icon,
                    text: "Sync repos".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Default)
                    .key("library/skills/repos/sync")
                    .has_svg(true)
                    .disabled(st.syncing),
            )
            .on_press(|s: &mut State, _tx| trigger_sync(s)),
        ],
        DialogFooterProps::default(),
    );

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some(&title_key), "Skill repos"),
            dialog_description(
                cx,
                Some(&desc_key),
                "Git repos cloned under skills/; every markdown file in them is a skill. Sync pulls them all.",
            ),
        ]))
        .child(add_form)
        .child(repos_body)
        .child(footer);

    dialog_with(
        cx,
        dialog_key,
        open,
        content,
        DialogProps::default()
            .max_width(560.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|s, _tx| close_add_repo_dialog(s)),
    )
}

fn view_confirm_remove_dialog(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let st = &s.library.skills;
    let scope = host_scope(host);
    let dialog_key = format!("{KEY_DIALOG_CONFIRM}{scope}");
    let open = st.confirm_remove.is_some() && st.dialog_scope == scope;

    let (title, message, action_label) = match &st.confirm_remove {
        Some(RemoveTarget::Repo(repo)) => (
            "Remove skill repo",
            format!("Remove the repo {repo} and every skill in it?"),
            "Remove repo",
        ),
        Some(RemoveTarget::Skill(name)) => (
            "Delete skill",
            format!("Delete the skill {name}?"),
            "Delete",
        ),
        None => ("Delete skill", String::new(), "Delete"),
    };

    let title_key = format!("{dialog_key}/title");
    let desc_key = format!("{dialog_key}/desc");

    let footer = dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Default)
                    .key("library/skills/confirm/cancel"),
            )
            .on_press(|s: &mut State, _tx| close_confirm_remove(s)),
            button_with(
                cx,
                if st.removing {
                    "Removing\u{2026}"
                } else {
                    action_label
                },
                ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Default)
                    .key("library/skills/confirm/ok")
                    .disabled(st.removing)
                    .default_button(true),
            )
            .on_press(|s: &mut State, _tx| execute_remove(s)),
        ],
        DialogFooterProps::default(),
    );

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some(&title_key), title),
            dialog_description(cx, Some(&desc_key), message),
        ]))
        .child(footer);

    dialog_with(
        cx,
        dialog_key,
        open,
        content,
        DialogProps::default()
            .max_width(420.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|s, _tx| close_confirm_remove(s)),
    )
}
