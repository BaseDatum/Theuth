//! Incremental streaming JSONL/patch parser & bare-element normalization for `json-render`.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/{parse,streaming,bare,anchor,fence-turn}.ts`.

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::session::surface::catalog;
use crate::session::surface::{SurfaceElement, SurfaceSpec};

/// Hard structural limits matching `parse.ts`.
pub const MAX_ELEMENTS: usize = 256;
pub const MAX_DEPTH: usize = 32;
pub const MAX_EXCERPT_LINES: usize = 200;

/// Maximum cached parsed surface specs per thread (bounded LRU).
const PARSE_CACHE_CAP: usize = 128;

/// Zero-allocation structural hash for [`serde_json::Value`].
/// Traverses `Null`/`Bool`/`Number`/`String`/`Array`/`Object` in place without serializing.
pub(crate) fn hash_json_value(v: &Value, h: &mut impl Hasher) {
    match v {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => {
            1u8.hash(h);
            b.hash(h);
        }
        Value::Number(n) => {
            2u8.hash(h);
            if let Some(i) = n.as_i64() {
                0u8.hash(h);
                i.hash(h);
            } else if let Some(u) = n.as_u64() {
                1u8.hash(h);
                u.hash(h);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(h);
                f.to_bits().hash(h);
            }
        }
        Value::String(s) => {
            3u8.hash(h);
            s.hash(h);
        }
        Value::Array(arr) => {
            4u8.hash(h);
            arr.len().hash(h);
            for item in arr {
                hash_json_value(item, h);
            }
        }
        Value::Object(map) => {
            5u8.hash(h);
            map.len().hash(h);
            for (k, val) in map {
                k.hash(h);
                hash_json_value(val, h);
            }
        }
    }
}

/// Compute a 64-bit structural hash of a [`serde_json::Value`] with zero allocations.
#[inline]
pub(crate) fn json_value_hash(v: &Value) -> u64 {
    let mut h = DefaultHasher::new();
    hash_json_value(v, &mut h);
    h.finish()
}

/// Compute a 64-bit hash of a string slice.
#[inline]
pub(crate) fn str_hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Detailed parse result including whether streaming/lenient JSON repair was used.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseOutcome {
    pub spec: SurfaceSpec,
    pub repaired: bool,
}

struct ParseCacheEntry {
    raw: String,
    last_used: u64,
    result: Result<Arc<ParseOutcome>, String>,
}

struct ParseCache {
    clock: u64,
    entries: HashMap<(u64, usize, bool), ParseCacheEntry>,
}

impl ParseCache {
    fn new() -> Self {
        Self {
            clock: 0,
            entries: HashMap::with_capacity(32),
        }
    }

    fn get(&mut self, key: (u64, usize, bool), trimmed: &str) -> Option<Result<Arc<ParseOutcome>, String>> {
        let entry = self.entries.get_mut(&key)?;
        if entry.raw != trimmed {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        Some(entry.result.clone())
    }

    fn insert(&mut self, key: (u64, usize, bool), trimmed: &str, result: Result<Arc<ParseOutcome>, String>) {
        if self.entries.len() >= PARSE_CACHE_CAP && !self.entries.contains_key(&key) {
            if let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| *k)
            {
                self.entries.remove(&evict_key);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            ParseCacheEntry {
                raw: trimmed.to_owned(),
                last_used: self.clock,
                result,
            },
        );
    }
}

thread_local! {
    static PARSE_CACHE: RefCell<ParseCache> = RefCell::new(ParseCache::new());
}

/// Parsed file anchor (`path:start-end` or `path:line`) matching `anchor.ts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub path: String,
    pub start: usize,
    pub end: usize,
}

/// Validate a workspace-relative path for `Excerpt` / `Anchor` (matches `anchor.ts#checkPath`).
pub fn check_path(path: &str) -> Result<(), String> {
    let p = path.trim();
    if p.is_empty() {
        return Err("empty path".to_owned());
    }
    if p.starts_with('/') || p.starts_with('\\') {
        return Err(format!("path `{p}` must be relative"));
    }
    if p.contains('\0') {
        return Err("path contains NUL byte".to_owned());
    }
    for seg in p.split(['/', '\\']) {
        if seg == ".." {
            return Err(format!("path `{p}` cannot traverse parent directories"));
        }
    }
    Ok(())
}

