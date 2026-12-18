//! Communication switches, peer directory/answers and authenticated transcript cards.
use super::*;
use crate::model::{CardKind, attr, clean, injected, on_off, short, unescape};
use agent::{
    AgentEvent, CommunicationChanged, CommunicationState, PeerDelivered, PeerInfo,
    PeerMessageChanged, PeerMessagePage, PeerPage, PeerReceipt, PeerRecord, PeerScope,
};
use rpc_compose::api::clients::{A2aMessagingApiClient, AgentMessagingApiClient};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Session-scoped communication presentation and bounded legacy echo identities.
#[derive(Default)]
pub(crate) struct Peers {
    pub(crate) communication: Option<CommunicationState>,
    awaiting_communication: bool,
    refresh_communication: bool,
    pub(crate) refresh_peers: bool,
    pub(crate) menu: Option<Menu>,
    pub(crate) prompt: Option<Prompt>,
    peer_shown: VecDeque<String>,
    legacy_echo: bool,
}
#[derive(Debug)]
pub(crate) enum Menu {
    Peers {
        session: SessionId,
        peers: Option<Result<PeerPage, String>>,
        requests: Option<PeerMessagePage>,
        cursor: usize,
    },
}
#[derive(Debug)]
pub(crate) enum Prompt {
    /// `files`: D15 attachments, admitted only when `attach` is [`Attach::Here`].
    PeerAnswer {
        session: SessionId,
        reply_to: Uuid,
        from: String,
        resolve: bool,
        files: Vec<PathBuf>,
        attach: Attach,
    },
}
/// D15: whether the answering chat lives on this machine, where the egress gate can open a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attach {
    /// Not read yet.
    Unknown,
    /// This machine owns the chat.
    Here,
    /// The owning machine's name (its short id when the mesh does not name it).
    On(String),
}
/// Exact owner request carried into the effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Read the selected session or global default.
    GetCommunication(Option<SessionId>),
    /// Change a switch, then read the original view.
    SetCommunication {
        /// None selects the persisted global switch.
        session: Option<SessionId>,
        /// Requested switch value.
        enabled: bool,
        /// View through which a global change is read back.
        view: Option<SessionId>,
    },
    /// Change a root's routing scope and optional alias.
    SetPeerScope {
        /// Selected root.
        root: SessionId,
        /// Exact requested scope.
        scope: PeerScope,
        /// None keeps the existing alias.
        alias: Option<String>,
    },
    /// Read the permitted directory, retaining a disabled reason as a page error.
    ListPeers(SessionId),
    /// Read exact pending message ids.
    ListPeerRequests(SessionId),
    /// Answer or resolve one exact request.
    AnswerPeerRequest {
        /// Session on whose behalf the human acts.
        session: SessionId,
        /// Durable request id, never parsed from a short label.
        reply_to: Uuid,
        /// Human answer.
        text: String,
        /// D15: absolute paths attached on the chat's machine.
        files: Vec<PathBuf>,
    },
    /// D15: where the answering chat lives.
    ChatOwner(SessionId),
    /// Inspect network listener, peers and exports.
    A2aStatus,
    /// Validate and atomically reload network configuration.
    ReloadA2a,
}
pub(crate) enum Msg {
    Communication(CommunicationState),
    Peers(SessionId, Result<PeerPage, String>),
    PeerRequests(SessionId, PeerMessagePage),
    PeerAnswered(PeerReceipt),
    Owner(SessionId, Attach),
    A2a(a2a::A2aStatus),
    CommunicationChanged,
    PeerMessageChanged(PeerMessageChanged),
    PeerDelivered(PeerDelivered),
    A2aChanged,
    Agent,
    Failed(String),
}
impl Peers {
    fn request(&self, request: Request, cx: &mut Cx<'_, '_, Msg>) {
        cx.spawn_request(Lane::Concurrent, request, |api, request| async move {
            let result = async {
                Ok(match request {
                    Request::GetCommunication(session) => Msg::Communication(
                        api.get_communication(session)
                            .await
                            .map_err(crate::reason)?,
                    ),
                    Request::SetCommunication {
                        session,
                        enabled,
                        view,
                    } => {
                        let state = api
                            .set_communication(session, enabled)
                            .await
                            .map_err(crate::reason)?;
                        Msg::Communication(if session == view {
                            state
                        } else {
                            api.get_communication(view).await.map_err(crate::reason)?
                        })
                    }
                    Request::SetPeerScope { root, scope, alias } => Msg::Communication(
                        api.set_peer_scope(root, scope, alias)
                            .await
                            .map_err(crate::reason)?,
                    ),
                    Request::ListPeers(session) => Msg::Peers(
                        session,
                        api.list_peers(session, None, None, None)
                            .await
                            .map_err(crate::reason),
                    ),
                    Request::ListPeerRequests(session) => Msg::PeerRequests(
                        session,
                        api.list_peer_messages(session, None, None, true)
                            .await
                            .map_err(crate::reason)?,
                    ),
                    // D15: `files` is the optional 4th parameter, sent only when non-empty.
                    Request::AnswerPeerRequest {
                        session,
                        reply_to,
                        text,
                        files,
                    } => Msg::PeerAnswered(
                        api.answer_peer_request(
                            session,
                            reply_to,
                            text,
                            (!files.is_empty()).then_some(files),
                        )
                        .await
                        .map_err(crate::reason)?,
                    ),
                    Request::ChatOwner(session) => {
                        use rpc_compose::api::clients::{AgentSessionsApiClient, NetworkApiClient};
                        let attach = match api
                            .list_sessions()
                            .await
                            .map_err(crate::reason)?
                            .into_iter()
                            .find(|s| s.id == session)
                        {
                            None => Attach::Unknown,
                            Some(s) if s.here => Attach::Here,
                            Some(s) => Attach::On(
                                api.mesh_status()
                                    .await
                                    .ok()
                                    .and_then(|mesh| {
                                        mesh.peers
                                            .into_iter()
                                            .find(|p| p.id.0 == s.owner)
                                            .map(|p| clean(&p.name))
                                    })
                                    .unwrap_or_else(|| crate::model::engine_chip(&s.owner)),
                            ),
                        };
                        Msg::Owner(session, attach)
                    }
                    Request::A2aStatus => Msg::A2a(api.a2a_status().await.map_err(crate::reason)?),
                    Request::ReloadA2a => Msg::A2a(api.reload_a2a().await.map_err(crate::reason)?),
                })
            }
            .await;
            result.unwrap_or_else(Msg::Failed)
        });
    }
    fn set_communication(&mut self, state: CommunicationState) -> bool {
        if self
            .communication
            .as_ref()
            .is_some_and(|old| old.session == state.session && old.revision > state.revision)
        {
            return false;
        }
        self.communication = Some(state);
        true
    }
    fn communication_cmd(&mut self, arg: &str, cx: &mut Cx<'_, '_, Msg>) {
        let mut words = arg.split_whitespace();
        let enabled = match words.next() {
            None => {
                self.awaiting_communication = true;
                self.request(Request::GetCommunication(cx.core.session), cx);
                return;
            }
            Some("on") => true,
            Some("off") => false,
            Some(word) => {
                cx.core(CoreAction::Reject(format!(
                    "/communication: expected on|off, got {word:?}"
                )));
                return;
            }
        };
        let session = match words.next() {
            Some("always") => None,
            None => {
                match cx.core.session {
                    Some(session) => Some(session),
                    None => {
                        cx.core(CoreAction::Reject("no session yet: send a message first, or use `/communication on always`".into()));
                        return;
                    }
                }
            }
            Some(word) => {
                cx.core(CoreAction::Reject(format!(
                    "/communication: expected `always`, got {word:?}"
                )));
                return;
            }
        };
        self.awaiting_communication = true;
        self.request(
            Request::SetCommunication {
                session,
                enabled,
                view: cx.core.session,
            },
            cx,
        );
    }
    fn peers_cmd(&mut self, arg: &str, cx: &mut Cx<'_, '_, Msg>) {
        let Some(session) = cx.core.session else {
            cx.core(CoreAction::Notice(
                "no session — `/communication` shows the global default".into(),
            ));
            return;
        };
        let mut words = arg.split_whitespace();
        match words.next() {
            None => {
                self.menu = Some(Menu::Peers {
                    session,
                    peers: None,
                    requests: None,
                    cursor: 0,
                });
                self.prompt = None;
                cx.focus(FocusClass::Modal);
                self.request(Request::ListPeers(session), cx);
                self.request(Request::ListPeerRequests(session), cx);
            }
            Some("scope") => {
                let scope = match words.next().map(str::parse::<PeerScope>) {
                    Some(Ok(scope)) => scope,
                    _ => {
                        cx.core(CoreAction::Reject(
                            "usage: /peers scope owner|isolated [alias]".into(),
                        ));
                        return;
                    }
                };
                if cx.core.parent.is_some() {
                    cx.core(CoreAction::Reject("scope belongs to the root session: `/parent` up to it, then `/peers scope …`".into()));
                    return;
                }
                let alias = words.collect::<Vec<_>>().join(" ");
                self.awaiting_communication = true;
                self.request(
                    Request::SetPeerScope {
                        root: session,
                        scope,
                        alias: (!alias.is_empty()).then_some(alias),
                    },
                    cx,
                );
            }
            Some(_) => cx.core(CoreAction::Reject(
                "usage: /peers [scope owner|isolated [alias]]".into(),
            )),
        }
    }
    /// Effective state and blocker, followed by unchanged menu keys.
    pub fn peers_title(&self) -> String {
        let state = match &self.communication {
            None => "communication: …".to_owned(),
            Some(state) => communication_lines(state).remove(0),
        };
        format!("peers · {state}   ⏎ open  i inspect  a answer  r refresh  esc")
    }
    /// Directory, separator, then exact pending requests in durable page order.
    pub fn peers_rows(&self) -> Vec<PeerRow<'_>> {
        let Some(Menu::Peers {
            peers, requests, ..
        }) = &self.menu
        else {
            return Vec::new();
        };
        let mut rows = match peers {
            None => vec![PeerRow::Note("loading peers…".into())],
            Some(Err(error)) => vec![PeerRow::Note(format!("no peers · {error}"))],
            Some(Ok(page)) => {
                let mut rows = if page.peers.is_empty() {
                    vec![PeerRow::Note("no peers this session may address".into())]
                } else {
                    page.peers.iter().map(PeerRow::Peer).collect()
                };
                rows.extend(partial_line(&page.partial).map(PeerRow::Note));
                rows
            }
        };
        rows.push(PeerRow::Sep);
        match requests {
            None => rows.push(PeerRow::Note("loading pending requests…".into())),
            Some(page) => {
                let pending: Vec<_> = page
                    .messages
                    .iter()
                    .filter_map(|record| {
                        let id = record.receipt.id;
                        if page.awaiting_answer.contains(&id) {
                            Some(PeerRow::Request(record, false))
                        } else if page.awaiting_reply.contains(&id) {
                            Some(PeerRow::Request(record, true))
                        } else {
                            None
                        }
                    })
                    .collect();
                if pending.is_empty() {
                    rows.push(PeerRow::Note(
                        "no requests await a human (a restart clears live waits)".into(),
                    ));
                } else {
                    rows.extend(pending);
                }
            }
        }
        rows
    }
    fn key(&mut self, code: KeyCode, cx: &mut Cx<'_, '_, Msg>) {
        if self.prompt.is_some() {
            if code == KeyCode::Esc {
                self.prompt = None;
                cx.close();
                cx.consume_key();
                cx.core(CoreAction::Notice("peers: answer cancelled".into()));
            }
            return;
        }
        #[expect(
            clippy::large_enum_variant,
            reason = "This synchronous local action moves the card without allocating."
        )]
        enum Act {
            Move(usize),
            Open(SessionId),
            Inspect(TranscriptCard),
            Answer(Prompt),
            Refresh,
            Note(&'static str),
            Close,
            Nothing,
        }
        let Some(Menu::Peers {
            session, cursor, ..
        }) = &self.menu
        else {
            return;
        };
        let session = *session;
        let rows = self.peers_rows();
        let last = rows.len().saturating_sub(1);
        let cursor = (*cursor).min(last);
        let step = |to: usize, dir: isize| match rows.get(to) {
            Some(PeerRow::Sep) => to.saturating_add_signed(dir).min(last),
            _ => to,
        };
        let act = match (code, rows.get(cursor)) {
            (KeyCode::Up, _) => Act::Move(step(cursor.saturating_sub(1), -1)),
            (KeyCode::Down, _) => Act::Move(step((cursor + 1).min(last), 1)),
            (KeyCode::Esc, _) => Act::Close,
            (KeyCode::Char('r'), _) => Act::Refresh,
            (KeyCode::Enter, Some(PeerRow::Peer(peer))) => {
                match agent::communication::PeerAddress::local(&peer.address) {
                    Some(id) => Act::Open(id),
                    None => Act::Note("remote peer: no transcript here (/a2a shows its status)"),
                }
            }
            (KeyCode::Enter | KeyCode::Char('i'), Some(PeerRow::Request(record, resolve))) => {
                Act::Inspect(request_card(record, *resolve))
            }
            (KeyCode::Char('a'), Some(PeerRow::Request(record, resolve))) => {
                Act::Answer(Prompt::PeerAnswer {
                    session,
                    reply_to: record.receipt.id,
                    from: if *resolve {
                        record.receipt.to.clone()
                    } else {
                        record.from.clone()
                    },
                    resolve: *resolve,
                    files: Vec::new(),
                    attach: Attach::Unknown,
                })
            }
            _ => Act::Nothing,
        };
        cx.consume_key();
        let Some(Menu::Peers {
            cursor: current, ..
        }) = &mut self.menu
        else {
            return;
        };
        *current = cursor;
        match act {
            Act::Move(to) => *current = to,
            Act::Open(id) => {
                self.menu = None;
                cx.close();
                cx.core(CoreAction::ResumeSession(id));
            }
            Act::Inspect(card) => {
                self.menu = None;
                cx.close();
                cx.core(CoreAction::AppendCard(card));
            }
            Act::Answer(prompt) => {
                self.menu = None;
                self.prompt = Some(prompt);
                self.request(Request::ChatOwner(session), cx);
            }
            Act::Refresh => {
                self.request(Request::ListPeers(session), cx);
                self.request(Request::ListPeerRequests(session), cx);
            }
            Act::Note(note) => cx.core(CoreAction::Notice(note.into())),
            Act::Close => {
                self.menu = None;
                cx.close();
            }
            Act::Nothing => {}
        }
    }
    fn message(&mut self, message: Msg, cx: &mut Cx<'_, '_, Msg>) {
        if !matches!(&message, Msg::Agent | Msg::Failed(_)) && cx.core.reasoning {
            cx.plain(Plain::Text("\x1b[0m\n".into()));
        }
        match message {
            Msg::Failed(error) => cx.error(error),
            Msg::Communication(state) => {
                for line in communication_lines(&state) {
                    cx.plain(Plain::Line(line));
                }
                if state.session != cx.core.session {
                    return;
                }
                let print = std::mem::take(&mut self.awaiting_communication);
                if self.set_communication(state) && print {
                    for line in communication_lines(self.communication.as_ref().expect("just set"))
                    {
                        cx.core(CoreAction::Notice(line));
                    }
                }
            }
            Msg::Peers(session, page) => {
                match &page {
                    Err(error) => cx.plain(Plain::Line(format!("no peers · {error}"))),
                    Ok(page) => {
                        if page.peers.is_empty() {
                            cx.plain(Plain::Line("no peers this session may address".into()));
                        }
                        for peer in &page.peers {
                            cx.plain(Plain::Line(PeerRow::Peer(peer).line()));
                        }
                        if let Some(line) = partial_line(&page.partial) {
                            cx.plain(Plain::Line(line));
                        }
                    }
                }
                if let Some(Menu::Peers {
                    session: current,
                    peers,
                    ..
                }) = &mut self.menu
                    && *current == session
                {
                    *peers = Some(page);
                }
            }
            Msg::PeerRequests(session, page) => {
                let mut any = false;
                for record in &page.messages {
                    let id = record.receipt.id;
                    let side = if page.awaiting_answer.contains(&id) {
                        format!("from {} · awaiting your answer", record.from)
                    } else if page.awaiting_reply.contains(&id) {
                        format!("to {} · awaiting their reply", record.receipt.to)
                    } else {
                        continue;
                    };
                    any = true;
                    cx.plain(Plain::Line(format!(
                        "{id}  {side}  {}",
                        record.text.lines().next().unwrap_or_default()
                    )));
                }
                if !any {
                    cx.plain(Plain::Line(
                        "no requests await a human (a restart clears live waits)".into(),
                    ));
                }
                if let Some(Menu::Peers {
                    session: current,
                    requests,
                    ..
                }) = &mut self.menu
                    && *current == session
                {
                    *requests = Some(page);
                }
            }
            Msg::PeerAnswered(receipt) => {
                let line = |id| {
                    format!(
                        "peers: {id} answered → {}{}{}",
                        receipt.state.as_str(),
                        receipt
                            .answered_by
                            .as_deref()
                            .map_or_else(String::new, |by| format!(" · by {by}")),
                        receipt
                            .error
                            .as_deref()
                            .map_or_else(String::new, |error| format!(" · {error}"))
                    )
                };
                let id = receipt.reply_to.unwrap_or(receipt.id);
                cx.plain(Plain::Line(line(id.to_string())));
                cx.core(CoreAction::Notice(line(short_uuid(id))));
            }
            Msg::Owner(session, owner) => {
                if let Some(Prompt::PeerAnswer {
                    session: current,
                    attach,
                    ..
                }) = &mut self.prompt
                    && *current == session
                {
                    *attach = owner;
                }
            }
            Msg::A2a(status) => {
                for line in a2a_lines(&status) {
                    cx.plain(Plain::Line(line.clone()));
                    cx.core(CoreAction::Notice(line));
                }
            }
            Msg::CommunicationChanged | Msg::A2aChanged => {
                self.refresh_communication = true;
                self.refresh_peers |= self.menu.is_some();
            }
            Msg::PeerMessageChanged(event) => {
                self.refresh_peers |= matches!(&self.menu, Some(Menu::Peers { session, .. }) if *session == event.session);
            }
            Msg::PeerDelivered(event) => {
                cx.plain(Plain::Line(format!(
                    "⟵ {} · {}{}: {}…",
                    event.origin.from,
                    event.origin.id,
                    event
                        .origin
                        .reply_to
                        .map_or_else(String::new, |id| format!(" · reply to {id}")),
                    event.text.lines().next().unwrap_or_default()
                )));
                if cx.core.session == Some(event.session) {
                    if self.peer_shown.len() == 8 {
                        self.peer_shown.pop_front();
                    }
                    self.peer_shown.push_back(event.text.clone());
                    cx.core(CoreAction::InterjectCard(peer_card(
                        WrapperOrigin {
                            id: event.origin.id,
                            from: &event.origin.from,
                            reply_to: event.origin.reply_to,
                            full: event.origin.contact_mode == Some(agent::ShareMode::Full),
                        },
                        event.text,
                        "",
                    )));
                    // 199: the message's files follow it as their own lines (`ContactFileChanged` moves them on).
                    for file in &event.files {
                        cx.core(CoreAction::InterjectCard(
                            super::files::Line::from(file).card(false, "file"),
                        ));
                    }
                }
            }
            Msg::Agent => {
                self.legacy_echo = false;
                if let Some(AgentEvent::MessageDelivered {
                    session,
                    from,
                    text,
                    ..
                }) = cx.core.agent
                    && cx.core.session == Some(*session)
                    && !from.starts_with("job ")
                    && let Some(at) = self.peer_shown.iter().position(|shown| shown == text)
                {
                    self.peer_shown.remove(at);
                    self.legacy_echo = true;
                }
            }
        }
    }
}
impl Component for Peers {
    type Msg = Msg;
    fn declaration(&self) -> Declaration {
        Declaration {
            id: "peers",
            interests: &[
                Interest {
                    topic: "agent.communication",
                    version: 1,
                    variants: &[],
                },
                Interest {
                    topic: "agent.peer-message",
                    version: 1,
                    variants: &[],
                },
                Interest {
                    topic: "agent.peer-delivered",
                    version: 1,
                    variants: &[],
                },
                Interest {
                    topic: "a2a.changed",
                    version: 1,
                    variants: &[],
                },
                Interest {
                    topic: "agent.events",
                    version: 1,
                    variants: &["MessageDelivered"],
                },
            ],
            slash: &[
                (
                    "/communication",
                    "[on|off] [always]",
                    "agent-to-agent communication: status with its exact blocker; `always` persists the global switch",
                ),
                (
                    "/peers",
                    "[scope owner|isolated [alias]]",
                    "peers this session may address and requests awaiting a human (picker: ⏎ opens, i inspects, a answers)",
                ),
                (
                    "/a2a",
                    "[reload]",
                    "network (A2A) status: listener, configured peers and exports; reload swaps peers.yaml",
                ),
            ],
            bindings: &[],
        }
    }
    fn decode(&self, event: &TopicEvent, core: &CoreView<'_>) -> Option<Msg> {
        if event.topic().is_some() && event.version() != Some(1) {
            return None;
        }
        if matches!(event.topic(), Some("agent.events") | None)
            && matches!(core.agent, Some(AgentEvent::MessageDelivered { .. }))
        {
            return Some(Msg::Agent);
        }
        match (event.topic(), event.event()["type"].as_str()) {
            (Some("agent.communication"), _) | (None, Some("CommunicationChanged")) => {
                CommunicationChanged::deserialize(event.event())
                    .ok()
                    .map(|_| Msg::CommunicationChanged)
            }
            (Some("agent.peer-message"), _) | (None, Some("PeerMessageChanged")) => {
                PeerMessageChanged::deserialize(event.event())
                    .ok()
                    .map(Msg::PeerMessageChanged)
            }
            (Some("agent.peer-delivered"), _) | (None, Some("PeerDelivered")) => {
                PeerDelivered::deserialize(event.event())
                    .ok()
                    .map(Msg::PeerDelivered)
            }
            (Some("a2a.changed"), _) | (None, Some("A2aChanged")) => {
                a2a::A2aChanged::deserialize(event.event())
                    .ok()
                    .map(|_| Msg::A2aChanged)
            }
            _ => None,
        }
    }
    fn update(&mut self, input: Input<'_, Msg>, cx: &mut Cx<'_, '_, Msg>) {
        match input {
            Input::Slash {
                name: "/communication",
                args,
            } => self.communication_cmd(args, cx),
            Input::Slash {
                name: "/peers",
                args,
            } => self.peers_cmd(args, cx),
            Input::Slash { name: "/a2a", args } => match args {
                "" => self.request(Request::A2aStatus, cx),
                "reload" => self.request(Request::ReloadA2a, cx),
                _ => cx.core(CoreAction::Reject("usage: /a2a [reload]".into())),
            },
            Input::Key(key) => self.key(key.code, cx),
            Input::Submit(line) => {
                if let Some(Prompt::PeerAnswer { files, attach, .. }) = &mut self.prompt {
                    cx.consume_key();
                    // D15: `+<absolute path>` attaches a file, only where the chat lives.
                    if let Some(path) = line.strip_prefix('+').map(str::trim) {
                        let note = match attach {
                            Attach::Here if Path::new(path).is_absolute() => {
                                files.push(path.into());
                                format!("peers: attached {path} ({} files)", files.len())
                            }
                            Attach::Here => format!("files: {path} is not an absolute path"),
                            Attach::On(machine) => format!("attach on {machine}"),
                            Attach::Unknown => {
                                "attach: this chat's machine is not known yet".to_owned()
                            }
                        };
                        cx.core(CoreAction::Notice(note));
                        return;
                    }
                    let Some(Prompt::PeerAnswer {
                        session,
                        reply_to,
                        files,
                        ..
                    }) = self.prompt.take()
                    else {
                        return;
                    };
                    cx.close();
                    self.request(
                        Request::AnswerPeerRequest {
                            session,
                            reply_to,
                            text: line.to_owned(),
                            files,
                        },
                        cx,
                    );
                }
            }
            Input::Message(message) => self.message(message, cx),
            Input::Tick { .. } => {
                if std::mem::take(&mut self.refresh_communication) && cx.core.interactive {
                    self.request(Request::GetCommunication(cx.core.session), cx);
                }
                if std::mem::take(&mut self.refresh_peers)
                    && cx.core.interactive
                    && let Some(Menu::Peers { session, .. }) = &self.menu
                {
                    let session = *session;
                    self.request(Request::ListPeers(session), cx);
                    self.request(Request::ListPeerRequests(session), cx);
                }
            }
            Input::Lifecycle(Lifecycle::Mount) if cx.core.interactive => {
                self.request(Request::GetCommunication(None), cx)
            }
            Input::Lifecycle(Lifecycle::SessionReset) => {
                *self = Self::default();
                self.refresh_communication = true;
            }
            Input::Lifecycle(
                Lifecycle::SessionChanged | Lifecycle::EngineChanged | Lifecycle::Resync,
            ) => self.refresh_communication = true,
            Input::Lifecycle(Lifecycle::History(loaded)) => {
                if let Some(state) = &loaded.communication {
                    self.set_communication(state.clone());
                }
            }
            Input::Lifecycle(Lifecycle::FocusLost) => {
                self.menu = None;
                self.prompt = None;
            }
            _ => {}
        }
    }
    fn wrapper_tags(&self) -> &'static [&'static str] {
        &["message", "subagent_result", "user"]
    }
    fn wrapper(&self, row: Wrapper<'_>) -> WrapperView {
        if row.tag == "user" {
            if let Some(origin) = row.origin {
                let (facts, words) = contact_row(row.body).unwrap_or_else(|| {
                    let words = injected(row.body, |row| Some(project_xml(row)))
                        .and_then(|cards| cards.into_iter().next())
                        .map_or_else(|| row.body.to_owned(), |(_, _, body)| body);
                    (String::new(), words)
                });
                let title = peer_title(origin, &facts);
                return WrapperView::Card {
                    kind: kind(if origin.full { "" } else { title.as_str() }),
                    title,
                    body: words,
                };
            }
            return if row.live && contact_row(row.body).is_some() {
                WrapperView::Hidden
            } else {
                WrapperView::Fallback
            };
        }
        if let Some(sender) = row.sender {
            if sender.starts_with("job ") {
                return WrapperView::Fallback;
            }
            return if self.legacy_echo {
                WrapperView::Hidden
            } else {
                WrapperView::Card {
                    kind: kind(sender),
                    title: sender.to_owned(),
                    body: row.body.to_owned(),
                }
            };
        }
        project_xml(row)
    }
    fn editor(&self) -> Option<Editor> {
        let Prompt::PeerAnswer {
            reply_to,
            from,
            resolve,
            files,
            attach,
            ..
        } = self.prompt.as_ref()?;
        let attach = match attach {
            Attach::Unknown => String::new(),
            Attach::Here if files.is_empty() => "  · +<path> attaches".to_owned(),
            Attach::Here => format!("  · +<path> attaches ({} attached)", files.len()),
            Attach::On(machine) => format!("  · attach on {machine}"),
        };
        Some(Editor {
            hint: format!(
                "peers  {} {} · {}  answer{attach}  (esc cancel)",
                if *resolve {
                    "resolve own wait on"
                } else {
                    "answer for this session to"
                },
                short_uuid(*reply_to),
                from
            ),
            masked: false,
            submit_empty: false,
        })
    }
    fn view(&self, at: Surface<'_>, cx: &ViewCx<'_>) -> Option<View> {
        match at {
            Surface::Header(HeaderSlot::Communication) => {
                self.communication.as_ref().map(|state| {
                    View::Text(
                        if state.effective {
                            "  ·  communication on"
                        } else {
                            "  ·  communication off"
                        }
                        .into(),
                    )
                })
            }
            Surface::Modal => {
                let Some(Menu::Peers { cursor, .. }) = self.menu else {
                    return None;
                };
                Some(View::IntrinsicElement {
                    element: crate::ui::menu_view(
                        self.peers_title(),
                        self.peers_rows().iter().map(PeerRow::line).collect(),
                        cursor,
                        cx.width as u16,
                        cx.height as u16,
                        false,
                    ),
                    rows: 0,
                    replace: false,
                })
            }
            _ => None,
        }
    }
    fn wake(&self) -> Option<u64> {
        (self.refresh_communication || self.refresh_peers).then_some(0)
    }
}
fn project_xml(row: Wrapper<'_>) -> WrapperView {
    let key = match row.tag {
        "message" => "from=\"",
        "subagent_result" => "name=\"",
        _ => return WrapperView::Fallback,
    };
    let Some(from) = attr(row.open, key) else {
        return WrapperView::Fallback;
    };
    WrapperView::Card {
        kind: kind(from),
        title: from.to_owned(),
        body: row.body.to_owned(),
    }
}
/// Neutral peer-card metadata; outside senders request literal text at both layout and paint.
pub(crate) fn kind(title: &str) -> CardKind {
    let mut kind = CardKind::Component {
        group: "peer",
        key: Uuid::nil(),
        glyph: "⟵",
        color: crate::ui::FAIENCE,
        plain: false,
    };
    let literal = outside_card(kind, title);
    if let CardKind::Component { plain, .. } = &mut kind {
        *plain = literal;
    }
    kind
}
/// First eight hex digits of a message id: enough to tell rows apart in a
/// menu; the exact id travels in the command, never re-parsed from this.
pub(super) fn short_uuid(id: Uuid) -> String {
    id.simple().to_string()[..8].to_owned()
}

