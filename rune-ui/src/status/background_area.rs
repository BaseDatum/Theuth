//! Folded Horizon background tray above the session composer.
//!
//! Renders the compact horizontal tic-tac dash/pill bar (`SubagentStrip` on the left,
//! center grabber pill, `TrayItems` + `DocsTray` + `LinksTray` on the right) and expands
//! smoothly (`320 ms` Folded Horizon tween) into the floating multi-card `BackgroundCard`
//! drawer (Todos, Subagents, Jobs, Terminals, Artifacts & Tiles, Docs, Links).
//!
//! Ported from:
//! - `crates/desktop/ui/src/components/chat/BackgroundArea.tsx`
//! - `crates/desktop/ui/src/components/chat/BackgroundCard.tsx`
//! - `crates/desktop/ui/src/components/chat/background.ts`

use std::cell::Cell;
use std::time::Duration;

use rune::{
    Cursor, Cx, Drag, El, Phase, ScrollSpec, Tx, col, el, row, spacer, text,
};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::TodoItem;
use crate::status::{TrayPillItem, composer_pills, held_strip, subagent_strip, tray_items};
use crate::theme::{text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::apply_shadow_md;

/// Duration of the Folded Horizon expand/collapse animation (320 ms, matching `styles.css`).
pub const HORIZON_DURATION_SECS: f32 = 0.320;

thread_local! {
    static LAST_POLL_SECS: Cell<f64> = const { Cell::new(0.0) };
    static LAST_DEADLINE_SEC: Cell<u64> = const { Cell::new(0) };
}

/// Format an upcoming scheduled/reminder fire timestamp relative to `now` (`background.ts`).
pub fn countdown(fires_at_ms: u64, now: u64) -> String {
    if fires_at_ms <= now {
        return "now".to_string();
    }
    let secs = (fires_at_ms - now) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Smooth ease-out-cubic curve matching `cubic-bezier(0.22, 1, 0.36, 1)`.
fn ease_out_cubic(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

/// Drive the `320 ms` Folded Horizon drawer tween and 1 Hz held-message deadline ticks.
/// Arms `STATUS_HORIZON` (16 ms) and `STATUS_HELD_DEADLINE` (1 s) keyed wakes ONLY while
/// their animations or deadlines are active, cancelling each immediately when settled.
/// Returns `true` ONLY when a visible animation or countdown value actually changed.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let prev = LAST_POLL_SECS.with(|c| {
        let p = c.get();
        c.set(now);
        p
    });
    let dt = if prev <= 0.0 || now <= prev {
        1.0 / 60.0
    } else {
        ((now - prev) as f32).min(0.1)
    };
    let step = if rune::is_headless() {
        1.0
    } else {
        dt / HORIZON_DURATION_SECS
    };

    let mut changed = false;
    let mut horizon_animating = false;
    for tray in s.status.trays.values_mut() {
        let target = if tray.horizon_open { 1.0_f32 } else { 0.0_f32 };
        let diff = target - tray.horizon_anim;
        if diff.abs() > 1e-4 {
            if diff.abs() <= step {
                tray.horizon_anim = target;
            } else {
                tray.horizon_anim += diff.signum() * step;
            }
            changed = true;
            if (target - tray.horizon_anim).abs() > 1e-4 {
                horizon_animating = true;
            }
        } else if tray.horizon_anim != target {
            tray.horizon_anim = target;
            changed = true;
        }
    }

    if horizon_animating && !rune::is_headless() {
        tx.wake_after_key(
            crate::bg::wake_keys::STATUS_HORIZON,
            Duration::from_millis(16),
        );
    } else {
        LAST_POLL_SECS.with(|c| c.set(0.0));
        tx.cancel_wake(crate::bg::wake_keys::STATUS_HORIZON);
    }

    // 1 Hz countdown refresh only while a held message has an active future deadline.
    let now_u64 = now_ms();
    if held_strip::has_active_deadlines(s, now_u64) {
        let sec = now_u64 / 1000;
        let prev_sec = LAST_DEADLINE_SEC.with(|c| {
            let p = c.get();
            if p != sec {
                c.set(sec);
            }
            p
        });
        if prev_sec != sec {
            changed = true;
        }
        if !rune::is_headless() {
            tx.wake_after_key(
                crate::bg::wake_keys::STATUS_HELD_DEADLINE,
                Duration::from_secs(1),
            );
        }
    } else {
        tx.cancel_wake(crate::bg::wake_keys::STATUS_HELD_DEADLINE);
    }

    changed
}

// ---------------------------------------------------------------------------
// BackgroundCard.tsx — body-before-header floating card (`.tray-float`)
// ---------------------------------------------------------------------------

