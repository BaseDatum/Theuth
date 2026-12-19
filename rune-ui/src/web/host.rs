//! Live OS web view host (`wry` 0.58) mounted inside Rune via [`rune::NativeView`].
//!
//! Architecture:
//! - One `wry::WebView` per [`WebSpec::key`], lazily attached as a child of its [`rune::NativeView`]
//!   container on the first [`poll`] once [`rune::NativeView::in_window`] reports `true` (because
//!   `wry`'s macOS `build_as_child` requires the parent `NSView` to already belong to an `NSWindow`).
//! - Rune's `El::native_view(&slot)` tracks layout bounds, scroll clipping, rounded corners,
//!   opacity, modal hiding, and non-modal overlay occlusion cutouts automatically.
//! - Unmounted views are parked (hidden) after [`PARK_AFTER`] (80 ms) so rapid reparenting/scroll
//!   recycling does not destroy page state, and dropped after [`DROP_GRACE`] (15 s).
//! - Simultaneously live OS web views are bounded by an LRU cap ([`MAX_LIVE_WEBVIEWS`] = 12) that
//!   evicts parked/unmounted views first and then the least-recently-rendered view.
//! - Zero blocking IO on the UI thread: `WebSource::File` reads happen on a worker thread inside
//!   [`super::protocol::handle_async_request`], and Safari UA discovery runs in [`super::safari_ua`].
//! - Zero idle frame wakes: [`poll`] short-circuits in O(1) when no IPC events, commands, pending
//!   mounts, or park/drop timers are due, and returns `true` only when visible state changed.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::{Cx, El, NativeView, Tx, Waker, el};
use serde_json::Value;
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebView, WebViewBuilder};

use super::ipc::{self, DecodedIpc};
use super::protocol;
use super::safari_ua;
use super::snapshot;
use super::theme;
use super::{WebEvent, WebHeight, WebNav, WebSandbox, WebSource, WebSpec};
use crate::theme::tok;

/// Maximum number of simultaneously live OS `wry::WebView` instances.
const MAX_LIVE_WEBVIEWS: usize = 12;
/// Delay after unmount before hiding the OS web view (avoids flicker across brief reparents).
const PARK_AFTER: Duration = Duration::from_millis(80);
/// Delay after unmount before destroying the OS web view and freeing its protocol token.
const DROP_GRACE: Duration = Duration::from_secs(15);
/// Default reserved height for `WebHeight::Content` before the first measurement (`HtmlPage.tsx`).
const RESERVE_HEIGHT: f32 = 240.0;
/// Rate limit between external link clicks per view (`HtmlPage.tsx`: `OPEN_INTERVAL = 1000`).
const LINK_OPEN_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum queued commands per view before creation completes.
const MAX_PENDING_CMDS: usize = 64;
/// Maximum orphan keys buffered before their first `web_view` call.
const MAX_ORPHAN_KEYS: usize = 32;
/// Retry budget while waiting for Rune's first present to attach `NativeView` to a window.
const MAX_CREATE_RETRIES: u8 = 20;

type EventHandler = Rc<dyn Fn(&mut dyn Any, WebEvent, &mut Tx)>;

enum HostCommand {
    Post { key: String, message: Value },
    Eval { key: String, js: String },
    Navigate { key: String, action: WebNav },
}

enum PendingCmd {
    Post(Value),
    Eval(String),
    Navigate(WebNav),
}

struct QueuedEvent {
    key: String,
    event: WebEvent,
}

struct QueuedReply {
    key: String,
    reply: Value,
}

static WAKER: OnceLock<Waker> = OnceLock::new();
static LAST_DARK: AtomicBool = AtomicBool::new(false);
static HAS_WORK: AtomicBool = AtomicBool::new(false);
static WEB_REVISION: AtomicU64 = AtomicU64::new(0);
static CMD_QUEUE: OnceLock<Mutex<VecDeque<HostCommand>>> = OnceLock::new();
static EVENT_QUEUE: OnceLock<Mutex<VecDeque<QueuedEvent>>> = OnceLock::new();
static REPLY_QUEUE: OnceLock<Mutex<VecDeque<QueuedReply>>> = OnceLock::new();

