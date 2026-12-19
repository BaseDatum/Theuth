//! Omnibox token parser, filter evaluator, suggestion engine, and relative-time formatter.
//!
//! Ports `crates/desktop/ui/src/components/library/libraryFilter.ts`.
//!
//! INVARIANT: Secrets (`type:secret` / `type:secrets`) are strictly rejected by token parsing,
//! normalization, suggestions, and filtering — secrets live exclusively on `/secrets`.
//!
//! Owned by lane `library-core`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, is_row_global, resolve_sub_type, resolve_type_alias,
    sub_types_for_types,
};

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;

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
    Updated,
    Name,
    Type,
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

/// Strip matching surrounding quotes (`"..."` or `'...'`).
fn unquote(v: &str) -> &str {
    let bytes = v.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

/// Parse an `updated:` value (`today`, `<N>h`, `<N>d`, `<N>w`) into an [`UpdatedWindow`].
pub fn parse_updated_window(raw: &str) -> Option<UpdatedWindow> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s == "today" {
        return Some(UpdatedWindow::Today);
    }
    let unit = *s.as_bytes().last()?;
    let num_str = &s[..s.len() - 1];
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let amount: u32 = num_str.parse().ok()?;
    if amount == 0 {
        return None;
    }
    match unit {
        b'h' => Some(UpdatedWindow::Hours(amount)),
        b'd' => Some(UpdatedWindow::Days(amount)),
        b'w' => Some(UpdatedWindow::Days(amount.saturating_mul(7))),
        _ => None,
    }
}

/// Compute the inclusive cutoff timestamp (Unix ms) for an [`UpdatedWindow`] at `now_ms`.
/// Rows with `row.updated_ms >= cutoff` match.
pub fn parse_updated_cutoff(window: &UpdatedWindow, now_ms: u64) -> u64 {
    match window {
        UpdatedWindow::Today => {
            let offset_ms = crate::bg::local_utc_offset_ms(now_ms as i64);
            let local_ms = (now_ms as i64).saturating_add(offset_ms);
            let local_midnight = local_ms - local_ms.rem_euclid(DAY_MS as i64);
            local_midnight.saturating_sub(offset_ms).max(0) as u64
        }
        UpdatedWindow::Hours(h) => now_ms.saturating_sub(u64::from(*h).saturating_mul(HOUR_MS)),
        UpdatedWindow::Days(d) => now_ms.saturating_sub(u64::from(*d).saturating_mul(DAY_MS)),
    }
}

/// Try to parse a single `key:value` segment into a [`FilterToken`].
/// Returns `None` if the key is unrecognized or the value is invalid (including `type:secret`).
pub fn parse_single_token(segment: &str) -> Option<FilterToken> {
    let trimmed = segment.trim();
    let colon = trimmed.find(':')?;
    if colon == 0 {
        return None;
    }
    let key = trimmed[..colon].to_ascii_lowercase();
    let raw_val = unquote(trimmed[colon + 1..].trim()).trim();
    if raw_val.is_empty() {
        return None;
    }

    match key.as_str() {
        "type" => resolve_type_alias(raw_val).map(FilterToken::Type),
        "sub" => resolve_sub_type(raw_val).map(FilterToken::Sub),
        "project" => Some(FilterToken::Project(raw_val.to_string())),
        "updated" => parse_updated_window(raw_val).map(FilterToken::Updated),
        _ => None,
    }
}

/// Split `raw` into segments on whitespace outside matching `"..."` or `'...'` quotes
/// (matching `/(?:[^\s"']+|"[^"]*"|'[^']*')+/g` in `libraryFilter.ts`).
fn split_query_segments(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut iter = raw.char_indices().peekable();

    while let Some(&(start, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
            continue;
        }
        let mut quote: Option<char> = None;
        let mut end = start;
        while let Some(&(idx, c)) = iter.peek() {
            if let Some(q) = quote {
                iter.next();
                end = idx + c.len_utf8();
                if c == q {
                    quote = None;
                }
            } else if c.is_whitespace() {
                break;
            } else {
                iter.next();
                end = idx + c.len_utf8();
                if c == '"' || c == '\'' {
                    // Only open quote mode if a closing quote exists ahead.
                    if raw[end..].contains(c) {
                        quote = Some(c);
                    }
                }
            }
        }
        if end > start {
            out.push(&raw[start..end]);
        }
    }

    out
}

