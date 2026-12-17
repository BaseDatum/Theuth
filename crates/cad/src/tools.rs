//! Native theuth `ErasedTool` wrappers around `maiyulao-cad`'s 7 core tools.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use futures::future::BoxFuture;
use kameo::actor::ActorRef;
use runtime::Runtime;
use serde_json::{Map, Value, json};
use tools::{
    ErasedTool, RegisterPrompt, RegisterTool, Risk, ToolCx, ToolOutput, ToolRegistry, ToolSpec,
};

use crate::audit::enrich_audit_value;
use crate::config::CadConfig;
use crate::paths::{
    default_annotate_copy_path, ensure_parent_dir, expand_tilde, normalize_for_compare,
    paths_refer_to_same_file, session_cad_dir, temp_sibling_path, unique_dir_path,
    unique_file_path,
};

/// The 7 core CAD tool names registered by this crate.
pub const CORE_TOOL_NAMES: [&str; 7] = [
    "cad_inspect",
    "cad_query",
    "cad_measure",
    "cad_render",
    "cad_audit",
    "cad_diff",
    "cad_annotate",
];

/// System-prompt paragraph registered as `RegisterPrompt { plugin: "cad" }`.
pub const PROMPT: &str = "## Native CAD tools (DWG / DXF)\n\
Inspect, query, measure, render, audit, diff, and annotate AutoCAD `.dwg` and `.dxf` drawings \
in-process with `cad_inspect`, `cad_query`, `cad_measure`, `cad_render`, `cad_audit`, `cad_diff`, \
and `cad_annotate` (no external MCP server or ODA converter needed).\n\
- Visual inspection & delivery: `cad_render` writes a PNG/PDF artifact and names `out_path` \
(hand it to the user with `show{path}`). `cad_diff` compares two drawings and renders a \
before/after PNG pair under `compare` ready for `show{path, compare_to}`.\n\
- QA audits: `cad_audit` returns normalized structured finding rows under `findings` alongside \
full dimension, leader, health, and standards telemetry.\n\
- Safe edits: `cad_annotate` never overwrites the original drawing — it writes a sibling copy \
(`<name>.annotated.<ext>`) or to an explicit `out` path unless `in_place: true` is passed.";

/// Shared runtime settings carried by every native CAD tool instance.
#[derive(Clone, Debug)]
pub struct CadEnv {
    /// Resolved SHX font search directory (`cad.shx_dir`, default `<data_dir>/cad/fonts`).
    pub shx_dir: PathBuf,
    /// Per-call blocking execution timeout.
    pub timeout: Duration,
}

impl CadEnv {
    /// Build a [`CadEnv`] from config and the engine's `data_dir`.
    pub fn from_config(cfg: &CadConfig, data_dir: &Path) -> Self {
        Self {
            shx_dir: cfg.resolved_shx_dir(data_dir),
            timeout: cfg.timeout(),
        }
    }
}

/// Risk tier for a CAD tool (`cad_annotate` is mutating; all others are read-only).
pub fn risk_for_tool(name: &str) -> Risk {
    if name == "cad_annotate" {
        Risk::Mutating
    } else {
        Risk::ReadOnly
    }
}

/// Native theuth tool backed by `maiyulao-cad`'s in-process dispatcher.
pub struct CadTool {
    spec: ToolSpec,
    env: Arc<CadEnv>,
}

impl CadTool {
    /// Return the tool's [`ToolSpec`].
    pub fn tool_spec(&self) -> &ToolSpec {
        &self.spec
    }
}

impl ErasedTool for CadTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn call(&self, args: Value, cx: ToolCx) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
        let name = self.spec.name.clone();
        let env = Arc::clone(&self.env);
        Box::pin(async move { execute_cad_tool(&name, args, &cx, &env).await })
    }
}