/// Monotonic revision incremented only when a web view's visible layout or event state changes.
/// Safe to hash into `rune::memo` version keys (zero overhead at idle).
pub fn revision() -> u64 {
    WEB_REVISION.load(Ordering::Relaxed)
}

fn cmd_queue() -> &'static Mutex<VecDeque<HostCommand>> {
    CMD_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn event_queue() -> &'static Mutex<VecDeque<QueuedEvent>> {
    EVENT_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn reply_queue() -> &'static Mutex<VecDeque<QueuedReply>> {
    REPLY_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Register the Rune event-loop [`Waker`] and prewarm Safari UA detection off-thread.
pub fn setup(waker: Waker) {
    let _ = WAKER.set(waker);
    safari_ua::prewarm();
    if HAS_WORK.load(Ordering::Acquire) {
        wake();
    }
}

/// Wake the Rune event loop from any thread (WebKit callbacks, worker threads, command setters).
pub(crate) fn wake() {
    if let Some(w) = WAKER.get() {
        w();
    }
}

/// Return the most recently observed app appearance (`cx.system_dark()`).
pub(crate) fn last_dark() -> bool {
    LAST_DARK.load(Ordering::Relaxed)
}

fn mark_work_and_wake() {
    HAS_WORK.store(true, Ordering::Release);
    wake();
}

fn push_event(key: &str, event: WebEvent) {
    let mut q = event_queue().lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(QueuedEvent {
        key: key.to_owned(),
        event,
    });
    drop(q);
    mark_work_and_wake();
}

fn push_reply(key: &str, reply: Value) {
    let mut q = reply_queue().lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(QueuedReply {
        key: key.to_owned(),
        reply,
    });
    drop(q);
    mark_work_and_wake();
}

/// Enqueue a host -> page `postMessage` payload for `key`.
pub fn web_post(key: &str, message: &Value) {
    let mut q = cmd_queue().lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(HostCommand::Post {
        key: key.to_owned(),
        message: message.clone(),
    });
    drop(q);
    mark_work_and_wake();
}

/// Enqueue a JS evaluation for `key`.
pub fn web_eval(key: &str, js: &str) {
    let mut q = cmd_queue().lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(HostCommand::Eval {
        key: key.to_owned(),
        js: js.to_owned(),
    });
    drop(q);
    mark_work_and_wake();
}

/// Enqueue a navigation command for `key`.
pub fn web_navigate(key: &str, action: WebNav) {
    let mut q = cmd_queue().lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(HostCommand::Navigate {
        key: key.to_owned(),
        action,
    });
    drop(q);
    mark_work_and_wake();
}

struct ViewEntry {
    slot: NativeView,
    spec: WebSpec,
    dark: bool,
    webview: Option<WebView>,
    page_token: Option<String>,
    mounted: bool,
    unmounted_since: Option<Instant>,
    parked: bool,
    park_wake_scheduled: bool,
    drop_wake_scheduled: bool,
    last_used_seq: u64,
    measured_height: Option<f32>,
    layout_size: Option<(f32, f32)>,
    create_retries: u8,
    last_link_click: Option<Instant>,
    on_event: Option<EventHandler>,
    pending_cmds: VecDeque<PendingCmd>,
    needs_rebuild: bool,
    needs_reload: bool,
    needs_theme_push: bool,
    loading: bool,
}

impl ViewEntry {
    fn new(spec: WebSpec, dark: bool, seq: u64) -> Self {
        Self {
            slot: NativeView::new(),
            spec,
            dark,
            webview: None,
            page_token: None,
            mounted: true,
            unmounted_since: None,
            parked: false,
            park_wake_scheduled: false,
            drop_wake_scheduled: false,
            last_used_seq: seq,
            measured_height: None,
            layout_size: None,
            create_retries: 0,
            last_link_click: None,
            on_event: None,
            pending_cmds: VecDeque::new(),
            needs_rebuild: false,
            needs_reload: false,
            needs_theme_push: false,
            loading: true,
        }
    }

    fn destroy_webview(&mut self) {
        self.webview = None;
        if let Some(tok) = self.page_token.take() {
            protocol::drop_token(&tok);
        }
        self.slot.set_occupied(false);
        self.parked = false;
        self.create_retries = 0;
    }

