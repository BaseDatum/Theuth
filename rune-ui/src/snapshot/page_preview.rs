//! Offscreen HTML page-preview probe (`ArtifactPagePreviewRequested`).
//!
//! Direct port of `crates/desktop/ui/src/lib/page-preview.ts` backed by SEAM W
//! (`crate::web::web_view`):
//! - Emits `PagePreviewAnswer::Started { client: Client::Desktop }` immediately.
//! - Mounts an offscreen `crate::web::web_view` slot pinned at `(-10000, 0)` with `opacity: 0`
//!   inside [`host_view`], matching React's hidden `iframe` (`left: -10000px; top: 0; opacity: 0`).
//! - Collects real `ContentHeight`, `Console` lines (clamped to 20 × 500 chars with omission note),
//!   and `Loading(false)` events.
//! - Enforces the exact `SETTLE_MS = 300`, `MEASURE_MS = 6000`, `LOAD_MS = 10_000` settle/timeout
//!   state machine via `Tx::wake_after` (zero idle timers when no preview is running).
//! - Answers `PagePreviewAnswer::Done` with height clamped to `80..=2000` or cancels cleanly on
//!   `ArtifactPagePreviewResolved`.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::{Cx, El, Tx, el};

use crate::app::State;
use crate::rpc::Rpc;
use crate::snapshot::{inject_html_appearance_override, wake_ui};
use crate::web::{WebEvent, WebHeight, WebSandbox, WebSource, WebSpec, web_view};
use crate::wire::{methods, types};

const SETTLE_MS: u64 = 300;
const MEASURE_MS: u64 = 6_000;
const LOAD_MS: u64 = 10_000;
const MIN_HEIGHT: u32 = 80;
const MAX_HEIGHT: u32 = 2_000;
const CONSOLE_MAX: usize = 20;
const CONSOLE_CHARS: usize = 500;

struct PreviewRun {
    id: types::PreviewId,
    session: types::SessionId,
    width: u32,
    spec: WebSpec,
    rpc: Rpc,
    started_at: Instant,
    loaded_at: Option<Instant>,
    last_post: Option<Instant>,
    height: Option<u32>,
    console: Vec<types::ConsoleLine>,
    omitted_console: usize,
}

impl PreviewRun {
    fn due_at(&self) -> Instant {
        match self.loaded_at {
            None => self.started_at + Duration::from_millis(LOAD_MS),
            Some(loaded) => {
                let measure_cap = loaded + Duration::from_millis(MEASURE_MS);
                match self.last_post {
                    Some(last) => (last + Duration::from_millis(SETTLE_MS)).min(measure_cap),
                    None => measure_cap,
                }
            }
        }
    }

    fn into_answer(mut self) -> types::PagePreviewAnswer {
        if self.omitted_console > 0 {
            self.console.push(types::ConsoleLine {
                level: types::ConsoleLevel::Warning,
                text: format!("… {} more console messages omitted", self.omitted_console),
            });
        }
        let content_height = self
            .height
            .unwrap_or(MIN_HEIGHT)
            .clamp(MIN_HEIGHT, MAX_HEIGHT);
        types::PagePreviewAnswer::Done {
            client: types::Client::Desktop,
            console: self.console,
            content_height,
            loaded: self.loaded_at.is_some(),
        }
    }
}

struct PreviewStore {
    runs: Vec<PreviewRun>,
    view_dirty: bool,
}

impl PreviewStore {
    fn new() -> Self {
        Self {
            runs: Vec::new(),
            view_dirty: false,
        }
    }
}

fn store() -> &'static Mutex<PreviewStore> {
    static S: OnceLock<Mutex<PreviewStore>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(PreviewStore::new()))
}

/// Start an offscreen HTML page-preview probe for `ArtifactPagePreviewRequested`.
pub fn on_requested(s: &mut State, req: &types::PagePreviewRequested, tx: &mut Tx) {
    let html = match req.appearance {
        Some(app) => {
            inject_html_appearance_override(&req.html, matches!(app, types::ArtifactAppearance::Dark))
        }
        None => req.html.clone(),
    };
    let width = req.width.clamp(320, 2000);
    let spec = WebSpec {
        key: format!("snap:preview:{}", req.id),
        source: WebSource::Html {
            html,
            base_url: None,
        },
        height: WebHeight::Fixed(800.0),
        themed: true,
        sandbox: WebSandbox::Artifact,
        transparent: false,
    };

    let inserted = {
        let Ok(mut st) = store().lock() else {
            return;
        };
        if st.runs.iter().any(|r| r.id == req.id) {
            false
        } else {
            st.runs.push(PreviewRun {
                id: req.id.clone(),
                session: req.session.clone(),
                width,
                spec,
                rpc: s.rpc.clone(),
                started_at: Instant::now(),
                loaded_at: None,
                last_post: None,
                height: None,
                console: Vec::new(),
                omitted_console: 0,
            });
            st.view_dirty = true;
            true
        }
    };

    if inserted {
        s.rpc.fire::<methods::AnswerPagePreview>((
            req.id.clone(),
            types::PagePreviewAnswer::Started {
                client: types::Client::Desktop,
            },
            Some(req.session.clone()),
        ));
        tx.wake_after(Duration::from_millis(SETTLE_MS));
    }
}

