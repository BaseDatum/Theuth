//! Artifacts library source (`components/library/sources/artifacts.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction};

pub struct ArtifactsSource;
pub static SOURCE: ArtifactsSource = ArtifactsSource;

impl LibrarySource for ArtifactsSource {
    fn source_id(&self) -> &'static str { "artifacts" }
    fn item_type(&self) -> LibraryItemType { LibraryItemType::Artifact }
    fn aliases(&self) -> &'static [&'static str] { &["artifacts", "art"] }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[
            LibrarySubType { value: "html", label: "HTML" },
            LibrarySubType { value: "svg", label: "SVG" },
            LibrarySubType { value: "mermaid", label: "Mermaid" },
            LibrarySubType { value: "markdown", label: "Markdown" },
            LibrarySubType { value: "code", label: "Code" },
            LibrarySubType { value: "image", label: "Image" },
            LibrarySubType { value: "3d", label: "3D" },
            LibrarySubType { value: "typst", label: "Typst" },
        ]
    }
    fn fetch(&self, _s: &mut State) { todo!("lane library-sources-a: methods::ListArtifacts") }
    fn execute_action(&self, _s: &mut State, _row: &LibraryRow, _action: RowAction, _tx: &mut Tx) {
        todo!("lane library-sources-a: open/popout/attach artifact")
    }
}