    fn push_pending_cmd(&mut self, cmd: PendingCmd) {
        while self.pending_cmds.len() >= MAX_PENDING_CMDS {
            self.pending_cmds.pop_front();
        }
        self.pending_cmds.push_back(cmd);
    }

    fn flush_pending_cmds(&mut self) {
        let Some(wv) = self.webview.as_ref() else {
            return;
        };
        while let Some(cmd) = self.pending_cmds.pop_front() {
            exec_cmd(wv, &cmd);
        }
    }
}

#[derive(Default)]
struct WebHost {
    entries: HashMap<String, ViewEntry>,
    orphan_cmds: HashMap<String, VecDeque<PendingCmd>>,
    seq: u64,
}

impl WebHost {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn has_pending_mount_or_update(&self) -> bool {
        self.entries.values().any(|e| {
            e.needs_rebuild
                || e.needs_reload
                || e.needs_theme_push
                || (e.mounted && e.webview.is_none() && e.create_retries < MAX_CREATE_RETRIES)
        })
    }

    fn has_pending_lifecycle_work(&self) -> bool {
        self.has_pending_mount_or_update()
            || self.entries.values().any(|e| e.unmounted_since.is_some())
    }

    fn enforce_lru_cap(&mut self, keep_key: &str) {
        let mut live_count = self
            .entries
            .values()
            .filter(|e| e.webview.is_some())
            .count();
        while live_count >= MAX_LIVE_WEBVIEWS {
            let victim_key = self
                .entries
                .iter()
                .filter(|(k, e)| k.as_str() != keep_key && e.webview.is_some())
                .min_by_key(|(_, e)| {
                    // Evict parked/unmounted views before visible ones, then oldest LRU sequence.
                    let tier: u8 = if e.parked || !e.mounted { 0 } else { 1 };
                    (tier, e.last_used_seq)
                })
                .map(|(k, _)| k.clone());
            let Some(victim_key) = victim_key else {
                break;
            };
            if let Some(victim) = self.entries.get_mut(&victim_key) {
                victim.destroy_webview();
                live_count = live_count.saturating_sub(1);
            } else {
                break;
            }
        }
    }
}

thread_local! {
    static HOST: RefCell<WebHost> = RefCell::new(WebHost::default());
}

