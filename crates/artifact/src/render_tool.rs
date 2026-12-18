//! The `render_visual` tool: renders `json-render`, `mermaid`, `openui`, `html`, `svg` or `typst`
//! visuals into PNG and/or SVG files on disk under `<resources>/artifacts/renders/<session>/`,
//! ready to attach via `message_user(files=[...])` or show via `show(path=...)`.

use std::path::{Path, PathBuf};

use runtime::Runtime;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::preview::Appearance;
use crate::snapshot::{self, FenceLang, RenderOptions, SnapshotOutcome};

/// Allowed CSS frame width range.
pub const WIDTH_RANGE: std::ops::RangeInclusive<u32> = 240..=1600;
/// Default CSS frame width.
pub const DEFAULT_WIDTH: u32 = 720;
/// Allowed device-pixel scale range.
pub const SCALE_RANGE: std::ops::RangeInclusive<u32> = 1..=3;
/// Default device-pixel scale.
pub const DEFAULT_SCALE: u32 = 2;
/// Maximum sanitized file stem length (bytes / ASCII chars).
pub const MAX_NAME_LEN: usize = 60;
/// Maximum source file size read from `source_path`.
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;

const NO_RENDERER_MSG: &str =
    "render_visual: no renderer connected — open the theuth desktop or web app";
const SVG_UNAVAILABLE_WARNING: &str = "svg not available for composite content";

/// Visual source language accepted by `render_visual`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RenderKind {
    /// `json-render` spec (Graph, Sequence, charts, diagrams, composite cards).
    JsonRender,
    /// Mermaid diagram syntax.
    Mermaid,
    /// OpenUI declarative layout/diagram syntax.
    Openui,
    /// Self-contained HTML document (local absolute image paths are inlined).
    Html,
    /// Raw SVG markup (rasterized headlessly via resvg; no app required).
    Svg,
    /// Typst markup, typeset engine-side (content-sized page, theme by `appearance`; no app required).
    Typst,
}

impl RenderKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::JsonRender => "json-render",
            Self::Mermaid => "mermaid",
            Self::Openui => "openui",
            Self::Html => "html",
            Self::Svg => "svg",
            Self::Typst => "typst",
        }
    }
}

/// Output file format(s) requested from `render_visual`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RenderFormat {
    /// Write a PNG file (default for non-SVG kinds).
    #[default]
    Png,
    /// Write an SVG file only (requires vector output; errors on composite content).
    Svg,
    /// Write both PNG and SVG when vector SVG is available (else PNG + warning).
    Both,
}

/// Arguments of `render_visual`. Pass `kind` and exactly one of `source` or `source_path`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct RenderVisualArgs {
    /// Visual language: `json-render`, `mermaid`, `openui`, `html`, `svg`, or `typst`.
    pub kind: RenderKind,
    /// Visual source text. For `json-render`/`mermaid`/`openui`, pass the fence body without
    /// surrounding ```` ``` ```` lines (surrounding fences are tolerated and stripped). Required
    /// unless `source_path` is given.
    pub source: Option<String>,
    /// Optional absolute path to read the visual source from (alternative to `source`).
    pub source_path: Option<PathBuf>,
    /// Output format: `png` (default), `svg`, or `both`. For `kind: "svg"`, omitting `format`
    /// writes both `.svg` and `.png`.
    pub format: Option<RenderFormat>,
    /// Frame width in CSS px, 240–1600 (default 720). Ignored for `svg` and `typst` (sized by
    /// the content; a Typst source may `#set page(width: …)`).
    pub width: Option<u32>,
    /// Device-pixel ratio, 1–3 (default 2). Ignored for `kind: "svg"`.
    pub scale: Option<u32>,
    /// Theme palette: `light` (default) or `dark`. Ignored for `kind: "svg"`.
    pub appearance: Option<Appearance>,
    /// Optional output file stem (sanitized to `[a-z0-9_-]`, max 60 chars; default short SHA
    /// of the source). Output files always land under this session's artifacts renders dir.
    pub name: Option<String>,
}

/// The `render_visual` tool: draws visuals into PNG/SVG files on disk.
pub struct RenderVisualTool {
    /// Engine runtime for publishing `FenceSnapshotRequested` / `FenceSnapshotResolved`.
    pub rt: Runtime,
}

#[async_trait::async_trait]
impl Tool for RenderVisualTool {
    const NAME: &'static str = "render_visual";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    type Args = RenderVisualArgs;

