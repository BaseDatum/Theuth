//! Deterministic property / fuzz tests and cap-refusal hardening suite for `theuth-3d`
//! (design doc 236 §9, §11, §13 P6, §14; contract §2, §3, §5).
//!
//! Exercises 2,000 random & mutated `.scene3d` JSON documents and 2,000 random & mutated
//! Forma scripts through the public `theuth_3d` API, verifies all three worked Forma-Pipe
//! examples from `skills/system/forma/SKILL.md`, and asserts actionable refusal text for
//! every cap in design §11 and contract §2.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use runtime::SessionId;
use serde_json::{Value, json};
use theuth_3d::backend::{
    CpuRenderOpts, CpuView, Dialect, EvalOpts, FormaKernel, Format, Kernel, KernelError,
};
use theuth_3d::eval::ThreeD;
use theuth_3d::limits::{
    Limits, MAX_ARTIFACT_SPEC_BYTES, MAX_BARS, MAX_EDGES, MAX_LABELS, MAX_LAYERS, MAX_NODES,
    MAX_POINTS, MAX_SEGMENTS, MAX_SPEC_BYTES, MAX_SURFACE, MAX_TRIANGLES, ThreeDConfig,
};
use theuth_3d::scene::{
    Axes, AxisLabel, BBox, BarItem, BarsLayer, Camera, CameraMode, Color, GraphEdge, GraphLayer,
    GraphNode, Grid, LabelItem, LabelsLayer, Layer, Legend, LegendItem, LinesLayer, Material,
    MeshLayer, Model, Part, PointsLayer, Ramp, SCENE_VERSION, Scene3d, SurfaceLayer, Unit,
    ValueField,
};
use theuth_3d::spec;

/// Small deterministic PRNG (zero extra dependencies).
struct XorShift64(u64);

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn next_f64(&mut self) -> f64 {
        // Uniform in [0.0, 1.0)
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn range_f64(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next_usize(items.len())]
    }

    fn hex_color(&mut self) -> String {
        format!("#{:06x}", self.next_u64() & 0x00ff_ffff)
    }
}

fn gen_color(rng: &mut XorShift64) -> Color {
    if rng.next_bool() {
        Color::Hex(rng.hex_color())
    } else {
        let by = *rng.choose(&[
            ValueField::X,
            ValueField::Y,
            ValueField::Z,
            ValueField::Height,
            ValueField::Residual,
        ]);
        let ramp = *rng.choose(&[
            Ramp::Viridis,
            Ramp::Magma,
            Ramp::Coolwarm,
            Ramp::Blues,
            Ramp::Greys,
        ]);
        Color::ByValue { by, ramp }
    }
}

fn gen_valid_camera(rng: &mut XorShift64) -> Camera {
    let mode = if rng.next_bool() {
        CameraMode::Perspective
    } else {
        CameraMode::Ortho
    };
    Camera {
        mode,
        target: [
            rng.range_f64(-100.0, 100.0),
            rng.range_f64(-100.0, 100.0),
            rng.range_f64(-100.0, 100.0),
        ],
        distance: rng.range_f64(0.1, 500.0),
        yaw: rng.range_f64(-360.0, 360.0),
        pitch: rng.range_f64(-89.0, 89.0),
        fov: if mode == CameraMode::Perspective && rng.next_bool() {
            Some(rng.range_f64(10.0, 100.0))
        } else {
            None
        },
    }
}

