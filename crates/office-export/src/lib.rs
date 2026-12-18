//! Markdown to .docx / .pptx for `doc_export` (contract: docs/design/office-formats-contract.md).
//!
//! Both writers walk one block tree ([`ir::parse`]): CommonMark plus GFM tables, strikethrough,
//! task lists and footnotes. Pictures come from `assets` by the name the markdown uses; a
//! missing or non-PNG/JPEG picture prints as `[image: …]` text. Total over any markdown.

mod docx;
mod image;
mod ir;
mod pptx;

/// An image the markdown references by `name` (a print asset: a rendered diagram, an attachment).
pub struct Asset<'a> {
    /// The name or path the markdown uses (`![](name)`).
    pub name: &'a str,
    /// PNG or JPEG bytes.
    pub bytes: &'a [u8],
}

/// A note or board as a Word document.
pub fn markdown_to_docx(
    title: &str,
    markdown: &str,
    assets: &[Asset<'_>],
) -> Result<Vec<u8>, String> {
    docx::write(title, &ir::parse(markdown), assets)
}

/// A note or board as a PowerPoint deck (one slide per `##` section).
pub fn markdown_to_pptx(
    title: &str,
    markdown: &str,
    assets: &[Asset<'_>],
) -> Result<Vec<u8>, String> {
    pptx::write(title, &ir::parse(markdown), assets)
}