/// Render a hosted OS web view element for `spec`, delivering events to `on_event`.
pub fn web_view<S: 'static>(
    spec: &WebSpec,
    cx: &mut Cx<S>,
    on_event: impl Fn(&mut S, WebEvent, &mut Tx) + 'static,
) -> El {
    let dark = cx.system_dark();
    LAST_DARK.store(dark, Ordering::Relaxed);
    let t = tok(cx);

    let handler: EventHandler = Rc::new(move |state_any: &mut dyn Any, ev: WebEvent, tx: &mut Tx| {
        if let Some(state) = state_any.downcast_mut::<S>() {
            on_event(state, ev, tx);
        }
    });

    let (slot, height_px, loading, should_wake) = HOST.with(|cell| {
        let mut host = cell.borrow_mut();
        let seq = host.next_seq();
        let orphan = host.orphan_cmds.remove(&spec.key);

        let entry = host
            .entries
            .entry(spec.key.clone())
            .or_insert_with(|| ViewEntry::new(spec.clone(), dark, seq));

        if let Some(cmds) = orphan {
            for cmd in cmds {
                entry.push_pending_cmd(cmd);
            }
        }

        // Detect configuration or content changes against the live webview.
        if entry.webview.is_some() {
            if entry.spec.sandbox != spec.sandbox || entry.spec.transparent != spec.transparent {
                entry.needs_rebuild = true;
                entry.measured_height = None;
                entry.loading = true;
            } else if entry.spec.source != spec.source {
                entry.needs_reload = true;
                entry.measured_height = None;
                entry.loading = true;
            } else if entry.spec.themed != spec.themed || (spec.themed && entry.dark != dark) {
                entry.needs_theme_push = true;
            }
        }

        entry.spec = spec.clone();
        entry.dark = dark;
        entry.on_event = Some(handler);
        entry.last_used_seq = seq;
        entry.mounted = true;
        entry.unmounted_since = None;
        entry.park_wake_scheduled = false;
        entry.drop_wake_scheduled = false;

        if entry.parked {
            if let Some(wv) = &entry.webview {
                let _ = wv.set_visible(true);
            }
            entry.parked = false;
        }

        let height_px = match spec.height {
            WebHeight::Fixed(h) => Some(h.max(1.0)),
            WebHeight::Content { min, max } => {
                let min_h = min.max(1.0);
                let raw = entry.measured_height.unwrap_or(RESERVE_HEIGHT);
                let clamped = match max {
                    Some(hi) => raw.clamp(min_h, hi.max(min_h)),
                    None => raw.max(min_h),
                };
                Some(clamped)
            }
            WebHeight::Fill => None,
        };

        let should_wake = !rune::is_headless()
            && (entry.needs_rebuild
                || entry.needs_reload
                || entry.needs_theme_push
                || (entry.webview.is_none() && entry.slot.in_window()));

        (entry.slot.clone(), height_px, entry.loading, should_wake)
    });

    if should_wake {
        mark_work_and_wake();
    }

    let layout_key = spec.key.clone();
    let mount_key = spec.key.clone();
    let unmount_key = spec.key.clone();

    let mut box_el = el()
        .key(format!("web/{}", spec.key))
        .w_full()
        .min_w(0.0);

    box_el = match height_px {
        Some(h) => box_el.h(h),
        None => box_el.grow(1.0).h_full().min_h(0.0),
    };

    if !spec.transparent {
        box_el = box_el.fill(if loading { t.card } else { t.background });
    }

    box_el
        .native_view(&slot)
        .on_layout_any(move |[_, _, w, h], tx| {
            on_slot_layout(&layout_key, w, h);
            tx.live_only();
        })
        .on_mount_any(move |tx| {
            on_slot_mount(&mount_key, tx);
        })
        .on_unmount_any(move |tx| {
            on_slot_unmount(&unmount_key, tx);
        })
}

fn on_slot_layout(key: &str, w: f32, h: f32) {
    let w = w.max(1.0);
    let h = h.max(1.0);
    HOST.with(|cell| {
        let mut host = cell.borrow_mut();
        let Some(entry) = host.entries.get_mut(key) else {
            return;
        };
        let changed = match entry.layout_size {
            Some((pw, ph)) => (pw - w).abs() >= 0.5 || (ph - h).abs() >= 0.5,
            None => true,
        };
        if !changed {
            return;
        }
        entry.layout_size = Some((w, h));
        // On macOS, Rune's `RuneNativeViewContainer` automatically resizes direct subviews to
        // `container.bounds` on layout. On Windows / Linux, push updated bounds to wry directly.
        #[cfg(not(target_os = "macos"))]
        if let Some(wv) = &entry.webview {
            let _ = wv.set_bounds(Rect {
                position: LogicalPosition::new(0.0, 0.0).into(),
                size: LogicalSize::new(f64::from(w), f64::from(h)).into(),
            });
        }
    });
}

fn on_slot_mount(key: &str, tx: &mut Tx) {
    let needs_wake = HOST.with(|cell| {
        let mut host = cell.borrow_mut();
        let Some(entry) = host.entries.get_mut(key) else {
            return false;
        };
        entry.mounted = true;
        entry.unmounted_since = None;
        entry.park_wake_scheduled = false;
        entry.drop_wake_scheduled = false;
        if entry.parked {
            if let Some(wv) = &entry.webview {
                let _ = wv.set_visible(true);
            }
            entry.parked = false;
        }
        entry.webview.is_none() && !rune::is_headless()
    });
    tx.live_only();
    if needs_wake {
        HAS_WORK.store(true, Ordering::Release);
        // Wait one frame so Rune's present step attaches `NativeView` into the host `NSWindow`.
        tx.wake_after(Duration::from_millis(16));
    }
}

