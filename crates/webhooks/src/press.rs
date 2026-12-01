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
    owner_press: share::receiver::OwnerPress,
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
        let owner_press = share::receiver::OwnerPress::from_rpc(ext, &client)
            .map_err(|_| WebhooksError::NotAPress)?;
        Ok(Self {
            peer: p.id(),
            client,
            remote: p.remote(),
            owner_press,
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

    /// Proof minted for `share::receiver::ensure` from the same owner-RPC request.
    pub fn owner_press(&self) -> share::receiver::OwnerPress {
        self.owner_press.clone()
    }

    /// Construct a press for unit tests.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        let (peer, _guard) = rpc_core::RpcPeer::open();
        let mut ext = jsonrpsee::Extensions::new();
        ext.insert(peer);
        let owner_press = share::receiver::OwnerPress::from_rpc(&ext, "desktop")
            .expect("test owner press");
        Self {
            peer: 0,
            client: "desktop".into(),
            remote: false,
            owner_press,
        }
    }
}
