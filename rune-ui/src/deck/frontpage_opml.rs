//! OPML 2.0 feed import/export parsing, URL normalization, duplicate/cap planning,
//! and frontpage deck import dispatch.
//!
//! Port of `crates/desktop/ui/src/components/decks/frontpage-opml.ts`.
//! Pure standard-library Rust (no external XML or URL crates required).

#![allow(dead_code)]

use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, OnceLock};

use rune::Tx;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::deck::format::format_rfc1123_utc;
use crate::deck::rpc;
use crate::status::{NoticeItem, NoticeKind};

/// Default maximum feeds permitted in a Front Page deck (matches design doc 249).
pub const DEFAULT_MAX_OPML_FEEDS: usize = 200;

/// Single parsed OPML feed subscription entry (`OpmlFeedEntry` in `frontpage-opml.ts`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpmlFeedEntry {
    pub url: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
}

/// Result of parsing an OPML XML string (`OpmlParseResult` in `frontpage-opml.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpmlParseResult {
    pub feeds: Vec<OpmlFeedEntry>,
    pub skipped: usize,
    pub error: Option<String>,
}

/// Planned delta for importing parsed OPML feeds into an existing Front Page feed list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpmlImportPlan {
    pub to_add: Vec<OpmlFeedEntry>,
    pub duplicate_count: usize,
    pub skipped_count: usize,
    pub truncated_count: usize,
}

static LAST_IMPORT_PLAN: OnceLock<Mutex<Option<OpmlImportPlan>>> = OnceLock::new();

fn last_plan_lock() -> &'static Mutex<Option<OpmlImportPlan>> {
    LAST_IMPORT_PLAN.get_or_init(|| Mutex::new(None))
}

/// Read the most recent OPML import plan computed by [`import_opml`].
pub fn last_import_plan() -> Option<OpmlImportPlan> {
    last_plan_lock()
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

/// Normalize an HTTP(S) feed URL for deduplication (`normalizeFeedUrl` in `frontpage-opml.ts`).
///
/// Rules:
/// - Must have `http://` or `https://` scheme and a non-empty host without whitespace.
/// - Lowercases scheme and host.
/// - Strips `#fragment`.
/// - Strips trailing `/` when path length > 1.
pub fn normalize_feed_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }

    let scheme_end = trimmed.find("://")?;
    let scheme = trimmed[..scheme_end].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }

    let after_scheme = &trimmed[scheme_end + 3..];
    // Strip fragment first.
    let without_frag = after_scheme.split('#').next().unwrap_or(after_scheme);

    // Split authority vs path+query.
    let auth_end = without_frag
        .find(['/', '?'])
        .unwrap_or(without_frag.len());
    let authority = &without_frag[..auth_end];
    if authority.is_empty() {
        return None;
    }

    // Extract host (strip optional `user:pass@` and validate non-empty host).
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(at) => (Some(&authority[..at]), &authority[at + 1..]),
        None => (None, authority),
    };
    if hostport.is_empty() || hostport.starts_with(':') {
        return None;
    }
    let lowered_hostport = hostport.to_ascii_lowercase();

    // Strip default ports (`:80` for http, `:443` for https).
    let canonical_hostport = if scheme == "http" {
        lowered_hostport
            .strip_suffix(":80")
            .unwrap_or(&lowered_hostport)
    } else {
        lowered_hostport
            .strip_suffix(":443")
            .unwrap_or(&lowered_hostport)
    };

    let rest = &without_frag[auth_end..];
    let (path_raw, query) = match rest.find('?') {
        Some(q) => (&rest[..q], Some(&rest[q..])),
        None => (rest, None),
    };

    let path = if path_raw.is_empty() {
        ""
    } else if path_raw.len() > 1 && path_raw.ends_with('/') {
        path_raw.trim_end_matches('/')
    } else {
        path_raw
    };

    let mut out = String::with_capacity(trimmed.len());
    out.push_str(&scheme);
    out.push_str("://");
    if let Some(ui) = userinfo {
        out.push_str(ui);
        out.push('@');
    }
    out.push_str(canonical_hostport);
    out.push_str(path);
    if let Some(q) = query {
        out.push_str(q);
    }
    Some(out)
}

