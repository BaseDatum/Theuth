//! Read-only archive and compression readers shared by the `show` archive card (`artifact::archive`),
//! `read_file` (listing / transparent decompression), the `archive` file format (`formats-archive`) and the
//! approved `archive_extract` tool.
//!
//! Everything is pure Rust and bounded: formats are recognised by magic (the file name only breaks ties and
//! picks the tar wrapper), listings read headers, member bodies are streamed into caller-owned capped
//! writers, every decoder runs behind a [`Limits`] guard (deadline, absolute and ratio caps), and member
//! paths are display data that only [`safe_rel_path`] may turn into a filesystem path (zip-slip). Nested
//! archives are reported, never recursed into; encrypted members are reported, never guessed at.

use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use serde::Serialize;

mod ar;
mod asar;
mod cpio;
mod extract;
mod iso;
mod rpm;
mod stream;
mod tarr;
mod unarc;
mod xar;
mod zipr;

pub use extract::{ExtractOptions, ExtractReport, Skipped, extract};
pub use stream::{Decoded, decoder, decompress};

/// Bytes of a file head [`detect`] wants: the ISO 9660 volume descriptor sits at 32 KiB.
pub const HEAD_BYTES: usize = 0x8800;

/// Listing cap; past it `truncated` is set and the rest is counted only.
pub const MAX_ENTRIES: usize = 5_000;

/// A single-stream compression codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    /// gzip (`.gz`, `.gzip`).
    Gzip,
    /// bzip2 (`.bz2`).
    Bzip2,
    /// XZ (`.xz`).
    Xz,
    /// Zstandard (`.zst`).
    Zstd,
    /// LZMA-alone (`.lzma`).
    Lzma,
    /// Unix compress, LZW (`.Z`).
    Compress,
}

impl Codec {
    /// Short name (`"gzip"`, …).
    pub fn name(self) -> &'static str {
        match self {
            Codec::Gzip => "gzip",
            Codec::Bzip2 => "bzip2",
            Codec::Xz => "xz",
            Codec::Zstd => "zstd",
            Codec::Lzma => "lzma",
            Codec::Compress => "compress",
        }
    }

    /// The codec a magic number announces. LZMA-alone has no magic: only the name selects it.
    pub fn sniff(head: &[u8]) -> Option<Codec> {
        if head.starts_with(&[0x1f, 0x8b]) {
            Some(Codec::Gzip)
        } else if head.starts_with(b"BZh") && head.get(3).is_some_and(|b| (b'1'..=b'9').contains(b))
        {
            Some(Codec::Bzip2)
        } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
            Some(Codec::Xz)
        } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Some(Codec::Zstd)
        } else if head.starts_with(&[0x1f, 0x9d]) {
            Some(Codec::Compress)
        } else {
            None
        }
    }

    /// The codec a last extension names (`gz`, `tgz`, …), lowercase without the dot.
    pub fn from_ext(ext: &str) -> Option<Codec> {
        Some(match ext {
            "gz" | "gzip" | "tgz" | "crate" => Codec::Gzip,
            "bz2" | "tbz" | "tbz2" => Codec::Bzip2,
            "xz" | "txz" => Codec::Xz,
            "zst" | "tzst" => Codec::Zstd,
            "lzma" | "tlz" => Codec::Lzma,
            "z" | "taz" => Codec::Compress,
            _ => return None,
        })
    }
}

/// A container format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Zip and its packages (jar war ear whl apk ipa nupkg vsix xpi cbz aar egg kmz …).
    Zip,
    /// Chrome extension: a CRX2/CRX3 header, then a zip.
    Crx,
    /// tar, bare or inside a single-stream codec (`.tar.gz`, `.crate`, `.txz`, …).
    Tar(Option<Codec>),
    /// 7-Zip.
    SevenZ,
    /// RAR 1.5–7 (also `.cbr`).
    Rar,
    /// LHA / LZH.
    Lzh,
    /// ARJ.
    Arj,
    /// Microsoft cabinet.
    Cab,
    /// Unix `ar` (`.a`, `.lib`, `.ar`).
    Ar,
    /// Debian package: `ar` of `debian-binary`, `control.tar.*`, `data.tar.*`.
    Deb,
    /// RPM package: header metadata and a compressed cpio payload.
    Rpm,
    /// cpio (newc, crc, odc).
    Cpio,
    /// XAR (`.xar`, flat macOS `.pkg`).
    Xar,
    /// ISO 9660 image (Joliet names when present).
    Iso,
    /// Electron asar.
    Asar,
    /// Apple BOM store (`Assets.car`, `.bom`): recognised, not listed.
    BomStore,
}

