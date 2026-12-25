//! Engineering file formats: one `Format` per file type (IFC, LAS, drawio, parquet, …), a `Registry` that detects
//! which one a file is, and shared helpers (SVG → PNG, charts, glTF export, a CPU mesh/point rasteriser, CSV) the
//! family crates (`formats-<family>`) build on. Each family crate exports `pub fn register(reg: &mut Registry)`.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod chart;
pub mod mesh;
mod raster;
pub mod render;
pub mod table;

/// An operation a format may implement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// Structure, counts, metadata.
    Inspect,
    /// Elements/rows matching args.
    Query,
    /// Images of the file.
    Render,
    /// Another file format.
    Convert,
    /// Two versions compared.
    Diff,
    /// An edited copy.
    Edit,
}

impl Op {
    /// Every op, in display order.
    pub const ALL: [Op; 6] = [
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ];

    /// The snake_case name (`"inspect"`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Inspect => "inspect",
            Op::Query => "query",
            Op::Render => "render",
            Op::Convert => "convert",
            Op::Diff => "diff",
            Op::Edit => "edit",
        }
    }
}

/// Static description of a format.
pub struct FormatInfo {
    /// "ifc", "las", "drawio", "vsdx", "parquet", ...
    pub id: &'static str,
    /// "IFC (Industry Foundation Classes)"
    pub name: &'static str,
    /// "bim" | "piping" | "mech" | "pointcloud" | "gis" | "diagram" | "data" | "firmware"
    pub family: &'static str,
    /// lowercase, no dot
    pub extensions: &'static [&'static str],
    /// one line shown to agents
    pub used_for: &'static str,
    /// ops actually implemented
    pub ops: &'static [Op],
    /// e.g. ["svg","png","csv","glb","geojson"]
    pub convert_to: &'static [&'static str],
}

/// Per-call context handed to every op.
pub struct Ctx {
    /// Write every output file here (exists already).
    pub out_dir: PathBuf,
    /// Check it in long loops.
    pub deadline: Instant,
    /// Cap rows in JSON summaries (default 500); set `OpResult.truncated`.
    pub max_rows: usize,
    /// Cap text bytes in JSON summaries (default 65536).
    pub max_text: usize,
}

impl Ctx {
    /// Default `max_rows`.
    pub const DEFAULT_MAX_ROWS: usize = 500;
    /// Default `max_text`.
    pub const DEFAULT_MAX_TEXT: usize = 65536;

    /// A context writing to `out_dir` (created if missing) with `timeout` from now and the default caps.
    pub fn new(out_dir: impl Into<PathBuf>, timeout: Duration) -> Result<Self, FmtError> {
        let out_dir = out_dir.into();
        std::fs::create_dir_all(&out_dir)?;
        Ok(Self {
            out_dir,
            deadline: Instant::now() + timeout,
            max_rows: Self::DEFAULT_MAX_ROWS,
            max_text: Self::DEFAULT_MAX_TEXT,
        })
    }

    /// Unique path in `out_dir`: `<stem>.<ext>`, else `<stem>-2.<ext>`, `<stem>-3.<ext>`, … The stem is sanitised to
    /// `[A-Za-z0-9._-]`; an empty `ext` gives a path without an extension.
    pub fn out_path(&self, stem: &str, ext: &str) -> PathBuf {
        let mut clean: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        clean = clean.trim_matches('.').to_string();
        if clean.is_empty() {
            clean = "out".into();
        }
        clean.truncate(96);
        let ext = ext.trim_start_matches('.');
        let name = |n: u32| {
            let s = if n == 1 {
                clean.clone()
            } else {
                format!("{clean}-{n}")
            };
            if ext.is_empty() {
                s
            } else {
                format!("{s}.{ext}")
            }
        };
        let mut n = 1;
        loop {
            let p = self.out_dir.join(name(n));
            if !p.exists() {
                return p;
            }
            n += 1;
        }
    }

    /// `Err(Timeout)` when past the deadline.
    pub fn check_deadline(&self) -> Result<(), FmtError> {
        if Instant::now() >= self.deadline {
            Err(FmtError::Timeout)
        } else {
            Ok(())
        }
    }

