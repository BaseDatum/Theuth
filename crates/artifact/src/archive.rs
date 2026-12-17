//! [`Kind::Archive`](crate::Kind::Archive): what is inside an archive without
//! extracting it (35 §3.2). The format is recognised by magic through the
//! `archives` crate (zip and its packages, tar and its compressed wrappers, 7z,
//! rar, cab, deb, rpm, iso, …). The listing is computed once at show time from
//! headers only and kept as a `<blob>.listing.json` sidecar beside the blob,
//! never in the record.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archives::{Codec, Detected, Limits};
use serde::{Deserialize, Serialize};

/// Listing cap; past it `truncated` is set and the rest is counted only.
pub const MAX_ENTRIES: usize = 5_000;

/// How long one listing may take before it is abandoned.
const LIST_BUDGET: Duration = Duration::from_secs(20);

/// Last extensions naming one compressed stream: an archive by name only as
/// `x.tar.<ext>`, otherwise the bytes decide.
const STREAM_EXTS: &[&str] = &["gz", "gzip", "bz2", "xz", "zst", "z", "lzma"];

/// Extensions shared with non-archives (`.a`/`.lib` objects, `.car` asset
/// catalogs, `.pkg` installers of any kind): only the magic decides.
const AMBIGUOUS_EXTS: &[&str] = &["a", "lib", "car", "pkg"];

/// `name` announces a listable archive by itself (`x.zip`, `x.jar`,
/// `x.tar.gz`, `x.crate`, …): the routing used when no bytes are at hand.
/// A bare `.gz`/`.xz`/… stream and the ambiguous extensions need [`detect`].
pub fn named(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(e) = crate::kind::ext(&lower) else {
        return false;
    };
    if STREAM_EXTS.contains(&e.as_str()) {
        return lower[..lower.len() - e.len() - 1].ends_with(".tar");
    }
    !AMBIGUOUS_EXTS.contains(&e.as_str()) && archives::EXTENSIONS.contains(&e.as_str())
}

/// The listable container `bytes` (the whole file or at least its head) hold;
/// `name` only breaks ties (tar wrappers, LZMA-alone). A compressed stream
/// counts only when it unpacks to a tar.
pub fn detect(bytes: &[u8], name: &str) -> Option<archives::Kind> {
    let head = &bytes[..bytes.len().min(archives::HEAD_BYTES)];
    match archives::detect(head, name)? {
        Detected::Container(k) => k.listable().then_some(k),
        Detected::Stream(c) => wraps_tar(head, c).then_some(archives::Kind::Tar(Some(c))),
    }
}

/// The first 512 bytes `codec` unpacks from `head` are a tar header.
fn wraps_tar(head: &[u8], codec: Codec) -> bool {
    let Ok(r) = archives::decoder(codec, Box::new(head)) else {
        return false;
    };
    let mut block = Vec::with_capacity(512);
    r.take(512).read_to_end(&mut block).is_ok() && archives::is_tar(&block)
}

/// A file whose name does not route it to [`crate::Kind::Archive`] but whose
/// bytes hold a listable archive, and whose name does not claim another format:
/// no extension, `.bin`-like octet streams, unknown extensions, and the stream
/// or ambiguous archive extensions [`named`] leaves to the magic. Documents
/// that are zips underneath (`.docx`, `.epub`, …) keep their own kind.
pub fn by_content(name: &str, bytes: &[u8]) -> bool {
    let archive_ext =
        crate::kind::ext(name).is_some_and(|e| archives::EXTENSIONS.contains(&e.as_str()));
    let vague = matches!(
        mime_guess::from_path(name).first_raw(),
        None | Some("application/octet-stream")
    );
    (archive_ext || vague) && detect(bytes, name).is_some()
}

/// One member, as its header describes it. `path` is display data: never a
/// link target or a filesystem path (28).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArchiveEntry {
    /// Member path as stored (`/`-separated).
    pub path: String,
    /// Uncompressed size.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Stored size inside the archive, when the format records it per member.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub compressed: Option<u64>,
    /// Unix seconds.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub mtime: Option<i64>,
    /// A directory entry.
    pub is_dir: bool,
    /// Unix permission bits (`0o7777` masked: no file-type bits) when the
    /// archive carries them.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub mode: Option<u32>,
}

