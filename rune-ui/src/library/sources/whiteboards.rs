//! Whiteboards library source (`components/library/sources/whiteboards.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct WhiteboardsSource;
pub static SOURCE: WhiteboardsSource = WhiteboardsSource;

impl LibrarySource for WhiteboardsSource {
    fn source_id(&self) -> &'static str { "whiteboards" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Whiteboard }
    fn aliases(&self) -> &'static [&'static str] { &["whiteboards", "wb", "canvas"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::DocList(whiteboard)") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/popout/attach/delete whiteboard")
    }
}
