//! Block tree data model & Yjs `"document-store"` XmlFragment codec.
//!
//! Owned by lane `viewer-editor-core`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocBlockKind {
    Paragraph,
    Heading(u8),
    BulletListItem,
    NumberedListItem,
    CheckListItem { checked: bool },
    Quote,
    CodeBlock { language: String },
    Frontmatter,
    Image { url: String, caption: String },
    File { url: String, name: String, size: u64 },
    Table,
    Divider,
}

#[derive(Clone, Debug)]
pub struct DocBlock {
    pub id: String,
    pub kind: DocBlockKind,
    pub text: String,
    pub indent: u8,
    pub children: Vec<DocBlock>,
}

pub fn decode_blocks(_ydoc: &yrs::Doc) -> Vec<DocBlock> {
    todo!("lane viewer-editor-core: read yrs XmlFragment 'document-store'")
}
