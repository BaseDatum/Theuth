//! Plugin-free RPC contracts shared by transports and method owners.

mod catalog;
mod client;
pub mod compatibility;
mod discovery;
pub use catalog::{
    Capabilities, DeclaredPlugin, DiscoveryDocument, DiscoveryView, GUEST_METHODS, OpenRpcDocument,
    ProtocolVersion, canonical_document, discovery_document, discovery_view, document_hash,
    freeze_discovery,
};
mod discovery_client;
pub use discovery::{
    Audience, DescribedModule, Descriptors, Discovery, MethodDescriptor, ParamDescriptor, SchemaFn,
    SubscriptionDescriptor, merge_described, schema_for,
};
pub use discovery_client::{DiscoveryCache, NegotiatedDiscovery};
pub use rpc_core_macros::rpc_descriptors;
mod follow;
pub mod gate;
mod helpers;
mod peer;
mod state;
mod stream;
pub use stream::{BACKLOG, Backlog, Next, Stream, is_delta};

#[cfg(test)]
pub mod stream_tests;

pub use client::{Client, ConnId};
pub use follow::{Following, Unfollow};
pub use helpers::{
    ASK_FAILED, NOT_RUNNING, UNAUTHORIZED, ask, dreaming_err, failed, lookup, owner, peer, send,
    stub_err,
};
pub use peer::{Guest, RpcPeer, RpcPeerGuard};
pub use state::{FocusMap, FollowMap, PrivateMap, SeenMap, Server};

/// Explicit aggregate factory, threaded through every transport and local client.
pub type ModuleFactory = fn(Server) -> jsonrpsee::RpcModule<Server>;
