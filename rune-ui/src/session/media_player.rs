//! MediaPlayerCard, VideoCard, and AudioCard (transport, scrub bar, waveform peaks, captions,
//! thumbnails, speed/volume/mute, A-B loop, regions, paused-frame annotations).
//! Lane: `session-media`.
//! React source:
//! - `crates/desktop/ui/src/components/media/player/MediaPlayerCard.tsx`
//! - `crates/desktop/ui/src/components/media/player/VideoCard.tsx`
//! - `crates/desktop/ui/src/components/media/player/AudioCard.tsx`
//! - `crates/desktop/ui/src/components/media/player/{types,captions,peaks,thumbnails,transport,dispatcher}.ts`
//! - `crates/desktop/ui/src/components/media/player/AnnotationBridge.tsx`

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use rune::{
    Color, Cursor, Cx, Drag, El, EscapeBand, Key, KeyEvent, LineCap, Live, LiveRev, LiveText,
    Phase, PointerEvent, Shape, Tx, canvas_with, canvas_with_live, col, el, row, spacer, text,
};
use rune_kit::media_viewer::ViewerCamera;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus, media_annotations, media_image};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{OVERLAY_MODALS, overlay_fade_transition, scrim_color};

// ---------------------------------------------------------------------------
// Media classification & spec types (port of `player/types.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptionCue {
    pub start_ms: f64,
    pub end_ms: f64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptionTrack {
    pub lang: String,
    pub label: String,
    pub cues: Vec<CaptionCue>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaRegion {
    pub id: String,
    pub label: String,
    pub start_ms: f64,
    pub end_ms: f64,
}

#[derive(Clone, Debug)]
pub struct MediaPlayerSpec {
    pub card_id: String,
    pub kind: MediaKind,
    pub title: String,
    pub path: String,
    pub mime: String,
    pub duration_ms: f64,
    pub initial_time_ms: f64,
    pub fps: f32,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub bytes: Option<u64>,
    pub inline_playback: bool,
    pub playback_note: Option<String>,
    pub peaks: Vec<f32>,
    pub caption_tracks: Vec<CaptionTrack>,
    pub initial_captions_on: bool,
    pub initial_regions: Vec<MediaRegion>,
    pub initial_notes: Vec<crate::wire::types::MediaNote>,
    pub agent_highlight: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Transport & dispatcher constants/helpers (port of `transport.ts`, `dispatcher.ts`)
// ---------------------------------------------------------------------------

pub const PLAYBACK_RATES: [f32; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

pub fn clamp_rate(rate: f32) -> f32 {
    if rate.is_finite() {
        rate.clamp(0.25, 4.0)
    } else {
        1.0
    }
}

pub fn next_playback_rate(current: f32) -> f32 {
    for &r in &PLAYBACK_RATES {
        if r > current + 0.01 {
            return r;
        }
    }
    PLAYBACK_RATES[0]
}

pub fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

pub fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        zoom.clamp(1.0, 20.0)
    } else {
        1.0
    }
}

pub fn compute_frame_step_ms(current_ms: f64, duration_ms: f64, fps: f32, frames: i32) -> f64 {
    let step = 1000.0 / f64::from(fps.max(1.0));
    (current_ms + step * f64::from(frames)).clamp(0.0, duration_ms.max(0.0))
}

pub fn check_ab_loop_wrap(current_ms: f64, ab_loop: Option<(f64, f64)>) -> Option<f64> {
    let (a, b) = ab_loop?;
    if b > a && current_ms >= b {
        Some(a)
    } else {
        None
    }
}

pub fn format_time_ms(ms: f64) -> String {
    let clamped = if ms.is_finite() { ms.max(0.0) } else { 0.0 };
    let total_s = (clamped / 1000.0).floor() as u64;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn format_rate_label(rate: f32) -> String {
    if (rate - rate.round()).abs() < 0.01 {
        format!("{}×", rate.round() as i32)
    } else if ((rate * 10.0) - (rate * 10.0).round()).abs() < 0.05 {
        format!("{rate:.1}×")
    } else {
        format!("{rate:.2}×")
    }
}

// ---------------------------------------------------------------------------
// Captions parser (port of `player/captions.ts` — WebVTT & SRT)
// ---------------------------------------------------------------------------

pub fn parse_captions_content(raw: &str) -> Vec<CaptionCue> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        if lines[0].starts_with("WEBVTT")
            || lines[0].starts_with("NOTE")
            || lines[0].starts_with("STYLE")
        {
            continue;
        }
        let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let timing = lines[arrow_idx];
        let mut parts = timing.split("-->");
        let Some(start_str) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(end_raw) = parts.next().map(str::trim) else {
            continue;
        };
        let end_str = end_raw.split_whitespace().next().unwrap_or(end_raw);
        let (Some(start_ms), Some(end_ms)) = (parse_ts_ms(start_str), parse_ts_ms(end_str)) else {
            continue;
        };
        let body = lines[arrow_idx + 1..]
            .iter()
            .map(|l| strip_caption_tags(l))
            .collect::<Vec<_>>()
            .join("\n");
        if !body.trim().is_empty() {
            cues.push(CaptionCue {
                start_ms,
                end_ms,
                text: body,
            });
        }
    }
    cues
}

fn parse_ts_ms(ts: &str) -> Option<f64> {
    let clean = ts.trim().replace(',', ".");
    let parts: Vec<&str> = clean.split(':').collect();
    match parts.len() {
        2 => {
            let m: f64 = parts[0].parse().ok()?;
            let s: f64 = parts[1].parse().ok()?;
            Some((m * 60.0 + s) * 1000.0)
        }
        3 => {
            let h: f64 = parts[0].parse().ok()?;
            let m: f64 = parts[1].parse().ok()?;
            let s: f64 = parts[2].parse().ok()?;
            Some((h * 3600.0 + m * 60.0 + s) * 1000.0)
        }
        _ => None,
    }
}

fn strip_caption_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

pub fn find_active_cues(cues: &[CaptionCue], time_ms: f64) -> Vec<&CaptionCue> {
    cues.iter()
        .filter(|c| time_ms >= c.start_ms && time_ms <= c.end_ms)
        .collect()
}

// ---------------------------------------------------------------------------
// Waveform peaks (port of `player/peaks.ts`)
// ---------------------------------------------------------------------------

/// Resample and normalize a raw peaks slice into `target_bars` bars in `[0.06, 1.0]`.
pub fn normalize_peaks(raw: &[f32], target_bars: usize) -> Vec<f32> {
    let n = target_bars.max(8);
    if raw.is_empty() {
        return vec![0.15; n];
    }
    let max_val = raw
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0_f32, f32::max)
        .max(0.001);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let start = (i * raw.len()) / n;
        let end = (((i + 1) * raw.len()) / n).max(start + 1).min(raw.len());
        let peak = raw[start..end]
            .iter()
            .copied()
            .map(f32::abs)
            .fold(0.0_f32, f32::max);
        out.push((peak / max_val).clamp(0.06, 1.0));
    }
    out
}

/// Generate a realistic, 100% deterministic audio waveform peak profile for headless scenes
/// and fallback display (zero randomness, zero I/O).
pub fn deterministic_peaks(seed: &str, count: usize) -> Vec<f32> {
    let n = count.max(16);
    let h = media_image::fnv1a_hash(seed);
    let phase_a = ((h & 0xFF) as f32 / 255.0) * std::f32::consts::TAU;
    let phase_b = (((h >> 8) & 0xFF) as f32 / 255.0) * std::f32::consts::TAU;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / n as f32;
        // Speech/music phrase envelope with gentle intro/outro taper
        let taper = (t * 8.0).min(1.0) * ((1.0 - t) * 8.0).min(1.0);
        let phrase = 0.52 + 0.32 * (t * 9.5 + phase_a).sin() + 0.16 * (t * 23.0 + phase_b).cos();
        let detail = 0.55 + 0.45 * ((i as f32 * 1.73 + phase_a).sin() * (i as f32 * 0.61 + phase_b).cos()).abs();
        let transient = if (i + (h as usize)) % 11 == 0 { 0.24 } else { 0.0 };
        let val = (0.10 + taper * phrase * detail * 0.78 + transient).clamp(0.08, 0.98);
        out.push(val);
    }
    out
}

// ---------------------------------------------------------------------------
// Per-card player state (thread-local store)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct PlayerLocalState {
    playing: bool,
    current_ms: f64,
    /// Last playhead timestamp synced into committed `view()` state (for frame annotation overlays).
    committed_ms: f64,
    duration_ms: f64,
    rate: f32,
    volume: f32,
    muted: bool,
    looping: bool,
    ab_loop: Option<(f64, f64)>,
    pending_a_ms: Option<f64>,
    captions_on: bool,
    active_caption_idx: usize,
    caption_tracks: Vec<CaptionTrack>,
    rendered_caption_text: String,
    waveform_zoom: f32,
    hover_pct: Option<f32>,
    fullscreen: bool,
    annotating_frame: bool,
    regions: Vec<MediaRegion>,
    region_seq: u32,
    seeded: bool,
    card_id: String,
    source_path: String,
    native_player: Option<Rc<rune::Player>>,
    /// Live normalized playhead `[0.0, 1.0]` for scrub bar, waveform, and video frame canvas.
    live_progress: Live<f32>,
    /// Live formatted `mm:ss / mm:ss` timecode readout (plain `text(...).live_text(...)`).
    live_time: LiveText,
    /// Live hover scrub fraction (`< 0.0` when not hovering).
    live_hover_pct: Live<f32>,
    /// Live hover overlay opacity (`0.0` hidden, `1.0` visible).
    live_hover_opacity: Live<f32>,
    /// Live hover preview card horizontal offset `[left_px, 0.0]`.
    live_hover_offset: Live<[f32; 2]>,
    /// Live hover preview formatted `mm:ss` timestamp.
    live_hover_time: LiveText,
    /// Revision counter bumped when scrub/waveform/frame canvases need a live repaint.
    live_canvas_rev: LiveRev,
    /// Revision counter bumped when the hover thumbnail preview canvas needs a live repaint.
    live_hover_rev: LiveRev,
}

impl Default for PlayerLocalState {
    fn default() -> Self {
        Self {
            playing: false,
            current_ms: 0.0,
            committed_ms: 0.0,
            duration_ms: 250_000.0,
            rate: 1.0,
            volume: 0.85,
            muted: false,
            looping: false,
            ab_loop: None,
            pending_a_ms: None,
            captions_on: false,
            active_caption_idx: 0,
            caption_tracks: Vec::new(),
            rendered_caption_text: String::new(),
            waveform_zoom: 1.0,
            hover_pct: None,
            fullscreen: false,
            annotating_frame: false,
            regions: Vec::new(),
            region_seq: 0,
            seeded: false,
            card_id: String::new(),
            source_path: String::new(),
            native_player: None,
            live_progress: Live::new(0.0),
            live_time: LiveText::new("00:00 / 04:10"),
            live_hover_pct: Live::new(-1.0),
            live_hover_opacity: Live::new(0.0),
            live_hover_offset: Live::new([0.0, 0.0]),
            live_hover_time: LiveText::new("00:00"),
            live_canvas_rev: LiveRev::new(),
            live_hover_rev: LiveRev::new(),
        }
    }
}

