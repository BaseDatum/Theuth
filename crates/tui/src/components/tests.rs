use super::*;
use crate::{
    model::{Command, Entry, Model},
    topics::TopicNotification,
};
impl PromptIds for () {
    fn contains(&self, _: &str) -> bool {
        false
    }
}
use serde_json::json;

// One stateful consumer exercises the neutral shell, not a feature DTO mirror.
pub(crate) struct Counter {
    id: &'static str,
    value: i64,
    bindings: &'static [Binding],
    slash: &'static [SlashSpec],
    capture: Option<FocusClass>,
}
pub(crate) enum Msg {
    Add(i64),
    Fail(String),
    Work(
        Lane,
        Box<dyn FnOnce(Arc<Engine>) -> BoxFuture<'static, Msg> + Send>,
    ),
    Ensure(i64),
}
impl Counter {
    pub(crate) fn new(id: &'static str) -> Self {
        Self {
            id,
            value: 0,
            bindings: &[],
            slash: &[],
            capture: None,
        }
    }
}
impl Component for Counter {
    type Msg = Msg;
    fn declaration(&self) -> Declaration {
        Declaration {
            id: self.id,
            interests: &[Interest {
                topic: "test.counter",
                version: 1,
                variants: &["Add"],
            }],
            slash: self.slash,
            bindings: self.bindings,
        }
    }
    fn decode(&self, event: &TopicEvent, _: &CoreView<'_>) -> Option<Msg> {
        (event.event()["type"] == "Add")
            .then(|| event.event()["value"].as_i64())
            .flatten()
            .map(Msg::Add)
    }
    fn update(&mut self, input: Input<'_, Msg>, cx: &mut Cx<'_, '_, Msg>) {
        match input {
            Input::Message(Msg::Add(n)) => {
                cx.plain(Plain::Line(format!(
                    "{}: {} -> {}",
                    self.id,
                    self.value,
                    self.value + n
                )));
                self.value += n;
                cx.interject(format!("{}={}", self.id, self.value));
            }
            Input::Message(Msg::Fail(error)) => cx.error(error),
            Input::Message(Msg::Work(lane, work)) => cx.spawn(lane, work),
            Input::Message(Msg::Ensure(value)) => {
                cx.ensure_session(move |_, _| async move { Msg::Add(value) }, Msg::Fail)
            }
            Input::Key(_) if self.capture.is_some() => {
                self.value += 1;
                cx.consume_key();
            }
            Input::Key(key) if key.code == KeyCode::Esc => {
                cx.close();
                cx.consume_key();
            }
            Input::Key(_) => {
                cx.focus(self.bindings[0].class);
                cx.consume_key();
            }
            Input::Paste { text, .. } | Input::Submit(text) => {
                self.value += text.len() as i64;
                cx.consume_key();
            }
            Input::Lifecycle(Lifecycle::Resync) => self.value = -1,
            _ => {}
        }
    }
    fn view(&self, at: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
        matches!(at, Surface::Status(StatusSlot::Work))
            .then(|| View::Text(format!("{}={}", self.id, self.value)))
    }
    fn captures(&self, class: FocusClass) -> bool {
        self.capture == Some(class)
    }
}
pub(crate) fn core() -> CoreView<'static> {
    static MEMBERS: std::sync::LazyLock<std::collections::HashMap<SessionId, agent::AgentInfo>> =
        std::sync::LazyLock::new(std::collections::HashMap::new);
    CoreView {
        model_id: "",
        effort: None,
        default_effort: None,
        draft_options: None,
        harness: None,
        harness_model: None,
        harness_commands: &[],
        catalog: None,
        composer_read_only: false,
        frame: 0,
        modal_open: false,
        terminal_height: 0,
        editor: None,
        commands: &[],
        input_focused: true,
        menu_open: false,
        secret_editor: false,
        approval: false,
        awaiting_session: false,
        viewport: 0,
        prompts: &(),
        prompt: None,
        session_name: None,
        parent: None,
        private_root: None,
        project: None,
        inspecting: false,
        streaming: false,
        reasoning: false,
        agent: None,
        descendant_event: false,
        entries: &[],
        width: 0,
        private_members: None,
        members: &*MEMBERS,
        interactive: true,
        session: None,
    }
}
pub(crate) fn topic(name: &str, version: u32, event: serde_json::Value) -> TopicEvent {
    TopicEvent::Remote(Arc::new(TopicNotification {
        topic: name.into(),
        version,
        event,
    }))
}
fn shown(registry: &Registry) -> Vec<String> {
    let cx = ViewCx {
        core: core(),
        width: 80,
        height: 24,
        frame: 0,
        commands: None,
        endpoint: None,
        session_badge: None,
    };
    registry
        .views(Surface::Status(StatusSlot::Work), &cx)
        .filter_map(|v| match v {
            View::Text(t) => Some(t),
            _ => None,
        })
        .collect()
}
pub(crate) fn reply(to: ComponentToken, engine_epoch: u64, message: Msg) -> LocalReply {
    LocalReply {
        to,
        engine_epoch,
        body: Box::new(message),
    }
}