/// The sidecar: up to [`MAX_ENTRIES`] entries and the totals over all of them.
#[derive(Clone, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArchiveListing {
    /// The first [`MAX_ENTRIES`] members, in archive order.
    pub entries: Vec<ArchiveEntry>,
    /// Members in the archive, listed or not.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub total_entries: u64,
    /// Sum of uncompressed sizes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub total_size: u64,
    /// `total_entries` exceeded [`MAX_ENTRIES`]: `entries` is a prefix.
    pub truncated: bool,
    /// Container format (`zip`, `tar.gz`, `7z`, …); absent in sidecars written before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub format: Option<String>,
    /// The package manifest member (`META-INF/MANIFEST.MF`, `AndroidManifest.xml`, …), when recognised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub manifest: Option<String>,
    /// Members whose bodies are encrypted.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub encrypted: u64,
}

/// `<blob>.listing.json` beside the blob; shares the blob's stem so the sweep keeps it.
pub fn sidecar(blob: &Path) -> PathBuf {
    let mut s = blob.as_os_str().to_owned();
    s.push(".listing.json");
    PathBuf::from(s)
}

/// List `bytes` as the archive they hold ([`detect`]). Headers only: member
/// bodies are skipped, nothing is written anywhere, and the walk gives up after
/// [`LIST_BUDGET`].
pub fn list(bytes: &[u8], name: &str) -> anyhow::Result<ArchiveListing> {
    let Some(kind) = detect(bytes, name) else {
        anyhow::bail!("{name}: not an archive");
    };
    let limits = Limits {
        deadline: Some(Instant::now() + LIST_BUDGET),
        ..Limits::default()
    };
    let l = archives::list(&mut Cursor::new(bytes), kind, MAX_ENTRIES, &limits)?;
    Ok(ArchiveListing {
        entries: l
            .entries
            .into_iter()
            .map(|e| ArchiveEntry {
                is_dir: e.is_dir(),
                path: e.path,
                size: e.size,
                compressed: e.compressed,
                mtime: e.mtime,
                mode: e.mode,
            })
            .collect(),
        total_entries: l.total_entries,
        total_size: l.total_size,
        truncated: l.truncated,
        format: Some(l.format.to_owned()),
        manifest: l.manifest,
        encrypted: l.encrypted,
    })
}

