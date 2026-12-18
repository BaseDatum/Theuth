//! Design 248 §9 P3 acceptance, on a fixture queue with fake ports (no runtime, no model).

use briefing::engine::{Deps, Engine};
use briefing::ports::{ActionSink, AttentionSource, Clock, MemoryStore, Polisher, SourceItem};
use briefing::*;
use roster::attention::AttentionItem;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const S1: &str = "00000000-0000-0000-0000-0000000000a1";
const S2: &str = "00000000-0000-0000-0000-0000000000a2";
const T0: u64 = 1_800_000_000_000;

#[derive(Default)]
struct FakeSource(Mutex<Vec<SourceItem>>);

impl FakeSource {
    fn set(&self, items: Vec<AttentionItem>) {
        *self.0.lock().unwrap() = items.into_iter().map(SourceItem::new).collect();
    }
    fn remove(&self, id: &str) {
        self.0.lock().unwrap().retain(|s| s.item.id != id);
    }
    fn push(&self, item: AttentionItem) {
        self.0.lock().unwrap().push(SourceItem::new(item));
    }
}

#[async_trait::async_trait]
impl AttentionSource for FakeSource {
    async fn list(&self) -> Result<Vec<SourceItem>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Act(String, String, Option<String>),
    Snooze(String, u64),
    Forward(String, String),
}

#[derive(Default)]
struct FakeSink(Mutex<Vec<Call>>);