fn compute_active_caption(tracks: &[CaptionTrack], idx: usize, time_ms: f64) -> String {
    tracks
        .get(idx)
        .map(|track| {
            let active = find_active_cues(&track.cues, time_ms);
            active
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

impl PlayerLocalState {
    fn progress_frac(&self) -> f32 {
        if self.duration_ms > 0.0 {
            (self.current_ms / self.duration_ms).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    fn sync_live_playback(&self) {
        let frac = self.progress_frac();
        let formatted = format!(
            "{} / {}",
            format_time_ms(self.current_ms),
            format_time_ms(self.duration_ms)
        );
        if self.live_progress.set(frac) {
            self.live_canvas_rev.bump();
        }
        self.live_time.set(formatted);
    }

    fn refresh_caption_text(&mut self) -> bool {
        let next = if self.captions_on {
            compute_active_caption(&self.caption_tracks, self.active_caption_idx, self.current_ms)
        } else {
            String::new()
        };
        if next != self.rendered_caption_text {
            self.rendered_caption_text = next;
            true
        } else {
            false
        }
    }
}

thread_local! {
    static PLAYER_STORE: RefCell<BTreeMap<String, PlayerLocalState>> =
        const { RefCell::new(BTreeMap::new()) };
    static LAST_POLL_SECS: RefCell<Option<f64>> = const { RefCell::new(None) };
}

fn sync_player_wake(tx: &mut Tx) {
    if rune::is_headless() {
        return;
    }
    let any_playing = PLAYER_STORE.with(|store| store.borrow().values().any(|st| st.playing));
    if any_playing {
        tx.wake_after_key(
            crate::bg::wake_keys::SESSION_MEDIA_PLAYER,
            Duration::from_millis(50),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::SESSION_MEDIA_PLAYER);
        LAST_POLL_SECS.with(|cell| *cell.borrow_mut() = None);
    }
}

fn with_player_mut<R>(key: &str, f: impl FnOnce(&mut PlayerLocalState) -> R) -> R {
    PLAYER_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let st = map.entry(key.to_owned()).or_default();
        let prev_playing = st.playing;
        let prev_ms = st.current_ms;
        let prev_rate = st.rate;
        let prev_vol = st.volume;
        let prev_muted = st.muted;
        let prev_loop = st.looping;

        let out = f(st);

        st.committed_ms = st.current_ms;
        st.refresh_caption_text();
        st.sync_live_playback();

        if let Some(player) = st.native_player.as_ref() {
            if (st.current_ms - prev_ms).abs() > 1.0 {
                player.seek((st.current_ms / 1000.0).max(0.0));
            }
            if (st.rate - prev_rate).abs() > 0.001 {
                player.set_rate(st.rate);
            }
            if (st.volume - prev_vol).abs() > 0.001 {
                player.set_volume(st.volume);
            }
            if st.muted != prev_muted {
                player.set_muted(st.muted);
            }
            if st.looping != prev_loop {
                player.set_looping(st.looping);
            }
            if st.playing != prev_playing {
                if st.playing {
                    player.play();
                } else {
                    player.pause();
                }
            }
        }
        if !prev_playing
            && st.playing
            && !rune::is_headless()
            && let Some(w) = crate::bg::waker()
        {
            w.wake();
        }
        out
    })
}

/// Mutate per-player live-only state (hover scrub preview or mid-drag seek) without touching
/// `committed_ms` so `tx.live_only()` never triggers `live-only-stale`.
fn with_player_live_mut<R>(key: &str, f: impl FnOnce(&mut PlayerLocalState) -> R) -> R {
    PLAYER_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let st = map.entry(key.to_owned()).or_default();
        let prev_ms = st.current_ms;
        let out = f(st);
        if (st.current_ms - prev_ms).abs() > 1.0 {
            if let Some(player) = st.native_player.as_ref() {
                player.seek((st.current_ms / 1000.0).max(0.0));
            }
            st.sync_live_playback();
        }
        out
    })
}

fn snapshot_player(key: &str) -> PlayerLocalState {
    PLAYER_STORE.with(|store| store.borrow_mut().entry(key.to_owned()).or_default().clone())
}

fn configure_native_player(player: &rune::Player, st: &PlayerLocalState) {
    player.set_volume(st.volume);
    player.set_muted(st.muted);
    player.set_rate(st.rate);
    player.set_looping(st.looping);
    if st.current_ms > 0.0 {
        player.seek(st.current_ms / 1000.0);
    }
    if st.playing {
        player.play();
    }
}

fn attach_native_player(key: &str, spec: &MediaPlayerSpec, st: &mut PlayerLocalState) {
    if rune::is_headless() || !spec.inline_playback || spec.path.trim().is_empty() {
        return;
    }
    let path = spec.path.trim().to_owned();
    if path.starts_with("http://") || path.starts_with("https://") {
        let player = rune::Player::url(&path);
        player.preload();
        configure_native_player(&player, st);
        st.native_player = Some(Rc::new(player));
        return;
    }
    // Probe local filesystem paths off the UI thread to avoid main-thread stalls during `view()`.
    let key_owned = key.to_owned();
    let probe_path = std::path::PathBuf::from(&path);
    let expected_path = spec.path.clone();
    crate::bg::spawn_then_if(
        "theuth-probe-media-file",
        move || probe_path.is_file().then_some(probe_path),
        move |_s, maybe_path, tx| {
            let Some(fs_path) = maybe_path else {
                return false;
            };
            let attached = PLAYER_STORE.with(|store| {
                let mut map = store.borrow_mut();
                let Some(entry) = map.get_mut(&key_owned) else {
                    return false;
                };
                if entry.native_player.is_some() || entry.source_path != expected_path {
                    return false;
                }
                let player = rune::Player::file(&fs_path);
                player.preload();
                configure_native_player(&player, entry);
                entry.native_player = Some(Rc::new(player));
                true
            });
            if attached {
                tx.instant();
            }
            attached
        },
    );
}

fn seed_player_once(key: &str, spec: &MediaPlayerSpec) {
    PLAYER_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let st = map.entry(key.to_owned()).or_default();
        if st.seeded {
            return;
        }
        st.seeded = true;
        st.card_id = spec.card_id.clone();
        st.source_path = spec.path.clone();
        st.duration_ms = spec.duration_ms.max(1000.0);
        st.current_ms = spec.initial_time_ms.clamp(0.0, st.duration_ms);
        st.committed_ms = st.current_ms;
        st.captions_on = spec.initial_captions_on;
        st.caption_tracks = spec.caption_tracks.clone();
        st.regions = spec.initial_regions.clone();
        st.refresh_caption_text();
        st.sync_live_playback();
        attach_native_player(key, spec, st);
    });
}

/// Advance playing media players on a coalesced 50 ms `WakeKey` cadence (syncing from native
/// `rune::Player` when backed by a real media file/URL, or stepping the transport clock otherwise).
///
/// Updates playhead progress and timecode readouts through `Live<f32>` / `LiveText` / `LiveRev`
/// and returns `false` on normal playback ticks (0 view commits). Returns `true` ONLY when
/// `playing` transitions (`true -> false` on natural end), `duration_ms` first resolves, or the
/// active caption cue text changes.
pub fn poll(_s: &mut State, now_secs: f64, tx: &mut Tx) -> bool {
    if rune::is_headless() {
        return false;
    }

    let any_before = PLAYER_STORE.with(|store| store.borrow().values().any(|st| st.playing));
    if !any_before {
        tx.cancel_wake(crate::bg::wake_keys::SESSION_MEDIA_PLAYER);
        LAST_POLL_SECS.with(|cell| *cell.borrow_mut() = None);
        return false;
    }

    let dt_secs = LAST_POLL_SECS.with(|cell| {
        let prev = cell.borrow_mut().replace(now_secs);
        prev.map(|p| (now_secs - p).clamp(0.0, 0.25)).unwrap_or(0.016)
    });

    let (any_still_active, should_commit) = PLAYER_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let mut any_active = false;
        let mut commit = false;
        for st in map.values_mut() {
            if !st.playing {
                continue;
            }
            let prev_playing = st.playing;
            let prev_dur = st.duration_ms;

            if let Some(player) = st.native_player.as_ref() {
                if let Some(dur_s) = player.duration().filter(|d| d.is_finite() && *d > 0.0) {
                    st.duration_ms = dur_s * 1000.0;
                }
                let t_ms = (player.time() * 1000.0).max(0.0);
                if let Some(wrap_a) = check_ab_loop_wrap(t_ms, st.ab_loop) {
                    st.current_ms = wrap_a;
                    player.seek(wrap_a / 1000.0);
                } else {
                    st.current_ms = t_ms.min(st.duration_ms.max(t_ms));
                }
                if !player.is_playing()
                    && st.duration_ms > 0.0
                    && st.current_ms + 50.0 >= st.duration_ms
                {
                    if st.looping {
                        st.current_ms = 0.0;
                        player.seek(0.0);
                        player.play();
                    } else {
                        st.playing = false;
                    }
                }
            } else {
                let next_ms = st.current_ms + dt_secs * 1000.0 * f64::from(st.rate);
                if let Some(wrap_a) = check_ab_loop_wrap(next_ms, st.ab_loop) {
                    st.current_ms = wrap_a;
                } else if st.duration_ms > 0.0 && next_ms >= st.duration_ms {
                    if st.looping {
                        st.current_ms = 0.0;
                    } else {
                        st.current_ms = st.duration_ms;
                        st.playing = false;
                    }
                } else {
                    st.current_ms = next_ms;
                }
            }

            let playing_ended = prev_playing && !st.playing;
            let dur_resolved = (st.duration_ms - prev_dur).abs() > 1.0;
            let caption_changed = st.refresh_caption_text();
            if playing_ended || dur_resolved || caption_changed {
                st.committed_ms = st.current_ms;
                commit = true;
            }
            st.sync_live_playback();

            if st.playing {
                any_active = true;
            }
        }
        (any_active, commit)
    });

    if any_still_active {
        tx.wake_after_key(
            crate::bg::wake_keys::SESSION_MEDIA_PLAYER,
            Duration::from_millis(50),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::SESSION_MEDIA_PLAYER);
        LAST_POLL_SECS.with(|cell| *cell.borrow_mut() = None);
    }

    should_commit
}

