//! Shared wire-frame backlog; admission and transport envelopes stay outside it.
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::Instant;
use wire::{Delta, WireFrame};

/// 129 §3.1: the event types a connection's focus filters and a stream merges
/// while they wait. Everything else passes untouched.
pub fn is_delta(ev: &WireFrame) -> bool {
    ev.policy.delta != Delta::Control
}

/// Pending deltas go out at least this often when the sink has room (129 §3.1).
pub(crate) const FLUSH_MS: u64 = 40;

/// Non-delta events one stream holds for a slow client; past this the oldest
/// is dropped and counted into the next `Lagged` (129 §3.3).
pub const BACKLOG: usize = 8192;

/// What one `subscribe_events` stream shares between its ring reader and its
/// sink writer; locked per statement, never across an await.
pub struct Stream {
    /// Pending frames, merged and bounded by this stream.
    pub backlog: Backlog,
    /// Descendants-mode tree; `wanted` enrols spawned children into it.
    pub tree: Option<HashSet<String>>,
    /// The ring is gone: the writer returns once the backlog is empty.
    pub closed: bool,
}

enum QueuedFrame {
    Shared(Arc<WireFrame>),
    /// `AppendText` deltas accumulated alongside a shared base frame so we avoid
    /// cloning the entire `serde_json::Value` tree until the frame is actually emitted
    /// (and skip cloning completely if the base `Arc` becomes uniquely owned by then).
    Appended {
        base: Arc<WireFrame>,
        extra: String,
    },
}

impl QueuedFrame {
    fn as_frame(&self) -> &WireFrame {
        match self {
            Self::Shared(frame) | Self::Appended { base: frame, .. } => frame,
        }
    }

    fn append_text(&mut self, add: &str) {
        match self {
            Self::Appended { extra, .. } => extra.push_str(add),
            Self::Shared(arc) => {
                if let Some(frame) = Arc::get_mut(arc) {
                    if let Some(serde_json::Value::String(acc)) = frame.event.get_mut("text") {
                        acc.push_str(add);
                    }
                } else if arc.event.get("text").is_some_and(|t| t.is_string()) {
                    let base = Arc::clone(arc);
                    *self = Self::Appended {
                        base,
                        extra: add.to_owned(),
                    };
                }
            }
        }
    }

    fn into_arc(self) -> Arc<WireFrame> {
        match self {
            Self::Shared(frame) => frame,
            Self::Appended { base, extra } => {
                let mut frame = Arc::try_unwrap(base).unwrap_or_else(|arc| (*arc).clone());
                if let Some(serde_json::Value::String(acc)) = frame.event.get_mut("text") {
                    acc.push_str(&extra);
                }
                Arc::new(frame)
            }
        }
    }
}

/// Frames of one stream between the ring and the sink, in emit order (129 §3.1,
/// §3.3). A delta merges into the latest frame of its key unless a non-delta
/// event of its session came after that frame, so per-session order is exact;
/// a delta batch waits up to `FLUSH_MS` unless a non-delta is queued behind it.
#[derive(Default)]
pub struct Backlog {
    frames: std::collections::VecDeque<QueuedFrame>,
    /// Non-delta frames in `frames`, at most `BACKLOG`.
    control: usize,
    /// Delta frames in `frames`.
    deltas: usize,
    /// Delta frames of the batch currently going out.
    due: usize,
    /// When the pending delta batch is due.
    flush_at: Option<Instant>,
    /// Non-delta events dropped since the last `Lagged`.
    pub lost: u64,
}

/// What the sink writer does next.
pub enum Next {
    /// Emit one shared frame.
    Frame(Arc<WireFrame>),
    /// Emit the number of discarded non-delta frames.
    Lagged(u64),
    /// Nothing due: wake on the next push, or at the instant.
    Wait(Option<Instant>),
}

impl Backlog {
    /// Enqueue a frame, preserving per-session order and bounded controls.
    pub fn push(&mut self, ev: Arc<WireFrame>, now: Instant) {
        if !is_delta(&ev) {
            if self.control == BACKLOG {
                // ponytail: O(n) scan from the front; the oldest non-delta is near it.
                if let Some(i) = self.frames.iter().position(|f| !is_delta(f.as_frame())) {
                    self.frames.remove(i);
                }
                self.control -= 1;
                self.lost += 1;
            }
            self.control += 1;
            self.frames.push_back(QueuedFrame::Shared(ev));
            return;
        }
        let same = |a: &serde_json::Value, b: &serde_json::Value, k: &str| a.get(k) == b.get(k);
        for f in self.frames.iter_mut().rev() {
            let frame = f.as_frame();
            if !same(&frame.event, &ev.event, "session") {
                continue;
            }
            if !is_delta(frame) {
                break;
            }
            if frame.descriptor.as_ref().map(|d| (d.topic, d.version))
                == ev.descriptor.as_ref().map(|d| (d.topic, d.version))
                && same(&frame.event, &ev.event, "type")
                && same(&frame.event, &ev.event, "turn")
                && same(&frame.event, &ev.event, "call_id")
            {
                // Text concatenates; cumulative progress keeps the latest frame.
                if ev.policy.delta == Delta::AppendText {
                    if let Some(add) = ev.event.get("text").and_then(|t| t.as_str()) {
                        f.append_text(add);
                    }
                } else {
                    *f = QueuedFrame::Shared(ev);
                }
                return;
            }
        }
        if self.deltas == 0 {
            self.flush_at = Some(now + Duration::from_millis(FLUSH_MS));
        }
        self.deltas += 1;
        self.frames.push_back(QueuedFrame::Shared(ev));
    }

    /// Select the next frame or its next wake deadline.
    pub fn next(&mut self, now: Instant) -> Next {
        if self.lost > 0 {
            return Next::Lagged(std::mem::take(&mut self.lost));
        }
        let Some(delta) = self.frames.front().map(|f| is_delta(f.as_frame())) else {
            return Next::Wait(None);
        };
        if delta {
            if self.due == 0 && self.control == 0 {
                if let Some(at) = self.flush_at
                    && at > now
                {
                    return Next::Wait(Some(at));
                }
                // The batch is due: everything pending goes; later arrivals
                // start the next one.
                self.due = self.deltas;
                self.flush_at = Some(now + Duration::from_millis(FLUSH_MS));
            }
            self.deltas -= 1;
            self.due = self.due.saturating_sub(1);
            if self.deltas == 0 {
                self.flush_at = None;
            }
        } else {
            self.control -= 1;
        }
        Next::Frame(self.frames.pop_front().expect("front exists").into_arc())
    }
}
