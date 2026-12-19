//! Specialized core tool cards: `JobCard`, `ScrapeCard`, `ScreenContextCard`, `ShowTimeCard`,
//! and `ViewOpenedCard`.
//!
//! Lane: `session-tools-core`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/JobCard.tsx`
//! - `crates/desktop/ui/src/components/chat/ScrapeCard.tsx`
//! - `crates/desktop/ui/src/components/chat/ScreenContextCard.tsx`
//! - `crates/desktop/ui/src/components/chat/ShowTimeCard.tsx`
//! - `crates/desktop/ui/src/components/chat/ViewOpenedCard.tsx`
//! - `crates/desktop/ui/src/lib/scrape.ts`
//! - `crates/desktop/ui/src/lib/showTime.ts`

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::Spinner;
use rune_kit::ansi_log::{AnsiLog, AnsiLogView};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::open::{open_surface_tile, open_view_from_card};
use crate::panes::{PopoutTarget, TileKind, popout_button};
use crate::session::code_cards::{highlight_code_block, json_str, output_as_text};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus, store};
use crate::sidebar::indicators::pulse_dot;
use crate::theme::{self, Tok, text_px, text_xs, text_xs_mono, weight};
use crate::theme_kit;
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods::{CancelJob, JobLog};

#[derive(Clone, Default)]
struct JobTailState {
    text: String,
    offset: u64,
    total_bytes: u64,
    inflight: bool,
    last_poll_secs: f64,
    active_running: bool,
}

fn job_tail_cache() -> &'static Mutex<BTreeMap<(String, String), JobTailState>> {
    static CACHE: OnceLock<Mutex<BTreeMap<(String, String), JobTailState>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn read_job_tail(session_id: &str, job_id: &str, watch_running: bool) -> (String, Option<u64>) {
    let Ok(mut g) = job_tail_cache().lock() else {
        return (String::new(), None);
    };
    let key = (session_id.to_owned(), job_id.to_owned());
    if watch_running {
        let st = g.entry(key).or_default();
        st.active_running = true;
        return (
            st.text.clone(),
            if st.total_bytes > 0 {
                Some(st.total_bytes)
            } else {
                None
            },
        );
    }
    if let Some(st) = g.get_mut(&key) {
        st.active_running = false;
        return (
            st.text.clone(),
            if st.total_bytes > 0 {
                Some(st.total_bytes)
            } else {
                None
            },
        );
    }
    (String::new(), None)
}

/// Tails `job_log` RPC for expanded running job cards every 2 s. Zero frames when idle.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.conn != crate::rpc::ConnState::Open {
        tx.cancel_wake(crate::bg::wake_keys::SESSION_JOB_TAIL);
        return false;
    }
    let mut to_fetch: Vec<(String, String, u64)> = Vec::new();
    let mut any_active = false;
    if let Ok(mut g) = job_tail_cache().lock() {
        for ((sid, jid), st) in g.iter_mut() {
            if !st.active_running || !s.session.slices.contains_key(sid) {
                st.active_running = false;
                continue;
            }
            any_active = true;
            if !st.inflight && (st.last_poll_secs == 0.0 || now - st.last_poll_secs >= 2.0) {
                st.inflight = true;
                st.last_poll_secs = now;
                to_fetch.push((sid.clone(), jid.clone(), st.offset));
            }
        }
    }
    for (sid, jid, offset) in to_fetch {
        let sid_cb = sid.clone();
        let jid_cb = jid.clone();
        s.rpc.call::<JobLog>(
            (sid, jid, Some(offset), Some(65_536)),
            move |_s, res, tx2| {
                let mut visible_change = false;
                if let Ok(mut g) = job_tail_cache().lock() {
                    if let Some(st) = g.get_mut(&(sid_cb, jid_cb)) {
                        st.inflight = false;
                        if let Ok(page) = res {
                            if !page.text.is_empty() {
                                visible_change = true;
                                st.text.push_str(&page.text);
                                // Cap retained tail at 256 KiB.
                                if st.text.len() > 262_144 {
                                    let cut = st.text.len() - 262_144;
                                    let mut idx = cut;
                                    while idx < st.text.len() && !st.text.is_char_boundary(idx) {
                                        idx += 1;
                                    }
                                    st.text.drain(..idx);
                                }
                            }
                            st.offset = page.end;
                            if st.total_bytes != page.total_bytes {
                                st.total_bytes = page.total_bytes;
                                visible_change = true;
                            }
                        }
                    }
                }
                if visible_change {
                    tx2.instant();
                } else {
                    tx2.live_only();
                }
            },
        );
    }
    if any_active {
        tx.wake_after_key(
            crate::bg::wake_keys::SESSION_JOB_TAIL,
            std::time::Duration::from_secs(2),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::SESSION_JOB_TAIL);
    }
    false
}

// ---------------------------------------------------------------------------
// 1. JobCard (`JobCard.tsx`)
// ---------------------------------------------------------------------------

/// `JobCard` / `TranscriptJob`: background or shell job card with state pill, highlighted command,
/// timing/origin metadata, Kill / Terminal / History actions, and ANSI log output.
pub fn view_job(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Tool {
        call_id,
        input,
        output,
        status,
        started_ms,
        ended_ms,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("job-empty:{}", entry.id));
    };

    let job_obj = meta.get("job").filter(|v| v.is_object()).unwrap_or(meta);
    let info = JobInfo::from_tool(
        call_id,
        input,
        output.as_ref(),
        *status,
        *started_ms,
        *ended_ms,
        job_obj,
    );
    view_job_card_inner(s, cx, ctx, &format!("job:{}:{}", ctx.session_id, entry.id), &info, false)
}

/// Compact embedded job block shown inside an expanded `PlainTool` when `meta["job"]` is attached.
pub(crate) fn view_embedded_job(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    key: &str,
    call_id: &str,
    input: &Value,
    output: Option<&Value>,
    status: ToolStatus,
    started_ms: u64,
    ended_ms: Option<u64>,
    job_meta: &Value,
) -> El {
    let info = JobInfo::from_tool(call_id, input, output, status, started_ms, ended_ms, job_meta);
    view_job_card_inner(s, cx, ctx, key, &info, true)
}

struct JobInfo {
    job_id: String,
    state: String,
    exit_code: Option<i64>,
    command: String,
    kind: Option<String>,
    started_ms: u64,
    ended_ms: Option<u64>,
    log_bytes: Option<u64>,
    origin_id: Option<String>,
    pty_id: Option<String>,
    log_text: String,
}

