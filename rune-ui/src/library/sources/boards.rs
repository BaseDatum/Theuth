//! Boards library source (`components/library/sources/boards.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct BoardsSource;
pub static SOURCE: BoardsSource = BoardsSource;

impl LibrarySource for BoardsSource {
    fn source_id(&self) -> &'static str { "boards" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Board }
    fn aliases(&self) -> &'static [&'static str] { &["boards"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-a: methods::DocList(board)") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-a: open/popout/attach/delete board")
    }
}
