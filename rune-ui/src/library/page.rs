//! Shared `Page` header + scrolling `Column` layout used by Tools, Skills, and Secrets (`Page.tsx`).
//! Owned by lane `library-ui`.

use rune::{Cx, El};
use crate::app::State;
use crate::library::router::ViewHost;

pub fn page_shell(
    _s: &State,
    _cx: &mut Cx<State>,
    _host: &ViewHost,
    _title: &str,
    _actions: Vec<El>,
    _body: El,
) -> El {
    todo!("lane library-ui: render Library Page chrome with SectionRow + origin back band")
}

pub fn reading_column(_cx: &mut Cx<State>, _key: &str, _content: El) -> El {
    todo!("lane library-ui: max-w-3xl centered scrolling column")
}