fn on_slot_unmount(key: &str, tx: &mut Tx) {
    let schedule_park = HOST.with(|cell| {
        let mut host = cell.borrow_mut();
        let Some(entry) = host.entries.get_mut(key) else {
            return false;
        };
        entry.mounted = false;
        if entry.unmounted_since.is_none() {
            entry.unmounted_since = Some(Instant::now());
        }
        entry.webview.is_some()
    });
    tx.live_only();
    if schedule_park {
        HAS_WORK.store(true, Ordering::Release);
        tx.wake_after(PARK_AFTER);
    }
}

/// Drain pending web view events/commands, materialize mounted `wry::WebView`s, and run park/drop
/// sweeps. Returns `true` only when visible state or layout height changed.
pub fn poll<S: 'static>(state: &mut S, _now: f64, tx: &mut Tx) -> bool {
    snapshot::pump_main_thread();

    let had_flag = HAS_WORK.swap(false, Ordering::AcqRel);
    let has_lifecycle = HOST.with(|cell| cell.borrow().has_pending_lifecycle_work());
    if !had_flag && !has_lifecycle {
        return false;
    }

    let mut changed = false;

    // 1. Materialize newly-mounted webviews, apply rebuilds/reloads, and push live theme updates.
    if !rune::is_headless() {
        let mut retry_wake = false;
        HOST.with(|cell| {
            let mut host = cell.borrow_mut();
            if !host.has_pending_mount_or_update() {
                return;
            }
            let keys: Vec<String> = host.entries.keys().cloned().collect();
            for key in keys {
                let action = {
                    let Some(entry) = host.entries.get_mut(&key) else {
                        continue;
                    };
                    if entry.needs_rebuild {
                        entry.destroy_webview();
                        entry.needs_rebuild = false;
                        entry.needs_reload = false;
                        entry.needs_theme_push = false;
                    }
                    if entry.mounted && entry.webview.is_none() {
                        if entry.slot.in_window() {
                            LifecycleAction::Create
                        } else if entry.create_retries < MAX_CREATE_RETRIES {
                            entry.create_retries = entry.create_retries.saturating_add(1);
                            retry_wake = true;
                            LifecycleAction::None
                        } else {
                            LifecycleAction::None
                        }
                    } else if entry.needs_reload && entry.webview.is_some() {
                        LifecycleAction::Reload
                    } else if entry.needs_theme_push && entry.webview.is_some() {
                        LifecycleAction::ThemePush
                    } else {
                        LifecycleAction::None
                    }
                };

                match action {
                    LifecycleAction::Create => {
                        host.enforce_lru_cap(&key);
                        if let Some(entry) = host.entries.get_mut(&key) {
                            match build_webview(&key, entry) {
                                Ok((wv, token)) => {
                                    entry.webview = Some(wv);
                                    entry.page_token = token;
                                    entry.slot.set_occupied(true);
                                    entry.create_retries = 0;
                                    entry.needs_reload = false;
                                    entry.needs_theme_push = false;
                                    entry.flush_pending_cmds();
                                }
                                Err(err) => {
                                    eprintln!(
                                        "[web] failed to create child webview ({key}): {err}"
                                    );
                                    entry.create_retries = MAX_CREATE_RETRIES;
                                }
                            }
                        }
                    }
                    LifecycleAction::Reload => {
                        if let Some(entry) = host.entries.get_mut(&key) {
                            let (new_token, url) = prepare_source(
                                &entry.spec.source,
                                entry.dark,
                                entry.spec.transparent,
                                entry.spec.themed,
                            );
                            if let Some(wv) = &entry.webview {
                                let _ = wv.load_url(&url);
                            }
                            if let Some(old_tok) = std::mem::replace(&mut entry.page_token, new_token)
                            {
                                protocol::drop_token(&old_tok);
                            }
                            entry.needs_reload = false;
                            entry.needs_theme_push = false;
                            entry.loading = true;
                        }
                    }
                    LifecycleAction::ThemePush => {
                        if let Some(entry) = host.entries.get_mut(&key) {
                            if let Some(wv) = &entry.webview {
                                if entry.spec.themed {
                                    let js = theme::theme_update_script(
                                        entry.dark,
                                        entry.spec.transparent,
                                    );
                                    let _ = wv.evaluate_script(&js);
                                }
                            }
                            entry.needs_theme_push = false;
                        }
                    }
                    LifecycleAction::None => {}
                }
            }
        });
        if retry_wake {
            HAS_WORK.store(true, Ordering::Release);
            tx.wake_after(Duration::from_millis(16));
        }
    }

    // 2. Drain pending auto-replies (e.g. `ui/open-link` JSON-RPC acks for `Artifact` views).
    let replies: Vec<QueuedReply> = {
        let mut q = reply_queue().lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    };
    if !replies.is_empty() {
        HOST.with(|cell| {
            let mut host = cell.borrow_mut();
            for item in replies {
                if let Some(entry) = host.entries.get_mut(&item.key) {
                    if let Some(wv) = &entry.webview {
                        let js = theme::host_message_script(&item.reply);
                        let _ = wv.evaluate_script(&js);
                    } else {
                        entry.push_pending_cmd(PendingCmd::Post(item.reply));
                    }
                }
            }
        });
    }

    // 3. Drain host -> page command queue (`web_post`, `web_eval`, `web_navigate`).
    let cmds: Vec<HostCommand> = {
        let mut q = cmd_queue().lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    };
    if !cmds.is_empty() {
        HOST.with(|cell| {
            let mut host = cell.borrow_mut();
            for cmd in cmds {
                let (key, pending) = match cmd {
                    HostCommand::Post { key, message } => (key, PendingCmd::Post(message)),
                    HostCommand::Eval { key, js } => (key, PendingCmd::Eval(js)),
                    HostCommand::Navigate { key, action } => (key, PendingCmd::Navigate(action)),
                };
                if let Some(entry) = host.entries.get_mut(&key) {
                    if let Some(wv) = &entry.webview {
                        exec_cmd(wv, &pending);
                    } else {
                        entry.push_pending_cmd(pending);
                    }
                } else {
                    if host.orphan_cmds.len() >= MAX_ORPHAN_KEYS
                        && !host.orphan_cmds.contains_key(&key)
                        && let Some(first_key) = host.orphan_cmds.keys().next().cloned()
                    {
                        host.orphan_cmds.remove(&first_key);
                    }
                    let q = host.orphan_cmds.entry(key).or_default();
                    while q.len() >= MAX_PENDING_CMDS {
                        q.pop_front();
                    }
                    q.push_back(pending);
                }
            }
        });
    }

    // 4. Drain page -> host events and dispatch to each entry's `on_event` (outside the RefCell borrow).
    let events: Vec<QueuedEvent> = {
        let mut q = event_queue().lock().unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    };
    for item in events {
        let dispatch = HOST.with(|cell| {
            let mut host = cell.borrow_mut();
            let Some(entry) = host.entries.get_mut(&item.key) else {
                return EventDispatch::Drop;
            };
            match &item.event {
                WebEvent::ContentHeight(h) => {
                    let prev = entry.measured_height;
                    if let Some(p) = prev
                        && (p - *h).abs() < 0.5
                    {
                        return EventDispatch::Drop;
                    }
                    entry.measured_height = Some(*h);
                }
                WebEvent::Loading(l) => {
                    if entry.loading == *l {
                        // Still forward initial Finished/Started changes; deduplicate identical repeats.
                        return EventDispatch::Drop;
                    }
                    entry.loading = *l;
                }
                WebEvent::LinkClicked(_) => {
                    let now = Instant::now();
                    if let Some(prev) = entry.last_link_click
                        && now.saturating_duration_since(prev) < LINK_OPEN_INTERVAL
                    {
                        return EventDispatch::Drop;
                    }
                    entry.last_link_click = Some(now);
                }
                _ => {}
            }
            match entry.on_event.clone() {
                Some(handler) => EventDispatch::Call(handler),
                None => EventDispatch::Fallback,
            }
        });

        match dispatch {
            EventDispatch::Drop => {}
            EventDispatch::Call(handler) => {
                (handler)(state as &mut dyn Any, item.event, tx);
                changed = true;
            }
            EventDispatch::Fallback => match item.event {
                WebEvent::ContentHeight(_) | WebEvent::Loading(_) => {
                    changed = true;
                }
                WebEvent::LinkClicked(url) if ipc::is_http_url(&url) => {
                    let _ = tx.open_url(&url);
                }
                _ => {}
            },
        }
    }

    // 5. Park and drop sweep for unmounted views.
    let mut next_wake: Option<Duration> = None;
    HOST.with(|cell| {
        let mut host = cell.borrow_mut();
        let now = Instant::now();
        let mut to_remove = Vec::new();
        for (key, entry) in &mut host.entries {
            let Some(since) = entry.unmounted_since else {
                continue;
            };
            let elapsed = now.saturating_duration_since(since);
            if elapsed >= DROP_GRACE {
                entry.destroy_webview();
                if entry.pending_cmds.is_empty() {
                    to_remove.push(key.clone());
                } else {
                    entry.unmounted_since = None;
                }
            } else if elapsed >= PARK_AFTER {
                if !entry.parked {
                    if let Some(wv) = &entry.webview {
                        let _ = wv.set_visible(false);
                    }
                    entry.parked = true;
                }
                if !entry.drop_wake_scheduled {
                    entry.drop_wake_scheduled = true;
                    let rem = DROP_GRACE.saturating_sub(elapsed);
                    next_wake = Some(next_wake.map_or(rem, |cur| cur.min(rem)));
                }
            } else if !entry.park_wake_scheduled {
                entry.park_wake_scheduled = true;
                let rem = PARK_AFTER.saturating_sub(elapsed);
                next_wake = Some(next_wake.map_or(rem, |cur| cur.min(rem)));
            }
        }
        for key in to_remove {
            host.entries.remove(&key);
        }
    });
    if let Some(delay) = next_wake {
        tx.wake_after(delay);
    }

    if changed {
        WEB_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

enum LifecycleAction {
    None,
    Create,
    Reload,
    ThemePush,
}

enum EventDispatch {
    Drop,
    Call(EventHandler),
    Fallback,
}

/// Register `source` with the `theuth-page` custom protocol (for inline HTML / local files) or
/// normalize a remote URL, returning `(optional_token, load_url)`.
pub(crate) fn prepare_source(
    source: &WebSource,
    dark: bool,
    transparent: bool,
    themed: bool,
) -> (Option<String>, String) {
    match source {
        WebSource::Html { html, base_url } => {
            let injected =
                theme::inject_html_head(html, base_url.as_deref(), dark, transparent, themed);
            let (token, url) = protocol::put_html(injected);
            (Some(token), url)
        }
        WebSource::File(path) => {
            // Serve asynchronously off the UI thread via `protocol::handle_async_request`.
            let (token, url) = protocol::put_file(path.clone(), None);
            (Some(token), url)
        }
        WebSource::Url(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                (None, "about:blank".to_owned())
            } else {
                (None, trimmed.to_owned())
            }
        }
    }
}

