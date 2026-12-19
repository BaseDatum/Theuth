//! Session banners stack — ports all 10 banners above the transcript:
//! - `PrivateStrip` (`LiveSession.tsx`)
//! - `OrphansBanner` (`OrphansBanner.tsx`) + Orphans detail sheet
//! - `ResumeBanner` (`ResumeBanner.tsx`)
//! - `SharedBanner` (`chatshare/SharedBanner.tsx`)
//! - `PauseAllBanner` (`PauseAllBanner.tsx`)
//! - `OwnerOfflineCard` (`OwnerOfflineCard.tsx`)
//! - `CommunicationNotice` (`CommunicationNotice.tsx`)
//! - `FallbackNotice` (`FallbackNotice.tsx`)
//! - `AgentTileBanner` (`AgentTileBanner.tsx`)
//! - `UnreachableCard` (`LiveSession.tsx`)
//!
//! Lane: `session-header`. Frozen seam: [`view_stack`].

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::composer_meta::money::ago;
use crate::icons;
use crate::session::{OpenSheet, SessionSlice};
use crate::theme::{Tok, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, SheetProps, SheetSide, button_with, sheet_description,
    sheet_header, sheet_title, sheet_with,
};
use crate::wire::methods::{ChatShareRevoke, PauseAllSet, ResumeTurn, SessionOrphans, SessionTake};
use crate::wire::types::{Retention, SessionOrphan};

// ---------------------------------------------------------------------------
// Local cache for banner RPC state & dismissible flags
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct BannerCache {
    orphans: BTreeMap<String, Vec<SessionOrphan>>,
    orphans_loading: BTreeSet<String>,
    orphans_fetched: BTreeSet<String>,
    orphans_dismissed: BTreeSet<String>,
    resume_dismissed: BTreeSet<String>,
    resume_busy: BTreeSet<String>,
    resume_error: BTreeMap<String, String>,
    take_busy: BTreeSet<String>,
    take_error: BTreeMap<String, String>,
    pause_busy: bool,
    comm_notice_dismissed: bool,
    fallback_dismissed: BTreeSet<String>,
    agent_tile_stopped: BTreeSet<String>,
    share_revoke_busy: BTreeSet<String>,
    active_share_ids: BTreeMap<String, Vec<String>>,
}

fn cache() -> &'static Mutex<BannerCache> {
    static CACHE: OnceLock<Mutex<BannerCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BannerCache::default()))
}