/// Tokenize a raw query string into structured [`FilterToken`]s plus remaining free text.
/// Supports quoted values like `project:"my app"`. Invalid tokens (e.g. `type:secret`) remain plain text.
pub fn parse_filter_input(raw: &str) -> ParsedFilter {
    let mut tokens = Vec::new();
    let mut free_parts = Vec::new();

    for part in split_query_segments(raw) {
        if let Some(tok) = parse_single_token(part) {
            tokens.push(tok);
        } else {
            free_parts.push(part);
        }
    }

    ParsedFilter {
        tokens,
        free_text: free_parts.join(" "),
    }
}

/// Format a [`FilterToken`] back into canonical `key:value` text (quoting values containing spaces).
pub fn format_token(token: &FilterToken) -> String {
    match token {
        FilterToken::Type(ty) => format!("type:{}", ty.token()),
        FilterToken::Sub(sub) => {
            if sub.chars().any(char::is_whitespace) {
                format!("sub:\"{sub}\"")
            } else {
                format!("sub:{sub}")
            }
        }
        FilterToken::Project(proj) => {
            if proj.chars().any(char::is_whitespace) {
                format!("project:\"{proj}\"")
            } else {
                format!("project:{proj}")
            }
        }
        FilterToken::Updated(win) => format!("updated:{}", win.label()),
    }
}

/// Format active tokens and free text back into a single `/library?q=` string.
pub fn format_filter_query(tokens: &[FilterToken], free_text: &str) -> String {
    let mut parts: Vec<String> = tokens.iter().map(format_token).collect();
    let trimmed = free_text.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_string());
    }
    parts.join(" ")
}

/// Extract a completed trailing token when the user types a trailing space (e.g. `"type:note "`),
/// preserving any leading free text (`"budget type:note "` → `(Type(Note), "budget")`).
pub fn extract_completed_token_on_space(input: &str) -> Option<(FilterToken, String)> {
    if !input.chars().last().is_some_and(char::is_whitespace) {
        return None;
    }
    let trimmed_end = input.trim_end();
    if trimmed_end.is_empty() {
        return None;
    }

    let segments = split_query_segments(trimmed_end);
    let last = *segments.last()?;
    let token = parse_single_token(last)?;
    let prefix_len = trimmed_end.len().saturating_sub(last.len());
    let remaining = trimmed_end[..prefix_len].trim().to_string();
    Some((token, remaining))
}

/// Add or replace a token in `tokens`. `Project` and `Updated` are single-valued; `Type` and `Sub`
/// are multi-valued without duplicates.
pub fn upsert_token(tokens: &[FilterToken], next: FilterToken) -> Vec<FilterToken> {
    let mut out = tokens.to_vec();
    match &next {
        FilterToken::Type(_) | FilterToken::Sub(_) => {
            if !out.contains(&next) {
                out.push(next);
            }
        }
        FilterToken::Project(_) => {
            out.retain(|t| !matches!(t, FilterToken::Project(_)));
            out.push(next);
        }
        FilterToken::Updated(_) => {
            out.retain(|t| !matches!(t, FilterToken::Updated(_)));
            out.push(next);
        }
    }
    out
}

/// Toggle a `type:` token on or off.
pub fn toggle_type_token(tokens: &[FilterToken], item_type: LibraryItemType) -> Vec<FilterToken> {
    let target = FilterToken::Type(item_type);
    if tokens.contains(&target) {
        tokens.iter().filter(|t| *t != &target).cloned().collect()
    } else {
        let mut out = tokens.to_vec();
        out.push(target);
        out
    }
}

/// Toggle a `sub:` token on or off (normalized lowercase).
pub fn toggle_sub_token(tokens: &[FilterToken], sub: &str) -> Vec<FilterToken> {
    let norm = sub.trim().to_ascii_lowercase();
    let target = FilterToken::Sub(norm);
    if tokens.contains(&target) {
        tokens.iter().filter(|t| *t != &target).cloned().collect()
    } else {
        let mut out = tokens.to_vec();
        out.push(target);
        out
    }
}