/// Build the 7 native CAD tools using schemas from `maiyulao-cad::tool_schemas()`.
pub fn build_tools(env: Arc<CadEnv>) -> Vec<Arc<CadTool>> {
    let raw_schemas = _rust_core::tool_schemas();
    let arr = raw_schemas
        .as_array()
        .expect("maiyulao-cad tool_schemas() must return a JSON array");

    let mut out = Vec::with_capacity(CORE_TOOL_NAMES.len());
    for expected_name in CORE_TOOL_NAMES {
        let entry = arr
            .iter()
            .find(|v| v.get("name").and_then(Value::as_str) == Some(expected_name))
            .unwrap_or_else(|| panic!("maiyulao-cad tool_schemas() missing '{expected_name}'"));

        let base_desc = entry
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let base_schema = entry
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));

        let (description, schema) = enhance_spec(expected_name, base_desc, base_schema);
        let spec = ToolSpec {
            name: expected_name.to_owned(),
            description,
            schema,
            risk: risk_for_tool(expected_name),
            direct: false,
            returns: "dict".to_owned(),
        };
        out.push(Arc::new(CadTool {
            spec,
            env: Arc::clone(&env),
        }));
    }
    out
}

/// Register all 7 native CAD tools and the CAD prompt block on the engine's [`ToolRegistry`].
pub async fn register(rt: &Runtime, env: Arc<CadEnv>) {
    if let Some(reg) = rt.lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR).await {
        register_on(&reg, env).await;
    }
}

/// Register all 7 native CAD tools and the CAD prompt block directly on `reg`.
pub async fn register_on(reg: &ActorRef<ToolRegistry>, env: Arc<CadEnv>) {
    for tool in build_tools(env) {
        let _ = reg.ask(RegisterTool(tool)).await;
    }
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "cad",
            text: PROMPT.to_owned(),
        })
        .await;
}

fn remove_required(schema: &mut Value, key: &str) {
    if let Some(req) = schema.get_mut("required").and_then(Value::as_array_mut) {
        req.retain(|v| v.as_str() != Some(key));
    }
}

fn enhance_spec(name: &str, base_desc: &str, mut schema: Value) -> (String, Value) {
    match name {
        "cad_render" => {
            remove_required(&mut schema, "out");
            if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut)
                && let Some(out_prop) = props.get_mut("out").and_then(Value::as_object_mut)
            {
                out_prop.insert(
                    "description".to_owned(),
                    json!(
                        "Optional output path (.png, .jpg, .pdf, .svg, or tile dir). When omitted, writes a unique artifact under the session CAD artifacts directory and returns its absolute path ready for show{path}."
                    ),
                );
            }
            let desc = format!(
                "{base_desc} Writes PNG/PDF/SVG output as a session artifact (returning its absolute path ready for `show{{path}}` and attaching raster previews). Automatically uses the configured `cad.shx_dir` font directory unless `shx_dir` is overridden."
            );
            (desc, schema)
        }
        "cad_diff" => {
            if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                props.insert(
                    "render_pair".to_owned(),
                    json!({
                        "type": "boolean",
                        "default": true,
                        "description": "When true (default), also render before/after PNGs of file_a and file_b into the session artifacts directory so the result includes compare.show_args usable directly by show{path, compare_to}."
                    }),
                );
            }
            let desc = format!(
                "{base_desc} Also renders a before/after PNG pair (`compare.before`, `compare.after`, `compare.show_args`) usable directly by `show{{path, compare_to}}` (set `render_pair: false` to skip image rendering)."
            );
            (desc, schema)
        }
        "cad_audit" => {
            let desc = format!(
                "{base_desc} Normalizes all health, dimension, database integrity, standards, area, and duplicate-block issues into structured rows under `findings` (plus `finding_count` and `findings_by_severity`)."
            );
            (desc, schema)
        }
        "cad_annotate" => {
            remove_required(&mut schema, "out");
            if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                if let Some(out_prop) = props.get_mut("out").and_then(Value::as_object_mut) {
                    out_prop.insert(
                        "description".to_owned(),
                        json!(
                            "Output .dwg/.dxf path. When omitted for file annotation/edit, writes a non-colliding copy next to the original (<stem>.annotated.<ext>). Must differ from `file` unless `in_place: true`."
                        ),
                    );
                }
                props.insert(
                    "in_place".to_owned(),
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Explicitly opt in to overwriting the original `file` in place (via atomic temp-file replace). Default false: never modifies the original file."
                    }),
                );
            }
            let desc = format!(
                "{base_desc} Never overwrites the original drawing by default: writes a sibling copy (`<stem>.annotated.<ext>`) or to an explicit distinct `out` path unless `in_place: true` is explicitly passed."
            );
            (desc, schema)
        }
        _ => (base_desc.to_owned(), schema),
    }
}