/// Extract a human-readable fallback title from a feed URL's host.
fn fallback_name_from_url(url: &str) -> String {
    if let Some(after) = url.split("://").nth(1) {
        let host = after
            .split(['/', '?', '#'])
            .next()
            .unwrap_or(after)
            .trim_start_matches("www.");
        if !host.is_empty() {
            return host.to_string();
        }
    }
    url.to_string()
}

/// Unescape standard XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&#N;`, `&#xH;`).
fn unescape_xml(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[amp..]);
            rest = "";
            break;
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&entity[2..], 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Ok(code) = entity[1..].parse::<u32>()
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Escape text for inclusion inside an XML double-quoted attribute value.
fn escape_xml_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escape text for inclusion inside an XML element body.
fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Parse attributes from the inside of an XML tag (e.g. `outline text="News" xmlUrl="..."`).
fn parse_xml_attrs(attr_str: &str) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    let bytes = attr_str.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] == b'/' {
            break;
        }

        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = attr_str[name_start..i].to_ascii_lowercase();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1; // skip '='
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < len && bytes[i] != quote {
                i += 1;
            }
            let raw = &attr_str[val_start..i];
            if i < len && bytes[i] == quote {
                i += 1;
            }
            unescape_xml(raw)
        } else {
            let val_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            unescape_xml(&attr_str[val_start..i])
        };

        if !name.is_empty() {
            attrs.insert(name, val);
        }
    }
    attrs
}