impl Kind {
    /// Short name (`"zip"`, `"tar.gz"`, `"7z"`, …).
    pub fn name(self) -> &'static str {
        match self {
            Kind::Zip => "zip",
            Kind::Crx => "crx",
            Kind::Tar(None) => "tar",
            Kind::Tar(Some(Codec::Gzip)) => "tar.gz",
            Kind::Tar(Some(Codec::Bzip2)) => "tar.bz2",
            Kind::Tar(Some(Codec::Xz)) => "tar.xz",
            Kind::Tar(Some(Codec::Zstd)) => "tar.zst",
            Kind::Tar(Some(Codec::Lzma)) => "tar.lzma",
            Kind::Tar(Some(Codec::Compress)) => "tar.Z",
            Kind::SevenZ => "7z",
            Kind::Rar => "rar",
            Kind::Lzh => "lzh",
            Kind::Arj => "arj",
            Kind::Cab => "cab",
            Kind::Ar => "ar",
            Kind::Deb => "deb",
            Kind::Rpm => "rpm",
            Kind::Cpio => "cpio",
            Kind::Xar => "xar",
            Kind::Iso => "iso9660",
            Kind::Asar => "asar",
            Kind::BomStore => "bomstore",
        }
    }

    /// Members can be listed (everything but [`Kind::BomStore`]).
    pub fn listable(self) -> bool {
        self != Kind::BomStore
    }
}

/// What a file is, as far as this crate is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detected {
    /// A container of members.
    Container(Kind),
    /// One compressed stream (decompress, then re-sniff the inner bytes).
    Stream(Codec),
}

/// Every extension this crate answers to, lowercase without the dot (the `+30` hint in format detection).
pub const EXTENSIONS: &[&str] = &[
    "zip", "jar", "war", "ear", "whl", "apk", "ipa", "nupkg", "vsix", "xpi", "cbz", "crx", "aar",
    "egg", "kmz", "tar", "tgz", "tbz", "tbz2", "txz", "tzst", "tlz", "taz", "crate", "7z", "rar",
    "cbr", "lzh", "lha", "arj", "cab", "ar", "a", "lib", "deb", "udeb", "rpm", "cpio", "xar",
    "pkg", "iso", "asar", "car", "gz", "gzip", "bz2", "xz", "zst", "z", "lzma",
];

/// Lowercase last extension of `name` (no dot), or `""`.
fn ext(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// The name says the stream wraps a tar (`x.tar.gz`, `x.tgz`, `x.crate`, …).
fn names_tar(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let e = ext(&lower);
    matches!(
        e.as_str(),
        "tgz" | "tbz" | "tbz2" | "txz" | "tzst" | "tlz" | "taz" | "crate"
    ) || lower.trim_end_matches(&format!(".{e}")).ends_with(".tar")
}

/// A tar header at the start of `block` (POSIX `ustar` magic, or a v7 header whose checksum adds up).
pub fn is_tar(block: &[u8]) -> bool {
    if block.len() < 512 {
        return false;
    }
    if &block[257..262] == b"ustar" {
        return true;
    }
    let field = std::str::from_utf8(&block[148..156]).unwrap_or("");
    let Ok(stored) = u32::from_str_radix(field.trim_matches(|c: char| c == '\0' || c == ' '), 8)
    else {
        return false;
    };
    let sum: u32 = block[..512]
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                u32::from(b' ')
            } else {
                u32::from(b)
            }
        })
        .sum();
    block[0] != 0 && sum == stored
}