impl FakeSink {
    fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ActionSink for FakeSink {
    async fn act(
        &self,
        item: &AttentionItem,
        action: &str,
        note: Option<&str>,
    ) -> Result<(), String> {
        self.0.lock().unwrap().push(Call::Act(
            item.id.clone(),
            action.into(),
            note.map(str::to_owned),
        ));
        Ok(())
    }
    async fn snooze(&self, item: &str, until_ms: u64) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(Call::Snooze(item.into(), until_ms));
        Ok(())
    }
    async fn forward(&self, session: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(Call::Forward(session.into(), text.into()));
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

struct FakePolisher(String);

#[async_trait::async_trait]
impl Polisher for FakePolisher {
    fn model(&self) -> String {
        "fake-title".into()
    }
    async fn polish(
        &self,
        _session: Option<&str>,
        _fields: &str,
        _template: &str,
    ) -> Result<String, String> {
        Ok(self.0.clone())
    }
}

fn item(v: serde_json::Value) -> AttentionItem {
    serde_json::from_value(v).expect("fixture item")
}

/// Destructive approval, stopped, Build fixer on Vault redesign, Test runner waiting.
fn delete_target() -> AttentionItem {
    item(json!({
        "id": "approval:1", "kind": "approval", "title": "shell: rm -rf target", "at_ms": T0,
        "session": S1, "tool": "shell", "risk": "destructive", "lane": "stopped",
        "effort": {"id": "item:vault", "name": "Vault redesign", "kind": "item", "hue": 1},
        "asker": {"session": S1, "role": "Build fixer", "mission": "Get the build green"},
        "ask_line": "Wants to delete the target folder for a clean build",
        "outcomes": [
            {"action": "allow", "label": "Allow", "consequence": "continues; Test runner resumes."},
            {"action": "deny", "label": "Deny", "consequence": "Build fixer stops and reports back."}
        ],
        "waiting_behind": [{"session": "s3", "role": "Test runner"}]
    }))
}

/// A mutating (reversible) approval.
fn format_code() -> AttentionItem {
    item(json!({
        "id": "approval:5", "kind": "approval", "title": "shell: cargo fmt", "at_ms": T0,
        "session": S1, "tool": "shell", "risk": "mutating", "lane": "stopped",
        "asker": {"session": S1, "role": "Build fixer"},
        "ask_line": "Wants to format the code",
        "outcomes": [
            {"action": "allow", "label": "Allow", "consequence": "formats and continues."},
            {"action": "deny", "label": "Deny", "consequence": "stops."}
        ]
    }))
}

fn which_db() -> AttentionItem {
    item(json!({
        "id": "ask:2", "kind": "ask", "title": "Which database?", "at_ms": T0,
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

fn secret() -> AttentionItem {
    item(json!({
        "id": "secret:3", "kind": "secret", "title": "Telegram bot token", "at_ms": T0,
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

fn review() -> AttentionItem {
    item(json!({
        "id": "review:4", "kind": "review", "title": "Fix flaky test", "at_ms": T0,
        "task": "t4", "session": S2, "lane": "when_you_can",
        "asker": {"session": S2, "role": "Test fixer"},
        "ask_line": "Fix flaky test — ready for review",
        "outcomes": [
            {"action": "approve", "label": "Approve", "consequence": "marks the task done."},
            {"action": "send_back", "label": "Send back", "consequence": "returns the task."}
        ]
    }))
}

fn digest() -> AttentionItem {
    item(
        json!({"id": "finished:s9:t1", "kind": "finished", "title": "Done", "at_ms": T0, "lane": "digest"}),
    )
}

struct Fx {
    engine: Engine,
    source: Arc<FakeSource>,
    sink: Arc<FakeSink>,
    clock: Arc<FakeClock>,
    store: Arc<MemoryStore>,
}

fn fixture(
    items: Vec<AttentionItem>,
    cfg: BriefingConfig,
    polisher: Option<Arc<dyn Polisher>>,
) -> Fx {
    let source = Arc::new(FakeSource::default());
    source.set(items);
    let sink = Arc::new(FakeSink::default());
    let clock = Arc::new(FakeClock(AtomicU64::new(T0)));
    let store = Arc::new(MemoryStore::default());
    let deps = Deps {
        source: source.clone(),
        sink: sink.clone(),
        clock: clock.clone(),
        classifier: Arc::new(classify::KeywordClassifier),
        polisher,
        store: store.clone(),
    };
    Fx {
        engine: Engine::new(cfg, deps),
        source,
        sink,
        clock,
        store,
    }
}

fn start(surface: BriefingSurface) -> BriefingStart {
    BriefingStart {
        surface,
        resume: true,
        skip_overview: None,
        aec: Some(true),
        talk: None,
    }
}

fn say(id: &BriefingId, t: &str) -> BriefingAnswer {
    BriefingAnswer {
        briefing: id.clone(),
        transcript: t.into(),
        source: AnswerSource::Voice,
        item: None,
        label: None,
    }
}

fn text(u: &BriefingUtterance) -> String {
    u.sentences
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn current(step: &BriefingStep) -> Option<String> {
    step.state
        .items
        .iter()
        .find(|b| b.state == ItemBriefState::Current)
        .map(|b| b.item.clone())
}

fn standard() -> Vec<AttentionItem> {
    vec![delete_target(), which_db(), secret(), review(), digest()]
}

#[tokio::test]
async fn overview_and_every_item_fit_75_words_with_refs() {
    let mut many = standard();
    for n in 0..12 {
        let mut i = which_db();
        i.id = format!("ask:x{n}");
        i.ask_line = Some(
            "Should the store use Postgres or SQLite given the replication plan and the size of the nightly export \
             that the analytics team runs against it every morning before standup?"
                .into(),
        );
        many.push(i);
    }
    let mut fx = fixture(many, BriefingConfig::default(), None);
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let overview = &step.say[0];
    assert_eq!(overview.kind, UtteranceKind::Overview);
    assert!(
        overview.words <= 75,
        "overview {} words: {}",
        overview.words,
        text(overview)
    );
    assert!(
        text(overview).contains("needs your screen"),
        "{}",
        text(overview)
    );
    // Walk every item by skipping; every item utterance ≤ 75 words and every sentence has refs.
    let id = step.state.id.clone();
    let mut said = step.say.clone();
    for _ in 0..20 {
        let s = fx.engine.answer(say(&id, "skip")).await.unwrap();
        said.extend(s.say.clone());
        if s.state.status == BriefingStatus::Done {
            break;
        }
        if s.state
            .items
            .iter()
            .any(|b| b.state == ItemBriefState::Current)
        {
            continue;
        }
        // The lane boundary.
        let s = fx.engine.answer(say(&id, "keep going")).await.unwrap();
        said.extend(s.say.clone());
    }
    let items: Vec<_> = said
        .iter()
        .filter(|u| u.kind == UtteranceKind::Item)
        .collect();
    assert!(items.len() >= 14, "{} items said", items.len());
    for u in &said {
        assert!(u.words <= 75, "{:?} {} words: {}", u.kind, u.words, text(u));
        for s in &u.sentences {
            assert!(!s.refs.is_empty(), "sentence without refs: {}", s.text);
        }
    }
    // The destructive approval's item names who, on what, the ask and both outcomes.
    let first = items[0];
    let t = text(first);
    assert!(t.starts_with("Build fixer, on Vault redesign."), "{t}");
    assert!(t.contains("Allow or Deny?"), "{t}");
    assert!(
        first
            .sentences
            .iter()
            .any(|s| s.refs.contains(&"approval:1.ask_line".to_owned()))
    );
}

#[tokio::test]
async fn validator_rejects_an_invented_name_and_falls_back_to_the_template() {
    let bad = "Build fixer, helped by Marvin, wants to delete the target folder. Allow or Deny?";
    let cfg = BriefingConfig {
        polish: true,
        ..BriefingConfig::default()
    };
    let mut fx = fixture(
        standard(),
        cfg.clone(),
        Some(Arc::new(FakePolisher(bad.into()))),
    );
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let item = step
        .say
        .iter()
        .find(|u| u.kind == UtteranceKind::Item)
        .unwrap();
    assert!(!item.polished);
    assert!(!text(item).contains("Marvin"));
    let log = fx.engine.log(&step.state.id).await.unwrap();
    let row = log.iter().find(|r| r.seq == item.seq).unwrap();
    assert_eq!(row.validator, "rejected:invented:Marvin");
    assert_eq!(row.model.as_deref(), Some("fake-title"));

    // A faithful rewording passes and is marked polished.
    let good = "Build fixer on Vault redesign wants to delete the target folder for a clean build; Test runner is waiting. Allow or Deny?";
    let mut fx = fixture(standard(), cfg, Some(Arc::new(FakePolisher(good.into()))));
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let item = step
        .say
        .iter()
        .find(|u| u.kind == UtteranceKind::Item)
        .unwrap();
    assert!(item.polished, "{}", text(item));
    let log = fx.engine.log(&step.state.id).await.unwrap();
    assert_eq!(
        log.iter().find(|r| r.seq == item.seq).unwrap().validator,
        "accepted"
    );
}

#[tokio::test]
async fn destructive_allow_requires_yes() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let id = step.state.id.clone();
    assert_eq!(current(&step).as_deref(), Some("approval:1"));
    let s = fx.engine.answer(say(&id, "allow")).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::ReadBack
    );
    assert_eq!(s.state.status, BriefingStatus::AwaitingReadBack);
    let rb = s.say.last().unwrap();
    assert_eq!(rb.kind, UtteranceKind::ReadBack);
    assert_eq!(
        text(rb),
        "Wants to delete the target folder for a clean build — allow, right?"
    );
    fx.clock.advance(60_000);
    fx.engine.tick().await;
    assert!(fx.sink.calls().is_empty(), "nothing runs before yes");
    let s = fx.engine.answer(say(&id, "yes")).await.unwrap();
    assert!(
        matches!(s.state.heard.last().unwrap().outcome, AnswerOutcome::Acted { ref action, .. } if action == "allow")
    );
    assert_eq!(s.say[0].kind, UtteranceKind::Confirm);
    assert_eq!(text(&s.say[0]), "Allowed.");
    assert_eq!(s.say[0].earcon, Some(Earcon::Done));
    fx.clock.advance(5_001);
    fx.engine.tick().await;
    assert_eq!(
        fx.sink.calls(),
        vec![Call::Act("approval:1".into(), "allow".into(), None)]
    );
}

#[tokio::test]
async fn a_no_to_the_read_back_does_nothing() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.engine.answer(say(&id, "allow")).await.unwrap();
    let s = fx.engine.answer(say(&id, "no")).await.unwrap();
    assert_eq!(s.state.heard.last().unwrap().outcome, AnswerOutcome::Moved);
    assert_eq!(current(&s).as_deref(), Some("approval:1"));
    fx.clock.advance(60_000);
    fx.engine.tick().await;
    assert!(fx.sink.calls().is_empty());
}

#[tokio::test]
async fn a_secret_is_skipped_with_needs_your_screen() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let ov = text(&step.say[0]);
    assert!(
        ov.contains("One secret, for Channel setup, needs your screen."),
        "{ov}"
    );
    let id = step.state.id.clone();
    fx.engine.answer(say(&id, "skip")).await.unwrap();
    let s = fx.engine.answer(say(&id, "skip")).await.unwrap();
    // After the two voice items: the boundary, not the secret.
    assert_eq!(s.say.last().unwrap().kind, UtteranceKind::Boundary);
    let s = fx.engine.answer(say(&id, "no")).await.unwrap();
    let secret = s.state.items.iter().find(|b| b.item == "secret:3").unwrap();
    assert_eq!(secret.state, ItemBriefState::NeedsScreen);
    assert!(
        s.state
            .said
            .iter()
            .all(|u| u.kind != UtteranceKind::Item || u.item.as_deref() != Some("secret:3"))
    );
    let recap = s.state.recap.unwrap();
    assert_eq!(recap.needs_screen, 1);
    assert!(
        recap.text.contains("One needs your screen."),
        "{}",
        recap.text
    );
    assert!(
        fx.sink
            .calls()
            .iter()
            .all(|c| !matches!(c, Call::Act(i, ..) if i == "secret:3"))
    );
}

#[tokio::test]
async fn always_allow_is_never_answered_by_voice() {
    let mut i = format_code();
    i.outcomes.push(roster::attention::ItemOutcome {
        action: "always".into(),
        label: "Always allow".into(),
        consequence: "never asks again.".into(),
    });
    let mut fx = fixture(vec![i], BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    let s = fx.engine.answer(say(&id, "always allow")).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::NeedsScreen {
            reason: "always_allow".into()
        }
    );
    fx.clock.advance(60_000);
    fx.engine.tick().await;
    assert!(fx.sink.calls().is_empty());
}

#[tokio::test]
async fn undo_within_five_seconds_reverts_before_anything_runs() {
    let mut fx = fixture(
        vec![format_code(), which_db()],
        BriefingConfig::default(),
        None,
    );
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    let s = fx.engine.answer(say(&id, "allow")).await.unwrap();
    let AnswerOutcome::Acted { undo_until_ms, .. } = s.state.heard.last().unwrap().outcome else {
        panic!("{:?}", s.state.heard.last());
    };
    assert_eq!(undo_until_ms, T0 + 5_000);
    assert_eq!(current(&s).as_deref(), Some("ask:2"));
    fx.clock.advance(3_000);
    let s = fx.engine.undo(&id).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Undone {
            action: "allow".into()
        }
    );
    assert_eq!(
        current(&s).as_deref(),
        Some("approval:5"),
        "the undone item is current again"
    );
    assert_eq!(text(&s.say[0]), "Undone.");
    fx.clock.advance(60_000);
    fx.engine.tick().await;
    assert!(
        fx.sink.calls().is_empty(),
        "the held allow never reached the approval path"
    );

    // Said "undo" works the same; past the window it is too late.
    let s = fx.engine.answer(say(&id, "deny")).await.unwrap();
    assert!(matches!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Acted { .. }
    ));
    fx.clock.advance(1_000);
    let s = fx.engine.answer(say(&id, "undo")).await.unwrap();
    assert!(matches!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Undone { .. }
    ));
    fx.engine.answer(say(&id, "deny")).await.unwrap();
    fx.clock.advance(5_001);
    fx.engine.tick().await;
    assert_eq!(
        fx.sink.calls(),
        vec![Call::Act("approval:5".into(), "deny".into(), None)]
    );
    let s = fx.engine.answer(say(&id, "undo")).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Ignored {
            reason: "nothing_to_undo".into()
        }
    );
}

#[tokio::test]
async fn the_next_answer_commits_the_held_action() {
    let mut fx = fixture(
        vec![format_code(), which_db()],
        BriefingConfig::default(),
        None,
    );
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.engine.answer(say(&id, "allow")).await.unwrap();
    assert!(fx.sink.calls().is_empty());
    fx.engine.answer(say(&id, "postgres")).await.unwrap();
    assert_eq!(
        fx.sink.calls(),
        vec![Call::Act("approval:5".into(), "allow".into(), None)]
    );
}

#[tokio::test]
async fn the_self_echo_guard_drops_a_replayed_brief() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let id = step.state.id.clone();
    let item = step
        .say
        .iter()
        .find(|u| u.kind == UtteranceKind::Item)
        .unwrap();
    // The microphone hears the item (which ends "Allow or Deny?") played back.
    let s = fx.engine.answer(say(&id, &text(item))).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Ignored {
            reason: "echo".into()
        }
    );
    assert!(s.say.is_empty());
    assert_eq!(current(&s).as_deref(), Some("approval:1"));
    assert_eq!(
        s.state.status,
        BriefingStatus::Running,
        "no read-back from its own voice"
    );
    // A typed answer with the same words is not an echo.
    let mut typed = say(&id, &text(item));
    typed.source = AnswerSource::Text;
    let s = fx.engine.answer(typed).await.unwrap();
    assert_ne!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Ignored {
            reason: "echo".into()
        }
    );
}