impl JobInfo {
    fn from_tool(
        call_id: &str,
        input: &Value,
        output: Option<&Value>,
        status: ToolStatus,
        started_ms: u64,
        ended_ms: Option<u64>,
        job_meta: &Value,
    ) -> Self {
        let job_id = json_str(job_meta, &["id", "job_id", "jobId"])
            .or_else(|| json_str(input, &["job_id", "jobId", "id"]))
            .unwrap_or(call_id)
            .to_owned();

        let exit_code = job_meta
            .get("exit_code")
            .or_else(|| job_meta.get("exitCode"))
            .and_then(Value::as_i64);

        let state = json_str(job_meta, &["state", "status"])
            .map(str::to_owned)
            .unwrap_or_else(|| match status {
                ToolStatus::Running => "running".to_owned(),
                ToolStatus::Done => "exited".to_owned(),
                ToolStatus::Error => "failed".to_owned(),
                ToolStatus::Interrupted => "cancelled".to_owned(),
            });

        let command = json_str(job_meta, &["command", "cmd"])
            .or_else(|| json_str(input, &["command", "cmd", "script"]))
            .unwrap_or("")
            .to_owned();

        let kind = json_str(job_meta, &["kind"]).map(str::to_owned);

        let j_started = job_meta
            .get("started_ms")
            .or_else(|| job_meta.get("startedAt"))
            .and_then(Value::as_u64)
            .unwrap_or(started_ms);
        let j_ended = job_meta
            .get("ended_ms")
            .or_else(|| job_meta.get("endedAt"))
            .and_then(Value::as_u64)
            .or(ended_ms);

        let log_bytes = job_meta
            .get("log_bytes")
            .or_else(|| job_meta.get("logBytes"))
            .and_then(Value::as_u64);

        let origin_id = json_str(job_meta, &["origin_id", "originId"]).map(str::to_owned);
        let pty_id = json_str(job_meta, &["pty_id", "ptyId", "terminal_id", "terminalId"])
            .map(str::to_owned);

        let log_text = json_str(job_meta, &["log", "output", "tail"])
            .map(str::to_owned)
            .unwrap_or_else(|| output_as_text(output));

        Self {
            job_id,
            state,
            exit_code,
            command,
            kind,
            started_ms: j_started,
            ended_ms: j_ended,
            log_bytes,
            origin_id,
            pty_id,
            log_text,
        }
    }

    fn is_running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "starting" | "queued")
    }
}

fn view_job_card_inner(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    key: &str,
    info: &JobInfo,
    embedded: bool,
) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);
    let running = info.is_running();

    let state_pill = render_job_state_pill(&t, &info.state, info.exit_code);

    // Header row: terminal icon + job id/title + state pill + action buttons
    let mut actions = row().items_center().gap(4.0).shrink_by(0.0);

    if running && !ctx.read_only {
        let sid = ctx.session_id.to_owned();
        let jid = info.job_id.clone();
        let kill_btn = button_with(
            cx,
            vec![
                icons::x(12.0, t.danger),
                text("Kill")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.danger),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{key}:kill"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.rpc.call::<CancelJob>((sid.clone(), jid.clone()), |_s, _res, _tx| {});
        });
        actions = actions.child(kill_btn);
    }

    if let Some(pty) = &info.pty_id {
        let sid = ctx.session_id.to_owned();
        let pty_id = pty.clone();
        let term_btn = button_with(
            cx,
            vec![
                icons::square_terminal(12.0, t.fg_primary),
                text("Terminal")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_primary),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{key}:term"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_surface_tile(
                s,
                TileKind::Terminals,
                &sid,
                Some(&format!("pty:{pty_id}")),
                "Terminal",
                json!({ "ptyId": pty_id }),
                None,
                tx,
            );
        });
        actions = actions.child(term_btn);
    }

    if !embedded {
        let sid = ctx.session_id.to_owned();
        let jid = info.job_id.clone();
        let history_btn = button_with(
            cx,
            vec![
                icons::history(12.0, t.fg_secondary),
                text("Jobs")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{key}:history"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_surface_tile(
                s,
                TileKind::Jobs,
                &sid,
                Some("jobs"),
                "Jobs",
                json!({ "focusJobId": jid }),
                None,
                tx,
            );
        });
        actions = actions.child(history_btn);
    }

    let header = row()
        .items_center()
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(7.0)
        .child(icons::terminal(14.0, t.fg_tertiary).shrink_by(0.0))
        .child(
            text(format!("Job {}", short_id(&info.job_id)))
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(state_pill)
        .child(spacer())
        .child(actions);

    let mut card = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .fill(if embedded { t.bg_layer_1 } else { t.background })
        .border(1.0, t.border_subtle)
        .radius(if embedded { t.radius_md } else { t.radius_lg })
        .clip_rounded(if embedded { t.radius_md } else { t.radius_lg })
        .child(header);

    // Command box with syntax highlighting + copy button
    if !info.command.is_empty() {
        let copy_key = format!("job-cmd-copied:{key}");
        let copied = s.ui.is_open(&copy_key);
        let cmd_text = info.command.clone();
        let ck = copy_key.clone();
        let copy_cmd = button_with(
            cx,
            if copied {
                icons::check(12.0, t.success)
            } else {
                icons::copy(12.0, t.fg_tertiary)
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{key}:copy-cmd"))
                .has_svg(true),
        )
        .help("Copy command")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(cmd_text.clone());
            s.ui.open(ck.clone());
        });

        let cmd_box = row()
            .items_start()
            .gap(6.0)
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(6.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                col()
                    .key(format!("{key}:cmd-scroll"))
                    .grow(1.0)
                    .min_w(0.0)
                    .max_h(120.0)
                    .scroll_xy()
                    .child(highlight_code_block(
                        cx,
                        &info.command,
                        Some("bash"),
                        None,
                        text_xs_mono(weight::NORMAL),
                    )),
            )
            .child(copy_cmd.shrink_by(0.0));

        card = card.child(cmd_box);
    }

    // Metadata strip (started/ended clock, duration, kind, log size, jump to origin)
    let mut meta_items: Vec<El> = Vec::new();
    if info.started_ms > 0 {
        meta_items.push(
            text(format!("started {}", format_clock_hms(info.started_ms)))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }
    if let Some(end) = info.ended_ms {
        if end >= info.started_ms && info.started_ms > 0 {
            meta_items.push(
                text(format_duration_ms(end - info.started_ms))
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_tertiary),
            );
        }
    }
    if let Some(kind) = &info.kind {
        meta_items.push(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .child(
                    text(kind.clone())
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }
    if let Some(bytes) = info.log_bytes {
        meta_items.push(
            text(format_bytes(bytes))
                .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                .color(t.fg_tertiary),
        );
    }
    if let Some(origin) = &info.origin_id {
        let sid = ctx.session_id.to_owned();
        let target = origin.clone();
        meta_items.push(
            el().key(format!("{key}:origin"))
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .hover_fill(t.bg_layer_2)
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    store::slice_mut(s, &sid).scroll.jump_target = Some(target.clone());
                })
                .child(
                    text("Jump to origin")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_accent),
                ),
        );
    }

    if !meta_items.is_empty() {
        let mut meta_row = row()
            .items_center()
            .gap(8.0)
            .w_full()
            .min_w(0.0)
            .flex_wrap()
            .px(10.0)
            .py(5.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        for item in meta_items {
            meta_row = meta_row.child(item);
        }
        card = card.child(meta_row);
    }

    // Collapsible Output section with ANSI log rendering, wrap toggle, and plain-text copy
    let out_toggle_key = format!("job-out:{key}");
    let default_open = running || info.log_text.lines().count() <= 12;
    let out_open = default_open ^ s.ui.is_open(&out_toggle_key);
    let (tail_text, _tail_bytes) =
        read_job_tail(ctx.session_id, &info.job_id, running && out_open);
    let effective_log = if !tail_text.is_empty() {
        tail_text.as_str()
    } else {
        info.log_text.as_str()
    };

    if !effective_log.is_empty() {
        let wrap_key = format!("job-wrap:{key}");
        let copy_out_key = format!("job-out-copied:{key}");

        let wrap = s.ui.is_open(&wrap_key);
        let out_copied = s.ui.is_open(&copy_out_key);

        let mut ansi = AnsiLog::new();
        ansi.push(effective_log);
        ansi.finish();
        let plain_for_copy = ansi.plain_text();

        let otk = out_toggle_key.clone();
        let wk = wrap_key.clone();
        let cok = copy_out_key.clone();

        let out_chevron = icons::chevron_right(12.0, t.fg_tertiary)
            .rotate(if out_open {
                std::f32::consts::FRAC_PI_2
            } else {
                0.0
            })
            .shrink_by(0.0);

        let mut out_bar = row()
            .items_center()
            .gap(6.0)
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(5.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                row()
                    .key(format!("{key}:out-toggle"))
                    .items_center()
                    .gap(5.0)
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.ui.toggle(otk.clone());
                    })
                    .child(out_chevron)
                    .child(
                        text("Output")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            )
            .child(spacer());

        if out_open {
            out_bar = out_bar
                .child(
                    button_with(
                        cx,
                        text(if wrap { "Wrapped" } else { "Wrap" })
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(if wrap { t.fg_primary } else { t.fg_tertiary }),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{key}:wrap")),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.ui.toggle(wk.clone());
                    }),
                )
                .child(
                    button_with(
                        cx,
                        vec![
                            if out_copied {
                                icons::check(11.0, t.success)
                            } else {
                                icons::copy(11.0, t.fg_secondary)
                            },
                            text(if out_copied { "Copied" } else { "Copy" })
                                .font(text_px(11.0, 14.0, weight::MEDIUM))
                                .color(if out_copied {
                                    t.success
                                } else {
                                    t.fg_secondary
                                }),
                        ],
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{key}:copy-out"))
                            .has_svg(true),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.copy(plain_for_copy.clone());
                        s.ui.open(cok.clone());
                    }),
                );
        }

        card = card.child(out_bar);

        if out_open {
            let log_view = AnsiLogView::new(&ansi)
                .wrap(wrap)
                .style(text_xs_mono(weight::NORMAL))
                .pad_x(10.0)
                .pad_y(8.0)
                .max_height(280.0)
                .build(&k);

            card = card.child(
                col()
                    .key(format!("{key}:ansi-wrap"))
                    .w_full()
                    .min_w(0.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .child(log_view),
            );
        }
    }

    card
}

