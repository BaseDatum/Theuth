//! `agent::UserSink` bridge for external channel plugins (design 257 §3.3).
//!
//! When a plugin with a granted `capabilities.channel` starts, the host registers a
//! [`PluginUserSink`] with `agent::UserChannels` (`USER_ACTOR`) under `channel.name`.
//! When `message_user` delivers to that sink, the sink sends JSON-RPC request
//! `channel/deliver` to the running plugin and maps its [`ChannelDeliverResult`] back
//! to `UserSink::deliver`.

use std::sync::Arc;
use std::time::Duration;

use agent::{Outbound, UserSink};

use crate::error::PluginsError;
use crate::ptools::Line;
use crate::types::{ChannelDeliverFile, ChannelDeliverParams, ChannelDeliverResult};

/// Built-in channel names that an external plugin may never shadow (design 257 D3).
pub const BUILTIN_CHANNELS: &[&str] = &["slack", "signal", "telegram", "whatsapp"];

/// Minimum timeout for `channel/deliver` so attachment uploads have room to finish (257 §3.3).
pub const CHANNEL_DELIVER_TIMEOUT: Duration = Duration::from_secs(60);

/// Pipe method sent from host to plugin on outbound delivery.
pub const METHOD_CHANNEL_DELIVER: &str = "channel/deliver";

/// An external plugin exposed as an [`agent::UserSink`] to `message_user`.
pub(crate) struct PluginUserSink {
    /// Registered `via` name (e.g. `"matrix"` or `"chat-bridge"`).
    pub channel: String,
    /// Owning plugin folder name.
    pub plugin: String,
    /// Live connection slot shared with `PluginsActor` / `ptools::Line`.
    pub line: Line,
    /// Per-call timeout (at least [`CHANNEL_DELIVER_TIMEOUT`]).
    pub timeout: Duration,
}

impl PluginUserSink {
    /// Construct a sink bound to `plugin`'s live connection slot.
    pub(crate) fn new(
        channel: String,
        plugin: String,
        line: Line,
        request_timeout_ms: u64,
    ) -> Self {
        let timeout = Duration::from_millis(request_timeout_ms).max(CHANNEL_DELIVER_TIMEOUT);
        Self {
            channel,
            plugin,
            line,
            timeout,
        }
    }

    /// Build [`ChannelDeliverParams`] from an [`Outbound`] message.
    pub(crate) fn build_params(&self, m: &Outbound, fallback: bool) -> ChannelDeliverParams {
        ChannelDeliverParams {
            channel: self.channel.clone(),
            fallback,
            sessions: m.sessions.iter().map(ToString::to_string).collect(),
            origin: m.origin.clone(),
            text: m.text.clone(),
            files: m
                .files
                .iter()
                .map(|f| ChannelDeliverFile {
                    path: f.path.display().to_string(),
                    name: f.name.clone(),
                    mime: f.mime.clone(),
                    bytes: f.bytes,
                })
                .collect(),
        }
    }

    /// Map a plugin's [`ChannelDeliverResult`] into `UserSink::deliver`'s return contract.
    pub(crate) fn map_result(
        channel: &str,
        res: ChannelDeliverResult,
    ) -> Result<Option<String>, String> {
        if res.delivered {
            let dest = res
                .destination
                .filter(|d| !d.trim().is_empty())
                .unwrap_or_else(|| channel.to_owned());
            Ok(Some(dest))
        } else if let Some(err) = res.error {
            Err(err)
        } else {
            Ok(None)
        }
    }
}

#[async_trait::async_trait]
impl UserSink for PluginUserSink {
    fn name(&self) -> &str {
        &self.channel
    }

    async fn deliver(&self, m: &Outbound, fallback: bool) -> Result<Option<String>, String> {
        let Some(conn) = self.line.read().ok().and_then(|l| l.clone()) else {
            return Err(format!(
                "{}: plugin {} is not running",
                self.channel, self.plugin
            ));
        };
        let params = serde_json::to_value(self.build_params(m, fallback)).map_err(|e| {
            format!(
                "{}: failed to encode channel/deliver params: {e}",
                self.channel
            )
        })?;
        // `Conn::request` would stop at `request_timeout_ms` (10 s default); attachments get `self.timeout`.
        let raw = match conn
            .request_with_timeout(METHOD_CHANNEL_DELIVER, params, self.timeout)
            .await
        {
            Ok(v) => v,
            Err(PluginsError::NotRunning { .. } | PluginsError::Exited { .. }) => {
                return Err(format!(
                    "{}: plugin {} is not running",
                    self.channel, self.plugin
                ));
            }
            Err(PluginsError::Timeout { .. }) => {
                return Err(format!("{}: delivery timed out", self.channel));
            }
            Err(e) => return Err(e.to_string()),
        };
        let parsed: ChannelDeliverResult = serde_json::from_value(raw)
            .map_err(|e| format!("{}: invalid channel/deliver response: {e}", self.channel))?;
        Self::map_result(&self.channel, parsed)
    }
}

/// Register `sink` with `agent::UserChannels` (`USER_ACTOR`) once it is available.
pub(crate) async fn register(rt: runtime::Runtime, sink: Arc<PluginUserSink>) {
    let Some(users) = rt
        .lookup_when::<agent::UserChannels>(agent::USER_ACTOR)
        .await
    else {
        return;
    };
    let sink: Arc<dyn UserSink> = sink;
    let _ = users.ask(agent::RegisterUserSink(sink)).await;
}

