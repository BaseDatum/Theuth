//! Inline `TASK-123` / `T-42` key detection, RPC resolution cache (`ResolveTaskKeys`),
//! and interactive pill badges.
//!
//! Ports `crates/desktop/ui/src/components/editor/taskKeyLinks.ts` and `lib/task-keys.ts`.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use rune::{Cursor, Cx, El, Tx, row, text};

use crate::app::{State, navigate_view};
use crate::theme::{radius, text_xs, text_xs_mono, tok, weight};
use crate::wire::{methods, types};

thread_local! {
    static RESOLVED_KEYS: RefCell<HashMap<String, Option<types::ResolvedKey>>> = RefCell::new(HashMap::new());
    static IN_FLIGHT_KEYS: RefCell<BTreeSet<String>> = RefCell::new(BTreeSet::new());
}

/// Frozen seam (`CONTRACT.md`): scan `text` for task/item keys matching `\b[A-Z][A-Z0-9]{0,5}-\d+\b`
/// (skipping URLs and inline code spans) and return `(start_byte, end_byte, key)`.
pub fn parse_task_keys(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_code = false;

    while i < len {
        // Toggle inline code spans (`...`) so code tokens aren't pillified.
        if bytes[i] == b'`' {
            in_code = !in_code;
            i += 1;
            continue;
        }
        if in_code {
            i += 1;
            continue;
        }

        // Skip non-ASCII bytes safely (task keys, URLs, backticks, and wiki links are ASCII).
        if bytes[i] >= 0x80 {
            i += 1;
            continue;
        }

        // Skip URLs (`http://`, `https://`).
        if bytes[i..].starts_with(b"http://") || bytes[i..].starts_with(b"https://") {
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            continue;
        }

        // Skip [[...]] wiki links (bytes[i] and bytes[i+1] are ASCII '[', so i+2 is a char boundary).
        if i + 1 < len && bytes[i] == b'[' && bytes[i + 1] == b'[' {
            if let Some(rel) = text[i + 2..].find("]]") {
                i = i + 2 + rel + 2;
                continue;
            }
        }

        // Must start at a word boundary with an uppercase ASCII letter.
        let prev_is_word = i > 0 && is_word_byte(bytes[i - 1]);
        if !prev_is_word && bytes[i].is_ascii_uppercase() {
            let start = i;
            let mut p = i + 1;
            // Prefix: 1..=6 chars `[A-Z][A-Z0-9]{0,5}`
            while p < len
                && (p - start) < 6
                && (bytes[p].is_ascii_uppercase() || bytes[p].is_ascii_digit())
            {
                p += 1;
            }
            if p < len && bytes[p] == b'-' {
                let dash = p;
                let mut d = dash + 1;
                while d < len && bytes[d].is_ascii_digit() {
                    d += 1;
                }
                let has_digits = d > dash + 1;
                let next_is_word = d < len && is_word_byte(bytes[d]);
                if has_digits && !next_is_word {
                    out.push((start, d, text[start..d].to_owned()));
                    i = d;
                    continue;
                }
            }
        }

        i += 1;
    }

    out
}

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Return the cached resolution result for `key` if already resolved.
pub fn get_resolved_key(key: &str) -> Option<types::ResolvedKey> {
    RESOLVED_KEYS.with(|m| m.borrow().get(key).cloned().flatten())
}

/// Return true if `key` has been looked up and confirmed nonexistent (`Some(None)`).
pub fn is_known_missing(key: &str) -> bool {
    RESOLVED_KEYS.with(|m| matches!(m.borrow().get(key), Some(None)))
}

