//! Live anchor verification against the working tree (`live.ts`, Design 71 M6).
//!
//! Computes SHA-256 digests of quoted excerpts, batches `code.locate` RPC calls
//! with generation fencing, tracks per-anchor `Located` status (`same`, `changed`,
//! `moved`, `missing`), and renders the live status pill.
//!
//! Owned by lane `viewer-board`.

use std::collections::{BTreeMap, BTreeSet};

use rune::{el, row, text, Cursor, Cx, El, LoopSpec, TextStyle};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::wire::methods;
use crate::wire::types::{LocateAnchor, LocateStatus, Located};

use super::anchors::{format_anchor, Anchor};
use super::blocks::{
    classify_code, code_anchor, excerpt_lines, memoized_blocks, plain_text, root_of, BlockKind,
    CodeKind, DocBlock, ExcerptProps, Inline,
};
use super::units::units_of;

/// One batched anchor verification request.
#[derive(Clone, Debug)]
pub struct LiveRequest {
    pub key: String,
    pub anchor: LocateAnchor,
}

/// Per-board live verification cache and inflight tracker (`LiveStore` in `live.ts`).
#[derive(Clone, Debug, Default)]
pub struct LiveStoreState {
    pub entries: BTreeMap<String, Located>,
    pub inflight: BTreeSet<String>,
    pub errors: BTreeMap<String, String>,
    pub verifying: bool,
    pub verified_revision: Option<u64>,
    pub generation: u64,
    pub root_override: Option<String>,
}

impl LiveStoreState {
    pub fn get(&self, key: &str) -> Option<&Located> {
        self.entries.get(key)
    }

    pub fn is_loading(&self, key: &str) -> bool {
        self.inflight.contains(key)
    }

    pub fn error_for(&self, key: &str) -> Option<&str> {
        self.errors.get(key).map(String::as_str)
    }

    pub fn stale_entries(&self) -> Vec<(&str, &Located)> {
        self.entries
            .iter()
            .filter(|(_, loc)| loc.status != LocateStatus::Same)
            .map(|(k, v)| (k.as_str(), v))
            .collect()
    }

    pub fn stale_count(&self) -> usize {
        self.entries
            .values()
            .filter(|loc| loc.status != LocateStatus::Same)
            .count()
    }
}

/// Stable cache key for an excerpt block (`excerptKey` in `live.ts`).
pub fn excerpt_key(ex: &ExcerptProps) -> String {
    let lines = excerpt_lines(&ex.text);
    let end = if lines.is_empty() {
        ex.start
    } else {
        ex.start
            .saturating_add(lines.len() as u32)
            .saturating_sub(1)
    };
    let sym = ex.symbol.as_deref().unwrap_or("");
    format!("{}#{}-{}#{sym}", ex.path, ex.start, end)
}

/// Convert a parsed [`Anchor`] to a wire [`LocateAnchor`] (only `Anchor::Code` is locatable).
pub fn to_locate(anchor: &Anchor) -> Option<LocateAnchor> {
    match anchor {
        Anchor::Code { path, lines } => Some(LocateAnchor {
            path: path.clone(),
            start: lines.map(|(a, _)| a),
            end: lines.map(|(_, b)| b),
            symbol: None,
            text_sha: None,
        }),
        Anchor::Block { .. } => None,
    }
}

/// Collect every locatable anchor and excerpt in `blocks`, deduplicated by key.
pub fn collect_requests(blocks: &[DocBlock]) -> Vec<LiveRequest> {
    let mut map: BTreeMap<String, LocateAnchor> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    collect_requests_inner(blocks, &mut map, &mut order);
    order
        .into_iter()
        .filter_map(|key| map.remove(&key).map(|anchor| LiveRequest { key, anchor }))
        .collect()
}

fn insert_req(
    map: &mut BTreeMap<String, LocateAnchor>,
    order: &mut Vec<String>,
    key: String,
    req: LocateAnchor,
) {
    if !map.contains_key(&key) {
        order.push(key.clone());
        map.insert(key, req);
    } else if req.text_sha.is_some() {
        map.insert(key, req);
    }
}

