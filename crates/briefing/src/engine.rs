//! The briefing engine (contract §6): queue snapshot, script, answer mapping, read-back,
//! held-then-committed actions (so undo is a true revert), talk-to-it, self-echo guard,
//! live queue, recap, pause / resume. Pure over [`crate::ports`]; the actor wraps it.

use crate::BriefingConfig;
use crate::WalkWhenYouCan;
use crate::classify::{self, labels_for};
use crate::ports::{
    ActionSink, AnswerClassifier, AttentionSource, BriefingStore, Clock, Polisher, SourceItem,
};
use crate::script::{self, Draft, Line, lane};
use crate::wire::*;
use roster::attention::{AttentionItem, AttentionKind, AttentionLane};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Everything the engine talks to.
#[derive(Clone)]
pub struct Deps {
    /// The attention view.
    pub source: Arc<dyn AttentionSource>,
    /// The action paths.
    pub sink: Arc<dyn ActionSink>,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The answer classifier.
    pub classifier: Arc<dyn AnswerClassifier>,
    /// The optional polish model (used only when `briefing.polish`).
    pub polisher: Option<Arc<dyn Polisher>>,
    /// Where briefings are kept.
    pub store: Arc<dyn BriefingStore>,
}

/// Actions the briefing may take by voice; any other outcome needs the screen.
const VOICE_ACTIONS: [&str; 9] = [
    "allow",
    "deny",
    "approve",
    "send_back",
    "hire",
    "decline",
    "lift_limit",
    "yes",
    "no",
];

/// Tools whose allow cannot be taken back (D9 "irreversible").
const IRREVERSIBLE_TOOLS: [&str; 9] = [
    "share_publish",
    "send_message",
    "mail_send",
    "email_send",
    "telegram_send",
    "slack_send",
    "signal_send",
    "whatsapp_send",
    "publish",
];

/// Words in an approval's ask that make it irreversible (push to a shared branch, spend, delete).
const IRREVERSIBLE_WORDS: [&str; 8] = [
    "push", "delete", "rm", "spend", "pay", "purchase", "publish", "drop",
];

/// Positive outcome keys (the ones a read-back guards).
const POSITIVE: [&str; 5] = ["allow", "approve", "hire", "lift_limit", "yes"];

/// How many finished / paused briefings stay in memory.
const KEEP_RUNS: usize = 16;

#[derive(Clone, Debug, PartialEq)]
enum Awaiting {
    Nothing,
    ReadBack {
        idx: usize,
        action: String,
        note: Option<String>,
    },
    Boundary,
}

#[derive(Clone, Debug, PartialEq)]
enum HeldKind {
    Act {
        action: String,
        note: Option<String>,
    },
    Snooze {
        until_ms: u64,
    },
    Forward {
        session: String,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct Held {
    idx: usize,
    kind: HeldKind,
    action: String,
    until_ms: u64,
    confirm_seq: u32,
}

struct Run {
    state: BriefingState,
    snap: HashMap<String, SourceItem>,
    awaiting: Awaiting,
    misses: u32,
    held: Option<Held>,
    last_said: String,
    paused_ms: Option<u64>,
    walked_on: bool,
    stay: Option<(usize, String, u64)>,
    pending: Vec<Draft>,
    /// The polish model and validator verdict of the next item draft emitted.
    pending_meta: Option<(String, String)>,
    log: Vec<BriefingLogRow>,
    events: Vec<BriefingEventKind>,
    ended_ms: Option<u64>,
}

struct Cx<'a> {
    cfg: &'a BriefingConfig,
    deps: &'a Deps,
}

/// What one handled answer did.
struct Handled {
    answer: Option<MappedAnswer>,
    outcome: AnswerOutcome,
    say: Vec<Draft>,
}

impl Handled {
    fn new(answer: Option<MappedAnswer>, outcome: AnswerOutcome, say: Vec<Draft>) -> Self {
        Self {
            answer,
            outcome,
            say,
        }
    }
}

/// The briefings of one engine.
pub struct Engine {
    cfg: BriefingConfig,
    deps: Deps,
    runs: Vec<Run>,
    events: Vec<BriefingEvent>,
}

fn norm(s: &str) -> String {
    script::tokens(s).join(" ")
}

impl Engine {
    /// An engine over `deps`.
    #[must_use]
    pub fn new(cfg: BriefingConfig, deps: Deps) -> Self {
        Self {
            cfg,
            deps,
            runs: Vec::new(),
            events: Vec::new(),
        }
    }

    /// The config in force.
    #[must_use]
    pub fn config(&self) -> &BriefingConfig {
        &self.cfg
    }

    fn find(&self, id: &BriefingId) -> Result<usize, String> {
        self.runs
            .iter()
            .position(|r| &r.state.id == id)
            .ok_or_else(|| format!("no briefing {id}"))
    }

    /// Events produced since the last drain (the actor publishes them).
    pub fn drain_events(&mut self) -> Vec<BriefingEvent> {
        for r in &mut self.runs {
            for e in r.events.drain(..) {
                self.events.push(BriefingEvent {
                    briefing: r.state.id.clone(),
                    surface: r.state.surface,
                    event: e,
                });
            }
        }
        std::mem::take(&mut self.events)
    }

    /// The earliest held-action deadline, for the actor's timer.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        self.runs
            .iter()
            .filter_map(|r| r.held.as_ref().map(|h| h.until_ms))
            .min()
    }