#[test]
fn topic_fanout_is_ordered_and_unknown_contracts_are_isolated() {
    let mut registry = Registry::empty();
    registry.register(Counter::new("a")).unwrap();
    registry.register(Counter::new("b")).unwrap();
    for event in [
        topic("unknown.counter", 1, json!({"type":"Add","value":100})),
        topic("test.counter", 2, json!({"type":"Add","value":100})),
        topic("test.counter", 1, json!({"type":"FutureAdd","value":100})),
    ] {
        registry.wire(&event, &core());
    }
    let out = registry.wire(
        &topic("test.counter", 1, json!({"type":"Add","value":3})),
        &core(),
    );
    let actions: Vec<_> = out
        .actions
        .iter()
        .map(|a| match a {
            CoreAction::Interject(t) => t.as_str(),
            _ => panic!("unexpected action"),
        })
        .collect();
    assert_eq!(actions, ["a=3", "b=3"]);
    let lines: Vec<_> = out
        .plain
        .iter()
        .map(|p| match p {
            Plain::Line(t) => t.as_str(),
            _ => panic!("unexpected output"),
        })
        .collect();
    assert_eq!(lines, ["a: 0 -> 3", "b: 0 -> 3"]);
    registry.wire(
        &topic("test.counter", 1, json!({"type":"Add","value":4})),
        &core(),
    );
    assert_eq!(shown(&registry), ["a=7", "b=7"]);
}

#[test]
fn registry_rejects_ambiguous_ids_commands_and_chords() {
    let mut registry = Registry::empty();
    registry.register(Counter::new("a")).unwrap();
    assert!(registry.register(Counter::new("a")).is_err());
    let mut counter = Counter::new("reserved");
    counter.slash = &[("/quit", "", "reserved")];
    assert!(registry.register(counter).is_err());
    let mut counter = Counter::new("aliases");
    counter.slash = &[("/counter", "", "one"), ("/counter", "", "two")];
    assert!(registry.register(counter).is_err());
    let mut counter = Counter::new("key");
    counter.bindings = &[Binding {
        class: FocusClass::Pinned,
        code: KeyCode::Char('x'),
        modifiers: KeyModifiers::NONE,
    }];
    let mut duplicate = Counter::new("duplicate-key");
    duplicate.bindings = counter.bindings;
    registry.register(counter).unwrap();
    assert!(registry.register(duplicate).is_err());
    assert_eq!(shown(&registry), ["a=0", "key=0"]);
}

#[test]
fn component_focus_is_exclusive_and_unmount_removes_interests() {
    let mut registry = Registry::empty();
    let mut a = Counter::new("a");
    a.bindings = &[Binding {
        class: FocusClass::Pinned,
        code: KeyCode::Char('x'),
        modifiers: KeyModifiers::NONE,
    }];
    a.slash = &[("/counter", "", "counter")];
    let a = registry.register(a).unwrap();
    let mut b = Counter::new("b");
    b.bindings = &[Binding {
        class: FocusClass::Modal,
        code: KeyCode::Char('x'),
        modifiers: KeyModifiers::NONE,
    }];
    let b = registry.register(b).unwrap();
    let key = KeyEvent::new(iocraft::KeyEventKind::Press, KeyCode::Char('x'));
    assert!(registry.key(FocusClass::Pinned, &key, &core()).consumed());
    registry.paste("one", 0, &core());
    assert_eq!(shown(&registry), ["a=3", "b=0"]);
    assert!(registry.key(FocusClass::Modal, &key, &core()).consumed());
    registry.submit("four", &core());
    assert_eq!(shown(&registry), ["a=3", "b=4"]);
    registry.key(
        FocusClass::Modal,
        &KeyEvent::new(iocraft::KeyEventKind::Press, KeyCode::Esc),
        &core(),
    );
    assert!(!registry.focused());
    assert!(!registry.paste("ignored", 0, &core()).consumed());
    registry.key(FocusClass::Modal, &key, &core());
    registry.unmount(b);
    assert!(!registry.focused());
    registry.unmount(a);
    assert!(registry.slash("/counter", "", &core()).is_none());
    registry.wire(
        &topic("test.counter", 1, json!({"type":"Add","value":100})),
        &core(),
    );
    assert!(shown(&registry).is_empty());
}

