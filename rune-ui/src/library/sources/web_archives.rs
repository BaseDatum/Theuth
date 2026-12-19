//! Web Archives library source (`components/library/sources/webArchives.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction};

pub struct WebArchivesSource;
pub static SOURCE: WebArchivesSource = WebArchivesSource;

impl LibrarySource for WebArchivesSource {
    fn source_id(&self) -> &'static str { "web_archives" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Archive }
    fn aliases(&self) -> &'static [&'static str] { &["archives", "web", "webarchive", "web-archive"] }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[
            LibrarySubType { value: "unread", label: "Unread" },
            LibrarySubType { value: "later", label: "Read later" },
            LibrarySubType { value: "read", label: "Read" },
            LibrarySubType { value: "credentialed", label: "Credentialed" },
            LibrarySubType { value: "partial", label: "Partial" },
            LibrarySubType { value: "failed", label: "Failed" },
        ]
    }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-a: methods::WebArchiveList") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-a: open/popout/delete web archive")
    }
}