/// Handle `Event::MediaControl(MediaControlRequested)` from the agent `media_control` tool and
/// respond via `methods::MediaControlReply`.
pub fn handle_media_control(s: &mut State, req: &crate::wire::types::MediaControlRequested) {
    let target_key = PLAYER_STORE.with(|store| {
        let map = store.borrow();
        map.iter()
            .find(|(k, st)| st.card_id == req.card || k.ends_with(&req.card))
            .map(|(k, _)| k.clone())
    });

    let reply = match target_key {
        Some(key) => {
            let mut err: Option<String> = None;
            let state_json = with_player_mut(&key, |p| {
                match req.action.as_str() {
                    "play" => p.playing = true,
                    "pause" => p.playing = false,
                    "seek" => {
                        if let Some(ms) = req
                            .args
                            .get("t_ms")
                            .or_else(|| req.args.get("ms"))
                            .and_then(Value::as_f64)
                            .or_else(|| req.args.get("seconds").and_then(Value::as_f64).map(|s| s * 1000.0))
                        {
                            p.current_ms = ms.clamp(0.0, p.duration_ms.max(ms));
                        }
                    }
                    "frame_step" => {
                        let frames = req.args.get("frames").and_then(Value::as_i64).unwrap_or(1) as i32;
                        p.playing = false;
                        p.current_ms = compute_frame_step_ms(p.current_ms, p.duration_ms, 30.0, frames);
                    }
                    "rate" => {
                        if let Some(r) = req.args.get("rate").and_then(Value::as_f64) {
                            p.rate = clamp_rate(r as f32);
                        }
                    }
                    "loop" => {
                        if let Some(b) = req.args.get("enabled").or_else(|| req.args.get("loop")).and_then(Value::as_bool) {
                            p.looping = b;
                        } else {
                            p.looping = !p.looping;
                        }
                        if let (Some(a), Some(b)) = (
                            req.args.get("a_ms").and_then(Value::as_f64),
                            req.args.get("b_ms").and_then(Value::as_f64),
                        ) {
                            p.ab_loop = if b > a { Some((a, b)) } else { None };
                        }
                    }
                    "mute" => {
                        p.muted = req
                            .args
                            .get("muted")
                            .and_then(Value::as_bool)
                            .unwrap_or(!p.muted);
                    }
                    "volume" => {
                        if let Some(v) = req.args.get("volume").and_then(Value::as_f64) {
                            p.volume = clamp_volume(v as f32);
                        }
                    }
                    "captions" => {
                        p.captions_on = req
                            .args
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(!p.captions_on);
                    }
                    "state" => {}
                    other => {
                        err = Some(format!("Unsupported media_control action: {other}"));
                    }
                }
                serde_json::json!({
                    "playing": p.playing,
                    "t_ms": p.current_ms,
                    "duration_ms": p.duration_ms,
                    "rate": p.rate,
                    "volume": p.volume,
                    "muted": p.muted,
                    "loop": p.looping,
                    "captions": p.captions_on,
                })
            });
            crate::wire::types::MediaControlReply {
                request_id: req.request_id.clone(),
                ok: err.is_none(),
                error: err,
                result: Some(state_json),
            }
        }
        None => crate::wire::types::MediaControlReply {
            request_id: req.request_id.clone(),
            ok: false,
            error: Some(format!("Media card not mounted: {}", req.card)),
            result: None,
        },
    };

    s.rpc.fire::<crate::wire::methods::MediaControlReply>((
        reply,
        Some(req.session.clone()),
    ));
}

// ---------------------------------------------------------------------------
// Entry -> MediaPlayerSpec extraction
// ---------------------------------------------------------------------------

pub fn classify_media_artifact(entry: &Entry) -> MediaPlayerSpec {
    match &entry.kind {
        EntryKind::Tool {
            call_id,
            name,
            input,
            output,
            status,
            meta,
            ..
        } => {
            let out = output.as_ref();
            let card_id = if call_id.is_empty() {
                entry.id.clone()
            } else {
                call_id.clone()
            };
            let loading = *status == ToolStatus::Running && out.is_none();
            let error = if *status == ToolStatus::Error {
                out.and_then(|o| {
                    o.get("error")
                        .or_else(|| o.get("message"))
                        .and_then(Value::as_str)
                })
                .map(str::to_owned)
                .or_else(|| Some("Failed to load media".to_owned()))
            } else {
                out.and_then(|o| o.get("error").and_then(Value::as_str))
                    .map(str::to_owned)
            };

            let path = pick_str(out, input, meta, &["path", "src", "file", "url"])
                .unwrap_or_else(|| format!("{card_id}.mp4"));
            let title = pick_str(out, input, meta, &["title", "name", "label"])
                .unwrap_or_else(|| media_image::basename(&path));
            let mime = pick_str(out, input, meta, &["mime", "mime_type", "content_type"])
                .unwrap_or_else(|| guess_mime(&path, name));
            let explicit_kind = pick_str(out, input, meta, &["media_kind", "mediaKind", "kind"]);

            let kind = if matches!(explicit_kind.as_deref(), Some("audio"))
                || mime.starts_with("audio/")
                || name.contains("audio")
                || path.ends_with(".mp3")
                || path.ends_with(".wav")
                || path.ends_with(".m4a")
                || path.ends_with(".flac")
                || path.ends_with(".ogg")
            {
                MediaKind::Audio
            } else if matches!(explicit_kind.as_deref(), Some("video"))
                || mime.starts_with("video/")
                || name.contains("video")
                || path.ends_with(".mp4")
                || path.ends_with(".mov")
                || path.ends_with(".webm")
                || path.ends_with(".mkv")
            {
                MediaKind::Video
            } else {
                MediaKind::Unsupported
            };

            let duration_ms = pick_f64(out, input, meta, &["duration_ms", "durationMs"])
                .or_else(|| {
                    pick_f64(out, input, meta, &["duration", "duration_s"]).map(|s| s * 1000.0)
                })
                .unwrap_or(if kind == MediaKind::Audio {
                    225_000.0 // 03:45
                } else {
                    250_000.0 // 04:10
                });

            let initial_time_ms = pick_f64(out, input, meta, &["current_ms", "time_ms", "t_ms"])
                .unwrap_or(if kind == MediaKind::Audio {
                    68_000.0 // 01:08
                } else {
                    84_000.0 // 01:24
                });

            let fps = pick_f64(out, input, meta, &["fps", "frame_rate"])
                .map(|v| v as f32)
                .unwrap_or(30.0);
            let width = pick_u64(out, input, meta, &["width", "w"]).map(|v| v as u32);
            let height = pick_u64(out, input, meta, &["height", "h"]).map(|v| v as u32);
            let sample_rate = pick_u64(out, input, meta, &["sample_rate", "sampleRate"])
                .map(|v| v as u32)
                .or(if kind == MediaKind::Audio { Some(48_000) } else { None });
            let channels = pick_u64(out, input, meta, &["channels"])
                .map(|v| v as u32)
                .or(if kind == MediaKind::Audio { Some(2) } else { None });
            let bytes = pick_u64(out, input, meta, &["bytes", "size"]);

            let inline_playback = out
                .and_then(|o| o.get("inline_playback").or_else(|| o.get("inlinePlayback")))
                .or_else(|| meta.get("inline_playback"))
                .and_then(Value::as_bool)
                .unwrap_or(kind != MediaKind::Unsupported);
            let playback_note = pick_str(out, input, meta, &["playback_note", "playbackNote"]);
            let agent_highlight = pick_str(
                out,
                input,
                meta,
                &["agent_highlight", "agentHighlight", "agent_notice"],
            );

            // Peaks
            let raw_peaks: Vec<f32> = out
                .and_then(|o| o.get("peaks"))
                .or_else(|| meta.get("peaks"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_f64)
                        .map(|v| v as f32)
                        .collect()
                })
                .unwrap_or_default();
            let peaks = if raw_peaks.is_empty() {
                deterministic_peaks(&format!("{card_id}:{path}"), 96)
            } else {
                normalize_peaks(&raw_peaks, 96)
            };

            // Captions (VTT/SRT string or track array, with helpful default cue for scenes when video)
            let mut caption_tracks = extract_caption_tracks(out, meta);
            let explicit_cc = out
                .and_then(|o| o.get("captions_on").or_else(|| o.get("show_captions")))
                .or_else(|| meta.get("captions_on"))
                .and_then(Value::as_bool);
            if caption_tracks.is_empty() && kind == MediaKind::Video {
                caption_tracks.push(CaptionTrack {
                    lang: "en".to_owned(),
                    label: "English (CC)".to_owned(),
                    cues: vec![
                        CaptionCue {
                            start_ms: 0.0,
                            end_ms: 45_000.0,
                            text: "Opening overview of the scene layout and timing.".to_owned(),
                        },
                        CaptionCue {
                            start_ms: 45_000.0,
                            end_ms: 120_000.0,
                            text: "Comparing keyframe motion and color calibration across passes."
                                .to_owned(),
                        },
                        CaptionCue {
                            start_ms: 120_000.0,
                            end_ms: 260_000.0,
                            text: "Final pass verified with synchronized audio and markers."
                                .to_owned(),
                        },
                    ],
                });
            }
            let initial_captions_on = explicit_cc.unwrap_or(false);

            let initial_regions = extract_regions(out, meta);
            let initial_notes = media_annotations::extract_initial_notes(&card_id, out, meta);

            MediaPlayerSpec {
                card_id,
                kind,
                title,
                path,
                mime,
                duration_ms,
                initial_time_ms,
                fps,
                width: width.or(if kind == MediaKind::Video { Some(1920) } else { None }),
                height: height.or(if kind == MediaKind::Video { Some(1080) } else { None }),
                sample_rate,
                channels,
                bytes,
                inline_playback,
                playback_note,
                peaks,
                caption_tracks,
                initial_captions_on,
                initial_regions,
                initial_notes,
                agent_highlight,
                loading,
                error,
            }
        }
        _ => MediaPlayerSpec {
            card_id: entry.id.clone(),
            kind: MediaKind::Video,
            title: "Media clip".to_owned(),
            path: format!("{}.mp4", entry.id),
            mime: "video/mp4".to_owned(),
            duration_ms: 250_000.0,
            initial_time_ms: 84_000.0,
            fps: 30.0,
            width: Some(1920),
            height: Some(1080),
            sample_rate: None,
            channels: None,
            bytes: None,
            inline_playback: true,
            playback_note: None,
            peaks: deterministic_peaks(&entry.id, 96),
            caption_tracks: Vec::new(),
            initial_captions_on: false,
            initial_regions: Vec::new(),
            initial_notes: Vec::new(),
            agent_highlight: None,
            loading: false,
            error: None,
        },
    }
}

fn guess_mime(path: &str, tool_name: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".mp3") {
        "audio/mpeg".to_owned()
    } else if lower.ends_with(".wav") {
        "audio/wav".to_owned()
    } else if lower.ends_with(".m4a") {
        "audio/mp4".to_owned()
    } else if lower.ends_with(".flac") {
        "audio/flac".to_owned()
    } else if lower.ends_with(".ogg") {
        "audio/ogg".to_owned()
    } else if lower.ends_with(".webm") {
        "video/webm".to_owned()
    } else if lower.ends_with(".mov") {
        "video/quicktime".to_owned()
    } else if tool_name.contains("audio") {
        "audio/mpeg".to_owned()
    } else {
        "video/mp4".to_owned()
    }
}