#[test]
fn late_errors_are_fenced_after_unmount_and_engine_replacement() {
    let mut registry = Registry::empty();
    let removed = registry.register(Counter::new("removed")).unwrap();
    let current = registry.register(Counter::new("current")).unwrap();
    let secret = reply(removed, 0, Msg::Fail("sensitive-reply-body".into()));
    assert!(!format!("{secret:?}").contains("sensitive-reply-body"));
    registry.unmount(removed);
    assert!(registry.reply(secret, &core()).actions.is_empty());
    registry.lifecycle(Lifecycle::EngineChanged, &core());
    assert!(
        registry
            .reply(reply(current, 0, Msg::Fail("old engine".into())), &core())
            .actions
            .is_empty()
    );
    let wrong_type = LocalReply {
        to: current,
        engine_epoch: 1,
        body: Box::new("wrong owner type"),
    };
    assert!(registry.reply(wrong_type, &core()).actions.is_empty());
    let out = registry.reply(
        reply(current, 1, Msg::Fail("current failure".into())),
        &core(),
    );
    assert!(matches!(&out.actions[..], [CoreAction::Error(error)] if error == "current failure"));
    assert_eq!(shown(&registry), ["current=0"]);
}

#[tokio::test]
async fn ordered_effects_keep_fifo_and_resolve_the_current_engine() {
    use parking_lot::{Mutex, RwLock};
    use tokio::sync::{mpsc::unbounded_channel, oneshot};
    let rt = runtime::Runtime::new(Default::default(), std::env::temp_dir());
    let engine = || {
        Arc::new(Engine::Local(rpc::client::Local::new(
            rt.clone(),
            jsonrpsee::RpcModule::new,
        )))
    };
    let old = engine();
    let new = engine();
    let api = Arc::new(RwLock::new(old.clone()));
    let (tx, rx) = unbounded_channel();
    let (events, mut replies) = unbounded_channel();
    let runner = tokio::spawn(crate::run_commands(api.clone(), rx, events));
    let mut registry = Registry::empty();
    let token = registry.register(Counter::new("counter")).unwrap();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let (started, started_rx) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let work = {
        let observed = observed.clone();
        Box::new(move |engine| {
            Box::pin(async move {
                started.send(()).unwrap();
                release_rx.await.unwrap();
                observed.lock().push((1, Arc::ptr_eq(&engine, &old)));
                Msg::Add(1)
            }) as BoxFuture<'static, Msg>
        })
    };
    let mut out = registry.reply(
        reply(token, 0, Msg::Work(Lane::OrderedInput, work)),
        &core(),
    );
    tx.send(Command::Component(out.effects.pop().unwrap()))
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), started_rx)
        .await
        .unwrap()
        .unwrap();
    *api.write() = new.clone();
    let work = {
        let observed = observed.clone();
        let new = new.clone();
        Box::new(move |engine| {
            Box::pin(async move {
                observed.lock().push((2, Arc::ptr_eq(&engine, &new)));
                Msg::Add(2)
            }) as BoxFuture<'static, Msg>
        })
    };
    let mut out = registry.reply(
        reply(token, 0, Msg::Work(Lane::OrderedInput, work)),
        &core(),
    );
    tx.send(Command::Component(out.effects.pop().unwrap()))
        .unwrap();
    let work = {
        let observed = observed.clone();
        Box::new(move |engine| {
            Box::pin(async move {
                observed.lock().push((3, Arc::ptr_eq(&engine, &new)));
                release.send(()).unwrap();
                Msg::Add(3)
            }) as BoxFuture<'static, Msg>
        })
    };
    let mut out = registry.reply(reply(token, 0, Msg::Work(Lane::Concurrent, work)), &core());
    tx.send(Command::Component(out.effects.pop().unwrap()))
        .unwrap();
    for _ in 0..3 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), replies.recv())
            .await
            .unwrap()
            .unwrap();
        let UiEvent::Component(reply) = event else {
            panic!("unexpected executor reply: {event:?}")
        };
        registry.reply(reply, &core());
    }
    assert_eq!(*observed.lock(), [(3, true), (1, true), (2, true)]);
    assert_eq!(shown(&registry), ["counter=6"]);
    drop(tx);
    runner.await.unwrap();
    rt.shutdown.cancel();
}