/// Parse an anchor string such as `"src/app.rs:10-25"` or `"src/app.rs:42"`.
pub fn parse_anchor(anchor: &str) -> Result<Anchor, String> {
    let trimmed = anchor.trim();
    let (path, span) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| format!("anchor `{trimmed}` missing line range"))?;
    check_path(path)?;
    let (start, end) = if let Some((a, b)) = span.split_once('-') {
        let s = a
            .parse::<usize>()
            .map_err(|_| format!("invalid start line `{a}`"))?;
        let e = b
            .parse::<usize>()
            .map_err(|_| format!("invalid end line `{b}`"))?;
        (s, e)
    } else {
        let s = span
            .parse::<usize>()
            .map_err(|_| format!("invalid line number `{span}`"))?;
        (s, s)
    };
    if start == 0 || end < start {
        return Err(format!("invalid anchor range {start}-{end}"));
    }
    if end - start + 1 > MAX_EXCERPT_LINES {
        return Err(format!(
            "anchor range {start}-{end} exceeds {MAX_EXCERPT_LINES} lines"
        ));
    }
    Ok(Anchor {
        path: path.to_owned(),
        start,
        end,
    })
}

/// Split an `Excerpt` code snippet into 1-based numbered lines, enforcing `MAX_EXCERPT_LINES`.
pub fn excerpt_lines(code: &str, start_line: usize) -> Result<Vec<(usize, &str)>, String> {
    let start = start_line.max(1);
    let trimmed = code.strip_suffix('\n').unwrap_or(code);
    let lines: Vec<(usize, &str)> = trimmed
        .split('\n')
        .enumerate()
        .map(|(i, line)| (start + i, line.strip_suffix('\r').unwrap_or(line)))
        .collect();
    if lines.len() > MAX_EXCERPT_LINES {
        return Err(format!(
            "Excerpt has {} lines (max {MAX_EXCERPT_LINES})",
            lines.len()
        ));
    }
    Ok(lines)
}

/// While streaming Markdown, withhold an unfinished fence opener line at the tail of `text`
/// so a partial ```` ```json-render ```` opener does not flash as raw text (matches `streaming.ts#holdFenceOpener`).
pub fn hold_fence_opener(text: &str) -> &str {
    let Some(last_nl) = text.rfind('\n') else {
        let trimmed = text.trim_start();
        if trimmed.starts_with('`') && trimmed.len() < 24 && !trimmed[trimmed.find('`').unwrap_or(0)..].contains(' ') {
            return "";
        }
        return text;
    };
    let tail = &text[last_nl + 1..];
    let trimmed = tail.trim_start();
    if trimmed.starts_with('`') && !trimmed.contains('\n') && trimmed.len() <= 32 {
        let ticks = trimmed.chars().take_while(|&c| c == '`').count();
        let rest = &trimmed[ticks..];
        if ticks >= 1
            && (rest.is_empty()
                || "json-render".starts_with(rest)
                || "openui".starts_with(rest)
                || "mermaid".starts_with(rest)
                || "model3d".starts_with(rest))
        {
            return &text[..last_nl];
        }
    }
    text
}

/// Helper matching `fence-turn.ts`: returns `true` when an assistant message appears after `index`.
pub fn has_later_assistant(roles: &[&str], index: usize) -> bool {
    roles
        .iter()
        .skip(index.saturating_add(1))
        .any(|&r| r == "assistant")
}

/// Helper matching `fence-turn.ts`: returns `true` when the message at `index` owns the active turn.
pub fn own_turn_running(roles: &[&str], index: usize, is_running: bool) -> bool {
    is_running && !has_later_assistant(roles, index)
}

