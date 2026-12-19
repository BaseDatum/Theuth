//! Typst display surfaces (design doc 250): compile Typst to themed SVG pages for chat fences,
//! live `.typ` documents, slide decks and data-bound templates; export PDF/PNG/SVG.
//!
//! - [`compile`] / [`check`]: stateless, LRU-cached ([`cache`]); callers `spawn_blocking`.
//! - [`sessions`]: one persistent world per open document so comemo reuses the last compile.
//! - [`export`]: PDF (one blob) or PNG/SVG (one per page).
//!
//! The user's source is the virtual `/main.typ`, included from a generated root holding the theme
//! preamble, so diagnostics are located in the user's text (1-based line/col).

mod cache;
mod packages;
pub mod session;
mod skill;
mod world;

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use typst::WorldExt as _;
use typst::diag::{Severity, SourceDiagnostic, Warned};
use typst::foundations::{Label, Repr as _, Selector, Value};
use typst::introspection::{Introspector as _, MetadataElem};
use typst::utils::Scalar;
use typst_layout::PagedDocument;

pub use session::{DocSession, DocSessions, sessions};
pub use skill::{TEMPLATES, Template, skill};
pub use world::embedded_fonts;
use world::TsWorld;

/// Light or dark UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Light UI.
    #[default]
    Light,
    /// Dark UI.
    Dark,
}

/// Colours and fonts injected as a preamble and as `@theuth/theme:0.1.0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Theme {
    /// Picks `@theuth/theme`'s `appearance`.
    pub appearance: Appearance,
    /// Text colour, `#rrggbb`; anything that is not a hex colour renders black.
    pub fg: String,
    /// Page fill (paged layout; inline pages stay transparent).
    pub bg: String,
    /// Links.
    pub accent: String,
    /// Table strokes and secondary text.
    pub muted: String,
    /// Body font families, a CSS-style comma list (`Inter, "Helvetica Neue"`); falls back to Libertinus Serif.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// `raw` font families, a comma list like `font`; falls back to DejaVu Sans Mono.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono_font: Option<String>,
    /// Body size in pt; Typst's default (11) when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_pt: Option<f32>,
}

impl Theme {
    /// The app's light palette (GitHub Primer tokens).
    pub fn light() -> Self {
        Self {
            appearance: Appearance::Light,
            fg: "#1f2328".into(),
            bg: "#ffffff".into(),
            accent: "#0969da".into(),
            muted: "#8c959f".into(),
            font: None,
            mono_font: None,
            size_pt: None,
        }
    }

    /// The app's dark palette.
    pub fn dark() -> Self {
        Self {
            appearance: Appearance::Dark,
            fg: "#e6edf3".into(),
            bg: "#0d1117".into(),
            accent: "#4493f8".into(),
            muted: "#6e7681".into(),
            font: None,
            mono_font: None,
            size_pt: None,
        }
    }

    /// [`Theme::light`] or [`Theme::dark`].
    pub fn for_appearance(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => Self::light(),
            Appearance::Dark => Self::dark(),
        }
    }
}

/// Page geometry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// Page sized to the content, 4pt margin, transparent: for chat fences.
    Inline,
    /// Typst's default pages (A4) unless the source sets its own.
    #[default]
    Paged,
}

/// An extra file visible to the source at `path` (e.g. `data.json`); `text` wins over `base64`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VirtualFile {
    /// Project path, `data.json` or `/data.json`.
    pub path: String,
    /// UTF-8 content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Binary content, standard base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
}

/// One compile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompileRequest {
    /// The user's Typst (`/main.typ`).
    pub source: String,
    /// Page geometry.
    #[serde(default)]
    pub layout: Layout,
    /// `None` = plain black on white.
    #[serde(default)]
    pub theme: Option<Theme>,
    /// `sys.inputs` (string values).
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    /// Resolved before `root`.
    #[serde(default)]
    pub files: Vec<VirtualFile>,
    /// Engine-local directory for relative paths (`#image("fig.png")`); nothing outside it is
    /// readable. Never taken from a remote caller.
    #[serde(default)]
    pub root: Option<PathBuf>,
}

