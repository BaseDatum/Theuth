//! Port of `crates/desktop/ui/src/components/chat/WebFrame.tsx` (333 lines):
//! embedded web-view tile chrome with 52 px toolbar (`SidebarToggle` when first, Back/Forward/Reload
//! with sideways `Side::Left` tooltips, URL bar / OAuth lock indicator, Open in browser, Popout,
//! Close), optional 36 px `AgentBar` with `theta_glyph` + Stop (`AnswerWebViewCall`), and the
//! quiet / signed-in / native-host body face.

use rune::{Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::{State, TITLEBAR_HEIGHT};
use crate::icons;
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::pickers::harness_glyph::theta_glyph;
use crate::new_chat::sidebar_toggle::sidebar_toggle_icon;
use crate::panes::lib_panes;
use crate::panes::lib_popout;
use crate::panes::popout_button;
use crate::panes::web_native_frame;
use crate::panes::{PopoutTarget, WebViewEntry};
use crate::theme::{radius, text_base, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, TooltipOptions, button, tooltip_with};
use crate::wire::methods::AnswerWebViewCall;
use crate::wire::types::WebViewCallAnswer;

/// Normalize a URL for external opening; returns `Some` only for `http://` or `https://`.
pub fn http_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Some(trimmed)
    } else {
        None
    }
}

/// Extract host (without port/path) from an HTTP(S) URL for display.
pub fn host_of(raw: &str) -> Option<&str> {
    let rest = raw
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split('@').next_back().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if host.is_empty() { None } else { Some(host) }
}

/// Heuristic matching `WebFrame.tsx`: detect OAuth / sign-in flows where the URL bar collapses
/// to a compact lock + title indicator.
pub fn is_signin_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("/oauth")
        || lower.contains("accounts.google.")
        || lower.contains("login.microsoftonline.")
        || lower.contains("github.com/login")
        || lower.contains("/authorize?")
}

/// Answer an active agent web-view call (e.g. user clicked Stop in `AgentBar` or cancelled navigation).
pub fn cancel_agent_call(s: &mut State, call_id: String, session_id: Option<String>) {
    let answer = WebViewCallAnswer::Failed {
        reason: "Stopped by user".into(),
    };
    s.rpc
        .call::<AnswerWebViewCall>((call_id, answer, session_id), |_s, _res, _tx| {});
}

/// Render a `WebFrame` hosted inside a Trellis pane (`WebFrame.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, web_id: &str, is_first_panel: bool) -> El {
    let alone = lib_popout::is_popout_window(cx);
    match s.panes.web_views.get(web_id) {
        Some(entry) => view_entry(s, cx, entry, is_first_panel, alone),
        None => view_closed(cx, web_id),
    }
}

/// Render a popped-out `WebFrame` inside its dedicated secondary window (`alone = true`).
pub fn view_popped(
    s: &State,
    cx: &mut Cx<State>,
    web_id: &str,
    fallback_url: &str,
    fallback_title: &str,
) -> El {
    if let Some(entry) = s.panes.web_views.get(web_id) {
        return view_entry(s, cx, entry, true, true);
    }
    let synthetic = WebViewEntry {
        id: web_id.to_string(),
        session: String::new(),
        url: fallback_url.to_string(),
        title: fallback_title.to_string(),
        loading: false,
        can_go_back: false,
        can_go_forward: false,
    };
    view_entry(s, cx, &synthetic, true, true)
}

