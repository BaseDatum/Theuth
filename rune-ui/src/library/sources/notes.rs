//! Notes library source (`components/library/sources/notes.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct NotesSource;
pub static SOURCE: NotesSource = NotesSource;

impl LibrarySource for NotesSource {
    fn source_id(&self) -> &'static str { "notes" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Note }
    fn aliases(&self) -> &'static [&'static str] { &["notes", "doc"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-a: methods::DocList(note)") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-a: open/popout/attach/delete note")
    }
}