fn render_job_state_pill(t: &Tok, state: &str, exit_code: Option<i64>) -> El {
    let (label, fg, bg, border, show_dot) = match state {
        "running" | "starting" | "queued" => (
            state.to_owned(),
            t.project_lapis,
            t.project_lapis.alpha(0.12),
            t.project_lapis.alpha(0.32),
            true,
        ),
        "exited" | "done" | "completed" => match exit_code {
            Some(0) | None => (
                "exited 0".to_owned(),
                t.success,
                t.success_bg,
                t.success_border,
                false,
            ),
            Some(code) => (
                format!("exited {code}"),
                t.danger,
                t.danger_bg,
                t.danger_border,
                false,
            ),
        },
        "failed" | "error" => (
            match exit_code {
                Some(code) => format!("exited {code}"),
                None => "failed".to_owned(),
            },
            t.danger,
            t.danger_bg,
            t.danger_border,
            false,
        ),
        "timeout" | "timed_out" => (
            "timeout".to_owned(),
            t.project_ochre,
            t.project_ochre.alpha(0.14),
            t.project_ochre.alpha(0.35),
            false,
        ),
        "cancelled" | "interrupted" => (
            "cancelled".to_owned(),
            t.warning,
            t.warning_bg,
            t.warning_border,
            false,
        ),
        other => (
            other.to_owned(),
            t.fg_tertiary,
            t.bg_layer_2,
            t.border_subtle,
            false,
        ),
    };

    let mut pill = row()
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .shrink_by(0.0);
    if show_dot {
        pill = pill.child(pulse_dot(6.0, fg));
    }
    pill.child(
        text(label)
            .font(text_px(10.5, 13.0, weight::MEDIUM))
            .color(fg),
    )
}

// ---------------------------------------------------------------------------
// 2. ScrapeCard (`ScrapeCard.tsx` + `lib/scrape.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ScrapeSource {
    url: String,
    title: String,
    domain: String,
    snippet: Option<String>,
    read: bool,
}