fn gen_valid_layer(rng: &mut XorShift64, all_graph_pos: bool) -> Layer {
    match rng.next_usize(7) {
        0 => {
            let n = 1 + rng.next_usize(24);
            let points = (0..n)
                .map(|_| {
                    [
                        rng.range_f64(-50.0, 50.0),
                        rng.range_f64(-50.0, 50.0),
                        rng.range_f64(-50.0, 50.0),
                    ]
                })
                .collect();
            Layer::Points(PointsLayer {
                points,
                color: gen_color(rng),
                size: rng.next_bool().then(|| rng.range_f64(1.0, 24.0)),
                label: rng.next_bool().then(|| "pts".to_owned()),
                opacity: rng.next_bool().then(|| rng.range_f64(0.05, 1.0)),
            })
        }
        1 => {
            let n = 1 + rng.next_usize(16);
            let segments = (0..n)
                .map(|_| {
                    [
                        [
                            rng.range_f64(-20.0, 20.0),
                            rng.range_f64(-20.0, 20.0),
                            rng.range_f64(-20.0, 20.0),
                        ],
                        [
                            rng.range_f64(-20.0, 20.0),
                            rng.range_f64(-20.0, 20.0),
                            rng.range_f64(-20.0, 20.0),
                        ],
                    ]
                })
                .collect();
            Layer::Lines(LinesLayer {
                segments,
                color: gen_color(rng),
                width: rng.next_bool().then(|| rng.range_f64(1.0, 8.0)),
                label: rng.next_bool().then(|| "lines".to_owned()),
                opacity: rng.next_bool().then(|| rng.range_f64(0.05, 1.0)),
            })
        }
        2 => {
            let nv = 3 + rng.next_usize(12);
            let vertices = (0..nv)
                .map(|_| {
                    [
                        rng.range_f64(-10.0, 10.0),
                        rng.range_f64(-10.0, 10.0),
                        rng.range_f64(-10.0, 10.0),
                    ]
                })
                .collect();
            let nt = 1 + rng.next_usize(12);
            let mut indices = Vec::with_capacity(nt * 3);
            for _ in 0..(nt * 3) {
                indices.push(rng.next_usize(nv) as u32);
            }
            Layer::Mesh(MeshLayer {
                vertices,
                indices,
                color: gen_color(rng),
                opacity: rng.next_bool().then(|| rng.range_f64(0.05, 1.0)),
                wireframe: rng.next_bool().then(|| rng.next_bool()),
            })
        }
        3 => {
            let nx = 2 + rng.next_usize(8);
            let ny = 2 + rng.next_usize(8);
            let heights = (0..nx)
                .map(|_| (0..ny).map(|_| rng.range_f64(-10.0, 10.0)).collect())
                .collect();
            Layer::Surface(SurfaceLayer {
                grid: Grid {
                    nx: nx as u32,
                    ny: ny as u32,
                },
                heights,
                color: gen_color(rng),
                opacity: rng.next_bool().then(|| rng.range_f64(0.05, 1.0)),
                ramp: rng
                    .next_bool()
                    .then(|| *rng.choose(&[Ramp::Viridis, Ramp::Magma, Ramp::Coolwarm])),
            })
        }
        4 => {
            let nn = 2 + rng.next_usize(10);
            let nodes: Vec<GraphNode> = (0..nn)
                .map(|i| GraphNode {
                    id: format!("n{i}"),
                    label: rng.next_bool().then(|| format!("Node {i}")),
                    pos: if all_graph_pos || rng.next_bool() {
                        Some([
                            rng.range_f64(-10.0, 10.0),
                            rng.range_f64(-10.0, 10.0),
                            rng.range_f64(-10.0, 10.0),
                        ])
                    } else {
                        None
                    },
                    size: rng.next_bool().then(|| rng.range_f64(0.1, 10.0)),
                    color: rng.next_bool().then(|| rng.hex_color()),
                })
                .collect();
            let ne = rng.next_usize(nn * 2);
            let edges = (0..ne)
                .map(|_| GraphEdge {
                    from: format!("n{}", rng.next_usize(nn)),
                    to: format!("n{}", rng.next_usize(nn)),
                    color: rng.next_bool().then(|| rng.hex_color()),
                    width: rng.next_bool().then(|| rng.range_f64(1.0, 8.0)),
                    arrow: rng.next_bool().then(|| rng.next_bool()),
                })
                .collect();
            Layer::Graph(GraphLayer { nodes, edges })
        }
        5 => {
            let nb = 1 + rng.next_usize(16);
            let items = (0..nb)
                .map(|_| BarItem {
                    x: rng.range_f64(-10.0, 10.0),
                    z: rng.range_f64(-10.0, 10.0),
                    height: rng.range_f64(-5.0, 20.0),
                    color: rng.next_bool().then(|| rng.hex_color()),
                    label: rng.next_bool().then(|| "bar".to_owned()),
                })
                .collect();
            Layer::Bars(BarsLayer { items })
        }
        _ => {
            let nl = 1 + rng.next_usize(8);
            let items = (0..nl)
                .map(|i| LabelItem {
                    text: format!("L{i}"),
                    at: [
                        rng.range_f64(-10.0, 10.0),
                        rng.range_f64(-10.0, 10.0),
                        rng.range_f64(-10.0, 10.0),
                    ],
                })
                .collect();
            Layer::Labels(LabelsLayer { items })
        }
    }
}

fn gen_valid_scene(rng: &mut XorShift64, all_graph_pos: bool) -> Scene3d {
    let n_layers = 1 + rng.next_usize(4);
    let layers = (0..n_layers)
        .map(|_| gen_valid_layer(rng, all_graph_pos))
        .collect();
    Scene3d {
        v: SCENE_VERSION,
        title: rng.next_bool().then(|| "Fuzz scene".to_owned()),
        camera: gen_valid_camera(rng),
        axes: rng.next_bool().then(|| Axes {
            x: Some(AxisLabel {
                label: "x".to_owned(),
            }),
            y: Some(AxisLabel {
                label: "y".to_owned(),
            }),
            z: Some(AxisLabel {
                label: "z".to_owned(),
            }),
            grid: Some(rng.next_bool()),
            ticks: Some(1 + (rng.next_usize(20) as u32)),
        }),
        layers,
        legend: rng.next_bool().then(|| Legend {
            items: vec![LegendItem {
                label: "series".to_owned(),
                color: rng.hex_color(),
            }],
        }),
        caption: rng.next_bool().then(|| "Caption text".to_owned()),
    }
}

/// Assert every contract §2 invariant holds for any `Scene3d` accepted by `spec::parse`/`validate`.
fn assert_scene_within_caps(s: &Scene3d) {
    assert_eq!(s.v, SCENE_VERSION);
    assert!(!s.layers.is_empty() && s.layers.len() <= MAX_LAYERS);
    for c in s.camera.target {
        assert!(c.is_finite() && c.abs() <= 1e6);
    }
    assert!(s.camera.distance.is_finite() && (0.01..=1e5).contains(&s.camera.distance));
    assert!(s.camera.yaw.is_finite() && (-360.0..=360.0).contains(&s.camera.yaw));
    assert!(s.camera.pitch.is_finite() && (-89.0..=89.0).contains(&s.camera.pitch));
    if let Some(fov) = s.camera.fov {
        assert_eq!(s.camera.mode, CameraMode::Perspective);
        assert!(fov.is_finite() && (10.0..=100.0).contains(&fov));
    }
    for layer in &s.layers {
        match layer {
            Layer::Points(l) => {
                assert!(l.points.len() <= MAX_POINTS);
                for p in &l.points {
                    assert!(p.iter().all(|v| v.is_finite()));
                }
            }
            Layer::Lines(l) => {
                assert!(l.segments.len() <= MAX_SEGMENTS);
                for seg in &l.segments {
                    assert!(seg[0].iter().all(|v| v.is_finite()));
                    assert!(seg[1].iter().all(|v| v.is_finite()));
                }
            }
            Layer::Mesh(l) => {
                assert!(l.indices.len().is_multiple_of(3));
                assert!(l.indices.len() / 3 <= MAX_TRIANGLES);
                for &idx in &l.indices {
                    assert!((idx as usize) < l.vertices.len());
                }
            }
            Layer::Surface(l) => {
                assert!((1..=MAX_SURFACE).contains(&(l.grid.nx as usize)));
                assert!((1..=MAX_SURFACE).contains(&(l.grid.ny as usize)));
                assert_eq!(l.heights.len(), l.grid.nx as usize);
                for row in &l.heights {
                    assert_eq!(row.len(), l.grid.ny as usize);
                    assert!(row.iter().all(|h| h.is_finite()));
                }
            }
            Layer::Graph(l) => {
                assert!(l.nodes.len() <= MAX_NODES);
                assert!(l.edges.len() <= MAX_EDGES);
            }
            Layer::Bars(l) => {
                assert!(l.items.len() <= MAX_BARS);
            }
            Layer::Labels(l) => {
                assert!(l.items.len() <= MAX_LABELS);
            }
        }
    }
}

