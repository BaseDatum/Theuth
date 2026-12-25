use crate::api::PendingPrompts;
use jsonrpsee::core::client::{Subscription, SubscriptionClientT};
use jsonrpsee::rpc_params;
use jsonrpsee::ws_client::WsClient;
use runtime::Runtime;

/// `subscribe_events` on `client`, each JSON event decoded back into its bus
/// type (the same owner-declared serde types, matched by
/// their `type` tag) and published on the local bus. Returns when the
/// subscription ends — the socket closed.
pub async fn mirror(rt: &Runtime, client: &WsClient) -> anyhow::Result<()> {
    let mut events: Subscription<serde_json::Value> = client
        .subscribe(
            "subscribe_events",
            rpc_params![serde_json::Value::Null, serde_json::Value::Null],
            "unsubscribe_events",
        )
        .await?;
    while let Some(ev) = events.next().await {
        match ev {
            Ok(v) => publish(rt, &v).await,
            Err(e) => tracing::warn!(error = %e, "event stream"),
        }
    }
    Ok(())
}

/// Decode `v` as the first bus type it fits (tags are unique across the
/// stream) and publish it; the most frequent types are tried first. The
/// `PendingPrompts` snapshot has no bus type: its items are published one by
/// one, so in-process consumers (the TUI) see the pending cards as
/// `*Requested` events.
async fn publish(rt: &Runtime, v: &serde_json::Value) {
    if let Ok(p) = <PendingPrompts as serde::Deserialize>::deserialize(v) {
        for a in p.approvals {
            rt.publish(a).await;
        }
        for a in p.asks {
            rt.publish(a).await;
        }
        for s in p.secrets {
            rt.publish(s).await;
        }
        return;
    }
    // A tagged struct with no fields accepts *any* object: serde does not check
    // the tag on structs, so `A2aChanged {}` would swallow every event listed
    // after it (voice, talk, meeting, …). Match it by tag alone.
    if v["type"] == "A2aChanged" {
        rt.publish(a2a::A2aChanged {}).await;
        return;
    }
    // 209 P5: `ElementFormResolved { id, outcome }` would also fit a struct listed below that
    // reads only `id`; both card events are matched by their tag first.
    match v["type"].as_str() {
        #[cfg(feature = "browser")]
        Some("ElementFormRequested") => {
            if let Ok(ev) =
                <browser::show_element::ElementFormRequested as serde::Deserialize>::deserialize(v)
            {
                rt.publish(ev).await;
            }
            return;
        }
        #[cfg(feature = "browser")]
        Some("ElementFormResolved") => {
            if let Ok(ev) =
                <browser::show_element::ElementFormResolved as serde::Deserialize>::deserialize(v)
            {
                rt.publish(ev).await;
            }
            return;
        }
        // 210: the share events are matched by tag: `ShareTraffic` / `ShareStatus` read only
        // fields other structs share (`id`, `state`), so a field-shape match could misfire.
        Some("ShareChanged") => {
            if let Ok(ev) = <share::ShareChanged as serde::Deserialize>::deserialize(v) {
                rt.publish(ev).await;
            }
            return;
        }
        Some("ShareStatus") => {
            if let Ok(ev) = <share::ShareStatus as serde::Deserialize>::deserialize(v) {
                rt.publish(ev).await;
            }
            return;
        }
        Some("ShareTraffic") => {
            if let Ok(ev) = <share::ShareTraffic as serde::Deserialize>::deserialize(v) {
                rt.publish(ev).await;
            }
            return;
        }
        // 214 D3: `TaskChanged { id, project, kind }` matched by tag — its field shape
        // (`id`, `kind`) is too common to try in the list below.
        Some("TaskChanged") => {
            if let Ok(ev) = <tasks::TaskChanged as serde::Deserialize>::deserialize(v) {
                rt.publish(ev).await;
            }
            return;
        }
        Some("ItemChanged") => {
            if let Ok(ev) = <tasks::ItemChanged as serde::Deserialize>::deserialize(v) {
                rt.publish(ev).await;
            }
            return;
        }
        // Universal panes: `LayoutCommandResolved { id }` is matched by tag so `{ id }`
        // never collides with another single-field event in `republish!`.
        Some("LayoutCommandResolved") => {
            if let Ok(ev) = <artifact::LayoutCommandResolved as serde::Deserialize>::deserialize(v)
            {
                rt.publish(ev).await;
            }
            return;
        }
        Some("ApprovalExplained") => {
            if let Ok(ev) = <tools::ApprovalExplained as serde::Deserialize>::deserialize(v) {
                rt.publish(ev).await;
            }
            return;
        }
        // 240 §3.1: match `WindowViewOpened` by tag so no struct sharing `{ session, call_id, title }`
        // in `republish!` can swallow it.
        #[cfg(feature = "computer")]
        Some("WindowViewOpened") => {
            if let Ok(ev) =
                <computer::show_window::ComputerWindowEvent as serde::Deserialize>::deserialize(v)
            {
                rt.publish(ev).await;
            }
            return;
        }
        #[cfg(feature = "computer")]
        Some("DesktopViewingChanged") => {
            if let Ok(ev) =
                <computer::show_window::DesktopViewingEvent as serde::Deserialize>::deserialize(v)
            {
                rt.publish(ev).await;
            }
            return;
        }
        _ => {}
    }
    macro_rules! republish {
        ($($(#[$m:meta])* $t:ty),* $(,)?) => {$(
            $(#[$m])*
            {
                if let Ok(ev) = <$t as serde::Deserialize>::deserialize(v) {
                    rt.publish(ev).await;
                    return;
                }
            }
        )*};
    }
    republish!(
        agent::AgentEvent,
        tools::JobEvent,
        tools::ReminderEvent,
        tools::McpProgress,
        web::progress::ScrapeProgress,
        tools::ApprovalRequested,
        tools::ApprovalResolved,
        tools::AskRequested,
        tools::AskResolved,
        agent::LoginFinished,
        agent::CommunicationChanged,
        agent::PeerMessageChanged,
        agent::PeerDelivered,
        agent::AgentGraphChanged,
        signal::SignalEvent,
        slack::SlackEvent,
        whatsapp::WhatsAppEvent,
        #[cfg(all(target_os = "macos", feature = "imessage"))]
        imessage::IMessageEvent,
        knowledge::KnowledgeChanged,
        document::DocumentChanged,
        #[cfg(feature = "browser")]
        browser::BrowserEvent,
        link::LinkEvent,
        nodes::NodeEvent,
        schedule::ScheduleEvent,
        artifact::ArtifactShown,
        artifact::WebViewOpened,
        artifact::oauth_tile::OauthTile,
        artifact::PtyViewOpened,
        artifact::NoteViewOpened,
        artifact::WhiteboardViewOpened,
        artifact::FileViewOpened,
        artifact::DiffViewOpened,
        #[cfg(feature = "computer")]
        computer::show_window::ComputerWindowEvent,
        #[cfg(feature = "computer")]
        computer::show_window::DesktopViewingEvent,
        artifact::WebViewCallRequested,
        artifact::WebViewCallResolved,
        artifact::LayoutCommandRequested,
        secrets::SecretsEvent,
        update::UpdateReady,
        voice::VoiceEvent,
        #[cfg(feature = "talk")]
        talk::TalkEvent,
        briefing::BriefingEvent,
        #[cfg(feature = "meeting")]
        meeting::MeetingEvent,
        #[cfg(feature = "meeting")]
        meeting::BriefEvent,
        #[cfg(feature = "meeting")]
        meeting::CalendarEvent,
        app::AppCallChanged,
        codeindex::CodeindexEvent,
        double::DoublePredicted,
        double::DoubleAnswered,
        roster::attention::AttentionChanged,
        webprofile::WebProfileChanged,
        dreaming::DreamNightStarted,
        dreaming::DreamNightFinished,
        dreaming::DreamUndone,
        autoresearch::StudyEvent,
        environments::EnvironmentsEvent,
        plugins::PluginUi,
        plugins::PluginEvent,
    );
    tracing::debug!(
        tag = v["type"].as_str().unwrap_or("?"),
        "event with no bus type"
    );
}

#[cfg(all(test, feature = "computer"))]
mod tests {
    use super::*;
    use computer::show_window::ComputerWindowEvent;
    use kameo::Actor;
    use kameo::actor::Spawn as _;
    use kameo::message::{Context, Message};
    use runtime::SessionId;
    use tokio::sync::mpsc;

    #[derive(Actor)]
    struct Sink(mpsc::UnboundedSender<ComputerWindowEvent>);

    impl Message<ComputerWindowEvent> for Sink {
        type Reply = ();

        async fn handle(&mut self, ev: ComputerWindowEvent, _: &mut Context<Self, ()>) {
            let _ = self.0.send(ev);
        }
    }

    #[tokio::test]
    async fn republishes_window_view_opened_event_onto_local_bus() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let actor = Sink::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
        rt.subscribe::<Sink, ComputerWindowEvent>(&actor).await;

        let session = SessionId::new();
        let raw = serde_json::json!({
            "type": "WindowViewOpened",
            "session": session,
            "call_id": "call-42",
            "window_id": "w-99",
            "title": "TextEdit",
            "app": "TextEdit",
            "engine": "p50",
            "interactive": true,
        });
        publish(&rt, &raw).await;

        let got = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for WindowViewOpened on bus")
            .expect("channel closed");
        assert_eq!(
            got,
            ComputerWindowEvent::WindowViewOpened {
                session,
                call_id: "call-42".to_owned(),
                window_id: "w-99".to_owned(),
                title: "TextEdit".to_owned(),
                app: "TextEdit".to_owned(),
                engine: Some("p50".to_owned()),
                interactive: true,
            }
        );
    }

    #[derive(Actor)]
    struct ViewingSink(mpsc::UnboundedSender<computer::show_window::DesktopViewingEvent>);

    impl Message<computer::show_window::DesktopViewingEvent> for ViewingSink {
        type Reply = ();

        async fn handle(
            &mut self,
            ev: computer::show_window::DesktopViewingEvent,
            _: &mut Context<Self, ()>,
        ) {
            let _ = self.0.send(ev);
        }
    }

    #[tokio::test]
    async fn republishes_desktop_viewing_changed_event_onto_local_bus() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let actor = ViewingSink::spawn_with_mailbox(ViewingSink(tx), runtime::subscriber_mailbox());
        rt.subscribe::<ViewingSink, computer::show_window::DesktopViewingEvent>(&actor)
            .await;

        let raw = serde_json::json!({
            "type": "DesktopViewingChanged",
            "active_viewers": 2,
            "displays": ["display-1", "display-2"],
        });
        publish(&rt, &raw).await;

        let got = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for DesktopViewingChanged on bus")
            .expect("channel closed");
        assert_eq!(
            got,
            computer::show_window::DesktopViewingEvent::DesktopViewingChanged {
                active_viewers: 2,
                displays: vec!["display-1".to_owned(), "display-2".to_owned()],
            }
        );
    }
}