/// A rendered page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    /// 0-based.
    pub index: u32,
    /// Content hash of the laid-out page: equal hash = identical SVG.
    pub hash: String,
    /// Page width in pt.
    pub width_pt: f64,
    /// Page height in pt.
    pub height_pt: f64,
    /// Standalone SVG; `""` when a session update knows the client already has this hash.
    pub svg: String,
}

/// A compile error or warning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Diag {
    /// `"error"` | `"warning"`.
    pub severity: String,
    /// Typst's message.
    pub message: String,
    /// Typst's hints (`did you mean …`).
    pub hints: Vec<String>,
    /// `None` = the main source; else a project path (`chapter.typ`), `@ns/name:ver/path` for a
    /// package, or `theme preamble`.
    pub file: Option<String>,
    /// 1-based, in `file`'s text; 0 when the error has no location.
    pub line: u32,
    /// 1-based column (characters) of the start.
    pub col: u32,
    /// 1-based line of the end.
    pub end_line: u32,
    /// 1-based column of the end.
    pub end_col: u32,
}

/// A presenter note (`#note[…]` in `@theuth/slides`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    /// 0-based page index.
    pub page: u32,
    /// Plain text of the note.
    pub text: String,
}

/// The result of a compile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompileOutput {
    /// `sha256(source|layout|theme|inputs|files|root)`, hex.
    pub key: String,
    /// The document compiled; `pages` is empty otherwise.
    pub ok: bool,
    /// Rendered pages in order.
    pub pages: Vec<Page>,
    /// Errors (when `!ok`) and warnings.
    pub diagnostics: Vec<Diag>,
    /// Presenter notes in document order.
    pub notes: Vec<Note>,
    /// The document is a deck (`<theuth-slides>` metadata, emitted by `@theuth/slides`).
    pub slides: bool,
    /// Served from the LRU cache.
    pub cached: bool,
    /// Compile (or cache lookup) time.
    pub millis: u32,
}

/// Export target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// One PDF.
    #[default]
    Pdf,
    /// One PNG per page.
    Png,
    /// One SVG per page.
    Svg,
}

impl ExportFormat {
    /// File extension without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }
}

/// Process configuration; set once at plugin start, before the first compile.
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// `<data_dir>`: packages cache at `typst/packages`, templates at `typst/templates`.
    pub data_dir: Option<PathBuf>,
    /// Extra font directories, scanned once with the first compile.
    pub font_dirs: Vec<PathBuf>,
    /// Download `@preview` packages missing from the cache.
    pub network: bool,
}

impl Config {
    /// `<data_dir>/typst/packages`.
    pub fn package_dir(&self) -> Option<PathBuf> {
        self.data_dir.as_ref().map(|d| d.join("typst/packages"))
    }

