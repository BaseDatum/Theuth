use super::*;
use crate::components::{
    CoreAction, CoreView, FocusClass, Lifecycle, Outbox, Plain, Surface, View, ViewCx,
};
use crate::topics::TopicEvent;

/// Printer receives original replies before reduction, not appended transcript rows.
pub(crate) enum Output<'a> {
    Event(&'a Model, &'a UiEvent),
    Plain(&'a Plain),
}

/// Build one borrowed core projection while preserving disjoint registry borrows.
macro_rules! core_view {
    ($model:expr, $agent:expr) => {
        CoreView {
            session: $model.session,
            parent: $model.session_parent,
            private_root: $model.private.as_ref().map(|p| p.root),
            project: $model.project.as_deref(),
            inspecting: $model.historical,
            streaming: $model.streaming,
            reasoning: matches!(
                $model.entries.last(),
                Some(Entry::Reasoning { done: false, .. })
            ),
            agent: $agent,
            descendant_event: $agent
                .is_some_and(|event: &AgentEvent| $model.descendant_depth(event).is_some()),
            entries: &$model.entries,
            interactive: $model.components.interactive(),
            session_name: $model.session_name.as_deref(),
            width: $model.width,
            private_members: $model.private.as_ref().map(|p| &p.members),
            members: &$model.agents,
            prompt: $model.prompt_id(),
            prompts: &(&$model.approvals, &$model.asks),
            viewport: $model.viewport,
            terminal_height: $model.terminal_height,
            modal_open: $model.modal_menu() || $model.components.captures(FocusClass::Secret),
            editor: None,
            commands: &[],
            input_focused: $model.input_focused(),
            menu_open: $model.menu.is_some() || $model.components.modal(),
            secret_editor: $model
                .components
                .editor()
                .is_some_and(|(class, _)| class == FocusClass::Secret),
            approval: $model.approval().is_some(),
            awaiting_session: $model.awaiting_session,
            model_id: &$model.model_id,
            effort: $model.effort.as_deref(),
            default_effort: $model.default_effort.as_deref(),
            harness: $model.agent.as_deref(),
            harness_model: $model.harness_model.as_deref(),
            harness_commands: &$model.harness_commands,
            catalog: $model.catalog.as_deref(),
            frame: $model.frame,
            composer_read_only: $model.components.composer_read_only(),
            draft_options: Model::draft_options_ref($model.draft.as_ref(), $model.session),
        }
    };
}

impl Model {
    /// Fold a topic, component reply or residual core event into the UI state.
    pub fn apply(&mut self, event: UiEvent) {
        self.receive(event, &mut |_| {});
    }
    /// Deliver typed input to one registered owner through the core action queue.
    pub fn component_message<C: crate::components::Component>(&mut self, message: C::Msg) {
        let core = core_view!(self, None);
        let out = self.components.send_to::<C>(message, &core);
        self.component_finish(out, &mut |_| {});
    }

