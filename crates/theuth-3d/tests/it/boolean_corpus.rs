//! Boolean robustness corpus on `forma` 0.4.6 (theuth task `01a2575e-c513`).
//!
//! Runs a curated suite of pathological boolean configurations (coplanar faces,
//! kissing faces/edges/vertices, thin slivers, near-coincident faces/edges,
//! nested coplanar pockets, coplanar cylinder caps, tangent spheres, identical
//! operands, union chains, rotated coplanar boxes, bevel-adjacent cuts,
//! Steinmetz intersecting cylinders, and inscribed tangent cylinders) through
//! `FormaKernel::eval_observed` and records:
//! - pass / error (with error text)
//! - watertight / manifold status (from forma's `strict_manifold` + observation diagnostics)
//! - mesh volume vs analytic expectation within tolerance
//! - wall-clock time (ms)

use std::f64::consts::PI;
use std::path::PathBuf;
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
use std::time::Duration;
use std::time::Instant;

#[cfg(all(feature = "manifold", not(target_os = "ios")))]
use theuth_3d::backend::KernelError;
use theuth_3d::backend::{Dialect, EvalOpts, FormaKernel, Kernel};
use theuth_3d::scene::Model;

/// Known failures on sculta 0.4.7 (none: all 33 corpus cases now pass natively).
const KNOWN_FORMA_FAIL: &[&str] = &[];

/// Former forma 0.4.6 failure cases retained to exercise the Manifold fallback path directly.
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
const FORMER_FORMA_FAIL: &[&str] = &[
    "04_touching_vertex_union",
    "06_near_coincident_faces_5e6_diff",
    "10_sphere_tangent_box_union",
];

const FALLBACK_NOTE: &str = "boolean fell back to manifold";

#[derive(Clone, Copy, Debug)]
struct CorpusCase {
    id: &'static str,
    op: &'static str,
    script: &'static str,
    /// Analytic expected volume (`0.0` means empty result expected).
    expected_vol: f64,
    /// Allowed absolute volume error (in model units^3).
    vol_tol: f64,
    /// True when the analytically valid result is an empty solid (e.g. `A - A`).
    expect_empty: bool,
}

#[derive(Debug)]
struct CaseResult {
    id: &'static str,
    op: &'static str,
    ok: bool,
    status_text: String,
    manifold: bool,
    manifold_detail: String,
    volume: Option<f64>,
    expected_vol: f64,
    vol_ok: bool,
    used_fallback: bool,
    ms: f64,
}

fn model_signed_volume(model: &Model) -> f64 {
    let mut vol6 = 0.0_f64;
    for part in &model.parts {
        for tri in part.indices.as_chunks::<3>().0 {
            let a = part.verts[tri[0] as usize];
            let b = part.verts[tri[1] as usize];
            let c = part.verts[tri[2] as usize];
            let ax = f64::from(a[0]);
            let ay = f64::from(a[1]);
            let az = f64::from(a[2]);
            let bx = f64::from(b[0]);
            let by = f64::from(b[1]);
            let bz = f64::from(b[2]);
            let cx = f64::from(c[0]);
            let cy = f64::from(c[1]);
            let cz = f64::from(c[2]);
            let cross_x = by * cz - bz * cy;
            let cross_y = bz * cx - bx * cz;
            let cross_z = bx * cy - by * cx;
            vol6 += ax * cross_x + ay * cross_y + az * cross_z;
        }
    }
    vol6 / 6.0
}

/// Exact volume of an `n`-gon prism approximating `cyl(r, h, segs=n)`.
fn prism_cyl_vol(r: f64, h: f64, segs: usize) -> f64 {
    let n = segs as f64;
    0.5 * n * r * r * (2.0 * PI / n).sin() * h
}

