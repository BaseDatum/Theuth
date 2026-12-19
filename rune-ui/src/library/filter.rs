//! Omnibox token parser, filter evaluator, suggestion engine, and relative-time formatter.
//!
//! Ports `crates/desktop/ui/src/components/library/libraryFilter.ts`.
//!
//! Owned by lane `library-core`.

use crate::library::sources_registry::{LibraryItemType, LibraryRow};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FilterToken {
    Type(LibraryItemType),
    Sub(String),
    Project(String),
    Updated(UpdatedWindow),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UpdatedWindow {
    Today,
    Hours(u32),
    Days(u32),
}

impl UpdatedWindow {
    pub fn label(&self) -> String {
        match self {
            Self::Today => "today".into(),
            Self::Hours(h) => format!("{h}h"),
            Self::Days(d) => format!("{d}d"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibrarySort {
    #[default]
    UpdatedDesc,
    UpdatedAsc,
    TitleAsc,
    TitleDesc,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedFilter {
    pub tokens: Vec<FilterToken>,
    pub free_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OmniboxSuggestion {
    Prefix {
        key: &'static str,
        label: &'static str,
        insert: &'static str,
        hint: &'static str,
    },
    Token {
        token: FilterToken,
        label: String,
        description: String,
        active: bool,
    },
}

pub fn parse_filter_input(_raw: &str) -> ParsedFilter {
    todo!("lane library-core: tokenize type:/sub:/project:/updated: tokens + quoted values")
}

pub fn format_token(_token: &FilterToken) -> String {
    todo!("lane library-core: format FilterToken back into canonical token text")
}

pub fn matches_row(
    _row: &LibraryRow,
    _tokens: &[FilterToken],
    _free_text: &str,
    _space_projects: Option<&[String]>,
    _now_ms: u64,
) -> bool {
    todo!("lane library-core: evaluate type, sub, project, updated, space-lens, and free-text filter")
}

pub fn sort_rows(_rows: &mut [&LibraryRow], _sort: LibrarySort) {
    todo!("lane library-core: sort rows by UpdatedDesc/UpdatedAsc/TitleAsc/TitleDesc")
}

pub fn get_omnibox_suggestions(
    _input: &str,
    _tokens: &[FilterToken],
    _available_types: &[LibraryItemType],
    _projects: &[String],
) -> Vec<OmniboxSuggestion> {
    todo!("lane library-core: compute prefix and token suggestions")
}

pub fn format_relative_updated(_ms: u64, _now_ms: u64) -> String {
    todo!("lane library-core: format just now / Xm ago / Xh ago / Xd ago / Xmo ago / Xy ago / —")
}
