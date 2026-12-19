//! Notebooks library source (`components/library/sources/notebooks.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct NotebooksSource;
pub static SOURCE: NotebooksSource = NotebooksSource;

impl LibrarySource for NotebooksSource {
    fn source_id(&self) -> &'static str { "notebooks" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Notebook }
    fn aliases(&self) -> &'static [&'static str] { &["notebooks", "nb"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::NotebookList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/popout/delete notebook")
    }
}
