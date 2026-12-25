//! Design docs 25 and 31 §8.3. The Rust side does launch, probe, quit and OS
//! integration only (25 §0.4); the webview owns the WebSocket. Desktop: one
//! hidden-on-close window, a template tray icon that toggles it, a Dock icon and
//! ⌘Tab entry (`ActivationPolicy::Regular`, 166: Dock click / ⌘Tab show the
//! hidden window, `dock.rs`), the local daemon on a pty.
//! Mobile: the same webview as a link device (QR scanner + universal link), no
//! local daemon; the window is built here (not from `tauri.ios.conf.json`) so the
//! iOS keyboard's accessory bar can be dropped (plus the iPad assistant bar,
//! `ios_keyboard.rs`), and backgrounding holds a
//! `UIBackgroundTask` so the relay socket survives the grace period. `main.rs`
//! and the generated iOS bridge both enter at [`run`].

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple_cookies;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple_tile;
#[cfg(desktop)]
mod asset;
mod commands;
#[cfg(desktop)]
mod companion;
#[cfg(desktop)]
mod desktop_zoom;
#[cfg(target_os = "macos")]
mod dock;
#[cfg(any(target_os = "ios", test))]
mod ios_audio;
#[cfg(target_os = "ios")]
mod ios_auth;
#[cfg(any(target_os = "ios", test))]
pub(crate) mod ios_call;
#[cfg(target_os = "ios")]
mod ios_engine;
#[cfg(target_os = "ios")]
mod ios_keyboard;
#[cfg(target_os = "ios")]
mod ios_live_activity;
#[cfg(any(target_os = "ios", test))]
mod ios_share_queue;
#[cfg(target_os = "ios")]
mod ios_voice;
#[cfg(target_os = "ios")]
mod ios_webview;
#[cfg(any(target_os = "ios", test))]
mod ios_widgets;
#[cfg(target_os = "ios")]
mod ios_windowing;
#[cfg(target_os = "ios")]
mod ios_zoom;
#[cfg(desktop)]
mod island;
#[cfg(desktop)]
mod launch;
#[cfg(desktop)]
mod m365;
#[cfg(target_os = "macos")]
mod menu_edit;
#[cfg(target_os = "macos")]
mod menu_tile;
#[cfg(desktop)]
mod models;
#[cfg(desktop)]
mod netcap;
#[cfg(desktop)]
mod open_path;
mod pages;
#[cfg(desktop)]
mod point;
#[cfg(target_os = "macos")]
mod power;
#[cfg(desktop)]
mod quit;
#[cfg(desktop)]
mod share;
#[cfg(desktop)]
mod sso;
#[cfg(desktop)]
mod startup_trace;
#[cfg(desktop)]
mod update;
#[cfg(any(desktop, target_os = "ios"))]
mod web_rules;
#[cfg(desktop)]
mod webview;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod window_driver;
#[cfg(desktop)]
mod window_glass;

/// 218 §7: `wb_capture` where WebKit's `takeSnapshot` is not available (Linux, Windows, Android).
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
#[tauri::command]
async fn wb_capture(rect: serde_json::Value, width: Option<f64>) -> Result<(), String> {
    let _ = (rect, width);
    Err("wb_capture: unsupported".to_owned())
}

/// Build and run the app. Desktop and mobile share the opener plugin;
/// everything else is one `cfg` side or the other.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 254 §7: the process start the app's startup marks are measured from.
    #[cfg(desktop)]
    startup_trace::process_started();
    // The library crates that read the product version link on desktop and iOS (embedded engine).
    #[cfg(not(target_os = "android"))]
    platform::version::set(env!("CARGO_PKG_VERSION"));
    #[cfg(desktop)]
    let _log_guard = desktop::init_logging();
    #[cfg(not(desktop))]
    let _ = tracing_subscriber::fmt().try_init();
    #[cfg(target_os = "linux")]
    desktop::webkit_no_gpu_workaround();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        // 120 §4.2: inline sandboxed pages, on both containers.
        .register_uri_scheme_protocol(pages::SCHEME, pages::handler)
        .manage(pages::Pages::default());
    #[cfg(desktop)]
    let builder = desktop::configure(builder);
    #[cfg(mobile)]
    let builder = mobile::configure(builder);
    let app = builder
        .build(tauri::generate_context!())
        .expect("build tauri app");
    #[cfg(target_os = "ios")]
    ios_windowing::install();
    #[cfg(desktop)]
    app.run(|app, event| match event {
        tauri::RunEvent::Exit => {
            // 209 §4.5: the tile store's cookie observer goes before WebKit does.
            #[cfg(target_os = "macos")]
            apple_cookies::unwatch(app);
            // 221 D20: the sleep / screen-lock observers too.
            #[cfg(target_os = "macos")]
            power::shutdown();
            // 240 §2.3: stop active window streams, restore moved windows, and tear down virtual displays.
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            window_driver::shutdown();
            update::shutdown_host();
            quit::on_exit(app)
        }
        // 166 D2: a Dock click.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => dock::reopen(app),
        _ => {}
    });
    #[cfg(mobile)]
    app.run(mobile::on_event);
}

/// `--bg-page` from `ui/src/styles.css` as the native window + webview background, so the frames before the
/// page's first paint are the page colour instead of WKWebView's opaque white (DARK-FLASH). `dark` is the
/// system appearance at the call; once painted, the page follows `prefers-color-scheme` itself.
fn page_background(dark: bool) -> tauri::window::Color {
    if dark {
        tauri::window::Color(0x12, 0x10, 0x0e, 0xff)
    } else {
        tauri::window::Color(0xe8, 0xdc, 0xc8, 0xff)
    }
}

