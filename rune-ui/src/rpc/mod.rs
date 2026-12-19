//! JSON-RPC 2.0 client, loopback WebSocket transport, OpenRPC capability discovery,
//! and topic routing for the theuth Rune port.

#![allow(dead_code, unused_imports)]

pub mod capabilities;
pub mod client;
pub mod discovery;
pub mod discovery_cache;
pub mod engine_call;
mod sha256;
pub mod topics;
pub mod transport;

pub use capabilities::{CapabilityGate, capability_gate, is_query_supported, is_supported, supports_method};
pub use client::{
    BACKOFF_BASE_MS, BACKOFF_MAX_MS, BlockingRpc, INTERNAL_CODE, METHOD_NOT_FOUND_CODE, PROBE_MS,
    Retry, Rpc, RpcError, STARTING_BASE_MS, STARTING_CODE, STARTING_MAX_MS, SubId, TRANSPORT_CODE,
    backoff, encode_params, is_starting, is_transport_error, starting_delay,
};
pub use discovery::{
    Capabilities, DeclaredPlugin, Discovery, DiscoveryDocument, DiscoveryPhase, EventDescriptor,
    FieldRequirement, FieldValue, MethodDescriptor, MethodParam, MethodResult, ProtocolVersion,
    Requirements, SubscriptionDescriptor, TheuthExtension, UnsupportedCapability, disconnected,
    raw_result, ready, supports, supports_topic, validate_capabilities, validate_document,
    verify_hash,
};
pub use discovery_cache::{DiscoveryCache, discovery_cache_key, shared_discovery_cache};
pub use engine_call::{
    ENGINE_CALL_NEEDS_PRESS, ENGINE_CALL_NOT_APPLICABLE, ENGINE_CALL_NOT_FORWARDABLE,
    ENGINE_CALL_OFFLINE, ENGINE_CALL_SEALED, EngineCallErrorKind, is_engine_call_error,
    named_params, owns_engine_param,
};
pub use topics::{SUBSCRIPTIONS, SubscriptionMeta, TopicEvent, read_legacy, read_topic, subscription_meta};
pub use transport::{
    ConnState, DEFAULT_LISTEN, DropReason, EngineLocation, LocalEndpoint, LocalTransport,
    RecvOutcome, Transport, TransportError, format_local_url,
};