/// The peer card of a consumed exchange (live `PeerDelivered` or replayed
/// `HistoryEntry::User { peer }`): titled by its authenticated origin, then
/// `facts` (a contact row's, [`contact_row`]).
fn peer_title(origin: WrapperOrigin<'_>, facts: &str) -> String {
    let mut title = format!("{} · {}", origin.from, short_uuid(origin.id));
    if let Some(r) = origin.reply_to {
        title.push_str(&format!(" · reply to {}", short_uuid(r)));
    }
    title.push_str(facts);
    // The sender address and a contact's facts are remote text.
    clean(&title).replace(['\n', '\t'], " ")
}

fn peer_card(origin: WrapperOrigin<'_>, body: String, facts: &str) -> TranscriptCard {
    let title = peer_title(origin, facts);
    TranscriptCard {
        entry_key: None,
        group: "peer",
        key: origin.id,
        glyph: "⟵",
        color: crate::ui::FAIENCE,
        plain: !origin.full && outside_card(kind(""), &title),
        title,
        body: markdown::Text::complete(&body),
        expanded: false,
    }
}

/// 183 §11.5/§11.6: a peer row a contact wrapper opened, as `(facts, words)`:
/// the lone `<contact_message>`'s words (the LAST close ends it, so a close
/// inside the words stays theirs; the harness note is the model's), or the
/// `<message>` after an inbox's `<contact_inbox/>` notice. `facts` is the
/// header tail: ` · bob on <machine> via <export> · read-only`.
pub(super) fn contact_row(text: &str) -> Option<(String, String)> {
    // 199: `<message_file …/>` placeholders after a `<message>` are skipped by `injected` and drawn
    // as their own lines by `components/files.rs`; notice rows never reach a contact row.
    let text = text.trim();
    let (open, words) = if let Some(rest) = text.strip_prefix("<contact_message ") {
        let (open, body) = rest.strip_suffix("</contact_message>")?.split_once('>')?;
        let body = body.strip_prefix('\n').unwrap_or(body);
        let body = match body.split_once('\n') {
            Some((note, words)) if note.starts_with("This message comes from ") => words,
            _ => body,
        };
        (open, body.trim_end().to_owned())
    } else {
        let (open, rest) = text.strip_prefix("<contact_inbox ")?.split_once("/>")?;
        let rest = rest.trim_start();
        let rest = match rest.split_once('\n') {
            Some((note, rest)) if note.starts_with("Messages in this session come from ") => rest,
            _ => rest,
        };
        let mut cards = injected(rest, |row| Some(project_xml(row)))?;
        match cards.pop() {
            Some((CardKind::Component { group: "peer", .. }, _, words)) if cards.is_empty() => {
                (open, words)
            }
            _ => return None,
        }
    };
    let cap = match attr(open, "cap=\"").unwrap_or_default() {
        "read_only" => "read-only".to_owned(),
        "mutating" => "can make changes".to_owned(),
        other => unescape(other),
    };
    // Each part only when the wrapper names it, as the web header does.
    let mut facts = String::new();
    for (lead, key) in [
        ("", "contact=\""),
        ("on ", "machine=\""),
        ("via ", "export=\""),
    ] {
        let v = unescape(attr(open, key).unwrap_or_default());
        if !v.is_empty() {
            facts.push_str(if facts.is_empty() { " · " } else { " " });
            facts.push_str(lead);
            facts.push_str(&v);
        }
    }
    if !cap.is_empty() {
        facts.push_str(" · ");
        facts.push_str(&cap);
    }
    Some((facts, words))
}
/// 183: an outside agent's card (a `contact:` / `peer:` sender, the web's
/// `isOutside`): its words draw as plain text, never Markdown, no live links.
/// A peer card's title opens with the sender's address.
pub(crate) fn outside_card(kind: CardKind, title: &str) -> bool {
    matches!(kind, CardKind::Component { group: "peer", .. })
        && (title.starts_with("contact:") || title.starts_with("peer:"))
}

