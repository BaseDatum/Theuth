//! Port of `crates/desktop/ui/src/lib/pastes.ts`.
//!
//! Large pastes (> 5 lines or > 400 Unicode chars) are held as numbered chips
//! above the composer box, with inline `⟦paste n⟧` tokens inserted at the caret.
//! Deleting a token moves its paste to a shelf so Undo/Redo restores the chip;
//! submitting expands every remaining token back into the message body.

use std::collections::BTreeMap;

/// An attached reference carried as a chip until send expands it to its marker line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachRef {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub marker: String,
}

impl AttachRef {
    /// Canonical dedupe key matching `lib/attach.ts` `key(ref)`.
    pub fn dedupe_key(&self) -> String {
        format!("{}:{}", self.kind, self.id)
    }

    /// Marker line prepended to the message on submit (`lib/attach.ts` `marker(ref)`).
    pub fn marker_line(&self) -> &str {
        if self.marker.is_empty() {
            &self.title
        } else {
            &self.marker
        }
    }
}

/// Something held for the next submit and shown above the composer as a chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paste {
    /// A large pasted text block referenced by `⟦paste n⟧` in the editor.
    Text(String),
    /// An attachment path on the daemon host; `w`/`h` are 0 when dimensions are unknown.
    File { path: String, w: u32, h: u32 },
    /// An attached reference expanding to its `[attached …]` marker line.
    Ref(AttachRef),
}

/// Held pastes keyed by arrival order from 1 (keys are never reused within a composer).
pub type Pastes = BTreeMap<usize, Paste>;

/// Text blocks whose token left the text (undo, chip ✕), kept so redo restores them.
pub type Shelf = BTreeMap<usize, Paste>;

/// Inline stand-in token for held text block `n`: `⟦paste n⟧`.
pub fn token(n: usize) -> String {
    format!("\u{27E6}paste {n}\u{27E7}")
}

/// Rust `str::lines()` semantics: a trailing `\n` does not start an extra empty line.
pub fn line_count(s: &str) -> usize {
    if s.is_empty() {
        return 1;
    }
    let raw = s.split('\n').count();
    if s.ends_with('\n') {
        raw.saturating_sub(1)
    } else {
        raw
    }
}

/// Detail line shown on a held paste card (`69 lines`, `401 chars`, `1440×900`, filename, or ref title).
pub fn label(p: &Paste) -> String {
    match p {
        Paste::Text(text) => {
            let lines = line_count(text);
            if lines > 1 {
                format!("{lines} lines")
            } else {
                format!("{} chars", text.chars().count())
            }
        }
        Paste::Ref(r) => r.title.clone(),
        Paste::File { path, w, h } => {
            if *w > 0 && *h > 0 {
                format!("{w}\u{00D7}{h}")
            } else {
                path.rsplit('/').next().unwrap_or(path).to_string()
            }
        }
    }
}

fn next_key(pastes: &Pastes, floor: usize) -> usize {
    let max_in_map = pastes.keys().next_back().copied().unwrap_or(0);
    floor.max(max_in_map) + 1
}

/// Normalise CRLF/CR to LF. Small pastes (<= 5 lines and <= 400 chars) return verbatim.
/// Larger pastes are stored as a `Paste::Text` chip and return `⟦paste n⟧` (keeping any
/// single trailing newline outside the block so `expand` round-trips identically).
pub fn tokenize(text: &str, pastes: &mut Pastes, floor: usize) -> String {
    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    if line_count(&normalised) <= 5 && normalised.chars().count() <= 400 {
        return normalised;
    }
    let n = next_key(pastes, floor);
    let has_trailing_nl = normalised.ends_with('\n');
    let stored = if has_trailing_nl {
        normalised[..normalised.len() - 1].to_string()
    } else {
        normalised
    };
    pastes.insert(n, Paste::Text(stored));
    if has_trailing_nl {
        format!("{}\n", token(n))
    } else {
        token(n)
    }
}

/// Hold a file attachment for the next submit.
pub fn attach_file(path: String, w: u32, h: u32, pastes: &mut Pastes, floor: usize) -> usize {
    let n = next_key(pastes, floor);
    pastes.insert(n, Paste::File { path, w, h });
    n
}

