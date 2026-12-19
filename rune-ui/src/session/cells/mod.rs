//! Runnable code cells subsystem (`CellsState`, `CellFence`, `ResultCard`, `KernelStrip`, `RunbookBar`).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/*`.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::wire::Event;

pub mod cell_fence;
pub mod kernel_strip;
pub mod outputs;
pub mod runbook;
pub mod store;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellRunState {
    pub run_id: String,
    pub lang: String,
    pub status: String,
    pub ansi_output: String,
    pub outputs: Vec<serde_json::Value>,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct CellsState {
    pub runs: BTreeMap<String, CellRunState>,
    pub kernels: BTreeMap<String, String>,
    pub confirm_line: Option<(String, usize)>,
}

pub fn start(s: &mut State) {
    store::start(s);
}

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    store::on_event(s, ev, tx);
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = (s, now, tx);
    false
}

pub fn view_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    code: &str,
    session_id: &str,
) -> El {
    cell_fence::view(s, cx, key, lang, code, session_id)
}