fn collect_requests_inner(
    blocks: &[DocBlock],
    map: &mut BTreeMap<String, LocateAnchor>,
    order: &mut Vec<String>,
) {
    for b in blocks {
        if let BlockKind::CodeBlock { language, content } = &b.kind {
            let code = plain_text(content);
            match classify_code(language, &code) {
                CodeKind::Excerpt(ex) => {
                    let lines = excerpt_lines(&ex.text);
                    let end = if lines.is_empty() {
                        ex.start
                    } else {
                        ex.start
                            .saturating_add(lines.len() as u32)
                            .saturating_sub(1)
                    };
                    let joined = lines.join("\n");
                    let sha = sha256_hex(&joined);
                    let key = excerpt_key(&ex);
                    insert_req(
                        map,
                        order,
                        key,
                        LocateAnchor {
                            path: ex.path,
                            start: Some(ex.start),
                            end: Some(end),
                            symbol: ex.symbol,
                            text_sha: Some(sha),
                        },
                    );
                }
                CodeKind::Diagram(d) => {
                    for u in units_of(&d) {
                        if let Some(a) = u.anchor {
                            if let Some(req) = to_locate(&a) {
                                insert_req(map, order, format_anchor(&a), req);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        for item in b.inline_content() {
            if let Inline::Link { href, .. } = item {
                if let Some(a) = code_anchor(href) {
                    if let Some(req) = to_locate(&a) {
                        insert_req(map, order, format_anchor(&a), req);
                    }
                }
            }
        }

        if !b.children.is_empty() {
            collect_requests_inner(&b.children, map, order);
        }
    }
}

/// Resolve the project root directory to send with `code.locate` for `doc_id`.
///
/// Checks: explicit override -> YAML frontmatter `root:` -> document metadata `project`.
pub fn project_root_for(s: &State, doc_id: &str) -> Option<String> {
    if let Some(ui) = s.viewers.board.by_doc.get(doc_id) {
        if let Some(ref root) = ui.live.root_override {
            if !root.trim().is_empty() {
                return Some(root.clone());
            }
        }
    }
    if let Some(ch) = s.doc_sync.channels.get(doc_id) {
        let blocks = memoized_blocks(doc_id, &ch.doc, ch.revision);
        if let Some(root) = root_of(&blocks) {
            return Some(root);
        }
        if let Some(ref meta) = ch.meta {
            if let Some(ref project) = meta.project {
                if !project.trim().is_empty() {
                    return Some(project.clone());
                }
            }
        }
    }
    None
}

/// Verify every anchor and excerpt in `blocks` against the working tree (`verifyAll` in `live.ts`).
pub fn verify_all(s: &mut State, doc_id: &str, blocks: &[DocBlock]) {
    let Some(root) = project_root_for(s, doc_id) else {
        return;
    };
    let reqs = collect_requests(blocks);
    let rev = s.doc_sync.channels.get(doc_id).map(|c| c.revision);
    if reqs.is_empty() {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.live.verifying = false;
        ui.live.verified_revision = rev;
        return;
    }

    let keys: Vec<String> = reqs.iter().map(|r| r.key.clone()).collect();
    let anchors: Vec<LocateAnchor> = reqs.into_iter().map(|r| r.anchor).collect();

    let generation = {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.live.generation = ui.live.generation.wrapping_add(1);
        ui.live.verifying = true;
        ui.live.verified_revision = rev;
        for k in &keys {
            ui.live.inflight.insert(k.clone());
            ui.live.errors.remove(k);
        }
        ui.live.generation
    };

    let doc_id_owned = doc_id.to_owned();
    s.rpc
        .call::<methods::CodeLocate>((root, anchors), move |s, res, _tx| {
            let ui = s.viewers.board.ui_mut(&doc_id_owned);
            if ui.live.generation != generation {
                return;
            }
            ui.live.verifying = false;
            for k in &keys {
                ui.live.inflight.remove(k);
            }
            match res {
                Ok(rows) => {
                    for (k, loc) in keys.into_iter().zip(rows.into_iter()) {
                        ui.live.errors.remove(&k);
                        ui.live.entries.insert(k, loc);
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    for k in keys {
                        ui.live.errors.insert(k, msg.clone());
                    }
                }
            }
        });
}

/// Fetch one anchor on demand (used by `LiveWindow` when pinning an anchor not covered by an excerpt).
pub fn ensure_locate(s: &mut State, doc_id: &str, key: String, anchor: LocateAnchor) {
    let Some(root) = project_root_for(s, doc_id) else {
        return;
    };
    {
        let ui = s.viewers.board.ui_mut(doc_id);
        if ui.live.entries.contains_key(&key) || ui.live.inflight.contains(&key) {
            return;
        }
        ui.live.inflight.insert(key.clone());
        ui.live.errors.remove(&key);
    }

    let doc_id_owned = doc_id.to_owned();
    let key_done = key.clone();
    s.rpc
        .call::<methods::CodeLocate>((root, vec![anchor]), move |s, res, _tx| {
            let ui = s.viewers.board.ui_mut(&doc_id_owned);
            ui.live.inflight.remove(&key_done);
            match res {
                Ok(mut rows) => {
                    if let Some(loc) = rows.pop() {
                        ui.live.errors.remove(&key_done);
                        ui.live.entries.insert(key_done, loc);
                    }
                }
                Err(err) => {
                    ui.live.errors.insert(key_done, err.to_string());
                }
            }
        });
}

/// Human-readable drift chip label for a `Located` entry (`chipText` in `live.ts`).
pub fn chip_text(loc: &Located) -> Option<String> {
    match loc.status {
        LocateStatus::Same => None,
        LocateStatus::Changed => Some("changed".to_owned()),
        LocateStatus::Moved => {
            if loc.end > loc.start {
                Some(format!("moved → L{}-L{}", loc.start, loc.end))
            } else {
                Some(format!("moved → L{}", loc.start))
            }
        }
        LocateStatus::Missing => Some("missing".to_owned()),
    }
}

/// Infer syntax-highlighter language tag from a source path (`langOf` in `live.ts`).
pub fn lang_of(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("rs") => "rust",
        Some("ts" | "tsx" | "mts" | "cts") => "typescript",
        Some("js" | "jsx" | "mjs" | "cjs") => "javascript",
        Some("py" | "pyi") => "python",
        Some("go") => "go",
        Some("sh" | "bash" | "zsh") => "bash",
        Some("json" | "jsonc") => "json",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("md" | "mdx") => "markdown",
        Some("css" | "scss") => "css",
        Some("html" | "htm") => "html",
        Some("sql") => "sql",
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp" | "hh") => "cpp",
        Some("java") => "java",
        Some("rb") => "ruby",
        Some("swift") => "swift",
        Some("kt" | "kts") => "kotlin",
        Some("zig") => "zig",
        _ => "",
    }
}

/// Frozen public seam: render the live-verification / staleness status pill for `doc_id`.
pub fn view_live_pill(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let t = tok(cx);
    let ui = s.viewers.board.by_doc.get(doc_id);
    let has_root = project_root_for(s, doc_id).is_some();
    let verifying = ui.map(|u| u.live.verifying).unwrap_or(false);
    let total = ui.map(|u| u.live.entries.len()).unwrap_or(0);
    let stale = ui.map(|u| u.live.stale_count()).unwrap_or(0);

    if !has_root && total == 0 && !verifying {
        return None;
    }

    let (dot_color, fg, bg, border_col, label) = if verifying {
        (
            t.fg_accent,
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
            "Verifying…".to_owned(),
        )
    } else if stale > 0 {
        (
            t.status_warning_fg,
            t.status_warning_fg,
            t.status_warning_fg.alpha(0.10),
            t.status_warning_fg.alpha(0.32),
            if stale == 1 {
                "1 anchor stale".to_owned()
            } else {
                format!("{stale} anchors stale")
            },
        )
    } else if total > 0 {
        (
            t.status_success_fg,
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
            format!("{total} verified"),
        )
    } else {
        (
            t.fg_tertiary,
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
            "Verify anchors".to_owned(),
        )
    };

    let mut dot = el()
        .key(format!("board-live-dot-{doc_id}"))
        .size(6.0, 6.0)
        .radius(9999.0)
        .fill(dot_color);
    if verifying {
        dot = dot.looping(LoopSpec::opacity(1.2, 0.0, 0.35, 1.0));
    }

    let mut refresh_icon = icons::refresh_cw(11.0, fg);
    if verifying {
        refresh_icon = refresh_icon
            .key(format!("board-live-spin-{doc_id}"))
            .looping(LoopSpec::rotation(1.0).essential(true));
    }

    let doc_id_owned = doc_id.to_owned();
    Some(
        row()
            .key(format!("board-live-pill-{doc_id}"))
            .items_center()
            .gap(6.0)
            .px(9.0)
            .py(3.5)
            .radius(9999.0)
            .fill(bg)
            .border(1.0, border_col)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_3)
            .help("Check anchors against the working tree")
            .child(dot)
            .child(
                text(label)
                    .font(TextStyle::new(11.0, 500.0).lh(14.0).mono())
                    .color(fg),
            )
            .child(refresh_icon)
            .on_press(move |s: &mut State| {
                if let Some(ch) = s.doc_sync.channels.get(&doc_id_owned) {
                    let blocks = memoized_blocks(&doc_id_owned, &ch.doc, ch.revision);
                    verify_all(s, &doc_id_owned, &blocks);
                }
            }),
    )
}

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256 (avoids requiring a new Cargo dependency)
// ---------------------------------------------------------------------------

/// Compute lowercase hexadecimal SHA-256 of UTF-8 `input`.
pub fn sha256_hex(input: &str) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bytes = input.as_bytes();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((bytes.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(bytes);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}