    /// `<data_dir>/typst/templates`.
    pub fn template_dir(&self) -> Option<PathBuf> {
        self.data_dir.as_ref().map(|d| d.join("typst/templates"))
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// Set the process configuration; later calls are ignored (fonts are scanned once).
pub fn configure(config: Config) {
    let _ = CONFIG.set(config);
}

/// The process configuration ([`Config::default`] until [`configure`]).
pub fn config() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}

/// comemo entries unused for this many stateless compiles are dropped; sessions keep their own
/// memo alive by recompiling.
const EVICT_AGE: usize = 10;

/// Compile `req` (blocking). Same request → cached output with `cached: true`.
pub fn compile(req: &CompileRequest) -> CompileOutput {
    let start = Instant::now();
    let key = cache_key(req);
    if let Some(hit) = cache::get(&key) {
        let mut out = (*hit).clone();
        out.cached = true;
        out.millis = elapsed(start);
        return out;
    }
    let world = TsWorld::new(req);
    let (mut out, _doc) = run(&world, key.clone(), |_| false);
    typst::comemo::evict(EVICT_AGE);
    out.millis = elapsed(start);
    cache::put(key, out.clone());
    out
}

/// Errors of `source` compiled as an inline fence (warnings dropped).
pub fn check(source: &str) -> Vec<Diag> {
    compile(&CompileRequest {
        source: source.to_owned(),
        layout: Layout::Inline,
        ..CompileRequest::default()
    })
    .diagnostics
    .into_iter()
    .filter(|d| d.severity == "error")
    .collect()
}

/// Compile and export: PDF → one blob; PNG (`scale` px/pt, default 2) / SVG → one per page.
/// `Err` carries the formatted diagnostics when the source does not compile.
pub fn export(req: &CompileRequest, fmt: ExportFormat, scale: f32) -> anyhow::Result<Vec<Vec<u8>>> {
    let world = TsWorld::new(req);
    let doc = document(&world)?;
    typst::comemo::evict(EVICT_AGE);
    export_doc(&doc, fmt, scale)
}

/// [`export`] keeping the diagnostics: what a template render reports.
#[derive(Clone, Debug, Default)]
pub struct ExportReport {
    /// Page count; 0 when the source did not compile.
    pub pages: u32,
    /// Errors (then `blobs` is `None`) and warnings.
    pub diagnostics: Vec<Diag>,
    /// As [`export`] returns them.
    pub blobs: Option<Vec<Vec<u8>>>,
}

/// Compile once and export, keeping every diagnostic.
pub fn export_report(req: &CompileRequest, fmt: ExportFormat, scale: f32) -> ExportReport {
    let world = TsWorld::new(req);
    let Warned { output, warnings } = typst::compile::<PagedDocument>(&world);
    let mut report = ExportReport::default();
    match output {
        Ok(doc) => {
            report.pages = u32::try_from(doc.pages().len()).unwrap_or(u32::MAX);
            match export_doc(&doc, fmt, scale) {
                Ok(blobs) => report.blobs = Some(blobs),
                Err(e) => report.diagnostics.push(Diag {
                    severity: "error".into(),
                    message: format!("{e:#}"),
                    hints: Vec::new(),
                    file: None,
                    line: 0,
                    col: 0,
                    end_line: 0,
                    end_col: 0,
                }),
            }
        }
        Err(errs) => report
            .diagnostics
            .extend(errs.iter().map(|e| diag(&world, e))),
    }
    report
        .diagnostics
        .extend(warnings.iter().map(|w| diag(&world, w)));
    typst::comemo::evict(EVICT_AGE);
    report
}

/// A picture of a document for a tool result: page count, page 1 as PNG (long edge ≤
/// `max_edge` px, at most 4 px/pt) and every diagnostic. Never fails: a broken source yields
/// `pages: 0`, no PNG and its errors.
#[derive(Clone, Debug, Default)]
pub struct Preview {
    /// Page count; 0 when the source did not compile.
    pub pages: u32,
    /// Page 1.
    pub png: Option<Vec<u8>>,
    /// Errors and warnings.
    pub diagnostics: Vec<Diag>,
}

/// [`Preview`] of `req`.
pub fn preview(req: &CompileRequest, max_edge: f64) -> Preview {
    let world = TsWorld::new(req);
    let Warned { output, warnings } = typst::compile::<PagedDocument>(&world);
    let mut out = Preview::default();
    match output {
        Ok(doc) => {
            out.pages = u32::try_from(doc.pages().len()).unwrap_or(u32::MAX);
            out.png = doc.pages().first().and_then(|page| {
                let size = page.frame.size();
                let long = size.x.to_pt().max(size.y.to_pt()).max(1.0);
                // −0.5 so typst-render's rounding never lands one pixel over.
                let ppp = ((max_edge - 0.5) / long).min(4.0);
                let opts = typst_render::RenderOptions {
                    pixel_per_pt: Scalar::new(ppp),
                    ..typst_render::RenderOptions::default()
                };
                typst_render::render(page, &opts).encode_png().ok()
            });
        }
        Err(errs) => out.diagnostics.extend(errs.iter().map(|e| diag(&world, e))),
    }
    out.diagnostics
        .extend(warnings.iter().map(|w| diag(&world, w)));
    typst::comemo::evict(EVICT_AGE);
    out
}

/// Page 1 of `req` as a picture for channels and `render_visual` (250 §4): PNG at `ppp` px/pt
/// on the theme's `bg` (a transparent inline page would vanish on a chat background) and the
/// page's SVG. `Err` carries the formatted diagnostics.
#[derive(Clone, Debug)]
pub struct Picture {
    /// PNG bytes.
    pub png: Vec<u8>,
    /// Standalone SVG of the same page.
    pub svg: String,
    /// PNG width in px.
    pub width: u32,
    /// PNG height in px.
    pub height: u32,
    /// Pages in the document (only page 1 is drawn).
    pub pages: u32,
}

/// [`Picture`] of `req`.
pub fn picture(req: &CompileRequest, ppp: f32) -> anyhow::Result<Picture> {
    let world = TsWorld::new(req);
    let doc = document(&world);
    typst::comemo::evict(EVICT_AGE);
    let doc = doc?;
    let page = doc
        .pages()
        .first()
        .ok_or_else(|| anyhow::anyhow!("the document has no pages"))?;
    let ppp = if ppp.is_finite() && ppp > 0.0 {
        ppp.min(8.0)
    } else {
        2.0
    };
    let opts = typst_render::RenderOptions {
        pixel_per_pt: Scalar::new(f64::from(ppp)),
        ..typst_render::RenderOptions::default()
    };
    let mut pixmap = typst_render::render(page, &opts);
    if let Some(bg) = req.theme.as_ref().and_then(|t| rgb(&t.bg)) {
        // Premultiplied RGBA: out = src + bg · (1 − α).
        for px in pixmap.data_mut().as_chunks_mut::<4>().0 {
            let rest = 255 - u16::from(px[3]);
            for (c, b) in px.iter_mut().take(3).zip(bg) {
                *c = (u16::from(*c) + u16::from(b) * rest / 255).min(255) as u8;
            }
            px[3] = 255;
        }
    }
    Ok(Picture {
        width: pixmap.width(),
        height: pixmap.height(),
        png: pixmap
            .encode_png()
            .map_err(|e| anyhow::anyhow!("encode png: {e}"))?,
        svg: typst_svg::svg(page, &typst_svg::SvgOptions::default()),
        pages: u32::try_from(doc.pages().len()).unwrap_or(u32::MAX),
    })
}

/// `#rrggbb` → bytes.
fn rgb(hex: &str) -> Option<[u8; 3]> {
    let h = hex.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

pub(crate) fn document(world: &TsWorld) -> anyhow::Result<PagedDocument> {
    let Warned { output, .. } = typst::compile::<PagedDocument>(world);
    output.map_err(|errs| {
        let diags: Vec<Diag> = errs.iter().map(|e| diag(world, e)).collect();
        anyhow::anyhow!("typst compile failed:\n{}", format_diags(&diags))
    })
}

pub(crate) fn export_doc(
    doc: &PagedDocument,
    fmt: ExportFormat,
    scale: f32,
) -> anyhow::Result<Vec<Vec<u8>>> {
    Ok(match fmt {
        ExportFormat::Pdf => {
            vec![
                typst_pdf::pdf(doc, &typst_pdf::PdfOptions::default()).map_err(|errs| {
                    anyhow::anyhow!(
                        "pdf export: {}",
                        errs.iter()
                            .map(|e| e.message.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                })?,
            ]
        }
        ExportFormat::Svg => doc
            .pages()
            .iter()
            .map(|p| typst_svg::svg(p, &typst_svg::SvgOptions::default()).into_bytes())
            .collect(),
        ExportFormat::Png => {
            let scale = if scale.is_finite() && scale > 0.0 {
                scale.min(8.0)
            } else {
                2.0
            };
            let opts = typst_render::RenderOptions {
                pixel_per_pt: Scalar::new(f64::from(scale)),
                ..typst_render::RenderOptions::default()
            };
            doc.pages()
                .iter()
                .map(|p| {
                    typst_render::render(p, &opts)
                        .encode_png()
                        .map_err(|e| anyhow::anyhow!("encode png: {e}"))
                })
                .collect::<anyhow::Result<_>>()?
        }
    })
}

/// `"{file:}{line}:{col}: {severity}: {message}"` per diag with `hint:` lines, at most eight.
pub fn format_diags(diags: &[Diag]) -> String {
    const MAX: usize = 8;
    let mut out = String::new();
    for d in diags.iter().take(MAX) {
        let file = d
            .file
            .as_deref()
            .map(|f| format!("{f}:"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{file}{}:{}: {}: {}\n",
            d.line, d.col, d.severity, d.message
        ));
        for h in &d.hints {
            out.push_str(&format!("  hint: {h}\n"));
        }
    }
    if diags.len() > MAX {
        out.push_str(&format!("… and {} more\n", diags.len() - MAX));
    }
    out
}

fn elapsed(start: Instant) -> u32 {
    u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX)
}

pub(crate) fn cache_key(req: &CompileRequest) -> String {
    let bytes = serde_json::to_vec(req).unwrap_or_default();
    hex::encode(Sha256::digest(&bytes))
}

/// Compile `world` and render every page. `known(hash)` = the client already holds that page,
/// so its `svg` is left empty.
pub(crate) fn run(
    world: &TsWorld,
    key: String,
    known: impl Fn(&str) -> bool,
) -> (CompileOutput, Option<PagedDocument>) {
    let Warned { output, warnings } = typst::compile::<PagedDocument>(world);
    let mut diagnostics: Vec<Diag> = Vec::new();
    let doc = match output {
        Ok(doc) => Some(doc),
        Err(errs) => {
            diagnostics.extend(errs.iter().map(|e| diag(world, e)));
            None
        }
    };
    diagnostics.extend(warnings.iter().map(|w| diag(world, w)));
    let mut out = CompileOutput {
        key,
        ok: doc.is_some(),
        diagnostics,
        ..CompileOutput::default()
    };
    if let Some(doc) = &doc {
        out.pages = doc
            .pages()
            .iter()
            .enumerate()
            .map(|(i, page)| {
                let hash = format!("{:032x}", typst::utils::hash128(page));
                let size = page.frame.size();
                let svg = if known(&hash) {
                    String::new()
                } else {
                    typst_svg::svg(page, &typst_svg::SvgOptions::default())
                };
                Page {
                    index: u32::try_from(i).unwrap_or(u32::MAX),
                    hash,
                    width_pt: size.x.to_pt(),
                    height_pt: size.y.to_pt(),
                    svg,
                }
            })
            .collect();
        out.notes = notes(doc);
        out.slides = labelled(doc, "theuth-slides").next().is_some();
    }
    (out, doc)
}

fn labelled<'a>(
    doc: &'a PagedDocument,
    name: &str,
) -> impl Iterator<Item = typst::foundations::Content> + 'a {
    let found = Label::construct(name.into())
        .ok()
        .map(|label| doc.introspector().query(&Selector::Label(label)))
        .unwrap_or_default();
    found.into_iter()
}

/// `<theuth-note>` metadata (`(text: …)` or a bare string/content) with its 0-based page.
fn notes(doc: &PagedDocument) -> Vec<Note> {
    labelled(doc, "theuth-note")
        .filter_map(|content| {
            let page = content
                .location()
                .and_then(|loc| doc.introspector().page(loc))
                .map_or(0, |p: NonZeroUsize| p.get() - 1);
            let meta = content.to_packed::<MetadataElem>()?;
            let value = match &meta.value {
                Value::Dict(d) => d.get("text").ok()?.clone(),
                other => other.clone(),
            };
            let text = match value {
                Value::Str(s) => s.to_string(),
                Value::Content(c) => c.plain_text().to_string(),
                other => other.repr().to_string(),
            };
            Some(Note {
                page: u32::try_from(page).unwrap_or(u32::MAX),
                text,
            })
        })
        .collect()
}

pub(crate) fn diag(world: &TsWorld, d: &SourceDiagnostic) -> Diag {
    let mut out = Diag {
        severity: match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
        .to_owned(),
        message: d.message.to_string(),
        hints: d.hints.iter().map(|h| h.v.to_string()).collect(),
        file: None,
        line: 0,
        col: 0,
        end_line: 0,
        end_col: 0,
    };
    let Some(id) = d.span.id() else { return out };
    out.file = world.display(id);
    let Some(range) = world.range(d.span) else {
        return out;
    };
    let Ok(src) = typst::World::source(world, id) else {
        return out;
    };
    let lines = src.lines();
    let at = |byte: usize| -> (u32, u32) {
        let line = lines.byte_to_line(byte).map_or(0, |l| l + 1);
        let col = lines.byte_to_column(byte).map_or(0, |c| c + 1);
        (
            u32::try_from(line).unwrap_or(0),
            u32::try_from(col).unwrap_or(0),
        )
    };
    (out.line, out.col) = at(range.start);
    (out.end_line, out.end_col) = at(range.end);
    out
}

#[cfg(test)]
mod tests;