fn background_rgba(dark: bool, transparent: bool) -> (u8, u8, u8, u8) {
    if transparent {
        (0, 0, 0, 0)
    } else if dark {
        // `--background` dark (`#12100e`)
        (0x12, 0x10, 0x0e, 0xff)
    } else {
        // `--background` light (`#e8dcc8`)
        (0xe8, 0xdc, 0xc8, 0xff)
    }
}

fn build_webview(key: &str, entry: &ViewEntry) -> Result<(WebView, Option<String>), String> {
    let spec = &entry.spec;
    let sandbox = spec.sandbox;
    let (token, url) = prepare_source(&spec.source, entry.dark, spec.transparent, spec.themed);

    let (w, h) = entry.layout_size.unwrap_or_else(|| match spec.height {
        WebHeight::Fixed(fh) => (640.0, fh.max(1.0)),
        WebHeight::Content { min, .. } => (640.0, min.max(RESERVE_HEIGHT)),
        WebHeight::Fill => (640.0, 480.0),
    });

    let init_js = theme::init_script(sandbox, spec.themed, spec.transparent, entry.dark, false);

    let ipc_key = key.to_owned();
    let nav_key = key.to_owned();
    let new_win_key = key.to_owned();
    let title_key = key.to_owned();
    let load_key = key.to_owned();

    let mut builder = WebViewBuilder::new()
        .with_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(f64::from(w), f64::from(h)).into(),
        })
        .with_transparent(spec.transparent)
        .with_background_color(background_rgba(entry.dark, spec.transparent))
        .with_visible(true)
        .with_focused(false)
        .with_initialization_script(init_js)
        .with_asynchronous_custom_protocol(
            protocol::SCHEME.to_owned(),
            protocol::handle_async_request,
        )
        .with_ipc_handler(move |req| match ipc::decode_ipc(req.body(), sandbox) {
            DecodedIpc::Events { events, reply } => {
                if let Some(r) = reply {
                    push_reply(&ipc_key, r);
                }
                for ev in events {
                    push_event(&ipc_key, ev);
                }
            }
            DecodedIpc::SnapshotReady { height } => {
                push_event(&ipc_key, WebEvent::ContentHeight(height));
            }
            DecodedIpc::Ignore => {}
        })
        .with_navigation_handler(move |target_url| match sandbox {
            WebSandbox::Browser => {
                if is_allowed_browser_url(&target_url) {
                    push_event(&nav_key, WebEvent::UrlChanged(target_url));
                    true
                } else {
                    false
                }
            }
            WebSandbox::Artifact | WebSandbox::McpApp => {
                if is_allowed_sandbox_url(&target_url) {
                    true
                } else {
                    if ipc::is_http_url(&target_url) {
                        push_event(&nav_key, WebEvent::LinkClicked(target_url));
                    }
                    false
                }
            }
        })
        .with_new_window_req_handler(move |target_url, _features| {
            if ipc::is_http_url(&target_url) {
                push_event(&new_win_key, WebEvent::LinkClicked(target_url));
            }
            NewWindowResponse::Deny
        })
        .with_document_title_changed_handler(move |title| {
            push_event(&title_key, WebEvent::TitleChanged(title));
        })
        .with_on_page_load_handler(move |event, loaded_url| match event {
            PageLoadEvent::Started => {
                push_event(&load_key, WebEvent::Loading(true));
            }
            PageLoadEvent::Finished => {
                if matches!(sandbox, WebSandbox::Browser) && !loaded_url.is_empty() {
                    push_event(&load_key, WebEvent::UrlChanged(loaded_url));
                }
                push_event(&load_key, WebEvent::Loading(false));
            }
        })
        .with_url(&url);

    if matches!(sandbox, WebSandbox::Browser)
        && let Some(ua) = safari_ua::browser_user_agent()
    {
        builder = builder.with_user_agent(ua);
    }

    match builder.build_as_child(&entry.slot) {
        Ok(wv) => Ok((wv, token)),
        Err(err) => {
            if let Some(tok) = token {
                protocol::drop_token(&tok);
            }
            Err(err.to_string())
        }
    }
}

