//! Board anchor model, overlap/containment math, deep-link grammar, and per-board anchor store.
//!
//! Ports `crates/desktop/ui/src/components/board/anchors.ts` and
//! `crates/desktop/ui/src/components/chat/surface/anchor.ts`.
//!
//! Owned by lane `viewer-board`.

use std::collections::BTreeMap;

/// Frozen seam summary type for external callers inspecting board anchors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardAnchor {
    pub id: String,
    pub label: String,
    pub excerpt: String,
}

/// Design 71 §2.3: what a `code:` link, a diagram unit `ref`, an `Excerpt` path, and a gutter row
/// all resolve to.
///
/// Grammar:
/// - `CodeAnchor  := <path>#L<a>-L<b> | <path>#L<a> | <path>` (root-relative, 1-based, inclusive)
/// - `BlockAnchor := block:<blockId>`
///
/// `#L<a>` parses as `lines: Some((a, a))`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    Code {
        path: String,
        lines: Option<(u32, u32)>,
    },
    Block {
        id: String,
    },
}

impl Anchor {
    pub fn code(path: impl Into<String>, lines: Option<(u32, u32)>) -> Self {
        Self::Code {
            path: path.into(),
            lines,
        }
    }

    pub fn block(id: impl Into<String>) -> Self {
        Self::Block { id: id.into() }
    }

    pub fn as_code(&self) -> Option<(&str, Option<(u32, u32)>)> {
        match self {
            Self::Code { path, lines } => Some((path.as_str(), *lines)),
            Self::Block { .. } => None,
        }
    }
}

/// Validate a root-relative path matching `surface/anchor.ts#checkPath`.
pub fn check_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty path".to_owned());
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(format!("path must be root-relative, not absolute: {path:?}"));
    }
    if let Some(colon) = path.find(':') {
        let prefix = &path[..colon];
        if !prefix.is_empty()
            && prefix.as_bytes()[0].is_ascii_alphabetic()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
        {
            return Err(format!("path must not carry a scheme: {prefix}:"));
        }
        return Err(format!(
            "path must not contain ':'; a line is #L<n>, not :<n>: {path:?}"
        ));
    }
    if path.contains('#') {
        return Err("path must not contain '#'; the line range follows a single '#'".to_owned());
    }
    if path.chars().any(|c| c.is_whitespace() && c != ' ') {
        return Err("path must not contain line breaks or tabs".to_owned());
    }
    for seg in path.split('/') {
        if seg.is_empty() {
            return Err(format!("empty path segment in {path:?}"));
        }
        if seg == "." || seg == ".." {
            return Err(format!("path must not contain {seg:?}: {path:?}"));
        }
    }
    Ok(())
}

/// Parse `L<a>` or `L<a>-L<b>` where `1 <= a <= b`.
fn parse_lines(f: &str) -> Result<(u32, u32), String> {
    let bad = || format!("expected #L<a> or #L<a>-L<b>, got #{f}");
    let parse_one = |t: &str| -> Option<u32> {
        let digits = t.strip_prefix('L')?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = digits.parse::<u32>().ok()?;
        (n >= 1).then_some(n)
    };
    let (a_str, b_str) = match f.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (f, None),
    };
    let a = parse_one(a_str).ok_or_else(bad)?;
    let b = match b_str {
        Some(bs) => parse_one(bs).ok_or_else(bad)?,
        None => a,
    };
    if b < a {
        return Err(format!("L{b} is before L{a}"));
    }
    Ok((a, b))
}

/// Parse one anchor string according to the Design 71 §2.3 grammar.
pub fn parse_anchor(s: &str) -> Result<Anchor, String> {
    if let Some(id) = s.strip_prefix("block:") {
        if id.is_empty() || id.chars().any(char::is_whitespace) {
            return Err("block:<id> needs a non-blank id".to_owned());
        }
        return Ok(Anchor::Block { id: id.to_owned() });
    }
    let (path, frag) = match s.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (s, None),
    };
    check_path(path)?;
    match frag {
        None => Ok(Anchor::Code {
            path: path.to_owned(),
            lines: None,
        }),
        Some(f) => {
            let lines = parse_lines(f)?;
            Ok(Anchor::Code {
                path: path.to_owned(),
                lines: Some(lines),
            })
        }
    }
}

/// Permissive parser for external query strings / headless fixtures (`?anchor=` or `BoardViewUi::active_anchor`)
/// accepting canonical `path#L<a>-L<b>`, `code:path#L<a>-L<b>`, `block:<id>`, or `path:<a>-<b>`.
pub fn parse_anchor_loose(raw: &str) -> Option<Anchor> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.strip_prefix("code:").unwrap_or(trimmed);
    if let Ok(a) = parse_anchor(stripped) {
        return Some(a);
    }
    // Accept `path:<a>-<b>` or `path:<a>` when passed from `BoardAt` or scene fixtures.
    if let Some((path, span)) = stripped.rsplit_once(':')
        && check_path(path).is_ok()
    {
        let (a, b) = match span.split_once('-') {
            Some((lo, hi)) => (lo.parse::<u32>().ok()?, hi.parse::<u32>().ok()?),
            None => {
                let n = span.parse::<u32>().ok()?;
                (n, n)
            }
        };
        if a >= 1 && b >= a {
            return Some(Anchor::Code {
                path: path.to_owned(),
                lines: Some((a, b)),
            });
        }
    }
    None
}

/// What an anchored element is, for tour ordering and side-pane excerpt selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ElementKind {
    Span,
    Unit,
    Excerpt,
    Row,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredAnchor {
    pub anchor: Anchor,
    pub kind: ElementKind,
    pub block_id: String,
}