fn with_cache<R>(f: impl FnOnce(&mut BannerCache) -> R) -> R {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

fn bump_ui(s: &mut State, tag: &str) {
    // Flip a hidden key to trigger repaint after background RPC mutation.
    s.ui.toggle(format!("session-banners/rev/{tag}"));
}

fn orphans_sheet_key(session_id: &str) -> String {
    format!("session-banners/orphans-sheet/{session_id}")
}

// ---------------------------------------------------------------------------
// Pure helpers (1:1 port of OrphansBanner / ResumeBanner / FallbackNotice)
// ---------------------------------------------------------------------------

/// Total orphaned message rows across all superseded stretches (`orphanCount` in `OrphansBanner.tsx`).
pub fn orphan_count(orphans: &[SessionOrphan]) -> u64 {
    orphans
        .iter()
        .map(|o| {
            if o.to_seq >= o.from_seq {
                o.to_seq - o.from_seq + 1
            } else {
                1
            }
        })
        .sum()
}

/// Banner copy for superseded stretches (`orphansText` in `OrphansBanner.tsx`).
pub fn orphans_text(stretch_count: usize, row_count: u64) -> String {
    let stretch_word = if stretch_count == 1 {
        "stretch"
    } else {
        "stretches"
    };
    if row_count > 0 {
        let row_word = if row_count == 1 { "row" } else { "rows" };
        format!(
            "{row_count} unsynced {row_word} in {stretch_count} superseded {stretch_word} on this machine."
        )
    } else {
        format!("{stretch_count} superseded {stretch_word} on this machine.")
    }
}

/// Human-readable countdown for pause/deadline banners (`untilText` in `PauseAllBanner.tsx`).
pub fn until_text(secs: Option<u64>) -> String {
    match secs {
        Some(s) if s >= 3600 => format!("for {}h {}m", s / 3600, (s % 3600) / 60),
        Some(s) if s >= 60 => format!("for {}m", s / 60),
        Some(s) if s > 0 => format!("for {s}s"),
        _ => String::from("until resumed"),
    }
}

/// Copy describing a moved session (`movedText` in `ResumeBanner.tsx`).
pub fn moved_text(from: Option<&str>, to: Option<&str>) -> String {
    match (from, to) {
        (Some(f), Some(t)) if !f.is_empty() && !t.is_empty() => format!("Moved from {f} to {t}."),
        (Some(f), _) if !f.is_empty() => format!("Moved from {f}."),
        _ => String::from("Session moved to this machine."),
    }
}

/// Copy for the resume banner (`resumeText` in `ResumeBanner.tsx`).
pub fn resume_text(from_host: Option<&str>, running_after_move: bool) -> String {
    match (from_host, running_after_move) {
        (Some(host), true) if !host.is_empty() => {
            format!("Interrupted turn moved from {host}. Resume to continue from where it stopped.")
        }
        (Some(host), false) if !host.is_empty() => {
            format!("An earlier turn from {host} did not finish. Resume to continue it.")
        }
        _ => String::from("The last turn was interrupted before finishing. Resume to continue."),
    }
}

/// Whether `ResumeBanner` should offer the `Resume` action button (`offersResume`).
pub fn offers_resume(slice: &SessionSlice) -> bool {
    slice.resume_available && !slice.running && !slice.read_only
}

/// Parsed model-fallback notice from a session status line (`FallbackNotice.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackInfo {
    pub from_model: Option<String>,
    pub to_model: String,
    pub reason: String,
}

/// Parses a fallback status text if it describes a provider/model fallback.
pub fn parse_fallback_notice(status_text: Option<&str>) -> Option<FallbackInfo> {
    let raw = status_text?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if !lower.contains("fallback") && !lower.contains("fell back") {
        return None;
    }
    if let Some((lhs, rhs)) = raw.split_once("→").or_else(|| raw.split_once("->")) {
        let from_part = lhs
            .trim()
            .trim_start_matches("Fallback:")
            .trim_start_matches("fallback:")
            .trim();
        let (to_part, reason) = match rhs.split_once('(') {
            Some((m, rest)) => (m.trim(), rest.trim_end_matches(')').trim().to_owned()),
            None => (rhs.trim(), String::from("Primary model unavailable")),
        };
        if !to_part.is_empty() {
            return Some(FallbackInfo {
                from_model: (!from_part.is_empty()).then(|| from_part.to_owned()),
                to_model: to_part.to_owned(),
                reason,
            });
        }
    }
    Some(FallbackInfo {
        from_model: None,
        to_model: String::from("fallback model"),
        reason: raw.to_owned(),
    })
}

/// Fetch `session_orphans` for a session (idempotent when already fetched unless `force`).
pub fn fetch_orphans(s: &mut State, session_id: &str, force: bool) {
    let should_run = with_cache(|c| {
        if c.orphans_loading.contains(session_id) {
            return false;
        }
        if !force && c.orphans_fetched.contains(session_id) {
            return false;
        }
        c.orphans_loading.insert(session_id.to_owned());
        true
    });
    if !should_run {
        return;
    }
    let sid = session_id.to_owned();
    let sid_cb = sid.clone();
    s.rpc
        .call::<SessionOrphans>((sid,), move |s, res, _tx| {
            with_cache(|c| {
                c.orphans_loading.remove(&sid_cb);
                c.orphans_fetched.insert(sid_cb.clone());
                if let Ok(list) = res {
                    c.orphans.insert(sid_cb.clone(), list);
                }
            });
            bump_ui(s, "orphans");
        });
}

/// Seed orphans for tests/scenes.
pub fn seed_orphans(session_id: &str, orphans: Vec<SessionOrphan>) {
    with_cache(|c| {
        c.orphans.insert(session_id.to_owned(), orphans);
        c.orphans_fetched.insert(session_id.to_owned());
    });
}

