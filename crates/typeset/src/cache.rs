//! LRU of stateless compile outputs: at most 256 entries and 64 MiB of SVG/diagnostic text.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

use crate::CompileOutput;

const MAX_ENTRIES: usize = 256;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct Lru {
    map: HashMap<String, Entry>,
    bytes: usize,
    tick: u64,
}

struct Entry {
    out: Arc<CompileOutput>,
    bytes: usize,
    used: u64,
}

static CACHE: LazyLock<Mutex<Lru>> = LazyLock::new(Mutex::default);

pub(crate) fn get(key: &str) -> Option<Arc<CompileOutput>> {
    let mut lru = CACHE.lock();
    lru.tick += 1;
    let tick = lru.tick;
    let entry = lru.map.get_mut(key)?;
    entry.used = tick;
    Some(entry.out.clone())
}

pub(crate) fn put(key: String, out: CompileOutput) {
    let bytes = weight(&out);
    if bytes > MAX_BYTES {
        return;
    }
    let mut lru = CACHE.lock();
    lru.tick += 1;
    let used = lru.tick;
    if let Some(old) = lru.map.insert(
        key,
        Entry {
            out: Arc::new(out),
            bytes,
            used,
        },
    ) {
        lru.bytes -= old.bytes;
    }
    lru.bytes += bytes;
    while lru.map.len() > MAX_ENTRIES || lru.bytes > MAX_BYTES {
        let Some(oldest) = lru
            .map
            .iter()
            .min_by_key(|(_, e)| e.used)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        if let Some(e) = lru.map.remove(&oldest) {
            lru.bytes -= e.bytes;
        }
    }
}

fn weight(out: &CompileOutput) -> usize {
    let pages: usize = out
        .pages
        .iter()
        .map(|p| p.svg.len() + p.hash.len() + 64)
        .sum();
    let diags: usize = out
        .diagnostics
        .iter()
        .map(|d| d.message.len() + d.hints.iter().map(String::len).sum::<usize>() + 64)
        .sum();
    let notes: usize = out.notes.iter().map(|n| n.text.len() + 8).sum();
    pages + diags + notes + out.key.len() + 128
}
