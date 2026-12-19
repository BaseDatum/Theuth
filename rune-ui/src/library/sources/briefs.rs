//! Meeting briefs library source (`components/library/sources/briefs.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct BriefsSource;
pub static SOURCE: BriefsSource = BriefsSource;

impl LibrarySource for BriefsSource {
    fn source_id(&self) -> &'static str { "briefs" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Brief }
    fn aliases(&self) -> &'static [&'static str] { &["briefs", "brief"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::BriefList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/popout/delete brief")
    }
}