/// Recognise `head` (the first [`HEAD_BYTES`] of the file, fewer is fine) by magic; `name` only picks the
/// tar wrapper of a compressed stream, the LZMA-alone codec (no magic) and a bare v7 tar.
pub fn detect(head: &[u8], name: &str) -> Option<Detected> {
    use Detected::{Container, Stream};
    let at = |off: usize, magic: &[u8]| head.get(off..off + magic.len()) == Some(magic);
    if at(0, b"PK\x03\x04") || at(0, b"PK\x05\x06") || at(0, b"PK\x07\x08") {
        return Some(Container(Kind::Zip));
    }
    if at(0, b"Cr24") {
        return Some(Container(Kind::Crx));
    }
    if at(0, b"7z\xbc\xaf\x27\x1c") {
        return Some(Container(Kind::SevenZ));
    }
    if at(0, b"Rar!\x1a\x07") {
        return Some(Container(Kind::Rar));
    }
    if at(0, b"MSCF\0\0\0\0") {
        return Some(Container(Kind::Cab));
    }
    if at(0, b"!<arch>\n") {
        return Some(Container(if at(8, b"debian-binary") {
            Kind::Deb
        } else {
            Kind::Ar
        }));
    }
    if at(0, &[0xed, 0xab, 0xee, 0xdb]) {
        return Some(Container(Kind::Rpm));
    }
    if at(0, b"070701")
        || at(0, b"070702")
        || at(0, b"070707")
        || at(0, &[0xc7, 0x71])
        || at(0, &[0x71, 0xc7])
    {
        return Some(Container(Kind::Cpio));
    }
    if at(0, b"xar!") {
        return Some(Container(Kind::Xar));
    }
    if at(0, b"BOMStore") {
        return Some(Container(Kind::BomStore));
    }
    if at(0x8001, b"CD001") {
        return Some(Container(Kind::Iso));
    }
    if asar::sniff(head) {
        return Some(Container(Kind::Asar));
    }
    if head.len() >= 7 && head[2] == b'-' && head[6] == b'-' && (at(3, b"lh") || at(3, b"lz")) {
        return Some(Container(Kind::Lzh));
    }
    if at(0, &[0x60, 0xea]) {
        return Some(Container(Kind::Arj));
    }
    if is_tar(head) {
        return Some(Container(Kind::Tar(None)));
    }
    let codec = Codec::sniff(head).or_else(|| {
        let e = ext(name);
        (Codec::from_ext(&e) == Some(Codec::Lzma) && head.first().is_some_and(|&p| p < 225))
            .then_some(Codec::Lzma)
    })?;
    if names_tar(name) {
        return Some(Container(Kind::Tar(Some(codec))));
    }
    Some(Stream(codec))
}

/// [`detect`] on a file, and a compressed stream that unpacks to a tar header is a tar whatever its name.
pub fn detect_path(path: &Path) -> io::Result<Option<Detected>> {
    let mut head = Vec::with_capacity(HEAD_BYTES);
    std::fs::File::open(path)?
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut head)?;
    let name = path.to_string_lossy();
    Ok(detect(&head, &name).map(|d| match d {
        Detected::Stream(codec) if stream_is_tar(path, codec) => {
            Detected::Container(Kind::Tar(Some(codec)))
        }
        d => d,
    }))
}

fn stream_is_tar(path: &Path, codec: Codec) -> bool {
    let Ok(f) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(mut d) = decoder(codec, Box::new(io::BufReader::new(f))) else {
        return false;
    };
    let mut block = vec![0u8; 512];
    let mut n = 0;
    while n < 512 {
        match d.read(&mut block[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    is_tar(&block[..n])
}

/// A `Read + Seek` source.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// What a member is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// Regular file.
    File,
    /// Directory.
    Dir,
    /// Symbolic link (never followed, never extracted).
    Symlink,
    /// Hard link to another member (never extracted).
    Hardlink,
    /// Device, FIFO, socket, or unknown.
    Other,
}

/// One member, as its header describes it. `path` is display data, never a filesystem path.
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    /// Member path as stored, `/`-separated.
    pub path: String,
    /// Uncompressed size.
    pub size: u64,
    /// Stored size, when the format records it per member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compressed: Option<u64>,
    /// Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// What it is.
    pub kind: EntryKind,
    /// Unix permission bits (`0o7777`), when recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// The body is encrypted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub encrypted: bool,
    /// Link target (display only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

impl Entry {
    /// A regular-file entry with only `path` and `size` known.
    pub fn file(path: impl Into<String>, size: u64) -> Self {
        Entry {
            path: path.into(),
            size,
            compressed: None,
            mtime: None,
            kind: EntryKind::File,
            mode: None,
            encrypted: false,
            link: None,
        }
    }

    /// A directory entry.
    pub fn dir(path: impl Into<String>) -> Self {
        Entry {
            kind: EntryKind::Dir,
            ..Entry::file(path, 0)
        }
    }

    /// A directory.
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }
}

/// What a [`Visitor`] wants after seeing an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Next entry.
    Skip,
    /// Hand me the body ([`Visitor::body`]), then go on.
    Read,
    /// Stop walking.
    Stop,
}