/// The inspector card of one pending request (`/peers` `i`): every durable
/// field above the body, expanded so it reads at once.
fn request_card(r: &PeerRecord, resolve: bool) -> TranscriptCard {
    let rc = &r.receipt;
    let mut meta = vec![
        format!("id: {}", rc.id),
        format!("from: {}", r.from),
        format!("to: {}", rc.to),
        format!("state: {}", rc.state.as_str()),
        format!(
            "created: {}",
            r.created_at
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
        ),
        if resolve {
            "pending: this session sent it and is blocked on the reply — `a` resolves its wait with your text".to_owned()
        } else {
            "pending: the sender awaits this session's answer — `a` answers on its behalf"
                .to_owned()
        },
    ];
    if let Some(rt) = rc.reply_to {
        meta.push(format!("reply_to: {rt}"));
    }
    if let Some(s) = r.request_scope {
        meta.push(format!("request scope: {s}"));
    }
    if let Some(e) = &rc.error {
        meta.push(format!("error: {e}"));
    }
    TranscriptCard {
        entry_key: None,
        group: "peer",
        key: rc.id,
        glyph: "⟵",
        color: crate::ui::FAIENCE,
        plain: false,
        title: format!("request {} · {}", short_uuid(rc.id), r.from),
        body: markdown::Text::complete(&format!("{}\n\n{}", meta.join("  \n"), r.text)),
        expanded: true,
    }
}

