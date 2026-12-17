//! Every family through the agent-facing tools (`ErasedTool::call`, the path the engine takes) on real fixtures:
//! inspect + render one file per family, a diff, converts and an edit. Set `FORMATS_LIVE_OUT=<dir>` to keep the
//! outputs (they print as `live <tool> <path>`).
#![cfg(feature = "all")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use formats_tools::{
    FileConvertTool, FileDiffTool, FileEditTool, FileFormatsTool, FileInspectTool, FileRenderTool, build_registry,
};
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{ErasedTool, SessionResources, ToolCx, ToolOutput};

fn fixture(family: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(format!("formats-{family}/tests/fixtures/{name}"))
}

struct Live {
    _tmp: Option<tempfile::TempDir>,
    root: PathBuf,
    reg: Arc<formats::Registry>,
    n: usize,
}

impl Live {
    fn new() -> Self {
        let (tmp, root) = match std::env::var_os("FORMATS_LIVE_OUT") {
            Some(d) => (None, PathBuf::from(d)),
            None => {
                let t = tempfile::tempdir().unwrap();
                let r = t.path().to_path_buf();
                (Some(t), r)
            }
        };
        std::fs::create_dir_all(&root).unwrap();
        Self { _tmp: tmp, root, reg: Arc::new(build_registry()), n: 0 }
    }

    async fn call(&mut self, tool: &dyn ErasedTool, args: Value) -> ToolOutput {
        self.n += 1;
        let cx = ToolCx {
            session: SessionId::new(),
            call_id: format!("{}-{}", tool.spec().name, self.n),
            quiet: true,
            resources: SessionResources::durable_arc(&self.root),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let out = tool.call(args.clone(), cx).await.unwrap();
        assert!(!out.is_error, "{} {args}: {}", tool.spec().name, out.content);
        for o in out.structured.as_ref().and_then(|v| v["outputs"].as_array()).into_iter().flatten() {
            let p = Path::new(o["path"].as_str().unwrap());
            assert!(p.is_file() && std::fs::metadata(p).unwrap().len() > 0, "missing output {}", p.display());
            println!("live {} {}", tool.spec().name, p.display());
        }
        out
    }
}

/// A PNG output's dimensions, read from its IHDR.
fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[..8], b"\x89PNG\r\n\x1a\n", "{} is not a PNG", p.display());
    (u32::from_be_bytes(b[16..20].try_into().unwrap()), u32::from_be_bytes(b[20..24].try_into().unwrap()))
}

