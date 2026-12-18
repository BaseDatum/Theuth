//! Lane 5 (design 248 §9 P3/P4): a scripted three-item briefing end to end, with a fake TTS
//! (records what it says) and a fake STT (returns scripted transcripts), over a fake attention
//! world whose items really change state when the briefing acts.
//!
//! The queue: an approval (mutating, reversible), an ask, an approval from a session that can
//! take a turn, and a secret. Answers: "allow", "skip", "talk to it: use the release profile",
//! then undo. Every run prints a readable transcript; with `BRIEFME_PROOF_OUT=<file.md>` the
//! literal-order run writes it there (the proof transcript) and the undo-the-approval run writes
//! `<file>.undo-approval.md`.

use briefing::engine::{Deps, Engine};
use briefing::ports::{ActionSink, AttentionSource, Clock, MemoryStore, Polisher, SourceItem};
use briefing::*;
use roster::attention::{AttentionItem, AttentionKind};
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const S1: &str = "00000000-0000-0000-0000-0000000000b1";
const S2: &str = "00000000-0000-0000-0000-0000000000b2";
const S3: &str = "00000000-0000-0000-0000-0000000000b3";
const T0: u64 = 1_800_000_000_000;
/// The fake TTS takes this long per utterance, the owner this long to answer.
const PLAY_MS: u64 = 1_000;
const THINK_MS: u64 = 1_000;

// ---------- the attention world ----------

/// One item of the fake attention view and what happened to it.
#[derive(Clone, Debug)]
struct WorldItem {
    item: AttentionItem,
    /// `Some(action)` once an action path resolved it (it leaves the view).
    resolved: Option<String>,
    /// Hidden until this ms.
    snoozed_until: Option<u64>,
}

/// The engine side the briefing acts on: the attention view, the approval / ask paths and the
/// sessions that can take an owner turn.
struct World {
    items: Mutex<Vec<WorldItem>>,
    /// Sessions that can take a turn, and the owner turns they got.
    turns: Mutex<BTreeMap<String, Vec<String>>>,
    /// Every action-path call, in order.
    calls: Mutex<Vec<String>>,
    clock: Arc<FakeClock>,
}

impl World {
    fn new(items: Vec<AttentionItem>, sessions: &[&str], clock: Arc<FakeClock>) -> Self {
        Self {
            items: Mutex::new(
                items
                    .into_iter()
                    .map(|item| WorldItem {
                        item,
                        resolved: None,
                        snoozed_until: None,
                    })
                    .collect(),
            ),
            turns: Mutex::new(
                sessions
                    .iter()
                    .map(|s| ((*s).to_owned(), Vec::new()))
                    .collect(),
            ),
            calls: Mutex::new(Vec::new()),
            clock,
        }
    }

    /// `(id, state)` of every item, for the before/after table.
    fn states(&self) -> Vec<(String, String)> {
        let now = self.clock.now_ms();
        self.items
            .lock()
            .unwrap()
            .iter()
            .map(|w| {
                let s = match (&w.resolved, w.snoozed_until) {
                    (Some(a), _) => format!("resolved ({a})"),
                    (None, Some(u)) if u > now => "snoozed".to_owned(),
                    _ => "pending".to_owned(),
                };
                (w.item.id.clone(), s)
            })
            .collect()
    }

    fn state_of(&self, id: &str) -> String {
        self.states()
            .into_iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s)
            .unwrap()
    }

    fn turns_of(&self, session: &str) -> Vec<String> {
        self.turns
            .lock()
            .unwrap()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl AttentionSource for World {
    async fn list(&self) -> Result<Vec<SourceItem>, String> {
        let now = self.clock.now_ms();
        Ok(self
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|w| w.resolved.is_none() && w.snoozed_until.is_none_or(|u| u <= now))
            .map(|w| SourceItem::new(w.item.clone()))
            .collect())
    }
}