fn view_closed(cx: &mut Cx<State>, web_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("web/{web_id}/closed"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .center()
        .padding(24.0)
        .fill(t.background)
        .child(
            text("This web view is closed.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        )
}

fn view_entry(
    s: &State,
    cx: &mut Cx<State>,
    entry: &WebViewEntry,
    is_first_panel: bool,
    alone: bool,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let web_id = entry.id.clone();
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    let show_sidebar_toggle = is_first_panel
        && !alone
        && header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail);

    let pad_left = if alone {
        #[cfg(target_os = "macos")]
        {
            cx.chrome_insets().leading.max(80.0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            cx.chrome_insets().leading.max(12.0)
        }
    } else if is_first_panel {
        let base = corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            false,
            true,
        );
        cx.chrome_insets().leading.max(base)
    } else {
        8.0
    };

    let side_tip = TooltipOptions::default().side(Side::Left);

    let mut toolbar = row()
        .key(format!("web/{web_id}/toolbar"))
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .shrink_by(0.0)
        .pl(pad_left)
        .pr(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.background);

    if show_sidebar_toggle {
        let toggle = el()
            .key(format!("web/{web_id}/sidebar-toggle"))
            .role("button")
            .label("Open sidebar")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(|s: &mut State, tx: &mut Tx| {
                crate::sidebar::toggle(s, tx);
            })
            .child(sidebar_toggle_icon(true, 18.0, t.fg_secondary).group_color(t.foreground));
        toolbar = toolbar.child(tooltip_with(toggle, "Open sidebar", side_tip.clone()));
    }

    // Back / Forward / Reload navigation controls
    let back_id = web_id.clone();
    toolbar = toolbar.child(nav_icon_button(
        cx,
        format!("web/{web_id}/back"),
        "Back",
        icons::arrow_left(16.0, t.fg_secondary).group_color(t.foreground),
        !entry.can_go_back,
        side_tip.clone(),
        move |s: &mut State, _tx: &mut Tx| {
            if let Some(w) = s.panes.web_views.get_mut(&back_id) {
                w.loading = true;
            }
        },
    ));

    let fwd_id = web_id.clone();
    toolbar = toolbar.child(nav_icon_button(
        cx,
        format!("web/{web_id}/forward"),
        "Forward",
        icons::arrow_right(16.0, t.fg_secondary).group_color(t.foreground),
        !entry.can_go_forward,
        side_tip.clone(),
        move |s: &mut State, _tx: &mut Tx| {
            if let Some(w) = s.panes.web_views.get_mut(&fwd_id) {
                w.loading = true;
            }
        },
    ));

    let reload_id = web_id.clone();
    let reload_icon = if entry.loading {
        icons::x(16.0, t.fg_secondary).group_color(t.foreground)
    } else {
        icons::rotate_cw(15.0, t.fg_secondary).group_color(t.foreground)
    };
    let reload_label = if entry.loading { "Stop" } else { "Reload" };
    toolbar = toolbar.child(nav_icon_button(
        cx,
        format!("web/{web_id}/reload"),
        reload_label,
        reload_icon,
        false,
        side_tip.clone(),
        move |s: &mut State, _tx: &mut Tx| {
            if let Some(w) = s.panes.web_views.get_mut(&reload_id) {
                w.loading = !w.loading;
            }
        },
    ));

    // Center URL bar / OAuth title display (carries window_drag on non-interactive chrome)
    let is_https = entry.url.starts_with("https://");
    let display_title = if !entry.title.trim().is_empty() {
        entry.title.clone()
    } else if let Some(host) = host_of(&entry.url) {
        host.to_string()
    } else {
        "Web view".to_string()
    };

    let url_bar = if is_signin_url(&entry.url) {
        row()
            .key(format!("web/{web_id}/oauth-bar"))
            .grow(1.0)
            .min_w(0.0)
            .h(32.0)
            .px(10.0)
            .gap(6.0)
            .items_center()
            .window_drag()
            .child(icons::lock(13.0, t.status_success_fg))
            .child(
                text(display_title.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
    } else {
        let url_text = if entry.url.trim().is_empty() {
            display_title.clone()
        } else {
            entry.url.clone()
        };
        let mut bar = row()
            .key(format!("web/{web_id}/url-bar"))
            .grow(1.0)
            .min_w(0.0)
            .h(32.0)
            .px(10.0)
            .gap(6.0)
            .radius(radius::MD)
            .fill(t.muted.alpha(0.55))
            .border(1.0, t.border_subtle)
            .items_center()
            .window_drag();
        if is_https {
            bar = bar.child(icons::lock(12.0, t.fg_tertiary));
        } else {
            bar = bar.child(icons::globe(12.0, t.fg_tertiary));
        }
        bar.child(
            text(url_text)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
    };
    toolbar = toolbar.child(url_bar);

    // Open in external browser
    if let Some(ext_url) = http_url(&entry.url) {
        let open_target = ext_url.to_string();
        toolbar = toolbar.child(nav_icon_button(
            cx,
            format!("web/{web_id}/open-external"),
            "Open in browser",
            icons::external_link(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            side_tip.clone(),
            move |_s: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&open_target);
            },
        ));
    }

    // Popout & Close (hidden when alone in a secondary pop-out window)
    if !alone && lib_popout::can_popout() {
        toolbar = toolbar.child(popout_button::view_with_close(
            s,
            cx,
            format!("web/{web_id}/popout"),
            PopoutTarget::Web {
                id: web_id.clone(),
                url: entry.url.clone(),
                title: entry.title.clone(),
            },
            Some(format!("web:{web_id}")),
        ));
    }

    if !alone {
        let close_id = web_id.clone();
        toolbar = toolbar.child(nav_icon_button(
            cx,
            format!("web/{web_id}/close"),
            "Close",
            icons::x(16.0, t.fg_secondary).group_color(t.foreground),
            false,
            side_tip,
            move |s: &mut State, _tx: &mut Tx| {
                web_native_frame::clear_native_frame(&close_id);
                lib_panes::close_web(s, &close_id);
            },
        ));
    }

    let agent_active_key = format!("web/{web_id}/agent-active");
    let signed_in_key = format!("web/{web_id}/signed-in");
    let show_agent_bar = s.ui.is_open(&agent_active_key);
    let show_signed_in = s.ui.is_open(&signed_in_key);

    let mut frame = col()
        .key(format!("web/{web_id}/frame"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.background)
        .child(toolbar);

    if show_agent_bar {
        frame = frame.child(agent_bar(cx, &web_id, entry.session.clone()));
    }

    let body = if show_signed_in {
        signed_in_face(cx, &web_id, &display_title, alone)
    } else {
        quiet_face(cx, entry, &display_title)
    };

    frame.child(
        col()
            .key(format!("web/{web_id}/body"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
            .child(body),
    )
}

/// 36 px strip rendered directly beneath the toolbar while an agent is driving the web view.
fn agent_bar(cx: &mut Cx<State>, web_id: &str, session_id: String) -> El {
    let t = tok(cx);
    let stop_key = format!("web/{web_id}/agent-active");
    let stop_id = web_id.to_string();
    let sess = if session_id.is_empty() {
        None
    } else {
        Some(session_id)
    };

    row()
        .key(format!("web/{web_id}/agent-bar"))
        .w_full()
        .h(36.0)
        .shrink_by(0.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .fill(t.status_info_bg)
        .child(theta_glyph(14.0, t.status_info_fg))
        .child(
            text("Agent is interacting with this page")
                .font(text_xs(weight::MEDIUM))
                .color(t.status_info_fg)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            button(cx, "Stop", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("web/{web_id}/agent-stop"))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.ui.close(&stop_key);
                    cancel_agent_call(s, stop_id.clone(), sess.clone());
                }),
        )
}

/// Signed-in confirmation face (`SignedInFace` in `WebFrame.tsx`).
fn signed_in_face(cx: &mut Cx<State>, web_id: &str, title: &str, alone: bool) -> El {
    let t = tok(cx);
    let close_id = web_id.to_string();
    col()
        .key(format!("web/{web_id}/signed-in"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .gap(12.0)
        .child(icons::check_circle_2(28.0, t.status_success_fg))
        .child(
            text(format!("Signed in to {title}"))
                .font(text_base(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            text("You can close this tab and return to your conversation.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
        .child(
            button(cx, "Done", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("web/{web_id}/signed-in-done"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if alone {
                        tx.close_window();
                    } else {
                        web_native_frame::clear_native_frame(&close_id);
                        lib_panes::close_web(s, &close_id);
                    }
                }),
        )
}

/// Quiet / placeholder native-webview face (`QuietFace` in `WebFrame.tsx`).
fn quiet_face(cx: &mut Cx<State>, entry: &WebViewEntry, display_title: &str) -> El {
    let t = tok(cx);
    let web_id = entry.id.clone();

    let mut card = col()
        .key(format!("web/{web_id}/quiet-card"))
        .w(420.0)
        .max_w_full()
        .padding(24.0)
        .gap(12.0)
        .radius(t.radius)
        .fill(t.card)
        .border(1.0, t.border)
        .items_center()
        .child(
            el().size(40.0, 40.0)
                .radius(radius::FULL)
                .fill(t.muted)
                .center()
                .child(icons::globe(20.0, t.fg_secondary)),
        )
        .child(
            text(display_title)
                .font(text_base(weight::SEMIBOLD))
                .color(t.foreground)
                .truncate()
                .max_w_full(),
        );

    if !entry.url.trim().is_empty() {
        card = card.child(
            text(entry.url.clone())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    card = card.child(
        text(if entry.loading {
            "Loading page…"
        } else {
            "Embedded native web views are bridged by the desktop host. Open this URL in your system browser or inspect it from a pop-out window."
        })
        .font(text_sm(weight::NORMAL))
        .color(t.fg_secondary)
        .w_full()
        .wrap(),
    );

    let mut actions = row().gap(8.0).items_center().mt(4.0);
    if let Some(ext_url) = http_url(&entry.url) {
        let open_target = ext_url.to_string();
        actions = actions.child(
            button(cx, "Open in browser", ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("web/{web_id}/quiet-open"))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&open_target);
                }),
        );
    }

    let copy_url = entry.url.clone();
    if !copy_url.trim().is_empty() {
        actions = actions.child(
            button(cx, "Copy URL", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("web/{web_id}/quiet-copy"))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.copy(copy_url.clone());
                }),
        );
    }

    card = card.child(actions);

    col()
        .key(format!("web/{web_id}/quiet"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .child(card)
}

fn nav_icon_button(
    cx: &mut Cx<State>,
    key: String,
    label: &'static str,
    icon: El,
    disabled: bool,
    tip_opts: TooltipOptions,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let mut btn = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(!disabled)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .size(32.0, 32.0)
        .shrink_by(0.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .child(icon);

    if disabled {
        btn = btn.opacity(0.4);
    } else {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(on_press);
    }

    tooltip_with(btn, label, tip_opts)
}