fn corpus_cases() -> Vec<CorpusCase> {
    let cyl_64_r08_h2 = prism_cyl_vol(0.8, 2.0, 64);
    let cyl_32_r1_h2 = prism_cyl_vol(1.0, 2.0, 32);
    let cyl_32_r1_h4 = prism_cyl_vol(1.0, 4.0, 32);
    let oct_area = 8.0 * (2.0_f64.sqrt() - 1.0); // intersection of two 2x2 squares at 45 deg
    let rot_inter_vol = oct_area * 2.0;
    let rot_union_vol = 16.0 - rot_inter_vol;
    let rot_diff_vol = 8.0 - rot_inter_vol;
    let sphere_vol = (4.0 / 3.0) * PI * 1.0;
    let steinmetz_inter = 16.0 / 3.0;
    // Reference volume for `box(4,4,2) | bevel(top_rim, 0.3, segs=4)`:
    // 4 straight edges of length 4 minus 4 corners of radius 0.3: approx 32 - 4*4*(1 - pi/4)*0.09 ≈ 31.69
    // We check the bevel-cut delta with a generous analytic tolerance (or exact computed base).

    vec![
        // 1. Coplanar faces: two boxes sharing face planes, overlapping.
        CorpusCase {
            id: "01_coplanar_faces_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(1, 0, 0)))",
            expected_vol: 12.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "01_coplanar_faces_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(1, 0, 0)))",
            expected_vol: 4.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "01_coplanar_faces_intersect",
            op: "intersect",
            script: "res = box(2, 2, 2) | intersect(box(2, 2, 2, at=(1, 0, 0)))",
            expected_vol: 4.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 2. Kissing boxes: touching on exactly one face.
        CorpusCase {
            id: "02_kissing_face_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(2, 0, 0)))",
            expected_vol: 16.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "02_kissing_face_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(2, 0, 0)))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 3. Touching along an edge only.
        CorpusCase {
            id: "03_touching_edge_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(2, 2, 0)))",
            expected_vol: 16.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "03_touching_edge_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(2, 2, 0)))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 4. Touching at a vertex only.
        CorpusCase {
            id: "04_touching_vertex_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(2, 2, 2)))",
            expected_vol: 16.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "04_touching_vertex_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(2, 2, 2)))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 5. Thin sliver: difference leaving a 1e-4 to 1e-3 wall.
        CorpusCase {
            id: "05_thin_sliver_5e4_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(0.0005, 0, 0)))",
            expected_vol: 2.0 * 2.0 * 0.0005,
            vol_tol: 1e-5,
            expect_empty: false,
        },
        CorpusCase {
            id: "05_thin_sliver_1e4_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(0.0001, 0, 0)))",
            expected_vol: 2.0 * 2.0 * 0.0001,
            vol_tol: 5e-6,
            expect_empty: false,
        },
        // 6. Near-coincident faces: offset 1e-6 to 1e-5 relative.
        CorpusCase {
            id: "06_near_coincident_faces_5e6_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(1, 0, 0.00001)))",
            expected_vol: 12.00002,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "06_near_coincident_faces_5e6_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(1, 0, 0.00001)))",
            expected_vol: 4.00002,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "06_near_coincident_faces_1e6_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(1, 0, 0.000002)))",
            expected_vol: 12.000004,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 7. Near-coincident edges: offset 5e-6 relative.
        CorpusCase {
            id: "07_near_coincident_edges_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, at=(1.99999, 1.99999, 0)))",
            expected_vol: 16.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "07_near_coincident_edges_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(1.99999, 1.99999, 0)))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 8. Nested coplanar cuts: pocket inside a pocket sharing the top face z=1.
        CorpusCase {
            id: "08_nested_coplanar_pockets_diff",
            op: "diff",
            script: "res = box(4, 4, 2) | cut(box(2, 2, 1, at=(0, 0, 0.5))) | cut(box(1, 1, 1.5, at=(0, 0, 0.25)))",
            expected_vol: 27.5,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 9. Cylinder through a box with coplanar end caps (z in [-1, 1]).
        CorpusCase {
            id: "09_cyl_through_box_coplanar_diff",
            op: "diff",
            script: "res = box(4, 4, 2) | cut(cyl(0.8, 2, segs=64))",
            expected_vol: 32.0 - cyl_64_r08_h2,
            vol_tol: 1e-2,
            expect_empty: false,
        },
        CorpusCase {
            id: "09_cyl_through_box_coplanar_intersect",
            op: "intersect",
            script: "res = box(4, 4, 2) | intersect(cyl(0.8, 2, segs=64))",
            expected_vol: cyl_64_r08_h2,
            vol_tol: 1e-2,
            expect_empty: false,
        },
        // 10. Sphere tangent to a box face (south pole at (0,0,1) on top face z=1).
        CorpusCase {
            id: "10_sphere_tangent_box_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(sphere(1, segs=32, at=(0, 0, 2)))",
            expected_vol: 8.0 + sphere_vol,
            vol_tol: 0.15,
            expect_empty: false,
        },
        CorpusCase {
            id: "10_sphere_tangent_box_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(sphere(1, segs=32, at=(0, 0, 2)))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 11. Same tool subtracted twice & identical operands (A - A, A U A, A & A).
        CorpusCase {
            id: "11_same_tool_cut_twice",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(1, 1, 1)) | cut(box(1, 1, 1))",
            expected_vol: 7.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "11_identical_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "11_identical_intersect",
            op: "intersect",
            script: "res = box(2, 2, 2) | intersect(box(2, 2, 2))",
            expected_vol: 8.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        CorpusCase {
            id: "11_identical_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2))",
            expected_vol: 0.0,
            vol_tol: 1e-6,
            expect_empty: true,
        },
        // 12. Coplanar-face union chain of 4 boxes.
        CorpusCase {
            id: "12_coplanar_union_chain_4",
            op: "union",
            script: r#"res = box(2, 2, 2)
  | add(box(2, 2, 2, at=(1.5, 0, 0)))
  | add(box(2, 2, 2, at=(3.0, 0, 0)))
  | add(box(2, 2, 2, at=(4.5, 0, 0)))"#,
            expected_vol: 26.0,
            vol_tol: 1e-3,
            expect_empty: false,
        },
        // 13. Rotated box with coplanar top/bottom faces.
        CorpusCase {
            id: "13_rotated_coplanar_union",
            op: "union",
            script: "res = box(2, 2, 2) | add(box(2, 2, 2, rot=(0, 0, 45)))",
            expected_vol: rot_union_vol,
            vol_tol: 1e-2,
            expect_empty: false,
        },
        CorpusCase {
            id: "13_rotated_coplanar_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(box(2, 2, 2, rot=(0, 0, 45)))",
            expected_vol: rot_diff_vol,
            vol_tol: 1e-2,
            expect_empty: false,
        },
        CorpusCase {
            id: "13_rotated_coplanar_intersect",
            op: "intersect",
            script: "res = box(2, 2, 2) | intersect(box(2, 2, 2, rot=(0, 0, 45)))",
            expected_vol: rot_inter_vol,
            vol_tol: 1e-2,
            expect_empty: false,
        },
        // 14. Fillet/bevel-adjacent cut (cutting across a beveled top rim with coplanar top).
        CorpusCase {
            id: "14_bevel_adjacent_cut",
            op: "diff",
            script: "res = box(4, 4, 2) | bevel(top_rim, 0.3, segs=4) | cut(box(2, 2, 1, at=(1, 0, 0.5)))",
            expected_vol: 27.8,
            vol_tol: 0.3,
            expect_empty: false,
        },
        // 15. Equal-radius orthogonal cylinders (Steinmetz solid — tangent intersection seam).
        CorpusCase {
            id: "15_steinmetz_cyls_union",
            op: "union",
            script: "res = cyl(1, 4, segs=32) | add(cyl(1, 4, segs=32, axis=x))",
            expected_vol: 2.0 * cyl_32_r1_h4 - steinmetz_inter,
            vol_tol: 0.25,
            expect_empty: false,
        },
        CorpusCase {
            id: "15_steinmetz_cyls_intersect",
            op: "intersect",
            script: "res = cyl(1, 4, segs=32) | intersect(cyl(1, 4, segs=32, axis=x))",
            expected_vol: steinmetz_inter,
            vol_tol: 0.25,
            expect_empty: false,
        },
        // 16. Inscribed cylinder tangent to all 4 side faces and coplanar with top/bottom caps.
        CorpusCase {
            id: "16_inscribed_tangent_cyl_diff",
            op: "diff",
            script: "res = box(2, 2, 2) | cut(cyl(1, 2, segs=32))",
            expected_vol: 8.0 - cyl_32_r1_h2,
            vol_tol: 0.05,
            expect_empty: false,
        },
    ]
}

fn eval_case(kernel: &FormaKernel, case: &CorpusCase) -> CaseResult {
    let strict_opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    let t0 = Instant::now();
    let res = kernel.eval_observed(case.script, Dialect::Pipe, &strict_opts);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    match res {
        Ok(out) => {
            let vol = model_signed_volume(&out.model);
            let obs = out.observation.as_deref().unwrap_or("");
            let wt_ok = obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0");
            let has_topo_warn = out.warnings.iter().any(|w| {
                w.contains("invalid solid")
                    || w.contains("overlapping")
                    || w.contains("self-intersecting")
                    || w.contains("is empty")
            });
            let manifold = wt_ok && !has_topo_warn;
            let vol_ok = (vol - case.expected_vol).abs() <= case.vol_tol;
            let manifold_detail = if manifold {
                "WT=ok NM=0 B=0".to_owned()
            } else if !out.warnings.is_empty() {
                out.warnings.join("; ")
            } else {
                obs.lines().nth(1).unwrap_or(obs).to_owned()
            };
            let used_fallback = out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE))
                || obs.contains(FALLBACK_NOTE);
            let status_text = if used_fallback {
                "ok (manifold fallback)".to_owned()
            } else {
                "ok".to_owned()
            };
            CaseResult {
                id: case.id,
                op: case.op,
                ok: true,
                status_text,
                manifold,
                manifold_detail,
                volume: Some(vol),
                expected_vol: case.expected_vol,
                vol_ok,
                used_fallback,
                ms,
            }
        }
        Err(err) => {
            let err_str = err.to_string();
            // For cases where an empty result is analytically expected (e.g. A - A),
            // strict_manifold intentionally rejects empty solids; check non-strict to confirm
            // forma produced an exact empty solid cleanly.
            if case.expect_empty && err_str.contains("empty result") {
                let lax_opts = EvalOpts {
                    strict_manifold: false,
                    ..EvalOpts::default()
                };
                let lax = kernel.eval_observed(case.script, Dialect::Pipe, &lax_opts);
                if let Ok(out) = lax {
                    let vol = model_signed_volume(&out.model);
                    let faces = out.model.total_faces();
                    let used_fallback = out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE));
                    if faces == 0 && vol.abs() <= case.vol_tol {
                        return CaseResult {
                            id: case.id,
                            op: case.op,
                            ok: true,
                            status_text: "ok (empty; strict rejects empty)".to_owned(),
                            manifold: true,
                            manifold_detail: "empty (0 faces)".to_owned(),
                            volume: Some(0.0),
                            expected_vol: 0.0,
                            vol_ok: true,
                            used_fallback,
                            ms,
                        };
                    }
                }
            }

            // Also probe non-strict to report volume / diagnostics if available.
            let lax_opts = EvalOpts {
                strict_manifold: false,
                ..EvalOpts::default()
            };
            let lax_vol = kernel
                .eval_observed(case.script, Dialect::Pipe, &lax_opts)
                .ok()
                .map(|o| model_signed_volume(&o.model));
            let short_err = err_str.replace('\n', " ").replace('|', "/");
            CaseResult {
                id: case.id,
                op: case.op,
                ok: false,
                status_text: format!("err: {short_err}"),
                manifold: false,
                manifold_detail: "fail".to_owned(),
                volume: lax_vol,
                expected_vol: case.expected_vol,
                vol_ok: false,
                used_fallback: false,
                ms,
            }
        }
    }
}

fn render_markdown_table(results: &[CaseResult]) -> String {
    let mut md = String::new();
    let title = if cfg!(all(feature = "manifold", not(target_os = "ios"))) {
        "# Boolean Robustness Corpus (forma 0.4.6 + Manifold fallback)\n\n"
    } else {
        "# Boolean Robustness Corpus (forma 0.4.6)\n\n"
    };
    md.push_str(title);
    md.push_str("| Case | Op | Status | Manifold | Volume | Expected | Vol OK | ms |\n");
    md.push_str("| --- | --- | --- | --- | ---: | ---: | --- | ---: |\n");
    for r in results {
        let vol_s = r
            .volume
            .map(|v| format!("{v:.6}"))
            .unwrap_or_else(|| "—".to_owned());
        let mf_s = if r.manifold {
            format!("yes ({})", r.manifold_detail)
        } else {
            format!("no ({})", r.manifold_detail)
        };
        let vol_ok_s = if r.vol_ok { "yes" } else { "no" };
        md.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {:.6} | {} | {:.2} |\n",
            r.id, r.op, r.status_text, mf_s, vol_s, r.expected_vol, vol_ok_s, r.ms
        ));
    }
    md
}

#[test]
fn boolean_robustness_corpus() {
    let kernel = FormaKernel::new();
    let cases = corpus_cases();
    assert!(cases.len() >= 12, "corpus must have at least 12 cases");

    let results: Vec<CaseResult> = cases.iter().map(|c| eval_case(&kernel, c)).collect();
    let table = render_markdown_table(&results);
    println!("\n{table}");

    if std::env::var_os("UPDATE_BOOLEAN_CORPUS").is_some() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/boolean_corpus.md");
        std::fs::write(&path, &table).expect("write boolean_corpus.md");
    }

    let manifold_enabled = cfg!(all(feature = "manifold", not(target_os = "ios")));
    let mut unexpected_failures = Vec::new();
    for r in &results {
        let passed = r.ok && r.manifold && r.vol_ok;
        let is_known_fail = KNOWN_FORMA_FAIL.contains(&r.id);
        if manifold_enabled {
            if !passed {
                unexpected_failures.push(format!(
                    "{} ({}): status={} manifold={} ({}) vol={:?} expected={:.6}",
                    r.id,
                    r.op,
                    r.status_text,
                    r.manifold,
                    r.manifold_detail,
                    r.volume,
                    r.expected_vol
                ));
            }
            if is_known_fail && !r.used_fallback {
                unexpected_failures.push(format!(
                    "{} ({}): expected Manifold fallback note",
                    r.id, r.op
                ));
            }
            if !is_known_fail && r.used_fallback {
                unexpected_failures.push(format!(
                    "{} ({}): unexpectedly took Manifold fallback on forma-handled case",
                    r.id, r.op
                ));
            }
        } else if !passed && !is_known_fail {
            unexpected_failures.push(format!(
                "{} ({}): status={} manifold={} ({}) vol={:?} expected={:.6}",
                r.id, r.op, r.status_text, r.manifold, r.manifold_detail, r.volume, r.expected_vol
            ));
        }
    }

    assert!(
        unexpected_failures.is_empty(),
        "Unexpected boolean corpus failures:\n{}",
        unexpected_failures.join("\n")
    );
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_rescues_known_forma_failures() {
    let kernel = FormaKernel::new();
    let cases = corpus_cases();
    let opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    for &fail_id in FORMER_FORMA_FAIL {
        let case = cases
            .iter()
            .find(|c| c.id == fail_id)
            .unwrap_or_else(|| panic!("missing corpus case {fail_id}"));
        let out = kernel
            .eval_observed_force_manifold_fallback(case.script, Dialect::Pipe, &opts)
            .unwrap_or_else(|e| panic!("fallback failed on `{fail_id}`: {e}"));
        let obs = out.observation.as_deref().unwrap_or("");
        assert!(
            obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0"),
            "case `{fail_id}` must be watertight via fallback: {obs}"
        );
        let vol = model_signed_volume(&out.model);
        assert!(
            (vol - case.expected_vol).abs() <= case.vol_tol,
            "case `{fail_id}` volume={vol:.6} expected={:.6} (tol={:.6})",
            case.expected_vol,
            case.vol_tol
        );
        assert!(
            out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)),
            "case `{fail_id}` must report `{FALLBACK_NOTE}`"
        );
    }
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_rescues_non_strict_invalid_boolean() {
    let kernel = FormaKernel::new();
    let lax_opts = EvalOpts {
        strict_manifold: false,
        ..EvalOpts::default()
    };
    let out = kernel
        .eval_observed_force_manifold_fallback(
            "res = box(2, 2, 2) | cut(box(2, 2, 2, at=(1, 0, 0.00001)))",
            Dialect::Pipe,
            &lax_opts,
        )
        .expect("non-strict near-coincident diff should succeed via manifold fallback");
    let obs = out.observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0"),
        "expected watertight manifold output in non-strict mode, got: {obs}"
    );
    assert!(
        out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)),
        "expected `{FALLBACK_NOTE}` warning, got: {:?}",
        out.warnings
    );
    let vol = model_signed_volume(&out.model);
    assert!(
        (vol - 4.00002).abs() <= 1e-3,
        "expected volume ~4.00002, got {vol}"
    );
}

