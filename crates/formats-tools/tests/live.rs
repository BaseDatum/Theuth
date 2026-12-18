//! Every family through the agent-facing tools (`ErasedTool::call`, the path the engine takes) on real fixtures:
//! inspect + render one file per family, a diff, converts and an edit. Set `FORMATS_LIVE_OUT=<dir>` to keep the
//! outputs (they print as `live <tool> <path>`).
#![cfg(feature = "all")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use formats_tools::{
    FileConvertTool, FileDiffTool, FileEditTool, FileFormatsTool, FileInspectTool, FileRenderTool,
    build_registry,
};
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{ErasedTool, SessionResources, ToolCx, ToolOutput};

fn fixture(family: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(format!("formats-{family}/tests/fixtures/{name}"))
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
        Self {
            _tmp: tmp,
            root,
            reg: Arc::new(build_registry()),
            n: 0,
        }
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
        assert!(
            !out.is_error,
            "{} {args}: {}",
            tool.spec().name,
            out.content
        );
        for o in out
            .structured
            .as_ref()
            .and_then(|v| v["outputs"].as_array())
            .into_iter()
            .flatten()
        {
            let p = Path::new(o["path"].as_str().unwrap());
            assert!(
                p.is_file() && std::fs::metadata(p).unwrap().len() > 0,
                "missing output {}",
                p.display()
            );
            println!("live {} {}", tool.spec().name, p.display());
        }
        out
    }
}

/// A PNG output's dimensions, read from its IHDR.
fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(
        &b[..8],
        b"\x89PNG\r\n\x1a\n",
        "{} is not a PNG",
        p.display()
    );
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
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
        assert!(
            id == want || id.starts_with(want),
            "{name}: detected {id}, want {want}"
        );
        assert!(!v["summary"].is_null(), "{name}: empty summary");
        let f = reg.get(&id).unwrap();
        if !f.info().ops.contains(&formats::Op::Render) {
            continue;
        }
        let out = live.call(&render, json!({"path": p})).await;
        assert!(
            !out.files.is_empty(),
            "{name}: render attached no image: {}",
            out.content
        );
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

    let out = live
        .call(&FileFormatsTool { reg: reg.clone() }, json!({}))
        .await;
    let n = out.structured.unwrap()["formats"].as_array().unwrap().len();
    assert!(n >= 30, "only {n} formats registered");
    let out = live
        .call(
            &FileFormatsTool { reg: reg.clone() },
            json!({"format": "pcf"}),
        )
        .await;
    assert!(out.structured.unwrap()["args_schema"]["edit"].is_object());

    // Diff: a before/after pair the agent can hand to show{path, compare_to}.
    let a = fixture("pcf", "all-records.pcf");
    let b = fixture("pcf", "all-records-rev1.pcf");
    let out = live
        .call(
            &FileDiffTool { reg: reg.clone() },
            json!({"path": a, "b": b}),
        )
        .await;
    let v = out.structured.unwrap();
    let before = v["compare"]["before"]
        .as_str()
        .expect("diff has a before/after pair");
    let after = v["compare"]["after"].as_str().unwrap();
    assert!(Path::new(before).is_file() && Path::new(after).is_file());
    assert!(
        out.files.len() >= 2 && out.files.len() % 2 == 0,
        "{:?}",
        out.files
    );

    // Converts.
    let convert = FileConvertTool { reg: reg.clone() };
    for (family, name, to) in [
        ("bim", "ifc4-wall-with-opening-and-window.ifc", "glb"),
        ("data", "alltypes_plain.parquet", "csv"),
        ("diagram", "fsm.gv", "svg"),
        ("gis", "ne_110m_admin_0_countries.shp", "geojson"),
    ] {
        let out = live
            .call(&convert, json!({"path": fixture(family, name), "to": to}))
            .await;
        let v = out.structured.unwrap();
        let first = v["outputs"][0]["path"]
            .as_str()
            .unwrap_or_else(|| panic!("{name} → {to}: no output"));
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
    assert_eq!(
        std::fs::read(&src).unwrap(),
        original,
        "file_edit touched its input"
    );
    let v = out.structured.unwrap();
    let edited = PathBuf::from(v["outputs"][0]["path"].as_str().unwrap());
    assert!(edited.starts_with(&live.root), "{}", edited.display());
    assert!(
        std::fs::read_to_string(&edited)
            .unwrap()
            .contains("XV-2001")
    );
}

