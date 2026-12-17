//! File handles (251 §4 Files): `/c/f/<handle>` serves only files a projected entry exposed. A
//! handle is a 128-bit capability, kept in memory per share and dropped when the share ends.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use data_encoding::BASE64URL_NOPAD;
use parking_lot::Mutex;
use rand::TryRng as _;

use crate::project::FileRef;

/// Largest file served.
pub const MAX_BYTES: u64 = 25 * 1024 * 1024;

/// Image types served inline; everything else (SVG included) is an attachment.
const INLINE: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
];

#[derive(Clone, Debug)]
struct Entry {
    share: String,
    path: PathBuf,
    name: String,
    mime: String,
}

/// What `/c/f/<handle>` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    /// Canonical path, re-checked at serve time.
    pub path: PathBuf,
    /// File name for `Content-Disposition`.
    pub name: String,
    /// Content type.
    pub mime: String,
    /// Inline image; otherwise `Content-Disposition: attachment`.
    pub inline: bool,
}

/// Handles of every live share.
#[derive(Default)]
pub struct Files {
    by_handle: Mutex<HashMap<String, Entry>>,
    by_path: Mutex<HashMap<(String, PathBuf), String>>,
}

fn mime_of(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain",
        "json" => "application/json",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
    .to_owned()
}

impl Files {
    /// A handle for `path` on `share`; `None` when it is not a regular file ≤ [`MAX_BYTES`], or
    /// with `images_only` when it is not an inline image type. The same path gets the same handle.
    pub fn expose(&self, share: &str, path: &Path, images_only: bool) -> Option<FileRef> {
        let canon = std::fs::canonicalize(path).ok()?;
        let meta = std::fs::metadata(&canon).ok()?;
        if !meta.is_file() || meta.len() > MAX_BYTES {
            return None;
        }
        let mime = mime_of(&canon);
        if images_only && !INLINE.contains(&mime.as_str()) {
            return None;
        }
        let name = canon
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let key = (share.to_owned(), canon.clone());
        let mut by_path = self.by_path.lock();
        let handle = by_path
            .entry(key)
            .or_insert_with(|| {
                let mut raw = [0u8; 16];
                rand::rngs::SysRng
                    .try_fill_bytes(&mut raw)
                    .expect("OS CSPRNG unavailable");
                let h = BASE64URL_NOPAD.encode(&raw);
                self.by_handle.lock().insert(
                    h.clone(),
                    Entry {
                        share: share.to_owned(),
                        path: canon.clone(),
                        name: name.clone(),
                        mime: mime.clone(),
                    },
                );
                h
            })
            .clone();
        Some(FileRef {
            handle,
            name,
            mime,
            bytes: meta.len(),
        })
    }

    /// The file behind `handle`, when its share is `live` and the path still canonicalises to
    /// the same regular file (no symlink swapped in since).
    pub fn serve(&self, handle: &str, live: impl Fn(&str) -> bool) -> Option<Served> {
        let e = self.by_handle.lock().get(handle).cloned()?;
        if !live(&e.share) {
            return None;
        }
        let canon = std::fs::canonicalize(&e.path).ok()?;
        let meta = std::fs::symlink_metadata(&canon).ok()?;
        if canon != e.path || !meta.is_file() || meta.len() > MAX_BYTES {
            return None;
        }
        Some(Served {
            inline: INLINE.contains(&e.mime.as_str()),
            path: canon,
            name: e.name,
            mime: e.mime,
        })
    }

    /// Forget every handle of `share`.
    pub fn drop_share(&self, share: &str) {
        self.by_handle.lock().retain(|_, e| e.share != share);
        self.by_path.lock().retain(|(s, _), _| s != share);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_capabilities_scoped_to_live_shares() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        let svg = dir.path().join("b.svg");
        std::fs::write(&png, b"png").unwrap();
        std::fs::write(&svg, b"<svg/>").unwrap();
        let f = Files::default();
        let a = f.expose("s1", &png, false).unwrap();
        assert_eq!(a.handle.len(), 22);
        assert_eq!(
            f.expose("s1", &png, false).unwrap().handle,
            a.handle,
            "stable"
        );
        assert_ne!(
            f.expose("s2", &png, false).unwrap().handle,
            a.handle,
            "per share"
        );
        assert!(
            f.expose("s1", &svg, true).is_none(),
            "markdown images: inline types only"
        );
        let b = f.expose("s1", &svg, false).unwrap();
        assert!(
            !f.serve(&b.handle, |_| true).unwrap().inline,
            "svg is an attachment"
        );
        assert!(f.serve(&a.handle, |_| true).unwrap().inline);
        assert!(f.serve(&a.handle, |_| false).is_none(), "share not live");
        assert!(f.serve("nope", |_| true).is_none());
        assert!(
            f.expose("s1", dir.path(), false).is_none(),
            "directories refused"
        );
        f.drop_share("s1");
        assert!(f.serve(&a.handle, |_| true).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_swapped_in_after_expose_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"png").unwrap();
        let f = Files::default();
        let h = f.expose("s", &p, false).unwrap().handle;
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", &p).unwrap();
        assert!(f.serve(&h, |_| true).is_none());
    }
}
