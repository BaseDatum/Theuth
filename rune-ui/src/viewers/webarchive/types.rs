//! Web Archive viewer UI types & format tabs.
//!
//! Owned by lane `viewer-webarchive`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveFormatTab {
    #[default]
    Reader,
    Html,
    Screenshot,
    Links,
    Metadata,
    Raw,
}
