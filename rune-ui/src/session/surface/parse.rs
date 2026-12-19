//! Incremental streaming JSONL/patch parser & bare-element normalization for `json-render`.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/{parse,streaming,bare,anchor,fence-turn}.ts`.

#![allow(dead_code, unused_variables)]

use crate::session::surface::SurfaceSpec;

pub fn parse_spec(raw: &str, streaming: bool) -> Result<SurfaceSpec, String> {
    todo!("session-surface-core: parse json-render JSON/JSONL patches into SurfaceSpec")
}