/// Stage target of a tour stop: a diagram block (with optional unit id to highlight) or an excerpt block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TourStage {
    pub block_id: String,
    pub unit: Option<String>,
}

/// One stop of a tour (M6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TourStop {
    pub anchor: Option<Anchor>,
    pub kind: ElementKind,
    pub label: String,
    pub detail: Option<String>,
    pub stage: Option<TourStage>,
}

/// Currently pinned anchor (opened in the side pane).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedAnchor {
    pub anchor: Anchor,
    pub by: String,
    pub claim: Option<String>,
}

/// Active stepped tour state (`block_id: None` = whole-board "Tour this board").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TourSession {
    pub stops: Vec<TourStop>,
    pub index: usize,
    pub by: String,
    pub block_id: Option<String>,
}

/// Hover lights after 120 ms on a fine pointer; focus lights at once (§0 Q2).
pub const HOVER_MS: u64 = 120;

/// Per-board anchor store (ports `createAnchorStore` in `anchors.ts`).
#[derive(Clone, Debug, Default)]
pub struct AnchorStoreState {
    pub hover: Option<Anchor>,
    pub pinned: Option<PinnedAnchor>,
    pub tour: Option<TourSession>,
    pub registry: BTreeMap<String, RegisteredAnchor>,
}

impl AnchorStoreState {
    pub fn set_hover(&mut self, anchor: Option<Anchor>) {
        self.hover = anchor;
    }

    pub fn pin(&mut self, anchor: Anchor, by: impl Into<String>, claim: Option<String>) {
        self.pinned = Some(PinnedAnchor {
            anchor,
            by: by.into(),
            claim,
        });
    }

    pub fn unpin(&mut self) -> Option<String> {
        self.pinned.take().map(|p| p.by)
    }

    pub fn open_tour(
        &mut self,
        stops: Vec<TourStop>,
        index: usize,
        by: impl Into<String>,
        block_id: Option<String>,
    ) {
        if stops.is_empty() {
            return;
        }
        let clamped = index.min(stops.len().saturating_sub(1));
        self.tour = Some(TourSession {
            stops,
            index: clamped,
            by: by.into(),
            block_id,
        });
    }

    pub fn step_tour(&mut self, index: usize) -> Option<usize> {
        let t = self.tour.as_mut()?;
        if t.stops.is_empty() {
            return None;
        }
        let clamped = index.min(t.stops.len() - 1);
        t.index = clamped;
        Some(clamped)
    }

    pub fn close_tour(&mut self) -> Option<String> {
        self.tour.take().map(|t| t.by)
    }

    pub fn register(&mut self, id: impl Into<String>, entry: RegisteredAnchor) {
        self.registry.insert(id.into(), entry);
    }
}

/// The rule that makes three things one: same path and overlapping ranges; a bare path covers the whole file.
pub fn overlaps(a: &Anchor, b: &Anchor) -> bool {
    match (a, b) {
        (Anchor::Block { id: id_a }, Anchor::Block { id: id_b }) => id_a == id_b,
        (
            Anchor::Code {
                path: pa,
                lines: la,
            },
            Anchor::Code {
                path: pb,
                lines: lb,
            },
        ) => {
            if pa != pb {
                return false;
            }
            match (la, lb) {
                (Some((a0, a1)), Some((b0, b1))) => a0 <= b1 && b0 <= a1,
                _ => true,
            }
        }
        _ => false,
    }
}

/// `outer` is the code window for `inner`: same file and `inner`'s lines sit inside `outer`'s
/// (a bare `inner` never does).
pub fn contains(outer: &Anchor, inner: &Anchor) -> bool {
    let (
        Anchor::Code {
            path: po,
            lines: lo,
        },
        Anchor::Code {
            path: pi,
            lines: li,
        },
    ) = (outer, inner)
    else {
        return false;
    };
    if po != pi {
        return false;
    }
    match (lo, li) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some((o0, o1)), Some((i0, i1))) => o0 <= i0 && i1 <= o1,
    }
}

/// The lines of `a` that fall inside `range`, or `None` when none do (a bare path lights the frame, not rows).
pub fn intersect(a: &Anchor, range: (u32, u32)) -> Option<(u32, u32)> {
    let Anchor::Code {
        lines: Some((a0, a1)),
        ..
    } = a
    else {
        return None;
    };
    let lo = (*a0).max(range.0);
    let hi = (*a1).min(range.1);
    (lo <= hi).then_some((lo, hi))
}

/// Back to the grammar: `path#L<a>-L<b>`, `path#L<a>`, `path`, `block:<id>`.
pub fn format_anchor(a: &Anchor) -> String {
    match a {
        Anchor::Block { id } => format!("block:{id}"),
        Anchor::Code { path, lines: None } => path.clone(),
        Anchor::Code {
            path,
            lines: Some((lo, hi)),
        } => {
            if lo == hi {
                format!("{path}#L{lo}")
            } else {
                format!("{path}#L{lo}-L{hi}")
            }
        }
    }
}

/// M4: exactly one active anchor — the tour step, else the pin, else the hover.
pub fn active_of(store: &AnchorStoreState) -> Option<&Anchor> {
    if let Some(tour) = &store.tour {
        return tour.stops.get(tour.index).and_then(|s| s.anchor.as_ref());
    }
    if let Some(pinned) = &store.pinned {
        return Some(&pinned.anchor);
    }
    store.hover.as_ref()
}