/// Run a blocking closure on Tokio's blocking pool, bounded by `timeout` and `cx.cancel`.
async fn run_blocking_bounded<T, F>(
    tool_name: &str,
    timeout: Duration,
    cancel: &tools::CancellationToken,
    f: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let handle = tokio::task::spawn_blocking(f);
    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            Err(format!("{tool_name}: cancelled"))
        }
        res = tokio::time::timeout(timeout, handle) => {
            match res {
                Ok(Ok(inner)) => inner,
                Ok(Err(join_err)) => Err(format!("{tool_name}: worker failed: {join_err}")),
                Err(_) => Err(format!(
                    "{tool_name}: timed out after {}s",
                    timeout.as_secs()
                )),
            }
        }
    }
}

fn expand_path_field(obj: &mut Map<String, Value>, key: &str) {
    if let Some(raw) = obj.get(key).and_then(Value::as_str).map(str::trim)
        && !raw.is_empty()
    {
        let expanded = expand_tilde(Path::new(raw));
        obj.insert(key.to_owned(), json!(expanded.to_string_lossy()));
    }
}

fn ensure_parent_for_field(obj: &Map<String, Value>, key: &str) -> Result<(), String> {
    if let Some(raw) = obj.get(key).and_then(Value::as_str).map(str::trim)
        && !raw.is_empty()
    {
        ensure_parent_dir(Path::new(raw))
            .map_err(|e| format!("failed creating parent directory for '{raw}': {e}"))?;
    }
    Ok(())
}

fn inject_shx_dir(obj: &mut Map<String, Value>, shx_dir: &Path) {
    let has_explicit = obj
        .get("shx_dir")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_explicit {
        obj.insert(
            "shx_dir".to_owned(),
            json!(shx_dir.to_string_lossy().into_owned()),
        );
    } else {
        expand_path_field(obj, "shx_dir");
    }
}

fn is_raster_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif"
            )
        })
}

fn non_empty_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Dispatch one of the 7 native CAD tools with theuth presentation, safety, and font defaults.
pub async fn execute_cad_tool(
    name: &str,
    args: Value,
    cx: &ToolCx,
    env: &CadEnv,
) -> anyhow::Result<ToolOutput> {
    let Some(mut obj) = args.as_object().cloned() else {
        return Ok(ToolOutput::err(format!(
            "{name}: expected JSON object arguments"
        )));
    };

    match name {
        "cad_render" => execute_render(obj, cx, env).await,
        "cad_diff" => execute_diff(obj, cx, env).await,
        "cad_audit" => execute_audit(obj, cx, env).await,
        "cad_annotate" => execute_annotate(obj, cx, env).await,
        "cad_inspect" | "cad_query" | "cad_measure" => {
            for key in ["file", "out", "preview", "csv_dir", "sheet_set", "catalog"] {
                expand_path_field(&mut obj, key);
            }
            for key in ["out", "preview"] {
                if let Err(e) = ensure_parent_for_field(&obj, key) {
                    return Ok(ToolOutput::err(format!("{name}: {e}")));
                }
            }
            let tool_name = name.to_owned();
            let payload = Value::Object(obj);
            let res = run_blocking_bounded(name, env.timeout, &cx.cancel, move || {
                _rust_core::call_tool(&tool_name, &payload)
            })
            .await;
            match res {
                Ok(val) => {
                    let summary = summarize_generic(name, &val);
                    Ok(ToolOutput {
                        content: summary,
                        is_error: false,
                        structured: Some(val),
                        files: Vec::new(),
                    })
                }
                Err(msg) => Ok(ToolOutput::err(msg)),
            }
        }
        other => Ok(ToolOutput::err(format!("Unknown CAD tool: '{other}'"))),
    }
}