#[async_trait::async_trait]
impl ActionSink for World {
    async fn act(
        &self,
        item: &AttentionItem,
        action: &str,
        note: Option<&str>,
    ) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!(
            "act {} {action}{}",
            item.id,
            note.map(|n| format!(" note={n:?}")).unwrap_or_default()
        ));
        if item.kind == AttentionKind::Secret {
            return Err("a secret has no voice path".into());
        }
        let mut items = self.items.lock().unwrap();
        let w = items
            .iter_mut()
            .find(|w| w.item.id == item.id)
            .ok_or("gone")?;
        if w.resolved.is_some() {
            return Err("already resolved".into());
        }
        if !w.item.outcomes.iter().any(|o| o.action == action) {
            return Err(format!("{} has no outcome {action}", item.id));
        }
        w.resolved = Some(action.to_owned());
        Ok(())
    }

    async fn snooze(&self, item: &str, until_ms: u64) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("snooze {item} {until_ms}"));
        let mut items = self.items.lock().unwrap();
        let w = items.iter_mut().find(|w| w.item.id == item).ok_or("gone")?;
        w.snoozed_until = Some(until_ms);
        Ok(())
    }

    async fn forward(&self, session: &str, text: &str) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("forward {session} {text:?}"));
        let mut turns = self.turns.lock().unwrap();
        let t = turns
            .get_mut(session)
            .ok_or_else(|| format!("session {session} cannot take a turn"))?;
        t.push(text.to_owned());
        Ok(())
    }
}

struct FakeClock(AtomicU64);

impl FakeClock {
    fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Polish model stand-in: returns the template unchanged (the validator accepts it), except for
/// the ask, where it invents a name (the validator rejects it and the template is spoken).
struct FakePolisher;

#[async_trait::async_trait]
impl Polisher for FakePolisher {
    fn model(&self) -> String {
        "fake-polish".into()
    }

