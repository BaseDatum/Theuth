//! Meetings library source (`components/library/sources/meetings.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};

pub struct MeetingsSource;
pub static SOURCE: MeetingsSource = MeetingsSource;

impl LibrarySource for MeetingsSource {
    fn source_id(&self) -> &'static str { "meetings" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Meeting }
    fn aliases(&self) -> &'static [&'static str] { &["meetings", "meeting"] }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-b: methods::MeetingList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-b: open/popout/delete meeting")
    }
}