/// Copies one member body into the writer it is given; returns bytes written.
pub type CopyBody<'a> = dyn FnMut(&mut dyn Write) -> io::Result<u64> + 'a;

/// Receives entries in archive order from [`walk`].
pub trait Visitor {
    /// An entry; return [`Step::Read`] to get its body.
    fn entry(&mut self, e: &Entry) -> anyhow::Result<Step>;
    /// The body of the entry `e` the visitor asked for: call `copy` with a (capped) writer at most once.
    fn body(&mut self, e: &Entry, copy: &mut CopyBody<'_>) -> anyhow::Result<Step>;
}

/// Decoder and walk bounds.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Give up past this instant.
    pub deadline: Option<Instant>,
    /// Most bytes any decoder may produce in one walk (bomb guard for streamed formats).
    pub max_unpacked: u64,
    /// Most decoded bytes per input byte before a stream counts as a bomb (applies past 1 MiB of output).
    pub max_ratio: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            deadline: None,
            max_unpacked: 16 << 30,
            max_ratio: 1_000,
        }
    }
}

impl Limits {
    /// `Err` past the deadline.
    pub fn check(&self) -> io::Result<()> {
        match self.deadline {
            Some(d) if Instant::now() >= d => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "archive: deadline passed",
            )),
            _ => Ok(()),
        }
    }
}

/// Walk every entry of `src` as `kind`, handing bodies to `v` on request. `src` is read from its start.
pub fn walk(
    src: &mut dyn ReadSeek,
    kind: Kind,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    src.seek(io::SeekFrom::Start(0))?;
    match kind {
        Kind::Zip => zipr::walk(src, 0, limits, v),
        Kind::Crx => {
            let off = zipr::crx_offset(src)?;
            zipr::walk(src, off, limits, v)
        }
        Kind::Tar(codec) => {
            let total = src.seek(io::SeekFrom::End(0))?;
            src.seek(io::SeekFrom::Start(0))?;
            let raw: Box<dyn Read + '_> = Box::new(io::BufReader::new(src));
            let r: Box<dyn Read + '_> = match codec {
                Some(c) => Box::new(stream::Guard::new(decoder(c, raw)?, limits.clone(), total)),
                None => raw,
            };
            tarr::walk(r, "", limits, v).map(|_| ())
        }
        Kind::SevenZ | Kind::Rar | Kind::Lzh | Kind::Arj | Kind::Cab => {
            unarc::walk(src, kind, limits, v)
        }
        Kind::Ar => ar::walk(src, limits, v),
        Kind::Deb => ar::walk_deb(src, limits, v),
        Kind::Rpm => rpm::walk(src, limits, v),
        Kind::Cpio => cpio::walk(Box::new(io::BufReader::new(src)), "", limits, v).map(|_| ()),
        Kind::Xar => xar::walk(src, limits, v),
        Kind::Iso => iso::walk(src, limits, v),
        Kind::Asar => asar::walk(src, limits, v),
        Kind::BomStore => {
            anyhow::bail!("Apple BOM store (Assets.car / .bom): members cannot be listed")
        }
    }
}

/// Members up to [`MAX_ENTRIES`] and totals over all of them.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Listing {
    /// Container name ([`Kind::name`]).
    pub format: &'static str,
    /// The first [`MAX_ENTRIES`] members, in archive order.
    pub entries: Vec<Entry>,
    /// Members in the archive, listed or not.
    pub total_entries: u64,
    /// Files among them.
    pub files: u64,
    /// Directories among them.
    pub dirs: u64,
    /// Sum of uncompressed sizes.
    pub total_size: u64,
    /// Sum of stored sizes, when every member records one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_compressed: Option<u64>,
    /// Encrypted members.
    pub encrypted: u64,
    /// Members that are archives themselves (listed, never opened).
    pub nested_archives: u64,
    /// `total_entries` exceeded the cap: `entries` is a prefix.
    pub truncated: bool,
    /// The package manifest member, when one is recognised (`META-INF/MANIFEST.MF`, `Info.plist`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    /// Package metadata read from headers (RPM name/version, deb control fields, …).
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub meta: serde_json::Map<String, serde_json::Value>,
}