    /// Start, or resume a paused briefing younger than `briefing.resume_ms`.
    pub async fn start(&mut self, s: BriefingStart) -> Result<BriefingStep, String> {
        let now = self.deps.clock.now_ms();
        let deps = self.deps.clone();
        let cfg = self.cfg.clone();
        let cx = Cx {
            cfg: &cfg,
            deps: &deps,
        };
        if s.resume
            && let Some(idx) = self.runs.iter().rposition(|r| {
                r.state.status == BriefingStatus::Running
                    || (r.state.status == BriefingStatus::Paused
                        && r.paused_ms
                            .is_some_and(|p| now.saturating_sub(p) < cfg.resume_ms))
            })
        {
            let run = &mut self.runs[idx];
            let resumed = run.state.status == BriefingStatus::Paused;
            run.state.status = BriefingStatus::Running;
            run.paused_ms = None;
            run.state.surface = s.surface;
            if let Some(aec) = s.aec {
                run.state.push_to_talk = !aec;
            }
            let mut say = run.refresh(&cx).await.0;
            let left = run.left();
            say.insert(
                0,
                script::notice(
                    None,
                    &format!("Picking up — {} left.", number_word(left)),
                    &["briefing.items"],
                    None,
                ),
            );
            if resumed {
                run.events.push(BriefingEventKind::Resumed);
            }
            say.extend(run.current_or_advance(&cx).await);
            let out = run.emit_all(&cx, say, now).await;
            let step = run.step(out, Vec::new());
            deps.store.save(&run.state, None).await.ok();
            return Ok(step);
        }
        // A new briefing pauses any running one.
        for r in &mut self.runs {
            if r.state.status == BriefingStatus::Running
                || r.state.status == BriefingStatus::AwaitingReadBack
            {
                r.state.status = BriefingStatus::Paused;
                r.paused_ms = Some(now);
                r.events.push(BriefingEventKind::Paused);
            }
        }
        let live = deps.source.list().await?;
        let mut run = Run::new(&s, now, live);
        run.events.push(BriefingEventKind::Started);
        let skip_overview = s.skip_overview.unwrap_or(cfg.skip_overview);
        let mut say = Vec::new();
        if !skip_overview {
            say.push(run.overview(&cfg));
        }
        say.extend(run.current_or_advance(&cx).await);
        let list = match s.surface {
            BriefingSurface::Telegram
            | BriefingSurface::Signal
            | BriefingSurface::Whatsapp
            | BriefingSurface::Slack
            | BriefingSurface::Test => run.list(),
            BriefingSurface::Desktop | BriefingSurface::Phone => Vec::new(),
        };
        let out = run.emit_all(&cx, say, now).await;
        let step = run.step(out, list);
        deps.store.save(&run.state, None).await.ok();
        self.runs.push(run);
        self.prune();
        Ok(step)
    }

    fn prune(&mut self) {
        while self.runs.len() > KEEP_RUNS {
            let Some(i) = self
                .runs
                .iter()
                .position(|r| r.state.status == BriefingStatus::Done && r.held.is_none())
            else {
                break;
            };
            self.runs.remove(i);
        }
    }

    /// What to say next: the current item when nothing has been said for it, a reply the
    /// owner waits for ("stay with this one"), or nothing new.
    pub async fn next(&mut self, id: &BriefingId) -> Result<BriefingStep, String> {
        let idx = self.find(id)?;
        let now = self.deps.clock.now_ms();
        let deps = self.deps.clone();
        let cfg = self.cfg.clone();
        let cx = Cx {
            cfg: &cfg,
            deps: &deps,
        };
        let run = &mut self.runs[idx];
        if run.state.status == BriefingStatus::Paused {
            return Err("briefing is paused; start with resume to pick up".into());
        }
        let (mut say, current_gone) = run.refresh(&cx).await;
        say.splice(0..0, std::mem::take(&mut run.pending));
        if let Some((item_idx, session, since)) = run.stay.clone() {
            if let Some(reply) = run.reply_from(&session, since) {
                run.stay = None;
                say.push(reply);
                if run.state.items.get(item_idx).is_some() {
                    say.extend(run.advance(&cx).await);
                }
            }
        } else if current_gone || run.current().is_none() {
            say.extend(run.current_or_advance(&cx).await);
        }
        let out = run.emit_all(&cx, say, now).await;
        Ok(run.step(out, Vec::new()))
    }

    /// The owner's answer.
    pub async fn answer(&mut self, a: BriefingAnswer) -> Result<BriefingStep, String> {
        let idx = self.find(&a.briefing)?;
        let now = self.deps.clock.now_ms();
        let deps = self.deps.clone();
        let cfg = self.cfg.clone();
        let cx = Cx {
            cfg: &cfg,
            deps: &deps,
        };
        let run = &mut self.runs[idx];
        let after_seq = run.last_seq();
        let transcript = tools::secrets::redact(a.transcript.trim()).into_owned();
        let handled = run.answer(&cx, &a, &transcript, now).await;
        let out = run.emit_all(&cx, handled.say, now).await;
        let heard = BriefingHeard {
            after_seq,
            transcript,
            answer: handled.answer,
            outcome: handled.outcome,
            at_ms: now,
        };
        run.state.heard.push(heard.clone());
        run.events.push(BriefingEventKind::Answered { heard });
        let ended = run.ended_ms;
        deps.store.save(&run.state, ended).await.ok();
        Ok(run.step(out, Vec::new()))
    }

    /// Revert the held action.
    pub async fn undo(&mut self, id: &BriefingId) -> Result<BriefingStep, String> {
        let idx = self.find(id)?;
        let now = self.deps.clock.now_ms();
        let deps = self.deps.clone();
        let cfg = self.cfg.clone();
        let cx = Cx {
            cfg: &cfg,
            deps: &deps,
        };
        let run = &mut self.runs[idx];
        let after_seq = run.last_seq();
        let handled = run.undo(&cx, now).await;
        let out = run.emit_all(&cx, handled.say, now).await;
        let heard = BriefingHeard {
            after_seq,
            transcript: classify::UNDO.into(),
            answer: None,
            outcome: handled.outcome,
            at_ms: now,
        };
        run.state.heard.push(heard.clone());
        run.events.push(BriefingEventKind::Answered { heard });
        Ok(run.step(out, Vec::new()))
    }

    /// Pause; the held action is committed.
    pub async fn stop(&mut self, id: &BriefingId) -> Result<BriefingState, String> {
        let idx = self.find(id)?;
        let now = self.deps.clock.now_ms();
        let deps = self.deps.clone();
        let cfg = self.cfg.clone();
        let cx = Cx {
            cfg: &cfg,
            deps: &deps,
        };
        let run = &mut self.runs[idx];
        run.commit(&cx).await;
        run.pause(now);
        deps.store.save(&run.state, None).await.ok();
        Ok(run.state.clone())
    }