/// Batch-resolve unknown task/item keys via `methods::ResolveTaskKeys`.
pub fn ensure_task_keys_resolved(s: &mut State, keys: &[String], tx: &mut Tx) {
    let mut missing = Vec::new();
    RESOLVED_KEYS.with(|cache| {
        IN_FLIGHT_KEYS.with(|inflight| {
            let cache_ref = cache.borrow();
            let mut inflight_mut = inflight.borrow_mut();
            for k in keys {
                if !cache_ref.contains_key(k) && !inflight_mut.contains(k) {
                    inflight_mut.insert(k.clone());
                    missing.push(k.clone());
                }
            }
        });
    });

    if missing.is_empty() {
        return;
    }

    let requested = missing.clone();
    tx.live_only();
    s.rpc
        .call::<methods::ResolveTaskKeys>((missing,), move |s2, res, tx2| {
            IN_FLIGHT_KEYS.with(|inf| {
                let mut inf_mut = inf.borrow_mut();
                for k in &requested {
                    inf_mut.remove(k);
                }
            });
            if let Ok(map) = res {
                RESOLVED_KEYS.with(|cache| {
                    let mut c = cache.borrow_mut();
                    for k in &requested {
                        c.insert(k.clone(), map.get(k).cloned());
                    }
                });
                let rev = s2.ui.highlighted_index("editor-task-keys-rev");
                s2.ui
                    .set_highlighted_index("editor-task-keys-rev", rev.wrapping_add(1));
                tx2.instant();
            }
        });
}

/// Route path for a resolved task or item key (`taskKeyRoute`).
pub fn task_key_route(resolved: &types::ResolvedKey) -> String {
    if resolved.kind == "item" {
        format!("/items/{}", resolved.id)
    } else {
        format!("/tasks/{}", resolved.id)
    }
}

/// Navigate when a task-key pill is clicked.
pub fn navigate_task_key(s: &mut State, key: &str, tx: &mut Tx) {
    if let Some(resolved) = get_resolved_key(key) {
        navigate_view(s, task_key_route(&resolved), tx);
    } else {
        // Fallback: trigger resolution & navigate by key slug.
        let key_owned = key.to_owned();
        s.rpc
            .call::<methods::ResolveTaskKeys>((vec![key_owned.clone()],), move |s2, res, tx2| {
                if let Ok(map) = res {
                    if let Some(found) = map.get(&key_owned) {
                        RESOLVED_KEYS.with(|c| {
                            c.borrow_mut()
                                .insert(key_owned.clone(), Some(found.clone()));
                        });
                        navigate_view(s2, task_key_route(found), tx2);
                        return;
                    }
                }
                navigate_view(s2, format!("/tasks/{key_owned}"), tx2);
            });
    }
}

/// Render an inline `TASK-123` pill badge matching `taskKeyLinks.ts` styling.
pub fn view_task_key_pill(s: &State, cx: &Cx<State>, el_key: String, task_key: &str) -> El {
    let _rev = s.ui.highlighted_index("editor-task-keys-rev");
    let t = tok(cx);
    let resolved = get_resolved_key(task_key);
    let k_owned = task_key.to_owned();

    let mut pill = row()
        .key(el_key)
        .items_center()
        .gap(4.0)
        .px(5.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2)
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .child(text(task_key).font(text_xs_mono(weight::MEDIUM)).color(t.fg_accent));

    if let Some(ref res) = resolved {
        if !res.title.trim().is_empty() {
            let short_title = if res.title.chars().count() > 28 {
                let mut s_t: String = res.title.chars().take(27).collect();
                s_t.push('…');
                s_t
            } else {
                res.title.clone()
            };
            pill = pill.child(text(short_title).font(text_xs(weight::NORMAL)).color(t.fg_secondary));
        }
    }

    pill.on_press(move |s2: &mut State, tx: &mut Tx| {
        navigate_task_key(s2, &k_owned, tx);
    })
}

#[cfg(test)]
mod tests {
    use super::parse_task_keys;

    #[test]
    fn parse_task_keys_handles_multibyte_utf8_and_urls() {
        let s = "Dreaming · T-464 — see https://example.com/T-999 and `SQ-1` + [[T-2]] + TASK-7";
        let found: Vec<String> = parse_task_keys(s).into_iter().map(|(_, _, k)| k).collect();
        assert_eq!(found, vec!["T-464", "TASK-7"]);
    }
}
