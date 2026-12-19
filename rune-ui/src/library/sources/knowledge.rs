//! Knowledge documents library source (`components/library/sources/knowledge.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct KnowledgeSource;
pub static SOURCE: KnowledgeSource = KnowledgeSource;

impl LibrarySource for KnowledgeSource {
    fn source_id(&self) -> &'static str { "knowledge" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Knowledge }
    fn aliases(&self) -> &'static [&'static str] { &["kb", "docs", "wiki"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-a: methods::KnowledgeList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-a: open/popout/delete knowledge doc")
    }
}
