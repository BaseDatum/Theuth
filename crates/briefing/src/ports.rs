//! What the engine needs from the world, as traits, so tests (and lane 5's e2e) run it without
//! the full engine: the attention view, the action paths, the clock, the answer classifier, the
//! optional polish model and the store. [`crate::live`] implements them over the real actors.

use crate::wire::{BriefingId, BriefingLogRow, BriefingState};
use roster::attention::AttentionItem;
use std::sync::Mutex;

/// One item of the attention view, with why it may never be answered by voice.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceItem {
    /// The item as `attention_list` shows it.
    pub item: AttentionItem,
    /// `Some(reason)`: the approval is human-only / always-ask / MFA (219) — needs the screen.
    pub screen_only: Option<String>,
}

impl SourceItem {
    /// An item with no extra screen-only flag.
    #[must_use]
    pub fn new(item: AttentionItem) -> Self {
        Self {
            item,
            screen_only: None,
        }
    }
}

/// The attention view, in `attention_list` order.
#[async_trait::async_trait]
pub trait AttentionSource: Send + Sync {
    /// The current items.
    async fn list(&self) -> Result<Vec<SourceItem>, String>;
}

/// The existing action paths (contract §6 "Act"). The briefing has no privilege the screen lacks.
#[async_trait::async_trait]
pub trait ActionSink: Send + Sync {
    /// Run `action` (an `ItemOutcome.action`, or `leave`) on `item`; `note` rides along where the
    /// path takes one (send back).
    async fn act(
        &self,
        item: &AttentionItem,
        action: &str,
        note: Option<&str>,
    ) -> Result<(), String>;
    /// Hide `item` until `until_ms` (the attention snooze presets).
    async fn snooze(&self, item: &str, until_ms: u64) -> Result<(), String>;
    /// One owner turn on `session` (talk to it / answer plus a note).
    async fn forward(&self, session: &str, text: &str) -> Result<(), String>;
}

/// Wall clock in ms since the epoch.
pub trait Clock: Send + Sync {
    /// Now.
    fn now_ms(&self) -> u64;
    /// The `tomorrow` snooze preset (09:00 local the next day) for `now_ms`.
    fn tomorrow_ms(&self, now_ms: u64) -> u64 {
        tomorrow_9am(now_ms)
    }
}

/// The real clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// 09:00 local time on the day after `now_ms` (the Inbox's "tomorrow" preset).
#[must_use]
pub fn tomorrow_9am(now_ms: u64) -> u64 {
    use chrono::{Days, Local, TimeZone};
    let Some(now) = i64::try_from(now_ms)
        .ok()
        .and_then(|ms| Local.timestamp_millis_opt(ms).single())
    else {
        return now_ms + 86_400_000;
    };
    now.date_naive()
        .checked_add_days(Days::new(1))
        .and_then(|d| d.and_hms_opt(9, 0, 0))
        .and_then(|t| Local.from_local_datetime(&t).earliest())
        .and_then(|t| u64::try_from(t.timestamp_millis()).ok())
        .unwrap_or(now_ms + 86_400_000)
}

/// What a classifier made of a transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct Classified {
    /// One of the offered labels; `None` when nothing fits.
    pub label: Option<String>,
    /// Raw margin in `0..=1`.
    pub confidence: f32,
}

/// Maps a transcript onto one of `labels` (contract §6 "Classify").
#[async_trait::async_trait]
pub trait AnswerClassifier: Send + Sync {
    /// `"decision:<checkpoint>"` | `"keywords"`.
    fn name(&self) -> String;
    /// Pick one of `labels` for `transcript`; `context` is the item as spoken.
    async fn classify(
        &self,
        transcript: &str,
        labels: &[String],
        context: &str,
    ) -> Result<Classified, String>;
}

/// The optional small-model polish pass (D8).
#[async_trait::async_trait]
pub trait Polisher: Send + Sync {
    /// The model's name, for the log.
    fn model(&self) -> String;
    /// A smoother version of `template` using only `fields`, run for the asking `session` (the
    /// side-model path needs one); `Err` on failure / timeout.
    async fn polish(
        &self,
        session: Option<&str>,
        fields: &str,
        template: &str,
    ) -> Result<String, String>;
}

/// Where briefings and their script rows are kept.
#[async_trait::async_trait]
pub trait BriefingStore: Send + Sync {
    /// Upsert the briefing row.
    async fn save(&self, state: &BriefingState, ended_ms: Option<u64>) -> Result<(), String>;
    /// Append script rows.
    async fn append(&self, id: &BriefingId, rows: &[BriefingLogRow]) -> Result<(), String>;
    /// Every script row of `id`, in order.
    async fn log(&self, id: &BriefingId) -> Result<Vec<BriefingLogRow>, String>;
}

/// An in-memory [`BriefingStore`] (tests; the fallback when the store cannot open).
#[derive(Debug, Default)]
pub struct MemoryStore {
    rows: Mutex<Vec<(BriefingId, BriefingLogRow)>>,
    saved: Mutex<Vec<(BriefingState, Option<u64>)>>,
}

impl MemoryStore {
    /// The last saved state of every briefing, oldest first.
    #[must_use]
    pub fn saved(&self) -> Vec<(BriefingState, Option<u64>)> {
        self.saved.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl BriefingStore for MemoryStore {
    async fn save(&self, state: &BriefingState, ended_ms: Option<u64>) -> Result<(), String> {
        let mut saved = self.saved.lock().map_err(|e| e.to_string())?;
        saved.retain(|(s, _)| s.id != state.id);
        saved.push((state.clone(), ended_ms));
        Ok(())
    }

    async fn append(&self, id: &BriefingId, rows: &[BriefingLogRow]) -> Result<(), String> {
        let mut all = self.rows.lock().map_err(|e| e.to_string())?;
        all.extend(rows.iter().map(|r| (id.clone(), r.clone())));
        Ok(())
    }

    async fn log(&self, id: &BriefingId) -> Result<Vec<BriefingLogRow>, String> {
        let all = self.rows.lock().map_err(|e| e.to_string())?;
        Ok(all
            .iter()
            .filter(|(i, _)| i == id)
            .map(|(_, r)| r.clone())
            .collect())
    }
}