    /// One briefing, or the newest running / paused one.
    #[must_use]
    pub fn state(&self, id: Option<&BriefingId>) -> Option<BriefingState> {
        match id {
            Some(id) => self
                .runs
                .iter()
                .find(|r| &r.state.id == id)
                .map(|r| r.state.clone()),
            None => self
                .runs
                .iter()
                .rev()
                .find(|r| r.state.status != BriefingStatus::Done)
                .map(|r| r.state.clone()),
        }
    }

    /// The client finished playing `seq`: the undo window of a held action runs from when its
    /// confirmation was heard.
    pub fn heard(&mut self, id: &BriefingId, seq: u32) -> Result<(), String> {
        let idx = self.find(id)?;
        let now = self.deps.clock.now_ms();
        let undo_ms = self.cfg.undo_ms;
        let run = &mut self.runs[idx];
        if let Some(h) = run.held.as_mut()
            && seq >= h.confirm_seq
        {
            h.until_ms = h.until_ms.max(now + undo_ms);
            run.state.undo_until_ms = Some(h.until_ms);
        }
        Ok(())
    }

    /// The script log.
    pub async fn log(&self, id: &BriefingId) -> Result<Vec<BriefingLogRow>, String> {
        if let Some(r) = self.runs.iter().find(|r| &r.state.id == id) {
            return Ok(r.log.clone());
        }
        self.deps.store.log(id).await
    }

    /// Commit every held action whose undo window has passed.
    pub async fn tick(&mut self) {
        let now = self.deps.clock.now_ms();
        let deps = self.deps.clone();
        let cfg = self.cfg.clone();
        let cx = Cx {
            cfg: &cfg,
            deps: &deps,
        };
        for run in &mut self.runs {
            if run.held.as_ref().is_some_and(|h| h.until_ms <= now) {
                run.commit(&cx).await;
                let ended = run.ended_ms;
                deps.store.save(&run.state, ended).await.ok();
            }
        }
    }
}