/// `/communication` lines (50 §2.1): the effective state with its exact
/// blocker first, then the switches it derives from, then the network. The
/// global switch is a ceiling: a session `on` under global `off` says so.
pub fn communication_lines(s: &CommunicationState) -> Vec<String> {
    let first = match (s.session, s.effective) {
        (None, _) => format!(
            "communication: {} (global default · source {}){}",
            on_off(s.global),
            s.source,
            if s.global {
                ""
            } else {
                " — `/communication on always` enables the harness"
            }
        ),
        (Some(_), true) => "communication: on (this session) — routes still need scope or a grant".to_owned(),
        (Some(_), false) if !s.global => format!(
            "communication: off — disabled globally (source {}); a session `on` cannot override it, `/communication on always` enables the harness",
            s.source
        ),
        (Some(_), false) if s.opted_out => {
            "communication: off — this session opted out (memory-only: cleared on daemon restart); `/communication on` re-enables it".to_owned()
        }
        (Some(_), false) => format!(
            "communication: off — inherited: ancestor {} opted out (memory-only: cleared on daemon restart); `/communication on` there re-enables the tree",
            s.inherited_from.map_or_else(|| "?".to_owned(), short)
        ),
    };
    let mut out = vec![first];
    if s.session.is_some() {
        out.push(format!(
            "  global {} ({})  ·  this session {}  ·  root scope {}{}",
            on_off(s.global),
            s.source,
            if s.opted_out { "off" } else { "on" },
            s.scope.as_str(),
            s.alias
                .as_deref()
                .map_or_else(String::new, |a| format!(" · alias {a}"))
        ));
    }
    out.push(match (s.network_enabled, s.listening) {
        (false, _) => "  network (a2a): off — `a2a.enabled: false`".to_owned(),
        (true, true) => "  network (a2a): on · listening".to_owned(),
        (true, false) if !s.global => {
            "  network (a2a): enabled · listener stopped while communication is off globally"
                .to_owned()
        }
        (true, false) => "  network (a2a): enabled · not listening — `/a2a` shows why".to_owned(),
    });
    out
}