/// Clear all `type:` tokens (clicking the "All" chip).
pub fn clear_type_tokens(tokens: &[FilterToken]) -> Vec<FilterToken> {
    tokens
        .iter()
        .filter(|t| !matches!(t, FilterToken::Type(_)))
        .cloned()
        .collect()
}

/// Clear all `sub:` tokens.
pub fn clear_sub_tokens(tokens: &[FilterToken]) -> Vec<FilterToken> {
    tokens
        .iter()
        .filter(|t| !matches!(t, FilterToken::Sub(_)))
        .cloned()
        .collect()
}

/// Set or clear the single `project:` token.
pub fn set_project_token(tokens: &[FilterToken], project: Option<&str>) -> Vec<FilterToken> {
    let mut out: Vec<FilterToken> = tokens
        .iter()
        .filter(|t| !matches!(t, FilterToken::Project(_)))
        .cloned()
        .collect();
    if let Some(p) = project.map(str::trim).filter(|p| !p.is_empty()) {
        out.push(FilterToken::Project(p.to_string()));
    }
    out
}

/// Set or clear the single `updated:` token.
pub fn set_updated_token(tokens: &[FilterToken], updated: Option<UpdatedWindow>) -> Vec<FilterToken> {
    let mut out: Vec<FilterToken> = tokens
        .iter()
        .filter(|t| !matches!(t, FilterToken::Updated(_)))
        .cloned()
        .collect();
    if let Some(w) = updated {
        out.push(FilterToken::Updated(w));
    }
    out
}

/// Remove the token at `index`, if in bounds.
pub fn remove_token_at(tokens: &[FilterToken], index: usize) -> Vec<FilterToken> {
    let mut out = tokens.to_vec();
    if index < out.len() {
        out.remove(index);
    }
    out
}

/// Derived filter state extracted from a token list so chips, dropdowns, and omnibox share one
/// source of truth (`readFilterValues` in `libraryFilter.ts`).
#[derive(Clone, Debug, Default)]
pub struct ExtractedTokens<'a> {
    pub types: BTreeSet<LibraryItemType>,
    pub subs: BTreeSet<String>,
    pub project: Option<&'a str>,
    pub updated: Option<&'a UpdatedWindow>,
}

pub fn read_filter_values(tokens: &[FilterToken]) -> ExtractedTokens<'_> {
    let mut extracted = ExtractedTokens::default();
    for tok in tokens {
        match tok {
            FilterToken::Type(ty) => {
                extracted.types.insert(*ty);
            }
            FilterToken::Sub(sub) => {
                extracted.subs.insert(sub.trim().to_ascii_lowercase());
            }
            FilterToken::Project(proj) => {
                extracted.project = Some(proj.as_str());
            }
            FilterToken::Updated(win) => {
                extracted.updated = Some(win);
            }
        }
    }
    extracted
}

/// Evaluate whether `row` matches space-lens, `updated:`, `project:`, and free-text criteria
/// (ignoring `type:` and `sub:` tokens so type chip counts remain informative while toggling chips).
pub fn matches_row_base(
    row: &LibraryRow,
    tokens: &[FilterToken],
    free_text: &str,
    space_projects: Option<&[String]>,
    now_ms: u64,
) -> bool {
    let vals = read_filter_values(tokens);

    // Space-lens filtering: global sources (skills, live/node terminals) pass through unless an
    // explicit `project:` token is active.
    if let Some(allowed) = space_projects
        && !is_row_global(row)
    {
        let row_proj = row
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        match row_proj {
            Some(p) if allowed.iter().any(|a| a.trim() == p) => {}
            _ => return false,
        }
    }

    if let Some(window) = vals.updated {
        let cutoff = parse_updated_cutoff(window, now_ms);
        if row.updated_ms == 0 || row.updated_ms < cutoff {
            return false;
        }
    }

    if let Some(proj) = vals.project {
        let target = proj.trim();
        let row_proj = row.project.as_deref().map(str::trim);
        if !row_proj.is_some_and(|rp| rp.eq_ignore_ascii_case(target)) {
            return false;
        }
    }

    let needle = free_text.trim().to_lowercase();
    if !needle.is_empty() {
        let title_hit = row.title.to_lowercase().contains(&needle);
        let subtitle_hit = row
            .subtitle
            .as_deref()
            .is_some_and(|s| s.to_lowercase().contains(&needle));
        let blob_hit = !row.search_text.is_empty()
            && row.search_text.to_lowercase().contains(&needle);
        if !(title_hit || subtitle_hit || blob_hit) {
            return false;
        }
    }

    true
}