/// `ScrapeCard`: web search / scrape / crawl / map_site transcript card with domain avatar stack,
/// status line, and expandable source list + raw output.
pub fn view_scrape(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        call_id,
        name,
        input,
        output,
        status,
        started_ms,
        ended_ms,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("scrape-empty:{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let is_interrupted = *status == ToolStatus::Interrupted;
    let raw_out = output_as_text(output.as_ref());

    let sources = collect_scrape_sources(input, output.as_ref(), meta, &raw_out);
    let domains = unique_domains(&sources, input);
    let summary = scrape_summary(name, input, &domains, sources.len(), running);
    let result_summary = scrape_result_line(status, sources.len(), domains.len(), &raw_out);

    let card_key = format!("scrape:{}:{}", ctx.session_id, entry.id);
    let expand_key = format!("tool:{call_id}");
    let expanded = s
        .session
        .slices
        .get(ctx.session_id)
        .is_some_and(|sl| sl.expanded_keys.contains(&expand_key));
    let expandable = !sources.is_empty() || !raw_out.is_empty();

    let sid = ctx.session_id.to_owned();
    let ek = expand_key.clone();

    let chevron = if expandable {
        icons::chevron_right(12.0, t.fg_tertiary)
            .rotate(if expanded {
                std::f32::consts::FRAC_PI_2
            } else {
                0.0
            })
            .shrink_by(0.0)
    } else {
        el().w(12.0).shrink_by(0.0)
    };

    let avatar_el = if domains.is_empty() {
        icons::globe(14.0, t.fg_tertiary).shrink_by(0.0)
    } else {
        render_source_stack(&t, &domains)
    };

    let mut header_row = row()
        .items_center()
        .gap(7.0)
        .w_full()
        .min_w(0.0)
        .child(chevron)
        .child(avatar_el)
        .child(
            text(summary)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(spacer());

    if !sources.is_empty() {
        header_row = header_row.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .shrink_by(0.0)
                .child(
                    text(format!(
                        "{} {}",
                        sources.len(),
                        if sources.len() == 1 { "source" } else { "sources" }
                    ))
                    .font(text_px(10.5, 13.0, weight::MEDIUM))
                    .color(t.fg_secondary),
                ),
        );
    }

    if let Some(end) = ended_ms {
        if *end >= *started_ms && *started_ms > 0 {
            header_row = header_row.child(
                text(format_duration_ms(end - started_ms))
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            );
        }
    }

    if running {
        header_row = header_row.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k)
                .shrink_by(0.0),
        );
    }

    let mut header_col = col()
        .key(format!("{card_key}:hdr"))
        .w_full()
        .min_w(0.0)
        .gap(3.0)
        .px(10.0)
        .py(8.0)
        .child(header_row);

    if let Some((mark_ok, line)) = result_summary {
        let (glyph, glyph_color) = if is_error {
            ("\u{2717}", t.danger)
        } else if is_interrupted {
            ("\u{25cb}", t.warning)
        } else if mark_ok {
            ("\u{2713}", t.success)
        } else {
            ("\u{2022}", t.fg_tertiary)
        };
        header_col = header_col.child(
            row()
                .items_center()
                .gap(5.0)
                .w_full()
                .min_w(0.0)
                .pl(19.0)
                .child(
                    text(glyph)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(glyph_color)
                        .shrink_by(0.0),
                )
                .child(
                    text(line)
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(if is_error { t.danger } else { t.fg_secondary })
                        .truncate(),
                ),
        );
    }

    if expandable {
        header_col = header_col
            .role("button")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_1)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                toggle_slice_key(s, &sid, &ek);
            });
    }

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .radius(t.radius_lg)
        .clip_rounded(t.radius_lg)
        .child(header_col);

    if expanded && expandable {
        let mut body = col()
            .key(format!("{card_key}:body"))
            .w_full()
            .min_w(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

        if !sources.is_empty() {
            let mut list = col().w_full().min_w(0.0).py(4.0);
            for (idx, src) in sources.iter().enumerate() {
                let url_for_open = src.url.clone();
                let mut src_row = row()
                    .key(format!("{card_key}:src:{idx}"))
                    .items_start()
                    .gap(8.0)
                    .w_full()
                    .min_w(0.0)
                    .px(10.0)
                    .py(5.0)
                    .hover_fill(t.bg_layer_1)
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&url_for_open);
                    })
                    .child(render_favicon(&t, &src.domain, 16.0));

                let mut text_col = col().grow(1.0).min_w(0.0).gap(1.0).child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .w_full()
                        .min_w(0.0)
                        .child(
                            text(src.title.clone())
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary)
                                .truncate(),
                        )
                        .child(
                            text(src.domain.clone())
                                .font(text_px(10.5, 13.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .shrink_by(0.0),
                        ),
                );
                if let Some(snip) = &src.snippet {
                    text_col = text_col.child(
                        text(snip.clone())
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .truncate(),
                    );
                }

                src_row = src_row.child(text_col);
                if src.read {
                    src_row = src_row.child(
                        el().px(5.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(t.success_bg)
                            .shrink_by(0.0)
                            .child(
                                text("read")
                                    .font(text_px(10.0, 13.0, weight::MEDIUM))
                                    .color(t.success),
                            ),
                    );
                }
                src_row = src_row.child(icons::external_link(11.0, t.fg_tertiary).shrink_by(0.0));
                list = list.child(src_row);
            }
            body = body.child(list);
        }

        if !raw_out.is_empty() {
            let raw_key = format!("scrape-raw:{card_key}");
            let show_raw = sources.is_empty() || s.ui.is_open(&raw_key);
            if !sources.is_empty() {
                let rk = raw_key.clone();
                body = body.child(
                    row()
                        .key(format!("{card_key}:raw-toggle"))
                        .items_center()
                        .gap(5.0)
                        .w_full()
                        .px(10.0)
                        .py(5.0)
                        .fill(t.bg_layer_1)
                        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.ui.toggle(rk.clone());
                        })
                        .child(
                            icons::chevron_right(11.0, t.fg_tertiary).rotate(if show_raw {
                                std::f32::consts::FRAC_PI_2
                            } else {
                                0.0
                            }),
                        )
                        .child(
                            text("Raw output")
                                .font(text_px(11.0, 14.0, weight::MEDIUM))
                                .color(t.fg_tertiary),
                        ),
                );
            }
            if show_raw {
                body = body.child(
                    col()
                        .key(format!("{card_key}:raw-scroll"))
                        .w_full()
                        .min_w(0.0)
                        .max_h(240.0)
                        .scroll(ScrollSpec::default())
                        .px(10.0)
                        .py(8.0)
                        .fill(t.bg_layer_1)
                        .child(
                            text(raw_out)
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap_anywhere()
                                .selectable(true),
                        ),
                );
            }
        }

        card = card.child(body);
    }

    card
}

fn collect_scrape_sources(
    input: &Value,
    output: Option<&Value>,
    meta: &Value,
    raw_out: &str,
) -> Vec<ScrapeSource> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    let push_source = |url: &str,
                       title: Option<&str>,
                       snippet: Option<&str>,
                       read: bool,
                       seen: &mut BTreeSet<String>,
                       out: &mut Vec<ScrapeSource>| {
        let trimmed = url.trim().trim_end_matches([')', ']', ',', '.', ';']);
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return;
        }
        if !seen.insert(trimmed.to_owned()) {
            return;
        }
        let domain = domain_of(trimmed);
        let title_str = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&domain)
            .to_owned();
        out.push(ScrapeSource {
            url: trimmed.to_owned(),
            title: title_str,
            domain,
            snippet: snippet
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            read,
        });
    };

    // Structured arrays in meta or output (`sources`, `results`, `pages`, `urls`)
    for container in [Some(meta), output].into_iter().flatten() {
        for key in ["sources", "results", "pages", "items", "links"] {
            if let Some(arr) = container.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(u) = item.as_str() {
                        push_source(u, None, None, false, &mut seen, &mut out);
                    } else if let Some(u) = json_str(item, &["url", "href", "link"]) {
                        let title = json_str(item, &["title", "name"]);
                        let snip = json_str(item, &["snippet", "description", "summary"]);
                        let read = item.get("read").and_then(Value::as_bool).unwrap_or(false);
                        push_source(u, title, snip, read, &mut seen, &mut out);
                    }
                }
            }
        }
    }

    // Markdown links `[title](https://...)` or bare URLs in raw output
    if out.is_empty() && !raw_out.is_empty() {
        for line in raw_out.lines().take(200) {
            extract_urls_from_line(line, &mut seen, &mut out);
        }
    }

    // Fallback to input URL(s)
    if let Some(u) = json_str(input, &["url", "start_url", "target"]) {
        push_source(u, None, None, true, &mut seen, &mut out);
    }
    if let Some(arr) = input.get("urls").and_then(Value::as_array) {
        for item in arr {
            if let Some(u) = item.as_str() {
                push_source(u, None, None, true, &mut seen, &mut out);
            }
        }
    }

    out
}

