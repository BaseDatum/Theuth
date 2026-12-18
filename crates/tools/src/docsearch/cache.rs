//! On-disk cache of extracted text: one zstd-compressed JSON [`Extracted`] per key under
//! `<data>/cache/grep-docs/<sha256(key)>.zst`. A hit touches the entry's mtime; a call that wrote
//! entries evicts the least recently used ones once the directory passes its cap.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use super::Extracted;

/// Default cap on the cache directory.
pub const CAP_BYTES: u64 = 1 << 30;
/// Bumped whenever extraction output changes shape, so stale entries miss.
const VERSION: &str = "grep-docs-v1";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The text cache of one `grep` call.
pub(crate) struct Cache {
    dir: PathBuf,
    cap: u64,
    wrote: AtomicBool,
}

impl Cache {
    pub(crate) fn new(dir: PathBuf, cap: u64) -> Self {
        Self {
            dir,
            cap,
            wrote: AtomicBool::new(false),
        }
    }

    /// `<data>/cache/grep-docs`: the engine data dir when set, else `$THEUTH_DATA_DIR`, else the
    /// system temp dir.
    pub(crate) fn default_dir() -> PathBuf {
        let data = crate::seat::engine_data_dir()
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                std::env::var_os("THEUTH_DATA_DIR")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });
        match data {
            Some(d) => d.join("cache").join("grep-docs"),
            None => std::env::temp_dir().join("theuth-grep-docs"),
        }
    }

    pub(super) fn path(&self, key: &str) -> PathBuf {
        let mut h = Sha256::new();
        h.update(VERSION.as_bytes());
        h.update([0]);
        h.update(key.as_bytes());
        self.dir
            .join(format!("{}.zst", hex::encode(&h.finalize()[..16])))
    }

    pub(crate) fn get(&self, key: &str) -> Option<Extracted> {
        let path = self.path(key);
        let raw = std::fs::read(&path).ok()?;
        let json = zstd::decode_all(raw.as_slice()).ok()?;
        let hit = serde_json::from_slice(&json).ok()?;
        // LRU: a hit is a use.
        if let Ok(f) = std::fs::File::options().append(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(hit)
    }

    pub(crate) fn put(&self, key: &str, value: &Extracted) {
        let Ok(json) = serde_json::to_vec(value) else {
            return;
        };
        let Ok(packed) = zstd::encode_all(json.as_slice(), 3) else {
            return;
        };
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.path(key);
        let tmp = self.dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let written = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&packed));
        if written.is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            self.wrote.store(true, Ordering::Relaxed);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// After a call that wrote entries: drop the least recently used until the directory is under
    /// 90% of its cap.
    pub(crate) fn evict(&self) {
        if self.wrote.load(Ordering::Relaxed) {
            evict_dir(&self.dir, self.cap);
        }
    }
}

fn evict_dir(dir: &Path, cap: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| {
                (
                    m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    m.len(),
                    e.path(),
                )
            })
        })
        .collect();
    let mut total: u64 = entries.iter().map(|e| e.1).sum();
    if total <= cap {
        return;
    }
    entries.sort();
    let target = cap / 10 * 9;
    for (_, len, path) in entries {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}
