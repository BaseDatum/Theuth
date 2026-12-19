//! KernelStrip (interpreter picker, kernel status dot, cwd, env warning, restart/close controls).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/KernelStrip.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Align, Cursor, Cx, El, LoopSpec, Side, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::session::cells::store;
use crate::theme::{font, radius, text_px, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, button_with, dropdown_menu_item, dropdown_menu_with,
};
use crate::wire::types::{CellsKernelId, CellsScope, KernelPhase, KernelSpec, KernelState, ShellKind};

/// Frozen seam: render the kernel status & control strip for `(lang, session_id)`.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    session_id: &str,
) -> El {
    let scope = store::session_scope(session_id);
    let filter = if lang.trim().is_empty() {
        None
    } else {
        Some(lang)
    };
    view_for_scope(s, cx, key, &scope, filter)
}

/// Render the kernel strip for an arbitrary `CellsScope` (session or note doc), optionally
/// filtered to a language family (`bash`, `python`, etc.).
pub fn view_for_scope(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    scope: &CellsScope,
    lang_filter: Option<&str>,
) -> El {
    let t = tok(cx);
    let sk = store::scope_key(scope);
    let session_id = match scope {
        CellsScope::Session { id } | CellsScope::Doc { id } => id.as_str(),
    };

    // Collect live kernels from `StateReply`, or fall back to frozen `s.session.cells.kernels`
    // fixture entries (used by `s3-scenes` and before the first `CellState` reply arrives).
    let live: Vec<KernelState> = if let Some(slice) = s.session.cells.scopes.get(&sk) {
        store::live_kernels(&slice.kernels)
            .into_iter()
            .filter(|k| matches_lang_filter(k, lang_filter))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let kernels: Vec<KernelState> = if !live.is_empty() {
        live
    } else {
        synthetic_kernels_from_frozen(s, scope, lang_filter)
    };

    if kernels.is_empty() {
        return el().key(format!("{key}-kstrip-empty"));
    }

    // Multi-kernel collapse header (`KernelStrip.tsx`: collapses >1 live kernels behind `N kernels`).
    if kernels.len() > 1 {
        let open_key = format!("{key}:kernels-open");
        let open = s.session.cells.disclosed(&open_key, false);
        let any_busy = kernels
            .iter()
            .any(|k| matches!(k.phase, KernelPhase::Busy | KernelPhase::Starting));
        let ok = open_key.clone();

        let summary_hdr = row()
            .key(format!("{key}-kstrip-multi-hdr"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(10.0)
            .py(4.0)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2.alpha(0.35))
            .child(status_dot(
                cx,
                if any_busy {
                    KernelPhase::Busy
                } else {
                    KernelPhase::Ready
                },
            ))
            .child(
                text(format!("{} kernels", kernels.len()))
                    .font(text_px(11.0, 15.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text(
                    kernels
                        .iter()
                        .map(store::kernel_name)
                        .collect::<Vec<_>>()
                        .join(" · "),
                )
                .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary)
                .truncate()
                .min_w(0.0),
            )
            .child(spacer())
            .child(if open {
                icons::chevron_down(12.0, t.fg_tertiary)
            } else {
                icons::chevron_right(12.0, t.fg_tertiary)
            })
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(ok.clone(), false);
            });

        let mut stack = col()
            .key(format!("{key}-kstrip-multi"))
            .w_full()
            .min_w(0.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .fill(t.bg_layer_1.alpha(0.75))
            .child(summary_hdr);

        if open {
            for (idx, k) in kernels.iter().enumerate() {
                stack = stack.child(view_kernel_row(
                    s,
                    cx,
                    &format!("{key}-k-{idx}"),
                    session_id,
                    k,
                ));
            }
        }
        return stack;
    }

    col()
        .key(format!("{key}-kstrip-single"))
        .w_full()
        .min_w(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.75))
        .child(view_kernel_row(
            s,
            cx,
            &format!("{key}-k-0"),
            session_id,
            &kernels[0],
        ))
}

fn view_kernel_row(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    session_id: &str,
    k: &KernelState,
) -> El {
    let t = tok(cx);
    let phase_label = match k.phase {
        KernelPhase::Ready => "idle",
        KernelPhase::Busy => "busy",
        KernelPhase::Starting => "starting",
        KernelPhase::Dead => "dead",
        KernelPhase::Closed => "closed",
    };
    let lang_family = kernel_family(k);
    let override_key = format!("{session_id}:{lang_family}");
    let display_label = s
        .session
        .cells
        .interpreter_override
        .get(&override_key)
        .cloned()
        .unwrap_or_else(|| store::kernel_name(k));

    let cwd_str = k.cwd.as_deref().unwrap_or(".");
    let interp_cache_key = format!("{cwd_str}|");
    let interp_menu_key = format!("{key}:interp-menu");
    let interp_open = s.ui.is_open(&interp_menu_key);

    // Interpreter selector dropdown (`CellInterpreters`).
    let cwd_fetch = cwd_str.to_string();
    let imk = interp_menu_key.clone();
    let interp_trigger = row()
        .key(format!("{key}-interp-trig"))
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2.alpha(0.6))
        .child(
            text(display_label.clone())
                .font(text_px(11.0, 15.0, weight::MEDIUM).family(font::MONO))
                .color(t.fg_primary)
                .truncate()
                .max_w(180.0),
        )
        .child(icons::chevron_down(11.0, t.fg_tertiary))
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let now_open = s.ui.toggle(&imk);
            if now_open {
                store::fetch_interpreters(s, cwd_fetch.clone(), None);
            }
        });

    let mut interp_entries: Vec<DropdownEntry> = Vec::new();
    if let Some(cache) = s.session.cells.interpreters.get(&interp_cache_key) {
        if cache.loading {
            interp_entries.push(DropdownEntry::Label("Loading interpreters…".to_string(), false));
        } else if cache.items.is_empty() {
            interp_entries.push(DropdownEntry::Label("No other interpreters found".to_string(), false));
        } else {
            interp_entries.push(DropdownEntry::Label("Select interpreter".to_string(), false));
            for (idx, item) in cache.items.iter().enumerate() {
                let label = store::interpreter_text(item);
                let selected = s
                    .session
                    .cells
                    .interpreter_override
                    .get(&override_key)
                    .map(|v| v == &label)
                    .unwrap_or(item.auto);
                let ov_key = override_key.clone();
                let lbl_clone = label.clone();
                let mut props = DropdownMenuItemProps::default();
                if selected {
                    props = props.trailing(icons::check(12.0, t.fg_accent));
                }
                if !item.why.is_empty() {
                    props = props.shortcut(item.why.clone());
                }
                interp_entries.push(DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &interp_menu_key,
                    format!("interp-{idx}"),
                    label,
                    props,
                    move |s: &mut State, _tx: &mut Tx| {
                        s.session
                            .cells
                            .interpreter_override
                            .insert(ov_key.clone(), lbl_clone.clone());
                        s.new_chat.status_notice =
                            Some(format!("Interpreter set to {lbl_clone}"));
                    },
                )));
            }
        }
    } else {
        interp_entries.push(DropdownEntry::Label(
            format!("Active: {display_label}"),
            false,
        ));
    }

    let interp_picker = dropdown_menu_with(
        cx,
        interp_menu_key.clone(),
        interp_open,
        interp_trigger,
        interp_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .min_width(200.0)
            .wire_trigger_toggle(false)
            .a11y_label("Interpreter selector"),
    );

    // Overflow `⋯` menu (`Refresh environment`, `Copy cwd`).
    let more_key = format!("{key}:k-more");
    let more_open = s.ui.is_open(&more_key);
    let scope_for_env = k.id.scope.clone();
    let cwd_copy = k.cwd.clone().unwrap_or_default();
    let more_trigger = button_with(
        cx,
        icons::more_horizontal(13.0, t.fg_tertiary),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("{key}-more-btn"))
            .a11y_label("Kernel options"),
    );

    let mut more_entries = vec![DropdownEntry::Item(dropdown_menu_item(
        cx,
        &more_key,
        "refresh-env",
        "Refresh environment",
        DropdownMenuItemProps::default().icon(icons::refresh_cw(13.0, t.fg_secondary)),
        move |s: &mut State, _tx: &mut Tx| {
            store::refresh_env(s, Some(scope_for_env.clone()));
        },
    ))];
    if !cwd_copy.is_empty() {
        more_entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &more_key,
            "copy-cwd",
            "Copy working directory",
            DropdownMenuItemProps::default().icon(icons::copy(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                tx.copy(cwd_copy.clone());
                s.new_chat.status_notice = Some("Copied working directory".to_string());
            },
        )));
    }
    let more_menu = dropdown_menu_with(
        cx,
        more_key,
        more_open,
        more_trigger,
        more_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(172.0)
            .a11y_label("Kernel menu"),
    );

    let kid_restart = k.id.clone();
    let kid_close = k.id.clone();

    let mut r = row()
        .key(format!("{key}-row"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(4.0)
        .child(status_dot(cx, k.phase))
        .child(interp_picker)
        .child(
            text("·")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary.alpha(0.55))
                .shrink_by(0.0),
        )
        .child(
            text(phase_label)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(match k.phase {
                    KernelPhase::Busy | KernelPhase::Starting => t.fg_accent,
                    KernelPhase::Dead => t.status_danger_fg,
                    _ => t.fg_tertiary,
                })
                .shrink_by(0.0),
        );

    if let Some(cwd) = &k.cwd {
        if !cwd.is_empty() {
            r = r
                .child(
                    text("·")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary.alpha(0.55))
                        .shrink_by(0.0),
                )
                .child(
                    text(store::middle_ellipsis(cwd, 34))
                        .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_tertiary)
                        .truncate()
                        .min_w(0.0),
                );
        }
    }

    if let Some(warn) = &k.env_warning {
        let scope_w = k.id.scope.clone();
        r = r.child(
            button_with(
                cx,
                vec![
                    icons::alert_triangle(11.0, t.status_warning_fg),
                    text(warn.clone())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_warning_fg)
                        .truncate()
                        .max_w(220.0),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-env-warn"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::refresh_env(s, Some(scope_w.clone()));
            }),
        );
    }

    r = r
        .child(spacer())
        .child(
            button_with(
                cx,
                vec![
                    icons::rotate_ccw(11.0, t.fg_secondary),
                    text("Restart")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-restart"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::restart_kernel(s, kid_restart.clone());
            }),
        )
        .child(
            button_with(
                cx,
                vec![
                    icons::x(11.0, t.fg_tertiary),
                    text("Close")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-close"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::close_kernel(s, kid_close.clone());
            }),
        )
        .child(more_menu);

    r
}