/// Unregister `channel` from `agent::UserChannels` (`USER_ACTOR`) if running.
pub(crate) async fn unregister(channel: String) {
    if let Ok(Some(users)) =
        kameo::actor::ActorRef::<agent::UserChannels>::lookup(agent::USER_ACTOR)
    {
        let _ = users.ask(agent::UnregisterUserSink(channel)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::RwLock;

    use agent::OutboundFile;
    use kameo::actor::Spawn as _;
    use runtime::SessionId;

    use super::*;

    fn sample_outbound() -> Outbound {
        Outbound {
            sessions: vec![SessionId::new()],
            origin: "session deadbeef · Build status".into(),
            text: "Build passed".into(),
            files: Vec::new(),
        }
    }

    #[test]
    fn build_params_maps_outbound_and_files() {
        let line: Line = Arc::new(RwLock::new(None));
        let sink = PluginUserSink::new("demo".into(), "demo-plugin".into(), line.clone(), 5_000);
        assert_eq!(sink.timeout, CHANNEL_DELIVER_TIMEOUT);
        let longer = PluginUserSink::new("demo".into(), "demo-plugin".into(), line, 90_000);
        assert_eq!(longer.timeout, Duration::from_secs(90));

        let s1 = SessionId::new();
        let s2 = SessionId::new();
        let outbound = Outbound {
            sessions: vec![s1, s2],
            origin: "session deadbeef · Report".into(),
            text: "See attached".into(),
            files: vec![OutboundFile {
                path: PathBuf::from("/tmp/report.pdf"),
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                bytes: 4096,
            }],
        };
        let params = sink.build_params(&outbound, true);
        assert_eq!(params.channel, "demo");
        assert!(params.fallback);
        assert_eq!(params.sessions, vec![s1.to_string(), s2.to_string()]);
        assert_eq!(params.origin, "session deadbeef · Report");
        assert_eq!(params.text, "See attached");
        assert_eq!(
            params.files,
            vec![ChannelDeliverFile {
                path: "/tmp/report.pdf".into(),
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                bytes: 4096,
            }]
        );
    }

    #[test]
    fn map_result_handles_delivered_unmatched_and_error() {
        assert_eq!(
            PluginUserSink::map_result(
                "demo",
                ChannelDeliverResult {
                    delivered: true,
                    destination: Some("demo: alice".into()),
                    error: None,
                }
            ),
            Ok(Some("demo: alice".into()))
        );
        assert_eq!(
            PluginUserSink::map_result(
                "demo",
                ChannelDeliverResult {
                    delivered: true,
                    destination: None,
                    error: None,
                }
            ),
            Ok(Some("demo".into()))
        );
        assert_eq!(
            PluginUserSink::map_result(
                "demo",
                ChannelDeliverResult {
                    delivered: true,
                    destination: Some("   ".into()),
                    error: None,
                }
            ),
            Ok(Some("demo".into()))
        );
        assert_eq!(
            PluginUserSink::map_result(
                "demo",
                ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: None,
                }
            ),
            Ok(None)
        );
        assert_eq!(
            PluginUserSink::map_result(
                "demo",
                ChannelDeliverResult {
                    delivered: false,
                    destination: None,
                    error: Some("demo: not connected".into()),
                }
            ),
            Err("demo: not connected".into())
        );
    }

    #[tokio::test]
    async fn deliver_returns_not_running_when_line_is_empty() {
        let line: Line = Arc::new(RwLock::new(None));
        let sink = PluginUserSink::new("demo".into(), "demo-plugin".into(), line, 10_000);
        let err = sink.deliver(&sample_outbound(), false).await.unwrap_err();
        assert_eq!(err, "demo: plugin demo-plugin is not running");
    }

    #[tokio::test]
    async fn register_and_unregister_with_user_channels() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(Default::default(), tmp.path().to_path_buf());
        let users = agent::UserChannels::spawn(agent::UserChannels::default());
        users.register(agent::USER_ACTOR).unwrap();

        let outbox = crate::proc::Outbox::new(16);
        let conn = crate::host::Conn::new("demo-plugin", outbox.clone(), Duration::from_secs(5));
        let (client, server) = tokio::io::duplex(4096);
        let writer = tokio::spawn(crate::proc::write_loop(outbox.clone(), client));
        let responder_conn = conn.clone();
        let responder = tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt as _;
            let mut reader = tokio::io::BufReader::new(server);
            let mut buf = String::new();
            if reader.read_line(&mut buf).await.unwrap_or(0) > 0
                && let Ok(msg) = serde_json::from_str::<serde_json::Value>(&buf)
                && let Some(id) = msg.get("id").cloned()
            {
                assert_eq!(msg["method"], METHOD_CHANNEL_DELIVER);
                assert_eq!(msg["params"]["channel"], "demo");
                responder_conn.resolve(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "delivered": true,
                        "where": "demo: alice"
                    }
                }));
            }
        });

        let line: Line = Arc::new(RwLock::new(Some(conn)));
        let sink = Arc::new(PluginUserSink::new(
            "demo".into(),
            "demo-plugin".into(),
            line,
            10_000,
        ));
        register(rt, sink).await;

        let delivered = users
            .ask(agent::Deliver {
                m: sample_outbound(),
                via: Some("demo".into()),
            })
            .await
            .unwrap();
        assert_eq!(delivered, vec!["demo: alice".to_owned()]);

        outbox.close();
        let _ = responder.await;
        let _ = writer.await;

        unregister("demo".into()).await;
        let err = users
            .ask(agent::Deliver {
                m: sample_outbound(),
                via: Some("demo".into()),
            })
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                kameo::error::SendError::HandlerError(ref msg)
                    if msg == "no user channel named demo"
            ),
            "expected HandlerError(\"no user channel named demo\"), got {err:?}"
        );
    }
}
