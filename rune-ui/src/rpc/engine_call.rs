//! Mesh `engine_call` error helpers and named-param packing (port of `lib/engine-call.ts`).

use serde_json::{Map, Value};

use crate::rpc::RpcError;

/// 227 §1-2: JSON-RPC error codes of `engine_call` (and statuses of `engine_call_all`).
pub const ENGINE_CALL_NOT_FORWARDABLE: i64 = -32050;
pub const ENGINE_CALL_OFFLINE: i64 = -32051;
pub const ENGINE_CALL_SEALED: i64 = -32052;
pub const ENGINE_CALL_NOT_APPLICABLE: i64 = -32053;
pub const ENGINE_CALL_NEEDS_PRESS: i64 = -32054;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EngineCallErrorKind {
    NotForwardable,
    Offline,
    Sealed,
    NotApplicable,
    NeedsPress,
}

impl EngineCallErrorKind {
    pub const fn code(self) -> i64 {
        match self {
            EngineCallErrorKind::NotForwardable => ENGINE_CALL_NOT_FORWARDABLE,
            EngineCallErrorKind::Offline => ENGINE_CALL_OFFLINE,
            EngineCallErrorKind::Sealed => ENGINE_CALL_SEALED,
            EngineCallErrorKind::NotApplicable => ENGINE_CALL_NOT_APPLICABLE,
            EngineCallErrorKind::NeedsPress => ENGINE_CALL_NEEDS_PRESS,
        }
    }
}

/// Check whether `err` is the given `engine_call` error kind.
pub fn is_engine_call_error(err: &RpcError, kind: EngineCallErrorKind) -> bool {
    err.code == kind.code()
}

/// Vault methods take the target engine as their first parameter and forward themselves;
/// they are never wrapped in `engine_call`.
pub fn owns_engine_param(method: &str) -> bool {
    method.starts_with("vault_")
}

/// Pack positional JSON-RPC arguments into a named parameter object using `param_names`.
pub fn named_params(
    method: &str,
    param_names: &[&str],
    args: &[Value],
) -> Result<Map<String, Value>, String> {
    if args.len() > param_names.len() {
        return Err(format!(
            "{method} takes {} parameters, got {}",
            param_names.len(),
            args.len()
        ));
    }
    let mut out = Map::with_capacity(args.len());
    for (name, value) in param_names.iter().zip(args.iter()) {
        out.insert((*name).to_owned(), value.clone());
    }
    Ok(out)
}