fn status_dot(cx: &Cx<State>, phase: KernelPhase) -> El {
    let t = tok(cx);
    let color = match phase {
        KernelPhase::Ready => t.status_success_fg,
        KernelPhase::Busy | KernelPhase::Starting => t.fg_accent,
        KernelPhase::Dead => t.status_danger_fg,
        KernelPhase::Closed => t.fg_tertiary,
    };
    let dot = el()
        .w(6.0)
        .h(6.0)
        .radius(radius::FULL)
        .fill(color)
        .shrink_by(0.0);
    if matches!(phase, KernelPhase::Busy | KernelPhase::Starting) {
        dot.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0))
    } else {
        dot
    }
}

fn kernel_family(k: &KernelState) -> &'static str {
    match &k.id.spec {
        KernelSpec::Shell { kind, .. } => match kind {
            ShellKind::Bash => "bash",
            ShellKind::Zsh => "zsh",
            ShellKind::Sh => "sh",
            ShellKind::Pwsh => "pwsh",
        },
        KernelSpec::Python { .. } => "python",
        KernelSpec::Monty => "monty",
    }
}

fn matches_lang_filter(k: &KernelState, filter: Option<&str>) -> bool {
    let Some(f) = filter else { return true };
    let target = store::lang_of(f);
    match target {
        Some(store::Lang::Bash) => {
            matches!(k.id.spec, KernelSpec::Shell { kind: ShellKind::Bash, .. })
        }
        Some(store::Lang::Zsh) => {
            matches!(k.id.spec, KernelSpec::Shell { kind: ShellKind::Zsh, .. })
        }
        Some(store::Lang::Sh) => {
            matches!(k.id.spec, KernelSpec::Shell { kind: ShellKind::Sh, .. })
        }
        Some(store::Lang::Pwsh) => {
            matches!(k.id.spec, KernelSpec::Shell { kind: ShellKind::Pwsh, .. })
        }
        Some(store::Lang::Python) => {
            matches!(k.id.spec, KernelSpec::Python { .. } | KernelSpec::Monty)
        }
        Some(store::Lang::Monty) => matches!(k.id.spec, KernelSpec::Monty),
        None => true,
    }
}

