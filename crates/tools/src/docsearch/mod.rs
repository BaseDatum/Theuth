//! `grep`'s document mode (12 §10.1): searchable text with locations from documents (PDF pages, slides,
//! EPUB chapters, Word/ODF/RTF lines), email (`.eml`, the messages of an `.mbox`, `.msg`), Jupyter cells
//! and archives (members, nested archives up to [`MAX_DEPTH`]), plus whatever a registered [`TextSource`]
//! reads (the `file_*` format families register one: spreadsheet cells, SQLite rows, subtitle cues, …).
//!
//! Everything is in-process (no external binaries) and bounded: a per-file size cap, archive bomb guards
//! (unpacked bytes, member count, nesting depth), a time budget per call and a gate on concurrent
//! extractions. Results are cached under `<data>/cache/grep-docs` keyed by (path, size, mtime), archive
//! members by content hash, with LRU eviction past [`cache::CAP_BYTES`].

pub(crate) mod cache;
mod extract;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use parking_lot::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Serialize};

pub(crate) use extract::{Claim, classify};

/// Deepest archive nesting searched (`a.zip!b.tar.gz!c.zip!d.pdf` is depth 3).
pub const MAX_DEPTH: usize = 3;
/// Largest document read into memory (top-level file or archive member).
pub const MAX_DOC_BYTES: usize = crate::doc::MAX_BYTES;
/// Largest archive walked (it is streamed; [`MAX_UNPACKED`] bounds what it may unpack).
pub const MAX_ARCHIVE_BYTES: u64 = 4 << 30;
/// Most bytes all archive members of one top-level file may unpack to.
pub const MAX_UNPACKED: u64 = 512 << 20;
/// Most archive members (at every depth) read for one top-level file.
pub const MAX_MEMBERS: usize = 10_000;
/// Most extracted text kept per top-level file.
pub const MAX_TEXT: usize = 64 << 20;

/// Time budget for document extraction in one `grep` call; documents not started by then are
/// counted as timed out.
pub const BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// One located run of text (mirrors `formats::TextUnit`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// `page 2`, `Sheet1!B3`, `slide 3`, `message 4 "Subject"`, …; `None`: the whole document.
    pub loc: Option<String>,
    /// The text; may span several lines.
    pub text: String,
    /// Number lines inside the unit (`page 2, line 5`); false for one-value units (a cell, a row, a cue).
    pub numbered: bool,
}

impl Unit {
    /// The whole document, lines numbered from 1 (`file:12: text`).
    pub fn whole(text: impl Into<String>) -> Self {
        Self {
            loc: None,
            text: text.into(),
            numbered: true,
        }
    }

    /// A unit whose lines are numbered within `loc` (`file:page 2, line 5: text`).
    pub fn lines(loc: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            loc: Some(loc.into()),
            text: text.into(),
            numbered: true,
        }
    }

    /// The location of the match on line `line` (1-based) of this unit.
    pub(crate) fn locate(&self, line: u64) -> String {
        match (&self.loc, self.numbered) {
            (None, _) => line.to_string(),
            (Some(loc), true) => format!("{loc}, line {line}"),
            (Some(loc), false) => loc.clone(),
        }
    }
}

/// Why a file or archive member was not searched (counted in grep's `[skipped: …]` footer).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Skip {
    /// Encrypted or password-protected.
    Encrypted,
    /// Over the per-file size cap.
    TooLarge,
    /// Scanned pages without a text layer.
    Scanned,
    /// A known format with no text reader in this build.
    Unsupported,
    /// Malformed or unreadable.
    Unreadable,
    /// Over an archive guard (unpacked bytes, member count, nesting depth).
    Limits,
    /// The call's time budget ran out.
    TimedOut,
}

impl Skip {
    fn label(self) -> &'static str {
        match self {
            Skip::Encrypted => "encrypted",
            Skip::TooLarge => "too large",
            Skip::Scanned => "scanned (no text layer)",
            Skip::Unsupported => "unsupported in this build",
            Skip::Unreadable => "unreadable",
            Skip::Limits => "over archive limits",
            Skip::TimedOut => "timed out",
        }
    }
}

/// `[skipped: 3 encrypted, 2 too large]`, or `None` when nothing was skipped.
pub(crate) fn skipped_footer(skips: &BTreeMap<Skip, usize>) -> Option<String> {
    let parts: Vec<String> = skips
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(s, n)| format!("{n} {}", s.label()))
        .collect();
    (!parts.is_empty()).then(|| format!("[skipped: {}]", parts.join(", ")))
}

/// One searchable document: a file (`suffix` empty) or an archive member (`suffix` `!dir/b.tar.gz!c.pdf`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doc {
    /// Appended to the file's shown path.
    pub suffix: String,
    /// Its text, in reading order.
    pub units: Vec<Unit>,
}

/// Everything extracted from one file: its documents and what was skipped inside it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extracted {
    /// Searchable documents, in archive order.
    pub docs: Vec<Doc>,
    /// One entry per skipped file or member.
    pub skips: Vec<Skip>,
}

/// A text reader `grep` consults before its own: the `file_*` format families register one
/// (`formats-tools`), so builds without a family simply never claim its files.
pub trait TextSource: Send + Sync {
    /// Whether this source reads a file with lowercase extension `ext` (no dot) and first bytes `head`.
    fn claims(&self, ext: &str, head: &[u8]) -> bool;
    /// The file's text units. `Err(Skip::Unsupported)` hands the file back to grep's own readers.
    fn extract(&self, path: &Path, deadline: Instant, max_text: usize) -> Result<Vec<Unit>, Skip>;
}