/// Seed active share IDs so `Stop sharing` can revoke them.
pub fn seed_share_ids(session_id: &str, ids: Vec<String>) {
    with_cache(|c| {
        c.active_share_ids.insert(session_id.to_owned(), ids);
    });
}

// ---------------------------------------------------------------------------
// Frozen seam: full banner stack
// ---------------------------------------------------------------------------

/// Renders all applicable banners stacked above the transcript in exact React priority order:
/// 1. `PauseAllBanner` (global pause)
/// 2. `PrivateStrip` (private retention or private locked)
/// 3. `SharedBanner` (live chat share)
/// 4. `AgentTileBanner` (active layout/tile session)
/// 5. `CommunicationNotice` (agent messaging notice)
/// 6. `FallbackNotice` (model fallback)
/// 7. `OrphansBanner` (superseded local stretches + Orphans detail sheet)
/// 8. `ResumeBanner` (interrupted turn ready to resume)
/// 9. `OwnerOfflineCard` (owning host offline)
/// 10. `UnreachableCard` (session unreachable)
pub fn view_stack(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let slice = s.session.slices.get(session_id);
    let summary = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|item| item.id == session_id);

    let mut stack = col().key(format!("session-banners/{session_id}")).w_full().min_w(0.0);

    // 1. Global PauseAllBanner
    if s.status.pause_all {
        stack = stack.child(view_pause_all_banner(s, cx, session_id));
    }

    // 2. PrivateStrip (retention == Private or slice.private_locked)
    let is_private = summary
        .map(|sm| sm.retention == Retention::Private)
        .unwrap_or(false);
    let private_locked = slice.map(|sl| sl.private_locked).unwrap_or(false);
    if is_private || private_locked {
        stack = stack.child(view_private_strip(s, cx, session_id, private_locked));
    }

    // 3. SharedBanner (slice.shared_guests > 0 or active share ids)
    let shared_guests = slice.map(|sl| sl.shared_guests).unwrap_or(0);
    let has_share_ids = with_cache(|c| {
        c.active_share_ids
            .get(session_id)
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    });
    if shared_guests > 0 || has_share_ids {
        stack = stack.child(view_shared_banner(s, cx, session_id, shared_guests));
    }

    // 4. AgentTileBanner (when workspace has tiles hosted by this session and not stopped)
    let hosted_tiles = s
        .panes
        .tiles
        .values()
        .filter(|tr| tr.host_session == session_id)
        .count();
    let tile_stopped = with_cache(|c| c.agent_tile_stopped.contains(session_id));
    if hosted_tiles > 0 && !tile_stopped {
        stack = stack.child(view_agent_tile_banner(s, cx, session_id, hosted_tiles));
    }

    // 5. CommunicationNotice (shown when global communication is active on a multi-agent chat or explicitly enabled in ui)
    let comm_dismissed = with_cache(|c| c.comm_notice_dismissed);
    let comm_notice_active = !comm_dismissed
        && (s.ui.is_open(&format!("session-banners/comm-notice/{session_id}"))
            || s.new_chat
                .communication
                .as_ref()
                .map(|cm| cm.effective && cm.session.as_deref() == Some(session_id))
                .unwrap_or(false));
    if comm_notice_active {
        stack = stack.child(view_communication_notice(s, cx, session_id));
    }

    // 6. FallbackNotice (parsed from slice.status_text)
    if let Some(sl) = slice {
        let fb_dismissed = with_cache(|c| c.fallback_dismissed.contains(session_id));
        if !fb_dismissed {
            if let Some(info) = parse_fallback_notice(sl.status_text.as_deref()) {
                stack = stack.child(view_fallback_notice(cx, session_id, &info));
            }
        }
    }

    // 7. OrphansBanner + sheet
    let orphans_count = slice.map(|sl| sl.orphans_count).unwrap_or(0);
    let cached_orphans = with_cache(|c| c.orphans.get(session_id).cloned().unwrap_or_default());
    let orphans_dismissed = with_cache(|c| c.orphans_dismissed.contains(session_id));
    if !orphans_dismissed && (orphans_count > 0 || !cached_orphans.is_empty()) {
        stack = stack.child(view_orphans_banner(
            s,
            cx,
            session_id,
            orphans_count,
            &cached_orphans,
        ));
    }
    stack = stack.child(view_orphans_sheet(
        s,
        cx,
        session_id,
        orphans_count,
        &cached_orphans,
    ));

    // 8. ResumeBanner
    if let Some(sl) = slice {
        let resume_dismissed = with_cache(|c| c.resume_dismissed.contains(session_id));
        if offers_resume(sl) && !resume_dismissed {
            let from_host = sl.owner_offline.as_deref();
            stack = stack.child(view_resume_banner(cx, session_id, from_host));
        }
    }

    // 9. OwnerOfflineCard
    if let Some(sl) = slice {
        if let Some(owner) = sl.owner_offline.as_deref().filter(|o| !o.is_empty()) {
            stack = stack.child(view_owner_offline_card(cx, session_id, owner));
        }
    }

    // 10. UnreachableCard
    if let Some(sl) = slice {
        if sl.unreachable {
            stack = stack.child(view_unreachable_card(cx, session_id));
        }
    }

    stack
}

