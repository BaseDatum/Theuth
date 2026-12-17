//! Markdown to .docx / .pptx for `doc_export` (contract: docs/design/office-formats-contract.md).

/// An image the markdown references by `name` (a print asset: a rendered diagram, an attachment).
pub struct Asset<'a> {
    /// The name or path the markdown uses (`![](name)`).
    pub name: &'a str,
    /// PNG or JPEG bytes.
    pub bytes: &'a [u8],
}

/// A note or board as a Word document.
pub fn markdown_to_docx(_title: &str, _markdown: &str, _assets: &[Asset<'_>]) -> Result<Vec<u8>, String> {
    Err("docx export is not built yet".into())
}

/// A note or board as a PowerPoint deck (one slide per `##` section).
pub fn markdown_to_pptx(_title: &str, _markdown: &str, _assets: &[Asset<'_>]) -> Result<Vec<u8>, String> {
    Err("pptx export is not built yet".into())
}