fn mutate_scene_json(rng: &mut XorShift64, mut val: Value) -> Value {
    let Some(obj) = val.as_object_mut() else {
        return val;
    };
    match rng.next_usize(18) {
        0 => {
            obj.insert("v".to_owned(), json!(rng.choose(&[0, 2, 99, -1])));
        }
        1 => {
            obj.insert("unknown_extra_field".to_owned(), json!(true));
        }
        2 => {
            obj.insert("layers".to_owned(), json!([]));
        }
        3 => {
            if let Some(cam) = obj.get_mut("camera").and_then(Value::as_object_mut) {
                cam.insert("mode".to_owned(), json!("ortho"));
                cam.insert("fov".to_owned(), json!(45.0));
            }
        }
        4 => {
            if let Some(cam) = obj.get_mut("camera").and_then(Value::as_object_mut) {
                cam.insert("pitch".to_owned(), json!(rng.choose(&[90.0, -90.0, 180.0])));
            }
        }
        5 => {
            if let Some(cam) = obj.get_mut("camera").and_then(Value::as_object_mut) {
                cam.insert("distance".to_owned(), json!(rng.choose(&[0.0, -5.0, 1e8])));
            }
        }
        6 => {
            if let Some(cam) = obj.get_mut("camera").and_then(Value::as_object_mut) {
                cam.insert("target".to_owned(), json!([2e6, 0.0, 0.0]));
            }
        }
        7 => {
            obj.insert("title".to_owned(), json!("T".repeat(125)));
        }
        8 => {
            obj.insert("caption".to_owned(), json!("C".repeat(405)));
        }
        9 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "points",
                    "points": [[0.0, 0.0, 0.0]],
                    "color": *rng.choose(&["#2b6", "red", "#gggggg", "123456", ""])
                }]),
            );
        }
        10 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "mesh",
                    "vertices": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
                    "indices": [0, 1, 5],
                    "color": "#112233"
                }]),
            );
        }
        11 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "mesh",
                    "vertices": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    "indices": [0, 1],
                    "color": "#112233"
                }]),
            );
        }
        12 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "surface",
                    "grid": {"nx": 3, "ny": 2},
                    "heights": [[0.0, 1.0], [1.0, 0.0]],
                    "color": "#112233"
                }]),
            );
        }
        13 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "graph",
                    "nodes": [{"id": "a", "pos": [0.0, 0.0, 0.0]}],
                    "edges": [{"from": "a", "to": "missing"}]
                }]),
            );
        }
        14 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "graph",
                    "nodes": [
                        {"id": "dup", "pos": [0.0, 0.0, 0.0]},
                        {"id": "dup", "pos": [1.0, 0.0, 0.0]}
                    ],
                    "edges": []
                }]),
            );
        }
        15 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "labels",
                    "items": [{"text": "", "at": [0.0, 0.0, 0.0]}]
                }]),
            );
        }
        16 => {
            obj.insert(
                "layers".to_owned(),
                json!([{
                    "kind": "points",
                    "points": [[0.0, 0.0, 0.0]],
                    "color": "#112233",
                    "opacity": *rng.choose(&[0.0, 0.04, 1.01, -0.5])
                }]),
            );
        }
        _ => {
            // 9 layers > MAX_LAYERS (8)
            let nine: Vec<Value> = (0..9)
                .map(|_| {
                    json!({
                        "kind": "points",
                        "points": [[0.0, 0.0, 0.0]],
                        "color": "#7fb2ff"
                    })
                })
                .collect();
            obj.insert("layers".to_owned(), Value::Array(nine));
        }
    }
    val
}