    /// Cap `s` to `max_text` bytes on a char boundary; returns whether it was cut.
    pub fn cap_text(&self, s: &mut String) -> bool {
        if s.len() <= self.max_text {
            return false;
        }
        let mut end = self.max_text;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
/// What an output file is.
pub enum OutputKind {
    /// Raster image (PNG, JPEG, …).
    Image,
    /// SVG.
    Svg,
    /// PDF.
    Pdf,
    /// 3D model (GLB, STL, …).
    Model3d,
    /// CSV/TSV.
    Table,
    /// Structured data (JSON, GeoJSON, parquet, …).
    Data,
    /// Plain or marked-up text.
    Text,
}

#[derive(Debug, Clone, serde::Serialize)]
/// A file an op wrote.
pub struct Output {
    /// Where it was written.
    pub path: PathBuf,
    /// What it is.
    pub kind: OutputKind,
    /// Its MIME type.
    pub mime: String,
    /// "before" / "after" for diff visuals (the agent shows them as a compare pair), "page-1", "top", ...
    pub role: Option<String>,
}

impl Output {
    /// An output with the kind and mime guessed from the extension.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let (kind, mime) = kind_mime(&ext);
        Self {
            path,
            kind,
            mime: mime.into(),
            role: None,
        }
    }

    /// Set the role.
    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.role = Some(role.into());
        self
    }
}

/// Output kind and MIME type for a lowercase extension.
pub fn kind_mime(ext: &str) -> (OutputKind, &'static str) {
    match ext {
        "png" => (OutputKind::Image, "image/png"),
        "jpg" | "jpeg" => (OutputKind::Image, "image/jpeg"),
        "webp" => (OutputKind::Image, "image/webp"),
        "gif" => (OutputKind::Image, "image/gif"),
        "svg" => (OutputKind::Svg, "image/svg+xml"),
        "pdf" => (OutputKind::Pdf, "application/pdf"),
        "glb" => (OutputKind::Model3d, "model/gltf-binary"),
        "gltf" => (OutputKind::Model3d, "model/gltf+json"),
        "stl" => (OutputKind::Model3d, "model/stl"),
        "obj" => (OutputKind::Model3d, "model/obj"),
        "3mf" => (OutputKind::Model3d, "model/3mf"),
        "csv" => (OutputKind::Table, "text/csv"),
        "tsv" => (OutputKind::Table, "text/tab-separated-values"),
        "json" => (OutputKind::Data, "application/json"),
        "geojson" => (OutputKind::Data, "application/geo+json"),
        "parquet" => (OutputKind::Data, "application/vnd.apache.parquet"),
        "xml" | "drawio" => (OutputKind::Data, "application/xml"),
        "txt" | "log" => (OutputKind::Text, "text/plain"),
        "md" => (OutputKind::Text, "text/markdown"),
        "html" | "htm" => (OutputKind::Text, "text/html"),
        _ => (OutputKind::Data, "application/octet-stream"),
    }
}

#[derive(Debug, Default, serde::Serialize)]
/// What an op returns.
pub struct OpResult {
    /// JSON summary shown to the agent (capped by `Ctx::max_rows` / `max_text`).
    pub summary: Value,
    /// Files written (into `Ctx::out_dir`, or the edit target).
    pub outputs: Vec<Output>,
    /// The summary was capped.
    pub truncated: bool,
}

/// One located run of searchable text from [`Format::text`] (the `grep` tool's document mode).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TextUnit {
    /// Where the text sits, in the format's own terms: `page 2`, `Sheet1!B3`, `slide 3`, `table users, row 12`,
    /// `00:01:02.500`, `message 4 "Subject"`. `None`: the whole file, lines numbered from 1.
    pub loc: Option<String>,
    /// The text; may span several lines.
    pub text: String,
    /// Number the lines inside the unit (`page 2, line 5`). False for one-value units (a cell, a row, a cue),
    /// whose every line reports the bare `loc`.
    pub numbered: bool,
}