/// Unwrap a single-child chrome-less outer `Card` / `Stack` / `Grid` when rendering in bare mode
/// (matches `bare.ts#unwrapRoot`).
pub fn unwrap_bare_spec(spec: SurfaceSpec) -> SurfaceSpec {
    let mut current_root = spec.root.clone();
    let mut visited = BTreeSet::new();
    while visited.insert(current_root.clone()) {
        let Some(el) = spec.elements.get(&current_root) else {
            break;
        };
        if el.children.len() != 1 {
            break;
        }
        let has_chrome = match el.kind.as_str() {
            "Card" => {
                el.props.get("title").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                    || el.props.get("subtitle").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                    || el.props.get("footer").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
            }
            "Stack" | "Grid" => false,
            _ => true,
        };
        if has_chrome {
            break;
        }
        let next = &el.children[0];
        if spec.elements.contains_key(next) {
            current_root = next.clone();
        } else {
            break;
        }
    }
    SurfaceSpec {
        root: current_root,
        elements: spec.elements,
    }
}

/// Best-effort partial spec parser for streaming fences (matches `streaming.ts#openSpec`).
pub fn open_spec(raw: &str) -> Option<SurfaceSpec> {
    parse_spec(raw, true).ok()
}

/// Frozen public seam: parse a `json-render` payload (whole JSON object, JSONL RFC-6902 patch
/// lines, or a bare root element) into a validated [`SurfaceSpec`].
pub fn parse_spec(raw: &str, streaming: bool) -> Result<SurfaceSpec, String> {
    parse_spec_detailed(raw, streaming).map(|o| o.spec)
}

/// Parse a `json-render` payload with bounded thread-local LRU caching.
pub(crate) fn parse_spec_cached(raw: &str, streaming: bool) -> Result<Arc<ParseOutcome>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty surface spec".to_owned());
    }

    let cache_key = (str_hash(trimmed), trimmed.len(), streaming);
    if let Some(cached) = PARSE_CACHE.with(|c| c.borrow_mut().get(cache_key, trimmed)) {
        return cached;
    }

    let parsed = parse_spec_uncached(trimmed, streaming).map(Arc::new);
    PARSE_CACHE.with(|c| c.borrow_mut().insert(cache_key, trimmed, parsed.clone()));
    parsed
}

/// Parse a `json-render` payload and report whether lenient/streaming repair was applied.
pub fn parse_spec_detailed(raw: &str, streaming: bool) -> Result<ParseOutcome, String> {
    parse_spec_cached(raw, streaming).map(|arc| (*arc).clone())
}

fn parse_spec_uncached(trimmed: &str, streaming: bool) -> Result<ParseOutcome, String> {
    // 1. Try JSONL patch stream (`{"op":"add"|"replace"|"remove","path":"/...","value":...}`).
    if let Some((doc, repaired)) = try_parse_jsonl_patches(trimmed, streaming)? {
        let spec = normalize_value_to_spec(doc, streaming)?;
        let validated = validate_and_finalize(spec, streaming)?;
        return Ok(ParseOutcome {
            spec: validated,
            repaired,
        });
    }

    // 2. Try strict JSON object parse first.
    let (val, repaired) = match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => (v, false),
        Err(strict_err) => {
            // Attempt lightweight structural JSON repair (closes truncated strings/brackets/braces,
            // drops dangling trailing commas/keys/colons).
            let fixed = repair_json(trimmed);
            match serde_json::from_str::<Value>(&fixed) {
                Ok(v) => (v, true),
                Err(_) => {
                    return Err(format!("invalid JSON: {strict_err}"));
                }
            }
        }
    };

    let spec = normalize_value_to_spec(val, streaming)?;
    let validated = validate_and_finalize(spec, streaming)?;
    Ok(ParseOutcome {
        spec: validated,
        repaired,
    })
}

