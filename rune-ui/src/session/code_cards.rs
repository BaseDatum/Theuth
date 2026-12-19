//! DiffView, DiffViewCard, FileViewCard, DiffBody (`rune_kit::diff::DiffView`), and FileView (`rune_kit::syntax`).
//! Lane: `session-tools-core`. React source: `crates/desktop/ui/src/components/chat/{DiffView,DiffViewCard,FileViewCard}.tsx`, `components/code/{DiffBody,FileView}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view_diff_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render DiffViewCard using rune_kit::diff::DiffView")
}

pub fn view_file_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render FileViewCard using rune_kit::syntax")
}

pub fn view_diff_body(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    before: &str,
    after: &str,
    path: &str,
    split: bool,
) -> El {
    todo!("session-tools-core: reusable DiffBody for both DiffViewCard and Diff tile")
}

pub fn view_file_body(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    path: &str,
    content: &str,
    lang: Option<&str>,
    highlight_lines: Option<(usize, usize)>,
) -> El {
    todo!("session-tools-core: reusable FileView body for both FileViewCard and File tile")
}