async fn execute_render(
    mut obj: Map<String, Value>,
    cx: &ToolCx,
    env: &CadEnv,
) -> anyhow::Result<ToolOutput> {
    for key in [
        "file",
        "out",
        "out_dir",
        "export_dir",
        "export_pdf",
        "export_cad_dir",
        "font",
        "ctb",
        "labels_json",
    ] {
        expand_path_field(&mut obj, key);
    }
    inject_shx_dir(&mut obj, &env.shx_dir);

    let out_dir = session_cad_dir(cx);
    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("create CAD artifacts dir {}", out_dir.display()))?;

    let is_tiles = obj.get("tiles").and_then(Value::as_bool).unwrap_or(false);
    let stem = non_empty_str(&obj, "file")
        .and_then(|f| Path::new(f).file_stem().and_then(|s| s.to_str()))
        .unwrap_or("render")
        .to_owned();

    let resolved_out = if let Some(explicit) = non_empty_str(&obj, "out") {
        let p = PathBuf::from(explicit);
        let abs = if p.is_absolute() { p } else { out_dir.join(p) };
        if !is_tiles {
            if let Err(e) = ensure_parent_dir(&abs) {
                return Ok(ToolOutput::err(format!(
                    "cad_render: failed creating output parent directory: {e}"
                )));
            }
        } else if let Err(e) = std::fs::create_dir_all(&abs) {
            return Ok(ToolOutput::err(format!(
                "cad_render: failed creating tile output directory: {e}"
            )));
        }
        abs
    } else if is_tiles {
        let dir = unique_dir_path(&out_dir, &format!("{stem}-tiles"));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return Ok(ToolOutput::err(format!(
                "cad_render: failed creating tile output directory: {e}"
            )));
        }
        dir
    } else {
        let fmt = non_empty_str(&obj, "format")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "png".to_owned());
        let ext = match fmt.as_str() {
            "pdf" => {
                obj.remove("format");
                "pdf"
            }
            "svg" => {
                obj.remove("format");
                "svg"
            }
            "glb" => {
                obj.remove("format");
                "glb"
            }
            "jpg" | "jpeg" => "jpg",
            _ => "png",
        };
        unique_file_path(&out_dir, &stem, ext)
    };

    obj.insert(
        "out".to_owned(),
        json!(resolved_out.to_string_lossy().into_owned()),
    );

    let payload = Value::Object(obj);
    let res = run_blocking_bounded("cad_render", env.timeout, &cx.cancel, move || {
        _rust_core::call_tool("cad_render", &payload)
    })
    .await;

    let mut val = match res {
        Ok(v) => v,
        Err(msg) => return Ok(ToolOutput::err(msg)),
    };

    let actual_out = val
        .get("out_path")
        .or_else(|| val.get("pdf_path"))
        .or_else(|| val.get("svg_path"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| normalize_for_compare(Path::new(s)))
        .unwrap_or_else(|| normalize_for_compare(&resolved_out));

    let abs_str = actual_out.to_string_lossy().into_owned();
    if let Some(map) = val.as_object_mut() {
        map.insert("out_path".to_owned(), json!(abs_str));
        map.insert("artifact_path".to_owned(), json!(abs_str));
        map.insert("show_args".to_owned(), json!({ "path": abs_str }));
    }

    let mut files = Vec::new();
    if actual_out.is_file() && is_raster_image_path(&actual_out) {
        files.push(actual_out.clone());
    }

    let dims = match (
        val.get("width").and_then(Value::as_u64),
        val.get("height").and_then(Value::as_u64),
    ) {
        (Some(w), Some(h)) => format!(" · {w}x{h}px"),
        _ => String::new(),
    };
    let size = val
        .get("size_kb")
        .and_then(Value::as_f64)
        .map(|kb| format!(" · {kb:.1} kB"))
        .unwrap_or_default();
    let summary =
        format!("cad_render ok{dims}{size} · path: {abs_str} · show{{path: \"{abs_str}\"}}");

    Ok(ToolOutput {
        content: summary,
        is_error: false,
        structured: Some(val),
        files,
    })
}