#[test]
fn fallback_not_taken_for_forma_handled_cases() {
    let kernel = FormaKernel::new();
    let strict_opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    for script in [
        "res = box(2, 2, 2) | add(box(2, 2, 2, at=(1, 0, 0)))",
        "res = box(4, 4, 2) | cut(box(2, 2, 1, at=(0, 0, 0.5))) | cut(box(1, 1, 1.5, at=(0, 0, 0.25)))",
    ] {
        let out = kernel
            .eval_observed(script, Dialect::Pipe, &strict_opts)
            .unwrap_or_else(|e| panic!("forma-handled script failed: {e}"));
        let obs = out.observation.as_deref().unwrap_or("");
        assert!(
            !out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)) && !obs.contains(FALLBACK_NOTE),
            "fallback must NOT be taken for forma-handled script `{script}`: warnings={:?} obs={obs}",
            out.warnings
        );
        assert!(
            out.model.parts[0].brep.is_some(),
            "forma primary path should preserve analytic B-Rep witness on `{script}`"
        );
    }
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_works_in_compact_dialect() {
    let kernel = FormaKernel::new();
    let strict_opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    let script = "new res box 2 2 2\nadd res box 2 2 2 @ 2 2 2\n";
    let out = kernel
        .eval_observed_force_manifold_fallback(script, Dialect::Compact, &strict_opts)
        .expect("compact touching-vertex union must pass via manifold fallback");
    let obs = out.observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0"),
        "{obs}"
    );
    assert!(
        out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)),
        "expected fallback note in compact dialect, got {:?}",
        out.warnings
    );
    let vol = model_signed_volume(&out.model);
    assert!((vol - 16.0).abs() <= 1e-3, "expected vol 16.0, got {vol}");
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_utf8_pipe_dialect() {
    let kernel = FormaKernel::new();
    let strict_opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    // Pipe dialect identifiers are ASCII-only in sculta-lang, so exercise non-ASCII in both
    // comments and a material string literal carried through a local-alias rewrite into output.
    let script = "\
# 2×2 — größe
_base = box(2, 2, 2)
res = _base | add(box(2, 2, 2, at=(2, 2, 2))) | material(\"größe — 2×2\")
";
    let out = kernel
        .eval_observed_force_manifold_fallback(script, Dialect::Pipe, &strict_opts)
        .expect("pipe touching-vertex union with UTF-8 comment & material must succeed");
    let obs = out.observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0"),
        "{obs}"
    );
    assert!(
        out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)),
        "expected `{FALLBACK_NOTE}` warning, got {:?}",
        out.warnings
    );
    let vol = model_signed_volume(&out.model);
    assert!((vol - 16.0).abs() <= 1e-3, "expected vol 16.0, got {vol}");
    let part = out
        .model
        .parts
        .iter()
        .find(|p| p.name == "res")
        .expect("expected part `res`");
    assert_eq!(
        part.material.name, "größe — 2×2",
        "non-ASCII material name must survive fallback intact"
    );
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_utf8_compact_dialect() {
    let kernel = FormaKernel::new();
    let strict_opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    // Compact dialect allows non-ASCII part names directly as well as non-ASCII `#` comments
    // (including inline `#` comments on part-to-part boolean lines).
    let script = "\
# 2×2 — größe
new größe box 2 2 2
new klötz box 2 2 2 @ 2 2 2
add größe klötz # 2×2 — größe
";
    let out = kernel
        .eval_observed_force_manifold_fallback(script, Dialect::Compact, &strict_opts)
        .expect("compact touching-vertex union with UTF-8 comment & part name must succeed");
    let obs = out.observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0"),
        "{obs}"
    );
    assert!(
        obs.contains("größe"),
        "expected non-ASCII part name `größe` in observation, got: {obs}"
    );
    assert!(
        out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)),
        "expected `{FALLBACK_NOTE}` warning, got {:?}",
        out.warnings
    );
    let vol = model_signed_volume(&out.model);
    assert!((vol - 16.0).abs() <= 1e-3, "expected vol 16.0, got {vol}");
    assert!(
        out.model.parts.iter().any(|p| p.name == "größe"),
        "expected non-ASCII part name `größe` in model parts, got: {:?}",
        out.model.parts.iter().map(|p| &p.name).collect::<Vec<_>>()
    );
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_compact_target_prefix_of_command() {
    let kernel = FormaKernel::new();
    let strict_opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    // Target `a` is a substring of the `add` command keyword; splitting must search after `add`.
    let script = "new a box 2 2 2\nadd a box 2 2 2 @ 2 2 2\n";
    let out = kernel
        .eval_observed_force_manifold_fallback(script, Dialect::Compact, &strict_opts)
        .expect("compact boolean with target `a` inside `add` must succeed via manifold fallback");
    let obs = out.observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("WT=ok") && obs.contains("NM=0") && obs.contains("B=0"),
        "{obs}"
    );
    assert!(
        out.warnings.iter().any(|w| w.contains(FALLBACK_NOTE)),
        "expected `{FALLBACK_NOTE}` warning, got {:?}",
        out.warnings
    );
    let vol = model_signed_volume(&out.model);
    assert!((vol - 16.0).abs() <= 1e-3, "expected vol 16.0, got {vol}");
    assert!(
        out.model.parts.iter().any(|p| p.name == "a"),
        "expected part named `a`"
    );
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_refuses_combined_tool_face_cap() {
    let kernel = FormaKernel::new();
    let opts = EvalOpts {
        strict_manifold: true,
        max_faces_per_part: 80,
        ..EvalOpts::default()
    };
    // Each box is 12 tris (<= 80), and all 10 instances sit at the touching-vertex offset
    // `(2, 2, 2)` so forma fails on the first touching-vertex union while the collapsed Manifold
    // output would only have 24 tris (<= 80). The precheck must still refuse the 120 combined
    // tool faces before batch_boolean runs.
    let script = "res = box(2, 2, 2) | add(box(2, 2, 2), at=[\
        (2, 2, 2), (2, 2, 2), (2, 2, 2), (2, 2, 2), (2, 2, 2),\
        (2, 2, 2), (2, 2, 2), (2, 2, 2), (2, 2, 2), (2, 2, 2)])";
    let err = kernel
        .eval_observed_force_manifold_fallback(script, Dialect::Pipe, &opts)
        .expect_err("combined tool faces (120 > 80) must be refused before batch_boolean");
    match err {
        KernelError::Refused(msg) => {
            assert!(
                msg.contains("max_faces_per_part") && msg.contains("80"),
                "expected max_faces_per_part refusal message, got: {msg}"
            );
        }
        other => panic!("expected KernelError::Refused, got: {other:?}"),
    }
}

#[test]
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
fn manifold_fallback_honors_eval_deadline() {
    let kernel = FormaKernel::new();
    let opts = EvalOpts {
        strict_manifold: true,
        deadline: Some(Instant::now() - Duration::from_millis(1)),
        ..EvalOpts::default()
    };
    let script = "res = box(2, 2, 2) | add(box(2, 2, 2, at=(2, 2, 2)))";
    let err = kernel
        .eval_observed_force_manifold_fallback(script, Dialect::Pipe, &opts)
        .expect_err("expired deadline must abort fallback replay");
    assert_eq!(err, KernelError::Abandoned);
}