fn number_word(n: usize) -> String {
    const W: [&str; 11] = [
        "none", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    W.get(n).map_or_else(|| n.to_string(), |w| (*w).to_owned())
}

fn is_irreversible(i: &AttentionItem) -> bool {
    if i.risk == Some(tools::Risk::Destructive) {
        return true;
    }
    if i.tool
        .as_deref()
        .is_some_and(|t| IRREVERSIBLE_TOOLS.contains(&t))
    {
        return true;
    }
    if i.kind == AttentionKind::Budget {
        return true;
    }
    if i.kind == AttentionKind::Approval {
        let text = format!(
            "{} {}",
            i.detail.as_deref().unwrap_or_default(),
            i.ask_line.as_deref().unwrap_or_default()
        );
        let t = script::tokens(&text);
        return IRREVERSIBLE_WORDS.iter().any(|w| t.iter().any(|x| x == w));
    }
    false
}

impl Run {
    fn new(s: &BriefingStart, now: u64, live: Vec<SourceItem>) -> Self {
        let mut items = Vec::new();
        let mut snap = HashMap::new();
        let mut stopped = Vec::new();
        let mut wait = Vec::new();
        for si in live {
            match lane(&si.item) {
                AttentionLane::Digest => continue,
                AttentionLane::Stopped => stopped.push(si.item.id.clone()),
                AttentionLane::WhenYouCan => wait.push(si.item.id.clone()),
            }
            snap.insert(si.item.id.clone(), si);
        }
        for id in stopped.iter().chain(&wait) {
            let si = &snap[id];
            let state = if lane(&si.item) == AttentionLane::Stopped && screen_reason(si).is_some() {
                ItemBriefState::NeedsScreen
            } else {
                ItemBriefState::Pending
            };
            items.push(BriefingItem {
                item: id.clone(),
                lane: lane(&si.item),
                state,
                action: None,
            });
        }
        Self {
            state: BriefingState {
                id: BriefingId::new(),
                surface: s.surface,
                status: BriefingStatus::Running,
                started_ms: now,
                cursor: 0,
                items,
                said: Vec::new(),
                heard: Vec::new(),
                undo_until_ms: None,
                recap: None,
                push_to_talk: s.aec == Some(false),
            },
            snap,
            awaiting: Awaiting::Nothing,
            misses: 0,
            held: None,
            last_said: String::new(),
            paused_ms: None,
            walked_on: false,
            stay: None,
            pending: Vec::new(),
            pending_meta: None,
            log: Vec::new(),
            events: Vec::new(),
            ended_ms: None,
        }
    }

    fn last_seq(&self) -> u32 {
        self.state.said.last().map_or(0, |u| u.seq)
    }

    fn item(&self, idx: usize) -> Option<&SourceItem> {
        self.state
            .items
            .get(idx)
            .and_then(|b| self.snap.get(&b.item))
    }

    fn cursor(&self) -> usize {
        usize::try_from(self.state.cursor).unwrap_or(0)
    }

    fn current(&self) -> Option<usize> {
        let c = self.cursor();
        (self.state.items.get(c).map(|b| b.state) == Some(ItemBriefState::Current)).then_some(c)
    }

    fn left(&self) -> usize {
        self.state
            .items
            .iter()
            .filter(|b| matches!(b.state, ItemBriefState::Pending | ItemBriefState::Current))
            .filter(|b| self.walked_on || b.lane == AttentionLane::Stopped)
            .count()
    }

    fn step(&self, say: Vec<BriefingUtterance>, list: Vec<BriefingListEntry>) -> BriefingStep {
        BriefingStep {
            state: self.state.clone(),
            say,
            list,
        }
    }

    fn list(&self) -> Vec<BriefingListEntry> {
        let mut n = 0;
        self.state
            .items
            .iter()
            .filter(|b| b.state != ItemBriefState::NeedsScreen)
            .filter_map(|b| self.snap.get(&b.item))
            .map(|si| {
                n += 1;
                let (role, _) = script::who(&si.item);
                let ask = si
                    .item
                    .ask_line
                    .clone()
                    .unwrap_or_else(|| si.item.title.clone());
                BriefingListEntry {
                    n,
                    item: si.item.id.clone(),
                    line: script::speakable(&format!("{role} — {ask}")),
                    labels: script::item_labels(&si.item),
                }
            })
            .collect()
    }

    fn overview(&self, cfg: &BriefingConfig) -> Draft {
        let mut stopped = Vec::new();
        let mut screen = Vec::new();
        let mut wait = 0;
        for b in &self.state.items {
            let Some(si) = self.snap.get(&b.item) else {
                continue;
            };
            match (b.lane, b.state) {
                (AttentionLane::Stopped, ItemBriefState::NeedsScreen) => {
                    screen.push((&si.item, screen_reason(si).unwrap_or_default()));
                }
                (AttentionLane::Stopped, _) => stopped.push(&si.item),
                _ => wait += 1,
            }
        }
        script::overview(&stopped, &screen, wait, cfg.overview_words)
    }

    /// Re-read the attention view: items gone → answered elsewhere (silently); new stopped
    /// items → inserted after the current one with "New: …". Returns the notices and whether
    /// the current item went away.
    async fn refresh(&mut self, cx: &Cx<'_>) -> (Vec<Draft>, bool) {
        let Ok(live) = cx.deps.source.list().await else {
            return (Vec::new(), false);
        };
        let ids: HashSet<&str> = live.iter().map(|s| s.item.id.as_str()).collect();
        let held_idx = self.held.as_ref().map(|h| h.idx);
        let mut current_gone = false;
        let cursor = self.cursor();
        for (n, b) in self.state.items.iter_mut().enumerate() {
            if matches!(b.state, ItemBriefState::Pending | ItemBriefState::Current)
                && !ids.contains(b.item.as_str())
                && held_idx != Some(n)
            {
                if b.state == ItemBriefState::Current || n == cursor {
                    current_gone = b.state == ItemBriefState::Current;
                }
                b.state = ItemBriefState::AnsweredElsewhere;
            }
        }
        if current_gone {
            self.awaiting = Awaiting::Nothing;
            self.misses = 0;
        }
        let known: HashSet<String> = self.state.items.iter().map(|b| b.item.clone()).collect();
        let mut notices = Vec::new();
        let mut at = cursor + 1;
        for si in live {
            let is_new = !known.contains(&si.item.id) && lane(&si.item) == AttentionLane::Stopped;
            if is_new {
                let state = if screen_reason(&si).is_some() {
                    ItemBriefState::NeedsScreen
                } else {
                    notices.push(script::new_item(&si.item));
                    ItemBriefState::Pending
                };
                let item = BriefingItem {
                    item: si.item.id.clone(),
                    lane: AttentionLane::Stopped,
                    state,
                    action: None,
                };
                at = at.min(self.state.items.len());
                self.state.items.insert(at, item);
                if let Some(h) = self.held.as_mut()
                    && h.idx >= at
                {
                    h.idx += 1;
                }
                at += 1;
            }
            self.snap.insert(si.item.id.clone(), si);
        }
        (notices, current_gone)
    }

    /// The current item again if it is still open, else move on.
    async fn current_or_advance(&mut self, cx: &Cx<'_>) -> Vec<Draft> {
        if let Some(c) = self.current() {
            return vec![self.item_draft(cx, c).await];
        }
        self.advance(cx).await
    }

    /// Move to the next open item; the lane boundary; or the recap.
    async fn advance(&mut self, cx: &Cx<'_>) -> Vec<Draft> {
        self.awaiting = Awaiting::Nothing;
        self.misses = 0;
        let start = match self.current() {
            Some(c) => {
                self.state.items[c].state = ItemBriefState::Skipped;
                c + 1
            }
            None if self.state.said.is_empty() && self.state.cursor == 0 => 0,
            None => self.cursor() + 1,
        };
        // Pending items before the cursor (a "go back" leaves some) are not revisited.
        let mut idx = start;
        while idx < self.state.items.len() {
            let b = &self.state.items[idx];
            if b.state != ItemBriefState::Pending {
                idx += 1;
                continue;
            }
            if b.lane != AttentionLane::Stopped && !self.walked_on {
                match cx.cfg.walk_when_you_can {
                    WalkWhenYouCan::Always => self.walked_on = true,
                    WalkWhenYouCan::Never => return self.finish(),
                    WalkWhenYouCan::Ask => {
                        let wait = self.state.items[idx..]
                            .iter()
                            .filter(|b| b.state == ItemBriefState::Pending)
                            .count();
                        self.state.cursor = u32::try_from(idx.saturating_sub(1)).unwrap_or(0);
                        self.awaiting = Awaiting::Boundary;
                        return vec![script::boundary(wait)];
                    }
                }
            }
            if self.item(idx).is_some_and(|si| screen_reason(si).is_some()) {
                self.state.items[idx].state = ItemBriefState::NeedsScreen;
                idx += 1;
                continue;
            }
            self.state.items[idx].state = ItemBriefState::Current;
            self.state.cursor = u32::try_from(idx).unwrap_or(u32::MAX);
            return vec![self.item_draft(cx, idx).await];
        }
        self.finish()
    }

    fn counts(&self) -> script::Counts {
        let mut c = script::Counts::default();
        for b in &self.state.items {
            match b.state {
                ItemBriefState::Acted => c.acted += 1,
                ItemBriefState::Forwarded => c.forwarded += 1,
                ItemBriefState::Later => c.later += 1,
                ItemBriefState::Skipped => c.skipped += 1,
                ItemBriefState::NeedsScreen => c.needs_screen += 1,
                ItemBriefState::AnsweredElsewhere => c.answered_elsewhere += 1,
                ItemBriefState::Failed => c.failed += 1,
                ItemBriefState::Pending | ItemBriefState::Current => {}
            }
        }
        c
    }

    fn finish(&mut self) -> Vec<Draft> {
        self.awaiting = Awaiting::Nothing;
        let c = self.counts();
        let d = script::recap(&c);
        let recap = BriefingRecap {
            acted: c.acted,
            forwarded: c.forwarded,
            later: c.later,
            skipped: c.skipped,
            needs_screen: c.needs_screen,
            answered_elsewhere: c.answered_elsewhere,
            failed: c.failed,
            text: d.text(),
        };
        self.state.status = BriefingStatus::Done;
        self.state.recap = Some(recap.clone());
        self.events.push(BriefingEventKind::Ended { recap });
        vec![d]
    }

    fn pause(&mut self, now: u64) {
        self.awaiting = Awaiting::Nothing;
        if self.state.status != BriefingStatus::Done {
            self.state.status = BriefingStatus::Paused;
            self.paused_ms = Some(now);
            self.events.push(BriefingEventKind::Paused);
        }
    }

    /// The item script, polished when `briefing.polish` and the validator accepts.
    async fn item_draft(&mut self, cx: &Cx<'_>, idx: usize) -> Draft {
        let Some(si) = self.item(idx) else {
            return script::notice(None, "That one is gone.", &["briefing.items"], None);
        };
        let item = si.item.clone();
        let mut d = script::item(&item, cx.cfg.item_words);
        if let (true, Some(p)) = (cx.cfg.polish, cx.deps.polisher.as_ref()) {
            let fields = script::fields_text(&item);
            let template = d.text();
            let polish = p.polish(item.session.as_deref(), &fields, &template);
            let verdict = match tokio::time::timeout(Duration::from_secs(2), polish).await {
                Ok(Ok(out)) => {
                    let out = script::speakable(&out);
                    match script::validate(&out, &fields, &template, &d.labels, cx.cfg.item_words) {
                        Ok(()) => {
                            let refs = d.lines.iter().flat_map(|l| l.refs.clone()).collect();
                            d.lines = vec![Line {
                                text: out,
                                refs,
                                item: Some(item.id.clone()),
                            }];
                            "accepted".to_owned()
                        }
                        Err(r) => format!("rejected:{r}"),
                    }
                }
                Ok(Err(e)) => format!("rejected:error:{e}"),
                Err(_) => "rejected:timeout".to_owned(),
            };
            self.pending_meta = Some((p.model(), verdict));
        }
        d
    }

    /// The reply of the session the owner stays with, once its `finished:` item arrives.
    fn reply_from(&self, session: &str, since: u64) -> Option<Draft> {
        let prefix = format!("finished:{session}:");
        let si = self
            .snap
            .values()
            .find(|s| s.item.id.starts_with(&prefix) && s.item.at_ms >= since)?;
        let text = si.item.summary.as_deref().unwrap_or(&si.item.title);
        let first = text.split_inclusive(['.', '?', '!']).next().unwrap_or(text);
        Some(script::notice(
            Some(&si.item.id),
            first.trim(),
            &["summary"],
            None,
        ))
    }

    /// Commit the held action through the existing paths.
    async fn commit(&mut self, cx: &Cx<'_>) {
        let Some(h) = self.held.take() else { return };
        self.state.undo_until_ms = None;
        let Some(si) = self.item(h.idx).cloned() else {
            return;
        };
        let res = match &h.kind {
            HeldKind::Act { action, note } => {
                let r = cx.deps.sink.act(&si.item, action, note.as_deref()).await;
                // Answer plus a note: the note goes to the asker the same way as talk to it.
                match (r, note, si.item.session.as_deref()) {
                    (Ok(()), Some(n), Some(s)) if action != "send_back" => {
                        cx.deps
                            .sink
                            .forward(s, &format!("[briefing reply] {n}"))
                            .await
                    }
                    (r, _, _) => r,
                }
            }
            HeldKind::Snooze { until_ms } => cx.deps.sink.snooze(&si.item.id, *until_ms).await,
            HeldKind::Forward { session, text } => cx.deps.sink.forward(session, text).await,
        };
        if let Err(e) = res {
            tracing::warn!(item = %si.item.id, action = %h.action, "briefing action failed: {e}");
            if let Some(b) = self.state.items.get_mut(h.idx) {
                b.state = ItemBriefState::Failed;
            }
            self.pending.push(script::notice(
                Some(&si.item.id),
                "That didn't go through — it's still on your screen.",
                &["action"],
                Some(Earcon::Error),
            ));
            if let Some(r) = self.state.recap.as_mut() {
                // The recap was said with it counted as acted.
                r.acted = r.acted.saturating_sub(1);
                r.failed += 1;
            }
        }
    }

    fn hold(
        &mut self,
        idx: usize,
        kind: HeldKind,
        action: &str,
        state: ItemBriefState,
        cfg: &BriefingConfig,
        now: u64,
    ) -> u64 {
        let until = now + cfg.undo_ms;
        self.state.items[idx].state = state;
        self.state.items[idx].action = Some(action.to_owned());
        self.held = Some(Held {
            idx,
            kind,
            action: action.to_owned(),
            until_ms: until,
            confirm_seq: self.last_seq() + 1,
        });
        self.state.undo_until_ms = Some(until);
        until
    }

    async fn undo(&mut self, cx: &Cx<'_>, _now: u64) -> Handled {
        let Some(h) = self.held.take() else {
            return Handled::new(
                None,
                AnswerOutcome::Ignored {
                    reason: "nothing_to_undo".into(),
                },
                vec![script::notice(
                    None,
                    "Nothing to undo.",
                    &["briefing.heard"],
                    None,
                )],
            );
        };
        self.state.undo_until_ms = None;
        // Whatever is current now goes back to the queue; the undone item is current again.
        if let Some(c) = self.current()
            && c != h.idx
        {
            self.state.items[c].state = ItemBriefState::Pending;
        }
        if let Some(b) = self.state.items.get_mut(h.idx) {
            b.state = ItemBriefState::Current;
            b.action = None;
        }
        self.state.cursor = u32::try_from(h.idx).unwrap_or(0);
        self.stay = None;
        if self.state.status == BriefingStatus::Done {
            self.state.status = BriefingStatus::Running;
            self.state.recap = None;
        }
        self.events.push(BriefingEventKind::Undone {
            action: h.action.clone(),
        });
        let item_id = self.state.items.get(h.idx).map(|b| b.item.clone());
        let mut say = vec![script::confirm(
            item_id.as_deref(),
            "Undone.",
            Earcon::Declined,
        )];
        say.push(self.item_draft(cx, h.idx).await);
        Handled::new(None, AnswerOutcome::Undone { action: h.action }, say)
    }

    async fn answer(
        &mut self,
        cx: &Cx<'_>,
        a: &BriefingAnswer,
        transcript: &str,
        now: u64,
    ) -> Handled {
        if self.state.status == BriefingStatus::Paused {
            return Handled::new(
                None,
                AnswerOutcome::Ignored {
                    reason: "paused".into(),
                },
                Vec::new(),
            );
        }
        if a.label.is_none() && transcript.is_empty() {
            return Handled::new(
                None,
                AnswerOutcome::Ignored {
                    reason: "empty".into(),
                },
                Vec::new(),
            );
        }
        if a.source == AnswerSource::Voice && script::is_echo(transcript, &self.last_said) {
            return Handled::new(
                None,
                AnswerOutcome::Ignored {
                    reason: "echo".into(),
                },
                Vec::new(),
            );
        }
        // Map first: "undo" must not commit what it reverts.
        let target = match &a.item {
            Some(id) => self.state.items.iter().position(|b| &b.item == id),
            None => match &self.awaiting {
                Awaiting::ReadBack { idx, .. } => Some(*idx),
                _ => self.current(),
            },
        };
        let item_labels = target
            .and_then(|t| self.item(t))
            .map(|si| script::item_labels(&si.item))
            .unwrap_or_default();
        let labels = labels_for(&item_labels);
        let context = target
            .and_then(|t| self.item(t))
            .map(|si| {
                si.item
                    .ask_line
                    .clone()
                    .unwrap_or_else(|| si.item.title.clone())
            })
            .unwrap_or_default();
        let mapped = match &a.label {
            Some(l) => labels
                .iter()
                .find(|x| norm(x) == norm(l))
                .map(|x| MappedAnswer {
                    label: x.clone(),
                    action: None,
                    confidence: 1.0,
                    note: None,
                    classifier: "button".into(),
                }),
            None => match cx
                .deps
                .classifier
                .classify(transcript, &labels, &context)
                .await
            {
                Ok(c) => c.label.map(|label| MappedAnswer {
                    label,
                    action: None,
                    confidence: c.confidence,
                    note: None,
                    classifier: cx.deps.classifier.name(),
                }),
                Err(e) => {
                    tracing::debug!("briefing: classifier: {e}");
                    None
                }
            },
        };
        let label = mapped.as_ref().map(|m| norm(&m.label));
        if label.as_deref() == Some(classify::UNDO) {
            let mut h = self.undo(cx, now).await;
            h.answer = mapped;
            return h;
        }
        self.commit(cx).await;
        let mut say = std::mem::take(&mut self.pending);
        let (notices, current_gone) = self.refresh(cx).await;
        say.extend(notices);
        if label.as_deref() == Some(classify::STOP) {
            self.pause(now);
            say.push(script::notice(
                None,
                "Paused. Say brief me to pick up.",
                &["briefing.status"],
                None,
            ));
            return Handled::new(mapped, AnswerOutcome::Paused, say);
        }
        if self.awaiting == Awaiting::Boundary {
            return match label.as_deref() {
                Some(classify::KEEP_GOING | classify::YES | classify::SKIP) => {
                    self.walked_on = true;
                    say.extend(self.advance(cx).await);
                    Handled::new(mapped, AnswerOutcome::Moved, say)
                }
                Some(classify::NO) => {
                    say.extend(self.finish());
                    Handled::new(mapped, AnswerOutcome::Moved, say)
                }
                _ => {
                    say.push(script::boundary(
                        self.state
                            .items
                            .iter()
                            .filter(|b| b.state == ItemBriefState::Pending)
                            .count(),
                    ));
                    Handled::new(
                        mapped,
                        AnswerOutcome::Ignored {
                            reason: "unclear".into(),
                        },
                        say,
                    )
                }
            };
        }
        let Some(t) = target else {
            say.extend(self.current_or_advance(cx).await);
            return Handled::new(
                mapped,
                AnswerOutcome::Ignored {
                    reason: "no_current_item".into(),
                },
                say,
            );
        };
        if current_gone || self.state.items[t].state == ItemBriefState::AnsweredElsewhere {
            say.extend(self.current_or_advance(cx).await);
            return Handled::new(
                mapped,
                AnswerOutcome::Ignored {
                    reason: "no_current_item".into(),
                },
                say,
            );
        }
        let Some(si) = self.item(t).cloned() else {
            return Handled::new(
                mapped,
                AnswerOutcome::Ignored {
                    reason: "no_current_item".into(),
                },
                say,
            );
        };
        if let Awaiting::ReadBack { idx, action, note } = self.awaiting.clone() {
            self.awaiting = Awaiting::Nothing;
            match label.as_deref() {
                Some(classify::YES) => {
                    let mut m = mapped;
                    if let Some(m) = m.as_mut() {
                        m.action = Some(action.clone());
                    }
                    let h = self.act(cx, idx, &si, &action, note, now, say).await;
                    return Handled { answer: m, ..h };
                }
                Some(classify::NO) => {
                    say.push(script::notice(
                        Some(&si.item.id),
                        "OK, not doing that.",
                        &["outcomes"],
                        None,
                    ));
                    say.push(self.item_draft(cx, idx).await);
                    return Handled::new(mapped, AnswerOutcome::Moved, say);
                }
                // Anything else is a fresh answer to the item.
                _ => {}
            }
        }
        let Some(mut m) = mapped else {
            return self.miss(cx, t, &si, None, say).await;
        };
        self.misses = 0;
        // "Answer plus a note": pick the item label, keep the transcript as the note.
        if norm(&m.label) == classify::NOTE {
            let only = cx
                .deps
                .classifier
                .classify(transcript, &item_labels, &context)
                .await;
            match only.ok().and_then(|c| c.label) {
                Some(l) => {
                    m.label = l;
                    m.note = Some(transcript.to_owned());
                }
                None => return self.miss(cx, t, &si, Some(m), say).await,
            }
        }
        let outcome = si
            .item
            .outcomes
            .iter()
            .find(|o| norm(&o.label) == norm(&m.label))
            .cloned();
        if let Some(o) = outcome {
            m.action = Some(o.action.clone());
            // A label inside a longer answer: the rest is a note for the asker.
            if m.note.is_none()
                && script::tokens(transcript).len() >= script::tokens(&o.label).len() + 3
            {
                m.note = Some(transcript.to_owned());
            }
            if let Some(reason) = never_action(&si, &o.action) {
                return self.needs_screen(cx, t, &si, reason, Some(m), say).await;
            }
            let positive = POSITIVE.contains(&o.action.as_str());
            let guarded = positive && is_irreversible(&si.item);
            if guarded || m.confidence < cx.cfg.readback_threshold {
                self.awaiting = Awaiting::ReadBack {
                    idx: t,
                    action: o.action.clone(),
                    note: m.note.clone(),
                };
                say.push(script::read_back(&si.item, &o.label));
                return Handled::new(Some(m), AnswerOutcome::ReadBack, say);
            }
            let note = m.note.clone();
            let h = self.act(cx, t, &si, &o.action, note, now, say).await;
            return Handled {
                answer: Some(m),
                ..h
            };
        }
        match norm(&m.label).as_str() {
            classify::MORE => {
                say.push(script::more(&si.item, cx.cfg.item_words));
                Handled::new(Some(m), AnswerOutcome::Moved, say)
            }
            classify::REPEAT => {
                say.push(self.item_draft(cx, t).await);
                Handled::new(Some(m), AnswerOutcome::Moved, say)
            }
            classify::SKIP | classify::KEEP_GOING => {
                self.state.items[t].state = ItemBriefState::Skipped;
                say.extend(self.after(cx, t).await);
                Handled::new(Some(m), AnswerOutcome::Moved, say)
            }
            classify::LATER => {
                self.state.items[t].state = ItemBriefState::Later;
                say.extend(self.after(cx, t).await);
                Handled::new(Some(m), AnswerOutcome::Moved, say)
            }
            l @ (classify::LATER_TODAY | classify::TOMORROW) => {
                let (until, action) = if l == classify::TOMORROW {
                    (cx.deps.clock.tomorrow_ms(now), "snooze:tomorrow")
                } else {
                    (now + 3 * 3_600_000, "snooze:today")
                };
                m.action = Some(action.into());
                let undo = self.hold(
                    t,
                    HeldKind::Snooze { until_ms: until },
                    action,
                    ItemBriefState::Later,
                    cx.cfg,
                    now,
                );
                let (w, e) = script::confirm_words(action);
                say.push(script::confirm(Some(&si.item.id), w, e));
                say.extend(self.after(cx, t).await);
                Handled::new(
                    Some(m),
                    AnswerOutcome::Acted {
                        action: action.into(),
                        undo_until_ms: undo,
                    },
                    say,
                )
            }
            classify::TALK => {
                let Some(session) = si
                    .item
                    .session
                    .clone()
                    .or_else(|| si.item.asker.as_ref().and_then(|a| a.session.clone()))
                else {
                    return self
                        .needs_screen(cx, t, &si, "no_session", Some(m), say)
                        .await;
                };
                let text = format!("[briefing reply] {}", strip_talk_prefix(transcript));
                m.note = Some(transcript.to_owned());
                self.hold(
                    t,
                    HeldKind::Forward {
                        session: session.clone(),
                        text,
                    },
                    "forward",
                    ItemBriefState::Forwarded,
                    cx.cfg,
                    now,
                );
                let (role, _) = script::who(&si.item);
                say.push(script::confirm(
                    Some(&si.item.id),
                    &format!("Sent to {role}."),
                    Earcon::Done,
                ));
                if script::tokens(transcript)
                    .windows(3)
                    .any(|w| w == ["stay", "with", "this"])
                {
                    self.stay = Some((t, session.clone(), now));
                } else {
                    say.extend(self.after(cx, t).await);
                }
                Handled::new(Some(m), AnswerOutcome::Forwarded { session }, say)
            }
            classify::DECIDE => {
                m.action = Some("leave".into());
                let undo = self.hold(
                    t,
                    HeldKind::Act {
                        action: "leave".into(),
                        note: None,
                    },
                    "leave",
                    ItemBriefState::Acted,
                    cx.cfg,
                    now,
                );
                let (w, e) = script::confirm_words("leave");
                say.push(script::confirm(Some(&si.item.id), w, e));
                say.extend(self.after(cx, t).await);
                Handled::new(
                    Some(m),
                    AnswerOutcome::Acted {
                        action: "leave".into(),
                        undo_until_ms: undo,
                    },
                    say,
                )
            }
            classify::BACK => {
                let prev = (0..t).rev().find(|&i| {
                    matches!(
                        self.state.items[i].state,
                        ItemBriefState::Skipped | ItemBriefState::Later
                    )
                });
                match prev {
                    Some(p) => {
                        self.state.items[t].state = ItemBriefState::Pending;
                        self.state.items[p].state = ItemBriefState::Current;
                        self.state.cursor = u32::try_from(p).unwrap_or(0);
                        say.push(self.item_draft(cx, p).await);
                    }
                    None => say.push(script::notice(
                        Some(&si.item.id),
                        "Nothing before this one.",
                        &["briefing.items"],
                        None,
                    )),
                }
                Handled::new(Some(m), AnswerOutcome::Moved, say)
            }
            classify::YES | classify::NO => {
                // A bare yes / no to an item with outcomes: read back the matching outcome.
                let pick = if norm(&m.label) == classify::YES {
                    si.item.outcomes.first()
                } else {
                    si.item.outcomes.get(1)
                };
                match pick {
                    Some(o) if never_action(&si, &o.action).is_none() => {
                        self.awaiting = Awaiting::ReadBack {
                            idx: t,
                            action: o.action.clone(),
                            note: None,
                        };
                        say.push(script::read_back(&si.item, &o.label));
                        Handled::new(Some(m), AnswerOutcome::ReadBack, say)
                    }
                    _ => self.miss(cx, t, &si, Some(m), say).await,
                }
            }
            _ => self.miss(cx, t, &si, Some(m), say).await,
        }
    }

    /// Act on an item outcome: held for the undo window, confirmed at once.
    #[allow(clippy::too_many_arguments)]
    async fn act(
        &mut self,
        cx: &Cx<'_>,
        t: usize,
        si: &SourceItem,
        action: &str,
        note: Option<String>,
        now: u64,
        mut say: Vec<Draft>,
    ) -> Handled {
        let undo = self.hold(
            t,
            HeldKind::Act {
                action: action.to_owned(),
                note,
            },
            action,
            ItemBriefState::Acted,
            cx.cfg,
            now,
        );
        let (w, e) = script::confirm_words(action);
        say.push(script::confirm(Some(&si.item.id), w, e));
        say.extend(self.after(cx, t).await);
        Handled::new(
            None,
            AnswerOutcome::Acted {
                action: action.to_owned(),
                undo_until_ms: undo,
            },
            say,
        )
    }

    /// After an answer to item `t`: move on when it was the current one.
    async fn after(&mut self, cx: &Cx<'_>, t: usize) -> Vec<Draft> {
        if t == self.cursor() {
            // `advance` skips a still-current item; `t` already has its new state.
            self.advance(cx).await
        } else {
            Vec::new()
        }
    }

    async fn needs_screen(
        &mut self,
        cx: &Cx<'_>,
        t: usize,
        si: &SourceItem,
        reason: &str,
        m: Option<MappedAnswer>,
        mut say: Vec<Draft>,
    ) -> Handled {
        self.state.items[t].state = ItemBriefState::NeedsScreen;
        say.push(script::notice(
            Some(&si.item.id),
            "That one needs your screen — I'll leave it there.",
            &["kind"],
            None,
        ));
        say.extend(self.after(cx, t).await);
        Handled::new(
            m,
            AnswerOutcome::NeedsScreen {
                reason: reason.into(),
            },
            say,
        )
    }

    async fn miss(
        &mut self,
        cx: &Cx<'_>,
        t: usize,
        si: &SourceItem,
        m: Option<MappedAnswer>,
        mut say: Vec<Draft>,
    ) -> Handled {
        self.misses += 1;
        if self.misses >= 2 {
            self.misses = 0;
            return self.needs_screen(cx, t, si, "two_misses", m, say).await;
        }
        let labels = script::item_labels(&si.item);
        let q = if labels.is_empty() {
            "Sorry — skip, later, or talk to the agent?".to_owned()
        } else {
            let mut l = labels.clone();
            l.push("skip".into());
            format!("Sorry — {}?", or_join(&l))
        };
        let mut d = script::notice(Some(&si.item.id), &q, &["outcomes"], None);
        d.expects_answer = true;
        d.labels = labels;
        say.push(d);
        Handled::new(
            m,
            AnswerOutcome::Ignored {
                reason: "unclear".into(),
            },
            say,
        )
    }

    /// Give drafts their seqs, log rows and events; remember what was said for the echo guard.
    async fn emit_all(
        &mut self,
        cx: &Cx<'_>,
        drafts: Vec<Draft>,
        now: u64,
    ) -> Vec<BriefingUtterance> {
        let mut out = Vec::new();
        let mut rows = Vec::new();
        let mut said = Vec::new();
        let meta = self.pending_meta.take();
        for d in drafts {
            let seq = u32::try_from(self.state.said.len()).unwrap_or(u32::MAX);
            let (model, validator) = match (&meta, d.kind) {
                (Some((m, v)), UtteranceKind::Item) => (Some(m.clone()), v.clone()),
                _ => (None, "template".to_owned()),
            };
            let polished = validator == "accepted";
            for l in &d.lines {
                rows.push(BriefingLogRow {
                    seq,
                    item: l.item.clone(),
                    text: l.text.clone(),
                    refs: l.refs.clone(),
                    model: model.clone(),
                    validator: validator.clone(),
                    at_ms: now,
                });
            }
            let u = BriefingUtterance {
                seq,
                kind: d.kind,
                item: d.item.clone(),
                sentences: d.lines.iter().map(Line::sentence).collect(),
                earcon: d.earcon,
                expects_answer: d.expects_answer,
                labels: d.labels.clone(),
                words: d.words(),
                polished,
            };
            said.push(d.text());
            self.state.said.push(u.clone());
            self.events.push(BriefingEventKind::Said {
                utterance: u.clone(),
            });
            out.push(u);
        }
        if !said.is_empty() {
            self.last_said = said.join(" ");
        }
        self.state.status = match (self.state.status, &self.awaiting) {
            (BriefingStatus::Done | BriefingStatus::Paused, _) => self.state.status,
            (_, Awaiting::ReadBack { .. }) => BriefingStatus::AwaitingReadBack,
            _ => BriefingStatus::Running,
        };
        if self.state.status == BriefingStatus::Done && self.ended_ms.is_none() {
            self.ended_ms = Some(now);
        }
        if !rows.is_empty() {
            cx.deps.store.append(&self.state.id, &rows).await.ok();
            self.log.extend(rows);
        }
        out
    }
}

fn or_join(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

/// "talk to it: use the release profile" → "use the release profile".
fn strip_talk_prefix(t: &str) -> &str {
    let lower = t.to_lowercase();
    for p in [
        "talk to the agent",
        "talk to it",
        "tell the agent",
        "tell it",
    ] {
        if lower.starts_with(p) {
            return t[p.len()..]
                .trim_start_matches([':', ',', ' ', '-', '—'])
                .trim();
        }
    }
    t
}

/// Why `si` can never be answered by voice at all (§5.3).
fn screen_reason(si: &SourceItem) -> Option<String> {
    script::never_by_voice(&si.item)
        .map(str::to_owned)
        .or_else(|| si.screen_only.clone())
}

/// Why this outcome of `si` needs the screen: the item itself, "always allow", or an action
/// the briefing has no voice path for.
fn never_action(si: &SourceItem, action: &str) -> Option<&'static str> {
    if screen_reason(si).is_some() {
        return Some("screen_only");
    }
    if action.contains("always") {
        return Some("always_allow");
    }
    let ok = VOICE_ACTIONS.contains(&action) || action.starts_with("option:");
    (!ok).then_some("no_voice_path")
}