// ---------------------------------------------------------------------------
// Individual banners
// ---------------------------------------------------------------------------

/// 1. `PauseAllBanner` — `status_warning_*` strip with `Resume all` button (`PauseAllSet(false)`).
pub fn view_pause_all_banner(_s: &State, cx: &Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let busy = with_cache(|c| c.pause_busy);

    let resume_btn = button_with(
        cx,
        if busy { "Resuming…" } else { "Resume all" },
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/pause-all-resume"))
            .disabled(busy),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        with_cache(|c| c.pause_busy = true);
        s.status.pause_all = false;
        s.rpc
            .call::<PauseAllSet>((false,), move |s, res, _tx| {
                with_cache(|c| c.pause_busy = false);
                if let Ok(p) = res {
                    s.status.pause_all = p.paused;
                }
                bump_ui(s, "pause-all");
            });
    });

    banner_strip(
        format!("session-banners/{session_id}/pause-all"),
        t.status_warning_bg,
        t.status_warning_border,
        t.status_warning_fg,
        icons::pause(14.0, t.status_warning_fg),
        format!(
            "All agents are paused ({}) — new turns wait in the queue.",
            until_text(None)
        ),
        vec![resume_btn],
        None,
    )
}

/// 2. `PrivateStrip` — muted strip for private retention or locked private session.
pub fn view_private_strip(
    _s: &State,
    cx: &Cx<State>,
    session_id: &str,
    locked: bool,
) -> El {
    let t = tok(cx);
    let sid = session_id.to_owned();

    if locked {
        let unlock_btn = button_with(
            cx,
            "Unlock private",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("session-banners/{session_id}/private-unlock")),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if let Some(sl) = s.session.slices.get_mut(&sid) {
                sl.private_locked = false;
            }
            crate::session::ensure_loaded(s, &sid);
        });

        return banner_strip(
            format!("session-banners/{session_id}/private-locked"),
            t.status_warning_bg,
            t.status_warning_border,
            t.status_warning_fg,
            icons::lock(14.0, t.status_warning_fg),
            "Private session locked — unlock to resume reading and writing.".to_owned(),
            vec![unlock_btn],
            None,
        );
    }

    row()
        .key(format!("session-banners/{session_id}/private"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(16.0)
        .py(6.0)
        .fill(t.muted.alpha(0.4))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border.alpha(0.5))
        .child(icons::hat_glasses(14.0, t.muted_foreground))
        .child(
            text("Private — stays in this window; deleted when it closes")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
}

/// 3. `SharedBanner` — amber (`share_amber`) strip with guest count, `Links`, and `Stop sharing`.
pub fn view_shared_banner(
    _s: &State,
    cx: &Cx<State>,
    session_id: &str,
    guests: usize,
) -> El {
    let t = tok(cx);
    let busy = with_cache(|c| c.share_revoke_busy.contains(session_id));

    let label = if guests == 1 {
        String::from("Shared chat · 1 guest connected")
    } else if guests > 1 {
        format!("Shared chat · {guests} guests connected")
    } else {
        String::from("Shared chat · link active")
    };

    let sid_links = session_id.to_owned();
    let links_btn = button_with(
        cx,
        "Links",
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/share-links")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.session.open_sheet = Some((sid_links.clone(), OpenSheet::ShareChat));
    });

    let sid_stop = session_id.to_owned();
    let stop_btn = button_with(
        cx,
        if busy { "Stopping…" } else { "Stop sharing" },
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/share-stop"))
            .disabled(busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        let ids = with_cache(|c| {
            c.share_revoke_busy.insert(sid_stop.clone());
            c.active_share_ids.remove(&sid_stop).unwrap_or_default()
        });
        if let Some(sl) = s.session.slices.get_mut(&sid_stop) {
            sl.shared_guests = 0;
        }
        if ids.is_empty() {
            with_cache(|c| {
                c.share_revoke_busy.remove(&sid_stop);
            });
            s.session.open_sheet = Some((sid_stop.clone(), OpenSheet::ShareChat));
            return;
        }
        for share_id in ids {
            let sid_cb = sid_stop.clone();
            s.rpc
                .call::<ChatShareRevoke>((share_id,), move |s, _res, _tx| {
                    with_cache(|c| {
                        c.share_revoke_busy.remove(&sid_cb);
                    });
                    bump_ui(s, "share-revoke");
                });
        }
    });

    banner_strip(
        format!("session-banners/{session_id}/shared"),
        t.share_amber.alpha(0.10),
        t.share_amber.alpha(0.28),
        t.share_amber,
        icons::link_2(14.0, t.share_amber),
        label,
        vec![links_btn, stop_btn],
        None,
    )
}

