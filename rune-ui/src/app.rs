//! Application state, routing, event fan-out, window chrome, and `AppSpec` wiring.
//!
//! Ported from `crates/desktop/ui/src/App.tsx`, `main.tsx`, `routes/__root.tsx`,
//! `routes/-MainShell.tsx`, `routes/new.tsx`, and `crates/desktop/tauri*.conf.json`.
//!
//! Scope note (surface 1): the desktop sidebar (expanded and collapsed icon rail) is out of scope;
//! `Route::NewChat` renders full-window inside the same `SidebarInset` chrome the Tauri app draws
//! with the sidebar closed (window background, 52 pt overlay titlebar band, traffic-light inset,
//! and background drag region). `Route::Session(id)` renders a themed placeholder.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune::{
    App, AppSpec, ColorScheme, Cx, El, SystemMaterial, Titlebar, Tx, Waker, WindowBackdrop,
    WindowOptions, col, el, row, spacer, text,
};

use crate::theme::{self, text_lg, text_sm, text_sm_mono, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button, configure_cx, overlay_hosts};

/// Main window identifier matching `crates/desktop/tauri.conf.json`.
pub const APP_ID: &str = "io.theuth.mac";
/// Main window title matching `crates/desktop/tauri.conf.json`.
pub const WINDOW_TITLE: &str = "theuth";
/// Initial window size (logical points) matching `crates/desktop/tauri.conf.json`.
pub const WINDOW_SIZE: (f32, f32) = (1200.0, 800.0);
/// Minimum window size (logical points) matching `crates/desktop/tauri.conf.json`.
pub const WINDOW_MIN_SIZE: (f32, f32) = (720.0, 480.0);
/// Top bar height (`h-[52px]` in `Header.tsx`), matching Tauri macOS `titleBarStyle: "Overlay"`.
pub const TITLEBAR_HEIGHT: f32 = 52.0;
/// macOS traffic-light clearance (`pl-20` = `5rem` = `80px` in `lib/sidebar-corner.ts`) when no
/// sidebar covers the top-left corner.
pub const MAC_TRAFFIC_LIGHT_INSET: f32 = 80.0;

/// Single owned application state (`CONTRACT.md` seam).
pub struct State {
    pub rpc: crate::rpc::Rpc,
    pub conn: crate::rpc::ConnState,
    pub route: Route,
    pub sidebar: crate::sidebar::SidebarState,
    pub new_chat: crate::new_chat::NewChatState,
    pub pickers: crate::new_chat::pickers::PickersState,
    pub composer: crate::composer::ComposerState,
    pub attach: crate::composer::attach::AttachState,
    pub slash: crate::composer::slash::SlashState,
    pub meta: crate::composer_meta::MetaState,
    pub ui: crate::ui::UiState,
    pub panes: crate::panes::PanesState,
    pub session: crate::session::SessionState,
    pub status: crate::status::StatusState,
    pub doc_sync: crate::doc_sync::DocSyncState,
    pub library: crate::library::LibraryState,
    pub viewers: crate::viewers::ViewersState,
    pub whiteboard: crate::whiteboard::WhiteboardState,
    pub deck: crate::deck::DeckState,
}

impl Default for State {
    fn default() -> Self {
        // Desktop starts with the left sidebar expanded (`open = true`, `rail_enabled = true`)
        // matching `-MainShell.tsx` + `SidebarProvider defaultOpen`. Persisted device-local prefs
        // are hydrated asynchronously in `App::on_ready` (`prefs::hydrate_async`, no-op headless)
        // so `init` / frame 1 never performs synchronous disk I/O.
        let sidebar = crate::sidebar::SidebarState::default();
        let mut state = Self {
            rpc: crate::rpc::Rpc::default(),
            conn: crate::rpc::ConnState::Connecting,
            route: Route::NewChat,
            sidebar,
            new_chat: crate::new_chat::NewChatState::default(),
            pickers: crate::new_chat::pickers::PickersState::default(),
            composer: crate::composer::ComposerState::default(),
            attach: crate::composer::attach::AttachState::default(),
            slash: crate::composer::slash::SlashState::default(),
            meta: crate::composer_meta::MetaState::default(),
            ui: crate::ui::UiState::default(),
            panes: crate::panes::PanesState::default(),
            session: crate::session::SessionState::default(),
            status: crate::status::StatusState::default(),
            doc_sync: crate::doc_sync::DocSyncState::default(),
            library: crate::library::LibraryState::default(),
            viewers: crate::viewers::ViewersState::default(),
            whiteboard: crate::whiteboard::WhiteboardState::default(),
            deck: crate::deck::DeckState::default(),
        };
        crate::sidebar::sync_header_flags(&mut state);
        state
    }
}