/// Detect and apply JSONL RFC-6902 patch lines (`add` / `replace` / `remove`).
/// Returns `Ok(None)` when the input is not a JSONL patch stream.
fn try_parse_jsonl_patches(
    raw: &str,
    streaming: bool,
) -> Result<Option<(Value, bool)>, String> {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Ok(None);
    }

    // Probe the first line to see if it looks like an RFC-6902 patch.
    let first_is_patch = serde_json::from_str::<Value>(lines[0])
        .ok()
        .is_some_and(|v| is_patch_object(&v));
    if !first_is_patch {
        return Ok(None);
    }

    let mut doc = Value::Object(Map::new());
    let mut repaired = false;
    let total = lines.len();

    for (idx, line) in lines.iter().enumerate() {
        let parsed = match serde_json::from_str::<Value>(line) {
            Ok(v) => v,
            Err(err) => {
                // While streaming, ignore an incomplete trailing line without failing.
                if streaming && idx + 1 == total {
                    repaired = true;
                    break;
                }
                // Try repairing a slightly truncated patch line.
                let fixed = repair_json(line);
                if let Ok(v) = serde_json::from_str::<Value>(&fixed) {
                    repaired = true;
                    v
                } else if streaming {
                    repaired = true;
                    continue;
                } else {
                    return Err(format!("invalid JSONL patch at line {}: {err}", idx + 1));
                }
            }
        };

        if !is_patch_object(&parsed) {
            if streaming {
                repaired = true;
                continue;
            }
            return Err(format!(
                "line {} is not a valid JSON patch object",
                idx + 1
            ));
        }

        let op = parsed.get("op").and_then(Value::as_str).unwrap_or("");
        let path = parsed.get("path").and_then(Value::as_str).unwrap_or("");
        let value = parsed.get("value").cloned().unwrap_or(Value::Null);
        apply_json_patch(&mut doc, op, path, value);
    }

    Ok(Some((doc, repaired)))
}

fn is_patch_object(v: &Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    matches!(
        obj.get("op").and_then(Value::as_str),
        Some("add" | "replace" | "remove")
    ) && obj.get("path").and_then(Value::as_str).is_some()
}

fn decode_pointer_segment(seg: &str) -> String {
    seg.replace("~1", "/").replace("~0", "~")
}