/// Render one floating card inside the Folded Horizon drawer (`BackgroundCard.tsx`).
/// The card uses the `.tray-float` surface (`card/94`, subtle border, `rounded-xl`, medium shadow)
/// with the body positioned above the category header bar so cards unfold upward from the composer.
pub fn background_card(
    s: &State,
    cx: &Cx<State>,
    key: String,
    category: &str,
    title: &str,
    summary: &str,
    body: El,
) -> El {
    let t = tok(cx);
    let collapsed = s.status.collapsed_tray_cards.contains(category);
    let cat_owned = category.to_string();
    let header = row()
        .key(format!("{key}/hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(7.0)
        .border_sides(
            if collapsed {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                [1.0, 0.0, 0.0, 0.0]
            },
            t.border_subtle,
        )
        .hover_fill(t.bg_layer_2.alpha(0.55))
        .role("button")
        .expanded(!collapsed)
        .label(format!(
            "{} {title}",
            if collapsed { "Expand" } else { "Collapse" }
        ))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(tray_items::category_mark(cx, category))
        .child(
            text(title.to_string())
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(spacer())
        .child(
            text(summary.to_string())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(if collapsed {
            icons::chevron_up(12.0, t.fg_tertiary)
        } else {
            icons::chevron_down(12.0, t.fg_tertiary)
        })
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            if !st.status.collapsed_tray_cards.remove(&cat_owned) {
                st.status.collapsed_tray_cards.insert(cat_owned.clone());
            }
            crate::sidebar::prefs::save_state(st);
        });

    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(12.0)
        .fill(t.card.alpha(0.94))
        .border(1.0, t.border_subtle)
        .clip_rounded(12.0);
    if !collapsed {
        card = card.child(col().w_full().min_w(0.0).padding(6.0).child(body));
    }
    card = card.child(header);

    apply_shadow_md(card)
}

fn view_todos_card_body(cx: &Cx<State>, session_id: &str, todos: &[TodoItem]) -> El {
    let t = tok(cx);
    let mut list = col().w_full().min_w(0.0).gap(3.0);
    for todo in todos {
        let st = todo.status.to_ascii_lowercase();
        let done = st == "completed" || st == "done";
        let in_prog = st == "in_progress" || st == "running";
        let mark_col = if done {
            t.status_success_fg
        } else if in_prog {
            t.project_sand
        } else {
            t.fg_tertiary
        };
        list = list.child(
            row()
                .key(format!("status/todo-row/{session_id}/{}", todo.id))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .child(if done {
                    icons::check(12.0, mark_col)
                } else {
                    el().size(7.0, 7.0)
                        .radius(999.0)
                        .fill(mark_col)
                        .a11y_hidden()
                })
                .child(
                    text(todo.content.clone())
                        .font(text_xs(if in_prog {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(if done { t.fg_tertiary } else { t.fg_primary })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    list
}

fn is_job_item(item: &TrayPillItem) -> bool {
    matches!(
        item.kind.to_ascii_lowercase().as_str(),
        "jobs" | "job" | "schedule" | "schedules" | "reminders" | "reminder"
    )
}

fn is_terminal_item(item: &TrayPillItem) -> bool {
    matches!(
        item.kind.to_ascii_lowercase().as_str(),
        "terminals" | "terminal" | "pty"
    )
}

fn build_drawer_cards(s: &State, cx: &mut Cx<State>, session_id: &str) -> Vec<El> {
    let mut cards = Vec::new();
    let tray = s.status.trays.get(session_id);
    let todos = s
        .session
        .slices
        .get(session_id)
        .map(|sl| sl.todos.as_slice())
        .unwrap_or(&[]);

    if !todos.is_empty() {
        let done = todos
            .iter()
            .filter(|td| {
                let st = td.status.to_ascii_lowercase();
                st == "completed" || st == "done"
            })
            .count();
        let summary = format!("{done}/{}", todos.len());
        let body = if s.status.collapsed_tray_cards.contains("todos") {
            el()
        } else {
            view_todos_card_body(cx, session_id, todos)
        };
        cards.push(background_card(
            s,
            cx,
            format!("status/card/todos/{session_id}"),
            "todos",
            "Todos",
            &summary,
            body,
        ));
    }

    if let Some(tr) = tray {
        // Jobs card
        let jobs: Vec<&TrayPillItem> = tr.tray_items.iter().filter(|i| is_job_item(i)).collect();
        if !jobs.is_empty() {
            let running = jobs.iter().filter(|j| j.running).count();
            let summary = if running > 0 {
                format!("{running} running · {}", jobs.len())
            } else {
                format!("{}", jobs.len())
            };
            let body = if s.status.collapsed_tray_cards.contains("jobs") {
                el()
            } else {
                let mut body = col().w_full().min_w(0.0).gap(2.0);
                for item in jobs {
                    body = body.child(tray_items::view_tray_item_row(cx, session_id, item));
                }
                body
            };
            cards.push(background_card(
                s,
                cx,
                format!("status/card/jobs/{session_id}"),
                "jobs",
                "Jobs",
                &summary,
                body,
            ));
        }

        // Terminals card
        let terms: Vec<&TrayPillItem> = tr
            .tray_items
            .iter()
            .filter(|i| is_terminal_item(i))
            .collect();
        if !terms.is_empty() {
            let running = terms.iter().filter(|j| j.running).count();
            let summary = if running > 0 {
                format!("{running} active")
            } else {
                format!("{}", terms.len())
            };
            let body = if s.status.collapsed_tray_cards.contains("terminals") {
                el()
            } else {
                let mut body = col().w_full().min_w(0.0).gap(2.0);
                for item in terms {
                    body = body.child(tray_items::view_tray_item_row(cx, session_id, item));
                }
                body
            };
            cards.push(background_card(
                s,
                cx,
                format!("status/card/terminals/{session_id}"),
                "terminals",
                "Terminals",
                &summary,
                body,
            ));
        }

        // Artifacts & other tiles card
        let others: Vec<&TrayPillItem> = tr
            .tray_items
            .iter()
            .filter(|i| !is_job_item(i) && !is_terminal_item(i))
            .collect();
        if !others.is_empty() {
            let summary = format!("{}", others.len());
            let body = if s.status.collapsed_tray_cards.contains("artifacts") {
                el()
            } else {
                let mut body = col().w_full().min_w(0.0).gap(2.0);
                for item in others {
                    body = body.child(tray_items::view_tray_item_row(cx, session_id, item));
                }
                body
            };
            cards.push(background_card(
                s,
                cx,
                format!("status/card/artifacts/{session_id}"),
                "artifacts",
                "Artifacts & Tiles",
                &summary,
                body,
            ));
        }

        // Subagents card
        if !tr.subagents.is_empty() {
            let running = tr.subagents.iter().filter(|p| p.running).count();
            let summary = if running > 0 {
                format!("{running} running · {}", tr.subagents.len())
            } else {
                format!("{}", tr.subagents.len())
            };
            let body = if s.status.collapsed_tray_cards.contains("subagents") {
                el()
            } else {
                subagent_strip::view_card_body(s, cx, session_id)
            };
            cards.push(background_card(
                s,
                cx,
                format!("status/card/subagents/{session_id}"),
                "subagents",
                "Subagents",
                &summary,
                body,
            ));
        }

        // Docs card
        if !tr.docs.is_empty() {
            let summary = format!("{}", tr.docs.len());
            let body = if s.status.collapsed_tray_cards.contains("docs") {
                el()
            } else {
                tray_items::view_docs_card_body(s, cx, session_id)
            };
            cards.push(background_card(
                s,
                cx,
                format!("status/card/docs/{session_id}"),
                "docs",
                "Documents",
                &summary,
                body,
            ));
        }

        // Links card
        if !tr.links.is_empty() {
            let summary = format!("{}", tr.links.len());
            let body = if s.status.collapsed_tray_cards.contains("links") {
                el()
            } else {
                tray_items::view_links_card_body(s, cx, session_id)
            };
            cards.push(background_card(
                s,
                cx,
                format!("status/card/links/{session_id}"),
                "links",
                "Links",
                &summary,
                body,
            ));
        }
    }

    cards
}

/// Render the compact horizontal background dash bar + expandable Folded Horizon drawer.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let tray = s.status.trays.get(session_id);
    let todos_nonempty = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| !sl.todos.is_empty());

    let has_drawer_content = todos_nonempty
        || tray.is_some_and(|tr| {
            !tr.tray_items.is_empty()
                || !tr.subagents.is_empty()
                || !tr.docs.is_empty()
                || !tr.links.is_empty()
        });
    let has_any_pills = tray.is_some_and(|tr| {
        tr.advisor_enabled || tr.web_enabled || tr.double_active || !tr.tool_envs.is_empty()
    });

    if !has_drawer_content && !has_any_pills {
        return el();
    }

    let t = tok(cx);
    let open = tray.is_some_and(|tr| tr.horizon_open);
    let anim = tray
        .map(|tr| {
            if rune::is_headless() {
                if tr.horizon_open { 1.0 } else { 0.0 }
            } else {
                tr.horizon_anim
            }
        })
        .unwrap_or(0.0);
    let eased = ease_out_cubic(anim);

    let mut root = col()
        .key(format!("status/background-area/{session_id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0);

    // 1. Folded Horizon floating multi-card drawer (above the grabber row)
    if (open || eased > 0.01) && has_drawer_content {
        let cards = build_drawer_cards(s, cx, session_id);
        if !cards.is_empty() {
            let vh = cx.window_size().1;
            let max_h = tray_items::tray_max_height(vh)
                .min((vh - 460.0).max(160.0))
                .min(320.0);
            let animated_max_h = (max_h * eased.max(0.05)).max(1.0);
            let mut list = col()
                .key(format!("status/horizon-cards/{session_id}"))
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .pb(6.0);
            for card in cards {
                list = list.child(card);
            }

            let drawer_scroll = col()
                .key(format!("status/horizon-drawer/{session_id}"))
                .w_full()
                .min_w(0.0)
                .min_h(0.0)
                .max_h(animated_max_h)
                .opacity(eased)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list);

            root = root.child(drawer_scroll);
        }
    }

    // 2. Compact horizontal tic-tac pill & dash bar (left: subagents | center: grabber | right: tray items)
    if has_drawer_content {
        let sid_toggle = session_id.to_string();
        let sid_swipe = session_id.to_string();
        let pill_w = if open { 56.0 } else { 48.0 };

        let grabber = row()
            .key(format!("status/horizon-grabber/{session_id}"))
            .items_center()
            .justify_center()
            .h(22.0)
            .px(12.0)
            .radius(999.0)
            .hover_fill(t.bg_layer_2.alpha(0.7))
            .role("button")
            .label(if open {
                "Collapse background drawer"
            } else {
                "Expand background drawer"
            })
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(
                el().size(pill_w, 5.0)
                    .radius(999.0)
                    .fill(if open {
                        t.fg_secondary
                    } else {
                        t.border_strong
                    })
                    .a11y_hidden(),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let tr = s.status.trays.entry(sid_toggle.clone()).or_default();
                tr.horizon_open = !tr.horizon_open;
                if rune::is_headless() {
                    tr.horizon_anim = if tr.horizon_open { 1.0 } else { 0.0 };
                } else {
                    tx.wake_after_key(
                        crate::bg::wake_keys::STATUS_HORIZON,
                        Duration::from_millis(16),
                    );
                }
            })
            .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                if matches!(d.phase, Phase::Move | Phase::Up)
                    && tray_items::is_swipe_down(d.dy, 0.0)
                {
                    let tr = s.status.trays.entry(sid_swipe.clone()).or_default();
                    if tr.horizon_open {
                        tr.horizon_open = false;
                        if rune::is_headless() {
                            tr.horizon_anim = 0.0;
                        } else {
                            tx.wake_after_key(
                                crate::bg::wake_keys::STATUS_HORIZON,
                                Duration::from_millis(16),
                            );
                        }
                        return;
                    }
                }
                tx.live_only();
            });

        let left_slot = row()
            .grow(1.0)
            .min_w(0.0)
            .items_center()
            .gap(4.0)
            .child(subagent_strip::view(s, cx, session_id));

        let right_slot = row()
            .grow(1.0)
            .min_w(0.0)
            .items_center()
            .justify_end()
            .gap(4.0)
            .child(tray_items::view(s, cx, session_id));

        let dash_bar = row()
            .key(format!("status/dash-bar/{session_id}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(4.0)
            .py(2.0)
            .child(left_slot)
            .child(grabber)
            .child(right_slot);

        root = root.child(dash_bar);
    }

    // 3. Optional subtle badge showing open/closed summary when todos exist without tray_items
    if todos_nonempty && tray.is_none_or(|tr| tr.tray_items.is_empty()) {
        let count = s
            .session
            .slices
            .get(session_id)
            .map(|sl| sl.todos.len())
            .unwrap_or(0);
        let sid_td = session_id.to_string();
        root = root.child(
            row()
                .w_full()
                .justify_center()
                .child(
                    row()
                        .key(format!("status/todos-summary-pill/{session_id}"))
                        .items_center()
                        .gap(5.0)
                        .h(20.0)
                        .px(8.0)
                        .radius(999.0)
                        .fill(t.bg_layer_2)
                        .hover_fill(t.bg_layer_3)
                        .role("button")
                        .label(format!("{count} todos"))
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .child(
                            el().size(6.0, 6.0)
                                .radius(999.0)
                                .fill(t.project_sand)
                                .a11y_hidden(),
                        )
                        .child(
                            text(format!("{count} todos"))
                                .font(text_px(11.0, 15.0, weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            let tr = s.status.trays.entry(sid_td.clone()).or_default();
                            tr.horizon_open = !tr.horizon_open;
                            if rune::is_headless() {
                                tr.horizon_anim = if tr.horizon_open { 1.0 } else { 0.0 };
                            } else {
                                tx.wake_after_key(
                                    crate::bg::wake_keys::STATUS_HORIZON,
                                    Duration::from_millis(16),
                                );
                            }
                        }),
                ),
        );
    }

    let _ = composer_pills::pulse; // keeps composer_pills linked and visible
    root
}