/// Top-level routes (`CONTRACT.md` seam).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Route {
    #[default]
    NewChat,
    Session(String),
    /// Full-window library, vault, or viewer route path (e.g. `"/library"`, `"/secrets"`,
    /// `"/notes/<id>"`, `"/whiteboards/<id>"`, `"/decks/<id>"`, `"/archives/<id>"`).
    View(String),
}

/// Convenience helper: navigate the main window to a normalized view path (`Route::View`).
pub fn navigate_view(s: &mut State, path: impl Into<String>, tx: &mut Tx) {
    let norm = crate::panes::tiles::open::normalize_view_path(&path.into());
    navigate(s, Route::View(norm), tx);
}

/// Navigate between routes, dismissing transient overlays, updating the window title, and telling
/// the engine which session is focused (`set_event_focus` + `subscribe_events`).
pub fn navigate(s: &mut State, to: Route, tx: &mut Tx) {
    if s.route == to {
        return;
    }
    s.ui.close_all();
    s.meta.close_model_menu();
    s.meta.close_context_menu();
    crate::sidebar::session_menu::close_session_menu(s);
    crate::sidebar::rail::close_popover(s);
    crate::sidebar::workspaces::close_popover(s);
    match &to {
        Route::NewChat => {
            s.rpc.focus_session(None);
            tx.set_title(WINDOW_TITLE);
        }
        Route::Session(id) => {
            s.sidebar.store.unread.remove(id);
            s.rpc.focus_session(Some(id.clone()));
            crate::composer_meta::fetch_for_session(s, id.clone());
            crate::panes::open_chat(s, id.clone(), tx);
            crate::session::ensure_loaded(s, id);
            tx.set_title(format!("{WINDOW_TITLE} — {id}"));
        }
        Route::View(path) => {
            s.rpc.focus_session(None);
            let parsed = crate::library::router::parse_view_path(path);
            crate::library::router::on_route_enter(s, &parsed, tx);
            crate::library::router::apply_route_query_params(s, path, &parsed, tx);
            let title = crate::panes::tiles::open::view_title(path);
            tx.set_title(format!("{title} — {WINDOW_TITLE}"));
        }
    }
    let was_secrets = matches!(
        &s.route,
        Route::View(p) if p == "/secrets" || p == "/vault" || p.starts_with("/vault/")
    );
    let to_secrets = matches!(
        &to,
        Route::View(p) if p == "/secrets" || p == "/vault" || p.starts_with("/vault/")
    );
    if was_secrets && !to_secrets {
        crate::viewers::secrets::reveal::clear_all_revealed(s, tx);
    }
    if let Route::View(prev_path) = &s.route
        && let crate::library::router::LibraryRoute::DeckDetail { deck_id, .. } =
            crate::library::router::parse_view_path(prev_path)
    {
        let staying = matches!(
            &to,
            Route::View(next_path)
                if matches!(
                    crate::library::router::parse_view_path(next_path),
                    crate::library::router::LibraryRoute::DeckDetail { deck_id: ref next_id, .. }
                        if next_id == &deck_id
                )
        );
        if !staying {
            let still_in_tile = s.panes.tiles.values().any(|t| {
                (t.kind == crate::panes::TileKind::Deck && t.key == deck_id)
                    || (t.kind == crate::panes::TileKind::View
                        && t.props
                            .get("path")
                            .and_then(|v| v.as_str())
                            .is_some_and(|p| {
                                matches!(
                                    crate::library::router::parse_view_path(p),
                                    crate::library::router::LibraryRoute::DeckDetail {
                                        deck_id: ref tid,
                                        ..
                                    } if tid == &deck_id
                                )
                            }))
            });
            if !still_in_tile {
                crate::deck::store::close_deck(s, &deck_id, tx);
            }
        }
    }
    s.route = to;
}