/// 4. `AgentTileBanner` — `status_info_*` strip when agent tiles are open for this chat.
pub fn view_agent_tile_banner(
    _s: &State,
    cx: &Cx<State>,
    session_id: &str,
    tile_count: usize,
) -> El {
    let t = tok(cx);
    let sid = session_id.to_owned();
    let word = if tile_count == 1 { "tile" } else { "tiles" };

    let stop_btn = button_with(
        cx,
        "Stop",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/agent-tile-stop")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            c.agent_tile_stopped.insert(sid.clone());
        });
        bump_ui(s, "agent-tile");
    });

    banner_strip(
        format!("session-banners/{session_id}/agent-tile"),
        t.status_info_bg,
        t.status_info_border,
        t.status_info_fg,
        icons::layers(14.0, t.status_info_fg),
        format!("Agent opened {tile_count} workspace {word} for this session."),
        vec![stop_btn],
        None,
    )
}

/// 5. `CommunicationNotice` — `status_info_*` strip with `Messaging…` and `Don't show again`.
pub fn view_communication_notice(_s: &State, cx: &Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let sid_open = session_id.to_owned();
    let sid_dismiss = session_id.to_owned();

    let open_btn = button_with(
        cx,
        "Messaging…",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/comm-open")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.session.open_sheet = Some((sid_open.clone(), OpenSheet::Messaging));
    });

    let dismiss_btn = button_with(
        cx,
        "Don't show again",
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/comm-dismiss")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| c.comm_notice_dismissed = true);
        s.ui.close(&format!("session-banners/comm-notice/{sid_dismiss}"));
    });

    banner_strip(
        format!("session-banners/{session_id}/comm"),
        t.status_info_bg,
        t.status_info_border,
        t.status_info_fg,
        icons::network(14.0, t.status_info_fg),
        "Agent messaging is on — this chat can exchange messages with peers in its scope."
            .to_owned(),
        vec![open_btn, dismiss_btn],
        None,
    )
}

/// 6. `FallbackNotice` — `status_warning_*` strip when a turn fell back to another model.
pub fn view_fallback_notice(cx: &Cx<State>, session_id: &str, info: &FallbackInfo) -> El {
    let t = tok(cx);
    let sid = session_id.to_owned();

    let copy = match &info.from_model {
        Some(from) => format!(
            "Fallback: {from} → {} ({})",
            info.to_model, info.reason
        ),
        None => format!("Fallback: {} — {}", info.to_model, info.reason),
    };

    banner_strip(
        format!("session-banners/{session_id}/fallback"),
        t.status_warning_bg,
        t.status_warning_border,
        t.status_warning_fg,
        icons::triangle_alert(14.0, t.status_warning_fg),
        copy,
        Vec::new(),
        Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
            with_cache(|c| {
                c.fallback_dismissed.insert(sid.clone());
            });
            bump_ui(s, "fallback");
        })),
    )
}