/// Evaluate all filter criteria (`type:`, `sub:`, `project:`, `updated:`, space lens, and free text)
/// against a single [`LibraryRow`].
pub fn matches_row(
    row: &LibraryRow,
    tokens: &[FilterToken],
    free_text: &str,
    space_projects: Option<&[String]>,
    now_ms: u64,
) -> bool {
    if !matches_row_base(row, tokens, free_text, space_projects, now_ms) {
        return false;
    }

    let vals = read_filter_values(tokens);

    if !vals.types.is_empty() && !vals.types.contains(&row.item_type) {
        return false;
    }

    if !vals.subs.is_empty() {
        let row_sub = row
            .sub_type
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase());
        match row_sub {
            Some(ref s) if vals.subs.contains(s) => {}
            _ => return false,
        }
    }

    true
}

/// Case-insensitive title comparator matching `Intl.Collator(undefined, { sensitivity: 'base' })`.
fn cmp_title(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

fn type_rank(ty: LibraryItemType) -> usize {
    LibraryItemType::ALL
        .iter()
        .position(|&t| t == ty)
        .unwrap_or(usize::MAX)
}

/// Sort rows in place according to [`LibrarySort`] (matches `sortLibraryItemsInPlace` in `libraryFilter.ts`).
pub fn sort_rows(rows: &mut [&LibraryRow], sort: LibrarySort) {
    match sort {
        LibrarySort::Updated => {
            rows.sort_by(|a, b| {
                b.updated_ms
                    .cmp(&a.updated_ms)
                    .then_with(|| cmp_title(&a.title, &b.title))
            });
        }
        LibrarySort::Name => {
            rows.sort_by(|a, b| {
                cmp_title(&a.title, &b.title).then_with(|| b.updated_ms.cmp(&a.updated_ms))
            });
        }
        LibrarySort::Type => {
            rows.sort_by(|a, b| {
                type_rank(a.item_type)
                    .cmp(&type_rank(b.item_type))
                    .then_with(|| b.updated_ms.cmp(&a.updated_ms))
                    .then_with(|| cmp_title(&a.title, &b.title))
            });
        }
    }
}

/// Full filter + count + sort result mirroring `applyLibraryFilter` in `libraryFilter.ts`.
pub struct FilteredLibrary<'a> {
    pub rows: Vec<&'a LibraryRow>,
    pub all_count: usize,
    pub counts_by_type: BTreeMap<LibraryItemType, usize>,
    pub counts_by_sub: BTreeMap<String, usize>,
}

/// End-to-end filter & sort pipeline returning matched rows plus live chip & sub-type counts.
pub fn apply_filter<'a>(
    rows: &[&'a LibraryRow],
    tokens: &[FilterToken],
    free_text: &str,
    sort: LibrarySort,
    space_projects: Option<&[String]>,
    now_ms: u64,
) -> FilteredLibrary<'a> {
    let vals = read_filter_values(tokens);
    let has_types = !vals.types.is_empty();
    let has_subs = !vals.subs.is_empty();

    let mut counts_by_type = BTreeMap::new();
    for &ty in LibraryItemType::ALL {
        counts_by_type.insert(ty, 0usize);
    }
    let mut counts_by_sub: BTreeMap<String, usize> = BTreeMap::new();
    let mut matched = Vec::new();
    let mut all_count = 0usize;

    for &row in rows {
        if !matches_row_base(row, tokens, free_text, space_projects, now_ms) {
            continue;
        }
        all_count += 1;
        *counts_by_type.entry(row.item_type).or_insert(0) += 1;

        if has_types && !vals.types.contains(&row.item_type) {
            continue;
        }

        if let Some(sub) = row.sub_type.as_deref().filter(|s| !s.is_empty()) {
            let sub_lower = sub.trim().to_ascii_lowercase();
            *counts_by_sub.entry(sub_lower.clone()).or_insert(0) += 1;
            if has_subs && !vals.subs.contains(&sub_lower) {
                continue;
            }
        } else if has_subs {
            continue;
        }

        matched.push(row);
    }

    sort_rows(&mut matched, sort);

    FilteredLibrary {
        rows: matched,
        all_count,
        counts_by_type,
        counts_by_sub,
    }
}