/// Read the sidecar of `blob`; `Err` when it is missing (a corrupt archive at
/// show time) or unreadable.
pub async fn read_listing(blob: &Path) -> Result<ArchiveListing, String> {
    let path = sidecar(blob);
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("{}: no listing: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;

    pub(crate) fn zip_fixture(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o644);
        for (name, body) in files {
            if name.ends_with('/') {
                w.add_directory(*name, opts).unwrap();
            } else {
                w.start_file(*name, opts).unwrap();
                w.write_all(body).unwrap();
            }
        }
        w.finish().unwrap().into_inner()
    }

    pub(crate) fn tar_gz_fixture(files: &[(&str, &[u8])]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for (name, body) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o600);
            h.set_mtime(1_700_000_000);
            h.set_cksum();
            b.append_data(&mut h, name, *body).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn names_by_suffix() {
        for n in [
            "a.tar.gz",
            "A.TGZ",
            "a.tar.bz2",
            "a.tar.xz",
            "a.tar.zst",
            "a.tar",
            "a.zip",
            "app.JAR",
            "w.whl",
            "x.7z",
            "serde-1.0.0.crate",
            "pkg.deb",
        ] {
            assert!(named(n), "{n}");
        }
        for n in [
            "a.gz",
            "a.xz",
            "a.Z",
            "tar.md",
            "libc.a",
            "x.lib",
            "Assets.car",
            "x.pkg",
            "x.bin",
            "noext",
        ] {
            assert!(!named(n), "{n}");
        }
        assert_eq!(
            sidecar(Path::new("/d/abc.zip")),
            PathBuf::from("/d/abc.zip.listing.json")
        );
    }

    #[test]
    fn bytes_decide_over_the_name() {
        let zip = zip_fixture(&[("a.txt", b"hello")]);
        assert_eq!(detect(&zip, "blob.bin"), Some(archives::Kind::Zip));
        assert!(by_content("blob.bin", &zip));
        assert!(by_content("noext", &zip));
        let l = list(&zip, "blob.bin").unwrap();
        assert_eq!(l.format.as_deref(), Some("zip"));
        assert_eq!(l.entries[0].path, "a.txt");
        // A zip under a document name stays that document.
        assert!(!by_content("report.docx", &zip));
        // A bare gzip stream is a card only when it unpacks to a tar.
        let tgz = tar_gz_fixture(&[("x", b"y")]);
        assert_eq!(
            detect(&tgz, "dump.gz"),
            Some(archives::Kind::Tar(Some(Codec::Gzip)))
        );
        assert!(by_content("dump.gz", &tgz));
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(b"just some text, not a tar").unwrap();
        let gz = gz.finish().unwrap();
        assert_eq!(detect(&gz, "notes.txt.gz"), None);
        assert!(!by_content("notes.txt.gz", &gz));
        assert!(!by_content("x.bin", b"plain bytes"));
    }

    #[test]
    fn jar_lists_with_its_manifest() {
        let bytes = zip_fixture(&[
            ("META-INF/", b""),
            ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
            ("com/x/Main.class", &[0xca, 0xfe, 0xba, 0xbe]),
        ]);
        let l = list(&bytes, "app.jar").unwrap();
        assert_eq!(l.format.as_deref(), Some("zip"));
        assert_eq!(l.total_entries, 3);
        assert_eq!(l.manifest.as_deref(), Some("META-INF/MANIFEST.MF"));
        assert_eq!(l.encrypted, 0);
        assert!(l.entries[0].is_dir);
    }

    #[test]
    fn crate_lists_as_tar_gz() {
        let bytes = tar_gz_fixture(&[
            ("demo-0.1.0/Cargo.toml", b"[package]\nname = \"demo\"\n"),
            ("demo-0.1.0/src/lib.rs", b"pub fn f() {}"),
        ]);
        let l = list(&bytes, "demo-0.1.0.crate").unwrap();
        assert_eq!(l.format.as_deref(), Some("tar.gz"));
        assert_eq!(l.total_entries, 2);
        assert_eq!(l.entries[1].path, "demo-0.1.0/src/lib.rs");
        assert_eq!(l.manifest.as_deref(), Some("demo-0.1.0/Cargo.toml"));
    }

    #[test]
    fn old_sidecars_still_read() {
        let l: ArchiveListing = serde_json::from_str(
            r#"{"entries":[],"total_entries":0,"total_size":0,"truncated":false}"#,
        )
        .unwrap();
        assert_eq!((l.format, l.manifest, l.encrypted), (None, None, 0));
    }

    #[test]
    fn zip_lists_without_inflating() {
        let bytes = zip_fixture(&[
            ("dir/", b""),
            ("dir/a.txt", b"hello"),
            ("b.bin", &[0u8; 300]),
        ]);
        let l = list(&bytes, "x.zip").unwrap();
        assert_eq!(l.total_entries, 3);
        assert_eq!(l.total_size, 305);
        assert!(!l.truncated);
        assert_eq!(l.entries[0].path, "dir/");
        assert!(l.entries[0].is_dir);
        assert_eq!(l.entries[1].path, "dir/a.txt");
        assert_eq!(l.entries[1].size, 5);
        assert_eq!(l.entries[1].compressed, Some(5));
        assert_eq!(l.entries[1].mode, Some(0o644));
        assert!(l.entries[1].mtime.is_some_and(|t| t > 0));
    }

    #[test]
    fn tar_gz_lists_headers_only() {
        let bytes = tar_gz_fixture(&[("src/main.rs", b"fn main() {}"), ("README", b"hi")]);
        let l = list(&bytes, "src.tar.gz").unwrap();
        assert_eq!(l.total_entries, 2);
        assert_eq!(l.total_size, 14);
        assert_eq!(l.entries[0].path, "src/main.rs");
        assert_eq!(l.entries[0].size, 12);
        assert_eq!(l.entries[0].compressed, None);
        assert_eq!(l.entries[0].mtime, Some(1_700_000_000));
        assert_eq!(l.entries[0].mode, Some(0o600));
        assert!(!l.entries[1].is_dir);
    }

    #[test]
    fn listing_caps_at_max_entries() {
        let names: Vec<String> = (0..MAX_ENTRIES + 7).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        let l = list(&zip_fixture(&files), "many.zip").unwrap();
        assert_eq!(l.entries.len(), MAX_ENTRIES);
        assert_eq!(l.total_entries, (MAX_ENTRIES + 7) as u64);
        assert_eq!(l.total_size, (MAX_ENTRIES + 7) as u64);
        assert!(l.truncated);
    }

    #[test]
    fn corrupt_is_an_error() {
        assert!(list(b"not a zip", "x.zip").is_err());
        assert!(list(b"not gzip", "x.tar.gz").is_err());
        assert!(list(b"x", "x.txt").is_err());
    }
}