static SOURCES: LazyLock<RwLock<Vec<Arc<dyn TextSource>>>> = LazyLock::new(Default::default);

/// Add a [`TextSource`] for every later `grep` call (process-wide).
pub fn register_source(source: Arc<dyn TextSource>) {
    SOURCES.write().push(source);
}

/// The registered sources.
pub(crate) fn sources() -> Vec<Arc<dyn TextSource>> {
    SOURCES.read().clone()
}

/// Bounds concurrent extractions to half the cores (1..=4), so a first search of a large folder
/// leaves the machine usable.
pub(crate) struct Gate {
    busy: Mutex<usize>,
    free: Condvar,
    max: usize,
}

impl Gate {
    pub(crate) fn new() -> Self {
        let cores = std::thread::available_parallelism().map_or(2, |c| c.get());
        Self {
            busy: Mutex::new(0),
            free: Condvar::new(),
            max: (cores / 2).clamp(1, 4),
        }
    }

    pub(crate) fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        {
            let mut busy = self.busy.lock();
            while *busy >= self.max {
                self.free.wait(&mut busy);
            }
            *busy += 1;
        }
        struct Release<'a>(&'a Gate);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                *self.0.busy.lock() -= 1;
                self.0.free.notify_one();
            }
        }
        let _release = Release(self);
        f()
    }
}

/// Per-call counters: the test hook for cache behaviour.
#[derive(Debug, Default)]
pub(crate) struct Stats {
    /// Files and members extracted (cache misses).
    pub extracted: std::sync::atomic::AtomicUsize,
    /// Files and members answered from the cache.
    pub cache_hits: std::sync::atomic::AtomicUsize,
}

/// Archive and size guards of one call (the `MAX_*` constants; tests shrink them).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bounds {
    /// Deepest archive nesting walked.
    pub depth: usize,
    /// Largest document or member read into memory.
    pub doc_bytes: usize,
    /// Most bytes the archive members of one top-level file may unpack to.
    pub unpacked: u64,
    /// Most archive members read for one top-level file.
    pub members: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            depth: MAX_DEPTH,
            doc_bytes: MAX_DOC_BYTES,
            unpacked: MAX_UNPACKED,
            members: MAX_MEMBERS,
        }
    }
}

/// Everything one `grep` call needs to extract documents.
pub struct Extractor {
    pub(crate) sources: Vec<Arc<dyn TextSource>>,
    pub(crate) cache: Option<cache::Cache>,
    pub(crate) deadline: Instant,
    gate: Gate,
    pub(crate) stats: Stats,
    pub(crate) bounds: Bounds,
}

impl Extractor {
    /// An extractor for one call: `sources` first, then grep's own readers; results cached in
    /// `cache_dir` (capped at [`cache::CAP_BYTES`]) when given; no extraction starts after [`BUDGET`].
    pub fn new(sources: Vec<Arc<dyn TextSource>>, cache_dir: Option<std::path::PathBuf>) -> Self {
        Self {
            sources,
            cache: cache_dir.map(|d| cache::Cache::new(d, cache::CAP_BYTES)),
            deadline: Instant::now() + BUDGET,
            gate: Gate::new(),
            stats: Stats::default(),
            bounds: Bounds::default(),
        }
    }

    /// How grep reads `path` as a document, or `None` to search it as text.
    pub(crate) fn claim(&self, path: &Path) -> Option<Claim> {
        use std::io::Read as _;
        let mut head = Vec::with_capacity(extract::HEAD);
        std::fs::File::open(path)
            .ok()?
            .take(extract::HEAD as u64)
            .read_to_end(&mut head)
            .ok()?;
        classify(&path.to_string_lossy(), &head, &self.sources)
    }

    /// Extract the file at `path` (already [`classify`]d as `claim`), through the cache.
    pub(crate) fn file(&self, path: &Path, claim: Claim) -> Extracted {
        use std::sync::atomic::Ordering::Relaxed;
        let key = std::fs::metadata(path).ok().and_then(|m| {
            let abs = std::path::absolute(path).ok()?;
            let mtime = m
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            Some(format!("file\0{}\0{}\0{mtime}", abs.display(), m.len()))
        });
        if let (Some(cache), Some(key)) = (&self.cache, &key)
            && let Some(hit) = cache.get(key)
        {
            self.stats.cache_hits.fetch_add(1, Relaxed);
            return hit;
        }
        if Instant::now() >= self.deadline {
            return Extracted {
                docs: Vec::new(),
                skips: vec![Skip::TimedOut],
            };
        }
        let out = self.gate.run(|| extract::file(self, path, claim));
        self.stats.extracted.fetch_add(1, Relaxed);
        if let (Some(cache), Some(key)) = (&self.cache, &key)
            && !out.skips.contains(&Skip::TimedOut)
        {
            cache.put(key, &out);
        }
        out
    }

    /// Files and members extracted so far in this call, and those answered from the cache.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.stats.extracted.load(Relaxed),
            self.stats.cache_hits.load(Relaxed),
        )
    }

    /// End of the call: evict least recently used cache entries past the cap.
    pub(crate) fn finish(&self) {
        if let Some(c) = &self.cache {
            c.evict();
        }
    }
}