#[test]
fn empty_pending_replaces_categories_and_loss_resync_preserves_inspection() {
    let session = SessionId::new();
    let mut model = Model::new("model".into(), true);
    model.session = Some(session);
    model.components.register(Counter::new("counter")).unwrap();
    let request = tools::ApprovalRequested {
        id: tools::ApprovalId(uuid::Uuid::now_v7()),
        session,
        tool: "shell".into(),
        args: json!({"command":"echo hi"}),
        risk: tools::Risk::ReadOnly,
        human_only: false,
        always_ask: false,
        always_ask_why: None,
        secret_reads: Vec::new(),
        root_session: None,
        deadline_ms: None,
        requested_by: None,
    };
    let ask = tools::AskRequested {
        id: tools::AskId(uuid::Uuid::now_v7()),
        session,
        questions: vec![tools::Question {
            id: "q".into(),
            question: "Which?".into(),
            options: vec![],
            recommended: None,
            if_yes: None,
            if_no: None,
        }],
    };
    let secret = json!({"type":"SecretRequested","id":uuid::Uuid::now_v7(),"session":session,"name":"token","note":"API","current":null});
    model.apply(UiEvent::Wire(TopicEvent::control(
        json!({"type":"PendingPrompts","approvals":[request],"asks":[ask],"secrets":[secret]}),
    )));
    // The cursor was taken before snapshot reads: queued duplicate live requests
    // must not produce two cards after that authoritative first snapshot.
    model.apply(UiEvent::Approval(request.clone()));
    model.apply(UiEvent::Ask(ask.clone()));
    assert_eq!(
        model.approvals.iter().map(|r| r.id).collect::<Vec<_>>(),
        [request.id]
    );
    assert_eq!(
        model.asks.iter().map(|r| r.req.id).collect::<Vec<_>>(),
        [ask.id]
    );
    assert_eq!(
        model
            .components
            .get::<super::secrets::Secrets>()
            .unwrap()
            .requests
            .front()
            .unwrap()
            .fields[0]
            .name,
        "token"
    );
    model.apply(UiEvent::Wire(TopicEvent::control(
        json!({"type":"PendingPrompts","approvals":[]}),
    )));
    assert!(model.approvals.is_empty());
    assert_eq!(model.asks.front().unwrap().req.id, ask.id);
    model.apply(UiEvent::Wire(TopicEvent::control(
        json!({"type":"PendingPrompts","approvals":[],"asks":[],"secrets":[]}),
    )));
    assert!(
        model.asks.is_empty()
            && model
                .components
                .get::<super::secrets::Secrets>()
                .unwrap()
                .requests
                .is_empty()
    );
    model.historical = true;
    model
        .components
        .get_mut::<super::search_attach::SearchAttach>()
        .unwrap()
        .inspect = Some(super::search_attach::state::Inspect {
        session,
        seq: 12,
        found: true,
    });
    model.pending_input = Some(("unsent draft".into(), 12));
    model.entries.push(Entry::Info("historical page".into()));
    model.apply(UiEvent::Wire(TopicEvent::control(
        rpc_compose::topics::lagged(5),
    )));
    assert!(!model.refresh_context);
    assert_eq!(
        model
            .components
            .get::<super::search_attach::SearchAttach>()
            .unwrap()
            .inspect
            .as_ref()
            .unwrap()
            .seq,
        12
    );
    assert_eq!(model.pending_input, Some(("unsent draft".into(), 12)));
    assert!(matches!(&model.entries[..], [Entry::Info(text)] if text == "historical page"));
    assert!(shown(&model.components).contains(&"counter=-1".into()));
    model.historical = false;
    model
        .components
        .get_mut::<super::search_attach::SearchAttach>()
        .unwrap()
        .inspect = None;
    model.apply(UiEvent::Wire(TopicEvent::control(
        rpc_compose::topics::lagged(1),
    )));
    assert!(model.refresh_context);
}