fn crate_fixture(krate: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(krate)
        .join("tests/fixtures")
        .join(name)
}

/// A little-endian TIFF with one 1×1 8-bit grey strip and `extra` IFD entries (tag, type, count, value).
fn tiny_tiff(extra: &[(u16, u16, u32, u32)]) -> Vec<u8> {
    let mut entries: Vec<(u16, u16, u32, u32)> = vec![
        (256, 3, 1, 1),
        (257, 3, 1, 1),
        (258, 3, 1, 8),
        (259, 3, 1, 1),
        (262, 3, 1, 1),
        (273, 4, 1, 0), // strip offset, patched below
        (277, 3, 1, 1),
        (278, 3, 1, 1),
        (279, 4, 1, 1),
    ];
    entries.extend_from_slice(extra);
    entries.sort_by_key(|e| e.0);
    let ifd_len = 2 + entries.len() * 12 + 4;
    let strip = (8 + ifd_len) as u32;
    let mut b = b"II*\0\x08\0\0\0".to_vec();
    b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, ty, count, value) in entries {
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&ty.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        let v = if tag == 273 { strip } else { value };
        if ty == 3 && count == 1 {
            b.extend_from_slice(&(v as u16).to_le_bytes());
            b.extend_from_slice(&[0, 0]);
        } else {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
    b.extend_from_slice(&[0; 4]);
    b.push(0x80);
    b
}

/// A 2×2 24-bit BMP.
fn tiny_bmp() -> Vec<u8> {
    let mut b = b"BM".to_vec();
    b.extend_from_slice(&(14u32 + 40 + 16).to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&2i32.to_le_bytes());
    b.extend_from_slice(&2i32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0; 24]);
    for _ in 0..2 {
        b.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
    }
    b
}

/// What `read_file` should return for a lane's file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Read {
    /// A decoded picture.
    Picture,
    /// An archive member listing.
    Listing,
    /// The detected format's inspect summary (the binary guard).
    Inspect,
    /// Plain text (a text format).
    Text,
    /// Not read (a synthetic header-only file that does not decode).
    Skip,
}