/// Apply a single RFC-6902 patch operation (`add`, `replace`, `remove`) onto `doc`.
fn apply_json_patch(doc: &mut Value, op: &str, path: &str, value: Value) {
    if path.is_empty() || path == "/" {
        if op == "add" || op == "replace" {
            *doc = value;
        }
        return;
    }

    let segments: Vec<String> = path
        .trim_start_matches('/')
        .split('/')
        .map(decode_pointer_segment)
        .collect();
    if segments.is_empty() {
        return;
    }

    let mut cur = doc;
    for seg in &segments[..segments.len() - 1] {
        match cur {
            Value::Object(map) => {
                cur = map
                    .entry(seg.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
            }
            Value::Array(arr) => {
                if let Ok(idx) = seg.parse::<usize>() {
                    if idx < arr.len() {
                        cur = &mut arr[idx];
                        continue;
                    }
                }
                return;
            }
            _ => return,
        }
    }

    let last = &segments[segments.len() - 1];
    match cur {
        Value::Object(map) => match op {
            "add" | "replace" => {
                map.insert(last.clone(), value);
            }
            "remove" => {
                map.remove(last);
            }
            _ => {}
        },
        Value::Array(arr) => match op {
            "add" => {
                if last == "-" {
                    arr.push(value);
                } else if let Ok(idx) = last.parse::<usize>() {
                    if idx <= arr.len() {
                        arr.insert(idx, value);
                    } else {
                        arr.push(value);
                    }
                }
            }
            "replace" => {
                if let Ok(idx) = last.parse::<usize>() {
                    if idx < arr.len() {
                        arr[idx] = value;
                    }
                }
            }
            "remove" => {
                if let Ok(idx) = last.parse::<usize>() {
                    if idx < arr.len() {
                        arr.remove(idx);
                    }
                }
            }
            _ => {}
        },
        _ => {}
    }
}

/// Normalize either a `{ root, elements }` spec object or a bare element object
/// (`{ type, props?, children? }`) into a flat [`SurfaceSpec`].
fn normalize_value_to_spec(val: Value, streaming: bool) -> Result<SurfaceSpec, String> {
    let Some(obj) = val.as_object() else {
        return Err("surface spec must be a JSON object".to_owned());
    };

    // Case A: bare root element (`{ "type": "Card", ... }` with no `elements` map).
    if obj.get("type").and_then(Value::as_str).is_some() && !obj.contains_key("elements") {
        let mut elements = BTreeMap::new();
        let mut counter = 0usize;
        let root_id = flatten_bare_element(&val, &mut elements, &mut counter, 0)?;
        return Ok(SurfaceSpec {
            root: root_id,
            elements,
        });
    }

    // Case B: standard `{ root, elements }` spec.
    let root = obj
        .get("root")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_default();

    let elements_map = match obj.get("elements").and_then(Value::as_object) {
        Some(m) => m,
        None => {
            if streaming {
                return Err("waiting for elements".to_owned());
            }
            return Err("surface spec missing `elements` object".to_owned());
        }
    };

    if elements_map.len() > MAX_ELEMENTS {
        return Err(format!(
            "surface spec has {} elements (max {MAX_ELEMENTS})",
            elements_map.len()
        ));
    }

    let mut elements = BTreeMap::new();
    for (id, raw_el) in elements_map {
        let Some(el_obj) = raw_el.as_object() else {
            if streaming {
                continue;
            }
            return Err(format!("element `{id}` must be an object"));
        };
        let Some(kind) = el_obj.get("type").and_then(Value::as_str) else {
            if streaming {
                continue;
            }
            return Err(format!("element `{id}` missing string `type`"));
        };
        let props = el_obj
            .get("props")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let children: Vec<String> = el_obj
            .get("children")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        elements.insert(
            id.clone(),
            SurfaceElement {
                kind: kind.to_owned(),
                props,
                children,
            },
        );
    }

    let resolved_root = if !root.is_empty() {
        root
    } else if elements.contains_key("root") {
        "root".to_owned()
    } else if let Some(first_key) = elements.keys().next() {
        first_key.clone()
    } else {
        return Err("surface spec missing `root`".to_owned());
    };

    Ok(SurfaceSpec {
        root: resolved_root,
        elements,
    })
}

/// Recursively flatten a bare element object (potentially containing inline nested element objects
/// inside `children`) into a flat `BTreeMap<String, SurfaceElement>`.
fn flatten_bare_element(
    val: &Value,
    out: &mut BTreeMap<String, SurfaceElement>,
    counter: &mut usize,
    depth: usize,
) -> Result<String, String> {
    if depth > MAX_DEPTH {
        return Err(format!("bare element nesting exceeds max depth {MAX_DEPTH}"));
    }
    if out.len() >= MAX_ELEMENTS {
        return Err(format!("bare element exceeds max {MAX_ELEMENTS} elements"));
    }
    let obj = val
        .as_object()
        .ok_or_else(|| "bare element must be an object".to_owned())?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "bare element missing `type`".to_owned())?;

    let id = if *counter == 0 {
        *counter = 1;
        "root".to_owned()
    } else {
        let id = format!("n{}", *counter);
        *counter += 1;
        id
    };

    let props = if let Some(p) = obj.get("props") {
        p.clone()
    } else {
        // Also support flat bare objects where props sit alongside `type`/`children`.
        let mut flat = Map::new();
        for (k, v) in obj {
            if k != "type" && k != "children" && k != "key" {
                flat.insert(k.clone(), v.clone());
            }
        }
        Value::Object(flat)
    };

    let mut child_ids = Vec::new();
    if let Some(children) = obj.get("children").and_then(Value::as_array) {
        for ch in children {
            if let Some(ch_id) = ch.as_str() {
                child_ids.push(ch_id.to_owned());
            } else if ch.is_object() {
                let nested_id = flatten_bare_element(ch, out, counter, depth + 1)?;
                child_ids.push(nested_id);
            }
        }
    }

    out.insert(
        id.clone(),
        SurfaceElement {
            kind: kind.to_owned(),
            props,
            children: child_ids,
        },
    );
    Ok(id)
}