async fn execute_diff(
    mut obj: Map<String, Value>,
    cx: &ToolCx,
    env: &CadEnv,
) -> anyhow::Result<ToolOutput> {
    let render_pair = obj
        .remove("render_pair")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    for key in ["file_a", "file_b", "out", "jpg", "pdf"] {
        expand_path_field(&mut obj, key);
    }
    for key in ["out", "jpg", "pdf"] {
        if let Err(e) = ensure_parent_for_field(&obj, key) {
            return Ok(ToolOutput::err(format!("cad_diff: {e}")));
        }
    }

    let file_a = non_empty_str(&obj, "file_a").map(ToOwned::to_owned);
    let file_b = non_empty_str(&obj, "file_b").map(ToOwned::to_owned);
    let layout = non_empty_str(&obj, "layout").map(ToOwned::to_owned);
    let no_rotate = obj
        .get("no_rotate")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let theme = non_empty_str(&obj, "theme").map(ToOwned::to_owned);

    let out_dir = session_cad_dir(cx);
    if render_pair {
        std::fs::create_dir_all(&out_dir)
            .with_context(|| format!("create CAD artifacts dir {}", out_dir.display()))?;
    }

    let shx_dir = env.shx_dir.clone();
    let payload = Value::Object(obj);

    let res = run_blocking_bounded("cad_diff", env.timeout, &cx.cancel, move || {
        let mut diff_val = _rust_core::call_tool("cad_diff", &payload)?;
        let mut rendered_pair: Option<(PathBuf, PathBuf)> = None;
        let mut pair_error: Option<String> = None;

        if render_pair && let (Some(fa), Some(fb)) = (file_a.as_deref(), file_b.as_deref()) {
            let stem_a = Path::new(fa)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("before");
            let stem_b = Path::new(fb)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("after");
            let before_path = unique_file_path(&out_dir, &format!("{stem_a}-before"), "png");
            let after_path = unique_file_path(&out_dir, &format!("{stem_b}-after"), "png");

            let make_render_args = |src: &str, dst: &Path| {
                let mut m = Map::new();
                m.insert("file".to_owned(), json!(src));
                m.insert("out".to_owned(), json!(dst.to_string_lossy().into_owned()));
                m.insert("max_px".to_owned(), json!(1600));
                m.insert("max_kb".to_owned(), json!(512));
                m.insert("no_rotate".to_owned(), json!(no_rotate));
                m.insert(
                    "shx_dir".to_owned(),
                    json!(shx_dir.to_string_lossy().into_owned()),
                );
                if let Some(ref l) = layout {
                    m.insert("layout".to_owned(), json!(l));
                }
                if let Some(ref t) = theme {
                    m.insert("theme".to_owned(), json!(t));
                }
                Value::Object(m)
            };

            let ra = _rust_core::call_tool("cad_render", &make_render_args(fa, &before_path));
            let rb = _rust_core::call_tool("cad_render", &make_render_args(fb, &after_path));
            match (ra, rb) {
                (Ok(_), Ok(_)) if before_path.is_file() && after_path.is_file() => {
                    let b_abs = normalize_for_compare(&before_path);
                    let a_abs = normalize_for_compare(&after_path);
                    let b_str = b_abs.to_string_lossy().into_owned();
                    let a_str = a_abs.to_string_lossy().into_owned();
                    if let Some(map) = diff_val.as_object_mut() {
                        map.insert(
                            "compare".to_owned(),
                            json!({
                                "before": b_str,
                                "after": a_str,
                                "show_args": {
                                    "path": a_str,
                                    "compare_to": b_str,
                                }
                            }),
                        );
                    }
                    rendered_pair = Some((b_abs, a_abs));
                }
                (Err(e), _) | (_, Err(e)) => {
                    pair_error = Some(e);
                }
                _ => {
                    pair_error = Some("before/after PNG files were not produced".to_owned());
                }
            }
        }

        if let Some(err) = pair_error
            && let Some(map) = diff_val.as_object_mut()
        {
            map.insert("compare_error".to_owned(), json!(err));
        }

        Ok((diff_val, rendered_pair))
    })
    .await;

    let (val, rendered_pair) = match res {
        Ok(pair) => pair,
        Err(msg) => return Ok(ToolOutput::err(msg)),
    };

    let added = val.get("added").and_then(Value::as_u64).unwrap_or(0);
    let removed = val.get("removed").and_then(Value::as_u64).unwrap_or(0);
    let modified = val.get("modified").and_then(Value::as_u64).unwrap_or(0);
    let unchanged = val.get("unchanged").and_then(Value::as_u64).unwrap_or(0);

    let mut files = Vec::new();
    let compare_note = if let Some((before, after)) = rendered_pair {
        let b_str = before.to_string_lossy().into_owned();
        let a_str = after.to_string_lossy().into_owned();
        files.push(before);
        files.push(after);
        format!(" · show{{path: \"{a_str}\", compare_to: \"{b_str}\"}}")
    } else {
        String::new()
    };

    if let Some(redline) = val
        .get("redline_jpg")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        files.push(redline);
    }

    let summary =
        format!("cad_diff ok · +{added} -{removed} ~{modified} ={unchanged}{compare_note}");

    Ok(ToolOutput {
        content: summary,
        is_error: false,
        structured: Some(val),
        files,
    })
}