impl TextUnit {
    /// A unit whose lines are numbered within `loc` (a page, a slide, a message).
    pub fn lines(loc: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            loc: Some(loc.into()),
            text: text.into(),
            numbered: true,
        }
    }

    /// A one-value unit reported at `loc` (a cell, a row, a cue).
    pub fn at(loc: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            loc: Some(loc.into()),
            text: text.into(),
            numbered: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
/// Errors an op returns.
pub enum FmtError {
    /// Op, target or feature not supported.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The file is malformed.
    #[error("parse error: {0}")]
    Parse(String),
    /// Bad op arguments.
    #[error("bad arguments: {0}")]
    Args(String),
    /// Over a size limit.
    #[error("too large: {0}")]
    TooLarge(String),
    /// Encrypted or password-protected.
    #[error("encrypted: {0}")]
    Encrypted(String),
    /// Past `Ctx::deadline`.
    #[error("timed out")]
    Timeout,
    /// I/O failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

/// One file format. Implementations must not panic on malformed input.
pub trait Format: Send + Sync + 'static {
    /// Static description.
    fn info(&self) -> &'static FormatInfo;
    /// 0 = not this format, 100 = certain. `head` is the first 8 KiB of the file.
    fn sniff(&self, path: &Path, head: &[u8]) -> u8;
    /// JSON Schema of the op-specific `args` object. Make these good: agents read them.
    fn args_schema(&self, _op: Op) -> Value {
        serde_json::json!({"type": "object"})
    }
    /// Structure, counts, metadata.
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError>;
    /// Elements/rows matching `args`.
    fn query(&self, _c: &Ctx, _p: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        Err(FmtError::Unsupported("query".into()))
    }
    /// Images of the file (into `ctx.out_dir`).
    fn render(&self, _c: &Ctx, _p: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        Err(FmtError::Unsupported("render".into()))
    }
    /// Convert to `to` (an entry of `convert_to`), into `ctx.out_dir`.
    fn convert(&self, _c: &Ctx, _p: &Path, _to: &str, _a: &Value) -> Result<OpResult, FmtError> {
        Err(FmtError::Unsupported("convert".into()))
    }
    /// Visual diffs return two Outputs with role "before" and "after"; the summary lists the changes.
    fn diff(&self, _c: &Ctx, _a: &Path, _b: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        Err(FmtError::Unsupported("diff".into()))
    }
    /// MUST NOT modify the input: write to args["out"] if given, else "<stem>.edited.<ext>" next to the input,
    /// unless args["in_place"] == true. Return the written path as an Output.
    fn edit(&self, _c: &Ctx, _p: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        Err(FmtError::Unsupported("edit".into()))
    }
    /// Whether [`Format::text`] is implemented (the `grep` tool only asks formats that say so).
    fn has_text(&self) -> bool {
        false
    }
    /// Searchable text with locations, in reading order. Stop adding units once their summed text passes
    /// `ctx.max_text` bytes, and check `ctx.deadline` in long loops. Never shells out.
    fn text(&self, _c: &Ctx, _p: &Path) -> Result<Vec<TextUnit>, FmtError> {
        Err(FmtError::Unsupported("text".into()))
    }
}

/// Where `edit` writes for `input`: `args.out` if given, the input itself when `args.in_place == true`, else
/// `<stem>.edited.<ext>` next to the input.
pub fn edit_target(input: &Path, args: &Value) -> PathBuf {
    if let Some(out) = args
        .get("out")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(out);
    }
    if args.get("in_place").and_then(Value::as_bool) == Some(true) {
        return input.to_path_buf();
    }
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
    let name = match input.extension().and_then(|e| e.to_str()) {
        Some(ext) => format!("{stem}.edited.{ext}"),
        None => format!("{stem}.edited"),
    };
    input.with_file_name(name)
}

/// The lowercase extension of `path` (no dot), or "".
pub fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Bytes of a file head handed to `Format::sniff`.
pub const SNIFF_BYTES: usize = 8192;

/// Read the first `SNIFF_BYTES` of `path`.
pub fn read_head(path: &Path) -> Result<Vec<u8>, FmtError> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    f.take(SNIFF_BYTES as u64).read_to_end(&mut head)?;
    Ok(head)
}

/// The registered formats.
#[derive(Default)]
pub struct Registry {
    formats: Vec<Box<dyn Format>>,
}

impl Registry {
    /// An empty registry.
    pub fn new() -> Self {
        Self {
            formats: Vec::new(),
        }
    }

    /// Register a format; a later format with the same id replaces the earlier one.
    pub fn add(&mut self, f: Box<dyn Format>) {
        let id = f.info().id;
        self.formats.retain(|g| g.info().id != id);
        self.formats.push(f);
    }

