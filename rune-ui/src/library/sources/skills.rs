//! Skills library source (`components/library/sources/skills.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction};

pub struct SkillsSource;
pub static SOURCE: SkillsSource = SkillsSource;

impl LibrarySource for SkillsSource {
    fn source_id(&self) -> &'static str { "skills" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Skill }
    fn aliases(&self) -> &'static [&'static str] { &["skills"] }
    fn is_global(&self) -> bool { true }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[
            LibrarySubType { value: "local", label: "Local" },
            LibrarySubType { value: "repo", label: "Repo" },
            LibrarySubType { value: "always", label: "Always" },
        ]
    }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-a: methods::ListSkills") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-a: open/use/delete skill")
    }
}