fn mutate_raw_bytes(rng: &mut XorShift64, mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.is_empty() {
        return b"{".to_vec();
    }
    match rng.next_usize(6) {
        0 => {
            // Truncate
            let cut = rng.next_usize(bytes.len());
            bytes.truncate(cut);
        }
        1 => {
            // Corrupt 1..=8 bytes
            let flips = 1 + rng.next_usize(8);
            for _ in 0..flips {
                let idx = rng.next_usize(bytes.len());
                bytes[idx] = (rng.next_u64() & 0xff) as u8;
            }
        }
        2 => {
            // Deeply nested brackets
            let depth = 16 + rng.next_usize(96);
            bytes = format!("{}{}", "[".repeat(depth), "]".repeat(depth)).into_bytes();
        }
        3 => {
            // Non-JSON numeric tokens / overflow numbers
            bytes = b"{\"v\":1,\"camera\":{\"mode\":\"perspective\",\"target\":[1e400,0,0],\"distance\":4,\"yaw\":0,\"pitch\":0},\"layers\":[]}".to_vec();
        }
        4 => {
            // Random ASCII / UTF-8 soup
            let len = rng.next_usize(128);
            bytes = (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect();
        }
        _ => {
            // Replace valid float with NaN/Infinity literal
            let s = String::from_utf8_lossy(&bytes).replace("0.0", "NaN");
            bytes = s.into_bytes();
        }
    }
    bytes
}

#[test]
fn fuzz_scene3d_json_2000_cases() {
    let mut rng = XorShift64::new(0x5eed_2360_0001_cafe);
    let t0 = Instant::now();
    let mut ok_count = 0usize;
    let mut err_count = 0usize;

    for i in 0..2_000usize {
        match i % 4 {
            0 => {
                // Valid generated scene across all 7 layer kinds
                let all_pos = rng.next_bool();
                let scene = gen_valid_scene(&mut rng, all_pos);
                let bytes = spec::serialize(&scene).expect("valid generated scene serializes");
                let parsed = spec::parse(&bytes).expect("valid generated scene parses");
                assert_eq!(parsed, scene);
                assert_scene_within_caps(&parsed);
                let png_res = spec::validate_for_png(&parsed);
                if all_pos {
                    assert!(
                        png_res.is_ok(),
                        "all_pos scene rejected for png: {png_res:?}"
                    );
                }
                ok_count += 1;
            }
            1 => {
                // Mutated structured JSON
                let base = gen_valid_scene(&mut rng, true);
                let val = serde_json::to_value(&base).expect("scene to value");
                let mutated = mutate_scene_json(&mut rng, val);
                let bytes = serde_json::to_vec(&mutated).expect("value to vec");
                match spec::parse(&bytes) {
                    Ok(parsed) => {
                        assert_scene_within_caps(&parsed);
                        ok_count += 1;
                    }
                    Err(e) => {
                        assert!(!e.msg.is_empty());
                        err_count += 1;
                    }
                }
            }
            2 => {
                // Raw byte-level fuzzing
                let base = gen_valid_scene(&mut rng, true);
                let raw = serde_json::to_vec(&base).expect("scene to bytes");
                let mutated = mutate_raw_bytes(&mut rng, raw);
                match spec::parse(&mutated) {
                    Ok(parsed) => {
                        assert_scene_within_caps(&parsed);
                        ok_count += 1;
                    }
                    Err(e) => {
                        assert!(!e.msg.is_empty());
                        err_count += 1;
                    }
                }
            }
            _ => {
                // Direct struct validation with non-finite floats (impossible to express in JSON)
                let mut scene = gen_valid_scene(&mut rng, true);
                let bad = *rng.choose(&[f64::NAN, f64::INFINITY, f64::NEG_INFINITY]);
                match rng.next_usize(4) {
                    0 => scene.camera.distance = bad,
                    1 => scene.camera.target[rng.next_usize(3)] = bad,
                    2 => scene.camera.yaw = bad,
                    _ => {
                        scene.layers = vec![Layer::Points(PointsLayer {
                            points: vec![[bad, 0.0, 0.0]],
                            color: Color::Hex("#7fb2ff".to_owned()),
                            size: None,
                            label: None,
                            opacity: None,
                        })];
                    }
                }
                let err = spec::validate(&scene).expect_err("non-finite must fail");
                assert!(!err.msg.is_empty());
                assert!(spec::validate_for_png(&scene).is_err());
                err_count += 1;
            }
        }
    }

    assert!(ok_count >= 500, "expected >= 500 ok scenes, got {ok_count}");
    assert!(
        err_count >= 1000,
        "expected >= 1000 rejected scenes, got {err_count}"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(15),
        "2,000 Scene3d fuzz cases took {:?} (expected < 15s)",
        t0.elapsed()
    );
}

fn gen_valid_forma_script(rng: &mut XorShift64) -> String {
    let mut lines = Vec::new();
    if rng.next_bool() {
        let u = *rng.choose(&["mm", "cm", "m", "in"]);
        lines.push(format!("units(\"{u}\")"));
    }
    let sx = rng.range_f64(0.5, 4.0);
    let sy = rng.range_f64(0.5, 4.0);
    let sz = rng.range_f64(0.3, 2.5);
    let r = rng.range_f64(0.2, 1.5);
    let h = rng.range_f64(0.3, 2.5);
    let segs = *rng.choose(&[6, 8, 12, 16]);

    match rng.next_usize(6) {
        0 => {
            lines.push(format!(
                "p = box({sx:.2}, {sy:.2}, {sz:.2}, z0=0) | mat(\"steel\", color=(0.5, 0.6, 0.7), metallic=0.8, roughness=0.3)"
            ));
        }
        1 => {
            lines.push(format!(
                "p = cyl({r:.2}, {h:.2}, segs={segs}, z0=0) | move(0.1, -0.1, 0.0)"
            ));
        }
        2 => {
            let cut_r = (sx.min(sy) * 0.25).max(0.08);
            lines.push(format!(
                "p = box({sx:.2}, {sy:.2}, {sz:.2}, z0=0) | cut(cyl({cut_r:.2}, {:.2}, segs=12, at=(0,0,{:.2})))",
                sz + 1.0,
                sz * 0.5
            ));
            lines.push(format!("section(p, {:.2})", sz * 0.5));
        }
        3 => {
            lines.push(format!(
                "a = box({sx:.2}, {sy:.2}, {sz:.2}, z0=0)\nb = cyl({r:.2}, {h:.2}, segs={segs}) | on(a, gap=0.2)\nclearance(a, b)"
            ));
        }
        4 => {
            let ro = r + 0.3;
            let ri = r * 0.5;
            lines.push(format!("p = pipe({ro:.2}, {ri:.2}, {h:.2}, segs={segs})"));
        }
        _ => {
            lines.push(format!(
                "p = cone({r:.2}, {:.2}, {h:.2}, segs={segs}) | rot(0, 0, 15)",
                r * 0.4
            ));
        }
    }
    lines.join("\n")
}

fn gen_mutated_forma_script(rng: &mut XorShift64) -> (Dialect, String) {
    const TOKENS: &[&str] = &[
        "a",
        "b",
        "=",
        "|",
        "box(",
        "cyl(",
        "cone(",
        "sphere(",
        "pipe(",
        "torus(",
        "cut(",
        "add(",
        "intersect(",
        "bevel(",
        "shell(",
        "move(",
        "rot(",
        "scale(",
        "on(",
        "align(",
        "mat(",
        "section(",
        "clearance(",
        "units(",
        "del(",
        "load(",
        ")",
        ",",
        "[",
        "]",
        "(",
        "vertical",
        "top_rim",
        "all",
        "z0=",
        "at=",
        "segs=",
        "0",
        "-1",
        "1.5",
        "1e9",
        "NaN",
        "\"mm\"",
        "\"x.glb\"",
        "\n",
        ";",
        "#",
        "true",
        "false",
    ];

    match rng.next_usize(6) {
        0 => {
            // Mutate a valid script by slicing/corrupting characters
            let mut s = gen_valid_forma_script(rng).into_bytes();
            let edits = 1 + rng.next_usize(6);
            for _ in 0..edits {
                if s.is_empty() {
                    break;
                }
                let idx = rng.next_usize(s.len());
                match rng.next_usize(3) {
                    0 => {
                        s.remove(idx);
                    }
                    1 => {
                        const CHARS: &[u8] = b"0123456789()|,=-.xyz\"#";
                        s[idx] = *rng.choose(CHARS);
                    }
                    _ => {
                        let cut = rng.next_usize(s.len());
                        s.truncate(cut);
                    }
                }
            }
            (Dialect::Pipe, String::from_utf8_lossy(&s).into_owned())
        }
        1 => {
            // Random Forma-Pipe token soup
            let n = 1 + rng.next_usize(20);
            let mut s = String::new();
            for _ in 0..n {
                s.push_str(rng.choose(TOKENS));
                if rng.next_bool() {
                    s.push(' ');
                }
            }
            (Dialect::Pipe, s)
        }
        2 => {
            // Random Compact dialect line soup
            const COMPACT: &[&str] = &[
                "new a box 1 1 1",
                "new b cyl 0.5 2",
                "sub a b",
                "add a b",
                "bev a vertical 0.1",
                "shl a 0.1",
                "mov a 1 2 3",
                "rot a 0 0 90",
                "z0 a 0",
                "units mm",
                "badop ???",
                "new c sphere -5",
                "new d box 0 0 0",
            ];
            let n = 1 + rng.next_usize(5);
            let lines: Vec<&str> = (0..n).map(|_| *rng.choose(COMPACT)).collect();
            (Dialect::Compact, lines.join("\n"))
        }
        3 => {
            // Adversarial sandbox / fs-import attempts
            let paths = [
                "/etc/passwd",
                "../Cargo.toml",
                "base.glb",
                "missing.stl",
                "foo.obj",
                "",
            ];
            let p = *rng.choose(&paths);
            (Dialect::Pipe, format!("p = load(\"{p}\")"))
        }
        4 => {
            // Edge-case numeric dimensions (zero, negative, tiny, huge)
            let dims = ["0", "-1", "-0.001", "1e-12", "1e9", "1e30", "1e309"];
            let d1 = *rng.choose(&dims);
            let d2 = *rng.choose(&dims);
            let d3 = *rng.choose(&dims);
            (Dialect::Pipe, format!("p = box({d1}, {d2}, {d3})"))
        }
        _ => {
            // Arbitrary UTF-8 / control characters / empty
            let len = rng.next_usize(64);
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                let b = (rng.next_u64() % 128) as u8;
                s.push(b as char);
            }
            (Dialect::Pipe, s)
        }
    }
}