fn extract_caption_tracks(out: Option<&Value>, meta: &Value) -> Vec<CaptionTrack> {
    let raw = out
        .and_then(|o| o.get("captions").or_else(|| o.get("subtitles")))
        .or_else(|| meta.get("captions"));
    let Some(val) = raw else {
        return Vec::new();
    };
    if let Some(vtt) = val.as_str() {
        let cues = parse_captions_content(vtt);
        if !cues.is_empty() {
            return vec![CaptionTrack {
                lang: "en".to_owned(),
                label: "English".to_owned(),
                cues,
            }];
        }
    }
    if let Some(arr) = val.as_array() {
        let mut tracks = Vec::new();
        for (i, item) in arr.iter().enumerate() {
            let lang = item
                .get("lang")
                .and_then(Value::as_str)
                .unwrap_or("en")
                .to_owned();
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Track {}", i + 1));
            let cues = if let Some(raw_text) = item
                .get("content")
                .or_else(|| item.get("vtt"))
                .and_then(Value::as_str)
            {
                parse_captions_content(raw_text)
            } else if let Some(cue_arr) = item.get("cues").and_then(Value::as_array) {
                cue_arr
                    .iter()
                    .filter_map(|c| {
                        let start_ms = c.get("start_ms")?.as_f64()?;
                        let end_ms = c.get("end_ms")?.as_f64()?;
                        let text = c.get("text")?.as_str()?.to_owned();
                        Some(CaptionCue {
                            start_ms,
                            end_ms,
                            text,
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            if !cues.is_empty() {
                tracks.push(CaptionTrack { lang, label, cues });
            }
        }
        return tracks;
    }
    Vec::new()
}

fn extract_regions(out: Option<&Value>, meta: &Value) -> Vec<MediaRegion> {
    let arr = out
        .and_then(|o| o.get("regions").or_else(|| o.get("chapters")))
        .or_else(|| meta.get("regions").or_else(|| meta.get("chapters")))
        .and_then(Value::as_array);
    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            let start_ms = v
                .get("start_ms")
                .or_else(|| v.get("startMs"))
                .and_then(Value::as_f64)?;
            let end_ms = v
                .get("end_ms")
                .or_else(|| v.get("endMs"))
                .and_then(Value::as_f64)
                .unwrap_or(start_ms + 10_000.0);
            let label = v
                .get("label")
                .or_else(|| v.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Chapter {}", i + 1));
            let id = v
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("region-{i}"));
            Some(MediaRegion {
                id,
                label,
                start_ms,
                end_ms,
            })
        })
        .collect()
}

fn pick_str(output: Option<&Value>, input: &Value, meta: &Value, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(s) = output.and_then(|o| o.get(k)).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
        if let Some(s) = output
            .and_then(|o| o.get("artifact").or_else(|| o.get("media")))
            .and_then(|o| o.get(k))
            .and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
        if let Some(s) = meta.get(k).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
        if let Some(s) = input.get(k).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
    }
    None
}

fn pick_f64(output: Option<&Value>, input: &Value, meta: &Value, keys: &[&str]) -> Option<f64> {
    for &k in keys {
        if let Some(v) = output.and_then(|o| o.get(k)).and_then(Value::as_f64) {
            return Some(v);
        }
        if let Some(v) = output
            .and_then(|o| o.get("artifact").or_else(|| o.get("media")))
            .and_then(|o| o.get(k))
            .and_then(Value::as_f64)
        {
            return Some(v);
        }
        if let Some(v) = meta.get(k).and_then(Value::as_f64) {
            return Some(v);
        }
        if let Some(v) = input.get(k).and_then(Value::as_f64) {
            return Some(v);
        }
    }
    None
}

fn pick_u64(output: Option<&Value>, input: &Value, meta: &Value, keys: &[&str]) -> Option<u64> {
    pick_f64(output, input, meta, keys).map(|v| v.max(0.0) as u64)
}

// ---------------------------------------------------------------------------
// Frozen seam: `media_player::view`
// ---------------------------------------------------------------------------

/// Renders `MediaPlayerCard` — dispatching `MediaInfoCard` (when `inline_playback == false`),
/// `VideoCard`, or `AudioCard`.
///
/// Frozen seam signature from `CONTRACT.md` / `src/session/media_player.rs`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let spec = classify_media_artifact(entry);
    let key = format!("media-play:{}:{}", ctx.pane_leaf, spec.card_id);

    seed_player_once(&key, &spec);
    media_annotations::seed_notes_once(&key, spec.initial_notes.clone(), None);
    media_annotations::maybe_fetch_notes_rpc(s, &key, &spec.card_id, ctx.session_id);

    if !spec.inline_playback || spec.kind == MediaKind::Unsupported {
        return view_media_info_card(cx, ctx, &key, &spec);
    }

    match spec.kind {
        MediaKind::Video => view_video_card(s, cx, ctx, &key, &spec),
        MediaKind::Audio => view_audio_card(s, cx, ctx, &key, &spec),
        MediaKind::Unsupported => view_media_info_card(cx, ctx, &key, &spec),
    }
}

// ---------------------------------------------------------------------------
// MediaInfoCard (non-inline fallback)
// ---------------------------------------------------------------------------

fn view_media_info_card(
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    key: &str,
    spec: &MediaPlayerSpec,
) -> El {
    let t = tok(cx);
    let icon = match spec.kind {
        MediaKind::Audio => icons::audio_lines(18.0, t.fg_secondary),
        _ => icons::video(18.0, t.fg_secondary),
    };
    let mut meta_parts = Vec::new();
    meta_parts.push(spec.mime.clone());
    meta_parts.push(format_time_ms(spec.duration_ms));
    if let (Some(w), Some(h)) = (spec.width, spec.height) {
        meta_parts.push(format!("{w}×{h}"));
    }
    if let Some(b) = spec.bytes {
        meta_parts.push(media_image::fmt_bytes(b));
    }

    let open_session = ctx.session_id.to_owned();
    let open_leaf = ctx.pane_leaf.to_owned();
    let open_cid = spec.card_id.clone();
    let open_title = spec.title.clone();
    let open_path = spec.path.clone();
    let open_kind = match spec.kind {
        MediaKind::Audio => "audio",
        _ => "video",
    };

    let open_btn = row()
        .key(format!("{key}/info-open"))
        .role("button")
        .label("Open in pane")
        .items_center()
        .gap(5.0)
        .px(10.0)
        .py(5.0)
        .radius(6.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .hover_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let local_ctx = CardCtx {
                session_id: &open_session,
                pane_leaf: &open_leaf,
                read_only: false,
                compact: false,
                wide: false,
                pane_width: 0.0,
            };
            media_image::open_media_in_pane(
                s,
                &local_ctx,
                &open_cid,
                &open_title,
                &open_path,
                open_kind,
                tx,
            );
        })
        .child(icons::app_window(13.0, t.fg_primary))
        .child(
            text("Open in pane")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        );

    let mut body = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .child(
            text(spec.title.clone())
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(
            text(meta_parts.join(" · "))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );
    if let Some(note) = &spec.playback_note {
        body = body.child(
            text(note.clone())
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );
    }

    row()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(12.0)
        .padding(12.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            el().size(40.0, 40.0)
                .center()
                .radius(8.0)
                .fill(t.bg_layer_2)
                .child(icon),
        )
        .child(body)
        .child(open_btn)
}

// ---------------------------------------------------------------------------
// VideoCard (port of `VideoCard.tsx`)
// ---------------------------------------------------------------------------

fn view_video_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    key: &str,
    spec: &MediaPlayerSpec,
) -> El {
    let t = tok(cx);
    let st = snapshot_player(key);
    let ann_state = media_annotations::snapshot_card_state(key);
    let is_agent = spec.agent_highlight.is_some()
        || ann_state
            .notes
            .iter()
            .any(|n| n.author == crate::wire::types::MediaNoteAuthor::Agent);

    let stage_w = (ctx.pane_width - 48.0).clamp(280.0, 760.0);
    let aspect_ratio = match (spec.width, spec.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w as f32 / h as f32).clamp(1.2, 2.35),
        _ => 16.0 / 9.0,
    };
    let stage_h = (stage_w / aspect_ratio).clamp(180.0, 410.0);

    // ---- Header ----
    let mut header_left = row().items_center().gap(6.0).grow(1.0).min_w(0.0);
    header_left = header_left
        .child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(5.0)
                .fill(t.bg_layer_2)
                .child(icons::video(12.0, t.fg_secondary))
                .child(
                    text("Video")
                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            text(spec.title.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if let Some(hl) = &spec.agent_highlight {
        header_left = header_left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.16))
                .border(1.0, t.share_amber.alpha(0.4))
                .child(icons::sparkles(11.0, t.share_amber))
                .child(
                    text(hl.clone())
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber)
                        .truncate(),
                ),
        );
    }

    let mut meta_str = Vec::new();
    if let (Some(w), Some(h)) = (spec.width, spec.height) {
        meta_str.push(format!("{w}×{h}"));
    }
    meta_str.push(format!("{} fps", spec.fps.round() as u32));

    let open_session = ctx.session_id.to_owned();
    let open_leaf = ctx.pane_leaf.to_owned();
    let open_cid = spec.card_id.clone();
    let open_title = spec.title.clone();
    let open_path = spec.path.clone();
    let open_pane = media_image::chrome_icon_btn(
        t,
        format!("{key}/open-pane"),
        "Open video in pane",
        icons::app_window(13.0, t.fg_secondary),
        false,
        false,
        move |s, tx| {
            let local_ctx = CardCtx {
                session_id: &open_session,
                pane_leaf: &open_leaf,
                read_only: false,
                compact: false,
                wide: false,
                pane_width: 0.0,
            };
            media_image::open_media_in_pane(
                s,
                &local_ctx,
                &open_cid,
                &open_title,
                &open_path,
                "video",
                tx,
            );
        },
    );

    let header = row()
        .key(format!("{key}/header"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_2.alpha(0.45))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(header_left)
        .child(
            text(meta_str.join(" · "))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(open_pane);

    // ---- Video viewport (native `rune::Player` surface when live, else poster/frame canvas) ----
    let poster = if let Some(player) = st.native_player.as_ref() {
        el().key(format!("{key}/native-video"))
            .w_full()
            .h_full()
            .video(player.as_ref(), rune::SurfaceFit::Fit)
    } else {
        render_video_frame_canvas_live(
            t,
            format!("{key}/frame-canvas"),
            &spec.path,
            &st.live_progress,
            &st.live_canvas_rev,
            false,
        )
    };

    let mut stage = el()
        .key(format!("{key}/video-stage"))
        .w_full()
        .h(stage_h)
        .fill(t.bg_layer_2)
        .clip_soft(0.0)
        .child(poster);

    // Top-left playback status & timecode pill (plain `text(...).live_text(...)` for 0 commits/tick)
    let dur_label = format_time_ms(st.duration_ms);
    let time_placeholder = format!("{dur_label} / {dur_label}");
    stage = stage.child(
        row()
            .key(format!("{key}/tc-hud"))
            .pin(Some(10.0), Some(10.0), None, None)
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(3.0)
            .radius(6.0)
            .fill(t.bg_page.alpha(0.76))
            .border(1.0, t.border_subtle)
            .paint_order(30)
            .child(
                el().size(6.0, 6.0)
                    .radius(radius::FULL)
                    .fill(if st.playing {
                        t.status_success_fg
                    } else {
                        t.fg_tertiary
                    }),
            )
            .child(
                text(time_placeholder)
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_primary)
                    .live_text(&st.live_time),
            ),
    );

    // Centered play overlay button when paused and not annotating
    if !st.playing && !st.annotating_frame {
        let k_play_center = key.to_owned();
        stage = stage.child(
            el().key(format!("{key}/center-play-wrap"))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .paint_order(25)
                .child(
                    el().key(format!("{key}/center-play"))
                        .role("button")
                        .label("Play video")
                        .size(48.0, 48.0)
                        .center()
                        .radius(radius::FULL)
                        .fill(t.bg_page.alpha(0.78))
                        .border(1.5, t.border_strong)
                        .hover_fill(t.bg_elevated)
                        .press_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            with_player_mut(&k_play_center, |p| p.playing = true);
                            sync_player_wake(tx);
                            tx.instant();
                        })
                        .child(icons::play(20.0, t.fg_primary)),
                ),
        );
    }

    // Active subtitle/captions overlay when captions_on (reads committed caption cue text)
    if st.captions_on && !st.rendered_caption_text.is_empty() {
        stage = stage.child(
            el().key(format!("{key}/captions-overlay"))
                .pin(Some(16.0), None, Some(16.0), Some(14.0))
                .center()
                .paint_order(35)
                .child(
                    el().px(12.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(t.bg_page.alpha(0.86))
                        .border(1.0, t.border_subtle)
                        .child(
                            text(st.rendered_caption_text.clone())
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary)
                                .wrap(),
                        ),
                ),
        );
    }

    // Paused-frame annotation overlay
    if st.annotating_frame || !ann_state.notes.is_empty() {
        stage = stage.child(media_annotations::view_overlay(
            s,
            cx,
            key,
            &spec.card_id,
            ctx.session_id,
            ViewerCamera::default(),
            ctx.read_only,
            Some(st.committed_ms.round() as u64),
        ));
    }

    // ---- Interactive scrub bar (with hover thumbnail preview, chapters, A-B loop, note pins) ----
    let scrub_bar = view_video_scrub_bar(t, key, spec, &st, &ann_state.notes);

    // ---- Full transport controls bar ----
    let transport = view_video_transport_bar(t, key, spec, &st);

    // ---- Assemble VideoCard ----
    let border_col = if is_agent {
        t.share_amber.alpha(0.75)
    } else {
        t.border_subtle
    };

    let k_key = key.to_owned();
    let fps = spec.fps;
    let mut card = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, border_col)
        .clip_soft(0.0)
        .focusable(true)
        .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            handle_player_key(&k_key, fps, ev, tx)
        })
        .child(header);

    if st.annotating_frame {
        let k_done = key.to_owned();
        card = card
            .child(media_annotations::view_frame_bridge_header(
                cx,
                key,
                st.committed_ms.round() as u64,
                move |_s, tx| {
                    with_player_mut(&k_done, |p| p.annotating_frame = false);
                    media_annotations::set_annotating(&k_done, false);
                    tx.instant();
                },
            ))
            .child(media_annotations::view_toolbar(s, cx, key));
    }

    card = card.child(stage).child(scrub_bar).child(transport);

    // Notes footer with clickable `@mm:ss` timestamp jump
    let k_seek = key.to_owned();
    let seek_cb: Rc<dyn Fn(u64, &mut Tx)> = Rc::new(move |ms: u64, tx: &mut Tx| {
        with_player_mut(&k_seek, |p| {
            p.current_ms = (ms as f64).clamp(0.0, p.duration_ms);
        });
        tx.instant();
    });
    if let Some(notes_el) = media_annotations::view_notes_footer(
        s,
        cx,
        key,
        &spec.card_id,
        ctx.session_id,
        &spec.title,
        "video",
        ctx.read_only,
        Some(seek_cb),
    ) {
        card = card.child(notes_el);
    }

    // Optional fullscreen modal portal
    if st.fullscreen {
        card = card.child(view_fullscreen_video_portal(cx, key, spec, &st));
    }

    card
}