/// Parse an OPML XML document into deduplicated [`OpmlFeedEntry`] records.
///
/// Mirrors `parseOpml` in `crates/desktop/ui/src/components/decks/frontpage-opml.ts`:
/// - Detects empty or malformed XML documents.
/// - Handles XML comments, processing instructions, and CDATA sections.
/// - Tracks nested `<outline>` folder labels (`title` / `text`) as `group`.
/// - Normalizes `xmlUrl` (HTTP/HTTPS only) and deduplicates within the file.
pub fn parse_opml(xml: &str) -> OpmlParseResult {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return OpmlParseResult {
            feeds: Vec::new(),
            skipped: 0,
            error: Some("OPML file is empty.".into()),
        };
    }

    if !trimmed.contains('<') || !trimmed.to_ascii_lowercase().contains("<opml") {
        return OpmlParseResult {
            feeds: Vec::new(),
            skipped: 0,
            error: Some("Not a valid OPML document (missing <opml> root element).".into()),
        };
    }

    let mut feeds = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut skipped: usize = 0;
    let mut group_stack: Vec<Option<String>> = Vec::new();
    let mut saw_opml_open = false;
    let mut saw_opml_close = false;

    let bytes = trimmed.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let Some(lt_rel) = trimmed[i..].find('<') else {
            break;
        };
        i += lt_rel;

        // Comment: <!-- ... -->
        if trimmed[i..].starts_with("<!--") {
            let Some(end_rel) = trimmed[i + 4..].find("-->") else {
                return OpmlParseResult {
                    feeds: Vec::new(),
                    skipped: 0,
                    error: Some("Malformed OPML XML: unterminated comment.".into()),
                };
            };
            i += 4 + end_rel + 3;
            continue;
        }

        // CDATA: <![CDATA[ ... ]]>
        if trimmed[i..].starts_with("<![CDATA[") {
            let Some(end_rel) = trimmed[i + 9..].find("]]>") else {
                return OpmlParseResult {
                    feeds: Vec::new(),
                    skipped: 0,
                    error: Some("Malformed OPML XML: unterminated CDATA section.".into()),
                };
            };
            i += 9 + end_rel + 3;
            continue;
        }

        // Processing instruction / doctype: <? ... ?> or <! ... >
        if trimmed[i..].starts_with("<?") {
            let Some(end_rel) = trimmed[i + 2..].find("?>") else {
                return OpmlParseResult {
                    feeds: Vec::new(),
                    skipped: 0,
                    error: Some("Malformed OPML XML: unterminated processing instruction.".into()),
                };
            };
            i += 2 + end_rel + 2;
            continue;
        }

        // Find matching '>' outside quotes.
        let tag_start = i + 1;
        let mut j = tag_start;
        let mut quote: Option<u8> = None;
        while j < len {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        if j >= len {
            return OpmlParseResult {
                feeds: Vec::new(),
                skipped: 0,
                error: Some("Malformed OPML XML: unclosed tag.".into()),
            };
        }

        let tag_body = trimmed[tag_start..j].trim();
        i = j + 1;

        if tag_body.is_empty() || tag_body.starts_with('!') {
            continue;
        }

        // Closing tag
        if let Some(closing) = tag_body.strip_prefix('/') {
            let tag_name = closing
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if tag_name == "outline" {
                group_stack.pop();
            } else if tag_name == "opml" {
                saw_opml_close = true;
            }
            continue;
        }

        let self_closing = tag_body.ends_with('/');
        let inner = if self_closing {
            tag_body[..tag_body.len() - 1].trim()
        } else {
            tag_body
        };

        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        let tag_name = inner[..name_end].to_ascii_lowercase();
        let attr_str = inner[name_end..].trim();

        if tag_name == "opml" {
            saw_opml_open = true;
            if self_closing {
                saw_opml_close = true;
            }
            continue;
        }

        if tag_name != "outline" {
            continue;
        }

        let attrs = parse_xml_attrs(attr_str);
        let xml_url = attrs.get("xmlurl").map(|s| s.trim()).filter(|s| !s.is_empty());
        let title_attr = attrs
            .get("title")
            .or_else(|| attrs.get("text"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(raw_url) = xml_url {
            match normalize_feed_url(raw_url) {
                Some(norm_url) => {
                    if seen_urls.insert(norm_url.clone()) {
                        let name = title_attr
                            .clone()
                            .unwrap_or_else(|| fallback_name_from_url(&norm_url));
                        let html_url = attrs
                            .get("htmlurl")
                            .and_then(|u| normalize_feed_url(u));
                        let active_group = group_stack
                            .iter()
                            .rev()
                            .find_map(|g| g.clone());
                        feeds.push(OpmlFeedEntry {
                            url: norm_url,
                            name,
                            group: active_group,
                            html_url,
                        });
                    } else {
                        skipped += 1;
                    }
                }
                None => {
                    skipped += 1;
                }
            }
            if !self_closing {
                // Non-self-closing feed outline: push None so its closing `</outline>` pops cleanly.
                group_stack.push(None);
            }
        } else if !self_closing {
            // Folder outline without `xmlUrl`: push its label as the active group for children.
            group_stack.push(title_attr);
        }
    }

    if !saw_opml_open || !saw_opml_close {
        return OpmlParseResult {
            feeds: Vec::new(),
            skipped: 0,
            error: Some("Malformed OPML XML: missing closing </opml> tag.".into()),
        };
    }

    OpmlParseResult {
        feeds,
        skipped,
        error: None,
    }
}

/// Plan which parsed OPML feeds can be added given existing feed URLs and a maximum feed cap.
pub fn plan_opml_import(
    parsed: &[OpmlFeedEntry],
    existing_urls: &[String],
    max_feeds: usize,
) -> OpmlImportPlan {
    let mut existing: HashSet<String> = existing_urls
        .iter()
        .filter_map(|u| normalize_feed_url(u))
        .collect();
    let remaining_slots = max_feeds.saturating_sub(existing.len());

    let mut to_add = Vec::new();
    let mut duplicate_count = 0usize;
    let mut truncated_count = 0usize;

    for entry in parsed {
        let Some(norm) = normalize_feed_url(&entry.url) else {
            continue;
        };
        if existing.contains(&norm) {
            duplicate_count += 1;
            continue;
        }
        if to_add.len() >= remaining_slots {
            truncated_count += 1;
            continue;
        }
        existing.insert(norm.clone());
        let mut normalized_entry = entry.clone();
        normalized_entry.url = norm;
        to_add.push(normalized_entry);
    }

    OpmlImportPlan {
        to_add,
        duplicate_count,
        skipped_count: 0,
        truncated_count,
    }
}

/// Serialize a list of feeds into a standards-compliant OPML 2.0 XML document.
pub fn build_opml(
    feeds: &[OpmlFeedEntry],
    title: Option<&str>,
    now_epoch_ms: Option<i64>,
) -> String {
    let doc_title = title.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Front Page Feeds");
    let ts_ms = now_epoch_ms.unwrap_or_else(|| now_ms() as i64);
    let date_created = format_rfc1123_utc(ts_ms);

    let mut out = String::with_capacity(256 + feeds.len() * 128);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<opml version=\"2.0\">\n");
    out.push_str("  <head>\n");
    out.push_str("    <title>");
    out.push_str(&escape_xml_text(doc_title));
    out.push_str("</title>\n");
    out.push_str("    <dateCreated>");
    out.push_str(&escape_xml_text(&date_created));
    out.push_str("</dateCreated>\n");
    out.push_str("  </head>\n");
    out.push_str("  <body>\n");

    let mut ungrouped: Vec<&OpmlFeedEntry> = Vec::new();
    let mut by_group: BTreeMap<String, Vec<&OpmlFeedEntry>> = BTreeMap::new();
    for f in feeds {
        if let Some(g) = f.group.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            by_group.entry(g.to_string()).or_default().push(f);
        } else {
            ungrouped.push(f);
        }
    }

    for f in ungrouped {
        write_feed_outline(&mut out, f, "    ");
    }
    for (group, group_feeds) in by_group {
        let escaped_group = escape_xml_attr(&group);
        out.push_str(&format!(
            "    <outline text=\"{escaped_group}\" title=\"{escaped_group}\">\n"
        ));
        for f in group_feeds {
            write_feed_outline(&mut out, f, "      ");
        }
        out.push_str("    </outline>\n");
    }

    out.push_str("  </body>\n");
    out.push_str("</opml>\n");
    out
}