#[tokio::test]
async fn talk_to_it_sends_one_owner_turn_to_the_session() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.engine.answer(say(&id, "skip")).await.unwrap();
    let s = fx
        .engine
        .answer(say(&id, "talk to it: use the release profile"))
        .await
        .unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Forwarded { session: S2.into() }
    );
    assert_eq!(text(&s.say[0]), "Sent to Migration writer.");
    assert_eq!(
        s.state
            .items
            .iter()
            .find(|b| b.item == "ask:2")
            .unwrap()
            .state,
        ItemBriefState::Forwarded
    );
    fx.clock.advance(5_001);
    fx.engine.tick().await;
    assert_eq!(
        fx.sink.calls(),
        vec![Call::Forward(
            S2.into(),
            "[briefing reply] use the release profile".into()
        )]
    );
}

#[tokio::test]
async fn answer_plus_a_note_acts_and_tells_the_asker() {
    let mut fx = fixture(vec![which_db()], BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    let s = fx
        .engine
        .answer(say(&id, "postgres, and keep the old tables for a week"))
        .await
        .unwrap();
    let m = s.state.heard.last().unwrap().answer.clone().unwrap();
    assert_eq!(m.action.as_deref(), Some("option:0"));
    assert_eq!(
        m.note.as_deref(),
        Some("postgres, and keep the old tables for a week")
    );
    fx.clock.advance(5_001);
    fx.engine.tick().await;
    assert_eq!(
        fx.sink.calls(),
        vec![
            Call::Act(
                "ask:2".into(),
                "option:0".into(),
                Some("postgres, and keep the old tables for a week".into())
            ),
            Call::Forward(
                S2.into(),
                "[briefing reply] postgres, and keep the old tables for a week".into()
            ),
        ]
    );
}

#[tokio::test]
async fn an_item_answered_elsewhere_is_dropped_and_counted() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.source.remove("ask:2");
    let s = fx.engine.answer(say(&id, "deny")).await.unwrap();
    assert_eq!(
        s.state
            .items
            .iter()
            .find(|b| b.item == "ask:2")
            .unwrap()
            .state,
        ItemBriefState::AnsweredElsewhere
    );
    assert!(
        s.state
            .said
            .iter()
            .all(|u| u.item.as_deref() != Some("ask:2")),
        "dropped silently"
    );
    assert_eq!(s.say.last().unwrap().kind, UtteranceKind::Boundary);
    let s = fx.engine.answer(say(&id, "no")).await.unwrap();
    assert_eq!(s.state.recap.unwrap().answered_elsewhere, 1);
}