/// 7. `OrphansBanner` — `status_warning_*` strip with `Inspect orphans` button & dismiss `X`.
pub fn view_orphans_banner(
    _s: &State,
    cx: &Cx<State>,
    session_id: &str,
    orphans_count: usize,
    orphans: &[SessionOrphan],
) -> El {
    let t = tok(cx);
    let stretch_count = if !orphans.is_empty() {
        orphans.len()
    } else {
        orphans_count
    };
    let rows = orphan_count(orphans);
    let copy = orphans_text(stretch_count, rows);

    let sid_inspect = session_id.to_owned();
    let inspect_btn = button_with(
        cx,
        "Inspect orphans",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/orphans-inspect")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        fetch_orphans(s, &sid_inspect, true);
        s.ui.open(orphans_sheet_key(&sid_inspect));
    });

    let sid_dismiss = session_id.to_owned();
    banner_strip(
        format!("session-banners/{session_id}/orphans"),
        t.status_warning_bg,
        t.status_warning_border,
        t.status_warning_fg,
        icons::triangle_alert(14.0, t.status_warning_fg),
        copy,
        vec![inspect_btn],
        Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
            with_cache(|c| {
                c.orphans_dismissed.insert(sid_dismiss.clone());
            });
            bump_ui(s, "orphans-dismiss");
        })),
    )
}

