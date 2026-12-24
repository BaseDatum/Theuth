//! Owner: Lane A2 — `agent::UserSink` bridge for external channel plugins (design 255 §3.3).
//!
//! When a plugin with a granted `capabilities.channel` starts, the host registers a
//! [`PluginUserSink`] with `agent::UserChannels` (`USER_ACTOR`) under `channel.name`.
//! When `message_user` delivers to that sink, the sink sends JSON-RPC request
//! `channel/deliver` to the running plugin and maps its [`ChannelDeliverResult`] back
//! to `UserSink::deliver`.

use std::sync::Arc;
use std::time::Duration;

use agent::{Outbound, UserSink};

use crate::ptools::Line;
use crate::types::{ChannelDeliverParams, ChannelDeliverResult};

/// Built-in channel names that an external plugin may never shadow (design 255 D3).
pub const BUILTIN_CHANNELS: &[&str] = &["slack", "signal", "telegram", "whatsapp"];

/// Minimum timeout for `channel/deliver` so attachment uploads have room to finish (255 §3.3).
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
    pub(crate) fn new(channel: String, plugin: String, line: Line, request_timeout_ms: u64) -> Self {
        let _ = (channel, plugin, line, request_timeout_ms);
        todo!("Lane A2: construct PluginUserSink with timeout = max(request_timeout_ms, 60_000)")
    }

    /// Build [`ChannelDeliverParams`] from an [`Outbound`] message.
    pub(crate) fn build_params(&self, m: &Outbound, fallback: bool) -> ChannelDeliverParams {
        let _ = (m, fallback);
        todo!("Lane A2: map Outbound + fallback to ChannelDeliverParams")
    }

    /// Map a plugin's [`ChannelDeliverResult`] into `UserSink::deliver`'s return contract.
    pub(crate) fn map_result(
        channel: &str,
        res: ChannelDeliverResult,
    ) -> Result<Option<String>, String> {
        let _ = (channel, res);
        todo!("Lane A2: delivered=true -> Ok(Some(where)), error=Some(e) -> Err(e), else Ok(None)")
    }
}

#[async_trait::async_trait]
impl UserSink for PluginUserSink {
    fn name(&self) -> &str {
        &self.channel
    }

    async fn deliver(&self, m: &Outbound, fallback: bool) -> Result<Option<String>, String> {
        let _ = (m, fallback);
        todo!("Lane A2: send channel/deliver over self.line and map result")
    }
}

/// Register `sink` with `agent::UserChannels` (`USER_ACTOR`) once it is available.
pub(crate) async fn register(rt: runtime::Runtime, sink: Arc<PluginUserSink>) {
    let _ = (rt, sink);
    todo!("Lane A2: lookup_when USER_ACTOR and ask RegisterUserSink")
}

/// Unregister `channel` from `agent::UserChannels` (`USER_ACTOR`) if running.
pub(crate) async fn unregister(channel: String) {
    let _ = channel;
    todo!("Lane A2: lookup USER_ACTOR and ask UnregisterUserSink")
}