fn view_video_scrub_bar(
    t: &'static Tok,
    key: &str,
    spec: &MediaPlayerSpec,
    st: &PlayerLocalState,
    notes: &[crate::wire::types::MediaNote],
) -> El {
    let duration = st.duration_ms.max(1.0);
    let ab = st.ab_loop;
    let pending_a = st.pending_a_ms;
    let regions = st.regions.clone();
    let note_marks: Vec<(f32, bool)> = notes
        .iter()
        .filter_map(|n| {
            let ms = n.t_ms? as f64;
            let pct = (ms / duration).clamp(0.0, 1.0) as f32;
            Some((pct, n.author == crate::wire::types::MediaNoteAuthor::Agent))
        })
        .collect();

    let c_track = t.border_strong.alpha(0.45);
    let c_played = t.fg_accent;
    let c_region = t.status_info_fg.alpha(0.35);
    let c_ab = t.share_amber.alpha(0.38);
    let c_amber = t.share_amber;
    let c_knob_bg = t.bg_elevated;
    let c_knob_bdr = t.fg_accent;
    let live_progress = st.live_progress.clone();
    let live_hover_pct = st.live_hover_pct.clone();

    let scrub_canvas = canvas_with_live(
        &st.live_canvas_rev,
        move |size: [f32; 2], _scale: f32, mut sh: Shape| {
            let [w, h] = size;
            if w <= 2.0 || h <= 2.0 {
                return sh;
            }
            let progress = live_progress.get().clamp(0.0, 1.0);
            let hover_pct = live_hover_pct.get();
            let pad_x = 8.0;
            let track_w = (w - pad_x * 2.0).max(1.0);
            let track_h = 5.0;
            let track_y = (h - track_h) * 0.5;

            // Base rail
            sh = sh.rounded_rect([pad_x, track_y, track_w, track_h], 2.5, c_track);

            // Chapter / region bands
            for reg in &regions {
                let x0 = pad_x + (reg.start_ms / duration).clamp(0.0, 1.0) as f32 * track_w;
                let x1 = pad_x + (reg.end_ms / duration).clamp(0.0, 1.0) as f32 * track_w;
                if x1 > x0 + 1.0 {
                    sh = sh.rounded_rect([x0, track_y - 1.0, x1 - x0, track_h + 2.0], 2.0, c_region);
                }
            }

            // A-B loop shaded band
            if let Some((a, b)) = ab {
                let x0 = pad_x + (a / duration).clamp(0.0, 1.0) as f32 * track_w;
                let x1 = pad_x + (b / duration).clamp(0.0, 1.0) as f32 * track_w;
                if x1 > x0 + 1.0 {
                    sh = sh.rounded_rect([x0, track_y - 2.0, x1 - x0, track_h + 4.0], 2.5, c_ab);
                }
            } else if let Some(a) = pending_a {
                let ax = pad_x + (a / duration).clamp(0.0, 1.0) as f32 * track_w;
                sh = sh.line(
                    [ax, track_y - 4.0],
                    [ax, track_y + track_h + 4.0],
                    2.0,
                    LineCap::Round,
                    c_amber,
                );
            }

            // Played bar
            let played_w = (progress * track_w).max(0.0);
            if played_w > 0.5 {
                sh = sh.rounded_rect([pad_x, track_y, played_w, track_h], 2.5, c_played);
            }

            // Hover cursor guide
            if hover_pct >= 0.0 {
                let hx = pad_x + hover_pct.clamp(0.0, 1.0) * track_w;
                sh = sh.line([hx, 3.0], [hx, h - 3.0], 1.0, LineCap::Round, c_knob_bdr.alpha(0.5));
            }

            // Timeline note marker dots
            for &(pct, is_agent) in &note_marks {
                let nx = pad_x + pct * track_w;
                let nc = if is_agent { c_amber } else { c_played };
                let diamond = vec![
                    [nx, track_y - 6.0],
                    [nx + 3.5, track_y - 2.5],
                    [nx, track_y + 1.0],
                    [nx - 3.5, track_y - 2.5],
                ];
                sh = sh.fill(diamond, nc);
            }

            // Playhead thumb circle
            let kx = pad_x + progress * track_w;
            let ky = h * 0.5;
            let thumb = poly_circle([kx, ky], 6.0, 18);
            sh = sh.fill(thumb.clone(), c_knob_bg);
            sh = sh.stroke_with(thumb, true, 2.0, LineCap::Round, c_knob_bdr);

            sh
        },
    )
    .key(format!("{key}/scrub-canvas"))
    .w_full()
    .h(28.0);

    let k_drag = key.to_owned();
    let k_move = key.to_owned();
    let k_leave = key.to_owned();
    let preview_thumb = render_video_frame_canvas_live(
        t,
        format!("{key}/hover-thumb"),
        &spec.path,
        &st.live_hover_pct,
        &st.live_hover_rev,
        true,
    );

    el()
        .key(format!("{key}/scrub-bar"))
        .role("slider")
        .label(format!("Playback position (duration {})", format_time_ms(st.duration_ms)))
        .range_value(0.0, 0.0, 1.0)
        .live_range_value(&st.live_progress)
        .w_full()
        .h(28.0)
        .px(4.0)
        .fill(t.bg_layer_1)
        .cursor(Cursor::Pointer)
        .on_pointer_move_local(move |_s: &mut State, ev: PointerEvent, tx: &mut Tx| {
            tx.live_only();
            let pct = ((ev.x - 8.0) / (ev.w - 16.0).max(1.0)).clamp(0.0, 1.0);
            let left_px = (ev.x - 44.0).clamp(8.0, (ev.w - 96.0).max(8.0));
            with_player_live_mut(&k_move, |p| {
                p.hover_pct = Some(pct);
                p.live_hover_offset.set([left_px, 0.0]);
                p.live_hover_opacity.set(1.0);
                p.live_hover_time
                    .set(format_time_ms(f64::from(pct) * p.duration_ms));
                if p.live_hover_pct.set(pct) {
                    p.live_canvas_rev.bump();
                    p.live_hover_rev.bump();
                }
            });
        })
        .on_hover_change(move |_s: &mut State, hovered: bool, tx: &mut Tx| {
            tx.live_only();
            if !hovered {
                with_player_live_mut(&k_leave, |p| {
                    p.hover_pct = None;
                    p.live_hover_opacity.set(0.0);
                    if p.live_hover_pct.set(-1.0) {
                        p.live_canvas_rev.bump();
                    }
                });
            }
        })
        .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
            Phase::Down | Phase::Move => {
                let pct = ((drag.x - 8.0) / (drag.w - 16.0).max(1.0)).clamp(0.0, 1.0);
                let caption_changed = with_player_live_mut(&k_drag, |p| {
                    p.current_ms = f64::from(pct) * p.duration_ms;
                    let changed = p.refresh_caption_text();
                    if changed {
                        p.committed_ms = p.current_ms;
                    }
                    changed
                });
                if caption_changed {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            }
            Phase::Up => {
                with_player_mut(&k_drag, |_| {});
                tx.instant();
            }
        })
        .child(scrub_canvas)
        // Hover thumbnail + timecode preview card (`thumbnails.ts` parity), driven live (0 commits)
        .child(
            col()
                .key(format!("{key}/hover-preview"))
                .absolute(0.0, -68.0)
                .w(88.0)
                .radius(6.0)
                .fill(t.bg_elevated)
                .border(1.0, t.border_default)
                .clip_soft(0.0)
                .paint_order(80)
                .live_offset(&st.live_hover_offset)
                .opacity(0.0)
                .live_opacity(&st.live_hover_opacity)
                .a11y_hidden()
                .child(el().w(88.0).h(48.0).child(preview_thumb))
                .child(
                    el().w_full()
                        .center()
                        .py(2.0)
                        .fill(t.bg_page.alpha(0.9))
                        .child(
                            text(format_time_ms(st.duration_ms))
                                .font(text_px(10.0, 12.0, weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .live_text(&st.live_hover_time),
                        ),
                ),
        )
}

fn view_video_transport_bar(
    t: &'static Tok,
    key: &str,
    spec: &MediaPlayerSpec,
    st: &PlayerLocalState,
) -> El {
    let k_play = key.to_owned();
    let play_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/play-pause"),
        if st.playing { "Pause (Space)" } else { "Play (Space)" },
        if st.playing {
            icons::pause(14.0, t.fg_primary)
        } else {
            icons::play(14.0, t.fg_primary)
        },
        st.playing,
        false,
        move |_s, tx| {
            with_player_mut(&k_play, |p| {
                p.playing = !p.playing;
                if p.playing {
                    p.annotating_frame = false;
                }
            });
            sync_player_wake(tx);
            tx.instant();
        },
    );

    let fps = spec.fps;
    let k_prev_f = key.to_owned();
    let step_back = media_image::chrome_icon_btn(
        t,
        format!("{key}/step-back"),
        "Step back 1 frame (,)",
        icons::chevron_left(13.0, t.fg_secondary),
        false,
        false,
        move |_s, tx| {
            with_player_mut(&k_prev_f, |p| {
                p.playing = false;
                p.current_ms = compute_frame_step_ms(p.current_ms, p.duration_ms, fps, -1);
            });
            sync_player_wake(tx);
            tx.instant();
        },
    );

    let k_next_f = key.to_owned();
    let step_fwd = media_image::chrome_icon_btn(
        t,
        format!("{key}/step-fwd"),
        "Step forward 1 frame (.)",
        icons::chevron_right(13.0, t.fg_secondary),
        false,
        false,
        move |_s, tx| {
            with_player_mut(&k_next_f, |p| {
                p.playing = false;
                p.current_ms = compute_frame_step_ms(p.current_ms, p.duration_ms, fps, 1);
            });
            sync_player_wake(tx);
            tx.instant();
        },
    );

    let dur_label = format_time_ms(st.duration_ms);
    let time_display = text(format!("{dur_label} / {dur_label}"))
        .font(text_xs_mono(weight::MEDIUM))
        .color(t.fg_secondary)
        .live_text(&st.live_time);

    let rate_btn = view_rate_button(t, key, st.rate);
    let loop_controls = view_loop_and_ab_buttons(t, key, st);
    let vol_controls = view_volume_controls(t, key, st.volume, st.muted);

    // Captions toggle
    let has_cc = !spec.caption_tracks.is_empty();
    let k_cc = key.to_owned();
    let cc_fg = if st.captions_on {
        t.fg_accent
    } else {
        t.fg_secondary
    };
    let cc_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/captions"),
        if st.captions_on {
            "Hide captions (C)"
        } else {
            "Show captions (C)"
        },
        icons::captions(13.0, cc_fg),
        st.captions_on,
        !has_cc,
        move |_s, tx| {
            with_player_mut(&k_cc, |p| p.captions_on = !p.captions_on);
            tx.instant();
        },
    );

    // Annotate paused frame button
    let k_ann = key.to_owned();
    let ann_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/ann-frame"),
        "Annotate paused frame",
        icons::message_square_plus(
            13.0,
            if st.annotating_frame {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ),
        st.annotating_frame,
        false,
        move |_s, tx| {
            let next = with_player_mut(&k_ann, |p| {
                p.annotating_frame = !p.annotating_frame;
                if p.annotating_frame {
                    p.playing = false;
                }
                p.annotating_frame
            });
            media_annotations::set_annotating(&k_ann, next);
            sync_player_wake(tx);
            tx.instant();
        },
    );

    // Fullscreen toggle
    let k_fs = key.to_owned();
    let fs_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/fullscreen"),
        if st.fullscreen {
            "Exit fullscreen (F)"
        } else {
            "Fullscreen (F)"
        },
        if st.fullscreen {
            icons::minimize_2(13.0, t.fg_accent)
        } else {
            icons::maximize_2(13.0, t.fg_secondary)
        },
        st.fullscreen,
        false,
        move |_s, tx| {
            with_player_mut(&k_fs, |p| p.fullscreen = !p.fullscreen);
            tx.instant();
        },
    );

    row()
        .key(format!("{key}/transport"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(4.0)
        .px(10.0)
        .py(6.0)
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(play_btn)
        .child(step_back)
        .child(step_fwd)
        .child(el().px(4.0).child(time_display))
        .child(spacer())
        .child(rate_btn)
        .child(loop_controls)
        .child(vol_controls)
        .child(cc_btn)
        .child(ann_btn)
        .child(fs_btn)
}

// ---------------------------------------------------------------------------
// AudioCard (port of `AudioCard.tsx`)
// ---------------------------------------------------------------------------

fn view_audio_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    key: &str,
    spec: &MediaPlayerSpec,
) -> El {
    let t = tok(cx);
    let st = snapshot_player(key);
    let ann_state = media_annotations::snapshot_card_state(key);
    let is_agent = spec.agent_highlight.is_some()
        || ann_state
            .notes
            .iter()
            .any(|n| n.author == crate::wire::types::MediaNoteAuthor::Agent);

    // ---- Header ----
    let mut meta_bits = Vec::new();
    if let Some(sr) = spec.sample_rate {
        meta_bits.push(format!("{:.1} kHz", sr as f32 / 1000.0));
    }
    if let Some(ch) = spec.channels {
        meta_bits.push(match ch {
            1 => "mono".to_owned(),
            2 => "stereo".to_owned(),
            n => format!("{n}ch"),
        });
    }
    meta_bits.push(format_time_ms(st.duration_ms));

    let mut left = row().items_center().gap(6.0).grow(1.0).min_w(0.0);
    left = left
        .child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(5.0)
                .fill(t.fg_accent.alpha(0.14))
                .child(icons::audio_lines(12.0, t.fg_accent))
                .child(
                    text("Audio")
                        .font(text_px(10.5, 14.0, weight::SEMIBOLD))
                        .color(t.fg_accent),
                ),
        )
        .child(
            text(spec.title.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if let Some(hl) = &spec.agent_highlight {
        left = left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.16))
                .border(1.0, t.share_amber.alpha(0.4))
                .child(icons::sparkles(11.0, t.share_amber))
                .child(
                    text(hl.clone())
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber)
                        .truncate(),
                ),
        );
    }

    let open_session = ctx.session_id.to_owned();
    let open_leaf = ctx.pane_leaf.to_owned();
    let open_cid = spec.card_id.clone();
    let open_title = spec.title.clone();
    let open_path = spec.path.clone();
    let open_pane = media_image::chrome_icon_btn(
        t,
        format!("{key}/open-pane"),
        "Open audio in pane",
        icons::app_window(13.0, t.fg_secondary),
        false,
        false,
        move |s, tx| {
            let local_ctx = CardCtx {
                session_id: &open_session,
                pane_leaf: &open_leaf,
                read_only: false,
                compact: false,
                wide: false,
                pane_width: 0.0,
            };
            media_image::open_media_in_pane(
                s,
                &local_ctx,
                &open_cid,
                &open_title,
                &open_path,
                "audio",
                tx,
            );
        },
    );

    let header = row()
        .key(format!("{key}/header"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_2.alpha(0.45))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(left)
        .child(
            text(meta_bits.join(" · "))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(open_pane);

    // ---- Waveform peaks bar graph ----
    let waveform = view_audio_waveform(t, key, spec, &st, &ann_state.notes);

    // ---- Transport controls bar ----
    let k_play = key.to_owned();
    let play_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/play-pause"),
        if st.playing { "Pause (Space)" } else { "Play (Space)" },
        if st.playing {
            icons::pause(14.0, t.fg_primary)
        } else {
            icons::play(14.0, t.fg_primary)
        },
        st.playing,
        false,
        move |_s, tx| {
            with_player_mut(&k_play, |p| p.playing = !p.playing);
            sync_player_wake(tx);
            tx.instant();
        },
    );

    let dur_label = format_time_ms(st.duration_ms);
    let time_display = text(format!("{dur_label} / {dur_label}"))
        .font(text_xs_mono(weight::MEDIUM))
        .color(t.fg_secondary)
        .live_text(&st.live_time);

    let rate_btn = view_rate_button(t, key, st.rate);
    let loop_controls = view_loop_and_ab_buttons(t, key, &st);
    let vol_controls = view_volume_controls(t, key, st.volume, st.muted);

    // Add region marker button
    let k_reg = key.to_owned();
    let add_region_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/add-region"),
        "Mark region at current time",
        icons::bookmark_plus(13.0, t.fg_secondary),
        false,
        ctx.read_only,
        move |_s, tx| {
            with_player_mut(&k_reg, |p| {
                p.region_seq = p.region_seq.saturating_add(1);
                let start = p.current_ms;
                let end = (start + (p.duration_ms * 0.08).max(4000.0)).min(p.duration_ms);
                p.regions.push(MediaRegion {
                    id: format!("reg-{}", p.region_seq),
                    label: format!("Region {}", p.region_seq),
                    start_ms: start,
                    end_ms: end,
                });
            });
            tx.instant();
        },
    );

    // Waveform zoom controls (`1×..20×`)
    let k_zw_out = key.to_owned();
    let k_zw_in = key.to_owned();
    let zoom_wave = row()
        .items_center()
        .gap(2.0)
        .child(media_image::chrome_icon_btn(
            t,
            format!("{key}/wave-zout"),
            "Zoom waveform out",
            icons::zoom_out(12.0, t.fg_secondary),
            false,
            st.waveform_zoom <= 1.01,
            move |_s, tx| {
                with_player_mut(&k_zw_out, |p| p.waveform_zoom = clamp_zoom(p.waveform_zoom / 1.5));
                tx.instant();
            },
        ))
        .child(
            text(format!("{}×", st.waveform_zoom.round() as u32))
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(media_image::chrome_icon_btn(
            t,
            format!("{key}/wave-zin"),
            "Zoom waveform in",
            icons::zoom_in(12.0, t.fg_secondary),
            false,
            st.waveform_zoom >= 19.9,
            move |_s, tx| {
                with_player_mut(&k_zw_in, |p| p.waveform_zoom = clamp_zoom(p.waveform_zoom * 1.5));
                tx.instant();
            },
        ));

    // Pin timeline note at current timestamp
    let k_pin = key.to_owned();
    let cid_pin = spec.card_id.clone();
    let sid_pin = ctx.session_id.to_owned();
    let pin_note_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/pin-note"),
        "Add timeline note at current time",
        icons::message_square_plus(13.0, t.fg_secondary),
        false,
        ctx.read_only,
        move |s, tx| {
            let ms = with_player_mut(&k_pin, |p| p.current_ms.round() as u64);
            media_annotations::add_timeline_note(
                &k_pin,
                &cid_pin,
                ms,
                format!("Note at {}", format_time_ms(ms as f64)),
                None,
            );
            media_annotations::save_notes_rpc(s, &k_pin, &cid_pin, &sid_pin);
            tx.instant();
        },
    );

    let transport = row()
        .key(format!("{key}/transport"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(4.0)
        .px(10.0)
        .py(6.0)
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(play_btn)
        .child(el().px(4.0).child(time_display))
        .child(spacer())
        .child(rate_btn)
        .child(loop_controls)
        .child(zoom_wave)
        .child(vol_controls)
        .child(add_region_btn)
        .child(pin_note_btn);

    // ---- Assemble AudioCard ----
    let border_col = if is_agent {
        t.share_amber.alpha(0.75)
    } else {
        t.border_subtle
    };

    let k_key = key.to_owned();
    let mut card = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, border_col)
        .clip_soft(0.0)
        .focusable(true)
        .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            handle_player_key(&k_key, 30.0, ev, tx)
        })
        .child(header)
        .child(waveform)
        .child(transport);

    // Regions chip strip (when regions exist)
    if !st.regions.is_empty() {
        let mut reg_row = row()
            .key(format!("{key}/regions"))
            .w_full()
            .min_w(0.0)
            .flex_wrap()
            .items_center()
            .gap(6.0)
            .px(10.0)
            .py(6.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        for reg in &st.regions {
            let k_jump = key.to_owned();
            let start = reg.start_ms;
            let k_del = key.to_owned();
            let rid = reg.id.clone();
            let chip = row()
                .key(format!("{key}/reg-{}", reg.id))
                .items_center()
                .gap(5.0)
                .px(7.0)
                .py(3.0)
                .radius(radius::FULL)
                .fill(t.status_info_bg.alpha(0.5))
                .border(1.0, t.status_info_fg.alpha(0.35))
                .cursor(Cursor::Pointer)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_player_mut(&k_jump, |p| p.current_ms = start);
                    tx.instant();
                })
                .child(
                    text(format!("{} ({})", reg.label, format_time_ms(reg.start_ms)))
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.status_info_fg),
                )
                .child(
                    el().key(format!("{key}/reg-del-{}", reg.id))
                        .role("button")
                        .label("Remove region")
                        .padding(2.0)
                        .radius(radius::FULL)
                        .hover_fill(t.status_danger_bg)
                        .cursor(Cursor::Pointer)
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            with_player_mut(&k_del, |p| p.regions.retain(|r| r.id != rid));
                            tx.instant();
                        })
                        .child(icons::x(10.0, t.status_info_fg)),
                );
            reg_row = reg_row.child(chip);
        }
        card = card.child(reg_row);
    }

    // Notes footer with `@mm:ss` timestamp jump
    let k_seek = key.to_owned();
    let seek_cb: Rc<dyn Fn(u64, &mut Tx)> = Rc::new(move |ms: u64, tx: &mut Tx| {
        with_player_mut(&k_seek, |p| {
            p.current_ms = (ms as f64).clamp(0.0, p.duration_ms);
        });
        tx.instant();
    });
    if let Some(notes_el) = media_annotations::view_notes_footer(
        s,
        cx,
        key,
        &spec.card_id,
        ctx.session_id,
        &spec.title,
        "audio",
        ctx.read_only,
        Some(seek_cb),
    ) {
        card = card.child(notes_el);
    }

    card
}