/// Fan every incoming `subscribe_events` notification out to all lanes' `on_event` hooks.
pub fn on_event(s: &mut State, ev: &crate::wire::Event, tx: &mut Tx) {
    crate::new_chat::on_event(s, ev, tx);
    crate::new_chat::pickers::on_event(s, ev, tx);
    crate::sidebar::on_event(s, ev, tx);
    crate::composer::on_event(s, ev, tx);
    crate::composer::attach::on_event(s, ev, tx);
    crate::composer::slash::on_event(s, ev, tx);
    crate::composer_meta::on_event(s, ev, tx);
    crate::ui::on_event(s, ev, tx);
    crate::panes::on_event(s, ev, tx);
    crate::session::on_event(s, ev, tx);
    crate::status::on_event(s, ev, tx);
    crate::doc_sync::on_event(s, ev, tx);
    crate::library::on_event(s, ev, tx);
    crate::viewers::on_event(s, ev, tx);
    crate::whiteboard::on_event(s, ev, tx);
    crate::deck::on_event(s, ev, tx);
    if let crate::wire::Event::ArtifactShown(art_ev) = ev {
        crate::typst_doc::preview::on_artifact_shown(&art_ev.session, &art_ev.artifact);
    }
}

/// Kick off every lane's initial RPC fetches once after frame 1 (`App::on_ready`).
pub fn start_lanes(s: &mut State) {
    crate::new_chat::start(s);
    crate::new_chat::pickers::start(s);
    crate::sidebar::start(s);
    crate::composer::start(s);
    crate::composer::attach::start(s);
    crate::composer::slash::start(s);
    crate::composer_meta::start(s);
    crate::ui::start(s);
    crate::panes::start(s);
    crate::session::start(s);
    crate::status::start(s);
    crate::doc_sync::start(s);
    crate::library::start(s);
    crate::viewers::start(s);
    crate::whiteboard::start(s);
    crate::deck::start(s);
    crate::typst_doc::preview::warm_raster_worker();
}

/// `AppSpec::setup` callback (runs once at startup with the event-loop waker).
fn setup(_s: &mut State, waker: Waker) {
    crate::bg::set_waker(waker.clone());
    if !rune::is_headless() {
        crate::rpc::transport::register_ui_thread();
    }
    crate::web::setup(waker.clone());
    crate::snapshot::setup(waker.clone());
    crate::three_d::init_waker(waker.clone());
    crate::session::model3d_card::set_waker(waker.clone());
    crate::typst_doc::set_global_waker(waker.clone());
    crate::typst_doc::preview::register_waker(waker);
}

