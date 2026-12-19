//! Capability-discovery query helpers for UI components (port of `rpc/capabilities.tsx`).
//!
//! Used by the new chat view, pickers, and composer to gate controls (private/endless/log
//! memory modes, project creation, model/tool features) without flashing "Unavailable"
//! during cold startup or transient reconnects.

use crate::rpc::discovery::{Discovery, DiscoveryPhase, Requirements, supports};

/// Decision mirroring `<Capability required={...} hide={...}>` in `rpc/capabilities.tsx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityGate {
    /// Required methods/topics/fields are supported (or preserved across a transient reconnect).
    Render,
    /// Cold connect/discovery in progress with no verified document yet: render nothing.
    Pending,
    /// Engine does not support the required capability and `hide == false`: render unavailable state.
    Unavailable,
    /// Engine does not support the required capability and `hide == true`: render nothing.
    Hidden,
}

/// Port of `useSupported(required)`.
pub fn is_supported(discovery: &Discovery, required: &Requirements<'_>) -> bool {
    supports(discovery, required)
}

/// Port of `useQuerySupport(methods)`.
/// Existing queries remain targeted probes in explicit legacy mode.
pub fn is_query_supported(discovery: &Discovery, methods: &[&str]) -> bool {
    discovery.phase == DiscoveryPhase::Legacy
        || supports(
            discovery,
            &Requirements {
                methods,
                ..Default::default()
            },
        )
}

/// Convenience check for a single RPC method.
pub fn supports_method(discovery: &Discovery, method: &str) -> bool {
    let methods = [method];
    supports(
        discovery,
        &Requirements {
            methods: &methods,
            ..Default::default()
        },
    )
}

/// Port of `<Capability required={...} hide={...}>` gating logic.
pub fn capability_gate(
    discovery: &Discovery,
    required: &Requirements<'_>,
    hide: bool,
) -> CapabilityGate {
    if supports(discovery, required) {
        return CapabilityGate::Render;
    }
    if matches!(
        discovery.phase,
        DiscoveryPhase::Connecting | DiscoveryPhase::Discovering
    ) {
        return CapabilityGate::Pending;
    }
    if hide {
        CapabilityGate::Hidden
    } else {
        CapabilityGate::Unavailable
    }
}