fn write_feed_outline(out: &mut String, f: &OpmlFeedEntry, indent: &str) {
    let name = escape_xml_attr(if f.name.trim().is_empty() {
        &f.url
    } else {
        f.name.trim()
    });
    let xml_url = escape_xml_attr(f.url.trim());
    out.push_str(indent);
    out.push_str("<outline type=\"rss\" text=\"");
    out.push_str(&name);
    out.push_str("\" title=\"");
    out.push_str(&name);
    out.push_str("\" xmlUrl=\"");
    out.push_str(&xml_url);
    out.push('"');
    if let Some(html_url) = f.html_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(" htmlUrl=\"");
        out.push_str(&escape_xml_attr(html_url));
        out.push('"');
    }
    out.push_str(" />\n");
}

/// Locate the active Front Page deck ID and its currently configured feed URLs (if open).
fn active_frontpage_deck_and_feeds(s: &State) -> (Option<String>, Vec<String>) {
    // Prefer an explicitly open Front Page deck (id or title containing "front" or having `feeds` in live_data).
    let mut best_id: Option<String> = None;
    let mut existing_urls = Vec::new();

    for (id, entry) in &s.deck.open {
        let is_fp = id == "frontpage"
            || entry
                .detail
                .as_ref()
                .is_some_and(|d| d.doc.title.to_ascii_lowercase().contains("front page"))
            || entry
                .live_data
                .as_ref()
                .and_then(|v| v.get("config").or_else(|| v.get("feeds")))
                .is_some();
        if is_fp {
            best_id = Some(id.clone());
            if let Some(live) = entry.live_data.as_ref() {
                extract_existing_feed_urls(live, &mut existing_urls);
            }
            break;
        }
    }

    if best_id.is_none()
        && let Some(sum) = s
            .deck
            .list
            .iter()
            .find(|d| d.id == "frontpage" || d.title.to_ascii_lowercase().contains("front page"))
    {
        best_id = Some(sum.id.clone());
    }

    (best_id, existing_urls)
}