    pub(crate) fn receive(&mut self, event: UiEvent, emit: &mut impl FnMut(Output<'_>)) {
        let (residual, out) = match event {
            UiEvent::DraftFailed(error) => {
                self.awaiting_session = false;
                for continuation in std::mem::take(self.pending_session.get_mut()) {
                    self.receive(UiEvent::Component((continuation.fail)(error.clone())), emit);
                }
                return;
            }
            UiEvent::Wire(event) => {
                let residual = crate::topics::residual(&event);
                let core = core_view!(
                    self,
                    match &residual {
                        Some(UiEvent::Agent(event)) => Some(event),
                        _ => None,
                    }
                );
                let out = self.components.wire(&event, &core);
                self.stream_control(&event, emit);
                (residual, out)
            }
            UiEvent::Component(reply) => {
                let core = core_view!(self, None);
                (None, self.components.reply(reply, &core))
            }
            event => {
                let lifecycle = match &event {
                    UiEvent::Engine(_) => Some(Lifecycle::EngineChanged),
                    UiEvent::Error(error) => Some(Lifecycle::CommandFailed(error)),
                    _ => None,
                };
                let out =
                    lifecycle.map_or_else(Outbox::default, |event| self.component_lifecycle(event));
                (Some(event), out)
            }
        };
        for plain in &out.plain {
            emit(Output::Plain(plain));
        }
        if let Some(event) = residual {
            if !out.plain_claimed {
                emit(Output::Event(self, &event));
            }
            let previous_session = self.session;
            self.reduce(event, out.error_claimed);
            if self.session != previous_session {
                let changed = self.component_lifecycle(Lifecycle::SessionChanged);
                self.component_finish(changed, emit);
            }
            if let Some(session) = self.session {
                for continuation in std::mem::take(self.pending_session.get_mut()) {
                    if let Some(commands) = &self.component_commands {
                        let _ = commands.send(Command::Component((continuation.work)(session)));
                    }
                }
            }
        }
        self.component_finish(out, emit);
        self.component_reconcile_core_focus();
    }

    fn component_finish(&mut self, out: Outbox, emit: &mut impl FnMut(Output<'_>)) {
        if out.claimed.is_some_and(|class| {
            matches!(
                class,
                FocusClass::Modal | FocusClass::Secret | FocusClass::Search
            )
        }) {
            self.menu = None;
        }
        for effect in out.effects {
            if let Some(commands) = &self.component_commands {
                let _ = commands.send(Command::Component(effect));
            }
        }
        for action in out.actions {
            match action {
                CoreAction::PickModel(model) => self.pick_model(model),
                CoreAction::SetEffort(effort) => self.set_effort(effort),
                CoreAction::ModelApplied(model) => self.model_id = model,
                CoreAction::EffortApplied(effort) => {
                    self.awaiting_effort = false;
                    self.entries.push(Entry::Info(match &effort {
                        Some(e) => format!("effort: {e}"),
                        None => "effort cleared".to_owned(),
                    }));
                    self.effort = effort;
                }
                CoreAction::AwaitingEffort(pending) => self.awaiting_effort = pending,
                CoreAction::AwaitingSession(pending) => self.awaiting_session = pending,
                CoreAction::Descendants(list) => self.adopt_descendants(list),
                CoreAction::PostTo(message) => {
                    if let Some(reply) = self.components.address(message) {
                        self.receive(UiEvent::Component(reply), emit);
                    }
                }
                CoreAction::SessionCreated(session) => self.receive(UiEvent::SessionCreated(session), emit),
                CoreAction::SessionOpened(open) => self.receive(UiEvent::SessionOpened(open), emit),
                CoreAction::ReplaceEditor { value, caret } => self.pending_input = Some((value, caret)),
                CoreAction::SubmitEditor(value) => self.pending_send = Some(value),
                CoreAction::CancelSession(session) => {
                    if let Some(commands) = &self.component_commands { send(commands, Command::Cancel(session)); }
                }
                CoreAction::EnsureSession(continuation) => {
                    if let Some(session) = self.session {
                        if let Some(commands) = &self.component_commands {
                            let _ = commands.send(Command::Component((continuation.work)(session)));
                        }
                    } else {
                        self.pending_session.get_mut().push(continuation);
                        if !self.awaiting_session {
                            self.awaiting_session = true;
                            if let Some(commands) = &self.component_commands {
                                let _ = commands.send(Command::CreateDraft(self.draft_options().unwrap_or_default()));
                            }
                        }
                    }
                }
                CoreAction::PresentTranscript(build) => {
                    let reply = self.present_transcript(build);
                    self.receive(UiEvent::Component(reply), emit);
                }
                CoreAction::SetReadOnly(read_only) => self.historical = read_only,
                CoreAction::Post(reply) => self.receive(UiEvent::Component(reply), emit),
                CoreAction::EditorCursor(caret) => self.widget_cursor = Some(caret),
                CoreAction::HoldReference(reference) => {
                    let token = self.attach_ref(reference);
                    self.editor_prefixes.push(token);
                }
                CoreAction::Scroll { delta, rows, width } => self.scroll(delta, rows, width),
                CoreAction::EditContext { session, expected_revision, targets } => {
                    if let Some(commands) = &self.component_commands {
                        send(commands, Command::EditContext { session, expected_revision, targets });
                    }
                }
                CoreAction::ContextState { session, revision, editable, reason } => {
                    if self.session == Some(session) {
                        self.context_revision = revision;
                        self.context_editable = editable;
                        if !editable { self.context_reason = reason; }
                    }
                }
                CoreAction::Notice(text) => self.entries.push(Entry::Info(text)),
                CoreAction::Interject(text) => self.interject(Entry::Info(text)),
                CoreAction::InterjectError(text) => self.interject(Entry::Error(text)),
                CoreAction::Error(text) => self.receive(UiEvent::Error(text), emit),
                CoreAction::Reject(text) => self.entries.push(Entry::Error(text)),
                CoreAction::AppendCard(card) => self.entries.push(card.into()),
                CoreAction::InterjectCard(card) => self.interject(card.into()),
                CoreAction::ResumeSession(session) => {
                    if let Some(commands) = self.component_commands.clone() {
                        self.resume(session, &commands);
                    }
                }
                CoreAction::ReplaceCard { group, key, body } => {
                    if let Some(Entry::Card { kind: CardKind::Component { key: current, .. }, text, .. }) =
                        self.entries.iter_mut().rev().find(|entry| matches!(entry,
                            Entry::Card { kind: CardKind::Component { group: old, .. }, .. } if *old == group))
                        && *current == key
                    {
                        **text = markdown::Text::complete(&body);
                    }
                }
            }
        }
    }

    fn component_lifecycle(&mut self, event: Lifecycle<'_>) -> Outbox {
        let core = core_view!(self, None);
        self.components.lifecycle(event, &core)
    }
    pub(crate) fn component_notify(&mut self, event: Lifecycle<'_>) {
        let out = self.component_lifecycle(event);
        self.component_finish(out, &mut |_| {});
    }
    /// Residual modal acquisition displaces, rather than hides, a component surface.
    pub(super) fn component_reconcile_core_focus(&mut self) {
        if self.components.focused()
            && self
                .menu
                .as_ref()
                .is_some_and(|menu| !matches!(menu, Menu::Slash { .. }))
        {
            let core = core_view!(self, None);
            let out = self.components.release_focus(&core);
            self.component_finish(out, &mut |_| {});
        }
    }
    pub(crate) fn mount_components(&mut self, commands: &UnboundedSender<Command>) {
        self.component_commands = Some(commands.clone());
        self.component_notify(Lifecycle::Mount);
    }
    pub(crate) fn component_tick(&mut self, now_ms: u64) {
        self.component_tick_with(now_ms, &mut |_| {});
    }
    pub(crate) fn component_tick_with(&mut self, now_ms: u64, emit: &mut impl FnMut(Output<'_>)) {
        self.component_reconcile_core_focus();
        let core = core_view!(self, None);
        let out = self.components.tick(now_ms, self.frame, &core);
        for plain in &out.plain {
            emit(Output::Plain(plain));
        }
        self.component_finish(out, emit);
    }
    pub(crate) fn component_key(&mut self, class: FocusClass, key: &iocraft::KeyEvent) -> bool {
        self.component_key_snapshot(class, key, None)
    }
    pub(crate) fn component_key_with_editor(
        &mut self,
        class: FocusClass,
        key: &iocraft::KeyEvent,
        text: &str,
        caret: usize,
    ) -> bool {
        self.component_key_snapshot(class, key, Some((text, caret)))
    }
    fn component_key_snapshot(
        &mut self,
        class: FocusClass,
        key: &iocraft::KeyEvent,
        editor: Option<(&str, usize)>,
    ) -> bool {
        self.component_reconcile_core_focus();
        let core = core_view!(self, None);
        let core = CoreView { editor, ..core };
        let out = self.components.key(class, key, &core);
        let consumed = out.consumed();
        self.component_finish(out, &mut |_| {});
        consumed
    }
    pub(crate) fn component_paste(&mut self, text: &str, caret: usize) -> bool {
        self.component_reconcile_core_focus();
        let core = core_view!(self, None);
        let out = self.components.paste(text, caret, &core);
        let consumed = out.consumed();
        self.component_finish(out, &mut |_| {});
        consumed
    }
    pub(crate) fn component_submit(&mut self, text: &str) -> bool {
        self.component_reconcile_core_focus();
        let core = core_view!(self, None);
        let out = self.components.submit(text, &core);
        let consumed = out.consumed();
        self.component_finish(out, &mut |_| {});
        consumed
    }
    pub(super) fn component_slash(&mut self, name: &str, args: &str) -> bool {
        let core = core_view!(self, None);
        let Some(out) = self.components.slash(name, args, &core) else {
            return false;
        };
        self.component_finish(out, &mut |_| {});
        true
    }
    pub(super) fn component_slash_fallback(&mut self, name: &str, args: &str) -> bool {
        let core = core_view!(self, None);
        let Some(out) = self.components.slash_fallback(name, args, &core) else {
            return false;
        };
        self.component_finish(out, &mut |_| {});
        true
    }
    /// Dispatch the existing entry operation with a stable identity, without copying it.
    pub(crate) fn component_entry_action(
        &mut self,
        index: usize,
        operation: crate::components::EntryOperation,
    ) -> bool {
        let Some(key) = self.entries.get(index).and_then(Entry::key) else {
            return false;
        };
        let core = core_view!(self, None);
        let out = self.components.entry_action(key, operation, &core);
        let consumed = out.consumed();
        self.component_finish(out, &mut |_| {});
        consumed
    }
    /// Latest openable entry in the current exchange; transcript order, not registry order.
    pub(crate) fn component_open_latest_entry(&mut self) -> bool {
        let index = self
            .entries
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, entry)| !matches!(entry, Entry::User { .. }))
            .find_map(|(index, entry)| {
                entry
                    .key()
                    .filter(|key| self.components.entry_openable(key))
                    .map(|_| index)
            });
        index.is_some_and(|index| {
            self.component_entry_action(index, crate::components::EntryOperation::Open)
        })
    }
    /// One owner summary at the raw transcript entry's existing row.
    pub(crate) fn entry_summary(&self, entry: &Entry) -> Option<String> {
        let key = match entry {
            Entry::Tool { call_id, .. } | Entry::Pending { call_id, .. } => call_id,
            _ => return None,
        };
        let text = self.component_text(Surface::EntrySummary { key });
        (!text.is_empty()).then_some(text)
    }
    pub(crate) fn component_views(
        &self,
        surface: Surface<'_>,
        width: usize,
        height: usize,
    ) -> Vec<View> {
        let session_badge = |id| self.component_text(Surface::SessionBadge(id));
        let cx = ViewCx {
            core: core_view!(self, None),
            width,
            height,
            frame: self.frame,
            commands: self.component_commands.as_ref(),
            endpoint: None,
            session_badge: Some(&session_badge),
        };
        self.components.views(surface, &cx).collect()
    }
    pub(crate) fn component_text(&self, surface: Surface<'_>) -> String {
        let session_badge = |id| self.component_text(Surface::SessionBadge(id));
        let cx = ViewCx {
            core: core_view!(self, None),
            width: self.width,
            height: 0,
            frame: self.frame,
            commands: self.component_commands.as_ref(),
            endpoint: None,
            session_badge: Some(&session_badge),
        };
        let mut text = String::new();
        for view in self.components.views(surface, &cx) {
            if let View::Text(segment) = view {
                text.push_str(&segment);
            }
        }
        text
    }

    fn stream_control(&mut self, event: &TopicEvent, emit: &mut impl FnMut(Output<'_>)) {
        if !event.is_control() {
            return;
        }
        let value = event.event();
        match value["type"].as_str() {
            Some("PendingPrompts") => {
                // Replace even empty sets; repeat live Requested messages are idempotent.
                if let Some(rows) = value["approvals"].as_array() {
                    self.approvals.clear();
                    for row in rows {
                        if let Ok(request) =
                            <ApprovalRequested as serde::Deserialize>::deserialize(row)
                        {
                            let event = UiEvent::Approval(request);
                            emit(Output::Event(self, &event));
                            self.reduce(event, false);
                        }
                    }
                }
                if let Some(rows) = value["asks"].as_array() {
                    self.asks.clear();
                    for row in rows {
                        if let Ok(request) = <AskRequested as serde::Deserialize>::deserialize(row)
                        {
                            let event = UiEvent::Ask(request);
                            emit(Output::Event(self, &event));
                            self.reduce(event, false);
                        }
                    }
                }

                let out = self.component_lifecycle(Lifecycle::Prompts(value));
                for plain in &out.plain {
                    emit(Output::Plain(plain));
                }
                self.component_finish(out, emit);
            }
            Some("Lagged") => {
                // Never overwrite an inspected historical page or clear the draft.
                if !self.historical {
                    self.refresh_context = self.session.is_some();
                }
                if self.session.is_some() && self.component_commands.is_some() {
                    self.component_notify(Lifecycle::SessionRefreshRequested);
                }
                self.component_notify(Lifecycle::Resync);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[test]
fn component_plain_output_precedes_core_actions_and_errors_keep_global_effects() {
    use crate::components::tests::{Counter, Msg, reply, topic};
    use serde_json::json;
    let mut model = Model::new("model".into(), true);
    let token = model.components.register(Counter::new("counter")).unwrap();
    let mut bytes = Vec::new();
    model.receive(
        UiEvent::Wire(topic("test.counter", 1, json!({"type":"Add","value":4}))),
        &mut |output| {
            let completion_output =
                matches!(&output, Output::Plain(crate::components::Plain::Finished));
            assert!(!crate::print_output(&mut bytes, output));
            assert!(!completion_output);
        },
    );
    assert_eq!(bytes, b"counter: 0 -> 4\n");
    assert!(matches!(&model.entries[..], [Entry::Info(text)] if text == "counter=4"));
    model.compacting = true;
    model
        .components
        .get_mut::<crate::components::costs::Costs>()
        .unwrap()
        .pending = true;
    model
        .components
        .get_mut::<crate::components::link::Link>()
        .unwrap()
        .awaiting = true;
    let mut completed = false;
    model.receive(
        UiEvent::Component(reply(token, 0, Msg::Fail("request failed".into()))),
        &mut |output| {
            completed |= crate::print_output(&mut bytes, output);
        },
    );
    assert!(completed);
    assert!(
        !model.compacting
            && !model
                .components
                .get::<crate::components::costs::Costs>()
                .unwrap()
                .pending
            && !model
                .components
                .get::<crate::components::link::Link>()
                .unwrap()
                .awaiting
    );
    assert!(matches!(model.entries.last(), Some(Entry::Error(text)) if text == "request failed"));
}

#[cfg(test)]
#[test]
fn header_slots_preserve_order_across_core_and_reverse_registered_owners() {
    use crate::components::{Component, Cx, Declaration, HeaderSlot, Input, Registry, ViewCx};
    struct Header {
        slot: HeaderSlot,
        id: &'static str,
    }
    impl Component for Header {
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
        fn update(&mut self, _: Input<'_, ()>, _: &mut Cx<'_, '_, ()>) {}
        fn view(&self, at: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            matches!(at, Surface::Header(slot) if slot == self.slot)
                .then(|| View::Text(format!("  ·  {}", self.id)))
        }
    }
    let mut model = Model::new("nobody/nothing".into(), true);
    model.approvals_off = true;
    model.components = Registry::empty();
    for (slot, id) in [
        (HeaderSlot::Update, "update"),
        (HeaderSlot::Nodes, "nodes"),
        (HeaderSlot::Link, "link"),
        (HeaderSlot::Communication, "communication"),
        (HeaderSlot::Advisor, "advisor"),
        (HeaderSlot::Costs, "costs"),
    ] {
        model.components.register(Header { slot, id }).unwrap();
    }
    let catalog = Catalog::load(
        std::env::temp_dir()
            .join("theuth-tui-no-user-file")
            .as_path(),
    );
    assert_eq!(
        model.header(&catalog).0,
        "nobody/nothing  ·  ctx 0  ·  costs  ·  advisor  ·  approvals off  ·  communication  ·  link  ·  nodes  ·  update"
    );
}

#[cfg(test)]
#[test]
fn modal_replacement_closes_displaced_surface_without_losing_cache() {
    use crate::components::{Component, Cx, Declaration, Input};
    struct Modal {
        id: &'static str,
        open: bool,
        cached: usize,
    }
    impl Component for Modal {
        type Msg = ();
        fn declaration(&self) -> Declaration {
            Declaration {
                id: self.id,
                interests: &[],
                bindings: &[],
                slash: if self.id == "first" {
                    &[("/first", "", "")]
                } else {
                    &[("/second", "", "")]
                },
            }
        }
        fn decode(&self, _: &TopicEvent, _: &CoreView<'_>) -> Option<()> {
            None
        }
        fn update(&mut self, input: Input<'_, ()>, cx: &mut Cx<'_, '_, ()>) {
            match input {
                Input::Slash { .. } => {
                    self.open = true;
                    self.cached += 1;
                    cx.focus(FocusClass::Modal);
                }
                Input::Lifecycle(Lifecycle::FocusLost) => self.open = false,
                Input::Key(key) if key.code == KeyCode::Esc => {
                    self.open = false;
                    cx.close();
                    cx.consume_key();
                }
                _ => {}
            }
        }
        fn view(&self, at: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            (self.open && matches!(at, Surface::Modal)).then(|| View::Text(self.id.into()))
        }
    }
    let mut model = Model::default();
    for id in ["first", "second"] {
        model
            .components
            .register(Modal {
                id,
                open: false,
                cached: 0,
            })
            .unwrap();
    }
    model
        .components
        .register(crate::components::providers_login::ProvidersLogin::default())
        .unwrap();
    model.menu = Some(Menu::Sessions {
        items: Vec::new(),
        cursor: 0,
    });
    model
        .components
        .get_mut::<crate::components::providers_login::ProvidersLogin>()
        .unwrap()
        .prompt = Some(crate::components::providers_login::Prompt::Name);
    model
        .components
        .focus_fixture("providers-login", FocusClass::Modal);
    model.component_slash("/first", "");
    assert!(
        model.menu.is_none()
            && model
                .components
                .get::<crate::components::providers_login::ProvidersLogin>()
                .unwrap()
                .prompt
                .is_none()
    );
    model.component_slash("/second", "");
    assert!(!model.components.get::<Modal>().unwrap().open);
    assert_eq!(model.components.get::<Modal>().unwrap().cached, 1);
    let visible: Vec<_> = model
        .component_views(Surface::Modal, 80, 24)
        .into_iter()
        .filter_map(|view| match view {
            View::Text(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(visible, ["second"]);
    model.component_key(
        FocusClass::Modal,
        &iocraft::KeyEvent::new(iocraft::KeyEventKind::Press, KeyCode::Esc),
    );
    assert!(model.component_views(Surface::Modal, 80, 24).is_empty());
    model.component_slash("/first", "");
    model.menu = Some(Menu::Sessions {
        items: Vec::new(),
        cursor: 0,
    });
    model.component_tick(0);
    assert!(!model.components.focused() && !model.components.get::<Modal>().unwrap().open);
    assert_eq!(model.components.get::<Modal>().unwrap().cached, 2);
    assert!(matches!(model.menu, Some(Menu::Sessions { .. })));
}

impl crate::components::SessionMembers for HashMap<SessionId, AgentInfo> {
    fn member(&self, id: SessionId) -> Option<crate::components::SessionMember<'_>> {
        self.get(&id).map(|info| crate::components::SessionMember {
            name: &info.name,
            project: info.project.as_deref(),
        })
    }
    fn agent_info(&self, id: SessionId) -> Option<&AgentInfo> {
        self.get(&id)
    }
    fn visit<'a>(&'a self, visitor: &mut dyn FnMut(&'a AgentInfo)) {
        for info in self.values() {
            visitor(info);
        }
    }
}

#[test]
fn component_cards_interject_without_rebuilding_rendered_text_or_splitting_stream() {
    use crate::components::{Component, Cx, Declaration, Input, LocalReply, TranscriptCard};
    use std::sync::Arc;
    struct Cards;
    impl Component for Cards {
        type Msg = CoreAction;
        fn declaration(&self) -> Declaration {
            Declaration {
                id: "rendered-cards",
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
    let session = SessionId::new();
    let turn = runtime::TurnId::new();
    model.session = Some(session);
    model.streaming = true;
    model.apply(crate::model::UiEvent::Agent(agent::AgentEvent::TextDelta {
        session,
        turn,
        text: "before ".into(),
    }));
    let token = model.components.register(Cards).unwrap();
    let mut body = markdown::Text::with(markdown::Options {
        width: 31,
        fence: Some(Arc::new(|_, _, width| {
            Some(vec![vec![markdown::Span {
                text: format!("diagram@{width}"),
                style: markdown::Style::default(),
            }]])
        })),
    });
    body.push("```diagram\nsource\n```\n");
    body.finish();
    body.reveal_all();
    model.apply(crate::model::UiEvent::Component(LocalReply {
        to: token,
        engine_epoch: 0,
        body: Box::new(CoreAction::InterjectCard(TranscriptCard {
            entry_key: None,
            group: "test",
            key: uuid::Uuid::new_v4(),
            glyph: "▣",
            color: iocraft::Color::Cyan,
            title: "rendered".into(),
            body,
            expanded: true,
            plain: false,
        })),
    }));
    model.apply(crate::model::UiEvent::Agent(agent::AgentEvent::TextDelta {
        session,
        turn,
        text: "after".into(),
    }));
    let Entry::Card { text, .. } = &model.entries[0] else {
        panic!("interjected card")
    };
    let rendered: String = text
        .view()
        .lines()
        .flat_map(|line| line.iter().map(|span| span.text.as_str()))
        .collect();
    assert_eq!(rendered, "diagram@31");
    assert!(
        matches!(&model.entries[1], Entry::Assistant(text) if text.raw() == "before after" && !text.is_done())
    );
    assert_eq!(model.entries.len(), 2);
    let literal: Entry = TranscriptCard {
        entry_key: None,
        group: "literal",
        key: uuid::Uuid::new_v4(),
        glyph: "⟵",
        color: iocraft::Color::Cyan,
        title: "remote".into(),
        body: markdown::Text::complete("**now**\n# head\nmore"),
        expanded: true,
        plain: true,
    }
    .into();
    assert_eq!(literal.height(80), 7);
}

#[cfg(test)]
#[test]
fn owner_plain_claim_prints_once_without_skipping_core_tail_bookkeeping() {
    use crate::components::{Component, Cx, Declaration, Input, Interest, ViewCx};
    struct HarvestOutput;
    impl Component for HarvestOutput {
        type Msg = (u32, u32);
        fn declaration(&self) -> Declaration {
            Declaration {
                id: "harvest-output",
                interests: &[Interest {
                    topic: "agent.events",
                    version: 1,
                    variants: &["Harvested"],
                }],
                slash: &[],
                bindings: &[],
            }
        }
        fn decode(&self, _: &TopicEvent, core: &CoreView<'_>) -> Option<Self::Msg> {
            match core.agent? {
                AgentEvent::Harvested { added, updated, .. } => Some((*added, *updated)),
                _ => None,
            }
        }
        fn update(&mut self, input: Input<'_, Self::Msg>, cx: &mut Cx<'_, '_, Self::Msg>) {
            if let Input::Message((added, updated)) = input {
                cx.claim_plain();
                if cx.core.reasoning {
                    cx.plain(Plain::Text("\x1b[0m\n".into()));
                }
                cx.plain(Plain::Line(format!("knowledge +{added} ~{updated}")));
            }
        }
        fn view(&self, _: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            None
        }
    }
    let session = SessionId::new();
    let mut model = Model {
        session: Some(session),
        streaming: true,
        ..Model::default()
    };
    model.entries.push(Entry::Reasoning {
        text: "thinking".into(),
        done: false,
    });
    model.components.register(HarvestOutput).unwrap();
    let event = AgentEvent::Harvested {
        session,
        added: 2,
        updated: 3,
    };
    let mut bytes = Vec::new();
    model.receive(
        UiEvent::Wire(TopicEvent::Legacy(Arc::new(
            serde_json::to_value(event).unwrap(),
        ))),
        &mut |output| {
            crate::print_output(&mut bytes, output);
        },
    );
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        "\x1b[0m\nknowledge +2 ~3\n"
    );
    assert!(matches!(
        model.entries[0],
        Entry::Reasoning { done: true, .. }
    ));
    assert!(
        model.streaming,
        "harvesting is detached from turn completion"
    );
}

#[test]
fn wrapper_projection_is_tag_owned_and_shared_by_history_and_live_rows() {
    use crate::components::{Component, Cx, Declaration, Input, Wrapper, WrapperView};
    struct Projector(&'static str);
    impl Component for Projector {
        type Msg = ();
        fn declaration(&self) -> Declaration {
            Declaration {
                id: self.0,
                interests: &[],
                slash: &[],
                bindings: &[],
            }
        }
        fn decode(&self, _: &TopicEvent, _: &CoreView<'_>) -> Option<()> {
            None
        }
        fn update(&mut self, _: Input<'_, ()>, _: &mut Cx<'_, '_, ()>) {}
        fn view(&self, _: Surface<'_>, _: &ViewCx<'_>) -> Option<View> {
            None
        }
        fn wrapper_tags(&self) -> &'static [&'static str] {
            &["message", "user"]
        }
        fn wrapper(&self, row: Wrapper<'_>) -> WrapperView {
            if row.tag == "user" && row.origin.is_none() {
                return WrapperView::Fallback;
            }
            if row.body == "duplicate" {
                return WrapperView::Hidden;
            }
            let from = row
                .origin
                .map(|origin| origin.from)
                .or(row.sender)
                .or_else(|| transcript::attr(row.open, "from=\""))
                .unwrap();
            WrapperView::Card {
                kind: CardKind::Component {
                    group: "projection",
                    key: Uuid::nil(),
                    glyph: "⟵",
                    color: iocraft::Color::Cyan,
                    plain: false,
                },
                title: format!("owner:{from}"),
                body: row.body.to_owned(),
            }
        }
    }
    let mut model = Model::default();
    let token = model.components.register(Projector("projection")).unwrap();
    assert_eq!(
        model.components.register(Projector("ambiguous")),
        Err("duplicate wrapper tag")
    );
    let parsed = injected("<message from=\"parsed\">\none\n</message>\n<message from=\"parsed\">\nduplicate\n</message>\n<job_idle id=\"j4\" quiet=\"5\">\nscreen\n</job_idle>", |row| model.components.wrapper(row)).unwrap();
    assert_eq!(
        parsed
            .iter()
            .map(|(_, title, body)| (title.as_str(), body.as_str()))
            .collect::<Vec<_>>(),
        [("owner:parsed", "one"), ("j4 idle 5s", "screen")]
    );
    let history = from_history(
        HistoryEntry::User {
            text: "history body".into(),
            turn: Some(1),
            context: None,
            vision: None,
            channel: None,
            peer: Some(agent::PeerOrigin {
                id: Uuid::nil(),
                from: "history".into(),
                reply_to: None,
                scope: None,
                contact_mode: None,
                guest: None,
            }),
        },
        &markdown::Options::default(),
        &mut model.components,
    );
    assert!(
        matches!(&history[0], Entry::Card { title, text, .. } if title == "owner:history" && text.raw() == "history body")
    );
    let session = SessionId::new();
    model.session = Some(session);
    model.streaming = true;
    model.apply(UiEvent::Agent(AgentEvent::TextDelta {
        session,
        turn: runtime::TurnId::new(),
        text: "streaming".into(),
    }));
    model.apply(UiEvent::Agent(AgentEvent::MessageDelivered {
        session,
        from: "live".into(),
        text: "live body".into(),
        contact: false,
    }));
    assert!(
        matches!(&model.entries[0], Entry::Card { title, text, .. } if title == "owner:live" && text.raw() == "live body")
    );
    assert!(
        matches!(&model.entries[1], Entry::Assistant(text) if text.raw() == "streaming" && !text.is_done())
    );
    model.components.unmount(token);
    let fallback = injected("<message from=\"unowned\">\noriginal\n</message>", |row| {
        model.components.wrapper(row)
    })
    .unwrap();
    assert_eq!(
        (fallback[0].1.as_str(), fallback[0].2.as_str()),
        ("unowned", "original")
    );
}

impl crate::components::PromptIds for (&VecDeque<ApprovalRequested>, &VecDeque<Ask>) {
    fn contains(&self, id: &str) -> bool {
        let Ok(id) = Uuid::parse_str(id) else {
            return false;
        };
        self.0.iter().any(|request| request.id.0 == id)
            || self.1.iter().any(|ask| ask.req.id.0 == id)
    }
}

#[cfg(test)]
#[tokio::test]
async fn ensure_session_shares_creation_releases_fifo_and_reset_drops_work() {
    use crate::components::{
        execute,
        tests::{Counter, Msg, reply},
    };
    let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let mut model = Model::default();
    let token = model.components.register(Counter::new("ensure")).unwrap();
    model.component_commands = Some(tx);
    model.draft = Some(CreateSessionOptions {
        model: Some("picked/model".into()),
        effort: Some("high".into()),
        ..Default::default()
    });
    for value in [1, 2] {
        model.apply(UiEvent::Component(reply(token, 0, Msg::Ensure(value))));
    }
    assert!(
        matches!(commands.try_recv(), Ok(Command::CreateDraft(options))
        if options.model.as_deref() == Some("picked/model") && options.effort.as_deref() == Some("high"))
    );
    assert!(commands.try_recv().is_err());
    model
        .components
        .release_focus(&crate::components::tests::core());
    let session = SessionId::new();
    model.apply(UiEvent::SessionCreated(session));
    assert_eq!(model.session, Some(session));
    assert!(model.draft.is_none());
    let rt = runtime::Runtime::new(Default::default(), std::env::temp_dir());
    let engine = std::sync::Arc::new(rpc::client::Engine::Local(rpc::client::Local::new(
        rt.clone(),
        jsonrpsee::RpcModule::new,
    )));
    for value in [1, 2] {
        let Command::Component(effect) = commands.try_recv().unwrap() else {
            panic!("owner effect")
        };
        let UiEvent::Component(reply) = execute(effect, engine.clone()).await else {
            panic!("owner reply")
        };
        assert_eq!(reply.to, token);
        model.apply(UiEvent::Component(reply));
        assert!(
            matches!(model.entries.last(), Some(Entry::Info(text)) if text == &format!("ensure={}", if value == 1 { 1 } else { 3 }))
        );
    }
    assert!(commands.try_recv().is_err());
    model.reset();
    model.awaiting_session = true;
    model.apply(UiEvent::Component(reply(token, 0, Msg::Ensure(4))));
    assert!(commands.try_recv().is_err());
    model.apply(UiEvent::SessionCreated(SessionId::new()));
    assert!(matches!(commands.try_recv(), Ok(Command::Component(_))));
    model.reset();
    model.apply(UiEvent::Component(reply(token, 0, Msg::Ensure(8))));
    assert!(matches!(commands.try_recv(), Ok(Command::CreateDraft(_))));
    model.reset();
    model.apply(UiEvent::SessionCreated(SessionId::new()));
    assert!(commands.try_recv().is_err());
    rt.shutdown.cancel();
}

#[cfg(test)]
#[test]
fn ensure_session_failure_delivers_owner_failure_and_discards_queued_work() {
    use crate::components::tests::{Counter, Msg, reply};
    let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let mut model = Model::default();
    let token = model.components.register(Counter::new("ensure")).unwrap();
    model.component_commands = Some(tx);
    model.apply(UiEvent::Component(reply(token, 0, Msg::Ensure(7))));
    assert!(matches!(commands.try_recv(), Ok(Command::CreateDraft(_))));
    model.compacting = true;
    model.apply(UiEvent::DraftFailed("creation refused".into()));
    assert!(!model.awaiting_session && model.pending_session.get_mut().is_empty());
    assert!(!model.compacting);
    assert!(
        matches!(model.entries.last(), Some(Entry::Error(error)) if error == "creation refused")
    );
    model.apply(UiEvent::SessionCreated(SessionId::new()));
    assert!(commands.try_recv().is_err());
}
