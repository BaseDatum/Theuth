//! The Typst [`World`] behind every compile (design doc 250 §1).
//!
//! Project files: `/__theuth_root.typ` (generated preamble), `/main.typ` (the user's source), the
//! request's virtual files, then the request's `root` directory on disk (no escape: paths are
//! realised under it). Packages: `@theuth/theme` is generated from the request theme, other
//! `@theuth/*` are embedded from `packages/`, everything else goes through [`crate::packages`].
//! A world is cheap to build; a [`crate::session::DocSession`] keeps one alive and swaps the main
//! source so comemo reuses the previous compile.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use base64::Engine as _;
use parking_lot::Mutex;
use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Dict, Duration, IntoValue};
use typst::syntax::package::PackageSpec;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::fonts::FontStore;

use crate::{CompileRequest, Layout, Theme, packages};

/// Virtual path of the user's source.
pub(crate) const MAIN: &str = "/main.typ";
/// Virtual path of the generated preamble that includes [`MAIN`].
pub(crate) const ROOT: &str = "/__theuth_root.typ";

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/packages.rs"));
}

pub(crate) fn project_id(path: &str) -> FileId {
    let vpath = VirtualPath::new(path).expect("valid virtual path");
    RootedPath::new(VirtualRoot::Project, vpath).intern()
}

/// Process-wide fonts: embedded typst-kit fonts (Libertinus, New Computer Modern, DejaVu Sans
/// Mono — the only ones on iOS), system fonts elsewhere, plus [`crate::Config::font_dirs`].
pub(crate) fn fonts() -> &'static FontStore {
    &FONTS
}

/// typst-kit's embedded fonts (Libertinus Serif, New Computer Modern, DejaVu Sans Mono), loaded.
/// The workspace's one call of `typst_kit::fonts::embedded`: `typst_assets::fonts` is small
/// enough for rustc to copy into every crate that calls it, and each copy carries the 9.6 MB of
/// font files. `artifact`'s PDF engine takes its embedded fonts from here.
#[inline(never)]
pub fn embedded_fonts() -> Vec<Font> {
    typst_kit::fonts::embedded().map(|(font, _)| font).collect()
}

static FONTS: LazyLock<FontStore> = LazyLock::new(|| {
    let mut store = FontStore::new();
    store.extend(embedded_fonts().into_iter().map(|font| {
        let info = font.info().clone();
        (font, info)
    }));
    if !cfg!(target_os = "ios") {
        store.extend(typst_kit::fonts::system());
    }
    for dir in &crate::config().font_dirs {
        store.extend(typst_kit::fonts::scan(dir));
    }
    store
});

/// One compile's view of files, fonts and inputs.
pub(crate) struct TsWorld {
    library: LazyHash<Library>,
    root_id: FileId,
    root: Source,
    main: Source,
    theme_pkg: Option<(Source, Bytes)>,
    virtual_files: HashMap<FileId, Bytes>,
    dir: Option<PathBuf>,
    /// Disk and package reads for this compile; cleared by [`TsWorld::reset`].
    files: Mutex<HashMap<FileId, FileResult<Bytes>>>,
    sources: Mutex<HashMap<FileId, FileResult<Source>>>,
    now: chrono::DateTime<chrono::Local>,
}

impl TsWorld {
    pub(crate) fn new(req: &CompileRequest) -> Self {
        let root_id = project_id(ROOT);
        let main_id = project_id(MAIN);
        let mut inputs = Dict::new();
        for (k, v) in &req.inputs {
            inputs.insert(k.as_str().into(), v.as_str().into_value());
        }
        let library = Library::builder().with_inputs(inputs).build();
        Self {
            library: LazyHash::new(library),
            root_id,
            root: Source::new(root_id, preamble(req.layout, req.theme.as_ref())),
            main: Source::new(main_id, req.source.clone()),
            theme_pkg: None,
            virtual_files: virtual_files(&req.files),
            dir: req.root.clone(),
            files: Mutex::default(),
            sources: Mutex::default(),
            now: chrono::Local::now(),
        }
        .with_theme(req.theme.as_ref())
    }

    fn with_theme(mut self, theme: Option<&Theme>) -> Self {
        let spec = theme_spec();
        let lib_id = RootedPath::new(
            VirtualRoot::Package(spec),
            VirtualPath::new("/lib.typ").expect("valid"),
        )
        .intern();
        self.theme_pkg = Some((
            Source::new(lib_id, theme_lib(theme)),
            Bytes::from_string(THEME_TOML),
        ));
        self
    }

    pub(crate) fn main_id(&self) -> FileId {
        self.main.id()
    }

    pub(crate) fn main_source(&self) -> &Source {
        &self.main
    }

