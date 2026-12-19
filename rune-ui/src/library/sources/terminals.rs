//! Live & node terminals library source (`components/library/sources/terminals.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction};

pub struct TerminalsSource;
pub static SOURCE: TerminalsSource = TerminalsSource;

impl LibrarySource for TerminalsSource {
    fn source_id(&self) -> &'static str { "terminals" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Terminal }
    fn aliases(&self) -> &'static [&'static str] { &["terminals", "term"] }
    fn is_global(&self) -> bool { true }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[
            LibrarySubType { value: "live", label: "Live" },
            LibrarySubType { value: "node", label: "Node" },
        ]
    }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::TerminalsList + MeshStatus") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/popout/spawn node terminal")
    }
}