    fn description(&self) -> String {
        "Render a visual (`json-render`, `mermaid`, `openui`, `typst`, `html`, or raw `svg`) \
         into PNG and/or SVG files on disk, using the same renderer the desktop app draws. Use \
         this to produce image files you can attach to Slack/Telegram/Signal/WhatsApp via \
         `message_user(files=[...])`, pass to external tools, or inspect visually. `kind: \"svg\"` \
         and `kind: \"typst\"` (a ```typst block's body: math, a typeset table; themed by \
         `appearance`) render headlessly with no app connected; the other kinds require a \
         connected desktop or web app. Files are written under this session's artifacts renders \
         directory; the result names the exact absolute path(s) and attaches the PNG so you can \
         inspect it."
            .into()
    }

    async fn call(&self, args: RenderVisualArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        self.call_gated(args, cx, crate::preview::feed_live()).await
    }
}

impl RenderVisualTool {
    pub(crate) async fn call_gated(
        &self,
        args: RenderVisualArgs,
        cx: ToolCx,
        live: bool,
    ) -> anyhow::Result<ToolOutput> {
        let width = args.width.unwrap_or(DEFAULT_WIDTH);
        if !WIDTH_RANGE.contains(&width) {
            return Ok(ToolOutput::err(format!(
                "render_visual: width must be {}–{} (got {width})",
                WIDTH_RANGE.start(),
                WIDTH_RANGE.end()
            )));
        }
        let scale = args.scale.unwrap_or(DEFAULT_SCALE);
        if !SCALE_RANGE.contains(&scale) {
            return Ok(ToolOutput::err(format!(
                "render_visual: scale must be {}–{} (got {scale})",
                SCALE_RANGE.start(),
                SCALE_RANGE.end()
            )));
        }
        let appearance = args.appearance.unwrap_or(Appearance::Light);
        let format = args.format.unwrap_or(match args.kind {
            RenderKind::Svg => RenderFormat::Both,
            _ => RenderFormat::Png,
        });

        let raw_source = match load_source(args.source, args.source_path).await {
            Ok(s) => s,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let body = match args.kind {
            RenderKind::JsonRender
            | RenderKind::Mermaid
            | RenderKind::Openui
            | RenderKind::Typst => strip_surrounding_fence(&raw_source).to_owned(),
            RenderKind::Html | RenderKind::Svg => raw_source,
        };
        if body.trim().is_empty() {
            return Ok(ToolOutput::err("render_visual: source is empty"));
        }

        // Pre-validate / preprocess by kind.
        let prepared = match args.kind {
            RenderKind::JsonRender => {
                if let Err(errs) = surface::parse(&body) {
                    let detail = errs
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Ok(ToolOutput::err(format!(
                        "render_visual: invalid json-render spec: {detail}"
                    )));
                }
                body
            }
            RenderKind::Html => {
                let chars = body.chars().count();
                if chars > crate::preview::MAX_HTML {
                    return Ok(ToolOutput::err(format!(
                        "render_visual: html must be 1–{} chars (got {chars})",
                        crate::preview::MAX_HTML
                    )));
                }
                let html_bytes = body.into_bytes();
                let inlined = tokio::task::spawn_blocking(move || {
                    let r = crate::inline::inline_images(
                        &html_bytes,
                        |p| std::fs::metadata(p).map(|m| m.len()),
                        |p| std::fs::read(p),
                    )
                    .map_err(|e| format!("render_visual: {e}"))?;
                    String::from_utf8(r.html.into_owned())
                        .map_err(|e| format!("render_visual: invalid utf-8 after inlining: {e}"))
                })
                .await
                .map_err(|e| anyhow::anyhow!("inline task failed: {e}"))?;
                match inlined {
                    Ok(s) => s,
                    Err(msg) => return Ok(ToolOutput::err(msg)),
                }
            }
            RenderKind::Mermaid | RenderKind::Openui | RenderKind::Svg | RenderKind::Typst => body,
        };

        let stem = pick_stem(args.name.as_deref(), &prepared);
        let out_dir = cx
            .resources
            .dir("artifacts")
            .join("renders")
            .join(cx.session.to_string());

        match args.kind {
            RenderKind::Svg => {
                let svg_bytes = prepared.as_bytes().to_vec();
                let raster = tokio::task::spawn_blocking(move || crate::svg::rasterize(&svg_bytes))
                    .await
                    .map_err(|e| anyhow::anyhow!("svg rasterize task failed: {e}"))?;
                let raster = match raster {
                    Ok(r) => r,
                    Err(e) => return Ok(ToolOutput::err(format!("render_visual: {e:#}"))),
                };
                write_and_reply(
                    args.kind,
                    format,
                    &out_dir,
                    &stem,
                    raster.png,
                    Some(prepared),
                    raster.width,
                    raster.height,
                    None,
                )
                .await
            }
            RenderKind::Typst => {
                let theme = typeset::Theme::for_appearance(match appearance {
                    Appearance::Dark => typeset::Appearance::Dark,
                    Appearance::Light => typeset::Appearance::Light,
                });
                let req = typeset::CompileRequest {
                    source: prepared,
                    layout: typeset::Layout::Inline,
                    theme: Some(theme),
                    ..typeset::CompileRequest::default()
                };
                // `scale` is the device-pixel ratio; one pt is 4/3 CSS px.
                let ppp = scale as f32 * 4.0 / 3.0;
                let picture = tokio::task::spawn_blocking(move || typeset::picture(&req, ppp))
                    .await
                    .map_err(|e| anyhow::anyhow!("typst render task failed: {e}"))?;
                let picture = match picture {
                    Ok(p) => p,
                    Err(e) => return Ok(ToolOutput::err(format!("render_visual: {e:#}"))),
                };
                write_and_reply(
                    args.kind,
                    format,
                    &out_dir,
                    &stem,
                    picture.png,
                    Some(picture.svg),
                    picture.width,
                    picture.height,
                    None,
                )
                .await
            }
            RenderKind::JsonRender
            | RenderKind::Mermaid
            | RenderKind::Openui
            | RenderKind::Html => {
                if !live {
                    return Ok(ToolOutput::err(NO_RENDERER_MSG));
                }
                let lang = match args.kind {
                    RenderKind::JsonRender => FenceLang::JsonRender,
                    RenderKind::Mermaid => FenceLang::Mermaid,
                    RenderKind::Openui => FenceLang::Openui,
                    RenderKind::Html => FenceLang::Html,
                    RenderKind::Svg | RenderKind::Typst => unreachable!(),
                };
                let opts = RenderOptions {
                    session: Some(cx.session),
                    bypass_backoff: true,
                    bypass_cache: cx.resources.is_private(),
                };
                let outcome = snapshot::render_with_options_gated(
                    live, &self.rt, lang, &prepared, width, appearance, scale, opts,
                )
                .await;
                match outcome {
                    SnapshotOutcome::Done {
                        png,
                        width,
                        height,
                        client,
                        svg,
                    } => {
                        write_and_reply(
                            args.kind,
                            format,
                            &out_dir,
                            &stem,
                            png,
                            svg,
                            width,
                            height,
                            Some(client),
                        )
                        .await
                    }
                    SnapshotOutcome::NoRenderer => Ok(ToolOutput::err(NO_RENDERER_MSG)),
                    SnapshotOutcome::Failed(reason) => {
                        Ok(ToolOutput::err(format!("render_visual: {reason}")))
                    }
                    SnapshotOutcome::TimedOut => {
                        Ok(ToolOutput::err("render_visual: render timed out"))
                    }
                    SnapshotOutcome::Cancelled => Ok(ToolOutput::err("render_visual: cancelled")),
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn write_and_reply(
    kind: RenderKind,
    format: RenderFormat,
    out_dir: &Path,
    stem: &str,
    png: Vec<u8>,
    svg: Option<String>,
    width: u32,
    height: u32,
    client: Option<crate::preview::Client>,
) -> anyhow::Result<ToolOutput> {
    let svg_available = svg.is_some();
    let mut warnings: Vec<String> = Vec::new();

    if format == RenderFormat::Svg && !svg_available {
        return Ok(ToolOutput::err(format!(
            "render_visual: {SVG_UNAVAILABLE_WARNING} (only standalone diagrams produce vector \
             svg; use format \"png\" or \"both\")"
        )));
    }
    if format == RenderFormat::Both && !svg_available {
        warnings.push(SVG_UNAVAILABLE_WARNING.to_owned());
    }

    let write_png = matches!(format, RenderFormat::Png | RenderFormat::Both);
    let write_svg = matches!(format, RenderFormat::Svg | RenderFormat::Both) && svg_available;

    tokio::fs::create_dir_all(out_dir).await?;
    let unique = unique_stem(out_dir, stem, write_png, write_svg).await;

    let png_path = if write_png {
        let p = out_dir.join(format!("{unique}.png"));
        write_atomic(&p, &png).await?;
        Some(p)
    } else {
        None
    };

    let svg_path = if write_svg {
        let p = out_dir.join(format!("{unique}.svg"));
        let bytes = svg.as_deref().unwrap_or_default().as_bytes();
        write_atomic(&p, bytes).await?;
        Some(p)
    } else {
        None
    };

    let mut structured = serde_json::json!({
        "kind": kind,
        "width": width,
        "height": height,
        "svg_available": svg_available,
        "warnings": warnings,
    });
    if let Some(p) = &png_path {
        structured["png_path"] = serde_json::Value::String(p.display().to_string());
    }
    if let Some(p) = &svg_path {
        structured["svg_path"] = serde_json::Value::String(p.display().to_string());
    }
    if let Some(c) = client {
        structured["client"] = serde_json::to_value(c).unwrap_or(serde_json::Value::Null);
    }

    let paths_text = match (&png_path, &svg_path) {
        (Some(p), Some(s)) => format!("png: {}, svg: {}", p.display(), s.display()),
        (Some(p), None) => p.display().to_string(),
        (None, Some(s)) => s.display().to_string(),
        (None, None) => unreachable!("at least one output file is always written"),
    };
    let warning_suffix = if warnings.is_empty() {
        String::new()
    } else {
        format!(" ({})", warnings.join("; "))
    };
    let content = format!(
        "Rendered {} ({width}x{height}) → {paths_text}{warning_suffix}",
        kind.as_str()
    );

    // Never put `.svg` in `ToolOutput.files` — the agent loop only accepts raster image parts.
    let files: Vec<PathBuf> = png_path.into_iter().collect();

    Ok(ToolOutput {
        content,
        is_error: false,
        structured: Some(structured),
        files,
    })
}

async fn load_source(
    source: Option<String>,
    source_path: Option<PathBuf>,
) -> Result<String, String> {
    match (source, source_path) {
        (Some(_), Some(_)) => {
            Err("render_visual: pass either source or source_path, not both".into())
        }
        (None, None) => Err("render_visual: pass source or source_path".into()),
        (Some(s), None) => Ok(s),
        (None, Some(path)) => {
            if !path.is_absolute() {
                return Err(format!(
                    "render_visual: source_path must be an absolute path (got {})",
                    path.display()
                ));
            }
            let meta = tokio::fs::metadata(&path)
                .await
                .map_err(|e| format!("render_visual: {}: {e}", path.display()))?;
            if meta.len() > MAX_SOURCE_BYTES {
                return Err(format!(
                    "render_visual: {} is {} bytes (limit {MAX_SOURCE_BYTES})",
                    path.display(),
                    meta.len()
                ));
            }
            tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| format!("render_visual: {}: {e}", path.display()))
        }
    }
}

/// Strip a single surrounding Markdown code fence (`` ```lang\n...\n``` `` or `~~~lang\n...\n~~~`)
/// if the entire trimmed text is wrapped in one; otherwise return `raw` unchanged.
pub(crate) fn strip_surrounding_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let fence_char = if trimmed.starts_with("```") {
        '`'
    } else if trimmed.starts_with("~~~") {
        '~'
    } else {
        return raw;
    };
    let open_len = trimmed
        .bytes()
        .take_while(|&b| b == fence_char as u8)
        .count();
    let Some(first_nl) = trimmed.find('\n') else {
        return raw;
    };
    let rest = &trimmed[first_nl + 1..];
    let rest_no_cr = rest.strip_suffix('\r').unwrap_or(rest);
    let (body, last_line) = match rest_no_cr.rfind('\n') {
        Some(pos) => (&rest_no_cr[..pos], &rest_no_cr[pos + 1..]),
        None => ("", rest_no_cr),
    };
    let close = last_line.trim();
    let close_len = close.bytes().take_while(|&b| b == fence_char as u8).count();
    if close_len >= open_len && close.len() == close_len {
        body.strip_suffix('\r').unwrap_or(body)
    } else {
        raw
    }
}

/// Sanitize an optional user-provided stem to `[a-z0-9_-]`, max [`MAX_NAME_LEN`] chars,
/// falling back to a short SHA-256 hex digest of `source`.
pub(crate) fn pick_stem(name: Option<&str>, source: &str) -> String {
    if let Some(raw) = name {
        let s = sanitize_name(raw);
        if !s.is_empty() {
            return s;
        }
    }
    let digest = Sha256::digest(source.as_bytes());
    hex::encode(&digest[..6])
}

/// Sanitize a file stem to lowercase `[a-z0-9_-]`, collapsing runs of disallowed characters
/// into `-`, trimming leading/trailing `-`, and capping at [`MAX_NAME_LEN`] characters.
pub(crate) fn sanitize_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_NAME_LEN));
    let mut prev_dash = false;
    for ch in raw.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= MAX_NAME_LEN {
            break;
        }
    }
    out.trim_matches('-').to_owned()
}