/// `AppSpec::poll` callback. Returns `true` only when visible state changed so idle windows draw
/// nothing; RPC responses and stream events wake the UI through `AppHandle::update`.
fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let meta_changed = crate::composer_meta::poll(s, crate::composer_meta::money::now_ms(), tx);
    let composer_changed = crate::composer::poll(s, now, tx);
    let sidebar_changed = crate::sidebar::poll(s, now, tx);
    let session_changed = crate::session::poll(s, now, tx);
    let mut pane_req_changed = false;
    if !s.session.pending_pane_requests.is_empty() {
        let reqs = std::mem::take(&mut s.session.pending_pane_requests);
        for req in reqs {
            if let Some(kind) = crate::panes::lib_tiles::parse_tile_kind(&req.kind) {
                let host = if req.host_session.is_empty() {
                    s.panes.focused.clone().unwrap_or_default()
                } else {
                    req.host_session
                };
                crate::panes::open_tile(
                    s,
                    kind,
                    host.clone(),
                    req.key,
                    req.title,
                    req.props,
                    Some(crate::panes::DropEdge::Right),
                    tx,
                );
                if matches!(s.route, Route::NewChat | Route::View(_)) {
                    s.route = Route::Session(host);
                }
                pane_req_changed = true;
            }
        }
    }
    let panes_changed = crate::panes::poll(s, now, tx);
    let status_changed = crate::status::poll(s, now, tx);
    let doc_sync_changed = crate::doc_sync::poll(s, now, tx);
    let library_changed = crate::library::poll(s, now, tx);
    let viewers_changed = crate::viewers::poll(s, now, tx);
    let whiteboard_changed = crate::whiteboard::poll(s, now, tx);
    let deck_changed = crate::deck::poll(s, now, tx);
    let web_changed = crate::web::poll(s, now, tx);
    let term_changed = crate::term::poll(now, tx);
    let snapshot_changed = crate::snapshot::poll(s, now, tx);
    let three_d_changed = crate::three_d::take_pending_ui_updates();
    let typst_raster_changed = crate::typst_doc::preview::poll_raster_cache();
    let typst_docs_changed = crate::typst_doc::preview::poll_live_docs(tx);
    let scroll_match_changed = poll_ephemeral_scroll_match(s, tx);
    meta_changed
        || composer_changed
        || sidebar_changed
        || panes_changed
        || session_changed
        || pane_req_changed
        || status_changed
        || doc_sync_changed
        || library_changed
        || viewers_changed
        || whiteboard_changed
        || deck_changed
        || web_changed
        || term_changed
        || snapshot_changed
        || three_d_changed
        || typst_raster_changed
        || typst_docs_changed
        || scroll_match_changed
}

/// Global keyboard shortcut preview: pane shortcuts run before sidebar and active-view shortcuts.
fn on_key_preview(s: &mut State, k: &rune::KeyEvent, tx: &mut Tx) -> bool {
    crate::panes::on_key(s, k, tx)
        || crate::sidebar::on_key(s, k, tx)
        || crate::library::on_key(s, k, tx)
        || crate::viewers::on_key(s, k, tx)
        || crate::whiteboard::on_key(s, k, tx)
        || crate::deck::on_key(s, k, tx)
}