fn extract_existing_feed_urls(live: &Value, out: &mut Vec<String>) {
    let feeds_val = live
        .get("feeds")
        .or_else(|| live.get("config").and_then(|c| c.get("feeds")));
    if let Some(arr) = feeds_val.and_then(Value::as_array) {
        for item in arr {
            if let Some(url) = item.get("url").and_then(Value::as_str) {
                out.push(url.to_string());
            } else if let Some(url) = item.as_str() {
                out.push(url.to_string());
            }
        }
    }
}

fn push_opml_notice(s: &mut State, kind: NoticeKind, text: impl Into<String>, detail: Option<String>) {
    let ts = now_ms();
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: format!("deck-opml-{ts}"),
            kind,
            text: text.into(),
            detail,
            created_ms: ts,
            expires_ms: Some(ts + 5_000),
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Frozen seam entry point: parse `xml`, compute the import plan, and dispatch
/// the `import_opml` interactive action to the Front Page deck.
pub fn import_opml(s: &mut State, xml: &str, tx: &mut Tx) {
    let parsed = parse_opml(xml);
    if let Some(err) = parsed.error {
        push_opml_notice(s, NoticeKind::Error, "OPML import failed", Some(err));
        return;
    }
    if parsed.feeds.is_empty() {
        push_opml_notice(
            s,
            NoticeKind::Warn,
            "No valid feeds found in OPML",
            (parsed.skipped > 0).then(|| format!("Skipped {} invalid entries.", parsed.skipped)),
        );
        return;
    }

    let (deck_id, existing_urls) = active_frontpage_deck_and_feeds(s);
    let mut plan = plan_opml_import(&parsed.feeds, &existing_urls, DEFAULT_MAX_OPML_FEEDS);
    plan.skipped_count = parsed.skipped;

    if let Ok(mut guard) = last_plan_lock().lock() {
        *guard = Some(plan.clone());
    }

    if plan.to_add.is_empty() {
        let detail = if plan.duplicate_count > 0 {
            Some(format!(
                "All {} feed(s) are already subscribed.",
                plan.duplicate_count
            ))
        } else if plan.truncated_count > 0 {
            Some(format!(
                "Feed cap ({DEFAULT_MAX_OPML_FEEDS}) reached; {} feed(s) skipped.",
                plan.truncated_count
            ))
        } else {
            None
        };
        push_opml_notice(s, NoticeKind::Info, "Nothing new to import", detail);
        return;
    }

    let Some(target_deck_id) = deck_id else {
        push_opml_notice(
            s,
            NoticeKind::Warn,
            format!("Parsed {} OPML feed(s)", plan.to_add.len()),
            Some("Open the Front Page deck to apply the import.".into()),
        );
        return;
    };

    let feeds_payload: Vec<Value> = plan
        .to_add
        .iter()
        .map(|f| {
            json!({
                "url": f.url,
                "name": f.name,
                "group": f.group,
                "html_url": f.html_url,
            })
        })
        .collect();

    let action_args = json!({
        "feeds": feeds_payload,
        "source": "opml",
    });

    rpc::deck_interact(
        s,
        &target_deck_id,
        "import_opml",
        action_args,
        None,
        None,
        tx,
    );

    let mut parts = vec![format!("Importing {} feed(s)", plan.to_add.len())];
    if plan.duplicate_count > 0 {
        parts.push(format!("{} duplicate(s) skipped", plan.duplicate_count));
    }
    if plan.truncated_count > 0 {
        parts.push(format!("{} over cap", plan.truncated_count));
    }
    push_opml_notice(s, NoticeKind::Info, parts.join(" · "), None);
}