#[test]
fn component_prompt_keeps_composer_focus_and_accepts_empty_answer() {
    struct PromptOwner;
    impl Component for PromptOwner {
        type Msg = ();
        fn declaration(&self) -> Declaration {
            Declaration {
                id: "prompt-test",
                interests: &[],
                bindings: &[],
                slash: &[("/prompt-test", "", "test")],
            }
        }
        fn decode(&self, _: &TopicEvent, _: &CoreView<'_>) -> Option<()> {
            None
        }
        fn update(&mut self, input: Input<'_, ()>, cx: &mut Cx<'_, '_, ()>) {
            match input {
                Input::Slash { .. } => cx.focus(FocusClass::Modal),
                Input::Submit(text) => {
                    cx.core(CoreAction::Notice(format!("answer:{text}")));
                    cx.consume_key();
                    cx.close();
                }
                _ => {}
            }
        }
        fn editor(&self) -> Option<Editor> {
            Some(Editor {
                hint: "secret note".into(),
                masked: true,
                submit_empty: true,
            })
        }
        fn view(&self, _: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            None
        }
    }
    let mut model = Model::default();
    model.components.register(PromptOwner).unwrap();
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    model.submit("/prompt-test", &tx);
    assert!(model.input_focused());
    assert!(!model.modal_menu());
    assert!(model.components.editor().unwrap().1.masked);
    model.submit("", &tx);
    assert!(matches!(model.entries.last(), Some(Entry::Info(text)) if text == "answer:"));
    assert!(model.components.editor().is_none());
}

#[test]
fn replacement_group_freezes_older_cards_without_crossing_groups() {
    struct Cards;
    impl Component for Cards {
        type Msg = CoreAction;
        fn declaration(&self) -> Declaration {
            Declaration {
                id: "cards-test",
                interests: &[],
                slash: &[],
                bindings: &[],
            }
        }
        fn decode(&self, _: &TopicEvent, _: &CoreView<'_>) -> Option<CoreAction> {
            None
        }
        fn update(&mut self, input: Input<'_, CoreAction>, cx: &mut Cx<'_, '_, CoreAction>) {
            if let Input::Message(action) = input {
                cx.core(action);
            }
        }
        fn view(&self, _: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            None
        }
    }
    let mut model = Model::default();
    let token = model.components.register(Cards).unwrap();
    let old = uuid::Uuid::new_v4();
    let new = uuid::Uuid::new_v4();
    let separate = uuid::Uuid::new_v4();
    let mut apply = |action: CoreAction| {
        model.apply(crate::model::UiEvent::Component(LocalReply {
            to: token,
            engine_epoch: 0,
            body: Box::new(action),
        }))
    };
    for (group, key, title) in [
        ("shared", old, "old"),
        ("shared", new, "new"),
        ("separate", separate, "separate"),
    ] {
        apply(CoreAction::AppendCard(TranscriptCard {
            entry_key: None,
            group,
            key,
            title: title.into(),
            body: markdown::Text::complete(title),
            expanded: true,
            plain: false,
            glyph: "⌁",
            color: iocraft::Color::Cyan,
        }));
    }
    apply(CoreAction::ReplaceCard {
        group: "shared",
        key: old,
        body: "stale tick".into(),
    });
    apply(CoreAction::ReplaceCard {
        group: "shared",
        key: new,
        body: "current tick".into(),
    });
    apply(CoreAction::ReplaceCard {
        group: "separate",
        key: separate,
        body: "independent tick".into(),
    });
    let bodies: Vec<_> = model
        .entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Card { text, .. } => Some(text.raw()),
            _ => None,
        })
        .collect();
    assert_eq!(bodies, ["old", "current tick", "independent tick"]);
}