/// Hold a reference for the next submit. Attaching the same `kind:id` twice is a no-op.
pub fn attach_ref(r: AttachRef, pastes: &mut Pastes, floor: usize) -> Option<usize> {
    let want = r.dedupe_key();
    let exists = pastes.values().any(|p| match p {
        Paste::Ref(existing) => existing.dedupe_key() == want,
        _ => false,
    });
    if exists {
        return None;
    }
    let n = next_key(pastes, floor);
    pastes.insert(n, Paste::Ref(r));
    Some(n)
}

/// Replace the text of held paste `key` (from the `TextCard` edit dialog).
pub fn retext(key: usize, text: String, pastes: &mut Pastes) {
    pastes.insert(key, Paste::Text(text));
}

/// Drop held paste `key`.
pub fn drop_paste(key: usize, pastes: &mut Pastes) -> Option<Paste> {
    pastes.remove(&key)
}

/// Highest key currently occupied on `shelf` (so new chips never reuse shelved keys).
pub fn shelf_floor(shelf: &Shelf) -> usize {
    shelf.keys().next_back().copied().unwrap_or(0)
}

/// Reconcile `pastes` against `text` through `shelf`:
/// - Any `Paste::Text` whose `⟦paste n⟧` token left `text` moves to `shelf`.
/// - Any shelved `Paste::Text` whose token reappeared in `text` (via undo/redo) moves back.
pub fn reconcile_shelved(text: &str, pastes: &mut Pastes, shelf: &mut Shelf) {
    let gone: Vec<usize> = pastes
        .iter()
        .filter_map(|(&i, p)| matches!(p, Paste::Text(_)).then_some(i))
        .filter(|&i| !text.contains(&token(i)))
        .collect();
    let back: Vec<usize> = shelf
        .keys()
        .copied()
        .filter(|&i| !pastes.contains_key(&i) && text.contains(&token(i)))
        .collect();

    for i in gone {
        if let Some(block) = pastes.remove(&i) {
            shelf.insert(i, block);
        }
    }
    for i in back {
        if let Some(block) = shelf.remove(&i) {
            pastes.insert(i, block);
        }
    }
}

/// Remove block `key`'s token from `text` (chip ✕): a token alone on its line drops the
/// line, and two blank lines it separated collapse into one.
pub fn untoken(text: &str, key: usize) -> String {
    let tok = token(key);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim() != tok {
            out.push(line.replace(&tok, ""));
        } else if out.last().is_some_and(|prev| prev.is_empty())
            && lines.get(i + 1).is_some_and(|next| next.is_empty())
        {
            i += 1;
        }
        i += 1;
    }
    out.join("\n")
}

/// Expanded send payload from editor text + held pastes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpandedMessage {
    pub text: String,
    pub files: Vec<String>,
}

/// Expand references (marker lines prepended), inline `⟦paste n⟧` tokens, and file paths
/// in arrival order.
pub fn expand(text: &str, pastes: &Pastes) -> ExpandedMessage {
    let mut files = Vec::new();
    let mut refs = Vec::new();
    for p in pastes.values() {
        match p {
            Paste::File { path, .. } => files.push(path.clone()),
            Paste::Ref(r) => refs.push(r.marker_line().to_string()),
            Paste::Text(_) => {}
        }
    }

    let body = expand_tokens(text, pastes);
    let full_text = if refs.is_empty() {
        body
    } else if body.is_empty() {
        refs.join("\n")
    } else {
        format!("{}\n{}", refs.join("\n"), body)
    };
    ExpandedMessage {
        text: full_text,
        files,
    }
}

/// Prepend a pinned reference marker line to `body` (matching `lib/attach.ts` `compose`).
pub fn compose_pinned(pinned: &AttachRef, body: &str) -> String {
    if body.is_empty() {
        pinned.marker_line().to_string()
    } else {
        format!("{}\n{body}", pinned.marker_line())
    }
}

fn expand_tokens(input: &str, pastes: &Pastes) -> String {
    const OPEN: &str = "\u{27E6}paste ";
    const CLOSE: char = '\u{27E7}';
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(OPEN) {
        out.push_str(&rest[..pos]);
        let after_open = &rest[pos + OPEN.len()..];
        if let Some(close_pos) = after_open.find(CLOSE) {
            let digits = &after_open[..close_pos];
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = digits.parse::<usize>()
                    && let Some(Paste::Text(block)) = pastes.get(&n)
                {
                    out.push_str(block);
                    rest = &after_open[close_pos + CLOSE.len_utf8()..];
                    continue;
                }
            }
        }
        // Not a known held text token: keep verbatim and advance past `OPEN`.
        out.push_str(OPEN);
        rest = after_open;
    }
    out.push_str(rest);
    out
}