struct Lister {
    out: Listing,
    cap: usize,
    compressed_known: bool,
}

impl Visitor for Lister {
    fn entry(&mut self, e: &Entry) -> anyhow::Result<Step> {
        let o = &mut self.out;
        o.total_entries += 1;
        o.total_size = o.total_size.saturating_add(e.size);
        match e.compressed {
            Some(c) => *o.total_compressed.get_or_insert(0) += c,
            None => self.compressed_known = false,
        }
        match e.kind {
            EntryKind::Dir => o.dirs += 1,
            EntryKind::File => o.files += 1,
            _ => {}
        }
        if e.encrypted {
            o.encrypted += 1;
        }
        if e.kind == EntryKind::File && is_archive_name(&e.path) {
            o.nested_archives += 1;
        }
        if o.manifest.is_none() && e.kind == EntryKind::File {
            o.manifest = manifest_hint(&e.path).map(|_| e.path.clone());
        }
        if o.entries.len() < self.cap {
            o.entries.push(e.clone());
        } else {
            o.truncated = true;
        }
        Ok(Step::Skip)
    }

    fn body(&mut self, _e: &Entry, _copy: &mut CopyBody<'_>) -> anyhow::Result<Step> {
        Ok(Step::Skip)
    }
}

/// List `src` as `kind`: headers only, at most `cap` entries kept (the rest counted).
pub fn list(
    src: &mut dyn ReadSeek,
    kind: Kind,
    cap: usize,
    limits: &Limits,
) -> anyhow::Result<Listing> {
    let mut l = Lister {
        out: Listing {
            format: kind.name(),
            ..Listing::default()
        },
        cap,
        compressed_known: true,
    };
    walk(src, kind, limits, &mut l)?;
    if !l.compressed_known {
        l.out.total_compressed = None;
    }
    l.out.meta = match kind {
        Kind::Rpm => rpm::meta(src)?,
        Kind::Deb => ar::deb_meta(src, limits).unwrap_or_default(),
        Kind::Xar => xar::meta(src).unwrap_or_default(),
        Kind::Iso => iso::meta(src).unwrap_or_default(),
        _ => serde_json::Map::new(),
    };
    Ok(l.out)
}

/// The package manifest a member path is, by name: `(path, what)`.
pub fn manifest_hint(path: &str) -> Option<&'static str> {
    let p = path.trim_start_matches("./");
    let base = p.rsplit('/').next().unwrap_or(p);
    Some(match () {
        _ if p.eq_ignore_ascii_case("META-INF/MANIFEST.MF") => "jar manifest",
        _ if base == "AndroidManifest.xml" => "android manifest",
        _ if p.starts_with("Payload/") && base == "Info.plist" && p.matches('/').count() == 2 => {
            "ios app info"
        }
        _ if p.ends_with(".dist-info/METADATA") => "python wheel metadata",
        _ if p == "EGG-INFO/PKG-INFO" => "python egg metadata",
        _ if base.ends_with(".nuspec") && !p.contains('/') => "nuget spec",
        _ if p == "extension.vsixmanifest" => "vsix manifest",
        _ if p == "manifest.json" => "extension manifest",
        _ if p == "doc.kml" => "kml document",
        _ if p == "Cargo.toml" || (p.matches('/').count() == 1 && base == "Cargo.toml") => {
            "cargo manifest"
        }
        _ if p == "package.json" || p == "package/package.json" => "npm manifest",
        _ if p == "control/control" => "debian control",
        _ if p == "PackageInfo" || p.ends_with("/PackageInfo") => "macos package info",
        _ if p == "Distribution" => "macos distribution",
        _ => return None,
    })
}

/// A member name that looks like an archive itself (reported, never opened).
pub fn is_archive_name(path: &str) -> bool {
    let e = ext(path);
    !e.is_empty()
        && EXTENSIONS.contains(&e.as_str())
        && !matches!(e.as_str(), "a" | "lib" | "car" | "pkg")
}

/// One member's bytes.
#[derive(Clone, Debug, Serialize)]
pub struct Member {
    /// Member path as stored.
    pub path: String,
    /// Its full size per the header.
    pub size: u64,
    /// The first `cap` bytes of the body.
    #[serde(skip)]
    pub bytes: Vec<u8>,
    /// The body was longer than `cap`.
    pub truncated: bool,
}