#[test]
fn intrinsic_capture_precedes_an_earlier_focused_owner_without_stealing_focus() {
    let mut registry = Registry::empty();
    registry.register(Counter::new("focused")).unwrap();
    registry.get_mut::<Counter>().unwrap().bindings = &[Binding {
        class: FocusClass::Spoken,
        code: KeyCode::Char('x'),
        modifiers: KeyModifiers::NONE,
    }];
    registry.key(
        FocusClass::Spoken,
        &KeyEvent::new(iocraft::KeyEventKind::Press, KeyCode::Char('x')),
        &core(),
    );
    let mut capture = Counter::new("capture");
    capture.capture = Some(FocusClass::Spoken);
    let capture = registry.register(capture).unwrap();
    assert!(
        registry
            .key(
                FocusClass::Spoken,
                &KeyEvent::new(iocraft::KeyEventKind::Press, KeyCode::Char('q')),
                &core()
            )
            .consumed()
    );
    assert_eq!(shown(&registry), ["focused=0", "capture=1"]);
    registry.unmount(capture);
    assert!(
        registry
            .key(
                FocusClass::Spoken,
                &KeyEvent::new(iocraft::KeyEventKind::Press, KeyCode::Char('q')),
                &core()
            )
            .consumed()
    );
}

#[test]
fn intrinsic_secret_editor_restores_underlying_wizard_without_focus_loss() {
    struct PromptOwner {
        id: &'static str,
        secret: bool,
        open: bool,
        lost: usize,
    }
    impl Component for PromptOwner {
        type Msg = ();
        fn declaration(&self) -> Declaration {
            Declaration {
                id: self.id,
                interests: &[],
                slash: &[],
                bindings: &[],
            }
        }
        fn decode(&self, _: &TopicEvent, _: &CoreView<'_>) -> Option<()> {
            None
        }
        fn update(&mut self, input: Input<'_, ()>, cx: &mut Cx<'_, '_, ()>) {
            match input {
                Input::Message(()) => {
                    self.open = true;
                    if !self.secret {
                        cx.focus(FocusClass::Modal);
                    }
                }
                Input::Submit(_) if self.open => {
                    self.open = false;
                    cx.consume_key();
                }
                Input::Lifecycle(Lifecycle::FocusLost) => {
                    self.open = false;
                    self.lost += 1;
                }
                _ => {}
            }
        }
        fn captures(&self, class: FocusClass) -> bool {
            self.secret && self.open && class == FocusClass::Secret
        }
        fn editor(&self) -> Option<Editor> {
            self.open.then(|| Editor {
                hint: self.id.into(),
                masked: self.secret,
                submit_empty: false,
            })
        }
        fn view(&self, _: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            None
        }
    }
    let mut registry = Registry::empty();
    let wizard = registry
        .register(PromptOwner {
            id: "wizard",
            secret: false,
            open: false,
            lost: 0,
        })
        .unwrap();
    let secret = registry
        .register(PromptOwner {
            id: "secret",
            secret: true,
            open: false,
            lost: 0,
        })
        .unwrap();
    registry.reply(
        LocalReply {
            to: wizard,
            engine_epoch: 0,
            body: Box::new(()),
        },
        &core(),
    );
    registry.reply(
        LocalReply {
            to: secret,
            engine_epoch: 0,
            body: Box::new(()),
        },
        &core(),
    );
    let (class, editor) = registry.editor().unwrap();
    assert_eq!(class, FocusClass::Secret);
    assert!(editor.masked);
    registry.submit("private", &core());
    let (class, editor) = registry.editor().unwrap();
    assert_eq!(class, FocusClass::Modal);
    assert_eq!(editor.hint, "wizard");
    assert!(!editor.masked);
    assert_eq!(registry.get::<PromptOwner>().unwrap().lost, 0);
    registry.submit("continue wizard", &core());
    assert!(registry.editor().is_none());
}

#[test]
fn addressed_delivery_preserves_owner_and_rejects_replaced_engine() {
    let mut registry = Registry::empty();
    registry.register(Counter::new("target")).unwrap();
    let message = |epoch| AddressedMessage {
        owner: std::any::TypeId::of::<Counter>(),
        engine_epoch: epoch,
        body: Box::new(Msg::Add(7)),
    };
    let reply = registry.address(message(0)).unwrap();
    let out = registry.reply(reply, &core());
    assert!(matches!(&out.actions[..], [CoreAction::Interject(text)] if text == "target=7"));
    let reply = registry.address(message(0)).unwrap();
    registry.lifecycle(Lifecycle::EngineChanged, &core());
    assert!(registry.address(message(0)).is_none());
    assert!(registry.reply(reply, &core()).actions.is_empty());
    registry.unmount(registry.token("target"));
    assert!(registry.address(message(1)).is_none());
}