fn view_orphans_sheet(
    s: &State,
    cx: &Cx<State>,
    session_id: &str,
    orphans_count: usize,
    orphans: &[SessionOrphan],
) -> El {
    let key = orphans_sheet_key(session_id);
    let open = s.ui.is_open(&key);
    let t = tok(cx);
    let loading = with_cache(|c| c.orphans_loading.contains(session_id));

    let mut body = col()
        .key(format!("{key}/body"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .px(16.0)
        .pb(16.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if loading && orphans.is_empty() {
        body = body.child(
            text("Loading orphaned stretches…")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    } else if orphans.is_empty() && orphans_count > 0 {
        body = body.child(
            text(format!(
                "{orphans_count} superseded local stretch(es) detected. Click Refresh to load row ranges from the engine."
            ))
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground)
            .w_full()
            .wrap(),
        );
    } else if orphans.is_empty() {
        body = body.child(
            text("No orphaned stretches recorded on this machine.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    } else {
        for (idx, item) in orphans.iter().enumerate() {
            let count = if item.to_seq >= item.from_seq {
                item.to_seq - item.from_seq + 1
            } else {
                1
            };
            body = body.child(
                col()
                    .key(format!("{key}/row/{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .px(12.0)
                    .py(10.0)
                    .gap(4.0)
                    .radius(t.radius_md)
                    .fill(t.card)
                    .border(1.0, t.border)
                    .child(
                        row()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(8.0)
                            .child(
                                text(format!("Epoch {}", item.epoch))
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.foreground),
                            )
                            .child(
                                text(format!("seq {}..={} ({count})", item.from_seq, item.to_seq))
                                    .font(text_xs_mono(weight::NORMAL))
                                    .color(t.muted_foreground),
                            ),
                    )
                    .child(
                        text(format!("Written {}", item.at))
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.muted_foreground)
                            .w_full()
                            .truncate(),
                    ),
            );
        }
    }

    let sid_refresh = session_id.to_owned();
    let header_bar = row()
        .w_full()
        .items_center()
        .justify_between()
        .pr(28.0)
        .child(sheet_title(cx, None, "Orphaned stretches"))
        .child(
            button_with(
                cx,
                icons::refresh_cw(14.0, t.muted_foreground),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{key}/refresh"))
                    .a11y_label("Refresh orphans"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                fetch_orphans(s, &sid_refresh, true);
            }),
        );

    let content = col()
        .key(format!("{key}/wrap"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(sheet_header(vec![
            header_bar,
            sheet_description(
                cx,
                None,
                "Rows written locally before another engine took ownership of this session.",
            ),
        ]))
        .child(body);

    sheet_with(
        cx,
        key,
        open,
        content,
        SheetProps::default()
            .side(SheetSide::Right)
            .width(420.0)
            .gap(0.0)
            .a11y_label("Orphaned stretches"),
    )
}

/// 8. `ResumeBanner` — `status_warning_*` strip with `Resume` (`ResumeTurn`) & dismiss `X`.
pub fn view_resume_banner(
    cx: &Cx<State>,
    session_id: &str,
    from_host: Option<&str>,
) -> El {
    let t = tok(cx);
    let (busy, err) = with_cache(|c| {
        (
            c.resume_busy.contains(session_id),
            c.resume_error.get(session_id).cloned(),
        )
    });

    let sid_resume = session_id.to_owned();
    let resume_btn = button_with(
        cx,
        if busy { "Resuming…" } else { "Resume" },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/resume-btn"))
            .disabled(busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            c.resume_busy.insert(sid_resume.clone());
            c.resume_error.remove(&sid_resume);
        });
        let sid_cb = sid_resume.clone();
        s.rpc
            .call::<ResumeTurn>((sid_resume.clone(),), move |s, res, _tx| {
                with_cache(|c| {
                    c.resume_busy.remove(&sid_cb);
                    match &res {
                        Ok(_) => {
                            c.resume_error.remove(&sid_cb);
                        }
                        Err(e) => {
                            c.resume_error.insert(sid_cb.clone(), e.message.clone());
                        }
                    }
                });
                if let Ok(resumed) = res {
                    if let Some(sl) = s.session.slices.get_mut(&sid_cb) {
                        sl.resume_available = false;
                        if resumed {
                            sl.running = true;
                        }
                    }
                }
                bump_ui(s, "resume");
            });
    });

    let copy = match err {
        Some(e) => format!("{} ({e})", resume_text(from_host, false)),
        None => resume_text(from_host, false),
    };

    let sid_dismiss = session_id.to_owned();
    banner_strip(
        format!("session-banners/{session_id}/resume"),
        t.status_warning_bg,
        t.status_warning_border,
        t.status_warning_fg,
        icons::rotate_ccw(14.0, t.status_warning_fg),
        copy,
        vec![resume_btn],
        Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
            with_cache(|c| {
                c.resume_dismissed.insert(sid_dismiss.clone());
            });
            bump_ui(s, "resume-dismiss");
        })),
    )
}

/// 9. `OwnerOfflineCard` — `status_warning_*` card with `Take over` (`SessionTake`).
pub fn view_owner_offline_card(cx: &Cx<State>, session_id: &str, owner: &str) -> El {
    let t = tok(cx);
    let (busy, err) = with_cache(|c| {
        (
            c.take_busy.contains(session_id),
            c.take_error.get(session_id).cloned(),
        )
    });

    let sid = session_id.to_owned();
    let take_btn = button_with(
        cx,
        if busy { "Taking over…" } else { "Take over" },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/owner-offline-take"))
            .disabled(busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            c.take_busy.insert(sid.clone());
            c.take_error.remove(&sid);
        });
        let sid_cb = sid.clone();
        s.rpc
            .call::<SessionTake>((sid.clone(), String::from("user")), move |s, res, _tx| {
                with_cache(|c| {
                    c.take_busy.remove(&sid_cb);
                    if let Err(e) = &res {
                        c.take_error.insert(sid_cb.clone(), e.message.clone());
                    }
                });
                if res.is_ok() {
                    if let Some(sl) = s.session.slices.get_mut(&sid_cb) {
                        sl.owner_offline = None;
                        sl.unreachable = false;
                    }
                }
                bump_ui(s, "take-over");
            });
    });

    let mut body = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(format!("Owned by {owner} (offline)"))
                .font(text_xs(weight::MEDIUM))
                .color(t.status_warning_fg)
                .w_full()
                .wrap(),
        )
        .child(
            text("This chat's host engine is offline. Take over here to continue working locally.")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.status_warning_fg.alpha(0.85))
                .w_full()
                .wrap(),
        );

    if let Some(e) = err {
        body = body.child(
            text(e)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    row()
        .key(format!("session-banners/{session_id}/owner-offline"))
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(8.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(12.0)
                .px(14.0)
                .py(10.0)
                .radius(t.radius_lg)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::wifi_off(16.0, t.status_warning_fg))
                .child(body)
                .child(take_btn),
        )
}