fn extract_urls_from_line(
    line: &str,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<ScrapeSource>,
) {
    let mut rest = line;
    while let Some(idx) = rest.find("http://").or_else(|| rest.find("https://")) {
        let after = &rest[idx..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .unwrap_or(after.len());
        let url = after[..end].trim_end_matches([',', '.', ';']);
        if seen.insert(url.to_owned()) {
            let domain = domain_of(url);
            out.push(ScrapeSource {
                url: url.to_owned(),
                title: domain.clone(),
                domain,
                snippet: None,
                read: false,
            });
        }
        rest = &after[end..];
    }
}

fn domain_of(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

fn unique_domains(sources: &[ScrapeSource], input: &Value) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for s in sources {
        if !s.domain.is_empty() && seen.insert(s.domain.clone()) {
            out.push(s.domain.clone());
        }
    }
    if out.is_empty() {
        if let Some(u) = json_str(input, &["url", "start_url"]) {
            let d = domain_of(u);
            if !d.is_empty() {
                out.push(d);
            }
        }
    }
    out
}

fn scrape_summary(
    name: &str,
    input: &Value,
    domains: &[String],
    source_count: usize,
    running: bool,
) -> String {
    let query = json_str(input, &["query", "q"]);
    let host = domains.first().map(String::as_str);
    match name {
        "search_web" => {
            let verb = if running { "Searching" } else { "Searched" };
            if let Some(q) = query {
                format!("{verb} \"{q}\"")
            } else {
                format!("{verb} the web")
            }
        }
        "scrape_url" => {
            let verb = if running { "Reading" } else { "Read" };
            if let Some(h) = host {
                format!("{verb} {h}")
            } else {
                format!("{verb} page")
            }
        }
        "crawl" => {
            let verb = if running { "Crawling" } else { "Crawled" };
            if let Some(h) = host {
                format!("{verb} {h}")
            } else {
                format!("{verb} site")
            }
        }
        "map_site" => {
            let verb = if running { "Mapping" } else { "Mapped" };
            if let Some(h) = host {
                format!("{verb} {h}")
            } else {
                format!("{verb} site")
            }
        }
        _ => {
            if source_count > 0 {
                format!("Fetched {source_count} sources")
            } else {
                name.to_owned()
            }
        }
    }
}

fn scrape_result_line(
    status: &ToolStatus,
    source_count: usize,
    domain_count: usize,
    raw_out: &str,
) -> Option<(bool, String)> {
    match status {
        ToolStatus::Running => None,
        ToolStatus::Interrupted => Some((false, "Interrupted".to_owned())),
        ToolStatus::Error => {
            let line = raw_out
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("Request failed");
            Some((false, line.to_owned()))
        }
        ToolStatus::Done => {
            if source_count > 0 {
                Some((
                    true,
                    format!(
                        "{source_count} {} across {domain_count} {}",
                        if source_count == 1 { "result" } else { "results" },
                        if domain_count == 1 { "site" } else { "sites" }
                    ),
                ))
            } else {
                raw_out
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(|l| (true, l.to_owned()))
            }
        }
    }
}

fn render_source_stack(t: &Tok, domains: &[String]) -> El {
    let mut stack = row().items_center().gap(2.0).shrink_by(0.0);
    for d in domains.iter().take(4) {
        stack = stack.child(render_favicon(t, d, 16.0));
    }
    if domains.len() > 4 {
        stack = stack.child(
            text(format!("+{}", domains.len() - 4))
                .font(text_px(10.0, 12.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );
    }
    stack
}

fn render_favicon(t: &Tok, domain: &str, size: f32) -> El {
    let palette = [
        t.project_lapis,
        t.project_ochre,
        t.project_malachite,
        t.project_faience,
        t.project_plum,
        t.project_carnelian,
        t.project_nile,
        t.project_slate,
    ];
    let hash = domain
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    let accent = palette[hash % palette.len()];
    let letter = domain
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "?".to_owned());

    row()
        .items_center()
        .justify_center()
        .size(size, size)
        .radius(size * 0.5)
        .fill(accent.alpha(0.18))
        .border(1.0, accent.alpha(0.35))
        .shrink_by(0.0)
        .child(
            text(letter)
                .font(text_px(9.5, 11.0, weight::SEMIBOLD))
                .color(accent),
        )
}

// ---------------------------------------------------------------------------
// 3. ScreenContextCard (`ScreenContextCard.tsx`)
// ---------------------------------------------------------------------------

/// `ScreenContextCard`: displays user screen pointer/gesture context (`Pointed at the screen`).
pub fn view_screen_context(_s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);

    let EntryKind::Tool {
        input,
        output,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("screen-ctx-empty:{}", entry.id));
    };

    let data = meta
        .get("screenContext")
        .or_else(|| meta.get("screen_context"))
        .or_else(|| output.as_ref().filter(|v| v.is_object()))
        .unwrap_or(input);

    let app_name = json_str(data, &["app", "appName", "application"]);
    let win_title = json_str(data, &["title", "windowTitle", "window_title"]);
    let url = json_str(data, &["url"]);
    let index = data.get("index").and_then(Value::as_u64);
    let count = data.get("count").and_then(Value::as_u64);
    let accessibility = data
        .get("accessibility")
        .or_else(|| data.get("axEnabled"))
        .and_then(Value::as_bool);

    let mut header = row()
        .items_center()
        .gap(6.0)
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .child(icons::scan_eye(14.0, t.fg_accent).shrink_by(0.0))
        .child(
            text("Pointed at the screen")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        );

    if let Some(app) = app_name {
        header = header.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .shrink_by(0.0)
                .child(
                    text(app)
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    header = header.child(spacer());

    if let (Some(i), Some(c)) = (index, count) {
        header = header.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .shrink_by(0.0)
                .child(
                    text(format!("{i}/{c}"))
                        .font(text_px(10.5, 13.0, weight::MEDIUM).family(t.font_mono))
                        .color(t.fg_tertiary),
                ),
        );
    }

    if let Some(ax) = accessibility {
        header = header.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(if ax { t.success_bg } else { t.bg_layer_2 })
                .shrink_by(0.0)
                .child(
                    text(if ax {
                        "Accessibility on"
                    } else {
                        "Accessibility off"
                    })
                    .font(text_px(10.5, 13.0, weight::MEDIUM))
                    .color(if ax { t.success } else { t.fg_tertiary }),
                ),
        );
    }

    let mut card = col()
        .key(format!("screen-ctx:{}:{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(12.0)
        .py(9.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .radius(t.radius_lg)
        .child(header);

    if win_title.is_some() || url.is_some() {
        let mut sub = col().w_full().min_w(0.0).gap(2.0);
        if let Some(wt) = win_title {
            sub = sub.child(
                text(wt)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .truncate(),
            );
        }
        if let Some(u) = url {
            sub = sub.child(
                text(u)
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_tertiary)
                    .truncate(),
            );
        }
        card = card.child(sub);
    }

    if let Some(gestures) = data.get("gestures").and_then(Value::as_array) {
        let mut gcol = col().w_full().min_w(0.0).gap(4.0);
        for (gi, g) in gestures.iter().enumerate() {
            let kind = json_str(g, &["kind", "type"]).unwrap_or("point");
            let verb = json_str(g, &["verb", "label"]).unwrap_or(kind);
            let icon = match kind {
                "circle" | "lasso" => icons::circle(12.0, t.fg_accent),
                "underline" | "strike" => icons::underline(12.0, t.fg_accent),
                "dwell" | "hold" => icons::timer(12.0, t.fg_accent),
                _ => icons::mouse_pointer_2(12.0, t.fg_accent),
            };

            let mut grow = row()
                .key(format!("g:{gi}"))
                .items_center()
                .gap(6.0)
                .w_full()
                .min_w(0.0)
                .flex_wrap()
                .child(icon.shrink_by(0.0))
                .child(
                    text(verb)
                        .font(text_px(11.5, 15.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                );

            if let Some(elems) = g.get("elements").and_then(Value::as_array) {
                for (ei, elem) in elems.iter().enumerate() {
                    let role = json_str(elem, &["role"]).unwrap_or("");
                    let label = json_str(elem, &["label", "title", "text", "value"]).unwrap_or("");
                    let chip_text = match (role.is_empty(), label.is_empty()) {
                        (false, false) => format!("{role}: {label}"),
                        (false, true) => role.to_owned(),
                        (true, false) => label.to_owned(),
                        (true, true) => "element".to_owned(),
                    };
                    let mut chip = el()
                        .key(format!("g:{gi}:e:{ei}"))
                        .px(6.0)
                        .py(1.0)
                        .radius(5.0)
                        .fill(t.bg_layer_1)
                        .border(1.0, t.border_subtle)
                        .child(
                            text(chip_text)
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_primary)
                                .truncate(),
                        );
                    if let (Some(x), Some(y)) = (
                        elem.get("x").and_then(Value::as_f64),
                        elem.get("y").and_then(Value::as_f64),
                    ) {
                        let tip = match (
                            elem.get("w").and_then(Value::as_f64),
                            elem.get("h").and_then(Value::as_f64),
                        ) {
                            (Some(w), Some(h)) => {
                                format!("{x:.0}, {y:.0} ({w:.0}\u{00d7}{h:.0})")
                            }
                            _ => format!("{x:.0}, {y:.0}"),
                        };
                        chip = chip.help(tip);
                    }
                    grow = grow.child(chip);
                }
            }

            gcol = gcol.child(grow);
        }
        card = card.child(gcol);
    }

    card
}

// ---------------------------------------------------------------------------
// 4. ShowTimeCard (`ShowTimeCard.tsx` + `lib/showTime.ts`)
// ---------------------------------------------------------------------------

/// Returns true when an entry should render as a `ShowTimeCard` (mirrors `isShowTimeCard`).
pub(crate) fn is_show_time_card(entry: &Entry) -> bool {
    let EntryKind::Tool {
        name,
        output,
        status,
        ..
    } = &entry.kind
    else {
        return false;
    };
    if name != "show_time" {
        return false;
    }
    if *status == ToolStatus::Running || *status == ToolStatus::Interrupted {
        return true;
    }
    let raw = output_as_text(output.as_ref());
    parse_show_time_receipt(&raw).is_some()
}

#[derive(Clone, Debug)]
struct TimeItem {
    label: Option<String>,
    iso: Option<String>,
    epoch_ms: Option<i64>,
    tz: Option<String>,
    format: Option<String>,
    assumed: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug)]
struct ShowTimePayload {
    items: Vec<TimeItem>,
    now_ms: Option<i64>,
}

/// `ShowTimeCard`: structured timestamp & duration conversion card for `show_time`.
pub fn view_show_time(_s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        input,
        output,
        status,
        ..
    } = &entry.kind
    else {
        return el().key(format!("show-time-empty:{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let is_interrupted = *status == ToolStatus::Interrupted;
    let raw = output_as_text(output.as_ref());
    let payload = parse_show_time_receipt(&raw);

    let mut header = row()
        .items_center()
        .gap(7.0)
        .w_full()
        .min_w(0.0)
        .child(icons::clock(14.0, t.fg_tertiary).shrink_by(0.0))
        .child(
            text("Time")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        )
        .child(spacer());

    if running {
        header = header.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k)
                .shrink_by(0.0),
        );
    }

    let card_key = format!("show-time:{}:{}", ctx.session_id, entry.id);
    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .px(12.0)
        .py(9.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .radius(t.radius_lg)
        .child(header);

    if running {
        let mut arg_labels = Vec::new();
        if let Some(arr) = input
            .get("times")
            .or_else(|| input.get("items"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(s) = item.as_str() {
                    arg_labels.push(s.to_owned());
                } else if let Some(s) = json_str(item, &["label", "value", "time"]) {
                    arg_labels.push(s.to_owned());
                }
            }
        } else if let Some(s) = json_str(input, &["time", "value", "timestamp"]) {
            arg_labels.push(s.to_owned());
        }
        let body_text = if arg_labels.is_empty() {
            "Formatting timestamps\u{2026}".to_owned()
        } else {
            arg_labels.join(" \u{00b7} ")
        };
        return card.child(
            text(body_text)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if is_interrupted {
        return card.child(
            text("Interrupted")
                .font(text_xs(weight::NORMAL))
                .color(t.warning),
        );
    }

    if is_error && payload.is_none() {
        let msg = raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("Invalid time expression");
        return card.child(
            text(msg.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    let Some(payload) = payload else {
        return card.child(
            text(raw)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    };

    let mut rows_col = col().w_full().min_w(0.0).gap(6.0);
    let mut prev_ms: Option<i64> = None;

    for (idx, item) in payload.items.iter().enumerate() {
        if let (Some(prev), Some(curr)) = (prev_ms, item.epoch_ms) {
            let delta = curr - prev;
            rows_col = rows_col.child(
                row()
                    .key(format!("{card_key}:delta:{idx}"))
                    .items_center()
                    .gap(6.0)
                    .pl(8.0)
                    .child(
                        el().w(2.0)
                            .h(12.0)
                            .radius(1.0)
                            .fill(t.border_default)
                            .shrink_by(0.0),
                    )
                    .child(
                        text(format_delta_ms(delta))
                            .font(text_px(11.0, 14.0, weight::MEDIUM).family(t.font_mono))
                            .color(t.fg_tertiary),
                    ),
            );
        }
        if item.epoch_ms.is_some() {
            prev_ms = item.epoch_ms;
        }

        rows_col = rows_col.child(render_time_row(
            &t,
            &format!("{card_key}:row:{idx}"),
            item,
            payload.now_ms,
        ));
    }

    card.child(rows_col)
}

fn render_time_row(t: &Tok, key: &str, item: &TimeItem, now_ms: Option<i64>) -> El {
    let mut top = row().items_center().gap(6.0).w_full().min_w(0.0).flex_wrap();
    if let Some(lbl) = &item.label {
        top = top.child(
            text(lbl.clone())
                .font(text_px(11.5, 15.0, weight::MEDIUM))
                .color(t.fg_secondary),
        );
    }
    if let Some(fmt) = &item.format {
        top = top.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .child(
                    text(fmt.clone())
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }
    if let Some(assumed) = &item.assumed {
        top = top.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.warning_bg)
                .child(
                    text(format!("assumed {assumed}"))
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.warning),
                ),
        );
    }

    let mut box_el = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(3.0)
        .px(10.0)
        .py(7.0)
        .radius(t.radius_md)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if item.error.is_some() {
                t.danger_border
            } else {
                t.border_subtle
            },
        );

    if item.label.is_some() || item.format.is_some() || item.assumed.is_some() {
        box_el = box_el.child(top);
    }

    if let Some(err) = &item.error {
        return box_el.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    let primary = item
        .epoch_ms
        .map(format_utc_human)
        .or_else(|| item.iso.clone())
        .unwrap_or_else(|| "Unknown instant".to_owned());

    let mut main_row = row()
        .items_center()
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .child(
            text(primary)
                .font(text_px(13.0, 18.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(spacer());

    if let (Some(now), Some(ms)) = (now_ms, item.epoch_ms) {
        main_row = main_row.child(
            text(format_relative_ms(ms - now))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );
    }

    box_el = box_el.child(main_row);

    let mut sub_parts = Vec::new();
    if let Some(iso) = &item.iso {
        sub_parts.push(iso.clone());
    } else if let Some(ms) = item.epoch_ms {
        sub_parts.push(format_utc_iso(ms));
    }
    if let Some(tz) = &item.tz {
        sub_parts.push(tz.clone());
    }
    if !sub_parts.is_empty() {
        box_el = box_el.child(
            text(sub_parts.join(" \u{00b7} "))
                .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }

    box_el
}

fn parse_show_time_receipt(raw: &str) -> Option<ShowTimePayload> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip optional `show_time v1\n` header line
    let json_part = if let Some(rest) = trimmed.strip_prefix("show_time v1") {
        rest.trim()
    } else if trimmed.starts_with('{') {
        trimmed
    } else {
        return None;
    };
    let val: Value = serde_json::from_str(json_part).ok()?;
    let now_ms = val
        .get("now_ms")
        .or_else(|| val.get("nowMs"))
        .and_then(Value::as_i64);
    let arr = val
        .get("items")
        .or_else(|| val.get("times"))
        .and_then(Value::as_array)?;
    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        let epoch_ms = entry
            .get("epoch_ms")
            .or_else(|| entry.get("epochMs"))
            .or_else(|| entry.get("ms"))
            .and_then(Value::as_i64)
            .or_else(|| {
                entry
                    .get("unix")
                    .or_else(|| entry.get("epoch"))
                    .and_then(Value::as_i64)
                    .map(|s| s * 1000)
            });
        items.push(TimeItem {
            label: json_str(entry, &["label", "name", "input"]).map(str::to_owned),
            iso: json_str(entry, &["iso", "rfc3339", "formatted"]).map(str::to_owned),
            epoch_ms,
            tz: json_str(entry, &["tz", "timezone"]).map(str::to_owned),
            format: json_str(entry, &["format", "kind"]).map(str::to_owned),
            assumed: json_str(entry, &["assumed"]).map(str::to_owned),
            error: json_str(entry, &["error"]).map(str::to_owned),
        });
    }
    Some(ShowTimePayload { items, now_ms })
}

// ---------------------------------------------------------------------------
// 5. ViewOpenedCard (`ViewOpenedCard.tsx`)
// ---------------------------------------------------------------------------

/// `ViewOpenedCard`: transcript card for `show_view` and `show_deck` tool calls.
pub fn view_opened(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        call_id,
        name,
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("view-opened-empty:{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let is_interrupted = *status == ToolStatus::Interrupted;
    let receipt = output_as_text(output.as_ref());
    let parsed = parse_view_opened_receipt(&receipt);
    let is_deck = name == "show_deck";

    let path = parsed
        .path
        .clone()
        .or_else(|| json_str(input, &["path", "deck", "id", "view"]).map(str::to_owned))
        .unwrap_or_default();

    let title = parsed
        .title
        .clone()
        .or_else(|| json_str(input, &["title", "name"]).map(str::to_owned))
        .or_else(|| {
            if path.is_empty() {
                None
            } else {
                Some(path.clone())
            }
        })
        .unwrap_or_else(|| {
            if is_deck {
                "Deck".to_owned()
            } else {
                "View".to_owned()
            }
        });

    let tile_id = parsed
        .tile_id
        .clone()
        .or_else(|| json_str(meta, &["tileId", "tile_id", "leaf"]).map(str::to_owned));

    let kind = if is_deck {
        TileKind::Deck
    } else {
        TileKind::View
    };
    let tile_open = tile_id.as_deref().is_some_and(|id| {
        s.panes.tiles.contains_key(id)
            || s.panes
                .tiles
                .values()
                .any(|rec| rec.kind == kind && (rec.id == id || rec.key == id))
    });

    let card_key = format!("view-opened:{}:{}", ctx.session_id, entry.id);

    let mut actions = row().items_center().gap(4.0).shrink_by(0.0);

    if running {
        actions = actions.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k),
        );
    }

    if !running && !is_error && !path.is_empty() {
        let lbl = open_label(tile_open, tile_id.is_some());
        let icon = if tile_open {
            icons::eye(12.0, t.fg_primary)
        } else if tile_id.is_some() {
            icons::rotate_ccw(12.0, t.fg_primary)
        } else {
            icons::panel_right(12.0, t.fg_primary)
        };
        let sid = ctx.session_id.to_owned();
        let path_for_open = path.clone();
        let title_for_open = title.clone();
        let tile_key = tile_id.clone().unwrap_or_else(|| call_id.clone());

        let open_btn = button_with(
            cx,
            vec![
                icon,
                text(lbl)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_primary),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{card_key}:open"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if is_deck {
                open_surface_tile(
                    s,
                    TileKind::Deck,
                    &sid,
                    Some(&tile_key),
                    &title_for_open,
                    json!({ "deckId": path_for_open, "title": title_for_open }),
                    None,
                    tx,
                );
            } else {
                open_view_from_card(s, &path_for_open, Some(&title_for_open), &sid, tx);
            }
        });
        actions = actions.child(open_btn);
    }

    if !ctx.compact && !running && !is_error {
        if let Some(id) = tile_id.as_ref() {
            actions = actions.child(popout_button::view(s, cx, PopoutTarget::Tile(id.clone())));
        }
    }

    let mut title_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title)
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_primary)
            .truncate(),
    );
    if !path.is_empty() {
        title_col = title_col.child(
            text(path)
                .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }

    let header = row()
        .items_center()
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .child(icons::layout_panel_left(14.0, t.fg_tertiary).shrink_by(0.0))
        .child(title_col)
        .child(actions);

    let mut card = col()
        .key(card_key)
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .radius(t.radius_lg)
        .clip_rounded(t.radius_lg)
        .child(header);

    if is_error {
        let msg = receipt
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("Failed to open view");
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(8.0)
                .child(
                    text(msg.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                ),
        );
    } else if is_interrupted {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(8.0)
                .child(
                    text("Interrupted")
                        .font(text_xs(weight::NORMAL))
                        .color(t.warning),
                ),
        );
    }

    card
}

/// Shared button label for pane-opening cards (`ViewOpenedCard.tsx` `openLabel`).
pub(crate) fn open_label(tile_open: bool, has_tile: bool) -> &'static str {
    if tile_open {
        "Focus"
    } else if has_tile {
        "Reopen"
    } else {
        "Open"
    }
}

#[derive(Default)]
struct ViewOpenedReceipt {
    title: Option<String>,
    path: Option<String>,
    tile_id: Option<String>,
}

fn parse_view_opened_receipt(receipt: &str) -> ViewOpenedReceipt {
    let mut out = ViewOpenedReceipt::default();
    let first = receipt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let body = first
        .strip_prefix("view opened")
        .or_else(|| first.strip_prefix("view reused"))
        .or_else(|| first.strip_prefix("deck opened"))
        .or_else(|| first.strip_prefix("deck reused"))
        .unwrap_or(first);

    let mut plain_parts = Vec::new();
    for part in body.split('\u{00b7}') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(tile) = p.strip_prefix("tile ") {
            out.tile_id = Some(tile.trim().to_owned());
        } else {
            plain_parts.push(p.to_owned());
        }
    }
    match plain_parts.len() {
        0 => {}
        1 => {
            if plain_parts[0].starts_with('/') {
                out.path = Some(plain_parts.remove(0));
            } else {
                out.title = Some(plain_parts.remove(0));
            }
        }
        _ => {
            out.title = Some(plain_parts.remove(0));
            out.path = Some(plain_parts.remove(0));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Formatting & utility helpers (pure Rust, zero extra crate deps)
// ---------------------------------------------------------------------------

pub(crate) fn toggle_slice_key(s: &mut State, session_id: &str, key: &str) {
    let sl = store::slice_mut(s, session_id);
    if !sl.expanded_keys.remove(key) {
        sl.expanded_keys.insert(key.to_owned());
    }
}

pub(crate) fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let total_secs = ms / 1000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        if mins < 60 {
            format!("{mins}m {secs}s")
        } else {
            let hrs = mins / 60;
            let rem_m = mins % 60;
            format!("{hrs}h {rem_m}m")
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn short_id(id: &str) -> &str {
    if id.len() > 10 {
        &id[..10]
    } else {
        id
    }
}

fn format_delta_ms(delta_ms: i64) -> String {
    let sign = if delta_ms < 0 { "\u{2212}" } else { "+" };
    let abs = delta_ms.unsigned_abs();
    if abs == 0 {
        return "0s".to_owned();
    }
    if abs < 1_000 {
        return format!("{sign}{abs}ms");
    }
    let secs = abs / 1_000;
    if secs < 60 {
        return format!("{sign}{secs}s");
    }
    let mins = secs / 60;
    let rem_s = secs % 60;
    if mins < 60 {
        return if rem_s == 0 {
            format!("{sign}{mins}m")
        } else {
            format!("{sign}{mins}m {rem_s}s")
        };
    }
    let hrs = mins / 60;
    let rem_m = mins % 60;
    if hrs < 24 {
        return if rem_m == 0 {
            format!("{sign}{hrs}h")
        } else {
            format!("{sign}{hrs}h {rem_m}m")
        };
    }
    let days = hrs / 24;
    let rem_h = hrs % 24;
    if rem_h == 0 {
        format!("{sign}{days}d")
    } else {
        format!("{sign}{days}d {rem_h}h")
    }
}

fn format_relative_ms(delta_ms: i64) -> String {
    let abs = delta_ms.unsigned_abs();
    if abs < 1_000 {
        return "now".to_owned();
    }
    let core = format_delta_ms(abs as i64);
    let body = core.trim_start_matches('+');
    if delta_ms < 0 {
        format!("{body} ago")
    } else {
        format!("in {body}")
    }
}

fn format_clock_hms(epoch_ms: u64) -> String {
    let total_secs = (epoch_ms / 1000) % 86_400;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    format!("{h:02}:{m:02}:{s:02} UTC")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> (year, month 1..12, day 1..31)).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn split_utc_ms(epoch_ms: i64) -> (i64, u32, u32, u32, u32, u32, usize) {
    let secs = epoch_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    // 1970-01-01 was Thursday (index 4 in Sun=0..Sat=6)
    let dow = (days + 4).rem_euclid(7) as usize;
    (y, m, d, hh, mm, ss, dow)
}

fn format_utc_human(epoch_ms: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let offset_ms = crate::sidebar::session_tree::local_utc_offset_ms();
    let tz = crate::sidebar::session_tree::local_tz_abbr();
    let (y, m, d, hh, mm, ss, dow) = split_utc_ms(epoch_ms.saturating_add(offset_ms));
    let mon = MONTHS.get(m.saturating_sub(1) as usize).copied().unwrap_or("Jan");
    format!(
        "{}, {mon} {d}, {y} {hh:02}:{mm:02}:{ss:02} {tz}",
        DAYS[dow]
    )
}

fn format_utc_iso(epoch_ms: i64) -> String {
    let (y, m, d, hh, mm, ss, _) = split_utc_ms(epoch_ms);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}