/// `/a2a` lines: the listener, then one row per configured peer and export,
/// errors where they belong.
pub fn a2a_lines(s: &a2a::A2aStatus) -> Vec<String> {
    let mut out = vec![match (s.enabled, s.listening) {
        (false, _) => "a2a: off — `a2a.enabled: false`; nothing listens, nothing dials".to_owned(),
        (true, true) => format!(
            "a2a: on · listening {}{}",
            s.address.as_deref().unwrap_or("?"),
            s.public_url
                .as_deref()
                .map_or_else(String::new, |u| format!(" · public {u}"))
        ),
        (true, false) => {
            "a2a: enabled · not listening (communication off globally, or see error)".to_owned()
        }
    }];
    if let Some(e) = &s.error {
        out.push(format!("  error: {e}"));
    }
    for p in &s.peers {
        out.push(format!(
            "  peer {:<16} {}{}  sessions {}  exports {}{}{}",
            p.name,
            if p.outbound { "→out " } else { "" },
            if p.inbound { "←in" } else { "" },
            p.sessions.len(),
            if p.exports.is_empty() {
                "–".to_owned()
            } else {
                p.exports.join(",")
            },
            p.card
                .as_deref()
                .map_or_else(String::new, |c| format!("  card {c}")),
            p.error
                .as_deref()
                .map_or_else(String::new, |e| format!("  error: {e}")),
        ));
    }
    for e in &s.exports {
        out.push(format!(
            "  export {:<14} session {}  {}{}",
            e.name,
            short(e.session),
            e.url,
            e.peer
                .as_deref()
                .map_or_else(String::new, |p| format!("  peer {p}"))
        ));
    }
    if s.enabled && s.peers.is_empty() && s.exports.is_empty() {
        out.push(
            "  no peers or exports configured (peers.yaml; `/a2a reload` applies edits)".to_owned(),
        );
    }
    out
}