fn assert_model_within_caps(model: &Model, max_faces_per_part: usize) {
    assert!(
        !model.parts.is_empty(),
        "model must contain at least one part"
    );
    for part in &model.parts {
        assert!(
            part.indices.len().is_multiple_of(3),
            "indices must form triangles"
        );
        let tris = part.indices.len() / 3;
        assert!(
            tris <= max_faces_per_part,
            "part '{}' has {tris} tris > cap {max_faces_per_part}",
            part.name
        );
        for &idx in &part.indices {
            assert!(
                (idx as usize) < part.verts.len(),
                "part '{}' has out-of-range index {idx} (verts {})",
                part.name,
                part.verts.len()
            );
        }
        for v in &part.verts {
            assert!(
                v[0].is_finite() && v[1].is_finite() && v[2].is_finite(),
                "part '{}' contains non-finite vertex {v:?}",
                part.name
            );
        }
    }
}

#[tokio::test]
async fn fuzz_forma_scripts_2000_cases() {
    let mut rng = XorShift64::new(0x5eed_2360_0002_beef);
    let kernel = FormaKernel::new();
    let opts = EvalOpts {
        max_statements: 64,
        max_faces_per_part: 4_000,
        unit: Unit::Metre,
        strict_manifold: false,
        ..EvalOpts::default()
    };

    let t0 = Instant::now();
    let mut ok_count = 0usize;
    let mut err_count = 0usize;

    // 1,880 deterministic cases through FormaKernel::eval_observed wrapped in catch_unwind
    // to prove zero panics, bounded latency, and strict cap enforcement.
    for i in 0..1_880usize {
        let (dialect, script) = if i % 5 == 0 {
            (Dialect::Pipe, gen_valid_forma_script(&mut rng))
        } else {
            gen_mutated_forma_script(&mut rng)
        };

        let case_t0 = Instant::now();
        let res = catch_unwind(AssertUnwindSafe(|| {
            kernel.eval_observed(&script, dialect, &opts)
        }));
        assert!(
            res.is_ok(),
            "FormaKernel panicked on case {i} ({dialect:?}): {script:?}"
        );
        let outcome = res.unwrap();
        assert!(
            case_t0.elapsed() < Duration::from_secs(2),
            "case {i} exceeded 2s budget ({:?}): {script:?}",
            case_t0.elapsed()
        );

        match outcome {
            Ok(out) => {
                assert_model_within_caps(&out.model, opts.max_faces_per_part);
                ok_count += 1;
            }
            Err(KernelError::Panic(msg)) => {
                panic!("unexpected KernelError::Panic on case {i}: {msg} (script: {script:?})");
            }
            Err(e) => {
                assert!(!e.to_string().is_empty());
                err_count += 1;
            }
        }
    }

    // 120 more cases through the full async bounded ThreeD worker (reaching 2,000 total).
    let cfg = ThreeDConfig {
        max_statements: 64,
        max_faces_per_part: 4_000,
        eval_ms: 2_000,
        evals_per_min: 120,
        ..ThreeDConfig::default()
    };
    let engine = ThreeD::new(&cfg);
    for i in 0..120usize {
        // Fresh session per call so the per-session burst cap doesn't mask eval testing here
        // (rate-limit refusal is tested explicitly below).
        let session = SessionId::new();
        let (dialect, script) = if i % 3 == 0 {
            (Dialect::Pipe, gen_valid_forma_script(&mut rng))
        } else {
            gen_mutated_forma_script(&mut rng)
        };
        let outcome = engine
            .eval_script(session, script.clone(), dialect, opts.clone())
            .await;
        match outcome {
            Ok(out) => {
                assert_model_within_caps(&out.model, opts.max_faces_per_part);
                ok_count += 1;
            }
            Err(KernelError::Panic(msg)) => {
                panic!("ThreeD worker caught panic on case {i}: {msg} (script: {script:?})");
            }
            Err(e) => {
                assert!(!e.to_string().is_empty());
                err_count += 1;
            }
        }
    }

    assert!(
        ok_count >= 300,
        "expected >= 300 valid evals, got {ok_count}"
    );
    assert!(
        err_count >= 1000,
        "expected >= 1000 rejected evals, got {err_count}"
    );
    assert_eq!(engine.zombie_count(), 0);
    assert!(
        t0.elapsed() < Duration::from_secs(60),
        "2,000 forma script fuzz cases took {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn skill_worked_examples_evaluate_cleanly_in_theuth_3d() {
    const EX1_FLANGE: &str = r#"units("mm")
flange = box(80, 40, 8, z0=0)
  | mat("brushed_steel", color=(0.55, 0.68, 0.85), metallic=0.9, roughness=0.25)
  | cut(cyl(10, 20, at=(0, 0, 4)))
  | cut(cyl(4, 20), at=[(-28, -10, 4), (-28, 10, 4), (28, -10, 4), (28, 10, 4)])
section(flange, 4.0)"#;

    const EX2_ENCLOSURE: &str = r#"units("mm")
base = box(60, 40, 20, z0=0)
  | bevel(vertical, 4, segs=3)
  | shell(3, open_top=true)
  | mat("anodized_teal", color=(0.18, 0.56, 0.60), metallic=0.7, roughness=0.35)
lid = box(60, 40, 3)
  | bevel(vertical, 4, segs=3)
  | on(base, gap=1.5)
  | mat("matte_slate", color=(0.24, 0.27, 0.31), metallic=0.1, roughness=0.7)
clearance(base, lid)"#;

    const EX3_BOLT: &str = r#"head = cyl(0.7, 0.4, segs=6, z0=0)
shank = thread(0.32, 0.42, 0.16, 6) | align_z0(0.38)
bolt = head | add(shank)
  | mat("titanium", color=(0.74, 0.78, 0.84), metallic=0.92, roughness=0.22)
del("head")
del("shank")"#;

    let engine = ThreeD::new(&ThreeDConfig::default());
    let opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };

    for (name, script, expected_parts) in [
        ("flange", EX1_FLANGE, 1usize),
        ("enclosure", EX2_ENCLOSURE, 2usize),
        ("bolt", EX3_BOLT, 1usize),
    ] {
        let out = engine
            .eval_script(
                SessionId::new(),
                script.to_owned(),
                Dialect::Pipe,
                opts.clone(),
            )
            .await
            .unwrap_or_else(|e| panic!("skill example '{name}' failed strict eval: {e}"));
        assert_eq!(
            out.model.parts.len(),
            expected_parts,
            "skill example '{name}' part count mismatch"
        );
        let obs = out.observation.as_deref().unwrap_or("");
        assert!(
            obs.contains("WT=ok"),
            "skill example '{name}' not watertight: {obs}"
        );
        assert!(
            obs.contains("NM=0"),
            "skill example '{name}' non-manifold: {obs}"
        );

        let glb = engine
            .export_model(out.model, Format::Glb)
            .await
            .unwrap_or_else(|e| panic!("skill example '{name}' GLB export failed: {e}"));
        assert!(
            glb.starts_with(b"glTF"),
            "skill example '{name}' missing glTF magic"
        );
    }
}