#[tokio::test]
async fn a_new_stopped_item_mid_briefing_gets_a_notice() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.source.push(format_code());
    let s = fx.engine.answer(say(&id, "skip")).await.unwrap();
    let notice = s
        .say
        .iter()
        .find(|u| u.kind == UtteranceKind::Notice)
        .unwrap();
    assert_eq!(text(notice), "New: Build fixer — Wants to format the code.");
    // Inserted right after the item that was current.
    assert_eq!(s.state.items[1].item, "approval:5");
    assert_eq!(current(&s).as_deref(), Some("approval:5"));
}

#[tokio::test]
async fn recap_counts_match_the_actions() {
    let mut fx = fixture(
        vec![
            format_code(),
            delete_target(),
            which_db(),
            secret(),
            review(),
        ],
        BriefingConfig::default(),
        None,
    );
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.engine.answer(say(&id, "allow")).await.unwrap(); // approval:5 acted
    fx.engine.answer(say(&id, "tomorrow")).await.unwrap(); // approval:1 later (snooze)
    fx.engine
        .answer(say(&id, "talk to it: why postgres"))
        .await
        .unwrap(); // ask:2 forwarded
    fx.engine.answer(say(&id, "keep going")).await.unwrap(); // boundary → review
    let s = fx.engine.answer(say(&id, "skip")).await.unwrap(); // review skipped
    assert_eq!(s.state.status, BriefingStatus::Done);
    let r = s.state.recap.clone().unwrap();
    assert_eq!(
        (
            r.acted,
            r.later,
            r.forwarded,
            r.skipped,
            r.needs_screen,
            r.answered_elsewhere,
            r.failed
        ),
        (1, 1, 1, 1, 1, 0, 0)
    );
    assert_eq!(
        r.text,
        "One done, one sent to its agent, one for later and one skipped. One needs your screen."
    );
    assert_eq!(s.say.last().unwrap().kind, UtteranceKind::Recap);
    fx.clock.advance(5_001);
    fx.engine.tick().await;
    let calls = fx.sink.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(matches!(&calls[1], Call::Snooze(i, _) if i == "approval:1"));
    let saved = fx.store.saved();
    assert_eq!(saved.last().unwrap().0.status, BriefingStatus::Done);
    assert!(saved.last().unwrap().1.is_some(), "ended_ms stored");
}