/// Build displayable `KernelState` entries from the frozen `s.session.cells.kernels` map so
/// `s3-scenes` fixtures and pre-hydration renders show live kernel strips with full fidelity.
fn synthetic_kernels_from_frozen(
    s: &State,
    scope: &CellsScope,
    lang_filter: Option<&str>,
) -> Vec<KernelState> {
    let mut out = Vec::new();
    for (k_name, status_str) in &s.session.cells.kernels {
        let lower = k_name.to_ascii_lowercase();
        let spec = if lower.contains("python") || lower == "py" {
            KernelSpec::Python {
                path: "/usr/bin/python3".to_string(),
            }
        } else if lower.contains("monty") {
            KernelSpec::Monty
        } else if lower.contains("zsh") {
            KernelSpec::Shell {
                kind: ShellKind::Zsh,
                path: "/bin/zsh".to_string(),
            }
        } else if lower.contains("pwsh") {
            KernelSpec::Shell {
                kind: ShellKind::Pwsh,
                path: "pwsh".to_string(),
            }
        } else if lower == "sh" {
            KernelSpec::Shell {
                kind: ShellKind::Sh,
                path: "/bin/sh".to_string(),
            }
        } else {
            KernelSpec::Shell {
                kind: ShellKind::Bash,
                path: "/bin/bash".to_string(),
            }
        };

        let phase = match status_str.to_ascii_lowercase().as_str() {
            "busy" | "running" => KernelPhase::Busy,
            "starting" => KernelPhase::Starting,
            "dead" | "error" | "failed" => KernelPhase::Dead,
            "closed" => KernelPhase::Closed,
            _ => KernelPhase::Ready,
        };
        if phase == KernelPhase::Closed {
            continue;
        }
        let ks = KernelState {
            cwd: None,
            env_warning: None,
            id: CellsKernelId {
                instance: 0,
                scope: scope.clone(),
                spec,
            },
            label: k_name.clone(),
            phase,
        };
        if matches_lang_filter(&ks, lang_filter) {
            out.push(ks);
        }
    }
    out
}