async fn unique_stem(dir: &Path, stem: &str, want_png: bool, want_svg: bool) -> String {
    let collides = |cand: &str| {
        (want_png && dir.join(format!("{cand}.png")).exists())
            || (want_svg && dir.join(format!("{cand}.svg")).exists())
    };
    if !collides(stem) {
        return stem.to_owned();
    }
    for n in 2u32.. {
        let cand = format!("{stem}-{n}");
        if !collides(&cand) {
            return cand;
        }
    }
    unreachable!()
}

async fn write_atomic(dest: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("render");
    let tmp = dest.with_file_name(format!(".{fname}.{}.part", uuid::Uuid::now_v7()));
    if let Err(e) = tokio::fs::write(&tmp, bytes).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    if let Err(e) = tokio::fs::rename(&tmp, dest).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kameo::actor::Spawn;
    use kameo::message::{Context, Message};
    use runtime::SessionId;
    use tools::{Retention, SessionResources};

    use super::*;
    use crate::preview::Client;
    use crate::snapshot::{FenceSnapshotAnswer, FenceSnapshotRequested};

    fn test_cx(root: &Path, private: bool) -> ToolCx {
        let resources = Arc::new(SessionResources {
            root: root.to_path_buf(),
            retention: if private {
                Retention::Private
            } else {
                Retention::Durable
            },
            generation: 0,
        });
        ToolCx {
            session: SessionId::new(),
            call_id: "call-1".into(),
            quiet: false,
            resources,
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    fn test_rt(dir: &Path) -> Runtime {
        Runtime::new(figment::Figment::new(), dir.to_path_buf())
    }

    fn fake_png(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        b.extend([0, 0, 0, 13]);
        b.extend(b"IHDR");
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    #[derive(kameo::Actor)]
    struct FakeClient {
        svg: Option<String>,
        png: Vec<u8>,
        seen: Arc<Mutex<Vec<FenceSnapshotRequested>>>,
    }

    impl Message<FenceSnapshotRequested> for FakeClient {
        type Reply = ();
        async fn handle(&mut self, m: FenceSnapshotRequested, _: &mut Context<Self, ()>) {
            self.seen.lock().unwrap().push(m.clone());
            use base64::Engine as _;
            snapshot::answer(
                m.id,
                FenceSnapshotAnswer::Done {
                    png: base64::engine::general_purpose::STANDARD.encode(&self.png),
                    width: 800,
                    height: 400,
                    client: Client::Desktop,
                    svg: self.svg.clone(),
                },
            );
        }
    }

    const SIMPLE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60" viewBox="0 0 120 60"><rect width="120" height="60" fill="#224466"/></svg>"##;
    const VALID_GRAPH: &str = r#"{"root":"g","elements":{"g":{"type":"Graph","props":{"title":"Flow","nodes":[{"id":"a","label":"A"},{"id":"b","label":"B"}],"edges":[{"from":"a","to":"b"}]}}}}"#;

    #[test]
    fn name_sanitization_bounds_and_charset() {
        assert_eq!(
            sanitize_name("My Architecture Diagram!"),
            "my-architecture-diagram"
        );
        assert_eq!(sanitize_name("foo_bar-baz_01"), "foo_bar-baz_01");
        assert_eq!(sanitize_name("  ../../etc/passwd  "), "etc-passwd");
        assert_eq!(sanitize_name("!!!"), "");
        let long = "a".repeat(100);
        assert_eq!(sanitize_name(&long).len(), MAX_NAME_LEN);
        // Empty sanitized name falls back to short sha.
        let fallback = pick_stem(Some("!!!"), "hello");
        assert_eq!(fallback.len(), 12);
        assert!(fallback.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn fence_stripping_handles_backticks_tildes_and_plain_bodies() {
        assert_eq!(
            strip_surrounding_fence("```mermaid\ngraph LR\n  A --> B\n```"),
            "graph LR\n  A --> B"
        );
        assert_eq!(
            strip_surrounding_fence("  ```json-render\r\n{\"a\":1}\r\n```  "),
            "{\"a\":1}"
        );
        assert_eq!(
            strip_surrounding_fence("~~~openui\nroot = Card([])\n~~~"),
            "root = Card([])"
        );
        // Plain body without fences passes through untouched.
        assert_eq!(
            strip_surrounding_fence("graph LR\n  A --> B"),
            "graph LR\n  A --> B"
        );
        // Unclosed fence is not mangled.
        assert_eq!(
            strip_surrounding_fence("```mermaid\ngraph LR"),
            "```mermaid\ngraph LR"
        );
    }

    #[tokio::test]
    async fn arg_validation_rejects_bad_width_scale_and_sources() {
        let dir = tempfile::tempdir().unwrap();
        let tool = RenderVisualTool {
            rt: test_rt(dir.path()),
        };

        // Width too small / too large
        for bad_w in [100, 239, 1601] {
            let out = tool
                .call_gated(
                    RenderVisualArgs {
                        kind: RenderKind::Svg,
                        source: Some(SIMPLE_SVG.into()),
                        source_path: None,
                        format: None,
                        width: Some(bad_w),
                        scale: None,
                        appearance: None,
                        name: None,
                    },
                    test_cx(dir.path(), false),
                    false,
                )
                .await
                .unwrap();
            assert!(out.is_error, "width {bad_w} should error");
            assert!(out.content.contains("width must be"));
        }

        // Scale out of bounds
        for bad_s in [0, 4] {
            let out = tool
                .call_gated(
                    RenderVisualArgs {
                        kind: RenderKind::Svg,
                        source: Some(SIMPLE_SVG.into()),
                        source_path: None,
                        format: None,
                        width: None,
                        scale: Some(bad_s),
                        appearance: None,
                        name: None,
                    },
                    test_cx(dir.path(), false),
                    false,
                )
                .await
                .unwrap();
            assert!(out.is_error, "scale {bad_s} should error");
            assert!(out.content.contains("scale must be"));
        }

        // Neither source nor source_path
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Svg,
                    source: None,
                    source_path: None,
                    format: None,
                    width: None,
                    scale: None,
                    appearance: None,
                    name: None,
                },
                test_cx(dir.path(), false),
                false,
            )
            .await
            .unwrap();
        assert!(out.is_error);

        // Both source and source_path
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Svg,
                    source: Some(SIMPLE_SVG.into()),
                    source_path: Some(PathBuf::from("/tmp/x.svg")),
                    format: None,
                    width: None,
                    scale: None,
                    appearance: None,
                    name: None,
                },
                test_cx(dir.path(), false),
                false,
            )
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("not both"));

        // Relative source_path rejected
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Svg,
                    source: None,
                    source_path: Some(PathBuf::from("relative.svg")),
                    format: None,
                    width: None,
                    scale: None,
                    appearance: None,
                    name: None,
                },
                test_cx(dir.path(), false),
                false,
            )
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("absolute path"));
    }

    #[tokio::test]
    async fn svg_kind_renders_headlessly_and_writes_under_session_artifacts_renders() {
        let dir = tempfile::tempdir().unwrap();
        let tool = RenderVisualTool {
            rt: test_rt(dir.path()),
        };
        let cx = test_cx(dir.path(), false);
        let expected_dir = dir
            .path()
            .join("artifacts")
            .join("renders")
            .join(cx.session.to_string());

        // Headless (`live = false`) works for `kind: "svg"` and writes both `.svg` and `.png`.
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Svg,
                    source: Some(SIMPLE_SVG.into()),
                    source_path: None,
                    format: None,
                    width: None,
                    scale: None,
                    appearance: None,
                    name: Some("Box Chart!".into()),
                },
                cx.clone(),
                false,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "unexpected error: {}", out.content);

        let s = out.structured.as_ref().expect("structured output");
        assert_eq!(s["kind"], "svg");
        assert_eq!(s["width"], 240);
        assert_eq!(s["height"], 120);
        assert_eq!(s["svg_available"], true);
        assert_eq!(s["warnings"], serde_json::json!([]));

        let png_path = PathBuf::from(s["png_path"].as_str().unwrap());
        let svg_path = PathBuf::from(s["svg_path"].as_str().unwrap());
        assert_eq!(png_path.parent().unwrap(), expected_dir);
        assert_eq!(svg_path.parent().unwrap(), expected_dir);
        assert_eq!(png_path.file_name().unwrap(), "box-chart.png");
        assert_eq!(svg_path.file_name().unwrap(), "box-chart.svg");
        assert!(png_path.exists());
        assert!(svg_path.exists());
        // PNG header is valid.
        let png_bytes = std::fs::read(&png_path).unwrap();
        assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");
        // SVG file matches input.
        assert_eq!(std::fs::read_to_string(&svg_path).unwrap(), SIMPLE_SVG);
        // `files` contains ONLY the PNG, never the SVG.
        assert_eq!(out.files, vec![png_path.clone()]);
        assert!(out.content.contains(&png_path.display().to_string()));
        assert!(out.content.contains(&svg_path.display().to_string()));

        // Second call with the same name gets a unique `-2` suffix without clobbering.
        let out2 = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Svg,
                    source: Some(SIMPLE_SVG.into()),
                    source_path: None,
                    format: Some(RenderFormat::Both),
                    width: None,
                    scale: None,
                    appearance: None,
                    name: Some("Box Chart!".into()),
                },
                cx.clone(),
                false,
            )
            .await
            .unwrap();
        assert!(!out2.is_error);
        let s2 = out2.structured.unwrap();
        assert!(
            s2["png_path"]
                .as_str()
                .unwrap()
                .ends_with("box-chart-2.png")
        );
        assert!(
            s2["svg_path"]
                .as_str()
                .unwrap()
                .ends_with("box-chart-2.svg")
        );

        // `source_path` works too; `format: "svg"` writes only `.svg` and keeps `files` empty.
        let src_file = dir.path().join("input.svg");
        std::fs::write(&src_file, SIMPLE_SVG).unwrap();
        let out3 = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Svg,
                    source: None,
                    source_path: Some(src_file),
                    format: Some(RenderFormat::Svg),
                    width: None,
                    scale: None,
                    appearance: None,
                    name: Some("only-vec".into()),
                },
                cx,
                false,
            )
            .await
            .unwrap();
        assert!(!out3.is_error);
        assert!(out3.files.is_empty(), "never put .svg in ToolOutput.files");
        let s3 = out3.structured.unwrap();
        assert!(s3.get("png_path").is_none());
        assert!(s3["svg_path"].as_str().unwrap().ends_with("only-vec.svg"));
    }

    /// 250 §4: `kind: "typst"` typesets engine-side with no app connected, on the theme's
    /// background, and reports a located compile error.
    #[tokio::test]
    async fn typst_kind_renders_headlessly_on_the_theme_background() {
        let dir = tempfile::tempdir().unwrap();
        let tool = RenderVisualTool {
            rt: test_rt(dir.path()),
        };
        let cx = test_cx(dir.path(), false);
        let args = |source: &str| RenderVisualArgs {
            kind: RenderKind::Typst,
            source: Some(source.into()),
            source_path: None,
            format: Some(RenderFormat::Both),
            width: None,
            scale: Some(1),
            appearance: Some(Appearance::Dark),
            name: Some("eq".into()),
        };
        let out = tool
            .call_gated(
                args("```typst\n$ e^(i pi) + 1 = 0 $\n```"),
                cx.clone(),
                false,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let s = out.structured.unwrap();
        assert_eq!(s["kind"], "typst");
        assert_eq!(s["svg_available"], true);
        let png = std::fs::read(s["png_path"].as_str().unwrap()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
        assert!((40..400).contains(&width), "content-sized, got {width}");
        let svg = std::fs::read_to_string(s["svg_path"].as_str().unwrap()).unwrap();
        assert!(svg.contains("#e6edf3"), "dark fg in the svg");

        let bad = tool.call_gated(args("#nope"), cx, false).await.unwrap();
        assert!(bad.is_error);
        assert!(
            bad.content.contains("1:2: error: unknown variable: nope"),
            "{}",
            bad.content
        );
    }

    #[tokio::test]
    async fn no_renderer_fails_fast_for_non_svg_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let tool = RenderVisualTool {
            rt: test_rt(dir.path()),
        };
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Mermaid,
                    source: Some("graph LR\n  A --> B".into()),
                    source_path: None,
                    format: None,
                    width: None,
                    scale: None,
                    appearance: None,
                    name: None,
                },
                test_cx(dir.path(), false),
                false,
            )
            .await
            .unwrap();
        assert!(out.is_error);
        assert_eq!(out.content, NO_RENDERER_MSG);
    }

    #[tokio::test]
    async fn invalid_json_render_fails_before_renderer_check() {
        let dir = tempfile::tempdir().unwrap();
        let tool = RenderVisualTool {
            rt: test_rt(dir.path()),
        };
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::JsonRender,
                    source: Some(
                        "```json-render\n{\"root\":\"missing\",\"elements\":{}}\n```".into(),
                    ),
                    source_path: None,
                    format: None,
                    width: None,
                    scale: None,
                    appearance: None,
                    name: None,
                },
                test_cx(dir.path(), false),
                false,
            )
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(
            out.content.contains("invalid json-render spec"),
            "got: {}",
            out.content
        );
    }

    #[tokio::test]
    async fn composite_svg_format_errors_and_both_warns() {
        let dir = tempfile::tempdir().unwrap();
        let rt = test_rt(dir.path());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fake = FakeClient::spawn(FakeClient {
            svg: None,
            png: fake_png(800, 400),
            seen: seen.clone(),
        });
        rt.subscribe::<FakeClient, FenceSnapshotRequested>(&fake)
            .await;

        let tool = RenderVisualTool { rt };
        let cx = test_cx(dir.path(), false);

        // `format: "svg"` on composite content (no svg returned) → clear error, no files written.
        let err_out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Openui,
                    source: Some("```openui\nroot = Card([])\n```".into()),
                    source_path: None,
                    format: Some(RenderFormat::Svg),
                    width: None,
                    scale: None,
                    appearance: None,
                    name: Some("panel".into()),
                },
                cx.clone(),
                true,
            )
            .await
            .unwrap();
        assert!(err_out.is_error);
        assert!(err_out.content.contains(SVG_UNAVAILABLE_WARNING));
        assert!(err_out.files.is_empty());
        // Surrounding fence was stripped before sending to renderer.
        assert_eq!(seen.lock().unwrap()[0].source, "root = Card([])");
        assert_eq!(seen.lock().unwrap()[0].session, Some(cx.session));

        // `format: "both"` on composite content → PNG written + warning.
        let warn_out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::JsonRender,
                    source: Some(VALID_GRAPH.into()),
                    source_path: None,
                    format: Some(RenderFormat::Both),
                    width: Some(900),
                    scale: Some(3),
                    appearance: Some(Appearance::Dark),
                    name: Some("card".into()),
                },
                cx.clone(),
                true,
            )
            .await
            .unwrap();
        assert!(!warn_out.is_error, "{}", warn_out.content);
        let s = warn_out.structured.unwrap();
        assert_eq!(s["svg_available"], false);
        assert_eq!(s["warnings"], serde_json::json!([SVG_UNAVAILABLE_WARNING]));
        assert!(s.get("svg_path").is_none());
        let png_path = PathBuf::from(s["png_path"].as_str().unwrap());
        assert!(png_path.exists());
        assert_eq!(warn_out.files, vec![png_path]);
    }

    #[tokio::test]
    async fn html_inlines_local_images_and_uses_private_resources() {
        let dir = tempfile::tempdir().unwrap();
        let rt = test_rt(dir.path());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fake = FakeClient::spawn(FakeClient {
            svg: None,
            png: fake_png(600, 300),
            seen: seen.clone(),
        });
        rt.subscribe::<FakeClient, FenceSnapshotRequested>(&fake)
            .await;

        let local_png = dir.path().join("logo.png");
        std::fs::write(&local_png, fake_png(16, 16)).unwrap();
        let html = format!(r#"<img src="{}"><p>hello</p>"#, local_png.display());

        let scratch = tempfile::tempdir().unwrap();
        let cx = test_cx(scratch.path(), true);
        let tool = RenderVisualTool { rt };
        let out = tool
            .call_gated(
                RenderVisualArgs {
                    kind: RenderKind::Html,
                    source: Some(html),
                    source_path: None,
                    format: Some(RenderFormat::Png),
                    width: Some(600),
                    scale: Some(2),
                    appearance: Some(Appearance::Light),
                    name: Some("html-shot".into()),
                },
                cx.clone(),
                true,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].lang, FenceLang::Html);
        assert!(
            reqs[0].source.contains("data:image/png;base64,"),
            "expected inlined data URI, got: {}",
            reqs[0].source
        );
        let png_path = PathBuf::from(out.structured.unwrap()["png_path"].as_str().unwrap());
        assert!(
            png_path.starts_with(scratch.path().join("artifacts").join("renders")),
            "private output must stay under private scratch root: {}",
            png_path.display()
        );
    }
}
