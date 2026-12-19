//! Notebook Asks library source (`components/library/sources/asks.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct AsksSource;
pub static SOURCE: AsksSource = AsksSource;

impl LibrarySource for AsksSource {
    fn source_id(&self) -> &'static str { "asks" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Ask }
    fn aliases(&self) -> &'static [&'static str] { &["asks"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::NotebookAsks") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open ask session")
    }
}