#[tokio::test]
async fn pause_then_start_within_30_minutes_resumes() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    fx.engine.answer(say(&id, "skip")).await.unwrap();
    let s = fx.engine.answer(say(&id, "stop")).await.unwrap();
    assert_eq!(s.state.status, BriefingStatus::Paused);
    assert_eq!(s.state.heard.last().unwrap().outcome, AnswerOutcome::Paused);
    fx.clock.advance(10 * 60_000);
    let s = fx
        .engine
        .start(start(BriefingSurface::Phone))
        .await
        .unwrap();
    assert_eq!(s.state.id, id);
    assert_eq!(s.state.status, BriefingStatus::Running);
    assert_eq!(text(&s.say[0]), "Picking up — one left.");
    assert_eq!(current(&s).as_deref(), Some("ask:2"));
    // Past the window a new briefing starts.
    let st = fx.engine.stop(&id).await.unwrap();
    assert_eq!(st.status, BriefingStatus::Paused);
    fx.clock.advance(31 * 60_000);
    let s = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    assert_ne!(s.state.id, id);
    assert_eq!(s.say[0].kind, UtteranceKind::Overview);
}

#[tokio::test]
async fn channels_get_the_numbered_list_and_answer_by_item() {
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let step = fx
        .engine
        .start(start(BriefingSurface::Telegram))
        .await
        .unwrap();
    let ids: Vec<&str> = step.list.iter().map(|e| e.item.as_str()).collect();
    assert_eq!(ids, ["approval:1", "ask:2", "review:4"]);
    assert_eq!(step.list[1].n, 2);
    let mut a = say(&step.state.id, "sqlite");
    a.item = Some("ask:2".into());
    a.source = AnswerSource::Text;
    let s = fx.engine.answer(a).await.unwrap();
    assert!(
        matches!(s.state.heard.last().unwrap().outcome, AnswerOutcome::Acted { ref action, .. } if action == "option:1")
    );
    assert_eq!(
        current(&s).as_deref(),
        Some("approval:1"),
        "the spoken cursor stays"
    );
    let mut b = say(&step.state.id, "");
    b.source = AnswerSource::Button;
    b.label = Some("Approve".into());
    b.item = Some("review:4".into());
    let s = fx.engine.answer(b).await.unwrap();
    assert_eq!(
        s.state
            .heard
            .last()
            .unwrap()
            .answer
            .as_ref()
            .unwrap()
            .classifier,
        "button"
    );
}

