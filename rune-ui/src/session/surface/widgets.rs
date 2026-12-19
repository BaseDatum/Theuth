//! WidgetRenderer and `AnswerWidgetRender` RPC responder.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/widgets/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_widget(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    spec: &serde_json::Value,
    session_id: &str,
) -> El {
    todo!("session-surface-core: render interactive WidgetRenderer")
}