/// 200 (Contract): the line under a page whose contact machines did not all answer in time
/// (the model reads the same); every page carries it, empty ones too. Machine names are remote.
fn partial_line(partial: &[String]) -> Option<String> {
    (!partial.is_empty()).then(|| format!(
        "partial: no answer in time from {}; their sessions may be missing from this page (repeat this call to retry)",
        partial.iter().map(|m| super::files::text(m)).collect::<Vec<_>>().join(", ")))
}

/// One row of the `/peers` menu.
#[derive(Debug)]
pub enum PeerRow<'a> {
    /// A permitted peer; ⏎ opens a native one. 200: a full-access contact's sessions
    /// (`peer:<contact>/session:<uuid>`) are rows like any other and open nothing here.
    Peer(&'a PeerInfo),
    /// Blank line between the directory and the requests; the cursor skips it.
    Sep,
    /// A request a human may resolve now: `true` when the shown session
    /// sent it and awaits the reply, `false` when it must answer.
    Request(&'a PeerRecord, bool),
    /// A hint or blocker in place of rows.
    Note(String),
}

impl PeerRow<'_> {
    /// The row's text.
    pub fn line(&self) -> String {
        match self {
            PeerRow::Peer(p) => {
                let mut line = format!(
                    "{} {:<20} {:<12} {:<10} {:<8} {}{}{}",
                    match p.state {
                        agent::communication::PeerState::Running
                        | agent::communication::PeerState::Awaiting => "●",
                        agent::communication::PeerState::Idle => "○",
                        _ => " ",
                    },
                    // A contact's session is titled by the contact's machine: remote text.
                    super::files::text(&p.name)
                        .chars()
                        .take(20)
                        .collect::<String>(),
                    format!("{:?}", p.relationship).to_lowercase(),
                    format!("{:?}", p.state).to_lowercase(),
                    format!("{:?}", p.kind).to_lowercase(),
                    if p.send { "send " } else { "" },
                    if p.reply { "reply " } else { "" },
                    p.address
                );
                // A contact's own row carries the engine's hint: `full access · more: …`, `+N more: …`.
                if let Some(title) = p
                    .title
                    .as_deref()
                    .filter(|_| agent::communication::is_contact_row(p) && !p.name.contains('/'))
                {
                    line.push_str("  ");
                    line.push_str(&super::files::text(title));
                }
                line
            }
            PeerRow::Sep => String::new(),
            PeerRow::Request(r, resolve) => format!(
                "{} {}  {:<44}  {}",
                if *resolve { "↑" } else { "?" },
                short_uuid(r.receipt.id),
                if *resolve {
                    format!("to {} · awaiting their reply", r.receipt.to)
                } else {
                    format!("from {} · awaiting your answer", r.from)
                }
                .chars()
                .take(44)
                .collect::<String>(),
                r.text
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(50)
                    .collect::<String>()
            ),
            PeerRow::Note(n) => n.clone(),
        }
    }
}

