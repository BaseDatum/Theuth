//! Terminal history library source (`components/library/sources/terminalHistory.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction};

pub struct TerminalHistorySource;
pub static SOURCE: TerminalHistorySource = TerminalHistorySource;

impl LibrarySource for TerminalHistorySource {
    fn source_id(&self) -> &'static str { "terminal_history" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Terminal }
    fn aliases(&self) -> &'static [&'static str] { &[] }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[LibrarySubType { value: "history", label: "History" }]
    }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::TerminalHistoryList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/pin/delete terminal history record")
    }
}