/// Deterministic stub kernel used to test timeout/zombie and byte-ceiling refusals
/// cleanly without burning CPU or leaking long-lived threads.
struct StubKernel {
    sleep: Duration,
    export_bytes: usize,
    png_bytes: usize,
}

impl Kernel for StubKernel {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn eval(&self, _src: &str, _dialect: Dialect, _opts: &EvalOpts) -> Result<Model, KernelError> {
        if !self.sleep.is_zero() {
            std::thread::sleep(self.sleep);
        }
        Ok(Model {
            parts: vec![Part {
                name: "p".to_owned(),
                verts: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                indices: vec![0, 1, 2],
                uvs: None,
                normals: None,
                material: Material::default(),
                materials: Vec::new(),
                face_materials: None,
                brep: None,
            }],
            unit: Unit::Metre,
            bbox: BBox {
                min: [0.0, 0.0, 0.0],
                max: [1.0, 1.0, 0.0],
            },
            source: None,
        })
    }

    fn export(&self, _model: &Model, _format: Format) -> Result<Vec<u8>, KernelError> {
        Ok(vec![0u8; self.export_bytes])
    }

    fn render_cpu(&self, _model: &Model, _opts: &CpuRenderOpts) -> Result<Vec<u8>, KernelError> {
        Ok(vec![0u8; self.png_bytes])
    }
}

