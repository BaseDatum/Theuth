//! `message_user` outbound: the built-in iMessage channel as an [`agent::UserSink`].

use agent::{Outbound, UserSink};

use crate::channel::Handle;
use crate::contract::{CHANNEL_NAME, ChannelDeliverFile, ChannelDeliverParams};

#[async_trait::async_trait]
impl UserSink for Handle {
    /// `"imessage"`: the `via` value and the word in the tool result.
    fn name(&self) -> &str {
        CHANNEL_NAME
    }

    /// Bound pass: first session in `m.sessions` with a thread.
    /// Fallback: `imessage.owner`, text prefixed with `m.origin` on its own line.
    async fn deliver(&self, m: &Outbound, fallback: bool) -> Result<Option<String>, String> {
        let params = ChannelDeliverParams {
            channel: CHANNEL_NAME.to_owned(),
            fallback,
            sessions: m.sessions.iter().map(ToString::to_string).collect(),
            origin: m.origin.clone(),
            text: m.text.clone(),
            files: m
                .files
                .iter()
                .map(|f| ChannelDeliverFile {
                    path: f.path.to_string_lossy().into_owned(),
                    name: f.name.clone(),
                    mime: f.mime.clone(),
                    bytes: f.bytes,
                })
                .collect(),
        };
        let router = self.router();
        let res = tokio::task::spawn_blocking(move || router.handle_channel_deliver(params))
            .await
            .map_err(|e| format!("imessage deliver task failed: {e}"))?;
        if res.delivered {
            Ok(res.destination)
        } else if let Some(err) = res.error {
            Err(err)
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent::{Deliver, OutboundFile, RegisterUserSink, UserChannels};
    use kameo::actor::Spawn as _;
    use runtime::{Runtime, SessionId};

    use super::*;
    use crate::channel;
    use crate::contract::{ChannelState, IMessageConfig};
    use crate::mock_transport::{MockOp, MockTransport};

    #[tokio::test]
    async fn supervisor_user_channels_delivers_via_imessage_to_mock_transport() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let transport = Arc::new(MockTransport::ready("mailto:bot@example.com", None));
        let cfg = IMessageConfig {
            owner: "owner@example.com".into(),
            self_handle: Some("mailto:bot@example.com".into()),
            mock: true,
            ..IMessageConfig::default()
        };
        let handle = channel::unstarted(
            transport.clone(),
            cfg,
            rt,
            ChannelState::Connected {
                handle: "mailto:bot@example.com".into(),
            },
        );

        let channels = UserChannels::spawn(UserChannels::default());
        channels
            .ask(RegisterUserSink(Arc::new(handle.clone())))
            .await
            .unwrap();

        let file_path = dir.path().join("summary.txt");
        std::fs::write(&file_path, b"hello").unwrap();

        // Owner fallback via `via: Some("imessage")`.
        let wheres = channels
            .ask(Deliver {
                m: Outbound {
                    sessions: vec![SessionId::new()],
                    origin: "session deadbeef · demo".into(),
                    text: "Build **green**".into(),
                    files: vec![OutboundFile {
                        path: file_path.clone(),
                        name: "summary.txt".into(),
                        mime: "text/plain".into(),
                        bytes: 5,
                    }],
                },
                via: Some("imessage".into()),
            })
            .await
            .unwrap();
        assert_eq!(wheres, vec!["imessage: mailto:owner@example.com"]);

        // Bound session pass routes to the bound peer, not owner.
        let bound_session = SessionId::new();
        handle
            .router()
            .state
            .lock()
            .unwrap()
            .bind_thread(
                "tel:+15550102000",
                &bound_session.to_string(),
                "dm",
                None,
                1_700_000_000_000,
            )
            .unwrap();
        let wheres_bound = channels
            .ask(Deliver {
                m: Outbound {
                    sessions: vec![bound_session],
                    origin: "session deadbeef · demo".into(),
                    text: "Direct reply".into(),
                    files: Vec::new(),
                },
                via: Some("imessage".into()),
            })
            .await
            .unwrap();
        assert_eq!(wheres_bound, vec!["imessage: tel:+15550102000"]);

        let ops = transport.recorded_ops();
        assert_eq!(
            ops,
            vec![
                MockOp::SendText {
                    recipient: "mailto:owner@example.com".into(),
                    text: "session deadbeef · demo\nBuild green".into(),
                },
                MockOp::SendFile {
                    recipient: "mailto:owner@example.com".into(),
                    filename: "summary.txt".into(),
                    mime: "text/plain".into(),
                },
                MockOp::SendText {
                    recipient: "tel:+15550102000".into(),
                    text: "Direct reply".into(),
                },
            ]
        );
    }
}
