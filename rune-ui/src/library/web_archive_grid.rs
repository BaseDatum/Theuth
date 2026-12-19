//! Responsive card grid for Web Archives (`WebArchiveGrid.tsx`).
//! Owned by lane `library-ui`.

use rune::{Cx, El};
use crate::app::State;
use crate::library::router::ViewHost;
use crate::library::sources_registry::LibraryRow;

pub fn view(_s: &State, _cx: &mut Cx<State>, _rows: &[&LibraryRow], _host: &ViewHost) -> El {
    todo!("lane library-ui: render WebArchiveGrid cards with screenshot thumbnails, site, format badges, and actions")
}