/// Validate tree structure (root exists, acyclic, depth <= MAX_DEPTH, element count <= MAX_ELEMENTS,
/// valid catalog schemas) and prune incomplete streaming children when `streaming == true`.
fn validate_and_finalize(mut spec: SurfaceSpec, streaming: bool) -> Result<SurfaceSpec, String> {
    if spec.elements.is_empty() {
        return Err("surface spec contains no elements".to_owned());
    }
    if spec.elements.len() > MAX_ELEMENTS {
        return Err(format!(
            "surface spec has {} elements (max {MAX_ELEMENTS})",
            spec.elements.len()
        ));
    }
    if !spec.elements.contains_key(&spec.root) {
        return Err(format!("root element `{}` not found", spec.root));
    }

    if streaming {
        // Prune dangling children and remove invalid incomplete non-root elements so streaming
        // previews render incrementally without crashing.
        let valid_ids: BTreeSet<String> = spec
            .elements
            .iter()
            .filter_map(|(id, el)| {
                if !catalog::is_known_kind(&el.kind) {
                    return None;
                }
                if catalog::is_container_kind(&el.kind)
                    || catalog::validate_element(&el.kind, &el.props, &[]).is_ok()
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        if !valid_ids.contains(&spec.root) {
            return Err("root element incomplete while streaming".to_owned());
        }

        spec.elements.retain(|id, _| valid_ids.contains(id));
        for el in spec.elements.values_mut() {
            if catalog::is_container_kind(&el.kind) {
                el.children.retain(|cid| valid_ids.contains(cid));
            } else {
                el.children.clear();
            }
        }

        // Break any cycles in streaming specs cleanly by trimming back-edges.
        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        prune_cycles_streaming(&mut spec.elements, &spec.root, 0, &mut visiting, &mut visited);
        return Ok(spec);
    }

    // Strict validation for closed fences.
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    validate_tree_strict(
        &spec.elements,
        &spec.root,
        0,
        &mut visiting,
        &mut visited,
    )?;

    Ok(spec)
}

fn prune_cycles_streaming(
    elements: &mut BTreeMap<String, SurfaceElement>,
    node_id: &str,
    depth: usize,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) {
    if depth >= MAX_DEPTH || !visiting.insert(node_id.to_owned()) {
        return;
    }
    let children = elements
        .get(node_id)
        .map(|el| el.children.clone())
        .unwrap_or_default();

    let mut kept = Vec::with_capacity(children.len());
    for cid in children {
        if !visiting.contains(&cid) && !visited.contains(&cid) && elements.contains_key(&cid) {
            kept.push(cid.clone());
            prune_cycles_streaming(elements, &cid, depth + 1, visiting, visited);
        }
    }
    if let Some(el) = elements.get_mut(node_id) {
        el.children = kept;
    }
    visiting.remove(node_id);
    visited.insert(node_id.to_owned());
}

fn validate_tree_strict(
    elements: &BTreeMap<String, SurfaceElement>,
    node_id: &str,
    depth: usize,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("element tree exceeds max depth {MAX_DEPTH}"));
    }
    if !visiting.insert(node_id.to_owned()) {
        return Err(format!("cycle detected at element `{node_id}`"));
    }
    let el = elements
        .get(node_id)
        .ok_or_else(|| format!("missing referenced element `{node_id}`"))?;

    catalog::validate_element(&el.kind, &el.props, &el.children)?;

    for cid in &el.children {
        if !elements.contains_key(cid) {
            return Err(format!(
                "element `{node_id}` references missing child `{cid}`"
            ));
        }
        validate_tree_strict(elements, cid, depth + 1, visiting, visited)?;
    }

    visiting.remove(node_id);
    visited.insert(node_id.to_owned());
    Ok(())
}