/// App route for a `theuth://` deep link (shared by macOS, Windows, and iOS), or `None` for
/// unknown/unsafe shapes (`theuth://quit` is handled separately on desktop).
///
/// Mirrors the canonical route table in `crates/desktop/ui/src/lib/deep-links.ts`:
/// `theuth://tasks/<id>`, `theuth://c/<session>[?cell=...]`, `theuth://decks/<id>[#<section>]`,
/// `theuth://notes/<id>[#<block>]`, `theuth://attention/<id>`, `theuth://settings/<tab>`, etc.
pub(crate) fn deep_link_route(url: &tauri::Url) -> Option<String> {
    if url.scheme() != "theuth" {
        return None;
    }
    let host = url.host_str()?;
    let rest = url.path().trim_matches('/');
    let lower_rest = rest.to_ascii_lowercase();
    if rest.contains("..")
        || lower_rest.contains("%2e%2e")
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let segs: Vec<&str> = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split('/').collect()
    };
    if segs.iter().any(|s| s.is_empty()) {
        return None;
    }

    let safe_fragment = |raw: &str| -> Option<String> {
        // Citation hrefs place `?s=<sha8>` after `#block`; strip that suffix when present.
        let frag = match raw.split_once("?s=") {
            Some((before, sha)) if sha.len() == 8 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
                before
            }
            _ => raw,
        };
        if frag.is_empty()
            || frag.contains("..")
            || frag.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        Some(frag.to_owned())
    };
    let mut frag = url.fragment().and_then(safe_fragment);

    let parse_time_ms = |s: &str| -> Option<u64> {
        let mut parts = s.split(':');
        let a: u64 = parts.next()?.parse().ok()?;
        let b: u64 = parts.next()?.parse().ok()?;
        let secs = match parts.next() {
            Some(c) => {
                if parts.next().is_some() {
                    return None;
                }
                let c: u64 = c.parse().ok()?;
                a.checked_mul(3600)?
                    .checked_add(b.checked_mul(60)?)?
                    .checked_add(c)?
            }
            None => a.checked_mul(60)?.checked_add(b)?,
        };
        secs.checked_mul(1000)
    };

    let mut item_alias: Option<&str> = None;
    let base: String = match (host, segs.as_slice()) {
        // Chat sessions (+ aliases): preserve validated `?cell=<slug|ordinal>` query, drop turn `#<digits>`.
        ("c" | "sessions" | "session", [id]) => {
            if frag
                .as_deref()
                .is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
            {
                frag = None;
            }
            let route = match url.query_pairs().find(|(k, _)| k == "cell") {
                Some((_, cell))
                    if (1..=48).contains(&cell.len())
                        && cell
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
                {
                    format!("/c/{id}?cell={cell}")
                }
                _ => format!("/c/{id}"),
            };
            return Some(match frag {
                Some(f) => format!("{route}#{f}"),
                None => route,
            });
        }
        // Citation item key alias (`theuth://items/<id>[?...]`).
        ("items", [id]) => {
            item_alias = Some(id);
            "/tasks".into()
        }
        // Exact bare routes (including `new` which rejects extra path segments).
        (
            "new" | "attention" | "activity" | "agents" | "projects" | "tasks" | "routines"
            | "graphs" | "autoresearch" | "artifacts" | "knowledge" | "skills" | "notes"
            | "whiteboards" | "decks" | "terminals" | "notebooks" | "meetings" | "secrets"
            | "vault" | "costs" | "search" | "settings" | "library" | "tools",
            [],
        ) => format!("/{host}"),
        // Single-segment detail routes (and `@mm:ss` time locators on meetings/sources).
        ("meetings" | "sources", [id]) => {
            if let Some((base_id, time_str)) = id.split_once('@') {
                if base_id.is_empty() {
                    return None;
                }
                let ms = parse_time_ms(time_str)?;
                if frag.is_none() {
                    frag = Some(format!("t{ms}"));
                }
                format!("/{host}/{base_id}")
            } else {
                format!("/{host}/{id}")
            }
        }
        (
            "projects" | "tasks" | "notebooks" | "notes" | "graphs" | "autoresearch"
            | "whiteboards" | "decks" | "terminals" | "artifacts" | "attention" | "skills"
            | "settings",
            [id],
        ) => format!("/{host}/{id}"),
        // 249 §9.3: front-page deck sub-paths (`editions/<n>`, `stories/<st-id>[@<n>]`, `items/<it-id>`).
        ("decks", [id, "editions", n])
            if !id.is_empty() && n.parse::<u64>().ok().is_some_and(|v| v >= 1) =>
        {
            format!("/decks/{id}/editions/{n}")
        }
        ("decks", [id, "stories", target])
            if !id.is_empty() && valid_frontpage_story_seg(target) =>
        {
            format!("/decks/{id}/stories/{target}")
        }
        ("decks", [id, "items", target]) if !id.is_empty() && valid_frontpage_item_seg(target) => {
            format!("/decks/{id}/items/{target}")
        }
        ("agents" | "routines", [name]) => format!("/{host}/{name}"),
        ("agents" | "routines", [name, sub]) => format!("/{host}/{name}/{sub}"),
        ("terminal", [engine, shell]) => format!("/terminal/{engine}/{shell}"),
        ("vault", ["environments"]) => "/vault/environments".into(),
        ("vault", ["environments", name]) => format!("/vault/environments/{name}"),
        ("settings", ["environments", name]) => format!("/settings/environments/{name}"),
        ("knowledge", many) if !many.is_empty() => format!("/knowledge/{}", many.join("/")),
        _ => return None,
    };

    // Preserve safe, known query keys on non-session routes.
    const ALLOWED_QUERY_KEYS: &[&str] = &[
        "project",
        "section",
        "snapshot",
        "nb",
        "view",
        "q",
        "tab",
        "range",
        "type",
        "item",
        "state",
        "owner",
        "blocked",
        "include-done",
        "include-cancelled",
    ];
    let safe_query_val = |v: &str| {
        !v.is_empty() && v.len() <= 128 && !v.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    let mut query_parts = Vec::new();
    if let Some(id) = item_alias {
        let view = url
            .query_pairs()
            .find(|(k, v)| k == "view" && safe_query_val(v))
            .map(|(_, v)| v);
        query_parts.push(format!("view={}", view.as_deref().unwrap_or("items")));
        query_parts.push(format!("item={id}"));
    }
    for (k, v) in url.query_pairs() {
        if item_alias.is_some() && (k == "view" || k == "item") {
            continue;
        }
        if ALLOWED_QUERY_KEYS.contains(&k.as_ref()) && safe_query_val(&v) {
            query_parts.push(format!("{k}={v}"));
        }
    }

    let mut out = base;
    if !query_parts.is_empty() {
        out.push('?');
        out.push_str(&query_parts.join("&"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(&f);
    }
    Some(out)
}

/// Validate a front-page story path segment `st-<10 lowercase hex>[@<n>=1..]` (249 §9.3).
fn valid_frontpage_story_seg(seg: &str) -> bool {
    let (id, edition) = match seg.split_once('@') {
        Some((i, e)) => (i, Some(e)),
        None => (seg, None),
    };
    let Some(hex) = id.strip_prefix("st-") else {
        return false;
    };
    if hex.len() != 10 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return false;
    }
    edition.is_none_or(|e| e.parse::<u64>().ok().is_some_and(|n| n >= 1))
}

/// Validate a front-page item path segment `it-<16 lowercase hex>` (249 §9.3).
fn valid_frontpage_item_seg(seg: &str) -> bool {
    let Some(hex) = seg.strip_prefix("it-") else {
        return false;
    };
    hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The phone (31 §8): plugins, the one window, and the background grace period.
#[cfg(mobile)]
mod mobile {
    #[cfg(target_os = "ios")]
    use tauri::WindowEvent;
    use tauri::{AppHandle, Builder, Emitter, RunEvent, WebviewUrl, WebviewWindowBuilder, Wry};

    use crate::commands;

    fn mobile_deep_links(app: &AppHandle) {
        use tauri_plugin_deep_link::DeepLinkExt;
        let handle = app.clone();
        let open = move |urls: Vec<tauri::Url>| {
            for url in urls {
                if let Some(route) = crate::deep_link_route(&url) {
                    if let Err(e) = handle.emit("navigate", route) {
                        tracing::warn!(error = %e, "mobile deep link navigate emit failed");
                    }
                }
            }
        };
        if let Ok(Some(urls)) = app.deep_link().get_current() {
            open(urls);
        }
        app.deep_link().on_open_url(move |event| open(event.urls()));
    }

    pub(super) fn configure(builder: Builder<Wry>) -> Builder<Wry> {
        let builder = builder
            .plugin(tauri_plugin_barcode_scanner::init())
            .plugin(tauri_plugin_deep_link::init())
            .plugin(tauri_plugin_haptics::init())
            // 218: Pencil double-tap/squeeze and handwriting recognition for the web whiteboard (iPadOS 17.5+).
            .plugin(tauri_plugin_ink::init())
            // 42 §6: remote push notification registration (APNs on iOS, FCM FID on Android).
            .plugin(tauri_plugin_push::init())
            // CallKit system call + continuous VPIO audio for lock-screen/background Talk on iOS.
            .plugin(tauri_plugin_call::init());
        #[cfg(target_os = "ios")]
        let builder = builder.manage(crate::ios_engine::IosEngine::new());
        builder
            .invoke_handler(tauri::generate_handler![
                commands::connection,
                crate::pages::page_put,
                crate::pages::page_drop,
                // Phase 2 iOS native OAuth browser sheet (`SFSafariViewController` / `ASWebAuthenticationSession`).
                #[cfg(target_os = "ios")]
                crate::ios_auth::open_auth_browser,
                #[cfg(target_os = "ios")]
                crate::ios_auth::close_auth_browser,
                // 205 §9: the web view tile's native layer, same contract as the desktop's.
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_attach,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_bounds,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_visible,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_navigate,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_reload,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_history,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_close,
                // 209 §4.5: the tile store's cookies and a tile's localStorage.
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_profile_read,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_profile_write,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_profile_clear,
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_storage_capture,
                // 209 §4.7: the agent's ops on a tile.
                #[cfg(target_os = "ios")]
                crate::ios_webview::web_view_call,
                // 218 §7: the whiteboard's snapshot of a rect of the main webview.
                #[cfg(target_os = "ios")]
                crate::apple_tile::wb_capture,
                #[cfg(target_os = "ios")]
                crate::ios_keyboard::hardware_keyboard_connected,
                #[cfg(target_os = "ios")]
                crate::ios_call::call_start,
                #[cfg(target_os = "ios")]
                crate::ios_call::call_stop,
                #[cfg(target_os = "ios")]
                crate::ios_call::call_mute,
                #[cfg(target_os = "ios")]
                crate::ios_call::call_status,
                #[cfg(target_os = "ios")]
                crate::ios_share_queue::share_queue_list,
                #[cfg(target_os = "ios")]
                crate::ios_share_queue::share_queue_read_file,
                #[cfg(target_os = "ios")]
                crate::ios_share_queue::share_queue_ack,
                #[cfg(target_os = "ios")]
                crate::ios_share_queue::share_targets_sync,
                #[cfg(target_os = "ios")]
                crate::ios_widgets::widget_specs_sync,
                #[cfg(target_os = "ios")]
                crate::ios_widgets::widget_credentials_sync,
                #[cfg(target_os = "ios")]
                crate::ios_widgets::widget_push_token_read,
                #[cfg(target_os = "ios")]
                crate::ios_widgets::widget_actions_list,
                #[cfg(target_os = "ios")]
                crate::ios_widgets::widget_actions_ack,
                #[cfg(target_os = "ios")]
                crate::ios_widgets::widget_reload,
                #[cfg(target_os = "ios")]
                crate::ios_audio::ios_audio_play,
                #[cfg(target_os = "ios")]
                crate::ios_audio::ios_audio_stop,
                #[cfg(target_os = "ios")]
                crate::ios_live_activity::ios_live_activity_set,
                #[cfg(not(target_os = "ios"))]
                crate::wb_capture
            ])
            .setup(|app| {
                #[cfg(target_os = "ios")]
                crate::ios_engine::init(app.handle());
                #[cfg(target_os = "ios")]
                crate::ios_call::init(app.handle());
                #[cfg(target_os = "ios")]
                crate::ios_share_queue::init(app.handle());
                #[cfg(target_os = "ios")]
                crate::ios_widgets::init(app.handle());
                #[cfg(target_os = "ios")]
                crate::ios_live_activity::init(app.handle());
                let builder =
                    WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                        .background_color(crate::page_background(system_dark()));
                // WKWebView paints a native "‹ › Done" bar above the keyboard for every
                // focused input (and paints it light under a dark page), and on iPad a
                // shortcut bar / floating-keyboard pill with form chevrons; a chat composer
                // has no use for either. The builder covers the web view, `ios_keyboard`
                // the WKContentView that is actually first responder.
                #[cfg(target_os = "ios")]
                let builder = builder.with_input_accessory_view_builder(|_| None);
                let window = builder.build()?;
                #[cfg(target_os = "ios")]
                window.with_webview(|webview| {
                    crate::ios_keyboard::strip(webview.inner());
                    crate::ios_zoom::lock(webview.inner());
                })?;
                #[cfg(target_os = "ios")]
                crate::ios_keyboard::watch_hardware_keyboard(app.handle());
                mobile_deep_links(app.handle());
                #[cfg(not(target_os = "ios"))]
                let _ = window;
                Ok(())
            })
    }

    /// tao's iOS `Window::theme` is a constant `Light`; ask UIKit for the screen's appearance instead.
    fn system_dark() -> bool {
        #[cfg(target_os = "ios")]
        {
            use objc2::MainThreadMarker;
            use objc2_ui_kit::{UIScreen, UITraitEnvironment, UIUserInterfaceStyle};
            #[allow(deprecated)]
            return MainThreadMarker::new().is_some_and(|mtm| {
                let style = unsafe {
                    UIScreen::mainScreen(mtm)
                        .traitCollection()
                        .userInterfaceStyle()
                };
                style == UIUserInterfaceStyle::Dark
            });
        }
        #[cfg(not(target_os = "ios"))]
        false
    }

    /// Legacy lifecycle: `Suspended` is `applicationWillResignActive`, `Resumed` is `willEnterForeground`.
    /// Scene lifecycle (`ios_windowing`): tao 0.35 emits neither and reports `sceneWillResignActive` /
    /// `sceneDidBecomeActive` as `Focused`, so both pairs drive the background task.
    #[cfg(target_os = "ios")]
    pub(super) fn on_event(app: &AppHandle, event: RunEvent) {
        match event {
            RunEvent::SceneRequested { scene, .. } => crate::ios_windowing::dismiss(app, &scene),
            RunEvent::WindowEvent {
                event: WindowEvent::Suspended | WindowEvent::Focused(false),
                ..
            } => {
                // During an active CallKit call, UIBackgroundModes:[audio] holds the process
                // assertion natively; skip the 30 s UIBackgroundTask so resigning never interferes.
                if !crate::ios_call::is_call_active() {
                    background::hold();
                }
            }
            RunEvent::WindowEvent {
                event: WindowEvent::Resumed | WindowEvent::Focused(true),
                ..
            } => {
                background::release();
                crate::ios_share_queue::notify_changed(app);
                crate::ios_widgets::notify_resumed(app);
            }
            RunEvent::Exit => {
                crate::ios_widgets::shutdown();
                crate::ios_share_queue::shutdown();
                crate::ios_call::shutdown();
                crate::ios_live_activity::shutdown();
                crate::ios_keyboard::unwatch_hardware_keyboard();
                crate::ios_engine::shutdown(app);
                crate::apple_cookies::unwatch(app);
            }
            _ => {}
        }
    }

    #[cfg(not(target_os = "ios"))]
    pub(super) fn on_event(_: &AppHandle, _: RunEvent) {}

    /// iOS suspends the process seconds after the app leaves the screen, and the
    /// relay socket dies with it. A background task buys the ~30 s iOS grants, so
    /// a turn that finishes right after the user switches away still streams in
    /// (31 §8). Longer background wakes use zero-metadata remote pushes delivered
    /// through the relay via `tauri-plugin-push` (design 42).
    #[cfg(target_os = "ios")]
    mod background {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

        use objc2::MainThreadMarker;
        use objc2_ui_kit::UIApplication;

        /// No task in flight. Real identifiers are small counters; `UIBackgroundTaskInvalid` is 0.
        const NONE: usize = usize::MAX;
        static TASK: AtomicUsize = AtomicUsize::new(NONE);

        pub(super) fn hold() {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            end(mtm);
            // The handler must end the task or iOS kills the app; it runs on the main thread.
            let expired = block2::RcBlock::new(|| {
                if let Some(mtm) = MainThreadMarker::new() {
                    end(mtm);
                }
            });
            let id = UIApplication::sharedApplication(mtm)
                .beginBackgroundTaskWithExpirationHandler(Some(&expired));
            if id != unsafe { objc2_ui_kit::UIBackgroundTaskInvalid } {
                TASK.store(id, SeqCst);
            }
        }

        pub(super) fn release() {
            if let Some(mtm) = MainThreadMarker::new() {
                end(mtm);
            }
        }

        fn end(mtm: MainThreadMarker) {
            let id = TASK.swap(NONE, SeqCst);
            if id != NONE {
                UIApplication::sharedApplication(mtm).endBackgroundTask(id);
            }
        }
    }
}

/// The menubar app (25): tray, app menu, window show/hide, quit handshake and
/// the desktop-only plugins and commands.
#[cfg(desktop)]
mod desktop {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};

    use anyhow::Context;
    #[cfg(target_os = "macos")]
    use tauri::menu::Submenu;
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
    use tauri::{AppHandle, Builder, Emitter, Manager, WebviewWindow, WindowEvent, Wry};

    use crate::{commands, companion, island, launch, models, netcap, point, quit, sso, update};

    /// Initialise tracing to stderr and `<data_dir>/logs/desktop.log.<YYYY-MM-DD>`.
    ///
    /// INFO and below go through a non-blocking daily-rolling appender; WARN and above
    /// write synchronously to the same daily file so updater warnings and pre-exit errors
    /// are persisted even on a Finder launch where stderr is discarded.
    pub(super) fn init_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
        use tracing_subscriber::EnvFilter;
        use tracing_subscriber::fmt::writer::MakeWriterExt as _;
        use tracing_subscriber::layer::SubscriberExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;

        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        let stderr_layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
        let logs_dir = launch::data_dir().join("logs");

        let build_appender = || {
            tracing_appender::rolling::Builder::new()
                .rotation(tracing_appender::rolling::Rotation::DAILY)
                .filename_prefix("desktop.log")
                .build(&logs_dir)
        };

        if std::fs::create_dir_all(&logs_dir).is_ok()
            && let (Ok(nb_appender), Ok(sync_appender)) = (build_appender(), build_appender())
        {
            let (nb_writer, guard) = tracing_appender::non_blocking(nb_appender);
            let file_writer = sync_appender
                .with_max_level(tracing::Level::WARN)
                .and(nb_writer.with_min_level(tracing::Level::INFO));
            let file_layer = tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(file_writer);
            let _ = tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .with(file_layer)
                .try_init();
            Some(guard)
        } else {
            let _ = tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .try_init();
            None
        }
    }

    /// 166 R1: argv of the login item's launch (all desktops write it; only macOS reads it, `dock::launch`).
    pub(crate) const AUTOSTART_ARG: &str = "--autostart";

    /// Centre the window on the first show of a fresh profile (window-state restores it afterwards).
    #[derive(Default)]
    struct Flags {
        position_on_show: AtomicBool,
        /// 210 §7.4 item 2: live public shares of the mesh, as the webview's `store/public-shares` counts them.
        sharing: AtomicU32,
        /// Active whole-desktop viewers streaming this host's screen.
        desktop_viewing: AtomicU32,
    }

    /// Tray menu id of "Stop public sharing (N)"; the shell calls the engine itself ([`crate::share::stop_all`]),
    /// so it works with the main window hidden.
    const SHARE_STOP_ALL: &str = "share_stop_all";

    /// Tray menu id of "Stop desktop viewing (N)"; notifies the webview to invoke `desktop_stop_viewing`.
    const DESKTOP_VIEWING_STOP: &str = "desktop_viewing_stop";

    /// 210 §7.4 item 2 (G4): the webview reports how many shares are live; the tray menu gains or loses
    /// "Stop public sharing (N)". The tray title is the webview's (`App.tsx` badge), so it stays one writer.
    pub(crate) fn set_sharing(app: &AppHandle, live: u32) -> tauri::Result<()> {
        if app.state::<Flags>().sharing.swap(live, SeqCst) == live {
            return Ok(());
        }
        match app.tray_by_id("main") {
            Some(tray) => tray.set_menu(Some(tray_menu(app)?)),
            None => Ok(()),
        }
    }

    /// Update the tray menu's "Stop desktop viewing (N)" indicator item.
    pub(crate) fn set_desktop_viewing(app: &AppHandle, active: u32) -> tauri::Result<()> {
        if app.state::<Flags>().desktop_viewing.swap(active, SeqCst) == active {
            return Ok(());
        }
        match app.tray_by_id("main") {
            Some(tray) => tray.set_menu(Some(tray_menu(app)?)),
            None => Ok(()),
        }
    }

    /// WebKitGTK's DMA-BUF renderer needs a DRM render node; without one (a VM with no GPU
    /// passthrough) it logs `libEGL warning: failed to get driver name` / `ZINK: failed to
    /// choose pdev` and may paint a blank window. `WEBKIT_DISABLE_DMABUF_RENDERER=1` is the
    /// upstream workaround; set it only when the user has not decided and no render node
    /// opens, before GTK/WebKit initialise (`tauri::Builder::build`).
    #[cfg(target_os = "linux")]
    pub(super) fn webkit_no_gpu_workaround() {
        const VAR: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
        if std::env::var_os(VAR).is_some() {
            return;
        }
        let usable = std::fs::read_dir("/dev/dri")
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.file_name().to_string_lossy().starts_with("renderD")
                    && std::fs::File::open(e.path()).is_ok()
            });
        if usable {
            return;
        }
        // ponytail: a node that opens but has no Mesa driver still logs the EGL warnings; honour
        // WEBKIT_DISABLE_DMABUF_RENDERER by hand there, or probe EGL if that case turns up in the field.
        tracing::info!("no usable DRM render node; setting {VAR}=1 for WebKitGTK");
        // SAFETY: single-threaded here — before the Tauri builder spawns anything that reads the environment.
        unsafe { std::env::set_var(VAR, "1") };
    }

    /// Desktop plugins, managed state, commands, menu and window hooks.
    pub(super) fn configure(builder: Builder<Wry>) -> Builder<Wry> {
        let builder = builder
            .plugin(tauri_plugin_notification::init())
            .plugin(tauri_plugin_global_shortcut::Builder::new().build())
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                Some(vec![AUTOSTART_ARG]),
            ))
            // The island is placed by `island::island_place`, never by saved window state (03 §1); the
            // overlays by `point::overlay_ensure` (96 §4.6). The denylist is exact-match, hence the filter.
            .plugin(
                tauri_plugin_window_state::Builder::new()
                    .with_denylist(&["island"])
                    .with_filter(|label| !label.starts_with(point::OVERLAY_PREFIX))
                    .build(),
            )
            .plugin(tauri_plugin_dialog::init())
            .plugin(update::plugin())
            // Microsoft 365 tokens for the engine's m365 tools (src/m365).
            .plugin(crate::m365::plugin())
            .manage(crate::m365::M365::default())
            .manage(launch::Launch::default())
            .manage(update::Pending::default())
            .manage(quit::Quit::default())
            .manage(Flags::default())
            .manage(sso::Sso::default())
            .manage(crate::webview::Views::default())
            .manage(crate::desktop_zoom::DesktopZoom::default())
            // 205 §5: Tauri's `asset` handler, minus `web-*` webviews (`asset.rs`).
            .register_asynchronous_uri_scheme_protocol(crate::asset::SCHEME, crate::asset::handler);
        // 58 §6.2: one island command set on every desktop OS; the `NSPanel` plugin is macOS's.
        #[cfg(target_os = "macos")]
        let builder = builder.plugin(tauri_nspanel::init());
        // 134 D10: on Windows a `theuth://` click starts a second `theuth-desktop.exe` with the URL in
        // argv (W1S); single-instance goes first and, with its `deep-link` feature, hands argv to the
        // deep-link plugin before the callback. The NSIS installer writes `HKCU\Software\Classes\theuth`.
        #[cfg(target_os = "windows")]
        let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show(app)
        }));
        // 130 D10: `theuth://` — Linux has no companion to send them and no single-instance (§5.9).
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let builder = builder.plugin(tauri_plugin_deep_link::init());
        let builder = builder.invoke_handler(tauri::generate_handler![
            commands::connection,
            commands::launch_log,
            commands::cli_path,
            commands::relaunch,
            commands::startup_status,
            commands::startup_mark,
            commands::ui_snapshot_get,
            commands::ui_snapshot_put,
            commands::ui_snapshot_clear,
            commands::quit_ack,
            commands::share_tray,
            commands::share_stop_all,
            commands::desktop_viewing_tray,
            commands::open_window,
            crate::desktop_zoom::desktop_zoom,
            crate::window_glass::set_window_glass,
            commands::legal_text,
            commands::pasteboard_change_count,
            commands::pasteboard_clear_if,
            commands::media_notes_read,
            commands::media_notes_write,
            commands::open_path,
            sso::sso_listen,
            sso::sso_wait,
            sso::sso_cancel,
            update::check_update,
            update::install_update,
            island::set_hidden_from_capture,
            island::island_show,
            island::island_hide,
            island::island_place,
            island::island_resign_key,
            island::island_capabilities,
            point::voice_key_bind,
            point::point_cancel,
            point::point_done,
            point::point_state,
            point::point_refuse,
            point::point_configure,
            point::overlay_ensure,
            crate::pages::page_put,
            crate::pages::page_drop,
            companion::companion_alive,
            companion::companion_login_item_status,
            netcap::netcap_helper_status,
            netcap::netcap_helper_install,
            netcap::netcap_helper_uninstall,
            netcap::netcap_open_login_items,
            crate::webview::web_view_attach,
            crate::webview::web_view_bounds,
            crate::webview::web_view_visible,
            crate::webview::web_view_navigate,
            crate::webview::web_view_reload,
            crate::webview::web_view_history,
            crate::webview::web_view_close,
            crate::webview::web_profile_read,
            crate::webview::web_profile_write,
            crate::webview::web_profile_clear,
            crate::webview::web_storage_capture,
            crate::webview::web_view_call,
            crate::m365::m365_status,
            crate::m365::m365_sign_in,
            crate::m365::m365_switch_account,
            crate::m365::m365_sign_out,
            // 218 §7: the whiteboard's snapshot of a rect of the main webview.
            #[cfg(target_os = "macos")]
            crate::apple_tile::wb_capture,
            #[cfg(not(target_os = "macos"))]
            crate::wb_capture,
        ]);
        // The native menu bar is macOS's (⌘C/⌘V reach the webview through it); GTK would paint it inside the window.
        #[cfg(target_os = "macos")]
        let builder = builder.menu(app_menu);
        builder
            .on_page_load(|webview, payload| {
                if payload.event() == tauri::webview::PageLoadEvent::Finished {
                    crate::desktop_zoom::apply_webview(webview.app_handle(), webview);
                }
            })
            .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
            .on_window_event(|window, event| match event {
                // Main and island hide on close (tray app); a popout, and a web view's sign-in pop-up, are just windows and go away.
                // AppKit's Close All (`closeAll:`) lands here too, one CloseRequested per window; it has no key (see `menu_tile`).
                WindowEvent::CloseRequested { api, .. } => {
                    // The Microsoft 365 sign-in window hides; its waits fail (src/m365).
                    if crate::m365::on_close_requested(window) {
                        api.prevent_close();
                        return;
                    }
                    if window.label().starts_with(commands::POPOUT_PREFIX)
                        || crate::web_rules::popup::is_popup(window.label())
                    {
                        return;
                    }
                    api.prevent_close();
                    log_err(window.hide(), "hide window");
                }
                WindowEvent::ThemeChanged(_) => {
                    if let Some(win) = window.app_handle().get_webview_window(window.label()) {
                        if crate::window_glass::owns_background(win.label()) {
                            crate::window_glass::on_theme_changed(win.label());
                        } else {
                            paint_page_background(&win);
                        }
                    }
                }
                WindowEvent::Focused(true) => {
                    if let Some(win) = window.app_handle().get_webview_window(window.label()) {
                        island::on_window_shown(&win);
                    }
                }
                WindowEvent::Destroyed => {
                    island::on_window_destroyed(window.label());
                    crate::window_glass::forget(window.label());
                    crate::webview::on_window_destroyed(window);
                    crate::desktop_zoom::forget(window.app_handle(), window.label());
                    if window.label().starts_with(commands::POPOUT_PREFIX) {
                        let _ = window.app_handle().emit("popout-closed", window.label());
                    }
                }
                _ => {}
            })
            .setup(|app| {
                // 166 D1: Dock icon and ⌘Tab entry; the tray / companion menu bar icon stays as it is.
                #[cfg(target_os = "macos")]
                app.set_activation_policy(tauri::ActivationPolicy::Regular);
                setup(app.handle())?;
                island::init(app.handle())?;
                point::init(app.handle())?;
                companion::init(app.handle())?;
                // Serve the local engine's Microsoft 365 token requests (crates/m365/CONTRACT.md §4).
                crate::m365::start(app.handle());
                #[cfg(target_os = "macos")]
                crate::dock::init(app.handle());
                // 221 D20 `lock_on_sleep`: sleep and screen lock → `power-lock` → the webview → the engine.
                #[cfg(target_os = "macos")]
                crate::power::init(app.handle());
                // 240 §2.2: host the private UDS native window driver inside the signed desktop bundle
                // (macOS always; Linux when running under Wayland).
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                crate::window_driver::start(app.handle());
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                deep_links(app.handle());
                // 166 R1: last, so a user launch shows a window that is fully set up.
                #[cfg(target_os = "macos")]
                crate::dock::launch(app.handle());
                Ok(())
            })
    }

    /// Asset scope (120 §9d: only the roots the UI loads as images — never `token`, the vault or
    /// the databases), tray menu + click handler on the tray the config created; first-show flag.
    fn setup(app: &AppHandle) -> anyhow::Result<()> {
        // `allow_directory` registers glob patterns and never stats: a root the engine creates later
        // (`artifacts/` on the first `show`) is covered, a root that never appears matches nothing.
        let data_dir = launch::data_dir();
        for root in ["attachments", "browser", "computer", "artifacts", "spill"] {
            app.asset_protocol_scope()
                .allow_directory(data_dir.join(root), true)
                .with_context(|| format!("allow {root}/ in asset protocol"))?;
        }
        if let Some(win) = main_window(app) {
            paint_page_background(&win);
        }
        crate::desktop_zoom::init(app);
        let state_file = app
            .path()
            .app_config_dir()?
            .join(tauri_plugin_window_state::DEFAULT_FILENAME);
        app.state::<Flags>()
            .position_on_show
            .store(!state_file.exists(), SeqCst);

        let tray = app.tray_by_id("main").context("tray icon `main`")?;
        tray.set_menu(Some(tray_menu(app)?))?;
        tray.on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle(tray.app_handle());
            }
        });
        update::start(app);
        update::start_host(app);
        models::start(app);
        // 254 P1: find or start the engine now, beside the webview's boot, not on the UI's first `connection` call
        // (which joins this start: `Launch::connection` never starts a second one).
        std::thread::Builder::new()
            .name("engine-early".into())
            .spawn({
                let app = app.clone();
                move || {
                    if let Err(e) = app.state::<launch::Launch>().connection(&app) {
                        tracing::warn!(error = %e, "early engine start");
                    }
                }
            })
            .context("early engine start thread")?;
        crate::startup_trace::shell_ready();
        Ok(())
    }

    /// The tray's menu; 171: also restored when the pre-quit sheet cancels a quit (`quit.rs`).
    pub(crate) fn tray_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
        let menu = Menu::with_items(
            app,
            &[
                &MenuItem::with_id(app, "open", "Open", true, None::<&str>)?,
                &MenuItem::with_id(app, "new", "New chat", true, None::<&str>)?,
                &MenuItem::with_id(app, "knowledge", "Knowledge", true, None::<&str>)?,
            ],
        )?;
        // 53 §4.1: the start form; the recorder is macOS only (Core Audio taps).
        if cfg!(target_os = "macos") {
            menu.append(&MenuItem::with_id(
                app,
                "meeting",
                "Start meeting…",
                true,
                None::<&str>,
            )?)?;
        }
        menu.append_items(&[
            &MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
        ])?;
        // 210 §7.4 item 2: first in the menu while anything is public; no confirmation (Stop is never gated).
        let live = app.state::<Flags>().sharing.load(SeqCst);
        if live > 0 {
            menu.prepend(&PredefinedMenuItem::separator(app)?)?;
            menu.prepend(&MenuItem::with_id(
                app,
                SHARE_STOP_ALL,
                format!("Stop public sharing ({live})"),
                true,
                None::<&str>,
            )?)?;
        }
        let viewers = app.state::<Flags>().desktop_viewing.load(SeqCst);
        if viewers > 0 {
            menu.prepend(&PredefinedMenuItem::separator(app)?)?;
            let label = if viewers == 1 {
                "Stop desktop viewing".to_owned()
            } else {
                format!("Stop desktop viewing ({viewers})")
            };
            menu.prepend(&MenuItem::with_id(
                app,
                DESKTOP_VIEWING_STOP,
                label,
                true,
                None::<&str>,
            )?)?;
        }
        Ok(menu)
    }

    /// Tauri's default macOS menu minus About, with Quit as our own item so ⌘Q goes
    /// through the `quit-requested` handshake instead of `terminate:` (25 §4.5:
    /// the menu stays so ⌘C/⌘V/⌘A/⌘W reach the webview).
    #[cfg(target_os = "macos")]
    fn app_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
        Menu::with_items(
            app,
            &[
                &Submenu::with_items(
                    app,
                    &app.package_info().name,
                    true,
                    &[
                        &PredefinedMenuItem::hide(app, None)?,
                        &PredefinedMenuItem::hide_others(app, None)?,
                        &PredefinedMenuItem::show_all(app, None)?,
                        &PredefinedMenuItem::separator(app)?,
                        &MenuItem::with_id(app, "quit", "Quit", true, Some("CmdOrCtrl+Q"))?,
                    ],
                )?,
                &Submenu::with_items(
                    app,
                    "Edit",
                    true,
                    &[
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_UNDO,
                            "Undo",
                            true,
                            Some(crate::menu_edit::ACCEL_UNDO),
                        )?,
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_REDO,
                            "Redo",
                            true,
                            Some(crate::menu_edit::ACCEL_REDO),
                        )?,
                        &PredefinedMenuItem::separator(app)?,
                        &PredefinedMenuItem::cut(app, None)?,
                        &PredefinedMenuItem::copy(app, None)?,
                        &PredefinedMenuItem::paste(app, None)?,
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_PASTE_PLAIN,
                            "Paste as Plain Text",
                            true,
                            Some(crate::menu_edit::ACCEL_PASTE_PLAIN),
                        )?,
                        &PredefinedMenuItem::select_all(app, None)?,
                        &PredefinedMenuItem::separator(app)?,
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_FIND,
                            "Find…",
                            true,
                            Some(crate::menu_edit::ACCEL_FIND),
                        )?,
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_FIND_REPLACE,
                            "Find and Replace…",
                            true,
                            Some(crate::menu_edit::ACCEL_FIND_REPLACE),
                        )?,
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_FIND_NEXT,
                            "Find Next",
                            true,
                            Some(crate::menu_edit::ACCEL_FIND_NEXT),
                        )?,
                        &MenuItem::with_id(
                            app,
                            crate::menu_edit::ID_FIND_PREV,
                            "Find Previous",
                            true,
                            Some(crate::menu_edit::ACCEL_FIND_PREV),
                        )?,
                    ],
                )?,
                &Submenu::with_items(
                    app,
                    "View",
                    true,
                    &[
                        &MenuItem::with_id(
                            app,
                            ZOOM_RESET,
                            "Actual Size",
                            true,
                            Some(ZOOM_RESET_ACCEL),
                        )?,
                        &MenuItem::with_id(app, ZOOM_IN, "Zoom In", true, Some(ZOOM_IN_ACCEL))?,
                        &MenuItem::with_id(app, ZOOM_OUT, "Zoom Out", true, Some(ZOOM_OUT_ACCEL))?,
                        &PredefinedMenuItem::separator(app)?,
                        &PredefinedMenuItem::fullscreen(app, None)?,
                    ],
                )?,
                &Submenu::with_items(
                    app,
                    "Window",
                    true,
                    &[
                        &PredefinedMenuItem::minimize(app, None)?,
                        &PredefinedMenuItem::maximize(app, None)?,
                        &PredefinedMenuItem::separator(app)?,
                        // ⌥⌘W closes the focused tile (`menu_tile`), so AppKit's auto-inserted Close All alternate (⌥⌘W, `closeAll:`) loses its key; Close Window stays ⌘W.
                        &MenuItem::with_id(
                            app,
                            crate::menu_tile::ID_CLOSE_TILE,
                            "Close Tile",
                            true,
                            Some(crate::menu_tile::ACCEL_CLOSE_TILE),
                        )?,
                        &PredefinedMenuItem::close_window(app, None)?,
                    ],
                )?,
            ],
        )
    }

    #[cfg(target_os = "macos")]
    const ZOOM_RESET: &str = "zoom_reset";
    #[cfg(target_os = "macos")]
    const ZOOM_IN: &str = "zoom_in";
    #[cfg(target_os = "macos")]
    const ZOOM_OUT: &str = "zoom_out";
    #[cfg(target_os = "macos")]
    const ZOOM_RESET_ACCEL: &str = "CmdOrCtrl+0";
    #[cfg(target_os = "macos")]
    const ZOOM_IN_ACCEL: &str = "CmdOrCtrl+=";
    #[cfg(target_os = "macos")]
    const ZOOM_OUT_ACCEL: &str = "CmdOrCtrl+-";

    /// Shared by the tray menu and the app menu (same ids).
    fn on_menu(app: &AppHandle, id: &str) {
        match id {
            "open" => show(app),
            "new" => navigate(app, "/"),
            "knowledge" => navigate(app, "/knowledge"),
            "meeting" => navigate(app, "/meetings/new"),
            "settings" => navigate(app, "/settings/general"),
            "quit" => quit::request(app),
            SHARE_STOP_ALL => crate::share::stop_all(app),
            DESKTOP_VIEWING_STOP => {
                log_err(
                    app.emit("desktop-viewing-stop", ()),
                    "emit desktop-viewing-stop",
                );
            }
            #[cfg(target_os = "macos")]
            crate::menu_tile::ID_CLOSE_TILE => crate::menu_tile::dispatch(app),
            #[cfg(target_os = "macos")]
            ZOOM_IN => {
                crate::desktop_zoom::apply_action_on_focused(app, crate::desktop_zoom::Action::In)
            }
            #[cfg(target_os = "macos")]
            ZOOM_OUT => {
                crate::desktop_zoom::apply_action_on_focused(app, crate::desktop_zoom::Action::Out)
            }
            #[cfg(target_os = "macos")]
            ZOOM_RESET => crate::desktop_zoom::apply_action_on_focused(
                app,
                crate::desktop_zoom::Action::Reset,
            ),
            _ =>
            {
                #[cfg(target_os = "macos")]
                if let Some(action) = crate::menu_edit::Action::from_menu_id(id) {
                    crate::menu_edit::dispatch(app, action);
                }
            }
        }
    }

    fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
        app.get_webview_window("main")
    }

    /// Native background = the page's, so no white frame before first paint (see [`crate::page_background`]).
    /// Not the island: it is transparent. Popouts get theirs from `open_window`; every window re-paints on
    /// `ThemeChanged`.
    pub(crate) fn paint_page_background(win: &WebviewWindow) {
        if win.label() == "island"
            || win.label().starts_with(point::OVERLAY_PREFIX)
            || crate::window_glass::owns_background(win.label())
        {
            return;
        }
        let dark = win.theme().is_ok_and(|t| t == tauri::Theme::Dark);
        log_err(
            win.set_background_color(Some(crate::page_background(dark))),
            "window background",
        );
    }

    fn toggle(app: &AppHandle) {
        match main_window(app) {
            Some(win) if win.is_visible().unwrap_or(false) => log_err(win.hide(), "hide window"),
            _ => show(app),
        }
    }

    pub(crate) fn show(app: &AppHandle) {
        let Some(win) = main_window(app) else {
            return;
        };
        if app.state::<Flags>().position_on_show.swap(false, SeqCst) {
            log_err(win.center(), "centre window");
        }
        log_err(win.show(), "show window");
        island::on_window_shown(&win);
        log_err(win.set_focus(), "focus window");
    }

    /// Show the window and tell the router where to go.
    fn navigate(app: &AppHandle, route: &str) {
        show(app);
        log_err(app.emit("navigate", route), "emit navigate");
    }

    /// 130 D10: `theuth://attention/<id>` · `theuth://c/<session>` · `theuth://new` · `theuth://meetings` (149) from the companion
    /// (or anything else) → [`navigate`]; `theuth://quit` → [`quit::request`]; unknown shapes are logged and dropped. On Windows a cold start
    /// by a link has the URL in argv: the plugin parsed it in its own setup, before this listener existed,
    /// so `get_current()` replays it (macOS delivers `RunEvent::Opened` later and reads `None` here).
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn deep_links(app: &AppHandle) {
        use tauri_plugin_deep_link::DeepLinkExt;
        let handle = app.clone();
        let open = move |urls: Vec<tauri::Url>| {
            for url in urls {
                if is_quit_link(&url) {
                    tracing::info!("deep link: quit requested ({url})");
                    quit::request(&handle);
                    continue;
                }
                match crate::deep_link_route(&url) {
                    Some(route) => navigate(&handle, &route),
                    None => tracing::info!("deep link ignored: {url}"),
                }
            }
        };
        if let Ok(Some(urls)) = app.deep_link().get_current() {
            open(urls);
        }
        app.deep_link().on_open_url(move |event| open(event.urls()));
    }

    /// `theuth://quit`: the companion's tray › Quit theuth — the whole app, one quit (130 W7) → [`quit::request`].
    /// Both companions open this link (163: the Swift one aims it at the running shell; on Windows the
    /// single-instance plugin hands it over). A plain `terminate()` would skip the handshake and its overlay.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    fn is_quit_link(url: &tauri::Url) -> bool {
        url.scheme() == "theuth"
            && url.host_str() == Some("quit")
            && url.path().trim_matches('/').is_empty()
    }

    fn log_err<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) {
        if let Err(e) = r {
            tracing::warn!(error = %e, "{what}");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::is_quit_link;
        use crate::deep_link_route;

        #[cfg(target_os = "macos")]
        #[test]
        fn zoom_accelerators_parse() {
            for accel in [
                super::ZOOM_IN_ACCEL,
                super::ZOOM_OUT_ACCEL,
                super::ZOOM_RESET_ACCEL,
            ] {
                assert!(
                    accel
                        .parse::<tauri_plugin_global_shortcut::Shortcut>()
                        .is_ok(),
                    "failed to parse accelerator: {accel}"
                );
            }
        }

        #[test]
        fn deep_link_routes() {
            let route = |s: &str| deep_link_route(&tauri::Url::parse(s).unwrap());
            assert_eq!(
                route("theuth://attention/ask:abc:1").as_deref(),
                Some("/attention/ask:abc:1")
            );
            assert_eq!(route("theuth://attention").as_deref(), Some("/attention"));
            assert_eq!(route("theuth://activity").as_deref(), Some("/activity"));
            assert_eq!(route("theuth://costs").as_deref(), Some("/costs"));
            assert_eq!(route("theuth://c/s-42/").as_deref(), Some("/c/s-42"));
            assert_eq!(
                route("theuth://sessions/s-42#7").as_deref(),
                Some("/c/s-42")
            );
            assert_eq!(route("theuth://new").as_deref(), Some("/new"));
            assert_eq!(route("theuth://new/extra"), None);
            assert_eq!(route("theuth://meetings").as_deref(), Some("/meetings"));
            assert_eq!(route("theuth://meetings/").as_deref(), Some("/meetings"));
            assert_eq!(
                route("theuth://meetings/abc").as_deref(),
                Some("/meetings/abc")
            );
            assert_eq!(
                route("theuth://meetings/m1@41:12").as_deref(),
                Some("/meetings/m1#t2472000")
            );
            assert_eq!(
                route("theuth://tasks/01a27c87-9437-7405-b967-a26adacec86e").as_deref(),
                Some("/tasks/01a27c87-9437-7405-b967-a26adacec86e")
            );
            assert_eq!(
                route("theuth://decks/d-1#sec-overview").as_deref(),
                Some("/decks/d-1#sec-overview")
            );
            assert_eq!(
                route("theuth://decks/fp7cq2mz9x4kd1rw8tbn3e6hya/editions/41").as_deref(),
                Some("/decks/fp7cq2mz9x4kd1rw8tbn3e6hya/editions/41")
            );
            assert_eq!(
                route("theuth://decks/fp7cq2mz9x4kd1rw8tbn3e6hya/stories/st-8e41c0a2d7@41")
                    .as_deref(),
                Some("/decks/fp7cq2mz9x4kd1rw8tbn3e6hya/stories/st-8e41c0a2d7@41")
            );
            assert_eq!(
                route("theuth://decks/fp7cq2mz9x4kd1rw8tbn3e6hya/stories/st-8e41c0a2d7").as_deref(),
                Some("/decks/fp7cq2mz9x4kd1rw8tbn3e6hya/stories/st-8e41c0a2d7")
            );
            assert_eq!(
                route("theuth://decks/fp7cq2mz9x4kd1rw8tbn3e6hya/items/it-5f0b9e13c2a47d68")
                    .as_deref(),
                Some("/decks/fp7cq2mz9x4kd1rw8tbn3e6hya/items/it-5f0b9e13c2a47d68")
            );
            assert_eq!(route("theuth://decks/d-1/editions/0"), None);
            assert_eq!(route("theuth://decks/d-1/editions/abc"), None);
            assert_eq!(route("theuth://decks/d-1/stories/not-a-story"), None);
            assert_eq!(route("theuth://decks/d-1/items/it-short"), None);
            assert_eq!(
                route("theuth://notes/n-1#blk-9").as_deref(),
                Some("/notes/n-1#blk-9")
            );
            assert_eq!(
                route("theuth://notes/n-1#blk-9?s=0a1b2c3d").as_deref(),
                Some("/notes/n-1#blk-9")
            );
            assert_eq!(
                route("theuth://settings/general").as_deref(),
                Some("/settings/general")
            );
            assert_eq!(
                route("theuth://settings/environments/prod").as_deref(),
                Some("/settings/environments/prod")
            );
            assert_eq!(
                route("theuth://knowledge/ops/dr").as_deref(),
                Some("/knowledge/ops/dr")
            );
            assert_eq!(route("theuth://unknown/x"), None);
            assert_eq!(route("theuth://tasks/a/b/c"), None);
            assert_eq!(route("theuth://tasks/foo..bar"), None);
            assert_eq!(route("https://attention/x"), None);
        }

        #[test]
        fn deep_link_items_and_task_filters() {
            let route = |s: &str| deep_link_route(&tauri::Url::parse(s).unwrap());
            assert_eq!(
                route("theuth://items/I-42").as_deref(),
                Some("/tasks?view=items&item=I-42")
            );
            assert_eq!(
                route("theuth://items/I-42?project=alpha&state=doing&state=blocked&evil=1")
                    .as_deref(),
                Some("/tasks?view=items&item=I-42&project=alpha&state=doing&state=blocked")
            );
            assert_eq!(
                route("theuth://items/I-42?view=items&item=other&project=alpha").as_deref(),
                Some("/tasks?view=items&item=I-42&project=alpha")
            );
            assert_eq!(
                route("theuth://tasks?project=X&state=doing&state=blocked&owner=frontend&include-done=true")
                    .as_deref(),
                Some("/tasks?project=X&state=doing&state=blocked&owner=frontend&include-done=true")
            );
            assert_eq!(
                route("theuth://tasks?project=X&view=items&item=I-9&state=doing&state=blocked&owner=frontend&owner=backend&blocked=true&include-done=true&include-cancelled=true&q=needle&unknown=drop")
                    .as_deref(),
                Some("/tasks?project=X&view=items&item=I-9&state=doing&state=blocked&owner=frontend&owner=backend&blocked=true&include-done=true&include-cancelled=true&q=needle")
            );
            assert_eq!(
                route("theuth://tasks?evil=1&foo=bar").as_deref(),
                Some("/tasks")
            );
        }

        #[test]
        fn deep_link_keeps_the_cell_query() {
            let route = |s: &str| deep_link_route(&tauri::Url::parse(s).unwrap());
            assert_eq!(
                route("theuth://c/s-42?cell=preview-ir-prod1").as_deref(),
                Some("/c/s-42?cell=preview-ir-prod1")
            );
            assert_eq!(
                route("theuth://c/s-42/?cell=2").as_deref(),
                Some("/c/s-42?cell=2")
            );
            assert_eq!(
                route("theuth://c/s-42?x=1&cell=apply").as_deref(),
                Some("/c/s-42?cell=apply")
            );
            assert_eq!(route("theuth://c/s-42?x=1").as_deref(), Some("/c/s-42"));
            assert_eq!(
                route("theuth://c/s-42?cell=a%26b%3D1").as_deref(),
                Some("/c/s-42")
            );
            assert_eq!(route("theuth://c/s-42?cell=").as_deref(), Some("/c/s-42"));
            assert_eq!(route("theuth://c?cell=apply"), None);
            assert_eq!(
                route("theuth://attention/ask:abc:1?cell=x").as_deref(),
                Some("/attention/ask:abc:1")
            );
            assert_eq!(route("theuth://new?cell=x").as_deref(), Some("/new"));
        }

        #[test]
        fn quit_link_is_not_a_route() {
            let url = |s: &str| tauri::Url::parse(s).unwrap();
            assert!(is_quit_link(&url("theuth://quit")));
            assert!(is_quit_link(&url("theuth://quit/")));
            assert!(!is_quit_link(&url("theuth://quit/now")));
            assert!(!is_quit_link(&url("theuth://new")));
            assert!(!is_quit_link(&url("https://quit")));
            assert_eq!(deep_link_route(&url("theuth://quit")), None);
        }
    }
}