/// 10. `UnreachableCard` — `status_danger_*` card with `Try again` and `Take over`.
pub fn view_unreachable_card(cx: &Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let busy = with_cache(|c| c.take_busy.contains(session_id));

    let sid_retry = session_id.to_owned();
    let retry_btn = button_with(
        cx,
        "Try again",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/unreachable-retry")),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        if let Some(sl) = s.session.slices.get_mut(&sid_retry) {
            sl.loaded = false;
            sl.unreachable = false;
        }
        crate::session::ensure_loaded(s, &sid_retry);
    });

    let sid_take = session_id.to_owned();
    let take_btn = button_with(
        cx,
        if busy { "Taking over…" } else { "Take over" },
        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
            .key(format!("session-banners/{session_id}/unreachable-take"))
            .disabled(busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            c.take_busy.insert(sid_take.clone());
        });
        let sid_cb = sid_take.clone();
        s.rpc
            .call::<SessionTake>((sid_take.clone(), String::from("user")), move |s, res, _tx| {
                with_cache(|c| {
                    c.take_busy.remove(&sid_cb);
                });
                if res.is_ok() {
                    if let Some(sl) = s.session.slices.get_mut(&sid_cb) {
                        sl.unreachable = false;
                        sl.owner_offline = None;
                    }
                }
                bump_ui(s, "unreachable-take");
            });
    });

    row()
        .key(format!("session-banners/{session_id}/unreachable"))
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(8.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(12.0)
                .px(14.0)
                .py(10.0)
                .radius(t.radius_lg)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::unplug(16.0, t.status_danger_fg))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("Session unreachable")
                                .font(text_sm(weight::MEDIUM))
                                .color(t.status_danger_fg),
                        )
                        .child(
                            text("Could not reach the engine hosting this session. Retry or take ownership locally.")
                                .font(text_xs(weight::NORMAL))
                                .color(t.status_danger_fg.alpha(0.85))
                                .w_full()
                                .wrap(),
                        ),
                )
                .child(row().items_center().gap(6.0).child(retry_btn).child(take_btn)),
        )
}

// ---------------------------------------------------------------------------
// Shared strip layout helper
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn banner_strip(
    key: String,
    bg: rune::Color,
    border: rune::Color,
    fg: rune::Color,
    icon: El,
    copy: String,
    actions: Vec<El>,
    on_dismiss: Option<Box<dyn Fn(&mut State, &mut Tx)>>,
) -> El {
    let mut r = row()
        .key(key.clone())
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(16.0)
        .py(8.0)
        .fill(bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], border)
        .child(icon)
        .child(
            text(copy)
                .font(text_xs(weight::NORMAL))
                .color(fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        );

    if !actions.is_empty() {
        let mut act_row = row().items_center().gap(6.0);
        for a in actions {
            act_row = act_row.child(a);
        }
        r = r.child(act_row);
    }

    if let Some(dismiss_cb) = on_dismiss {
        r = r.child(
            el()
                .key(format!("{key}/dismiss"))
                .role("button")
                .label("Dismiss")
                .size(22.0, 22.0)
                .center()
                .radius(4.0)
                .hover(fg.alpha(0.12))
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| dismiss_cb(s, tx))
                .child(icons::x(12.0, fg)),
        );
    }

    r
}

/// Format an ISO/ms relative timestamp helper re-exported for sibling modules.
pub(crate) fn format_ago_ms(now_ms: u64, ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::from("just now");
    }
    ago(now_ms, ts_ms as u64)
}

#[allow(dead_code)]
fn _tok_check(_: &Tok) {}