    async fn polish(
        &self,
        _session: Option<&str>,
        fields: &str,
        template: &str,
    ) -> Result<String, String> {
        if fields.starts_with("ask:2") {
            Ok(format!("Ask Marvin first. {template}"))
        } else {
            Ok(template.to_owned())
        }
    }
}

// ---------- fake TTS / STT ----------

/// Records every utterance it "plays"; each takes [`PLAY_MS`], after which the surface reports
/// `heard(seq)` like Talk's responder does.
#[derive(Default)]
struct FakeTts {
    played: Vec<BriefingUtterance>,
}

impl FakeTts {
    fn play(
        &mut self,
        engine: &mut Engine,
        clock: &FakeClock,
        id: &BriefingId,
        say: &[BriefingUtterance],
    ) {
        for u in say {
            clock.advance(PLAY_MS);
            self.played.push(u.clone());
            engine.heard(id, u.seq).unwrap();
        }
    }
}

/// Returns the scripted transcripts in order.
struct FakeStt {
    script: VecDeque<&'static str>,
}

impl FakeStt {
    fn new(lines: &[&'static str]) -> Self {
        Self {
            script: lines.iter().copied().collect(),
        }
    }

    fn listen(&mut self) -> &'static str {
        self.script.pop_front().expect("the STT script ran out")
    }
}

// ---------- fixture ----------

fn item(v: serde_json::Value) -> AttentionItem {
    serde_json::from_value(v).expect("fixture item")
}

/// 1. A mutating, reversible approval.
fn format_code() -> AttentionItem {
    item(json!({
        "id": "approval:1", "kind": "approval", "title": "shell: cargo fmt", "at_ms": T0,
        "session": S1, "tool": "shell", "risk": "mutating", "lane": "stopped",
        "effort": {"id": "item:vault", "name": "Vault redesign", "kind": "item", "hue": 1},
        "asker": {"session": S1, "role": "Build fixer", "mission": "Get the build green"},
        "ask_line": "Wants to format the code before the next build",
        "outcomes": [
            {"action": "allow", "label": "Allow", "consequence": "formats and continues."},
            {"action": "deny", "label": "Deny", "consequence": "Build fixer stops and reports back."}
        ]
    }))
}

/// 2. An ask.
fn which_db() -> AttentionItem {
    item(json!({
        "id": "ask:2", "kind": "ask", "title": "Which database?", "at_ms": T0 + 1,
        "session": S2, "lane": "stopped",
        "effort": {"id": "item:vault", "name": "Vault redesign", "kind": "item", "hue": 1},
        "asker": {"session": S2, "role": "Migration writer"},
        "ask_line": "Should the store use Postgres or SQLite?",
        "outcomes": [
            {"action": "option:0", "label": "Postgres", "consequence": "writes the Postgres migration."},
            {"action": "option:1", "label": "SQLite", "consequence": "keeps the local file."}
        ]
    }))
}

/// 3. An approval from a session that can take a turn.
fn bench_build() -> AttentionItem {
    item(json!({
        "id": "approval:3", "kind": "approval", "title": "shell: cargo bench --no-run", "at_ms": T0 + 2,
        "session": S3, "tool": "shell", "risk": "mutating", "lane": "stopped",
        "effort": {"id": "item:perf", "name": "Speed pass", "kind": "item", "hue": 3},
        "asker": {"session": S3, "role": "Bench runner"},
        "ask_line": "Wants to compile the benchmark binaries",
        "outcomes": [
            {"action": "allow", "label": "Allow", "consequence": "compiles and runs the suite."},
            {"action": "deny", "label": "Deny", "consequence": "Bench runner waits for you."}
        ]
    }))
}

/// 4. A secret: never by voice.
fn bot_token() -> AttentionItem {
    item(json!({
        "id": "secret:4", "kind": "secret", "title": "Telegram bot token", "at_ms": T0 + 3,
        "lane": "stopped",
        "effort": {"id": "root:x", "name": "Channel setup", "kind": "root", "hue": 2},
        "asker": {"role": "Channel bot"},
        "ask_line": "Needs the Telegram bot token",
        "outcomes": [
            {"action": "enter", "label": "Enter secret", "consequence": "stores it."},
            {"action": "decline", "label": "Decline", "consequence": "continues without."}
        ]
    }))
}

struct Fx {
    engine: Engine,
    world: Arc<World>,
    clock: Arc<FakeClock>,
    tts: FakeTts,
    stt: FakeStt,
    id: BriefingId,
    before: Vec<(String, String)>,
    /// Markdown transcript.
    md: String,
}

impl Fx {
    async fn start(title: &str, answers: &[&'static str]) -> Self {
        let clock = Arc::new(FakeClock(AtomicU64::new(T0)));
        let world = Arc::new(World::new(
            vec![format_code(), which_db(), bench_build(), bot_token()],
            &[S1, S2, S3],
            clock.clone(),
        ));
        let deps = Deps {
            source: world.clone(),
            sink: world.clone(),
            clock: clock.clone(),
            classifier: Arc::new(classify::KeywordClassifier),
            polisher: Some(Arc::new(FakePolisher)),
            store: Arc::new(MemoryStore::default()),
        };
        let cfg = BriefingConfig {
            polish: true,
            ..BriefingConfig::default()
        };
        let mut engine = Engine::new(cfg, deps);
        let before = world.states();
        let step = engine
            .start(BriefingStart {
                surface: BriefingSurface::Test,
                resume: true,
                skip_overview: None,
                aec: Some(true),
                talk: None,
            })
            .await
            .unwrap();
        let id = step.state.id.clone();
        let mut fx = Self {
            engine,
            world,
            clock,
            tts: FakeTts::default(),
            stt: FakeStt::new(answers),
            id,
            before,
            md: String::new(),
        };
        writeln!(fx.md, "# {title}\n").unwrap();
        writeln!(
            fx.md,
            "Briefing `{}` on surface `test`; keyword classifier; polish on (fake model).\n",
            fx.id
        )
        .unwrap();
        fx.md.push_str("## Attention before\n\n");
        fx.md.push_str(&table(&fx.before));
        fx.md.push_str("\n## Script\n\n");
        if !step.list.is_empty() {
            fx.md.push_str("Numbered list (channel surfaces):\n\n");
            for e in &step.list {
                writeln!(
                    fx.md,
                    "{}. `{}` {} [{}]",
                    e.n,
                    e.item,
                    e.line,
                    e.labels.join(" / ")
                )
                .unwrap();
            }
            fx.md.push('\n');
        }
        fx.play(&step);
        fx
    }

    fn play(&mut self, step: &BriefingStep) {
        self.tts
            .play(&mut self.engine, &self.clock, &self.id, &step.say);
        for u in &step.say {
            self.md.push_str(&utterance_md(u));
        }
    }

    /// The owner speaks: the actor's timer runs first (commits expired held actions), then the
    /// scripted transcript goes in as a voice answer.
    async fn answer(&mut self) -> BriefingStep {
        let last = self.tts.played.last().cloned().unwrap();
        assert!(
            last.expects_answer,
            "the surface only listens after a question: {last:?}"
        );
        self.clock.advance(THINK_MS);
        self.engine.tick().await;
        let transcript = self.stt.listen();
        let step = self
            .engine
            .answer(BriefingAnswer {
                briefing: self.id.clone(),
                transcript: transcript.into(),
                source: AnswerSource::Voice,
                item: None,
                label: None,
            })
            .await
            .unwrap();
        self.heard_md(&step);
        self.play(&step);
        step
    }

    /// The Undo chip / `briefing_undo`.
    async fn undo_button(&mut self) -> BriefingStep {
        self.clock.advance(THINK_MS);
        self.engine.tick().await;
        let step = self.engine.undo(&self.id).await.unwrap();
        self.md.push_str("\n> **Undo** (button / `briefing_undo`)");
        self.heard_md(&step);
        self.play(&step);
        step
    }

    fn heard_md(&mut self, step: &BriefingStep) {
        let h = step.state.heard.last().unwrap();
        let (label, conf, classifier) = h.answer.as_ref().map_or(
            ("—".to_owned(), "—".to_owned(), "—".to_owned()),
            |m| {
                (
                    format!(
                        "{}{}",
                        m.label,
                        m.action
                            .as_ref()
                            .map(|a| format!(" → {a}"))
                            .unwrap_or_default()
                    ),
                    format!("{:.2}", m.confidence),
                    m.classifier.clone(),
                )
            },
        );
        writeln!(
            self.md,
            "\n> **Heard** “{}” · label **{label}** · confidence {conf} · {classifier} · outcome `{}`\n",
            h.transcript,
            serde_json::to_string(&h.outcome).unwrap()
        )
        .unwrap();
    }

    /// Past every undo window: the held action commits.
    async fn settle(&mut self) {
        self.clock.advance(self.engine.config().undo_ms + 1);
        self.engine.tick().await;
    }

    async fn finish(mut self, out_suffix: &str) -> (Self, BriefingState) {
        let state = self.engine.state(Some(&self.id)).unwrap();
        let log = self.engine.log(&self.id).await.unwrap();
        self.md.push_str(
            "\n## Briefing items\n\n| item | lane | state | action |\n|---|---|---|---|\n",
        );
        for b in &state.items {
            writeln!(
                self.md,
                "| `{}` | {:?} | {:?} | {} |",
                b.item,
                b.lane,
                b.state,
                b.action.as_deref().unwrap_or("")
            )
            .unwrap();
        }
        if let Some(r) = &state.recap {
            writeln!(self.md, "\nRecap: “{}”\n", r.text).unwrap();
        }
        self.md.push_str("\n## Attention after\n\n");
        self.md.push_str(&table(&self.world.states()));
        self.md.push_str("\n## Owner turns sent\n\n");
        for s in [S1, S2, S3] {
            for t in self.world.turns_of(s) {
                writeln!(self.md, "- `{s}`: {t}").unwrap();
            }
        }
        self.md.push_str("\n## Action-path calls\n\n");
        for c in self.world.calls() {
            writeln!(self.md, "- {c}").unwrap();
        }
        self.md.push_str("\n## Log (validator verdicts)\n\n| seq | item | validator | model | refs | text |\n|---|---|---|---|---|---|\n");
        for r in &log {
            writeln!(
                self.md,
                "| {} | {} | {} | {} | {} | {} |",
                r.seq,
                r.item.as_deref().unwrap_or(""),
                r.validator,
                r.model.as_deref().unwrap_or(""),
                r.refs.join(", "),
                r.text.replace('|', "\\|")
            )
            .unwrap();
        }
        println!("{}", self.md);
        if let Ok(path) = std::env::var("BRIEFME_PROOF_OUT") {
            std::fs::write(format!("{path}{out_suffix}"), &self.md).unwrap();
        }
        (self, state)
    }
}

fn table(rows: &[(String, String)]) -> String {
    let mut s = "| item | state |\n|---|---|\n".to_owned();
    for (i, st) in rows {
        writeln!(s, "| `{i}` | {st} |").unwrap();
    }
    s
}

fn utterance_md(u: &BriefingUtterance) -> String {
    let mut s = format!(
        "**{}. {:?}**{}{} ({} words{}{})\n\n",
        u.seq,
        u.kind,
        u.item
            .as_ref()
            .map(|i| format!(" `{i}`"))
            .unwrap_or_default(),
        u.earcon
            .map(|e| format!(" earcon {e:?}"))
            .unwrap_or_default(),
        u.words,
        if u.polished { ", polished" } else { "" },
        if u.labels.is_empty() {
            String::new()
        } else {
            format!("; chips: {}", u.labels.join(" / "))
        },
    );
    for sn in &u.sentences {
        writeln!(s, "- “{}” — refs: {}", sn.text, sn.refs.join(", ")).unwrap();
    }
    s.push('\n');
    s
}

fn text(u: &BriefingUtterance) -> String {
    u.sentences
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn brief_state(s: &BriefingState, id: &str) -> ItemBriefState {
    s.items.iter().find(|b| b.item == id).unwrap().state
}

fn current(s: &BriefingStep) -> Option<String> {
    s.state
        .items
        .iter()
        .find(|b| b.state == ItemBriefState::Current)
        .map(|b| b.item.clone())
}

/// Budgets, refs, log ↔ script, validator verdicts: the same for every run.
async fn assert_script_invariants(fx: &Fx, state: &BriefingState) {
    let cfg = fx.engine.config();
    let log = fx.engine.log(&fx.id).await.unwrap();
    assert_eq!(
        fx.tts.played, state.said,
        "TTS played exactly what the state says was said"
    );
    for u in &state.said {
        let budget = if u.kind == UtteranceKind::Overview {
            cfg.overview_words
        } else {
            cfg.item_words
        };
        assert!(
            u.words <= budget,
            "{:?} {} words > {budget}: {}",
            u.kind,
            u.words,
            text(u)
        );
        assert_eq!(
            u.words,
            script::words(&text(u)),
            "word count of {:?}",
            u.kind
        );
        if u.kind == UtteranceKind::Confirm {
            // "Allowed." / "Undone." (≤ 3 words) or "Sent to <role>.", always with a tone.
            assert!(
                u.words <= 3 || text(u).starts_with("Sent to "),
                "{}",
                text(u)
            );
            assert!(u.earcon.is_some(), "confirm carries an earcon");
        }
        for s in &u.sentences {
            assert!(!s.refs.is_empty(), "sentence without refs: {}", s.text);
            if let Some(item) = &u.item {
                // Item sentences cite fields of their own item.
                assert!(
                    s.refs.iter().all(|r| r.starts_with(&format!("{item}."))),
                    "{item}: refs {:?} for {}",
                    s.refs,
                    s.text
                );
            }
            assert!(
                !s.text.contains("Marvin"),
                "an invented name was spoken: {}",
                s.text
            );
        }
        // Never a word of the secret item beyond the overview's "needs your screen".
        assert!(
            u.kind == UtteranceKind::Overview || u.item.as_deref() != Some("secret:4"),
            "the secret was briefed: {}",
            text(u)
        );
    }
    // The log is the script, sentence for sentence.
    let spoken: Vec<(u32, String, Vec<String>)> = state
        .said
        .iter()
        .flat_map(|u| {
            u.sentences
                .iter()
                .map(move |s| (u.seq, s.text.clone(), s.refs.clone()))
        })
        .collect();
    let logged: Vec<(u32, String, Vec<String>)> = log
        .iter()
        .map(|r| (r.seq, r.text.clone(), r.refs.clone()))
        .collect();
    assert_eq!(spoken, logged);
    // Validator verdicts: approvals' polish accepted, the ask's rejected (invented name) and the
    // template spoken; everything else is template.
    for u in &state.said {
        let rows: Vec<_> = log.iter().filter(|r| r.seq == u.seq).collect();
        let want = match (u.kind, u.item.as_deref()) {
            (UtteranceKind::Item, Some("ask:2")) => "rejected:invented:Marvin",
            (UtteranceKind::Item, _) => "accepted",
            _ => "template",
        };
        for r in rows {
            assert_eq!(r.validator, want, "seq {} {:?} {:?}", u.seq, u.kind, u.item);
            assert_eq!(
                r.model.is_some(),
                u.kind == UtteranceKind::Item,
                "model recorded for item rows only"
            );
        }
        assert_eq!(u.polished, want == "accepted");
    }
}

/// The literal order of the lane brief: overview → item 1 "allow" → item 2 "skip" → item 3
/// "talk to it: use the release profile" → undo (reverts the held talk-to-it inside its window)
/// → the owner says it again → recap; then the windows pass and everything held commits.
#[tokio::test]
async fn scripted_three_item_briefing_in_the_brief_order() {
    let mut fx = Fx::start(
        "Brief me — scripted 3-item briefing (allow, skip, talk to it, undo)",
        &[
            "allow",
            "skip",
            "talk to it: use the release profile",
            "talk to it: use the release profile",
        ],
    )
    .await;

    // Overview: counts, one line per stopped voice item, the secret only as "needs your screen".
    let ov = &fx.tts.played[0];
    assert_eq!(ov.kind, UtteranceKind::Overview);
    let ovt = text(ov);
    assert!(
        ovt.starts_with("Three things have agents stopped on you."),
        "{ovt}"
    );
    assert!(
        ovt.contains("One secret, for Channel setup, needs your screen."),
        "{ovt}"
    );
    assert!(!ovt.contains("token"), "{ovt}");
    let first = &fx.tts.played[1];
    assert_eq!(
        (first.kind, first.item.as_deref()),
        (UtteranceKind::Item, Some("approval:1"))
    );
    assert!(
        text(first).starts_with("Build fixer, on Vault redesign."),
        "{}",
        text(first)
    );
    assert!(text(first).ends_with("Allow or Deny?"), "{}", text(first));

    // Item 1: "allow" — mutating and reversible, so no read-back: held for the undo window.
    let s = fx.answer().await;
    let h = s.state.heard.last().unwrap();
    assert_eq!(h.answer.as_ref().unwrap().label, "Allow");
    assert_eq!(h.answer.as_ref().unwrap().action.as_deref(), Some("allow"));
    assert!((h.answer.as_ref().unwrap().confidence - 1.0).abs() < f32::EPSILON);
    assert!(matches!(h.outcome, AnswerOutcome::Acted { ref action, .. } if action == "allow"));
    assert_eq!(text(&s.say[0]), "Allowed.");
    assert_eq!(s.say[0].earcon, Some(Earcon::Done));
    assert_eq!(current(&s).as_deref(), Some("ask:2"));
    assert_eq!(
        fx.world.state_of("approval:1"),
        "pending",
        "held, not yet run"
    );
    assert!(fx.world.calls().is_empty());

    // Item 2: "skip" — the next answer commits the held allow; the ask stays in the Inbox.
    let s = fx.answer().await;
    assert_eq!(s.state.heard.last().unwrap().outcome, AnswerOutcome::Moved);
    assert_eq!(
        s.state.heard.last().unwrap().answer.as_ref().unwrap().label,
        "skip"
    );
    assert_eq!(fx.world.state_of("approval:1"), "resolved (allow)");
    assert_eq!(brief_state(&s.state, "ask:2"), ItemBriefState::Skipped);
    assert_eq!(current(&s).as_deref(), Some("approval:3"));

    // Item 3: "talk to it: …" — one owner turn for Bench runner's session, held for undo.
    let s = fx.answer().await;
    let h = s.state.heard.last().unwrap();
    assert_eq!(h.answer.as_ref().unwrap().label, "talk to the agent");
    assert_eq!(h.outcome, AnswerOutcome::Forwarded { session: S3.into() });
    assert_eq!(text(&s.say[0]), "Sent to Bench runner.");
    assert_eq!(
        brief_state(&s.state, "approval:3"),
        ItemBriefState::Forwarded
    );
    // The secret is never walked: the briefing ends with the recap.
    assert_eq!(s.state.status, BriefingStatus::Done);
    assert_eq!(s.say.last().unwrap().kind, UtteranceKind::Recap);
    assert!(
        fx.world.turns_of(S3).is_empty(),
        "held inside the undo window"
    );
    let until = s.state.undo_until_ms.unwrap();
    assert!(
        fx.clock.now_ms() + THINK_MS < until,
        "the undo lands inside the window"
    );

    // Undo: the forward never reaches the session; item 3 is current again and re-briefed.
    let s = fx.undo_button().await;
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Undone {
            action: "forward".into()
        }
    );
    assert_eq!(text(&s.say[0]), "Undone.");
    assert_eq!(s.say[1].item.as_deref(), Some("approval:3"));
    assert_eq!(s.state.status, BriefingStatus::Running);
    assert!(
        s.state.recap.is_none(),
        "the recap is withdrawn until the walk ends again"
    );
    assert_eq!(current(&s).as_deref(), Some("approval:3"));
    fx.clock.advance(60_000);
    fx.engine.tick().await;
    assert!(
        fx.world.turns_of(S3).is_empty(),
        "an undone forward is never sent"
    );

    // The owner says it again; the walk ends with the recap.
    let s = fx.answer().await;
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Forwarded { session: S3.into() }
    );
    assert_eq!(s.state.status, BriefingStatus::Done);
    let recap = s.state.recap.clone().unwrap();
    assert_eq!(
        (
            recap.acted,
            recap.forwarded,
            recap.later,
            recap.skipped,
            recap.needs_screen,
            recap.answered_elsewhere,
            recap.failed
        ),
        (1, 1, 0, 1, 1, 0, 0)
    );
    assert_eq!(
        recap.text,
        "One done, one sent to its agent and one skipped. One needs your screen."
    );
    assert_eq!(text(s.say.last().unwrap()), recap.text);
    fx.settle().await;