    /// Replace the user's source in place (incremental reparse) and drop disk reads, so the next
    /// compile sees edited sibling files.
    pub(crate) fn set_main(&mut self, text: &str) {
        if self.main.text() != text {
            self.main.replace(text);
        }
        self.reset();
    }

    pub(crate) fn reset(&mut self) {
        self.files.get_mut().clear();
        self.sources.get_mut().clear();
        self.now = chrono::Local::now();
    }

    /// `/main.typ` → `None`; a project file → `path`; a package file → `@ns/name:ver/path`.
    pub(crate) fn display(&self, id: FileId) -> Option<String> {
        if id == self.main.id() {
            return None;
        }
        if id == self.root_id {
            return Some("theme preamble".to_owned());
        }
        Some(match id.root() {
            VirtualRoot::Project => id.vpath().get_without_slash().to_owned(),
            VirtualRoot::Package(spec) => format!("{spec}{}", id.vpath().get_with_slash()),
        })
    }

    fn read(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main.id() {
            return Ok(Bytes::from_string(self.main.text().to_owned()));
        }
        if let Some(bytes) = self.virtual_files.get(&id) {
            return Ok(bytes.clone());
        }
        if let Some(hit) = self.files.lock().get(&id) {
            return hit.clone();
        }
        let loaded = self.load(id);
        self.files.lock().insert(id, loaded.clone());
        loaded
    }

    fn load(&self, id: FileId) -> FileResult<Bytes> {
        match id.root() {
            VirtualRoot::Project => {
                let Some(dir) = &self.dir else {
                    return Err(not_found(id));
                };
                read_disk(dir, id.vpath())
            }
            VirtualRoot::Package(spec) if spec.namespace == "theuth" => {
                if *spec == theme_spec() {
                    let (lib, toml) = self.theme_pkg.as_ref().expect("theme package");
                    return match id.vpath().get_without_slash() {
                        "lib.typ" => Ok(Bytes::from_string(lib.text().to_owned())),
                        "typst.toml" => Ok(toml.clone()),
                        _ => Err(not_found(id)),
                    };
                }
                let key = format!(
                    "{}/{}/{}",
                    spec.name,
                    spec.version,
                    id.vpath().get_without_slash()
                );
                embedded::PACKAGES
                    .iter()
                    .find(|(path, _)| *path == key)
                    .map(|(_, data)| Bytes::new(*data))
                    .ok_or_else(|| {
                        if embedded::PACKAGES.iter().any(|(p, _)| {
                            p.starts_with(&format!("{}/{}/", spec.name, spec.version))
                        }) {
                            not_found(id)
                        } else {
                            FileError::Package(typst::diag::PackageError::NotFound(spec.clone()))
                        }
                    })
            }
            VirtualRoot::Package(spec) => {
                let dir = packages::obtain(spec)?;
                read_disk(&dir, id.vpath())
            }
        }
    }
}

fn not_found(id: FileId) -> FileError {
    FileError::NotFound(PathBuf::from(id.vpath().get_with_slash()))
}

fn read_disk(dir: &Path, vpath: &VirtualPath) -> FileResult<Bytes> {
    let path = vpath.realize(dir).map_err(FileError::Realize)?;
    if path.is_dir() {
        return Err(FileError::IsDirectory);
    }
    std::fs::read(&path)
        .map(Bytes::new)
        .map_err(|e| FileError::from_io(e, &path))
}

fn virtual_files(files: &[crate::VirtualFile]) -> HashMap<FileId, Bytes> {
    files
        .iter()
        .filter_map(|f| {
            let path = if f.path.starts_with('/') {
                f.path.clone()
            } else {
                format!("/{}", f.path)
            };
            let vpath = VirtualPath::new(&path).ok()?;
            let id = RootedPath::new(VirtualRoot::Project, vpath).intern();
            let bytes = match (&f.text, &f.base64) {
                (Some(text), _) => Bytes::from_string(text.clone()),
                (None, Some(b64)) => {
                    Bytes::new(base64::engine::general_purpose::STANDARD.decode(b64).ok()?)
                }
                (None, None) => Bytes::new(Vec::new()),
            };
            Some((id, bytes))
        })
        .collect()
}