#[tokio::test(flavor = "multi_thread")]
async fn every_family_inspects_and_renders() {
    let mut live = Live::new();
    let reg = live.reg.clone();
    let inspect = FileInspectTool { reg: reg.clone() };
    let render = FileRenderTool { reg: reg.clone() };
    let cases = [
        ("bim", "ifc4-wall-with-opening-and-window.ifc", "ifc"),
        ("pcf", "all-records.pcf", "pcf"),
        ("mech", "box_with_hole.step", "step"),
        ("pointcloud", "autzen.laz", "las"),
        ("gis", "ne_110m_admin_0_countries.shp", "shapefile"),
        ("diagram", "fsm.gv", "dot"),
        ("diagram", "flowchart.mmd", "mermaid"),
        ("diagram", "architecture.d2", "d2"),
        ("drawio", "test.vsdx", "vsdx"),
        ("drawio", "data_flow_1.xml", "drawio"),
        ("data", "alltypes_plain.parquet", "parquet"),
        ("firmware", "blinky.elf", "elf"),
        ("binary", "demo.dll", "binary"),
        ("netcap", "dhcp.pcap", "pcap"),
        ("can", "motohawk.dbc", "dbc"),
        ("testdata", "engine_a.mf4", "mdf"),
        ("sched", "sample.mpx", "mpx"),
        ("sched", "sample-mspdi.xml", "mspdi"),
        ("plant", "flash_separation_bfd.xml", "dexpi"),
        ("plant", "E06V01-AUD.EX01.xml", "proteus"),
        ("electronics", "ecc83-pp.kicad_pcb", "kicad_pcb"),
        // The repo's .rvt fixtures are synthetic (1x1 preview, no bodies); the family file carries a real preview.
        ("revit", "bricks.rfa", "rvt"),
        ("electronics", "ecc83-pp.kicad_sch", "kicad_sch"),
        ("firmware", "board.dts", "dts"),
        ("iges", "cube-10x10.igs", "iges"),
        ("simmesh", "bracket-4.1.msh", "gmsh"),
        ("plc", "beremiz_first_steps.xml", "plcopen"),
        ("eda", "testcase3-revc-assembly.xml", "ipc2581"),
        ("syseng", "simple_vehicle_model.sysml", "sysml"),
        ("simres", "exodus/disk_out_ref.ex2", "exodus"),
    ];
    let mut rendered = 0;
    for (family, name, want) in cases {
        let p = fixture(family, name);
        let out = live.call(&inspect, json!({"path": p})).await;
        let v = out.structured.unwrap();
        let id = v["format"].as_str().unwrap().to_owned();
        assert!(id == want || id.starts_with(want), "{name}: detected {id}, want {want}");
        assert!(!v["summary"].is_null(), "{name}: empty summary");
        let f = reg.get(&id).unwrap();
        if !f.info().ops.contains(&formats::Op::Render) {
            continue;
        }
        let out = live.call(&render, json!({"path": p})).await;
        assert!(!out.files.is_empty(), "{name}: render attached no image: {}", out.content);
        for png in &out.files {
            let (w, h) = png_size(png);
            assert!(w >= 32 && h >= 32, "{name}: tiny render {w}x{h}");
        }
        rendered += 1;
    }
    assert!(rendered >= 16, "only {rendered} renders");
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_convert_edit_and_formats() {
    let mut live = Live::new();
    let reg = live.reg.clone();

    let out = live.call(&FileFormatsTool { reg: reg.clone() }, json!({})).await;
    let n = out.structured.unwrap()["formats"].as_array().unwrap().len();
    assert!(n >= 30, "only {n} formats registered");
    let out = live.call(&FileFormatsTool { reg: reg.clone() }, json!({"format": "pcf"})).await;
    assert!(out.structured.unwrap()["args_schema"]["edit"].is_object());

    // Diff: a before/after pair the agent can hand to show{path, compare_to}.
    let a = fixture("pcf", "all-records.pcf");
    let b = fixture("pcf", "all-records-rev1.pcf");
    let out = live.call(&FileDiffTool { reg: reg.clone() }, json!({"path": a, "b": b})).await;
    let v = out.structured.unwrap();
    let before = v["compare"]["before"].as_str().expect("diff has a before/after pair");
    let after = v["compare"]["after"].as_str().unwrap();
    assert!(Path::new(before).is_file() && Path::new(after).is_file());
    assert!(out.files.len() >= 2 && out.files.len() % 2 == 0, "{:?}", out.files);

    // Converts.
    let convert = FileConvertTool { reg: reg.clone() };
    for (family, name, to) in [
        ("bim", "ifc4-wall-with-opening-and-window.ifc", "glb"),
        ("data", "alltypes_plain.parquet", "csv"),
        ("diagram", "fsm.gv", "svg"),
        ("gis", "ne_110m_admin_0_countries.shp", "geojson"),
    ] {
        let out = live.call(&convert, json!({"path": fixture(family, name), "to": to})).await;
        let v = out.structured.unwrap();
        let first = v["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{name} → {to}: no output"));
        assert!(first.ends_with(&format!(".{to}")), "{name} → {to}: {first}");
    }

    // Edit: a copy in the call's artifacts directory; the input stays byte-identical.
    let src = fixture("pcf", "all-records.pcf");
    let original = std::fs::read(&src).unwrap();
    let out = live
        .call(
            &FileEditTool { reg: reg.clone() },
            json!({"path": src, "args": {"where": {"type": "VALVE", "item_code": "VLV-GATE-100"}, "set": {"TAG": "XV-2001"}}}),
        )
        .await;
    assert_eq!(std::fs::read(&src).unwrap(), original, "file_edit touched its input");
    let v = out.structured.unwrap();
    let edited = PathBuf::from(v["outputs"][0]["path"].as_str().unwrap());
    assert!(edited.starts_with(&live.root), "{}", edited.display());
    assert!(std::fs::read_to_string(&edited).unwrap().contains("XV-2001"));
}