/// A writer keeping the first `cap` bytes and counting the rest.
pub struct CappedBuf {
    /// Kept bytes.
    pub buf: Vec<u8>,
    /// Bytes offered.
    pub seen: u64,
    cap: usize,
}

impl CappedBuf {
    /// Keep at most `cap` bytes.
    pub fn new(cap: usize) -> Self {
        CappedBuf {
            buf: Vec::new(),
            seen: 0,
            cap,
        }
    }
}

impl Write for CappedBuf {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.seen += data.len() as u64;
        let room = self.cap.saturating_sub(self.buf.len());
        if room == 0 {
            // Stop the copy: the caller treats `seen > cap` as truncation, not failure.
            return Err(io::Error::other(CapReached));
        }
        self.buf.extend_from_slice(&data[..data.len().min(room)]);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Error payload [`CappedBuf`] stops a copy with.
#[derive(Debug)]
pub struct CapReached;

impl std::fmt::Display for CapReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cap reached")
    }
}

impl std::error::Error for CapReached {}

/// This error (or one wrapping it) is a [`CappedBuf`] stopping a copy on purpose.
pub fn is_cap_reached(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if err.is::<CapReached>() || err.to_string().contains("cap reached") {
            return true;
        }
        cur = err.source();
    }
    false
}

struct Finder<'a> {
    want: &'a str,
    cap: usize,
    found: Option<Result<Member, String>>,
}

fn norm(p: &str) -> &str {
    p.trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
}

impl Visitor for Finder<'_> {
    fn entry(&mut self, e: &Entry) -> anyhow::Result<Step> {
        if norm(&e.path) != norm(self.want) {
            return Ok(Step::Skip);
        }
        let refuse = |why: String| Ok(Some(Err(why)));
        let r: anyhow::Result<Option<Result<Member, String>>> = match e.kind {
            _ if e.encrypted => refuse(format!(
                "{}: encrypted member; no password was given",
                e.path
            )),
            EntryKind::Dir => refuse(format!("{}: is a directory", e.path)),
            EntryKind::Symlink | EntryKind::Hardlink => refuse(format!(
                "{}: is a link to {:?} (links are not followed)",
                e.path,
                e.link.as_deref().unwrap_or("?")
            )),
            EntryKind::Other => refuse(format!("{}: not a regular file", e.path)),
            EntryKind::File => Ok(None),
        };
        if let Some(done) = r? {
            self.found = Some(done);
            return Ok(Step::Stop);
        }
        Ok(Step::Read)
    }

    fn body(&mut self, e: &Entry, copy: &mut CopyBody<'_>) -> anyhow::Result<Step> {
        let mut w = CappedBuf::new(self.cap);
        match copy(&mut w) {
            Ok(_) => {}
            Err(err) if is_cap_reached(&err) => {}
            Err(err) => return Err(err.into()),
        }
        let truncated = w.seen > self.cap as u64 || w.buf.len() as u64 > self.cap as u64;
        self.found = Some(Ok(Member {
            path: e.path.clone(),
            size: e.size.max(w.seen),
            bytes: w.buf,
            truncated,
        }));
        Ok(Step::Stop)
    }
}

/// Read the member `path` (leading `./` and `/` ignored) of `src`, keeping at most `cap` bytes.
pub fn read_member(
    src: &mut dyn ReadSeek,
    kind: Kind,
    path: &str,
    cap: usize,
    limits: &Limits,
) -> anyhow::Result<Member> {
    let mut f = Finder {
        want: path,
        cap,
        found: None,
    };
    walk(src, kind, limits, &mut f)?;
    match f.found {
        Some(Ok(m)) => Ok(m),
        Some(Err(why)) => anyhow::bail!(why),
        None => anyhow::bail!("{path}: no such member"),
    }
}

/// A member path as a relative filesystem path, or `None` when it would leave the extraction root:
/// absolute paths, drive or UNC prefixes, `..`, NUL, empty names. `.` components and backslashes as
/// separators are normalised away.
pub fn safe_rel_path(member: &str) -> Option<PathBuf> {
    if member.contains('\0') {
        return None;
    }
    let unified = member.replace('\\', "/");
    if unified.starts_with('/') || unified.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in unified.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            p => {
                let c = Path::new(p).components().next();
                if !matches!(c, Some(Component::Normal(_)))
                    || Path::new(p).components().count() != 1
                {
                    return None;
                }
                out.push(p);
            }
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

#[cfg(test)]
mod tests;