fn view_audio_waveform(
    t: &'static Tok,
    key: &str,
    spec: &MediaPlayerSpec,
    st: &PlayerLocalState,
    notes: &[crate::wire::types::MediaNote],
) -> El {
    let duration = st.duration_ms.max(1.0);
    let peaks = spec.peaks.clone();
    let regions = st.regions.clone();
    let ab = st.ab_loop;
    let live_progress = st.live_progress.clone();
    let live_hover_pct = st.live_hover_pct.clone();
    let note_marks: Vec<(f32, bool)> = notes
        .iter()
        .filter_map(|n| {
            let ms = n.t_ms? as f64;
            Some((
                (ms / duration).clamp(0.0, 1.0) as f32,
                n.author == crate::wire::types::MediaNoteAuthor::Agent,
            ))
        })
        .collect();

    let c_bg = t.bg_layer_2.alpha(0.55);
    let c_played = t.fg_accent;
    let c_unplayed = t.fg_tertiary.alpha(0.45);
    let c_baseline = t.border_subtle;
    let c_cursor = t.fg_primary;
    let c_region = t.status_info_fg.alpha(0.20);
    let c_ab = t.share_amber.alpha(0.24);
    let c_amber = t.share_amber;

    let wave_canvas = canvas_with_live(
        &st.live_canvas_rev,
        move |size: [f32; 2], _scale: f32, mut sh: Shape| {
            let [w, h] = size;
            if w <= 4.0 || h <= 4.0 {
                return sh;
            }
            let progress = live_progress.get().clamp(0.0, 1.0);
            let hover_pct = live_hover_pct.get();
            let pad_x = 12.0;
            let pad_y = 10.0;
            let inner_w = (w - pad_x * 2.0).max(1.0);
            let inner_h = (h - pad_y * 2.0).max(1.0);
            let mid_y = pad_y + inner_h * 0.5;

            sh = sh.rect([0.0, 0.0, w, h], c_bg);

            // Regions & A-B loop bands
            for reg in &regions {
                let x0 = pad_x + (reg.start_ms / duration).clamp(0.0, 1.0) as f32 * inner_w;
                let x1 = pad_x + (reg.end_ms / duration).clamp(0.0, 1.0) as f32 * inner_w;
                if x1 > x0 + 1.0 {
                    sh = sh.rect([x0, 0.0, x1 - x0, h], c_region);
                }
            }
            if let Some((a, b)) = ab {
                let x0 = pad_x + (a / duration).clamp(0.0, 1.0) as f32 * inner_w;
                let x1 = pad_x + (b / duration).clamp(0.0, 1.0) as f32 * inner_w;
                if x1 > x0 + 1.0 {
                    sh = sh.rect([x0, 0.0, x1 - x0, h], c_ab);
                }
            }

            // Center hairline
            sh = sh.line(
                [pad_x, mid_y],
                [pad_x + inner_w, mid_y],
                0.75,
                LineCap::Butt,
                c_baseline,
            );

            // Waveform peak bars
            let bar_count = peaks.len().max(1);
            let slot_w = inner_w / bar_count as f32;
            let bar_w = (slot_w * 0.62).clamp(1.5, 5.0);
            for (idx, &amp) in peaks.iter().enumerate() {
                let frac = (idx as f32 + 0.5) / bar_count as f32;
                let x = pad_x + idx as f32 * slot_w + (slot_w - bar_w) * 0.5;
                let bh = (amp * inner_h * 0.92).max(4.0);
                let y = mid_y - bh * 0.5;
                let col = if frac <= progress {
                    c_played
                } else {
                    c_unplayed
                };
                sh = sh.rounded_rect([x, y, bar_w, bh], bar_w * 0.45, col);
            }

            // Timeline note marker triangles at top edge
            for &(pct, is_agent) in &note_marks {
                let nx = pad_x + pct * inner_w;
                let nc = if is_agent { c_amber } else { c_played };
                sh = sh.fill(vec![[nx - 4.0, 2.0], [nx + 4.0, 2.0], [nx, 8.0]], nc);
            }

            // Hover cursor guide
            if hover_pct >= 0.0 {
                let hx = pad_x + hover_pct.clamp(0.0, 1.0) * inner_w;
                sh = sh.line([hx, 4.0], [hx, h - 4.0], 1.0, LineCap::Round, c_cursor.alpha(0.35));
            }

            // Playhead cursor line
            let px = pad_x + progress * inner_w;
            sh = sh.line([px, 2.0], [px, h - 2.0], 2.0, LineCap::Round, c_cursor);

            sh
        },
    )
    .key(format!("{key}/waveform-canvas"))
    .w_full()
    .h(88.0);

    let k_drag = key.to_owned();
    let k_move = key.to_owned();
    let k_leave = key.to_owned();
    el()
        .key(format!("{key}/waveform"))
        .role("slider")
        .label(format!(
            "Audio waveform scrub (duration {})",
            format_time_ms(st.duration_ms)
        ))
        .range_value(0.0, 0.0, 1.0)
        .live_range_value(&st.live_progress)
        .w_full()
        .h(88.0)
        .cursor(Cursor::Pointer)
        .on_pointer_move_local(move |_s: &mut State, ev: PointerEvent, tx: &mut Tx| {
            tx.live_only();
            let pct = ((ev.x - 12.0) / (ev.w - 24.0).max(1.0)).clamp(0.0, 1.0);
            with_player_live_mut(&k_move, |p| {
                p.hover_pct = Some(pct);
                p.live_hover_opacity.set(1.0);
                p.live_hover_time
                    .set(format_time_ms(f64::from(pct) * p.duration_ms));
                if p.live_hover_pct.set(pct) {
                    p.live_canvas_rev.bump();
                }
            });
        })
        .on_hover_change(move |_s: &mut State, hovered: bool, tx: &mut Tx| {
            tx.live_only();
            if !hovered {
                with_player_live_mut(&k_leave, |p| {
                    p.hover_pct = None;
                    p.live_hover_opacity.set(0.0);
                    if p.live_hover_pct.set(-1.0) {
                        p.live_canvas_rev.bump();
                    }
                });
            }
        })
        .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
            Phase::Down | Phase::Move => {
                let pct = ((drag.x - 12.0) / (drag.w - 24.0).max(1.0)).clamp(0.0, 1.0);
                with_player_live_mut(&k_drag, |p| {
                    p.current_ms = f64::from(pct) * p.duration_ms;
                });
                tx.live_only();
            }
            Phase::Up => {
                with_player_mut(&k_drag, |_| {});
                tx.instant();
            }
        })
        .child(wave_canvas)
        .child(
            el().key(format!("{key}/wave-hover-ts"))
                .pin(None, Some(6.0), Some(10.0), None)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(t.bg_page.alpha(0.82))
                .border(1.0, t.border_subtle)
                .paint_order(30)
                .opacity(0.0)
                .live_opacity(&st.live_hover_opacity)
                .a11y_hidden()
                .child(
                    text(format_time_ms(st.duration_ms))
                        .font(text_px(10.0, 12.0, weight::MEDIUM))
                        .color(t.fg_primary)
                        .live_text(&st.live_hover_time),
                ),
        )
}