/// Root view: window background + native vibrancy underlay, desktop left sidebar / icon rail beside
/// the routed content (`SidebarInset`), global 22 px bottom `StatusBar`, and portaled overlay hosts.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    configure_cx(cx);

    if let Some(win_key) = cx.window_key().map(str::to_owned)
        && win_key != "main"
    {
        return overlay_hosts(crate::panes::popout::view_window(s, cx, &win_key));
    }

    let t = tok(cx);

    // Match `liquid-glass.css` `--lg-alpha-content: 90%` when native macOS vibrancy is live, and
    // solid `bg-background` (`--bg-page`: `#e8dcc8` bone / `#12100e` soot) in headless snapshots,
    // reduced-transparency mode, and opaque/fallback windows.
    let shell_bg = if !rune::is_headless() && !cx.system_reduced_transparency() {
        #[cfg(target_os = "macos")]
        {
            t.background.alpha(0.90)
        }
        #[cfg(not(target_os = "macos"))]
        {
            match cx.window_backdrop() {
                WindowBackdrop::Blur => t.background.alpha(0.90),
                _ => t.background,
            }
        }
    } else {
        t.background
    };

    let route_content = match &s.route {
        Route::NewChat => crate::new_chat::new_chat_pane(s, cx),
        Route::Session(id) => {
            if !s.panes.leaves.is_empty() || s.panes.floating_dock.open {
                crate::panes::view(s, cx)
            } else {
                crate::session::view_live_session(s, cx, id, id, true, false)
            }
        }
        Route::View(path) => {
            let parsed = crate::library::router::parse_view_path(path);
            let host = crate::library::router::ViewHost::FullWindow;
            crate::library::router::view_route(s, cx, &parsed, &host)
        }
    };

    // Each route places `.window_drag()` solely on its empty flex-1 header spacer so interactive
    // header controls in the 52 pt titlebar band always receive pointer presses cleanly.
    let mut shell = col()
        .key("app/shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(shell_bg)
        .child(
            col()
                .key("app/route")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(route_content),
        );
    if let Some(meeting_bar) = crate::viewers::meetings::bar::view_global(s, cx) {
        shell = shell.child(meeting_bar);
    }

    let show_sidebar = s.sidebar.shell.open || s.sidebar.shell.rail_enabled;
    let mut layout = row()
        .key("app/layout")
        .w_full()
        .grow(1.0)
        .min_h(0.0);
    if show_sidebar {
        layout = layout.child(crate::sidebar::view(s, cx));
    }
    layout = layout.child(shell);

    let mut frame = col()
        .key("app/frame")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(layout);

    if !s.status.bar_hidden {
        frame = frame.child(crate::status::view_status_bar(s, cx));
    }

    let mut root = el()
        .key("app/window")
        .role("window")
        .label(WINDOW_TITLE)
        .w_full()
        .h_full()
        .system_material(SystemMaterial::Sidebar)
        .fill(t.background)
        .on_key_preview(on_key_preview)
        .child(frame)
        .child(crate::snapshot::host_view(s, cx));

    if s.pickers.create_project_open {
        root = root.child(crate::new_chat::pickers::project_create_dialog(s, cx));
    }
    if let Some(add_wb_dlg) = crate::whiteboard::add_to_whiteboard::view_dialog(s, cx) {
        root = root.child(add_wb_dlg);
    }
    if let Some(unlock_overlay) = crate::viewers::secrets::unlock_host::view_overlay(s, cx) {
        root = root.child(unlock_overlay);
    }

    overlay_hosts(root)
}

