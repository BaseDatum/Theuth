//! Front Page RPC store, search, limits, deep-link parsing, paste-link resolution,
//! and attach-reference formatting.
//!
//! Port of `crates/desktop/ui/src/components/decks/frontpage-rpc.ts` plus Front Page
//! helpers from `lib/attach.ts` and `lib/deep-links.ts`.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::app::State;
use crate::bg::local_utc_offset_ms;
use crate::composer::attach::{AttachKind, AttachRef};
use crate::deck::format::{epoch_ms_to_civil_utc, to_epoch_ms};
use crate::deck::rpc;
use crate::deck::types::{DeckAnchor, FrontpageAttachInput, ParsedFrontpageLink};
use crate::rpc::RpcError;
use crate::wire::methods::{FrontpageGet, FrontpageSearch};
use crate::wire::types::{
    DeckInvokeLimits, FrontpageGetResult, FrontpageSearchResult,
};

// ---------------------------------------------------------------------------
// Front Page configuration & settings data models (`frontpage-rpc.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrontPageWeight {
    Low,
    #[default]
    Normal,
    High,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontPageFeedOutcome {
    #[default]
    Ok,
    Empty,
    Error,
    Disabled,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontPageFeedRow {
    pub url: String,
    pub name: String,
    #[serde(default)]
    pub weight: FrontPageWeight,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<FrontPageFeedOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fetched_at: Option<String>,
    #[serde(default)]
    pub item_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrontPageLimits {
    pub invoke_usd_per_day: f64,
    pub invoke_calls_per_day: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrontPageSpend {
    pub today_usd: f64,
    pub today_calls: u32,
    #[serde(default)]
    pub month_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edition_usd: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrontPageModelPricing {
    pub id: String,
    pub label: String,
    pub est_edition_usd: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontPageLastImport {
    pub at: String,
    pub added: usize,
    pub skipped: usize,
    pub duplicates: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrontPageConfigData {
    #[serde(default)]
    pub feeds: Vec<FrontPageFeedRow>,
    #[serde(default)]
    pub guidance: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub limits: FrontPageLimits,
    #[serde(default)]
    pub spend: FrontPageSpend,
    #[serde(default)]
    pub available_models: Vec<FrontPageModelPricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_import: Option<FrontPageLastImport>,
    #[serde(default)]
    pub kept_days: u32,
}

/// Parameters for `frontpage.search` (`frontpage-rpc.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrontpageSearchParams {
    pub query: Option<String>,
    pub deck: Option<String>,
    pub kind: Option<String>,
    pub feed: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub cited: Option<bool>,
    pub limit: Option<u64>,
}

/// Parameters for `deck_limits_set` (`frontpage-rpc.ts`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeckLimitsSetParams {
    pub invoke_usd_per_day: Option<f64>,
    pub invoke_calls_per_day: Option<u32>,
}

// ---------------------------------------------------------------------------
// Module-level cache + local resolver hook (for tests/fixtures)
// ---------------------------------------------------------------------------

type LocalFrontpageResolver = Box<dyn Fn(&str) -> Option<FrontpageGetResult> + Send + Sync>;

#[derive(Default)]
struct FrontpageStore {
    by_ref: BTreeMap<String, FrontpageGetResult>,
    last_search: Option<FrontpageSearchResult>,
    search_loading: bool,
    last_error: Option<String>,
    local_resolver: Option<LocalFrontpageResolver>,
}

static FRONTPAGE_STORE: OnceLock<Mutex<FrontpageStore>> = OnceLock::new();

fn fp_lock() -> &'static Mutex<FrontpageStore> {
    FRONTPAGE_STORE.get_or_init(|| Mutex::new(FrontpageStore::default()))
}

fn with_fp<R>(f: impl FnOnce(&mut FrontpageStore) -> R) -> R {
    let mut g = match fp_lock().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    f(&mut g)
}

/// Register an optional in-memory resolver for `frontpage_get` (matches `__setFrontpageLocalResolver`
/// in `frontpage-rpc.ts` for offline fixtures and scenes).
pub fn set_local_resolver(resolver: Option<LocalFrontpageResolver>) {
    with_fp(|st| {
        st.local_resolver = resolver;
    });
}

/// Look up a cached `FrontpageGetResult` by ref string (`"latest"`, `"story:st-..."`, `"item:it-..."`, `"edition:12"`).
pub fn cached_ref(ref_str: &str) -> Option<FrontpageGetResult> {
    with_fp(|st| st.by_ref.get(ref_str).cloned())
}

/// Read the latest `frontpage.search` result and loading flag.
pub fn last_search_result() -> (Option<FrontpageSearchResult>, bool) {
    with_fp(|st| (st.last_search.clone(), st.search_loading))
}

/// Read the last frontpage RPC error (if any).
pub fn last_error() -> Option<String> {
    with_fp(|st| st.last_error.clone())
}

// ---------------------------------------------------------------------------
// Frozen seam & RPC functions
// ---------------------------------------------------------------------------

/// Frozen seam: ensure the default latest Front Page edition is loaded into `s.deck.frontpage`.
pub fn ensure_loaded(s: &mut State, tx: &mut Tx) {
    if s.deck.frontpage.is_some() || s.deck.frontpage_loading {
        return;
    }
    load_frontpage_ref(s, "latest", tx);
}

/// Load any Front Page ref (`"latest"`, `"edition:N"`, `"story:st-..."`, `"item:it-..."`)
/// and store it into both the cache and `s.deck.frontpage`.
pub fn load_frontpage_ref(s: &mut State, ref_str: &str, tx: &mut Tx) {
    let key = ref_str.trim();
    let target = if key.is_empty() { "latest" } else { key };
    s.deck.frontpage_loading = true;
    with_fp(|st| st.last_error = None);

    frontpage_get(s, target, tx, move |s, res, _tx| {
        s.deck.frontpage_loading = false;
        match res {
            Ok(data) => {
                s.deck.frontpage = Some(data);
            }
            Err(err) => {
                with_fp(|st| st.last_error = Some(err.message));
            }
        }
    });
}

/// Call `frontpage.get(ref)` (or the local resolver if registered) and cache the result.
pub fn frontpage_get(
    s: &mut State,
    ref_str: &str,
    tx: &mut Tx,
    on_done: impl FnOnce(&mut State, Result<FrontpageGetResult, RpcError>, &mut Tx) + Send + 'static,
) {
    let trimmed = ref_str.trim().to_string();
    let local_hit = with_fp(|st| {
        st.local_resolver
            .as_ref()
            .and_then(|resolver| resolver(&trimmed))
    });

    if let Some(hit) = local_hit {
        with_fp(|st| {
            st.by_ref.insert(trimmed.clone(), hit.clone());
        });
        on_done(s, Ok(hit), tx);
        return;
    }

    let cache_key = trimmed.clone();
    s.rpc
        .call::<FrontpageGet>((trimmed,), move |s, res, tx| {
            if let Ok(ref val) = res {
                with_fp(|st| {
                    st.by_ref.insert(cache_key, val.clone());
                });
            }
            on_done(s, res, tx);
        });
}

/// Call `frontpage.search(...)` and cache the results for the Front Page archive search panel.
pub fn frontpage_search(
    s: &mut State,
    params: FrontpageSearchParams,
    on_done: impl FnOnce(&mut State, Result<FrontpageSearchResult, RpcError>, &mut Tx) + Send + 'static,
) {
    with_fp(|st| {
        st.search_loading = true;
        st.last_error = None;
    });
    if let Some(q) = params.query.as_deref() {
        s.deck.frontpage_query = q.to_string();
    }

    s.rpc.call::<FrontpageSearch>(
        (
            params.query,
            params.deck,
            params.kind,
            params.feed,
            params.since,
            params.until,
            params.cited,
            params.limit,
        ),
        move |s, res, tx| {
            with_fp(|st| {
                st.search_loading = false;
                match &res {
                    Ok(result) => {
                        st.last_search = Some(result.clone());
                    }
                    Err(err) => {
                        st.last_error = Some(err.message.clone());
                    }
                }
            });
            on_done(s, res, tx);
        },
    );
}

/// Update daily `invoke` spend & call limits for the Front Page deck (`deck_limits_set`).
pub fn deck_limits_set(
    s: &mut State,
    deck_id: &str,
    params: DeckLimitsSetParams,
    on_done: impl FnOnce(&mut State, Result<DeckInvokeLimits, RpcError>, &mut Tx) + Send + 'static,
) {
    rpc::deck_limits_set(
        s,
        deck_id,
        params.invoke_usd_per_day,
        params.invoke_calls_per_day,
        on_done,
    );
}

// ---------------------------------------------------------------------------
// Deep-link parsing & paste-link resolution (`frontpage-rpc.ts`, `deep-links.ts`)
// ---------------------------------------------------------------------------

/// Parse a Deck subpath anchor (e.g. `"story/st-abc123"`, `"edition/42"`, `"item/it-xyz"`,
/// `"section/s1"`, `"settings"`).
pub fn parse_deck_subpath_anchor(subpath: &str) -> Option<DeckAnchor> {
    let cleaned = subpath
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if cleaned.is_empty() {
        return None;
    }

    let mut parts = cleaned.splitn(2, '/');
    let head = parts.next()?.to_ascii_lowercase();
    let tail = parts.next().map(str::trim).filter(|s| !s.is_empty());

    match head.as_str() {
        "story" => tail.map(|id| DeckAnchor::Story(id.to_string())),
        "item" => tail.map(|id| DeckAnchor::Item(id.to_string())),
        "edition" => tail
            .and_then(|n| n.parse::<u64>().ok())
            .map(DeckAnchor::Edition),
        "section" => tail.map(|id| DeckAnchor::Section(id.to_string())),
        "settings" => Some(DeckAnchor::Settings),
        _ => {
            // Bare id heuristics (`st-...`, `it-...`, `edition:...`, `story:...`, `item:...`).
            if let Some(rest) = cleaned.strip_prefix("story:") {
                (!rest.is_empty()).then(|| DeckAnchor::Story(rest.to_string()))
            } else if let Some(rest) = cleaned.strip_prefix("item:") {
                (!rest.is_empty()).then(|| DeckAnchor::Item(rest.to_string()))
            } else if let Some(rest) = cleaned.strip_prefix("edition:") {
                rest.parse::<u64>().ok().map(DeckAnchor::Edition)
            } else if cleaned.starts_with("st-") {
                Some(DeckAnchor::Story(cleaned.to_string()))
            } else if cleaned.starts_with("it-") {
                Some(DeckAnchor::Item(cleaned.to_string()))
            } else {
                None
            }
        }
    }
}

/// Convert a `DeckAnchor` into a canonical `frontpage.get` ref string when applicable.
pub fn anchor_to_frontpage_ref(anchor: &DeckAnchor) -> Option<String> {
    match anchor {
        DeckAnchor::Story(id) => Some(if id.starts_with("story:") {
            id.clone()
        } else {
            format!("story:{id}")
        }),
        DeckAnchor::Item(id) => Some(if id.starts_with("item:") {
            id.clone()
        } else {
            format!("item:{id}")
        }),
        DeckAnchor::Edition(n) => Some(format!("edition:{n}")),
        DeckAnchor::Section(_) | DeckAnchor::Settings => None,
    }
}

/// Parse a `theuth://` deep link or app route pointing at a Front Page / Deck anchor.
///
/// Accepts:
/// - `theuth://frontpage/story/st-abc123`
/// - `theuth://decks/<deck_id>/story/st-abc123`
/// - `/frontpage/edition/12`
/// - `/decks/<deck_id>/item/it-xyz`
/// - `story:st-abc123` / `item:it-xyz` / `edition:12`
pub fn parse_frontpage_link(raw: &str) -> Option<ParsedFrontpageLink> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Strip query string / fragment.
    let without_query = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or(trimmed)
        .trim();

    // Direct ref shorthand (`story:...`, `item:...`, `edition:...`).
    if without_query.starts_with("story:")
        || without_query.starts_with("item:")
        || without_query.starts_with("edition:")
    {
        let anchor = parse_deck_subpath_anchor(without_query)?;
        let ref_id = anchor_to_frontpage_ref(&anchor);
        return Some(ParsedFrontpageLink {
            deck_id: None,
            anchor,
            ref_id,
        });
    }

    let path = if let Some(rest) = without_query.strip_prefix("theuth://") {
        rest.trim_start_matches('/')
    } else if let Some(rest) = without_query.strip_prefix("theuth:") {
        rest.trim_start_matches('/')
    } else if without_query.starts_with('/') {
        without_query.trim_start_matches('/')
    } else {
        return None;
    };

    if let Some(sub) = path.strip_prefix("frontpage/") {
        let anchor = parse_deck_subpath_anchor(sub)?;
        let ref_id = anchor_to_frontpage_ref(&anchor);
        return Some(ParsedFrontpageLink {
            deck_id: Some("frontpage".to_string()),
            anchor,
            ref_id,
        });
    }

    if let Some(rest) = path.strip_prefix("decks/") {
        let mut split = rest.splitn(2, '/');
        let deck_id = split.next()?.trim();
        let sub = split.next()?.trim();
        if deck_id.is_empty() || sub.is_empty() {
            return None;
        }
        let anchor = parse_deck_subpath_anchor(sub)?;
        let ref_id = anchor_to_frontpage_ref(&anchor);
        return Some(ParsedFrontpageLink {
            deck_id: Some(deck_id.to_string()),
            anchor,
            ref_id,
        });
    }

    None
}

/// Format an ISO-8601 timestamp into a local-time Front Page dateline (`Apr 12, 08:30`).
pub fn format_frontpage_timestamp(iso: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Some(utc_ms) = to_epoch_ms(iso) else {
        return iso.trim().to_string();
    };
    let local_ms = utc_ms + local_utc_offset_ms(utc_ms);
    let dt = epoch_ms_to_civil_utc(local_ms);
    let mon = MONTHS
        .get(dt.month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    format!("{mon} {}, {:02}:{:02}", dt.day, dt.hour, dt.minute)
}

/// Build an [`AttachRef`] of kind [`AttachKind::Frontpage`] matching `lib/attach.ts:frontpageRef`.
pub fn frontpage_ref(input: &FrontpageAttachInput) -> AttachRef {
    let title = input.title.trim();
    AttachRef {
        kind: AttachKind::Frontpage,
        id: input.ref_id.trim().to_string(),
        title: if title.is_empty() {
            input.ref_id.trim().to_string()
        } else {
            title.to_string()
        },
        meta: input.meta.trim().to_string(),
    }
}

/// Convert a resolved [`FrontpageGetResult`] into an [`AttachRef`] for the composer chip shelf.
/// Returns `None` for `NotFound`.
pub fn frontpage_ref_from_get_result(result: &FrontpageGetResult) -> Option<AttachRef> {
    match result {
        FrontpageGetResult::Story {
            r#ref,
            headline,
            edition,
            items,
            ..
        } => {
            let mut parts = vec![format!("Edition #{}", edition.n)];
            if !edition.at.is_empty() {
                parts.push(format_frontpage_timestamp(&edition.at));
            }
            if !items.is_empty() {
                parts.push(format!(
                    "{} source{}",
                    items.len(),
                    if items.len() == 1 { "" } else { "s" }
                ));
            }
            Some(frontpage_ref(&FrontpageAttachInput {
                ref_id: r#ref.clone(),
                title: headline.clone(),
                meta: parts.join(" · "),
            }))
        }
        FrontpageGetResult::Item {
            r#ref,
            title,
            feeds,
            published,
            ..
        } => {
            let mut parts = Vec::new();
            if let Some(first_feed) = feeds.first()
                && !first_feed.name.trim().is_empty()
            {
                parts.push(first_feed.name.clone());
            }
            if let Some(pub_at) = published.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(format_frontpage_timestamp(pub_at));
            }
            Some(frontpage_ref(&FrontpageAttachInput {
                ref_id: r#ref.clone(),
                title: title.clone(),
                meta: parts.join(" · "),
            }))
        }
        FrontpageGetResult::Edition {
            n,
            at,
            stories,
            lead,
            ..
        } => {
            let story_count = stories.len() + usize::from(lead.is_some());
            let mut parts = Vec::new();
            if !at.is_empty() {
                parts.push(format_frontpage_timestamp(at));
            }
            parts.push(format!(
                "{story_count} stor{}",
                if story_count == 1 { "y" } else { "ies" }
            ));
            Some(frontpage_ref(&FrontpageAttachInput {
                ref_id: format!("edition:{n}"),
                title: format!("Front Page · Edition #{n}"),
                meta: parts.join(" · "),
            }))
        }
        FrontpageGetResult::NotFound { .. } => None,
    }
}

/// Resolve a pasted Front Page link into an [`AttachRef`] via `frontpage.get` (`frontpage-rpc.ts`).
pub fn resolve_frontpage_paste_link(
    s: &mut State,
    raw: &str,
    tx: &mut Tx,
    on_done: impl FnOnce(&mut State, Option<AttachRef>, &mut Tx) + Send + 'static,
) -> bool {
    let Some(parsed) = parse_frontpage_link(raw) else {
        return false;
    };
    let Some(ref_id) = parsed.ref_id else {
        return false;
    };

    frontpage_get(s, &ref_id, tx, move |s, res, tx| {
        let attach = res
            .ok()
            .and_then(|fp| frontpage_ref_from_get_result(&fp));
        on_done(s, attach, tx);
    });
    true
}
