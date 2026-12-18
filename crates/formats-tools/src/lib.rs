//! Engine plugin exposing the engineering file-format registry (`formats`) as tools: `file_formats` lists what
//! is registered (and each op's args schema), `file_inspect` / `file_query` / `file_render` / `file_convert` /
//! `file_diff` run a read-only op, `file_edit` writes an edited copy. Every op runs on a blocking thread under a
//! deadline and writes its outputs under `<data_dir>/artifacts/formats/<session>/`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use formats::{Ctx, FmtError, Format, Op, OpResult, OutputKind, Registry};
use kameo::actor::ActorRef;
use runtime::Runtime;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tools::{RegisterPrompt, RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

#[cfg(feature = "formats-office")]
pub mod office;

/// Default per-call deadline.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Largest `timeout_secs` a call may ask for.
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Image outputs attached to a render/diff result for the model to look at.
const MAX_ATTACHED_IMAGES: usize = 4;

/// The registry with every family compiled into this build.
pub fn build_registry() -> Registry {
    #[allow(unused_mut)]
    let mut reg = Registry::new();
    #[cfg(feature = "formats-archive")]
    formats_archive::register(&mut reg);
    #[cfg(feature = "formats-bim")]
    formats_bim::register(&mut reg);
    #[cfg(feature = "formats-crypto")]
    formats_crypto::register(&mut reg);
    #[cfg(feature = "formats-binary")]
    formats_binary::register(&mut reg);
    #[cfg(feature = "formats-pcf")]
    formats_pcf::register(&mut reg);
    #[cfg(feature = "formats-photo")]
    formats_photo::register(&mut reg);
    #[cfg(feature = "formats-mech")]
    formats_mech::register(&mut reg);
    #[cfg(feature = "formats-media")]
    formats_media::register(&mut reg);
    #[cfg(feature = "formats-misc")]
    formats_misc::register(&mut reg);
    #[cfg(feature = "formats-ml")]
    formats_ml::register(&mut reg);
    #[cfg(feature = "formats-pointcloud")]
    formats_pointcloud::register(&mut reg);
    #[cfg(feature = "formats-gis")]
    formats_gis::register(&mut reg);
    #[cfg(feature = "formats-diagram")]
    formats_diagram::register(&mut reg);
    #[cfg(feature = "formats-drawio")]
    formats_drawio::register(&mut reg);
    #[cfg(feature = "formats-data")]
    formats_data::register(&mut reg);
    #[cfg(feature = "formats-firmware")]
    formats_firmware::register(&mut reg);
    #[cfg(feature = "formats-netcap")]
    formats_netcap::register(&mut reg);
    #[cfg(feature = "formats-can")]
    formats_can::register(&mut reg);
    #[cfg(feature = "formats-codecs")]
    formats_codecs::register(&mut reg);
    #[cfg(feature = "formats-testdata")]
    formats_testdata::register(&mut reg);
    #[cfg(feature = "formats-sched")]
    formats_sched::register(&mut reg);
    #[cfg(feature = "formats-plant")]
    formats_plant::register(&mut reg);
    #[cfg(feature = "formats-electronics")]
    formats_electronics::register(&mut reg);
    #[cfg(feature = "formats-revit")]
    formats_revit::register(&mut reg);
    #[cfg(feature = "formats-iges")]
    formats_iges::register(&mut reg);
    #[cfg(feature = "formats-image")]
    formats_image::register(&mut reg);
    #[cfg(feature = "formats-simmesh")]
    formats_simmesh::register(&mut reg);
    #[cfg(feature = "formats-plc")]
    formats_plc::register(&mut reg);
    #[cfg(feature = "formats-eda")]
    formats_eda::register(&mut reg);
    #[cfg(feature = "formats-syseng")]
    formats_syseng::register(&mut reg);
    #[cfg(feature = "formats-simres")]
    formats_simres::register(&mut reg);
    #[cfg(feature = "formats-office")]
    formats_office::register(&mut reg);
    #[cfg(feature = "formats-msmisc")]
    formats_msmisc::register(&mut reg);
    reg
}

/// The process-wide registry (built on first use).
pub fn registry() -> Arc<Registry> {
    static REG: LazyLock<Arc<Registry>> = LazyLock::new(|| Arc::new(build_registry()));
    REG.clone()
}

fn prompt(reg: &Registry) -> String {
    let mut ids: Vec<&str> = reg.list().iter().map(|i| i.id).collect();
    ids.sort_unstable();
    #[allow(unused_mut)]
    let mut text = format!(
        "Engineering and data files ({}) are read natively with file_inspect (structure, counts, metadata), \
         file_query (rows/elements matching args), file_render (PNG/SVG views), file_convert (to another format), \
         file_diff (two versions: summary plus before/after visuals) and file_edit (writes an edited copy). \
         Call file_formats with `format` for an op's args schema before passing `args`. Show rendered images to the \
         user with show{{path}}; for a diff, show{{path: <after>, compare_to: <before>}}.",
        ids.join(", ")
    );
    #[cfg(feature = "formats-office")]
    text.push_str(
        " New Excel/Word/PowerPoint files: office_create{kind: xlsx|docx|pptx, spec} (an empty spec returns its \
         schema; output lands under the session's artifacts unless `path` is given); change existing ones with \
         file_edit{args: {ops: [...]}} (replace, fill {{key}}, append, set cells, add/remove slides).",
    );
    #[cfg(feature = "formats-msmisc")]
    text.push_str(
        " Outlook .msg converts to .eml/md (attachments are written next to the output); a password-protected \
         Access database takes args.password.",
    );
    text
}

/// Register the tools and the prompt paragraph on `reg` (nothing when no format is compiled in).
pub async fn register_on(reg: &ActorRef<ToolRegistry>, formats: Arc<Registry>) {
    if formats.is_empty() {
        tracing::debug!("formats: no file formats compiled in; file_* tools not registered");
        return;
    }
    let text = prompt(&formats);
    let _ = reg
        .ask(RegisterTool(Arc::new(FileFormatsTool {
            reg: formats.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(FileInspectTool {
            reg: formats.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(FileQueryTool {
            reg: formats.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(FileRenderTool {
            reg: formats.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(FileConvertTool {
            reg: formats.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(FileDiffTool {
            reg: formats.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(FileEditTool { reg: formats })))
        .await;
    #[cfg(feature = "formats-office")]
    let _ = reg
        .ask(RegisterTool(Arc::new(office::OfficeCreateTool)))
        .await;
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "formats",
            text,
        })
        .await;
}

/// Engine plugin registering the file-format tools.
pub struct FormatsPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for FormatsPlugin {
    fn name(&self) -> &'static str {
        "formats"
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let formats = registry();
        if !formats.is_empty() {
            tools::fs::set_binary_inspector(Arc::new(ReadFileInspector(formats.clone())));
        }
        if let Some(source) = RegistryText::new(formats) {
            tools::docsearch::register_source(Arc::new(source));
        }
        let rt = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt.lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR).await {
                register_on(&reg, registry()).await;
            }
        });
        Ok(())
    }
}

/// Deadline of the inspect `read_file` runs on a binary.
const READ_INSPECT_SECS: u64 = 30;

/// `read_file` on a binary: the detected format's `inspect`, its summary as pretty JSON (capped), so a model
/// that never calls `file_inspect` still sees what the file is.
pub struct ReadFileInspector(pub Arc<Registry>);

impl tools::fs::BinaryInspector for ReadFileInspector {
    fn inspect(&self, path: &Path, out_dir: &Path) -> Option<Result<(String, String), String>> {
        let f = self.0.detect(path).ok()?;
        let info = f.info();
        let run = || -> Result<String, FmtError> {
            std::fs::create_dir_all(out_dir)?;
            let ctx = Ctx {
                out_dir: out_dir.to_path_buf(),
                deadline: Instant::now() + Duration::from_secs(READ_INSPECT_SECS),
                max_rows: 100,
                max_text: 32 * 1024,
            };
            let r = f.inspect(&ctx, path, &json!({}))?;
            let mut text = serde_json::to_string_pretty(&r.summary).unwrap_or_default();
            if ctx.cap_text(&mut text) || r.truncated {
                text.push_str("\n… (summary capped; call file_inspect for more)");
            }
            Ok(text)
        };
        Some(
            run()
                .map(|t| (format!("{} ({})", info.name, info.id), t))
                .map_err(|e| e.to_string()),
        )
    }

    fn format_id(&self, path: &Path) -> Option<String> {
        self.0.detect(path).ok().map(|f| f.info().id.to_owned())
    }
}

/// `grep`'s document mode over the formats that implement `text` (spreadsheet cells, SQLite rows, subtitle
/// cues, …): a file is claimed when such a format lists its extension and sniffs its head.
pub struct RegistryText {
    reg: Arc<Registry>,
    exts: std::collections::HashSet<&'static str>,
}

impl RegistryText {
    /// `None` when no registered format implements `text`.
    pub fn new(reg: Arc<Registry>) -> Option<Self> {
        let exts: std::collections::HashSet<&'static str> = reg
            .iter()
            .filter(|f| f.has_text())
            .flat_map(|f| f.info().extensions.iter().copied())
            .collect();
        (!exts.is_empty()).then_some(Self { reg, exts })
    }

    /// The text format reading a file with extension `ext` and head `head`: the best sniff wins.
    fn pick(&self, ext: &str, head: &[u8]) -> Option<&dyn Format> {
        if !self.exts.contains(ext) {
            return None;
        }
        let probe = PathBuf::from(format!("file.{ext}"));
        self.reg
            .iter()
            .filter(|f| f.has_text() && f.info().extensions.contains(&ext))
            .map(|f| (f.sniff(&probe, head), f))
            .filter(|(s, _)| *s > 0)
            .max_by_key(|(s, _)| *s)
            .map(|(_, f)| f)
    }
}

impl tools::docsearch::TextSource for RegistryText {
    fn claims(&self, ext: &str, head: &[u8]) -> bool {
        self.pick(ext, head).is_some()
    }

    fn extract(
        &self,
        path: &Path,
        deadline: Instant,
        max_text: usize,
    ) -> Result<Vec<tools::docsearch::Unit>, tools::docsearch::Skip> {
        use tools::docsearch::{Skip, Unit};
        let ext = formats::ext_of(path);
        let head = formats::read_head(path).map_err(|_| Skip::Unreadable)?;
        let f = self.pick(&ext, &head).ok_or(Skip::Unsupported)?;
        let ctx = Ctx {
            out_dir: std::env::temp_dir().join("theuth-grep-text"),
            deadline,
            max_rows: Ctx::DEFAULT_MAX_ROWS,
            max_text,
        };
        match f.text(&ctx, path) {
            Ok(units) => Ok(units
                .into_iter()
                .map(|u| Unit {
                    loc: u.loc,
                    text: u.text,
                    numbered: u.numbered,
                })
                .collect()),
            Err(FmtError::Unsupported(_)) => Err(Skip::Unsupported),
            Err(FmtError::Encrypted(_)) => Err(Skip::Encrypted),
            Err(FmtError::TooLarge(_)) => Err(Skip::TooLarge),
            Err(FmtError::Timeout) => Err(Skip::TimedOut),
            Err(_) => Err(Skip::Unreadable),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Arguments

/// `file_formats` arguments.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FileFormatsArgs {
    /// A format id (e.g. "ifc", "las", "drawio"): returns that format with the JSON Schema of each op's `args`.
    #[serde(default)]
    pub format: Option<String>,
    /// Only formats of this family ("bim", "piping", "mech", "pointcloud", "gis", "diagram", "data", "firmware",
    /// "network", "vehicle", "test", "plant", "electronics", "simulation", "industrial", "systems", "office").
    #[serde(default)]
    pub family: Option<String>,
}

/// Arguments shared by every `file_*` op tool.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FileOpArgs {
    /// Absolute path of the file.
    pub path: PathBuf,
    /// Format id to use instead of detecting it from the extension and content (see file_formats).
    #[serde(default)]
    pub format: Option<String>,
    /// Op-specific arguments; their JSON Schema is in file_formats{format}.
    #[serde(default)]
    pub args: Option<Value>,
    /// Cap on rows/elements listed in the summary (default 500).
    #[serde(default)]
    pub max_rows: Option<usize>,
    /// Deadline in seconds (default 120, at most 600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// `file_convert` arguments.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FileConvertArgs {
    #[serde(flatten)]
    #[allow(missing_docs)]
    pub common: FileOpArgs,
    /// Target format: an extension listed in the format's `convert_to` (e.g. "svg", "png", "csv", "glb", "geojson").
    pub to: String,
}

/// `file_diff` arguments.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FileDiffArgs {
    #[serde(flatten)]
    #[allow(missing_docs)]
    pub common: FileOpArgs,
    /// Absolute path of the second ("after") file; `path` is the "before" one.
    pub b: PathBuf,
}

/// `file_edit` arguments.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FileEditArgs {
    #[serde(flatten)]
    #[allow(missing_docs)]
    pub common: FileOpArgs,
    /// Absolute path to write the edited copy to (default `<stem>.edited.<ext>` in this call's artifacts directory).
    /// Must not be the input itself unless `in_place` is set.
    #[serde(default)]
    pub out: Option<PathBuf>,
    /// Overwrite the input itself instead of writing a copy (destructive: asks for approval).
    #[serde(default)]
    pub in_place: bool,
}

/// Per-call risk of an op tool's arguments: only `file_edit{in_place: true}` escalates (to destructive).
trait CallRisk {
    /// Whether [`CallRisk::call_risk`] reads the arguments.
    const PER_CALL: bool = false;
    fn call_risk(&self, base: Risk) -> Risk {
        base
    }
}
impl CallRisk for FileOpArgs {}
impl CallRisk for FileConvertArgs {}
impl CallRisk for FileDiffArgs {}
impl CallRisk for FileEditArgs {
    const PER_CALL: bool = true;
    fn call_risk(&self, base: Risk) -> Risk {
        if self.in_place {
            Risk::Destructive
        } else {
            base
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// file_formats

/// `file_formats`: what the registry holds.
pub struct FileFormatsTool {
    /// The registry the tool lists.
    pub reg: Arc<Registry>,
}

fn info_json(f: &dyn Format) -> Value {
    let i = f.info();
    json!({
        "id": i.id, "name": i.name, "family": i.family, "extensions": i.extensions,
        "used_for": i.used_for, "ops": i.ops, "convert_to": i.convert_to,
    })
}

#[async_trait::async_trait]
impl Tool for FileFormatsTool {
    const NAME: &'static str = "file_formats";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FileFormatsArgs;

    fn description(&self) -> String {
        "List the engineering/data file formats the file_* tools read natively: id, name, family, extensions, \
         what each is used for, the ops it supports (inspect, query, render, convert, diff, edit) and its convert \
         targets. Pass `format` to get the JSON Schema of each op's `args` for that format before calling \
         file_query/file_render/file_convert/file_diff/file_edit with `args`. New Word/Excel/PowerPoint files are \
         made with office_create (when registered), not with file_edit."
            .to_owned()
    }

    async fn call(&self, a: FileFormatsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if let Some(id) = a.format.as_deref().filter(|s| !s.trim().is_empty()) {
            let Some(f) = self.reg.get(id) else {
                let ids: Vec<&str> = self.reg.list().iter().map(|i| i.id).collect();
                return Ok(ToolOutput::err(format!(
                    "unknown format {id:?}; registered: {}",
                    ids.join(", ")
                )));
            };
            let mut v = info_json(f);
            let schemas: serde_json::Map<String, Value> = f
                .info()
                .ops
                .iter()
                .map(|op| (op.as_str().to_owned(), f.args_schema(*op)))
                .collect();
            v["args_schema"] = Value::Object(schemas);
            return Ok(structured_out(v));
        }
        let fam = a
            .family
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let list: Vec<Value> = self
            .reg
            .iter()
            .filter(|f| fam.as_deref().is_none_or(|x| f.info().family == x))
            .map(info_json)
            .collect();
        Ok(structured_out(json!({ "formats": list })))
    }
}

fn structured_out(v: Value) -> ToolOutput {
    ToolOutput {
        structured: Some(v.clone()),
        ..ToolOutput::ok(v.to_string())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The op tools

/// One op request, after the per-tool arguments are unpacked.
struct Request {
    op: Op,
    tool: &'static str,
    common: FileOpArgs,
    to: Option<String>,
    b: Option<PathBuf>,
}

macro_rules! op_tool {
    ($ty:ident, $name:literal, $risk:expr, $args:ty, $desc:expr, |$a:ident| $req:expr) => {
        #[doc = concat!("The `", $name, "` tool.")]
        pub struct $ty {
            /// The registry the tool dispatches to.
            pub reg: Arc<Registry>,
        }

        #[async_trait::async_trait]
        impl Tool for $ty {
            const NAME: &'static str = $name;
            const RISK: Risk = $risk;
            const RETURNS: &'static str = "dict";
            // A `{{secret:NAME}}` placeholder (a PFX password in `args`) is credential use: the gate raises the call to
            // Ask and the registry expands it just before `call`; outputs are scrubbed.
            const CONSUMES_SECRETS: bool = true;
            type Args = $args;
            const RISK_PER_CALL: bool = <$args as CallRisk>::PER_CALL;

            fn risk_for(&self, _session: runtime::SessionId, args: &$args) -> Risk {
                args.call_risk(Self::RISK)
            }

            fn description(&self) -> String {
                $desc.to_owned()
            }

            async fn call(&self, $a: $args, cx: ToolCx) -> anyhow::Result<ToolOutput> {
                let req: Request = $req;
                Ok(run(self.reg.clone(), req, &cx).await)
            }
        }
    };
}

const COMMON_DESC: &str = " Args: `path` (absolute), `format` (id override; default detected), `args` (op-specific \
     object; call file_formats{format} for its schema), `max_rows`, `timeout_secs` (default 120, max 600). Returns \
     {format, op, summary, outputs:[{path, kind, mime, role}], truncated}.";

op_tool!(
    FileInspectTool,
    "file_inspect",
    Risk::ReadOnly,
    FileOpArgs,
    format!(
        "Inspect an engineering or data file natively (IFC, Revit, STEP, glTF, LAS/LAZ, E57, shapefile/GeoPackage, \
         drawio, Visio, parquet, HDF5, Zarr directories, ELF/HEX, pcap, CAN DBC/BLF, MDF/TDMS, MS Project/P6, DEXPI, \
         KiCad/Gerber, …; file_formats lists them): structure, schema, counts, units, bounds, metadata.{COMMON_DESC}"
    ),
    |a| Request {
        op: Op::Inspect,
        tool: "file_inspect",
        common: a,
        to: None,
        b: None
    }
);

op_tool!(
    FileQueryTool,
    "file_query",
    Risk::ReadOnly,
    FileOpArgs,
    format!(
        "Query the contents of an engineering or data file: elements, rows, features or records matching the \
         format's query `args` (filters, selections, properties).{COMMON_DESC}"
    ),
    |a| Request {
        op: Op::Query,
        tool: "file_query",
        common: a,
        to: None,
        b: None
    }
);

op_tool!(
    FileRenderTool,
    "file_render",
    Risk::ReadOnly,
    FileOpArgs,
    format!(
        "Render an engineering or data file to images (PNG/SVG: 3D views, plans, diagrams, charts). Show the image \
         outputs to the user with show{{path}}.{COMMON_DESC}"
    ),
    |a| Request {
        op: Op::Render,
        tool: "file_render",
        common: a,
        to: None,
        b: None
    }
);

op_tool!(
    FileConvertTool,
    "file_convert",
    Risk::ReadOnly,
    FileConvertArgs,
    format!(
        "Convert an engineering or data file to another format (`to`: one of the format's convert_to, e.g. svg, png, \
         csv, glb, geojson). The converted file is written under the artifacts directory; the input is not touched. \
         Show image outputs with show{{path}}.{COMMON_DESC}"
    ),
    |a| Request {
        op: Op::Convert,
        tool: "file_convert",
        to: Some(a.to),
        b: None,
        common: a.common
    }
);

op_tool!(
    FileDiffTool,
    "file_diff",
    Risk::ReadOnly,
    FileDiffArgs,
    format!(
        "Compare two versions of an engineering or data file (`path` = before, `b` = after): the summary lists added, \
         removed and changed elements; visual formats also return two images with role \"before\" and \"after\": show \
         them as a pair with show{{path: <after>, compare_to: <before>}}.{COMMON_DESC}"
    ),
    |a| Request {
        op: Op::Diff,
        tool: "file_diff",
        b: Some(a.b),
        to: None,
        common: a.common
    }
);

op_tool!(
    FileEditTool,
    "file_edit",
    Risk::Mutating,
    FileEditArgs,
    format!(
        "Edit an engineering or data file per the format's edit `args`. Writes an edited copy (`out`, default \
         <stem>.edited.<ext> in this call's artifacts directory) and names it in the result; the original is only \
         overwritten with `in_place: true` (destructive: needs approval).{COMMON_DESC}"
    ),
    |a| {
        let mut common = a.common;
        let mut args = match common.args.take() {
            Some(Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        if let Some(out) = a.out {
            args.insert(
                "out".into(),
                Value::String(out.to_string_lossy().into_owned()),
            );
        }
        if a.in_place {
            args.insert("in_place".into(), Value::Bool(true));
        } else {
            args.remove("in_place");
        }
        common.args = Some(Value::Object(args));
        Request {
            op: Op::Edit,
            tool: "file_edit",
            common,
            to: None,
            b: None,
        }
    }
);

/// What the blocking worker returns.
struct Done {
    format: &'static str,
    result: OpResult,
}

/// Run one op: resolve the format, make the output dir, call the op on a blocking thread under the deadline.
async fn run(reg: Arc<Registry>, req: Request, cx: &ToolCx) -> ToolOutput {
    let tool = req.tool;
    let path = req.common.path.clone();
    if !path.is_absolute() {
        return ToolOutput::err(format!(
            "{tool}: `path` must be absolute, got {}",
            path.display()
        ));
    }
    if let Some(b) = req.b.as_ref().filter(|b| !b.is_absolute()) {
        return ToolOutput::err(format!("{tool}: `b` must be absolute, got {}", b.display()));
    }
    let secs = req
        .common
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS);
    let timeout = Duration::from_secs(secs);
    // One directory per call, so outputs of concurrent or repeated calls never collide.
    let call: String = cx
        .call_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let call = if call.is_empty() {
        format!("call-{}", std::process::id())
    } else {
        call
    };
    let out_dir = cx
        .resources
        .dir("artifacts")
        .join("formats")
        .join(cx.session.to_string())
        .join(call);
    let max_rows = req
        .common
        .max_rows
        .unwrap_or(Ctx::DEFAULT_MAX_ROWS)
        .clamp(1, 100_000);
    let mut req = req;
    if req.op == Op::Edit {
        let args = req.common.args.get_or_insert_with(|| json!({}));
        let in_place = args.get("in_place").and_then(Value::as_bool) == Some(true);
        let out = args
            .get("out")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        match out {
            Some(o) if !o.is_absolute() => {
                return ToolOutput::err(format!(
                    "{tool}: `out` must be absolute, got {}",
                    o.display()
                ));
            }
            Some(o) if !in_place && same_file(&o, &path) => {
                return ToolOutput::err(format!(
                    "{tool}: `out` is the input {} itself; pass in_place: true to overwrite it, or another `out`",
                    path.display()
                ));
            }
            Some(_) => {}
            None if in_place => {}
            None => {
                let target = formats::edit_target(&path, &Value::Null);
                let name = target
                    .file_name()
                    .map(|n| n.to_owned())
                    .unwrap_or_else(|| "edited".into());
                args["out"] = Value::String(out_dir.join(name).to_string_lossy().into_owned());
            }
        }
    }

    let worker_dir = out_dir.clone();
    let task = tokio::task::spawn_blocking(
        move || -> Result<Done, (Option<&'static str>, FmtError)> {
            std::fs::create_dir_all(&worker_dir).map_err(|e| (None, e.into()))?;
            let ctx = Ctx {
                out_dir: worker_dir,
                deadline: Instant::now() + timeout,
                max_rows,
                max_text: Ctx::DEFAULT_MAX_TEXT,
            };
            let fmt: &dyn Format = match req
                .common
                .format
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                Some(id) => reg.get(id).ok_or_else(|| {
                    let ids: Vec<&str> = reg.list().iter().map(|i| i.id).collect();
                    (
                        None,
                        FmtError::Args(format!(
                            "unknown format {id:?}; registered: {}",
                            ids.join(", ")
                        )),
                    )
                })?,
                None => {
                    if !req.common.path.exists() {
                        return Err((
                            None,
                            FmtError::Args(format!("no such file: {}", req.common.path.display())),
                        ));
                    }
                    reg.detect(&req.common.path).map_err(|e| (None, e))?
                }
            };
            let id = fmt.info().id;
            let args = req.common.args.clone().unwrap_or_else(|| json!({}));
            let p = req.common.path.as_path();
            let before = (req.op == Op::Edit
                && args.get("in_place").and_then(Value::as_bool) != Some(true))
            .then(|| stamp(p))
            .flatten();
            let r = match req.op {
                Op::Inspect => fmt.inspect(&ctx, p, &args),
                Op::Query => fmt.query(&ctx, p, &args),
                Op::Render => fmt.render(&ctx, p, &args),
                Op::Convert => fmt.convert(&ctx, p, req.to.as_deref().unwrap_or_default(), &args),
                Op::Diff => fmt.diff(&ctx, p, req.b.as_deref().unwrap_or(p), &args),
                Op::Edit => fmt.edit(&ctx, p, &args),
            };
            if before.is_some() && stamp(p) != before {
                return Err((
                    Some(id),
                    FmtError::Other(format!(
                        "format {id} modified the input {} although in_place was not set; restore it from version control",
                        p.display()
                    )),
                ));
            }
            r.map(|result| Done { format: id, result })
                .map_err(|e| (Some(id), e))
        },
    );

    let outcome = match tokio::time::timeout(timeout + Duration::from_secs(5), task).await {
        Err(_) => Err((None, FmtError::Timeout)),
        Ok(Err(join)) => {
            let msg = if join.is_panic() {
                let p = join.into_panic();
                p.downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into())
            } else {
                "worker cancelled".into()
            };
            Err((
                None,
                FmtError::Other(format!("the format reader crashed: {msg}")),
            ))
        }
        Ok(Ok(r)) => r,
    };

    let cleanup = || {
        // Drop the per-call output dir (and the session dir above it) while nothing was ever written there.
        if std::fs::remove_dir(&out_dir).is_ok()
            && let Some(session_dir) = out_dir.parent()
        {
            let _ = std::fs::remove_dir(session_dir);
        }
    };
    match outcome {
        Ok(Done { format, result }) => {
            cleanup();
            ok_output(tool, req.op, format, result)
        }
        Err((format, e)) => {
            cleanup();
            ToolOutput::err(error_message(
                tool,
                req.op,
                &reg_hint(format),
                &path,
                &e,
                secs,
            ))
        }
    }
}

/// Size and mtime, to notice an `edit` that touched its input.
fn stamp(p: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Whether `a` and `b` name the same file (lexically, or after resolving symlinks when both exist).
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

fn reg_hint(format: Option<&'static str>) -> String {
    format.map(|f| format!(" (format {f})")).unwrap_or_default()
}

fn error_message(tool: &str, op: Op, fmt: &str, path: &Path, e: &FmtError, secs: u64) -> String {
    let p = path.display();
    match e {
        FmtError::Unsupported(what) => format!(
            "{tool} {p}{fmt}: unsupported: {what}. Call file_formats to see which ops and convert targets each format supports."
        ),
        FmtError::Args(m) => format!(
            "{tool} {p}{fmt}: bad arguments: {m}. Call file_formats{{format}} for the `args` schema of {}.",
            op.as_str()
        ),
        FmtError::Parse(m) => format!("{tool} {p}{fmt}: the file could not be parsed: {m}"),
        FmtError::TooLarge(m) => format!(
            "{tool} {p}{fmt}: too large: {m}. Narrow the request with `args` (a subset, a lower resolution)."
        ),
        FmtError::Encrypted(m) => format!("{tool} {p}{fmt}: encrypted: {m}"),
        FmtError::Timeout => format!(
            "{tool} {p}{fmt}: timed out after {secs} s. Pass a larger timeout_secs (max {MAX_TIMEOUT_SECS}) or narrow the request with `args`."
        ),
        FmtError::Io(io) => format!("{tool} {p}{fmt}: {io}"),
        FmtError::Other(m) => format!("{tool} {p}{fmt}: {m}"),
    }
}

fn ok_output(tool: &str, op: Op, format: &'static str, r: OpResult) -> ToolOutput {
    let outputs: Vec<Value> = r
        .outputs
        .iter()
        .map(|o| json!({"path": o.path, "kind": o.kind, "mime": o.mime, "role": o.role}))
        .collect();
    let mut v = json!({
        "format": format,
        "op": op,
        "summary": r.summary,
        "outputs": outputs,
        "truncated": r.truncated,
    });
    let images: Vec<&formats::Output> = r
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Image)
        .collect();
    let role = |name: &str| {
        r.outputs
            .iter()
            .find(|o| o.role.as_deref() == Some(name))
            .map(|o| o.path.display().to_string())
    };
    let pair = (op == Op::Diff)
        .then(|| role("before").zip(role("after")))
        .flatten();
    if let Some((b, a)) = &pair {
        v["compare"] = json!({"before": b, "after": a, "show_args": {"path": a, "compare_to": b}});
    }
    let mut content = v.to_string();
    if let Some((b, a)) = &pair {
        content.push_str(&format!(
            "\nShow the change: show{{path: \"{a}\", compare_to: \"{b}\"}}"
        ));
    } else if !images.is_empty() || r.outputs.iter().any(|o| o.kind == OutputKind::Svg) {
        content.push_str("\nShow image outputs to the user with show{path}.");
    }
    if r.truncated {
        content.push_str(&format!(
            "\nThe summary was truncated; raise max_rows or narrow `args` ({tool})."
        ));
    }
    let files: Vec<PathBuf> = if matches!(op, Op::Render | Op::Diff) {
        images
            .iter()
            .take(MAX_ATTACHED_IMAGES)
            .map(|o| o.path.clone())
            .collect()
    } else {
        Vec::new()
    };
    ToolOutput {
        content,
        is_error: false,
        structured: Some(v),
        files,
    }
}

#[cfg(test)]
mod tests;