/// Compute autocomplete suggestions for the omnibox based on the current input text,
/// active tokens, available item types, and known project names.
pub fn get_omnibox_suggestions(
    input: &str,
    tokens: &[FilterToken],
    available_types: &[LibraryItemType],
    projects: &[String],
) -> Vec<OmniboxSuggestion> {
    let types_pool: &[LibraryItemType] = if available_types.is_empty() {
        LibraryItemType::ALL
    } else {
        available_types
    };

    let trimmed_start = input.trim_start();
    let fragment = match trimmed_start.rfind(' ') {
        Some(idx) => &trimmed_start[idx + 1..],
        None => trimmed_start,
    };
    let lower = fragment.to_ascii_lowercase();
    let vals = read_filter_values(tokens);

    if let Some(colon) = lower.find(':') {
        let key = &lower[..colon];
        let val_query = unquote(&lower[colon + 1..]);

        if key == "type" {
            let mut matched: Vec<LibraryItemType> = types_pool
                .iter()
                .copied()
                .filter(|ty| {
                    val_query.is_empty()
                        || ty.token().contains(val_query)
                        || ty.plural().to_ascii_lowercase().contains(val_query)
                })
                .collect();

            if !val_query.is_empty() {
                matched.sort_by_key(|ty| {
                    let is_prefix = ty.token().starts_with(val_query)
                        || ty.plural().to_ascii_lowercase().starts_with(val_query);
                    usize::from(!is_prefix)
                });
            }

            return matched
                .into_iter()
                .map(|ty| OmniboxSuggestion::Token {
                    token: FilterToken::Type(ty),
                    label: format!("type:{}", ty.token()),
                    description: ty.plural().to_string(),
                    active: vals.types.contains(&ty),
                })
                .collect();
        }

        if key == "sub" {
            let relevant_types: Vec<LibraryItemType> = if !vals.types.is_empty() {
                vals.types.iter().copied().collect()
            } else {
                types_pool.to_vec()
            };
            let mut matched = sub_types_for_types(&relevant_types);
            matched.retain(|st| {
                val_query.is_empty()
                    || st.value.to_ascii_lowercase().contains(val_query)
                    || st.label.to_ascii_lowercase().contains(val_query)
            });

            if !val_query.is_empty() {
                matched.sort_by_key(|st| {
                    let is_prefix = st.value.to_ascii_lowercase().starts_with(val_query)
                        || st.label.to_ascii_lowercase().starts_with(val_query);
                    usize::from(!is_prefix)
                });
            }

            return matched
                .into_iter()
                .map(|st| {
                    let val_lower = st.value.to_ascii_lowercase();
                    OmniboxSuggestion::Token {
                        active: vals.subs.contains(&val_lower),
                        token: FilterToken::Sub(val_lower.clone()),
                        label: format!("sub:{val_lower}"),
                        description: st.label.to_string(),
                    }
                })
                .collect();
        }

        if key == "project" {
            let mut matched: Vec<&String> = projects
                .iter()
                .filter(|p| val_query.is_empty() || p.to_ascii_lowercase().contains(val_query))
                .collect();

            if !val_query.is_empty() {
                matched.sort_by_key(|p| usize::from(!p.to_ascii_lowercase().starts_with(val_query)));
            }

            return matched
                .into_iter()
                .map(|p| {
                    let tok = FilterToken::Project(p.clone());
                    let label = format_token(&tok);
                    let active = vals
                        .project
                        .is_some_and(|ap| ap.eq_ignore_ascii_case(p));
                    OmniboxSuggestion::Token {
                        token: tok,
                        label,
                        description: "Project".to_string(),
                        active,
                    }
                })
                .collect();
        }

        if key == "updated" {
            let presets = [
                (UpdatedWindow::Today, "today", "Updated today"),
                (UpdatedWindow::Hours(24), "24h", "Last 24 hours"),
                (UpdatedWindow::Days(7), "7d", "Last 7 days"),
                (UpdatedWindow::Days(30), "30d", "Last 30 days"),
            ];

            let mut list: Vec<OmniboxSuggestion> = presets
                .iter()
                .filter(|(_, val, desc)| {
                    val_query.is_empty()
                        || val.contains(val_query)
                        || desc.to_ascii_lowercase().contains(val_query)
                })
                .map(|(win, val, desc)| OmniboxSuggestion::Token {
                    token: FilterToken::Updated(win.clone()),
                    label: format!("updated:{val}"),
                    description: (*desc).to_string(),
                    active: vals.updated == Some(win),
                })
                .collect();

            if let Some(custom) = parse_updated_window(val_query)
                && !presets.iter().any(|(w, _, _)| w == &custom)
            {
                let lbl = custom.label();
                list.insert(
                    0,
                    OmniboxSuggestion::Token {
                        active: vals.updated == Some(&custom),
                        token: FilterToken::Updated(custom),
                        label: format!("updated:{lbl}"),
                        description: format!("Within {lbl}"),
                    },
                );
            }

            return list;
        }

        return Vec::new();
    }

    // No colon yet: suggest matching filter key prefixes.
    let type_prefix = OmniboxSuggestion::Prefix {
        key: "type",
        label: "type:",
        insert: "type:",
        hint: "Filter by item type",
    };
    let sub_prefix = OmniboxSuggestion::Prefix {
        key: "sub",
        label: "sub:",
        insert: "sub:",
        hint: "Filter by sub-type",
    };
    let project_prefix = OmniboxSuggestion::Prefix {
        key: "project",
        label: "project:",
        insert: "project:",
        hint: "Filter by project",
    };
    let updated_prefix = OmniboxSuggestion::Prefix {
        key: "updated",
        label: "updated:",
        insert: "updated:",
        hint: "Filter by recency (24h, 7d, 30d, today)",
    };

    let active_types_vec: Vec<LibraryItemType> = vals.types.iter().copied().collect();
    let has_active_type_subs =
        !active_types_vec.is_empty() && !sub_types_for_types(&active_types_vec).is_empty();
    let has_any_subs = !sub_types_for_types(types_pool).is_empty();

    if lower.is_empty() {
        return if has_active_type_subs {
            vec![type_prefix, sub_prefix, project_prefix, updated_prefix]
        } else {
            vec![type_prefix, project_prefix, updated_prefix]
        };
    }

    let candidates = if has_any_subs {
        vec![type_prefix, sub_prefix, project_prefix, updated_prefix]
    } else {
        vec![type_prefix, project_prefix, updated_prefix]
    };

    candidates
        .into_iter()
        .filter(|s| matches!(s, OmniboxSuggestion::Prefix { key, .. } if key.starts_with(&lower)))
        .collect()
}