fn is_allowed_sandbox_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    protocol::is_page_url(trimmed)
        || lower == "about:blank"
        || lower.starts_with("about:srcdoc")
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
}

fn is_allowed_browser_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    ipc::is_http_url(trimmed)
        || protocol::is_page_url(trimmed)
        || lower == "about:blank"
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
}

fn exec_cmd(wv: &WebView, cmd: &PendingCmd) {
    match cmd {
        PendingCmd::Post(message) => {
            let js = theme::host_message_script(message);
            let _ = wv.evaluate_script(&js);
        }
        PendingCmd::Eval(js) => {
            let _ = wv.evaluate_script(js);
        }
        PendingCmd::Navigate(action) => match action {
            WebNav::Back => {
                let _ = wv.go_back();
            }
            WebNav::Forward => {
                let _ = wv.go_forward();
            }
            WebNav::Reload => {
                let _ = wv.reload();
            }
            WebNav::Stop => {
                stop_loading(wv);
            }
            WebNav::Go(url) => {
                let _ = wv.load_url(url);
            }
        },
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn stop_loading(wv: &WebView) {
    use wry::WebViewExtMacOS;
    let wk = wv.webview();
    // SAFETY: `WebView` is always accessed on the main AppKit thread; `stopLoading` cancels
    // any in-flight navigation on the underlying `WKWebView`.
    unsafe { wk.stopLoading() };
}

#[cfg(not(target_os = "macos"))]
fn stop_loading(wv: &WebView) {
    let _ = wv.evaluate_script("try { window.stop(); } catch (_) {}");
}
