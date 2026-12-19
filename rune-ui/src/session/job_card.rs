//! JobCard, ScrapeCard, ScreenContextCard, ShowTimeCard, and ViewOpenedCard.
//! Lane: `session-tools-core`. React source: `crates/desktop/ui/src/components/chat/{JobCard,ScrapeCard,ScreenContextCard,ShowTimeCard,ViewOpenedCard}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view_job(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render JobCard with ANSI preview and open-log/terminal triggers")
}

pub fn view_scrape(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render ScrapeCard")
}

pub fn view_screen_context(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render ScreenContextCard")
}

pub fn view_show_time(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render ShowTimeCard")
}

pub fn view_opened(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-tools-core: render ViewOpenedCard")
}