/// Replace the trailing fragment of `input` (after the last space) with `replacement`.
pub fn replace_trailing_fragment(input: &str, replacement: &str) -> String {
    match input.rfind(' ') {
        Some(idx) => format!("{}{replacement}", &input[..=idx]),
        None => replacement.to_string(),
    }
}

/// Remove the trailing fragment of `input` (after the last space), returning the remaining free text.
pub fn strip_trailing_fragment(input: &str) -> String {
    match input.rfind(' ') {
        Some(idx) => input[..idx].trim_end().to_string(),
        None => String::new(),
    }
}

/// Compact relative time string (`just now`, `5m ago`, `2h ago`, `3d ago`, `2mo ago`, `1y ago`,
/// or `—` when unknown). Exact port of `formatRelativeUpdated` in `libraryFilter.ts`.
pub fn format_relative_updated(ms: u64, now_ms: u64) -> String {
    if ms == 0 {
        return "—".into();
    }
    let diff = now_ms.saturating_sub(ms);
    if diff < 60_000 {
        return "just now".into();
    }
    let mins = diff / 60_000;
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = hours / 24;
    if days < 30 {
        return format!("{days}d ago");
    }
    let months = days / 30;
    if months < 12 {
        return format!("{months}mo ago");
    }
    let years = days / 365;
    format!("{years}y ago")
}