/// Pure-Rust structural JSON repair for truncated/streaming JSON payloads.
///
/// Handles:
/// - Unclosed double-quoted strings (including trailing backslash escapes)
/// - Trailing incomplete object key / colon (`{"a": 1, "b":` or `{"a": 1, "b"`)
/// - Trailing commas before closing `}` or `]`
/// - Unclosed `{` and `[` delimiters closed in reverse order
pub fn repair_json(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return "{}".to_owned();
    }

    let mut out = String::with_capacity(trimmed.len() + 16);
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escape = false;

    for ch in trimmed.chars() {
        if in_string {
            if escape {
                escape = false;
                out.push(ch);
            } else if ch == '\\' {
                escape = true;
                out.push(ch);
            } else if ch == '"' {
                in_string = false;
                out.push(ch);
            } else if ch == '\n' || ch == '\r' {
                out.push_str("\\n");
            } else {
                out.push(ch);
            }
        } else {
            match ch {
                '"' => {
                    in_string = true;
                    out.push(ch);
                }
                '{' => {
                    stack.push('}');
                    out.push(ch);
                }
                '[' => {
                    stack.push(']');
                    out.push(ch);
                }
                '}' | ']' => {
                    strip_trailing_comma(&mut out);
                    if stack.last() == Some(&ch) {
                        stack.pop();
                        out.push(ch);
                    }
                }
                _ => out.push(ch),
            }
        }
    }

    if in_string {
        if escape {
            // Remove dangling backslash before closing quote.
            out.pop();
        }
        out.push('"');
    }

    // Trim incomplete trailing tokens like `, "key":` or `, "key"` or `tru` / `fals` / `nul` / `-`.
    loop {
        let before_len = out.len();
        trim_end_whitespace(&mut out);

        // Strip trailing incomplete keyword/number fragments right after `:` or `,` or `[`.
        if let Some(trimmed_tail) = strip_dangling_primitive(&out) {
            out.truncate(trimmed_tail);
            trim_end_whitespace(&mut out);
        }

        // Strip dangling `:` and its preceding `"key"`.
        if out.ends_with(':') {
            out.pop();
            trim_end_whitespace(&mut out);
            if let Some(new_len) = strip_trailing_string_literal(&out) {
                out.truncate(new_len);
                trim_end_whitespace(&mut out);
            }
        }

        // If inside an object and ending with a bare `"key"` right after `{` or `,`, drop that key.
        if stack.last() == Some(&'}') {
            if let Some(new_len) = strip_dangling_object_key(&out) {
                out.truncate(new_len);
                trim_end_whitespace(&mut out);
            }
        }

        strip_trailing_comma(&mut out);

        if out.len() == before_len {
            break;
        }
    }

    while let Some(closer) = stack.pop() {
        strip_trailing_comma(&mut out);
        out.push(closer);
    }

    out
}

fn trim_end_whitespace(s: &mut String) {
    while s.ends_with(|c: char| c.is_ascii_whitespace()) {
        s.pop();
    }
}

fn strip_trailing_comma(s: &mut String) {
    trim_end_whitespace(s);
    while s.ends_with(',') {
        s.pop();
        trim_end_whitespace(s);
    }
}

fn strip_trailing_string_literal(s: &str) -> Option<usize> {
    if !s.ends_with('"') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = bytes.len() - 1;
    while i > 0 {
        i -= 1;
        if bytes[i] == b'"' {
            // Count preceding backslashes to check if escaped.
            let mut bs = 0usize;
            let mut j = i;
            while j > 0 && bytes[j - 1] == b'\\' {
                bs += 1;
                j -= 1;
            }
            if bs % 2 == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn strip_dangling_object_key(s: &str) -> Option<usize> {
    let key_start = strip_trailing_string_literal(s)?;
    let prefix = s[..key_start].trim_end();
    if prefix.ends_with('{') || prefix.ends_with(',') {
        Some(prefix.len())
    } else {
        None
    }
}

fn strip_dangling_primitive(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    // Check if the tail is an incomplete literal like `tr`, `fa`, `nu`, `-`, `12.`, `1e`, `1e+`.
    let mut start = bytes.len();
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.') {
            start -= 1;
        } else {
            break;
        }
    }
    if start == bytes.len() {
        return None;
    }
    let token = &s[start..];
    let is_complete = token == "true"
        || token == "false"
        || token == "null"
        || token.parse::<f64>().is_ok() && !token.ends_with('.') && !token.ends_with('e') && !token.ends_with('E');
    if is_complete {
        return None;
    }
    let prev = s[..start].trim_end();
    if prev.ends_with(':') || prev.ends_with(',') || prev.ends_with('[') {
        Some(start)
    } else {
        None
    }
}