#[tokio::test]
async fn two_misses_leave_the_item_on_screen() {
    let mut fx = fixture(vec![which_db(), review()], BriefingConfig::default(), None);
    let id = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap()
        .state
        .id;
    let s = fx.engine.answer(say(&id, "hmm well")).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::Ignored {
            reason: "unclear".into()
        }
    );
    let s = fx.engine.answer(say(&id, "purple monkey")).await.unwrap();
    assert_eq!(
        s.state.heard.last().unwrap().outcome,
        AnswerOutcome::NeedsScreen {
            reason: "two_misses".into()
        }
    );
}

#[tokio::test]
async fn a_redacted_secret_is_never_spoken_or_logged() {
    // Only `tools::secrets::redact` decides what is secret; with nothing installed it is the identity,
    // so this pins the plumbing: the transcript is stored redacted, every row text is what TTS says.
    let mut fx = fixture(standard(), BriefingConfig::default(), None);
    let step = fx
        .engine
        .start(start(BriefingSurface::Desktop))
        .await
        .unwrap();
    let log = fx.engine.log(&step.state.id).await.unwrap();
    let said: Vec<String> = step
        .say
        .iter()
        .flat_map(|u| u.sentences.iter().map(|s| s.text.clone()))
        .collect();
    let logged: Vec<String> = log.iter().map(|r| r.text.clone()).collect();
    assert_eq!(said, logged);
    assert!(
        log.iter()
            .all(|r| r.validator == "template" && r.model.is_none())
    );
}