impl World for TsWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        fonts().book()
    }

    fn main(&self) -> FileId {
        self.root_id
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.root_id {
            return Ok(self.root.clone());
        }
        if id == self.main.id() {
            return Ok(self.main.clone());
        }
        if let Some((lib, _)) = &self.theme_pkg
            && id == lib.id()
        {
            return Ok(lib.clone());
        }
        if let Some(hit) = self.sources.lock().get(&id) {
            return hit.clone();
        }
        let source = self.read(id).and_then(|bytes| {
            let text = std::str::from_utf8(bytes.as_slice()).map_err(|_| FileError::InvalidUtf8)?;
            Ok(Source::new(
                id,
                text.trim_start_matches('\u{feff}').to_owned(),
            ))
        });
        self.sources.lock().insert(id, source.clone());
        source
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.read(id)
    }

    fn font(&self, index: usize) -> Option<Font> {
        fonts().font(index)
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        use chrono::{Datelike as _, FixedOffset, Utc};
        let date = match offset {
            None => self.now.naive_local().date(),
            Some(hours) => {
                let secs = i32::try_from(hours.seconds() as i64).ok()?;
                Utc::now()
                    .with_timezone(&FixedOffset::east_opt(secs)?)
                    .naive_local()
                    .date()
            }
        };
        Datetime::from_ymd(
            date.year(),
            date.month().try_into().ok()?,
            date.day().try_into().ok()?,
        )
    }
}

impl typst_ide::IdeWorld for TsWorld {
    fn upcast(&self) -> &dyn World {
        self
    }
}

const THEME_TOML: &str =
    "[package]\nname = \"theme\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n";

fn theme_spec() -> PackageSpec {
    "@theuth/theme:0.1.0".parse().expect("valid package spec")
}

/// `@theuth/theme:0.1.0`'s `lib.typ`: the request theme's colours (light defaults when unthemed;
/// `themed` tells the two apart).
fn theme_lib(theme: Option<&Theme>) -> String {
    let fallback = Theme::light();
    let t = theme.unwrap_or(&fallback);
    let (fg, bg) = match theme {
        Some(t) => (t.fg.as_str(), t.bg.as_str()),
        None => ("#000000", "#ffffff"),
    };
    let appearance = match t.appearance {
        crate::Appearance::Light => "light",
        crate::Appearance::Dark => "dark",
    };
    format!(
        "#let themed = {themed}\n#let appearance = \"{appearance}\"\n#let fg = rgb(\"{fg}\")\n\
         #let bg = rgb(\"{bg}\")\n#let accent = rgb(\"{accent}\")\n#let muted = rgb(\"{muted}\")\n",
        themed = theme.is_some(),
        fg = color(fg),
        bg = color(bg),
        accent = color(&t.accent),
        muted = color(&t.muted),
    )
}

/// `#rrggbb` / `#rgb` / `#rrggbbaa` as given, anything else black: a theme value must never
/// inject Typst code into the preamble.
fn color(value: &str) -> String {
    let hex = value.strip_prefix('#').unwrap_or(value);
    if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{hex}")
    } else {
        "#000000".to_owned()
    }
}

/// A Typst string literal.
fn string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The generated root: page/text rules for the layout and theme, then `#include "/main.typ"` so
/// every diagnostic stays located in the user's file. A source may override with its own `#set`.
pub(crate) fn preamble(layout: Layout, theme: Option<&Theme>) -> String {
    let mut out = String::new();
    if layout == Layout::Inline {
        out.push_str("#set page(width: auto, height: auto, margin: 4pt, fill: none)\n");
    }
    if let Some(t) = theme {
        let fg = color(&t.fg);
        if layout == Layout::Paged {
            out.push_str(&format!("#set page(fill: rgb(\"{}\"))\n", color(&t.bg)));
        }
        let mut text = format!("fill: rgb(\"{fg}\")");
        if let Some(font) = t.font.as_deref().map(families).filter(|f| !f.is_empty()) {
            text.push_str(&format!(", font: ({font}, \"Libertinus Serif\")"));
        }
        if let Some(size) = t.size_pt.filter(|s| s.is_finite() && *s > 0.0) {
            text.push_str(&format!(", size: {size}pt"));
        }
        out.push_str(&format!("#set text({text})\n"));
        if let Some(mono) = t
            .mono_font
            .as_deref()
            .map(families)
            .filter(|f| !f.is_empty())
        {
            out.push_str(&format!(
                "#show raw: set text(font: ({mono}, \"DejaVu Sans Mono\"))\n"
            ));
        }
        let muted = color(&t.muted);
        let accent = color(&t.accent);
        out.push_str(&format!(
            "#set table(stroke: rgb(\"{muted}\"))\n#set line(stroke: rgb(\"{fg}\"))\n\
             #show link: set text(fill: rgb(\"{accent}\"))\n"
        ));
    }
    out.push_str("#include \"/main.typ\"\n");
    out
}

/// A CSS-style family list (`Inter, "Helvetica Neue", Arial`) as typst string items
/// (`"Inter", "Helvetica Neue", "Arial"`); empty when no family is named.
fn families(list: &str) -> String {
    list.split(',')
        .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|f| !f.is_empty())
        .map(string)
        .collect::<Vec<_>>()
        .join(", ")
}