#[cfg(test)]
#[test]
fn typed_peer_delivery_and_legacy_echo_share_one_card_above_streaming_assistant() {
    use crate::model::{Entry, Model, UiEvent};
    let session = SessionId::new();
    let turn = runtime::TurnId::new();
    let mut model = Model::new("m".into(), true);
    model.session = Some(session);
    let event = |event| {
        UiEvent::Wire(super::tests::topic(
            "agent.events",
            1,
            serde_json::to_value(event).unwrap(),
        ))
    };
    model.apply(event(AgentEvent::TextDelta {
        session,
        turn,
        text: "before".into(),
    }));
    model.apply(UiEvent::Wire(super::tests::topic(
        "agent.peer-delivered",
        1,
        serde_json::to_value(PeerDelivered {
            session,
            origin: agent::PeerOrigin {
                id: Uuid::nil(),
                from: "session:source".into(),
                reply_to: None,
                scope: None,
                contact_mode: None,
                guest: None,
            },
            text: "PONG".into(),
            seq: 1,
            turn,
            files: Vec::new(),
        })
        .unwrap(),
    )));
    model.apply(event(AgentEvent::MessageDelivered {
        session,
        from: "session:source".into(),
        text: "PONG".into(),
        contact: false,
    }));
    model.apply(event(AgentEvent::TextDelta {
        session,
        turn,
        text: " after".into(),
    }));
    assert!(matches!(model.entries.as_slice(),
        [Entry::Card { title, text, .. }, Entry::Assistant(tail)]
        if title == "session:source · 00000000" && text.raw() == "PONG" && tail.raw() == "before after" && !tail.is_done()));
}

