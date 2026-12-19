//! Decks library source (`components/library/sources/decks.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct DecksSource;
pub static SOURCE: DecksSource = DecksSource;

impl LibrarySource for DecksSource {
    fn source_id(&self) -> &'static str { "decks" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Deck }
    fn aliases(&self) -> &'static [&'static str] { &["decks", "dashboard"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::DeckList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/popout/pin/delete deck")
    }
}