#[tokio::test]
async fn all_config_and_spec_caps_produce_actionable_refusals() {
    // 1. agent.three_d.enabled = false
    let disabled = ThreeD::new(&ThreeDConfig {
        enabled: false,
        ..ThreeDConfig::default()
    });
    let err = disabled
        .eval_script(
            SessionId::new(),
            "a = box(1, 1, 1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("disabled subsystem must refuse");
    assert!(matches!(err, KernelError::Refused(ref m) if m.contains("disabled")));

    // 2. allow_fs_import = false (filesystem sandbox)
    let default_engine = ThreeD::new(&ThreeDConfig::default());
    let err = default_engine
        .eval_script(
            SessionId::new(),
            "a = load(\"secret.glb\")".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("filesystem load must be refused");
    assert!(
        matches!(err, KernelError::Refused(ref m) if m.contains("sandbox")),
        "expected sandbox refusal, got {err:?}"
    );

    // 3. max_statements cap
    let stmt_engine = ThreeD::new(&ThreeDConfig {
        max_statements: 16,
        ..ThreeDConfig::default()
    });
    let many_stmts: String = (0..25).map(|i| format!("p{i} = box(1,1,1)\n")).collect();
    let err = stmt_engine
        .eval_script(
            SessionId::new(),
            many_stmts,
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("statement cap must refuse");
    assert!(
        matches!(err, KernelError::Refused(ref m) if m.contains("max_statements")),
        "expected max_statements refusal message, got: {err:?}"
    );

    // 4. max_faces_per_part cap
    let face_engine = ThreeD::new(&ThreeDConfig {
        max_faces_per_part: 1_000,
        ..ThreeDConfig::default()
    });
    let err = face_engine
        .eval_script(
            SessionId::new(),
            "s = sphere(1, segs=64)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("face cap must refuse");
    assert!(
        matches!(err, KernelError::Refused(ref m) if m.contains("max_faces_per_part")),
        "expected max_faces_per_part refusal, got: {err:?}"
    );

    // 5. evals_per_min rate limit (token bucket)
    let rate_engine = ThreeD::new(&ThreeDConfig {
        evals_per_min: 1,
        ..ThreeDConfig::default()
    });
    let s = SessionId::new();
    rate_engine
        .eval_script(
            s,
            "a = box(1,1,1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect("first eval within burst succeeds");
    let err = rate_engine
        .eval_script(
            s,
            "a = box(1,1,1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("second immediate eval must trip rate limit");
    assert!(
        matches!(err, KernelError::Refused(ref m) if m.contains("evals/min")),
        "expected evals/min refusal, got: {err:?}"
    );

    // 6. eval_ms timeout + max_zombies cap
    let stub = Arc::new(StubKernel {
        sleep: Duration::from_millis(350),
        export_bytes: 0,
        png_bytes: 0,
    });
    let lim = Limits {
        eval_ms: 50,
        max_zombies: 1,
        ..Limits::default()
    };
    let zombie_engine = ThreeD::with_kernel(stub, lim);
    let err1 = zombie_engine
        .eval_script(
            SessionId::new(),
            "a = box(1,1,1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("slow eval must time out");
    assert_eq!(err1, KernelError::Abandoned);
    let err2 = zombie_engine
        .eval_script(
            SessionId::new(),
            "a = box(1,1,1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("zombie cap must refuse while abandoned eval is running");
    assert!(
        matches!(err2, KernelError::Refused(ref m) if m.contains("max_zombies")),
        "expected max_zombies refusal, got: {err2:?}"
    );
    // Let the short stub thread finish cleanly so zombie count drops back to 0.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(zombie_engine.zombie_count(), 0);

    // 7. glb_max_bytes and png_max_bytes caps
    let big_stub = Arc::new(StubKernel {
        sleep: Duration::ZERO,
        export_bytes: 2048,
        png_bytes: 2048,
    });
    let byte_lim = Limits {
        glb_max_bytes: 1024,
        png_max_bytes: 1024,
        ..Limits::default()
    };
    let byte_engine = ThreeD::with_kernel(big_stub, byte_lim);
    let model = byte_engine
        .eval_script(
            SessionId::new(),
            "a = box(1,1,1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect("stub eval")
        .model;
    let glb_err = byte_engine
        .export_model(model.clone(), Format::Glb)
        .await
        .expect_err("oversized GLB must refuse");
    assert!(
        matches!(glb_err, KernelError::Refused(ref m) if m.contains("reduce faces")),
        "expected 'reduce faces' refusal, got: {glb_err:?}"
    );
    let png_err = byte_engine
        .render_model_cpu(
            model,
            CpuRenderOpts {
                size: 256,
                view: CpuView::Quad,
            },
        )
        .await
        .expect_err("oversized PNG must refuse");
    assert!(
        matches!(png_err, KernelError::Refused(ref m) if m.contains("png_max_bytes")),
        "expected png_max_bytes refusal, got: {png_err:?}"
    );

    // 8. scene_max_bytes caps (inline 256 KiB and artifact 1 MiB)
    let oversize_inline = vec![b' '; MAX_SPEC_BYTES + 1];
    let err = spec::parse(&oversize_inline).expect_err("inline byte cap must refuse");
    assert!(err.msg.contains("exceeding cap"));
    let oversize_artifact = vec![b' '; MAX_ARTIFACT_SPEC_BYTES + 1];
    let err = spec::parse_artifact(&oversize_artifact).expect_err("artifact byte cap must refuse");
    assert!(err.msg.contains("exceeding cap"));

    // 9. Every .scene3d layer cap (contract §2)
    let cam = Camera {
        mode: CameraMode::Perspective,
        target: [0.0, 0.0, 0.0],
        distance: 4.0,
        yaw: 35.0,
        pitch: 18.0,
        fov: Some(42.0),
    };
    let wrap = |layers: Vec<Layer>| Scene3d {
        v: SCENE_VERSION,
        title: None,
        camera: cam.clone(),
        axes: None,
        layers,
        legend: None,
        caption: None,
    };

    // MAX_LAYERS
    let too_many_layers = (0..=MAX_LAYERS)
        .map(|_| {
            Layer::Points(PointsLayer {
                points: vec![[0.0, 0.0, 0.0]],
                color: Color::Hex("#7fb2ff".to_owned()),
                size: None,
                label: None,
                opacity: None,
            })
        })
        .collect();
    assert_eq!(
        spec::validate(&wrap(too_many_layers)).unwrap_err().at,
        "/layers"
    );

    // MAX_POINTS
    let too_many_points = Layer::Points(PointsLayer {
        points: vec![[0.0, 0.0, 0.0]; MAX_POINTS + 1],
        color: Color::Hex("#7fb2ff".to_owned()),
        size: None,
        label: None,
        opacity: None,
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_points])).unwrap_err().at,
        "/layers/0/points"
    );

    // MAX_SEGMENTS
    let too_many_segs = Layer::Lines(LinesLayer {
        segments: vec![[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]]; MAX_SEGMENTS + 1],
        color: Color::Hex("#7fb2ff".to_owned()),
        width: None,
        label: None,
        opacity: None,
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_segs])).unwrap_err().at,
        "/layers/0/segments"
    );

    // MAX_TRIANGLES
    let too_many_tris = Layer::Mesh(MeshLayer {
        vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: [0u32, 1, 2].repeat(MAX_TRIANGLES + 1),
        color: Color::Hex("#7fb2ff".to_owned()),
        opacity: None,
        wireframe: None,
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_tris])).unwrap_err().at,
        "/layers/0/indices"
    );

    // MAX_SURFACE
    let too_wide_surface = Layer::Surface(SurfaceLayer {
        grid: Grid {
            nx: (MAX_SURFACE + 1) as u32,
            ny: 1,
        },
        heights: vec![vec![0.0]; MAX_SURFACE + 1],
        color: Color::Hex("#7fb2ff".to_owned()),
        opacity: None,
        ramp: None,
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_wide_surface]))
            .unwrap_err()
            .at,
        "/layers/0/grid/nx"
    );

    // MAX_NODES & MAX_EDGES
    let too_many_nodes = Layer::Graph(GraphLayer {
        nodes: (0..=MAX_NODES)
            .map(|i| GraphNode {
                id: format!("n{i}"),
                label: None,
                pos: Some([0.0, 0.0, 0.0]),
                size: None,
                color: None,
            })
            .collect(),
        edges: Vec::new(),
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_nodes])).unwrap_err().at,
        "/layers/0/nodes"
    );
    let too_many_edges = Layer::Graph(GraphLayer {
        nodes: vec![
            GraphNode {
                id: "a".to_owned(),
                label: None,
                pos: Some([0.0, 0.0, 0.0]),
                size: None,
                color: None,
            },
            GraphNode {
                id: "b".to_owned(),
                label: None,
                pos: Some([1.0, 0.0, 0.0]),
                size: None,
                color: None,
            },
        ],
        edges: (0..=MAX_EDGES)
            .map(|_| GraphEdge {
                from: "a".to_owned(),
                to: "b".to_owned(),
                color: None,
                width: None,
                arrow: None,
            })
            .collect(),
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_edges])).unwrap_err().at,
        "/layers/0/edges"
    );

    // MAX_BARS
    let too_many_bars = Layer::Bars(BarsLayer {
        items: vec![
            BarItem {
                x: 0.0,
                z: 0.0,
                height: 1.0,
                color: None,
                label: None,
            };
            MAX_BARS + 1
        ],
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_bars])).unwrap_err().at,
        "/layers/0/items"
    );

    // MAX_LABELS
    let too_many_labels = Layer::Labels(LabelsLayer {
        items: vec![
            LabelItem {
                text: "x".to_owned(),
                at: [0.0, 0.0, 0.0],
            };
            MAX_LABELS + 1
        ],
    });
    assert_eq!(
        spec::validate(&wrap(vec![too_many_labels])).unwrap_err().at,
        "/layers/0/items"
    );
}