/// Placeholder surface for `Route::Session(id)` (superseded by Surface 3 `panes` / `LiveSession`).
#[allow(dead_code)]
fn session_placeholder(s: &State, cx: &mut Cx<State>, id: &str) -> El {
    let t = tok(cx);
    let insets = cx.chrome_insets();
    let is_mobile = cx.window_width() < crate::new_chat::header::MOBILE_BREAKPOINT;
    let corner_pad = crate::new_chat::header::corner_pad_left(
        s.new_chat.sidebar_open,
        is_mobile,
        s.new_chat.sidebar_rail,
        s.new_chat.is_popout,
        false,
    );
    let leading = insets.leading.max(corner_pad);
    let trailing = insets.trailing.max(12.0);

    let header = row()
        .key("session-placeholder/header")
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .pl(leading)
        .pr(trailing)
        .gap(8.0)
        .items_center()
        .child(
            button(cx, "New chat", ButtonVariant::Ghost, ButtonSize::Sm)
                .key("session-placeholder/back")
                .on_press(|s: &mut State, tx: &mut Tx| navigate(s, Route::NewChat, tx)),
        )
        .child(
            el().key("session-placeholder/header-drag")
                .grow(1.0)
                .h_full()
                .window_drag(),
        );

    let status_label = match s.conn {
        crate::rpc::ConnState::Connecting => "Connecting…",
        crate::rpc::ConnState::Open => "Connected",
        crate::rpc::ConnState::Reconnecting => "Reconnecting…",
        crate::rpc::ConnState::Closed => "Disconnected",
    };

    let card = col()
        .key("session-placeholder/card")
        .w(420.0)
        .max_w_full()
        .padding(24.0)
        .gap(12.0)
        .radius(t.radius)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            text("Session opened")
                .role("heading")
                .level(1)
                .font(text_lg(weight::SEMIBOLD))
                .color(t.foreground)
                .w_full()
                .wrap(),
        )
        .child(
            text(format!("Session ID: {id}"))
                .font(text_sm_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
        .child(
            text("The live session transcript view is part of the next port surface.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .mt(4.0)
                .child(
                    text(status_label)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(spacer())
                .child(
                    button(cx, "Back to new chat", ButtonVariant::Default, ButtonSize::Sm)
                        .key("session-placeholder/new-chat")
                        .default_button()
                        .on_press(|s: &mut State, tx: &mut Tx| navigate(s, Route::NewChat, tx)),
                ),
        );

    col()
        .key("session-placeholder")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(
            col()
                .key("session-placeholder/body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(24.0)
                .pb(64.0)
                .center()
                .child(card),
        )
}

/// Build the `AppSpec` shared by live launch, headless CLI runs, and tests.
pub fn spec() -> AppSpec<State> {
    AppSpec {
        min_size: Some(WINDOW_MIN_SIZE),
        scenes: crate::scenes::SCENES,
        fonts: theme::font::FONTS,
        families: theme::font::FAMILIES,
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new(WINDOW_TITLE, WINDOW_SIZE, State::default, view)
    }
}

/// If `--scene <name>` was supplied on the command line without an explicit `--theme`, inject
/// `--theme dark` for `new-chat-dark` and `--theme light` for light-by-default scenes so every
/// component reading `crate::theme::tok(cx)` renders in the scene's intended polarity.
fn scene_theme_argv() -> Option<Vec<String>> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let has_theme = raw
        .iter()
        .any(|a| a == "--theme" || a.starts_with("--theme="));
    if has_theme {
        return None;
    }

    let mut scene_name: Option<&str> = None;
    let mut i = 0;
    while i < raw.len() {
        if let Some(val) = raw[i].strip_prefix("--scene=") {
            scene_name = Some(val);
        } else if raw[i] == "--scene"
            && let Some(val) = raw.get(i + 1)
        {
            scene_name = Some(val.as_str());
            i += 1;
        }
        i += 1;
    }

    let default_theme = crate::scenes::default_theme_for_scene(scene_name?)?;
    let mut out = raw;
    out.push("--theme".into());
    out.push(default_theme.into());
    Some(out)
}

/// Parse a positive millisecond duration from an environment variable (`0` or unset = disabled).
fn env_duration_ms(var: &str) -> Option<Duration> {
    let raw = std::env::var(var).ok()?;
    let ms = raw.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// Construct the configured `rune::App<State>` (window chrome, transparency, `on_ready` RPC boot).
pub fn build_app() -> App<State> {
    rune::set_app_id(APP_ID);

    let mut app = App::new(spec())
        .strict_keys(true)
        .color_scheme(ColorScheme::System)
        .titlebar(Titlebar::new(TITLEBAR_HEIGHT))
        .window_options(WindowOptions::default().transparent(true))
        .window_backdrop(WindowBackdrop::Blur);

    if let Some(watchdog) = env_duration_ms("RUNE_PERF_WATCHDOG_MS") {
        app = app.stall_watchdog(watchdog);
    }
    if let Some(budget) = env_duration_ms("RUNE_COMMIT_BUDGET_MS") {
        app = app.commit_budget(budget);
    }

    if let Some(argv) = scene_theme_argv() {
        app = app.args(argv);
    }

    let has_scene_arg = std::env::args()
        .skip(1)
        .any(|a| a == "--scene" || a.starts_with("--scene="));

    let handle = app.handle();
    crate::bg::set_handle(handle.clone());
    let started = Arc::new(AtomicBool::new(false));
    app.on_ready(move |_| {
        if started.swap(true, Ordering::AcqRel) {
            return;
        }
        if has_scene_arg {
            return;
        }
        crate::bg::warm_local_tz();
        crate::sidebar::prefs::hydrate_async();
        let rpc_handle = handle.clone();
        handle.update(move |s, tx| {
            tx.instant();
            s.rpc.start(rpc_handle);
            start_lanes(s);
            let open_sid = std::env::var("THEUTH_OPEN_SESSION")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            let open_file = std::env::var("THEUTH_OPEN_FILE")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            let open_route = std::env::var("THEUTH_OPEN_ROUTE")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            if open_sid.is_some() || open_file.is_some() || open_route.is_some() {
                // Keep read-only inspection runs strictly ephemeral: never overwrite the user's
                // persisted workspace layout on disk, and give the target pane full width.
                s.panes.ws.storage = None;
                s.panes.leaves.clear();
                s.panes.tiles.clear();
                s.panes.first = None;
                s.panes.focused = None;
                s.panes.selected = None;
                s.panes.ws.set_document(
                    trellis::LayoutDocument {
                        schema: 1,
                        version: None,
                        root: None,
                        floating: Vec::new(),
                        hidden: Vec::new(),
                        views: std::collections::BTreeMap::new(),
                        navigation: None,
                    },
                    false,
                );
            }
            if let Some(sid) = open_sid {
                navigate(s, Route::Session(sid), tx);
            }
            if let Some(path) = open_file {
                mount_ephemeral_file_tile(s, &path);
            }
            if let Some(route) = open_route {
                navigate_view(s, route, tx);
            }
        });
    })
}

/// Mount a single full-width `TileKind::File` panel in an ephemeral layout (never persisted to
/// disk) for read-only live file inspection (e.g. `THEUTH_OPEN_FILE=/path/to/doc.typ`).
fn mount_ephemeral_file_tile(s: &mut State, path: &str) {
    let title = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned();
    let tile_id = format!("file:live-{}", title.replace('.', "-"));
    let leaf_id = crate::panes::lib_panes::tile_leaf(&tile_id);

    let tile_rec = crate::panes::TileRecord {
        id: tile_id.clone(),
        kind: crate::panes::TileKind::File,
        host_session: String::new(),
        key: path.to_owned(),
        title: title.clone(),
        subtitle: Some(path.to_owned()),
        props: serde_json::json!({
            "path": path,
            "title": title,
        }),
        arrived_at_ms: crate::composer_meta::money::now_ms() as f64,
    };
    s.panes.tiles.insert(tile_id.clone(), tile_rec);

    let mut params = trellis::Params::new();
    params.insert("tileId".into(), serde_json::json!(tile_id));
    params.insert("kind".into(), serde_json::json!("file"));
    params.insert("hostSession".into(), serde_json::json!(""));

    let mut views = std::collections::BTreeMap::new();
    views.insert(
        leaf_id.clone(),
        trellis::ViewRecord {
            view_type: crate::panes::TileKind::File.trellis_type(),
            title: Some(title),
            params: Some(params),
        },
    );

    let doc = trellis::LayoutDocument {
        schema: 1,
        version: None,
        root: Some(trellis::LayoutNode::Panel(trellis::PanelNode {
            id: "panel-live-file".into(),
            views: vec![leaf_id.clone()],
            selected: leaf_id.clone(),
        })),
        floating: Vec::new(),
        hidden: Vec::new(),
        views,
        navigation: None,
    };

    crate::panes::pane_leaf::register_theuth_view_types(&mut s.panes.ws.options);
    s.panes.ws.set_document(doc, false);
    s.panes.ws.focus("panel-live-file");
    s.panes.leaves = vec![leaf_id.clone()];
    s.panes.first = Some(leaf_id.clone());
    s.panes.focused = Some(leaf_id.clone());
    s.panes.selected = Some(leaf_id);
    s.route = Route::Session("file-preview".to_owned());
}

/// Optional read-only inspection hook (`THEUTH_SCROLL_MATCH=<needle>`): once the active session
/// finishes loading its transcript, scrolls the transcript to the first row matching `<needle>`
/// (case-insensitive) so live captures can inspect artifacts or cards above the scroll fold.
fn poll_ephemeral_scroll_match(s: &mut State, tx: &mut Tx) -> bool {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.load(Ordering::Acquire) {
        return false;
    }
    let Ok(needle_raw) = std::env::var("THEUTH_SCROLL_MATCH") else {
        DONE.store(true, Ordering::Release);
        return false;
    };
    let needle = needle_raw.trim().to_ascii_lowercase();
    if needle.is_empty() {
        DONE.store(true, Ordering::Release);
        return false;
    }
    let Route::Session(sid) = &s.route else {
        return false;
    };
    let sid = sid.clone();
    let Some(slice) = s.session.slices.get(&sid) else {
        return false;
    };
    if !slice.loaded || slice.rows.is_empty() {
        return false;
    }

    let entry_matches = |idx: usize| -> bool {
        let Some(entry) = slice.entries.get(idx) else {
            return false;
        };
        match &entry.kind {
            crate::session::EntryKind::Assistant { text, .. }
            | crate::session::EntryKind::User { text, .. }
            | crate::session::EntryKind::Reasoning { text, .. }
            | crate::session::EntryKind::Peer { text, .. }
            | crate::session::EntryKind::Engine { text, .. } => {
                text.to_ascii_lowercase().contains(&needle)
            }
            crate::session::EntryKind::Tool {
                name,
                input,
                output,
                meta,
                ..
            } => {
                name.to_ascii_lowercase().contains(&needle)
                    || input.to_string().to_ascii_lowercase().contains(&needle)
                    || output
                        .as_ref()
                        .is_some_and(|v| v.to_string().to_ascii_lowercase().contains(&needle))
                    || meta.to_string().to_ascii_lowercase().contains(&needle)
            }
            crate::session::EntryKind::Desk { title, summary, .. } => {
                title.to_ascii_lowercase().contains(&needle)
                    || summary.to_ascii_lowercase().contains(&needle)
            }
            _ => false,
        }
    };

    let matched = slice.rows.iter().enumerate().find_map(|(row_idx, row)| match row {
        crate::session::Row::Entry { key, entry_idx, .. } if entry_matches(*entry_idx) => {
            Some((row_idx, key.clone()))
        }
        crate::session::Row::Run {
            key, entry_indices, ..
        } if entry_indices.iter().any(|&i| entry_matches(i)) => Some((row_idx, key.clone())),
        _ => None,
    });

    let art_needle = std::env::var("THEUTH_OPEN_ARTIFACT_MATCH")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    let matched_artifact = art_needle.as_deref().and_then(|an| {
        slice.entries.iter().rev().find_map(|entry| {
            let crate::session::EntryKind::Tool {
                call_id,
                name,
                input,
                output,
                meta,
                ..
            } = &entry.kind
            else {
                return None;
            };
            if !name.eq_ignore_ascii_case("show") {
                return None;
            }
            let hay = format!(
                "{} {} {}",
                input,
                output.as_ref().map(|v| v.to_string()).unwrap_or_default(),
                meta
            )
            .to_ascii_lowercase();
            if !hay.contains(an) {
                return None;
            }
            let title = input
                .get("title")
                .or_else(|| input.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("Artifact")
                .to_owned();
            Some((call_id.clone(), title))
        })
    });

    DONE.store(true, Ordering::Release);
    let mut changed = false;
    if let Some((row_idx, row_key)) = matched {
        let scroll_key = format!("session/{sid}/transcript/scroll");
        tx.release_stick_bottom(&scroll_key);
        if let Some(sl) = s.session.slices.get_mut(&sid) {
            sl.scroll.pinned_bottom = false;
            sl.scroll.active_row = row_idx;
        }
        tx.scroll_key_to(row_key, 24.0);
        changed = true;
    }
    if let Some((call_id, title)) = matched_artifact {
        crate::session::artifact_panel::show_artifact(s, &sid, &call_id, &title, tx);
        changed = true;
    }
    changed
}

/// Launch the application event loop (or Rune's headless `--scene/--snap/--tree` tooling).
pub fn run() {
    build_app().run();
}