// ---------------------------------------------------------------------------
// Shared transport control helpers (rate, loop + A-B, volume slider)
// ---------------------------------------------------------------------------

fn view_rate_button(t: &'static Tok, key: &str, rate: f32) -> El {
    let k = key.to_owned();
    let active = (rate - 1.0).abs() > 0.01;
    row()
        .key(format!("{key}/rate"))
        .role("button")
        .label(format!("Playback speed {}", format_rate_label(rate)))
        .help("Cycle playback speed (0.25× – 2×)")
        .items_center()
        .px(6.0)
        .h(24.0)
        .radius(5.0)
        .fill(if active {
            t.fg_accent.alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_player_mut(&k, |p| p.rate = next_playback_rate(p.rate));
            tx.instant();
        })
        .child(
            text(format_rate_label(rate))
                .font(text_xs_mono(weight::MEDIUM))
                .color(if active { t.fg_accent } else { t.fg_secondary }),
        )
}

fn view_loop_and_ab_buttons(t: &'static Tok, key: &str, st: &PlayerLocalState) -> El {
    let k_loop = key.to_owned();
    let loop_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/loop"),
        if st.looping { "Loop on (L)" } else { "Loop off (L)" },
        icons::repeat(13.0, if st.looping { t.fg_accent } else { t.fg_secondary }),
        st.looping,
        false,
        move |_s, tx| {
            with_player_mut(&k_loop, |p| p.looping = !p.looping);
            tx.instant();
        },
    );

    let k_ab = key.to_owned();
    let (ab_label, ab_active) = if st.ab_loop.is_some() {
        ("A–B ×", true)
    } else if st.pending_a_ms.is_some() {
        ("Set B", true)
    } else {
        ("A–B", false)
    };
    let ab_btn = row()
        .key(format!("{key}/ab-loop"))
        .role("button")
        .label("Set or clear A-B loop")
        .help("Click once for A, again for B, again to clear")
        .items_center()
        .px(6.0)
        .h(24.0)
        .radius(5.0)
        .fill(if ab_active {
            t.share_amber.alpha(0.16)
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if ab_active {
                t.share_amber.alpha(0.45)
            } else {
                Color::TRANSPARENT
            },
        )
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_player_mut(&k_ab, |p| {
                if p.ab_loop.is_some() {
                    p.ab_loop = None;
                    p.pending_a_ms = None;
                } else if let Some(a) = p.pending_a_ms.take() {
                    let b = p.current_ms;
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    if hi - lo >= 200.0 {
                        p.ab_loop = Some((lo, hi));
                    }
                } else {
                    p.pending_a_ms = Some(p.current_ms);
                }
            });
            tx.instant();
        })
        .child(
            text(ab_label)
                .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                .color(if ab_active {
                    t.share_amber
                } else {
                    t.fg_secondary
                }),
        );

    row().items_center().gap(2.0).child(loop_btn).child(ab_btn)
}