#[cfg(test)]
#[test]
fn contact_session_rows_and_the_partial_line() {
    use agent::communication::{PeerKind, PeerRelationship, PeerState};
    let row = |address: &str, name: &str, state, send: bool, title: Option<&str>, tags: &[&str]| {
        PeerInfo {
            address: address.into(),
            name: name.into(),
            kind: PeerKind::A2a,
            relationship: PeerRelationship::Remote,
            state,
            send,
            reply: send,
            stream: false,
            activity: None,
            title: title.map(Into::into),
            tags: tags.iter().map(|t| (*t).into()).collect(),
            engine: Some("Maya's MacBook Air".into()),
            reachable: None,
            project: None,
            parent: None,
            root: None,
        }
    };
    let hint = "full access · more: discover_peers(kind=\"contact\", query=\"maya\") · did not answer: Maya's Mac mini";
    let maya = row(
        "peer:maya",
        "maya",
        PeerState::Idle,
        true,
        Some(hint),
        &["contact"],
    );
    let share = row(
        "peer:maya/handoff",
        "maya/Handoff review",
        PeerState::Idle,
        true,
        Some("Handoff review"),
        &["contact", "chat", "allowed"],
    );
    // The title is the contact machine's: a line break and a bidi override never reach the terminal.
    let running = row(
        "peer:maya/session:0193f0a2-6b1c-7d3e-9f40-1a2b3c4d5e6f",
        "maya/Port\u{202E} layout v3\n",
        PeerState::Running,
        true,
        Some("Port layout v3"),
        &["contact", "session", "native"],
    );
    let observed = row(
        "peer:maya/session:0193d4ca-11f0-7e2b-8a4c-6d7e8f9a0b1c",
        "maya/explore-assets",
        PeerState::Running,
        false,
        Some("explore-assets"),
        &["contact", "session", "native"],
    );
    assert_eq!(
        PeerRow::Peer(&maya).line(),
        format!(
            "○ maya                 remote       idle       a2a      send reply peer:maya  {hint}"
        )
    );
    assert_eq!(
        PeerRow::Peer(&share).line(),
        "○ maya/Handoff review  remote       idle       a2a      send reply peer:maya/handoff"
    );
    assert_eq!(
        PeerRow::Peer(&running).line(),
        "● maya/Port layout v3  remote       running    a2a      send reply peer:maya/session:0193f0a2-6b1c-7d3e-9f40-1a2b3c4d5e6f"
    );
    assert_eq!(
        PeerRow::Peer(&observed).line(),
        "● maya/explore-assets  remote       running    a2a      peer:maya/session:0193d4ca-11f0-7e2b-8a4c-6d7e8f9a0b1c"
    );
    // ⏎ opens only a `session:` of our own mesh; a contact's session answers "no transcript here".
    assert!(agent::communication::PeerAddress::local(&running.address).is_none());

    let partial = "partial: no answer in time from maya/Maya's Mac mini; their sessions may be missing from this page (repeat this call to retry)";
    let page = |peers: Vec<PeerInfo>| PeerPage {
        peers,
        cursor: None,
        partial: vec!["maya/Maya's Mac\u{1b} mini".into()],
    };
    let lines = |page| {
        let peers = Peers {
            menu: Some(Menu::Peers {
                session: SessionId::new(),
                peers: Some(Ok(page)),
                requests: None,
                cursor: 0,
            }),
            ..Peers::default()
        };
        peers
            .peers_rows()
            .iter()
            .map(PeerRow::line)
            .collect::<Vec<_>>()
    };
    let full = lines(page(vec![maya.clone(), running.clone()]));
    assert_eq!(
        full[2..],
        [
            partial.to_owned(),
            String::new(),
            "loading pending requests…".to_owned()
        ]
    );
    // Every page carries it, an empty one too.
    assert_eq!(
        lines(page(Vec::new()))[..2],
        [
            "no peers this session may address".to_owned(),
            partial.to_owned()
        ]
    );
    assert!(
        !lines(PeerPage {
            partial: Vec::new(),
            ..page(vec![maya])
        })
        .iter()
        .any(|l| l.starts_with("partial:"))
    );
}