/// One file per Tern-parity lane: detected by content as the right format (RAW before plain TIFF, GeoTIFF with its
/// tags, mesh PLY over point-cloud PLY when it has faces, `binary` for a shared ELF and firmware `elf` for a static
/// one, zip-based formats over `archive`), inspected through file_inspect, and read through `read_file`, whose
/// binary guard returns the registry's inspect summary.
#[tokio::test(flavor = "multi_thread")]
async fn tern_lanes_detect_inspect_and_read() {
    use Read::{Inspect, Listing, Picture, Skip, Text};
    let mut live = Live::new();
    let reg = live.reg.clone();
    tools::fs::set_binary_inspector(Arc::new(formats_tools::ReadFileInspector(reg.clone())));
    let scratch = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let p = scratch.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    };
    // DNGVersion (0xC612) makes a TIFF a camera RAW.
    let dng = write("photo.dng", &tiny_tiff(&[(0xC612, 1, 4, 0x0000_0401)]));
    let tif = write("scan.tif", &tiny_tiff(&[]));
    let bmp = write("icon.bmp", &tiny_bmp());
    let cbor = write("doc.cbor", b"\xa2\x61a\x01\x61b\x82\x02\x03");
    let cloud = write(
        "cloud.ply",
        b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nend_header\n0 0 0\n1 0 0\n0 1 0\n",
    );
    let cases: Vec<(PathBuf, &str, Read)> = vec![
        (
            crate_fixture("formats-ml", "tiny.safetensors"),
            "safetensors",
            Inspect,
        ),
        (crate_fixture("formats-ml", "arrs.npz"), "npz", Inspect),
        (crate_fixture("formats-ml", "model.pt"), "torch", Inspect),
        (
            crate_fixture("formats-ml", "evil_p4.pkl"),
            "pickle",
            Inspect,
        ),
        (
            crate_fixture("photocodecs", "grid-1100x700.heic"),
            "heif",
            Picture,
        ),
        (dng, "raw", Skip),
        (tif, "image", Picture),
        (bmp, "image", Picture),
        (crate_fixture("formats-gis", "byte.tif"), "geotiff", Picture),
        (cbor, "cbor", Inspect),
        (
            crate_fixture("formats-crypto", "rsa-cert.der"),
            "cert",
            Inspect,
        ),
        (
            crate_fixture("formats-crypto", "rsa.p12"),
            "pkcs12",
            Inspect,
        ),
        (
            crate_fixture("formats-crypto", "shortcut.lnk"),
            "lnk",
            Inspect,
        ),
        (
            crate_fixture("imagecodecs-modern", "grad.jxl"),
            "jxl",
            Picture,
        ),
        (
            crate_fixture("imagecodecs-modern", "grad-layers.psd"),
            "psd",
            Picture,
        ),
        (
            crate_fixture("imagecodecs-modern", "grad-dxt1.dds"),
            "gpu_texture",
            Picture,
        ),
        (
            crate_fixture("archives", "non_solid.7z"),
            "archive",
            Listing,
        ),
        (
            crate_fixture("archives", "sample.tar.xz"),
            "archive",
            Listing,
        ),
        (
            crate_fixture("formats-binary", "libdemo-x64.so"),
            "binary",
            Inspect,
        ),
        (
            crate_fixture("formats-binary", "demo.wasm"),
            "binary",
            Inspect,
        ),
        (
            crate_fixture("formats-firmware", "blinky.elf"),
            "elf",
            Inspect,
        ),
        (
            crate_fixture("formats-mech", "fbx/cube_hierarchy_ascii.fbx"),
            "fbx",
            Text,
        ),
        (
            crate_fixture("formats-pointcloud", "tetrahedron_little_endian.ply"),
            "ply-mesh",
            Inspect,
        ),
        (
            crate_fixture("formats-pointcloud", "house_2_ok_ascii.ply"),
            "ply-mesh",
            Text,
        ),
        (cloud, "ply", Text),
        (crate_fixture("formats-media", "clip.mkv"), "media", Inspect),
        (
            crate_fixture("formats-media", "tone.opus"),
            "media",
            Inspect,
        ),
    ];
    let inspect = FileInspectTool { reg: reg.clone() };
    let mut report = Vec::new();
    for (p, want, read) in cases {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let id = reg.detect(&p).map(|f| f.info().id).unwrap_or("none");
        assert_eq!(id, want, "{name}: detected {id}, want {want}");
        if read != Skip {
            let out = live.call(&inspect, json!({"path": p})).await;
            assert!(
                !out.structured.unwrap()["summary"].is_null(),
                "{name}: empty summary"
            );
        }
        if read == Skip {
            continue;
        }
        let cx = ToolCx {
            session: SessionId::new(),
            call_id: format!("read-{name}"),
            quiet: true,
            resources: SessionResources::durable_arc(&live.root),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let out = tools::fs::ReadFile
            .call(json!({"path": p}), cx)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert!(!out.is_error, "{name}: {}", out.content);
        let first = out.content.lines().next().unwrap_or_default().to_owned();
        match read {
            Picture => assert!(!out.files.is_empty(), "{name}: no picture: {first}"),
            Listing => assert!(
                out.content.contains("format: ") && out.content.contains("entries: "),
                "{name}: {}",
                out.content
            ),
            Inspect => assert!(
                first.contains(": binary, ")
                    && first.contains(&format!("({want}) — file_inspect summary")),
                "{name}: {first}"
            ),
            Text => assert!(
                !out.content.contains('\u{fffd}') && first.contains(" lines, "),
                "{name}: {first}"
            ),
            Skip => {}
        }
        report.push(format!("{name} [{id}] {first}"));
    }
    for r in report {
        println!("tern-smoke {r}");
    }
}
