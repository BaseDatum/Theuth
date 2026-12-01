//! Owner human-press verification (copied from `crates/plugins/src/press.rs` per design 231).
//!
//! Proof that a request is a human press: an authenticated RPC peer that is not a share guest,
//! not the engine-internal peer, not closed, and not forwarded from another engine. Only
//! [`HumanPress::from_rpc`] constructs one; it is not `Deserialize`.

use crate::service::WebhooksError;

/// Proof that an owner RPC call came from an authenticated human client press.
#[derive(Clone, Debug)]
pub struct HumanPress {
    peer: u64,
    client: String,
    remote: bool,
}

impl HumanPress {
    /// Admit the RPC call behind `ext` as a human press, or return [`WebhooksError::NotAPress`].
    pub fn from_rpc(ext: &jsonrpsee::Extensions) -> Result<Self, WebhooksError> {
        let Some(p) = ext.get::<rpc_core::RpcPeer>() else {
            return Err(WebhooksError::NotAPress);
        };
        if p.guest().is_some() || p.is_internal() || p.is_closed() {
            return Err(WebhooksError::NotAPress);
        }
        if ext.get::<agent::rpc_forward::Forwarded>().is_some() {
            return Err(WebhooksError::NotAPress);
        }
        let client = ext
            .get::<rpc_core::Client>()
            .map(|c| c.0)
            .unwrap_or("desktop")
            .to_owned();
        Ok(Self {
            peer: p.id(),
            client,
            remote: p.remote(),
        })
    }

    /// `x-theuth-client` of the pressing connection (`"desktop"`, `"ios"`, …).
    pub fn client(&self) -> &str {
        &self.client
    }

    /// The connection id.
    pub fn peer(&self) -> u64 {
        self.peer
    }

    /// Whether this press arrived over a relay (phone/web) connection.
    pub fn remote(&self) -> bool {
        self.remote
    }

    /// Construct a press for unit tests.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self {
            peer: 0,
            client: "desktop".into(),
            remote: false,
        }
    }
}