fn view_volume_controls(t: &'static Tok, key: &str, volume: f32, muted: bool) -> El {
    let eff = if muted { 0.0 } else { volume.clamp(0.0, 1.0) };
    let k_mute = key.to_owned();
    let mute_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/mute"),
        if muted { "Unmute (M)" } else { "Mute (M)" },
        if muted || eff <= 0.001 {
            icons::volume_x(13.0, t.fg_tertiary)
        } else {
            icons::volume_2(13.0, t.fg_secondary)
        },
        false,
        false,
        move |_s, tx| {
            with_player_mut(&k_mute, |p| p.muted = !p.muted);
            tx.instant();
        },
    );

    let c_track = t.border_strong.alpha(0.45);
    let c_fill = t.fg_accent;
    let c_knob = t.fg_primary;
    let vol_canvas = canvas_with(move |size: [f32; 2], _scale: f32| {
        let [w, h] = size;
        if w <= 2.0 || h <= 2.0 {
            return Shape::new();
        }
        let pad = 4.0;
        let tw = (w - pad * 2.0).max(1.0);
        let ty = (h - 4.0) * 0.5;
        let mut sh = Shape::new();
        sh = sh.rounded_rect([pad, ty, tw, 4.0], 2.0, c_track);
        let fw = eff * tw;
        if fw > 0.5 {
            sh = sh.rounded_rect([pad, ty, fw, 4.0], 2.0, c_fill);
        }
        let kx = pad + fw;
        sh = sh.fill(poly_circle([kx, h * 0.5], 4.5, 14), c_knob);
        sh
    })
    .key(format!("{key}/vol-canvas"))
    .w(54.0)
    .h(20.0);

    let k_vol = key.to_owned();
    let vol_slider = el()
        .key(format!("{key}/vol-slider"))
        .role("slider")
        .label(format!("Volume {}%", (eff * 100.0).round() as u32))
        .w(54.0)
        .h(20.0)
        .cursor(Cursor::Pointer)
        .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            if matches!(drag.phase, Phase::Down | Phase::Move) {
                let v = ((drag.x - 4.0) / (drag.w - 8.0).max(1.0)).clamp(0.0, 1.0);
                let changed = with_player_mut(&k_vol, |p| {
                    let prev_v = p.volume;
                    let prev_m = p.muted;
                    p.volume = v;
                    p.muted = v <= 0.005;
                    (p.volume - prev_v).abs() >= 1e-4 || p.muted != prev_m
                });
                if changed {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            } else {
                tx.live_only();
            }
        })
        .child(vol_canvas);

    row()
        .items_center()
        .gap(2.0)
        .child(mute_btn)
        .child(vol_slider)
}

// ---------------------------------------------------------------------------
// Deterministic cinematic video frame / poster canvas (zero I/O in headless scenes)
// ---------------------------------------------------------------------------

fn render_video_frame_canvas_live(
    t: &'static Tok,
    key: String,
    seed_path: &str,
    live_frac: &Live<f32>,
    rev: &LiveRev,
    mini: bool,
) -> El {
    let seed = media_image::fnv1a_hash(seed_path);
    let c_bg = t.bg_page;
    let c_layer = t.bg_layer_2;
    let c_accent = t.fg_accent;
    let c_amber = t.share_amber;
    let c_info = t.status_info_fg;
    let c_chart = [t.chart_1, t.chart_2, t.chart_3, t.chart_4];
    let c_border = t.border_subtle;
    let live_frac = live_frac.clone();

    canvas_with_live(rev, move |size: [f32; 2], _scale: f32, mut sh: Shape| {
        let [w, h] = size;
        if w <= 2.0 || h <= 2.0 {
            return sh;
        }
        let progress = live_frac.get().clamp(0.0, 1.0);

        // Dark cinema stage matte + graded sky band
        sh = sh.rect([0.0, 0.0, w, h], c_bg.alpha(0.92));
        sh = sh.rect([0.0, 0.0, w, h * 0.58], c_layer.alpha(0.65));

        // Deterministic moving focal subject driven by playback `progress` (0..1)
        let phase = progress * std::f32::consts::TAU + ((seed & 0xFF) as f32 * 0.02);
        let orb_x = w * (0.22 + 0.56 * progress);
        let orb_y = h * (0.36 + 0.08 * phase.sin());
        let orb_r = (w.min(h) * if mini { 0.14 } else { 0.11 }).max(4.0);
        sh = sh.fill(poly_circle([orb_x, orb_y], orb_r * 1.6, 22), c_amber.alpha(0.18));
        sh = sh.fill(poly_circle([orb_x, orb_y], orb_r, 22), c_amber.alpha(0.78));

        // Layered landscape / motion ribbon synced to timestamp
        let mut wave_a = Vec::with_capacity(28);
        let mut wave_b = Vec::with_capacity(28);
        for i in 0..=24 {
            let nx = i as f32 / 24.0;
            let x = nx * w;
            let ya = h * (0.62 + 0.09 * (nx * 4.5 + phase).sin());
            let yb = h * (0.74 + 0.07 * (nx * 6.0 - phase * 0.8).cos());
            wave_a.push([x, ya]);
            wave_b.push([x, yb]);
        }
        let mut poly_a = wave_a.clone();
        poly_a.push([w, h]);
        poly_a.push([0.0, h]);
        sh = sh.fill(poly_a, c_accent.alpha(0.28));
        sh = sh.stroke_with(
            wave_a,
            false,
            if mini { 1.25 } else { 2.0 },
            LineCap::Round,
            c_accent.alpha(0.82),
        );

        let mut poly_b = wave_b.clone();
        poly_b.push([w, h]);
        poly_b.push([0.0, h]);
        sh = sh.fill(poly_b, c_info.alpha(0.22));
        sh = sh.stroke_with(
            wave_b,
            false,
            if mini { 1.0 } else { 1.5 },
            LineCap::Round,
            c_chart[1].alpha(0.75),
        );

        // Subtle broadcast safe-title corner ticks (non-mini only)
        if !mini {
            let m = 14.0;
            let tick = 10.0;
            let tc = c_border.alpha(0.55);
            sh = sh.line([m, m], [m + tick, m], 1.0, LineCap::Round, tc);
            sh = sh.line([m, m], [m, m + tick], 1.0, LineCap::Round, tc);
            sh = sh.line([w - m, m], [w - m - tick, m], 1.0, LineCap::Round, tc);
            sh = sh.line([w - m, m], [w - m, m + tick], 1.0, LineCap::Round, tc);
            sh = sh.line([m, h - m], [m + tick, h - m], 1.0, LineCap::Round, tc);
            sh = sh.line([m, h - m], [m, h - m - tick], 1.0, LineCap::Round, tc);
            sh = sh.line([w - m, h - m], [w - m - tick, h - m], 1.0, LineCap::Round, tc);
            sh = sh.line([w - m, h - m], [w - m, h - m - tick], 1.0, LineCap::Round, tc);
        }

        sh
    })
    .key(key)
    .w_full()
    .h_full()
}

// ---------------------------------------------------------------------------
// Fullscreen video modal portal
// ---------------------------------------------------------------------------

fn view_fullscreen_video_portal(
    cx: &mut Cx<State>,
    key: &str,
    spec: &MediaPlayerSpec,
    st: &PlayerLocalState,
) -> El {
    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();
    let k_close = key.to_owned();
    let make_close = move || {
        let k = k_close.clone();
        move |_s: &mut State, tx: &mut Tx| {
            with_player_mut(&k, |p| p.fullscreen = false);
            tx.instant();
        }
    };

    let stage_w = (win_w - 64.0).max(360.0);
    let stage_h = (win_h - 180.0).max(240.0);
    let frame = render_video_frame_canvas_live(
        t,
        format!("{key}/fs-frame"),
        &spec.path,
        &st.live_progress,
        &st.live_canvas_rev,
        false,
    );

    let modal = col()
        .key(format!("{key}/fs-modal"))
        .role("dialog")
        .label(format!("Fullscreen video: {}", spec.title))
        .w_full()
        .h_full()
        .fill(t.bg_page.alpha(0.96))
        .escape_band(EscapeBand::MODAL)
        .modal_tx(true, make_close())
        .on_escape(make_close())
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .pt(36.0)
                .pb(10.0)
                .px(20.0)
                .child(icons::video(15.0, t.fg_primary))
                .child(
                    text(spec.title.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(media_image::chrome_icon_btn(
                    t,
                    format!("{key}/fs-close"),
                    "Exit fullscreen (Escape)",
                    icons::x(16.0, t.fg_primary),
                    false,
                    false,
                    make_close(),
                )),
        )
        .child(
            el().w_full()
                .grow(1.0)
                .center()
                .child(
                    el().size(stage_w, stage_h)
                        .radius(10.0)
                        .clip_soft(0.0)
                        .border(1.0, t.border_subtle)
                        .child(frame),
                ),
        )
        .child(view_video_transport_bar(t, key, spec, st));

    let overlay = el()
        .key(format!("{key}/fs-overlay"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(scrim_color())
        .transition(overlay_fade_transition())
        .child(modal);

    el().key(format!("{key}/fs-host"))
        .size(0.0, 0.0)
        .portal(OVERLAY_MODALS, overlay)
}

// ---------------------------------------------------------------------------
// Keyboard shortcuts (Space, Left/Right, ,/., M, L, C, F)
// ---------------------------------------------------------------------------

fn handle_player_key(key: &str, fps: f32, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if media_annotations::handle_annotation_key(key, ev, tx) {
        return true;
    }
    match &ev.key {
        Key::Text(s) if s == " " || s == "k" || s == "K" => {
            with_player_mut(key, |p| p.playing = !p.playing);
            sync_player_wake(tx);
            tx.instant();
            true
        }
        Key::Left => {
            with_player_mut(key, |p| {
                p.current_ms = (p.current_ms - 5000.0).max(0.0);
            });
            tx.instant();
            true
        }
        Key::Right => {
            with_player_mut(key, |p| {
                p.current_ms = (p.current_ms + 5000.0).min(p.duration_ms);
            });
            tx.instant();
            true
        }
        Key::Text(s) if s == "," => {
            with_player_mut(key, |p| {
                p.playing = false;
                p.current_ms = compute_frame_step_ms(p.current_ms, p.duration_ms, fps, -1);
            });
            sync_player_wake(tx);
            tx.instant();
            true
        }
        Key::Text(s) if s == "." => {
            with_player_mut(key, |p| {
                p.playing = false;
                p.current_ms = compute_frame_step_ms(p.current_ms, p.duration_ms, fps, 1);
            });
            sync_player_wake(tx);
            tx.instant();
            true
        }
        Key::Text(s) if s == "m" || s == "M" => {
            with_player_mut(key, |p| p.muted = !p.muted);
            tx.instant();
            true
        }
        Key::Text(s) if s == "l" || s == "L" => {
            with_player_mut(key, |p| p.looping = !p.looping);
            tx.instant();
            true
        }
        Key::Text(s) if s == "c" || s == "C" => {
            with_player_mut(key, |p| p.captions_on = !p.captions_on);
            tx.instant();
            true
        }
        Key::Text(s) if s == "f" || s == "F" => {
            with_player_mut(key, |p| p.fullscreen = !p.fullscreen);
            tx.instant();
            true
        }
        _ => false,
    }
}

fn poly_circle(center: [f32; 2], radius_px: f32, segments: usize) -> Vec<[f32; 2]> {
    let n = segments.max(8);
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let theta = (i as f32 / n as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        pts.push([center[0] + radius_px * cos, center[1] + radius_px * sin]);
    }
    pts
}
