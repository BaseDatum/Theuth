//! Cross-plugin RPC composition and application adapters.

/// Agent Client Protocol application adapter.
pub mod acp;
/// Cross-plugin wire methods and client contracts.
pub mod api;
mod bootstrap;
/// Legacy remote-event decoding and local republishing.
pub mod client_mirror;
/// Unified owner search and its tool adapter.
pub mod search;
/// 213: the Settings › Sharing hub (`sharing_list`, `sharing_revoke`).
pub mod sharing;
/// Owner-aware local topic intake and stream controls.
pub mod topics;

pub use acp::AcpPlugin;
pub use api::clients;
pub use bootstrap::{RpcPlugin, methods, new_server, prepare, serve};
pub use search::SearchToolsPlugin;

/// Assemble the cross-plugin RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        api::CompositionApiServer::into_rpc(server),
        api::rpc_descriptors(),
    )
    .expect("rpc-compose RPC descriptors")
}

#[cfg(test)]
use bootstrap::install_forward_hooks;
#[cfg(test)]
/// Serialize tests in this crate that register process-global kameo actors.
pub(crate) static ACTOR_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[cfg(test)]
mod forward_tests;