async fn execute_audit(
    mut obj: Map<String, Value>,
    cx: &ToolCx,
    env: &CadEnv,
) -> anyhow::Result<ToolOutput> {
    for key in ["file", "standards", "layer_state"] {
        expand_path_field(&mut obj, key);
    }
    let payload = Value::Object(obj);
    let res = run_blocking_bounded("cad_audit", env.timeout, &cx.cancel, move || {
        _rust_core::call_tool("cad_audit", &payload)
    })
    .await;

    let mut val = match res {
        Ok(v) => v,
        Err(msg) => return Ok(ToolOutput::err(msg)),
    };

    let (_rows, counts) = enrich_audit_value(&mut val);
    let summary = format!(
        "cad_audit ok · {} finding(s) (critical={}, error={}, warning={}, info={})",
        counts.total, counts.critical, counts.error, counts.warning, counts.info
    );

    Ok(ToolOutput {
        content: summary,
        is_error: false,
        structured: Some(val),
        files: Vec::new(),
    })
}

async fn execute_annotate(
    mut obj: Map<String, Value>,
    cx: &ToolCx,
    env: &CadEnv,
) -> anyhow::Result<ToolOutput> {
    let in_place = obj
        .remove("in_place")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    for key in ["file", "out", "notes_json"] {
        expand_path_field(&mut obj, key);
    }

    // Mode 1: creating a brand-new drawing (`create` without `file`).
    if obj.get("create").is_some() {
        let out_path = if let Some(explicit) = non_empty_str(&obj, "out") {
            PathBuf::from(explicit)
        } else {
            let dir = session_cad_dir(cx);
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("create CAD artifacts dir {}", dir.display()))?;
            unique_file_path(&dir, "created", "dxf")
        };
        if let Err(e) = ensure_parent_dir(&out_path) {
            return Ok(ToolOutput::err(format!(
                "cad_annotate: failed creating output directory: {e}"
            )));
        }
        obj.insert(
            "out".to_owned(),
            json!(out_path.to_string_lossy().into_owned()),
        );
        let payload = Value::Object(obj);
        let res = run_blocking_bounded("cad_annotate", env.timeout, &cx.cancel, move || {
            _rust_core::call_tool("cad_annotate", &payload)
        })
        .await;
        return match res {
            Ok(val) => {
                let out_s = out_path.to_string_lossy();
                Ok(ToolOutput {
                    content: format!("cad_annotate ok · created {out_s}"),
                    is_error: false,
                    structured: Some(val),
                    files: Vec::new(),
                })
            }
            Err(msg) => Ok(ToolOutput::err(msg)),
        };
    }

    // Mode 2: annotating or editing an existing drawing (`file` required).
    let Some(file_str) = non_empty_str(&obj, "file").map(ToOwned::to_owned) else {
        return Ok(ToolOutput::err(
            "cad_annotate: missing required string argument 'file' (or 'create')",
        ));
    };
    let file_path = PathBuf::from(&file_str);

    let (target_path, replace_in_place) = match non_empty_str(&obj, "out") {
        None => {
            if in_place {
                (file_path.clone(), true)
            } else {
                (default_annotate_copy_path(&file_path), false)
            }
        }
        Some(explicit_out) => {
            let out_p = PathBuf::from(explicit_out);
            if paths_refer_to_same_file(&file_path, &out_p) {
                if !in_place {
                    return Ok(ToolOutput::err(format!(
                        "cad_annotate: refuses to overwrite original file '{file_str}'. Pass a different 'out' path, omit 'out' to write a sibling copy, or explicitly pass in_place=true."
                    )));
                }
                (file_path.clone(), true)
            } else {
                (out_p, false)
            }
        }
    };

    if let Err(e) = ensure_parent_dir(&target_path) {
        return Ok(ToolOutput::err(format!(
            "cad_annotate: failed creating output directory: {e}"
        )));
    }

    let write_path = if replace_in_place {
        temp_sibling_path(&target_path)
    } else {
        target_path.clone()
    };

    obj.insert(
        "out".to_owned(),
        json!(write_path.to_string_lossy().into_owned()),
    );

    let payload = Value::Object(obj);
    let target_clone = target_path.clone();
    let write_clone = write_path.clone();

    let res = run_blocking_bounded("cad_annotate", env.timeout, &cx.cancel, move || {
        let mut val = _rust_core::call_tool("cad_annotate", &payload)?;
        if replace_in_place && let Err(e) = std::fs::rename(&write_clone, &target_clone) {
            let _ = std::fs::remove_file(&write_clone);
            return Err(format!(
                "cad_annotate: failed replacing '{}' in place: {e}",
                target_clone.display()
            ));
        }
        let final_abs = normalize_for_compare(&target_clone);
        let final_str = final_abs.to_string_lossy().into_owned();
        if let Some(map) = val.as_object_mut() {
            map.insert("out_path".to_owned(), json!(final_str));
            if map.contains_key("out_dxf_path") {
                map.insert("out_dxf_path".to_owned(), json!(final_str));
            }
            map.insert("in_place".to_owned(), json!(replace_in_place));
            map.insert("original_untouched".to_owned(), json!(!replace_in_place));
        }
        Ok((val, final_str))
    })
    .await;

    match res {
        Ok((val, final_str)) => {
            let mode = if replace_in_place {
                "updated in place"
            } else {
                "wrote copy (original untouched)"
            };
            Ok(ToolOutput {
                content: format!("cad_annotate ok · {mode} · {final_str}"),
                is_error: false,
                structured: Some(val),
                files: Vec::new(),
            })
        }
        Err(msg) => Ok(ToolOutput::err(msg)),
    }
}

fn summarize_generic(name: &str, val: &Value) -> String {
    match name {
        "cad_inspect" => {
            let layout = val
                .get("active_layout")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let has_tb = val
                .get("title_block")
                .is_some_and(|v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()));
            let texts = val
                .get("texts")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let dims = val
                .get("dims")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            format!(
                "cad_inspect ok · layout={layout} · title_block={} · texts={texts} · dims={dims}",
                if has_tb { "yes" } else { "no" }
            )
        }
        "cad_query" => {
            let total = val.get("total").and_then(Value::as_u64).unwrap_or(0);
            let returned = val.get("returned").and_then(Value::as_u64).unwrap_or(0);
            format!("cad_query ok · returned {returned} of {total}")
        }
        "cad_measure" => {
            let entities = val
                .get("total_visible_entities")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let inserts = val
                .get("total_inserts")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            format!("cad_measure ok · entities={entities} · inserts={inserts}")
        }
        _ => format!("{name} ok"),
    }
}