/// Cancel an active page-preview probe when the engine resolves it.
pub fn on_resolved(id: &str) {
    let removed = {
        let Ok(mut st) = store().lock() else {
            return;
        };
        let before = st.runs.len();
        st.runs.retain(|r| r.id != id);
        let changed = st.runs.len() != before;
        if changed {
            st.view_dirty = true;
        }
        changed
    };
    if removed {
        wake_ui();
    }
}

/// Handle events emitted by one hidden preview `crate::web::web_view`.
fn on_web_event(_s: &mut State, run_id: &str, ev: WebEvent, tx: &mut Tx) {
    let now = Instant::now();
    let mut next_wake: Option<Duration> = None;

    {
        let Ok(mut st) = store().lock() else {
            return;
        };
        let Some(run) = st.runs.iter_mut().find(|r| r.id == run_id) else {
            return;
        };
        match ev {
            WebEvent::Loading(false) => {
                if run.loaded_at.is_none() {
                    run.loaded_at = Some(now);
                }
            }
            WebEvent::ContentHeight(h) => {
                if h.is_finite() && h > 0.0 {
                    run.height = Some(h.round().clamp(1.0, (MAX_HEIGHT * 4) as f32) as u32);
                    run.last_post = Some(now);
                    if run.loaded_at.is_none() {
                        run.loaded_at = Some(now);
                    }
                }
            }
            WebEvent::Console { level, text } => {
                let mapped = map_console_level(&level);
                let clipped = truncate_chars(&text, CONSOLE_CHARS);
                if run.console.len() < CONSOLE_MAX {
                    run.console.push(types::ConsoleLine {
                        level: mapped,
                        text: clipped,
                    });
                } else {
                    run.omitted_console = run.omitted_console.saturating_add(1);
                }
                run.last_post = Some(now);
            }
            WebEvent::Loading(true)
            | WebEvent::Message(_)
            | WebEvent::TitleChanged(_)
            | WebEvent::UrlChanged(_)
            | WebEvent::LinkClicked(_) => return,
        }

        let due = run.due_at();
        next_wake = Some(due.saturating_duration_since(now));
    }

    if let Some(delay) = next_wake {
        tx.wake_after(delay.max(Duration::from_millis(16)));
    }
}

/// Advance settle/timeout deadlines for active page-preview probes.
///
/// Returns `true` only when the set of mounted offscreen preview hosts changed.
pub fn poll(_s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let mut completed: Vec<PreviewRun> = Vec::new();
    let mut next_wake: Option<Duration> = None;
    let mut view_changed = false;

    {
        let Ok(mut st) = store().lock() else {
            return false;
        };
        if st.view_dirty {
            st.view_dirty = false;
            view_changed = true;
        }
        if st.runs.is_empty() {
            return view_changed;
        }

        let mut i = 0;
        while i < st.runs.len() {
            let due = st.runs[i].due_at();
            if now >= due {
                completed.push(st.runs.remove(i));
                view_changed = true;
            } else {
                let rem = due.saturating_duration_since(now);
                next_wake = Some(match next_wake {
                    Some(cur) => cur.min(rem),
                    None => rem,
                });
                i += 1;
            }
        }
    }

    for run in completed {
        let id = run.id.clone();
        let sid = Some(run.session.clone());
        let rpc = run.rpc.clone();
        let answer = run.into_answer();
        rpc.fire::<methods::AnswerPagePreview>((id, answer, sid));
    }

    if let Some(delay) = next_wake {
        tx.wake_after(delay.max(Duration::from_millis(25)));
    }

    view_changed
}

/// Mount hidden offscreen `web_view` slots for any active `ArtifactPagePreviewRequested` runs.
///
/// Renders an empty zero-size element when idle so there is zero layout or WebView overhead.
pub fn host_view(_s: &State, cx: &mut Cx<State>) -> El {
    let active: Vec<(String, u32, WebSpec)> = {
        let Ok(st) = store().lock() else {
            return el().key("snap/preview-host").w(0.0).h(0.0);
        };
        if st.runs.is_empty() {
            return el().key("snap/preview-host").w(0.0).h(0.0);
        }
        st.runs
            .iter()
            .map(|r| (r.id.clone(), r.width, r.spec.clone()))
            .collect()
    };

    let mut host = el().key("snap/preview-host").w(0.0).h(0.0);
    for (id, width, spec) in active {
        let run_id = id.clone();
        let view = web_view(&spec, cx, move |s, ev, tx| {
            on_web_event(s, &run_id, ev, tx);
        });
        let slot = el()
            .key(format!("snap/preview-slot/{id}"))
            .pin(Some(-10_000.0), Some(0.0), None, None)
            .w(width as f32)
            .h(800.0)
            .opacity(0.0)
            .child(view);
        host = host.child(slot);
    }
    host
}

fn map_console_level(raw: &str) -> types::ConsoleLevel {
    match raw.to_ascii_lowercase().as_str() {
        "error" | "err" => types::ConsoleLevel::Error,
        "warn" | "warning" => types::ConsoleLevel::Warning,
        "info" => types::ConsoleLevel::Info,
        _ => types::ConsoleLevel::Log,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}
