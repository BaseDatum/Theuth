//! Cell outputs router (`ResultCard`, `Outputs`, `ansi-output` via `rune_kit::ansi_log`, `image-output`, `json-output`, `traceback-output`).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/{Outputs,ResultCard}.tsx`, `vendor/nteract/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view_result_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-cells: render CellResult entry card")
}

pub fn view_outputs(s: &State, cx: &mut Cx<State>, key: &str, outputs: &[serde_json::Value]) -> El {
    todo!("session-cells: route MIME outputs to ANSI/image/JSON/traceback views")
}