    let (fx, state) = fx.finish("").await;
    // Resulting attention state.
    assert_eq!(fx.world.state_of("approval:1"), "resolved (allow)");
    assert_eq!(
        fx.world.state_of("ask:2"),
        "pending",
        "skipped stays in the Inbox"
    );
    assert_eq!(
        fx.world.state_of("approval:3"),
        "pending",
        "talk to it does not resolve the approval"
    );
    assert_eq!(fx.world.state_of("secret:4"), "pending");
    assert_eq!(
        fx.world.turns_of(S3),
        vec!["[briefing reply] use the release profile".to_owned()]
    );
    assert!(fx.world.turns_of(S1).is_empty() && fx.world.turns_of(S2).is_empty());
    assert_eq!(
        fx.world.calls(),
        vec![
            "act approval:1 allow".to_owned(),
            format!("forward {S3} \"[briefing reply] use the release profile\""),
        ]
    );
    // Briefing item states.
    assert_eq!(brief_state(&state, "approval:1"), ItemBriefState::Acted);
    assert_eq!(brief_state(&state, "ask:2"), ItemBriefState::Skipped);
    assert_eq!(brief_state(&state, "approval:3"), ItemBriefState::Forwarded);
    assert_eq!(brief_state(&state, "secret:4"), ItemBriefState::NeedsScreen);
    assert_eq!(state.undo_until_ms, None, "nothing left held");
    let outcomes: Vec<&str> = state
        .heard
        .iter()
        .map(|h| match h.outcome {
            AnswerOutcome::Acted { .. } => "acted",
            AnswerOutcome::Moved => "moved",
            AnswerOutcome::Forwarded { .. } => "forwarded",
            AnswerOutcome::Undone { .. } => "undone",
            _ => "other",
        })
        .collect();
    assert_eq!(
        outcomes,
        ["acted", "moved", "forwarded", "undone", "forwarded"]
    );
    assert_script_invariants(&fx, &state).await;
}

/// Undo on the reversible approval itself, said inside the window: the allow never reaches the
/// approval path, the approval stays pending, and item 1 is briefed again.
#[tokio::test]
async fn said_undo_inside_the_window_leaves_the_approval_unresolved() {
    let mut fx = Fx::start(
        "Brief me — \"undo\" on the approval inside its window",
        &["allow", "undo", "skip", "stop"],
    )
    .await;

    let s = fx.answer().await;
    let AnswerOutcome::Acted { undo_until_ms, .. } = s.state.heard.last().unwrap().outcome else {
        panic!("{:?}", s.state.heard.last());
    };
    // The answer opens the window; every utterance heard after the confirmation extends it, so
    // it ends `undo_ms` after the surface finished playing.
    assert_eq!(undo_until_ms, T0 + 2 * PLAY_MS + THINK_MS + 5_000);
    assert_eq!(
        fx.engine.state(Some(&fx.id)).unwrap().undo_until_ms,
        Some(fx.clock.now_ms() + fx.engine.config().undo_ms)
    );

    let s = fx.answer().await;
    let h = s.state.heard.last().unwrap();
    assert_eq!(h.answer.as_ref().unwrap().label, "undo");
    assert_eq!(
        h.outcome,
        AnswerOutcome::Undone {
            action: "allow".into()
        }
    );
    assert_eq!(
        current(&s).as_deref(),
        Some("approval:1"),
        "the undone item is current again"
    );
    assert_eq!(
        brief_state(&s.state, "ask:2"),
        ItemBriefState::Pending,
        "the item after it goes back to the queue"
    );
    assert_eq!(s.say[0].earcon, Some(Earcon::Declined));
    assert_eq!(
        s.say[1].item.as_deref(),
        Some("approval:1"),
        "item 1 is briefed again"
    );

    // Long past the window: still nothing ran.
    fx.clock.advance(60_000);
    fx.engine.tick().await;
    assert_eq!(fx.world.state_of("approval:1"), "pending");
    assert!(fx.world.calls().is_empty(), "{:?}", fx.world.calls());

    // Skip it this time, then stop: paused, nothing resolved.
    let s = fx.answer().await;
    assert_eq!(brief_state(&s.state, "approval:1"), ItemBriefState::Skipped);
    let s = fx.answer().await;
    assert_eq!(s.state.status, BriefingStatus::Paused);
    assert_eq!(s.state.heard.last().unwrap().outcome, AnswerOutcome::Paused);
    fx.settle().await;

    let (fx, state) = fx.finish(".undo-approval.md").await;
    assert!(fx.world.calls().is_empty(), "{:?}", fx.world.calls());
    for (id, st) in fx.world.states() {
        assert_eq!(st, "pending", "{id}");
    }
    assert_eq!(brief_state(&state, "secret:4"), ItemBriefState::NeedsScreen);
    assert_script_invariants(&fx, &state).await;
}