    /// The format with this id (case-insensitive).
    pub fn get(&self, id: &str) -> Option<&dyn Format> {
        let id = id.trim().to_ascii_lowercase();
        self.formats
            .iter()
            .find(|f| f.info().id == id)
            .map(|f| f.as_ref())
    }

    /// The format of `path`: every format sniffs the first 8 KiB; a format scoring 0 is out; an extension match adds
    /// 30. Highest score wins; ties go to the earlier registration. A directory (a Zarr store, a case folder) sniffs
    /// with an empty head, so formats recognise it from the path alone.
    pub fn detect(&self, path: &Path) -> Result<&dyn Format, FmtError> {
        if self.formats.is_empty() {
            return Err(FmtError::Unsupported(
                "no file formats are registered in this build".into(),
            ));
        }
        let head = if path.is_dir() {
            Vec::new()
        } else {
            read_head(path)?
        };
        let ext = ext_of(path);
        let mut best: Option<(u32, &dyn Format)> = None;
        for f in &self.formats {
            let s = f.sniff(path, &head);
            if s == 0 {
                continue;
            }
            let score = u32::from(s.min(100))
                + if f.info().extensions.contains(&ext.as_str()) {
                    30
                } else {
                    0
                };
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, f.as_ref()));
            }
        }
        // Consult content-based identification (Magika / magic fallback) when
        // no format achieved a strong extension-confirmed magic match, so a
        // renamed or extensionless file (e.g. `.xlsx` or `.zip` named `.txt`)
        // still routes to its true format.
        let mut content_id: Option<filetype::FileIdentity> = None;
        let confident_match = best.is_some_and(|(s, f)| {
            s >= 120 && !ext.is_empty() && f.info().extensions.contains(&ext.as_str())
        });
        if !path.is_dir()
            && !confident_match
            && let Ok(id) = filetype::identify_path(path)
            && id.is_known()
        {
            let mut cand_exts: Vec<&str> = Vec::new();
            for e in &id.extensions {
                if !e.is_empty() && !cand_exts.contains(&e.as_str()) {
                    cand_exts.push(e.as_str());
                }
            }
            if !id.label.is_empty() && !cand_exts.contains(&id.label.as_str()) {
                cand_exts.push(id.label.as_str());
            }
            for cand_ext in cand_exts {
                if cand_ext == ext {
                    continue;
                }
                let probe = path.with_extension(cand_ext);
                for f in &self.formats {
                    let info = f.info();
                    if info.id != id.label && !info.extensions.contains(&cand_ext) {
                        continue;
                    }
                    let s = f.sniff(&probe, &head);
                    if s == 0 {
                        continue;
                    }
                    let score = u32::from(s.min(100)) + 40;
                    if best.is_none_or(|(b, _)| score > b) {
                        best = Some((score, f.as_ref()));
                    }
                }
            }
            content_id = Some(id);
        }
        best.map(|(_, f)| f).ok_or_else(|| {
            if let Some(id) = content_id {
                FmtError::Unsupported(format!(
                    "no registered format recognises {} (extension {:?}; content identified as {} [{}] via {}); pass `format` explicitly, call file_formats, or use read_file for documents/text",
                    path.display(),
                    ext,
                    id.label,
                    id.mime,
                    id.method
                ))
            } else {
                FmtError::Unsupported(format!(
                    "no registered format recognises {} (extension {:?}); pass `format` explicitly or call file_formats",
                    path.display(),
                    ext
                ))
            }
        })
    }

    /// Every registered format's info, in registration order.
    pub fn list(&self) -> Vec<&'static FormatInfo> {
        self.formats.iter().map(|f| f.info()).collect()
    }

    /// Registered formats, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &dyn Format> {
        self.formats.iter().map(|f| f.as_ref())
    }

    /// Number of formats.
    pub fn len(&self) -> usize {
        self.formats.len()
    }

    /// No formats registered.
    pub fn is_empty(&self) -> bool {
        self.formats.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy;
    static DUMMY: FormatInfo = FormatInfo {
        id: "dummy",
        name: "Dummy",
        family: "data",
        extensions: &["dum"],
        used_for: "tests",
        ops: &[Op::Inspect],
        convert_to: &[],
    };
    impl Format for Dummy {
        fn info(&self) -> &'static FormatInfo {
            &DUMMY
        }
        fn sniff(&self, _p: &Path, head: &[u8]) -> u8 {
            if head.starts_with(b"DUM") { 90 } else { 0 }
        }
        fn inspect(&self, _c: &Ctx, path: &Path, _a: &Value) -> Result<OpResult, FmtError> {
            Ok(OpResult {
                summary: serde_json::json!({"len": std::fs::metadata(path)?.len()}),
                ..Default::default()
            })
        }
    }

    struct Other;
    static OTHER: FormatInfo = FormatInfo {
        id: "other",
        name: "Other",
        family: "data",
        extensions: &["txt"],
        used_for: "tests",
        ops: &[Op::Inspect],
        convert_to: &[],
    };
    impl Format for Other {
        fn info(&self) -> &'static FormatInfo {
            &OTHER
        }
        fn sniff(&self, _p: &Path, _head: &[u8]) -> u8 {
            10
        }
        fn inspect(&self, _c: &Ctx, _p: &Path, _a: &Value) -> Result<OpResult, FmtError> {
            Ok(OpResult::default())
        }
    }

    #[test]
    fn registry_detects_by_sniff_and_extension() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = Registry::new();
        reg.add(Box::new(Other));
        reg.add(Box::new(Dummy));
        assert_eq!(reg.list().len(), 2);
        assert!(reg.get("DUMMY").is_some());

        // Content wins even under a foreign extension.
        let p = dir.path().join("a.txt");
        std::fs::write(&p, b"DUM 1").unwrap();
        assert_eq!(reg.detect(&p).unwrap().info().id, "dummy");
        // Dummy sniffs 0: the fallback format takes it.
        let q = dir.path().join("b.dum");
        std::fs::write(&q, b"hello").unwrap();
        assert_eq!(reg.detect(&q).unwrap().info().id, "other");

        let ctx = Ctx::new(dir.path().join("out"), Duration::from_secs(5)).unwrap();
        let r = reg
            .get("dummy")
            .unwrap()
            .inspect(&ctx, &p, &Value::Null)
            .unwrap();
        assert_eq!(r.summary["len"], 5);
        assert!(matches!(
            reg.get("dummy").unwrap().render(&ctx, &p, &Value::Null),
            Err(FmtError::Unsupported(_))
        ));

        let a = ctx.out_path("x y", "png");
        std::fs::write(&a, b"").unwrap();
        let b = ctx.out_path("x y", "png");
        assert_ne!(a, b);
        assert_eq!(a.file_name().unwrap(), "x_y.png");

        assert_eq!(
            edit_target(Path::new("/d/m.ifc"), &Value::Null),
            PathBuf::from("/d/m.edited.ifc")
        );
    }

    struct DirFmt;
    static DIRFMT: FormatInfo = FormatInfo {
        id: "dirfmt",
        name: "Directory store",
        family: "data",
        extensions: &["store"],
        used_for: "tests",
        ops: &[Op::Inspect],
        convert_to: &[],
    };
    impl Format for DirFmt {
        fn info(&self) -> &'static FormatInfo {
            &DIRFMT
        }
        fn sniff(&self, p: &Path, head: &[u8]) -> u8 {
            if head.is_empty() && p.join("meta.json").is_file() {
                80
            } else {
                0
            }
        }
        fn inspect(&self, _c: &Ctx, _p: &Path, _a: &Value) -> Result<OpResult, FmtError> {
            Ok(OpResult::default())
        }
    }

    #[test]
    fn registry_detects_directories() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = Registry::new();
        reg.add(Box::new(Dummy));
        reg.add(Box::new(DirFmt));
        let store = dir.path().join("x.store");
        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join("meta.json"), b"{}").unwrap();
        assert_eq!(reg.detect(&store).unwrap().info().id, "dirfmt");
        // A directory nothing recognises is unsupported, not an I/O error.
        let plain = dir.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert!(matches!(reg.detect(&plain), Err(FmtError::Unsupported(_))));
    }

    #[test]
    fn deadline_in_past_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(dir.path(), Duration::ZERO).unwrap();
        assert!(matches!(ctx.check_deadline(), Err(FmtError::Timeout)));
    }
}
