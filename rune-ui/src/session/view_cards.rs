//! Show/view tool cards (`WebViewCard`, `PtyViewCard`, `WindowViewCard`, `NoteViewCard`, `WhiteboardViewCard`, `DesktopHandoffCard`, `BrowserLive`, `BrowserTargets`) and read-only `TerminalViewer` (`rune_kit::ansi_log`).
//! Lane: `session-tools-rich`. React source: `crates/desktop/ui/src/components/chat/{WebViewCard,PtyViewCard,WindowViewCard,NoteViewCard,WhiteboardViewCard,DesktopHandoffCard,BrowserLive,BrowserTargets,TerminalViewer}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view_show_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-rich: dispatch show_web/show_pty/show_window/show_note/show_whiteboard/desktop_handoff cards")
}

pub fn view_job_log(s: &State, cx: &mut Cx<State>, key: &str, ansi_text: &str, running: bool) -> El {
    todo!("session-tools-rich: render ANSI job log via rune_kit::ansi_log::AnsiLogView")
}
