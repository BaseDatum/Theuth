//! Deterministic 3D force layout for position-less [`GraphLayer`]s (design O2).
//!
//! When a `.scene3d` graph omits `node.pos`, the server-side PNG path resolves
//! deterministic 3D coordinates using a fixed-seed, fixed-iteration force solver
//! so identical specs always produce byte-identical renders without a browser.

use std::collections::HashMap;
use std::f64::consts::PI;

use crate::scene::{GraphLayer, Layer, Scene3d};

/// Fixed PRNG seed shared with the UI's seeded graph layout.
pub const DEFAULT_LAYOUT_SEED: u32 = 0x5EED_3D01;
/// Fixed simulation iterations for deterministic convergence.
pub const DEFAULT_LAYOUT_ITERATIONS: usize = 120;

/// Mulberry32 deterministic PRNG (identical arithmetic in Rust and TypeScript).
#[derive(Clone, Debug)]
struct Mulberry32 {
    state: u32,
}

impl Mulberry32 {
    fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    fn next_f64(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x6D2B_79F5);
        let mut t = self.state;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        let out = t ^ (t >> 14);
        f64::from(out) / 4_294_967_296.0
    }
}

/// Fill in deterministic 3D positions for any node in `graph` whose `pos` is `None`.
///
/// Nodes with explicit `pos: Some(..)` are treated as pinned anchors.
/// Returns `true` if one or more nodes were laid out, `false` if all nodes already had `pos`.
pub fn layout_graph(graph: &mut GraphLayer) -> bool {
    let n = graph.nodes.len();
    if n == 0 || graph.nodes.iter().all(|node| node.pos.is_some()) {
        return false;
    }

    let mut rng = Mulberry32::new(DEFAULT_LAYOUT_SEED);
    let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    let mut pos: Vec<[f64; 3]> = Vec::with_capacity(n);
    let mut vel: Vec<[f64; 3]> = vec![[0.0; 3]; n];
    let mut pinned: Vec<bool> = Vec::with_capacity(n);

    // Golden-angle spherical phyllotaxis with deterministic seeded radial jitter.
    let golden_angle = PI * (3.0 - 5.0_f64.sqrt());
    let base_radius = (n as f64).cbrt().max(1.0) * 0.85;

    for (i, node) in graph.nodes.iter().enumerate() {
        id_to_idx.insert(node.id.as_str(), i);
        if let Some(p) = node.pos {
            pos.push(p);
            pinned.push(true);
        } else {
            let u = if n > 1 {
                1.0 - 2.0 * ((i as f64 + 0.5) / n as f64)
            } else {
                0.0
            };
            let r_xy = (1.0 - u * u).max(0.0).sqrt();
            let theta = golden_angle * (i as f64) + (rng.next_f64() - 0.5) * 0.25;
            let rad = base_radius * (0.75 + 0.5 * rng.next_f64());
            pos.push([rad * r_xy * theta.cos(), rad * u, rad * r_xy * theta.sin()]);
            pinned.push(false);
        }
    }

    let edges: Vec<(usize, usize)> = graph
        .edges
        .iter()
        .filter_map(|e| {
            let a = *id_to_idx.get(e.from.as_str())?;
            let b = *id_to_idx.get(e.to.as_str())?;
            if a != b { Some((a, b)) } else { None }
        })
        .collect();

    let mut alpha = 1.0_f64;
    let alpha_decay = 1.0 - 0.001_f64.powf(1.0 / DEFAULT_LAYOUT_ITERATIONS as f64);
    let velocity_keep = 0.6_f64;
    let charge_strength = 0.28_f64;
    let link_distance = 0.9_f64;
    let link_strength = 0.35_f64;
    let center_strength = 0.05_f64;

    // For large graphs (> 400 nodes), stride repulsion deterministically to stay O(N * 200).
    let repulse_stride = if n > 400 { (n / 200).max(1) } else { 1 };
    let repulse_scale = repulse_stride as f64;

    for iter in 0..DEFAULT_LAYOUT_ITERATIONS {
        // 1. Many-body Coulomb repulsion.
        let offset = iter % repulse_stride;
        for i in 0..n {
            let mut j = i + 1 + offset;
            while j < n {
                let dx = pos[j][0] - pos[i][0];
                let dy = pos[j][1] - pos[i][1];
                let dz = pos[j][2] - pos[i][2];
                let dist_sq = dx * dx + dy * dy + dz * dz + 0.04;
                let dist = dist_sq.sqrt();
                let f = (charge_strength * repulse_scale * alpha) / dist_sq;
                let fx = (dx / dist) * f;
                let fy = (dy / dist) * f;
                let fz = (dz / dist) * f;

                if !pinned[i] {
                    vel[i][0] -= fx;
                    vel[i][1] -= fy;
                    vel[i][2] -= fz;
                }
                if !pinned[j] {
                    vel[j][0] += fx;
                    vel[j][1] += fy;
                    vel[j][2] += fz;
                }
                j += repulse_stride;
            }
        }

        // 2. Spring attraction along edges.
        for &(a, b) in &edges {
            let dx = pos[b][0] - pos[a][0];
            let dy = pos[b][1] - pos[a][1];
            let dz = pos[b][2] - pos[a][2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-4);
            let stretch = (dist - link_distance) / dist;
            let f = stretch * link_strength * alpha;
            let fx = dx * f;
            let fy = dy * f;
            let fz = dz * f;
            if !pinned[a] {
                vel[a][0] += fx;
                vel[a][1] += fy;
                vel[a][2] += fz;
            }
            if !pinned[b] {
                vel[b][0] -= fx;
                vel[b][1] -= fy;
                vel[b][2] -= fz;
            }
        }

        // 3. Soft centering + velocity integration.
        for i in 0..n {
            if pinned[i] {
                continue;
            }
            vel[i][0] = (vel[i][0] - pos[i][0] * center_strength * alpha) * velocity_keep;
            vel[i][1] = (vel[i][1] - pos[i][1] * center_strength * alpha) * velocity_keep;
            vel[i][2] = (vel[i][2] - pos[i][2] * center_strength * alpha) * velocity_keep;

            // Clamp per-step displacement for numerical stability.
            let step_len =
                (vel[i][0] * vel[i][0] + vel[i][1] * vel[i][1] + vel[i][2] * vel[i][2]).sqrt();
            if step_len > 0.5 {
                let s = 0.5 / step_len;
                vel[i][0] *= s;
                vel[i][1] *= s;
                vel[i][2] *= s;
            }

            pos[i][0] += vel[i][0];
            pos[i][1] += vel[i][1];
            pos[i][2] += vel[i][2];
        }

        alpha += (0.0 - alpha) * alpha_decay;
    }

    // Re-center unpinned graphs cleanly around the origin.
    if pinned.iter().all(|&p| !p) && !pos.is_empty() {
        let inv_n = 1.0 / (pos.len() as f64);
        let mut mean = [0.0; 3];
        for p in &pos {
            mean[0] += p[0] * inv_n;
            mean[1] += p[1] * inv_n;
            mean[2] += p[2] * inv_n;
        }
        for p in &mut pos {
            p[0] -= mean[0];
            p[1] -= mean[1];
            p[2] -= mean[2];
        }
    }

    for (node, p) in graph.nodes.iter_mut().zip(pos) {
        if node.pos.is_none() {
            node.pos = Some([
                if p[0].is_finite() { p[0] } else { 0.0 },
                if p[1].is_finite() { p[1] } else { 0.0 },
                if p[2].is_finite() { p[2] } else { 0.0 },
            ]);
        }
    }

    true
}

/// Clone `scene` and deterministically lay out any [`Layer::Graph`] that has nodes without `pos`.
///
/// Returns `(resolved_scene, any_laid_out)`.
pub fn resolve_graph_layouts(scene: &Scene3d) -> (Scene3d, bool) {
    let mut out = scene.clone();
    let mut changed = false;
    for layer in &mut out.layers {
        if let Layer::Graph(g) = layer
            && layout_graph(g)
        {
            changed = true;
        }
    }
    (out, changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{GraphEdge, GraphNode};

    fn sample_unpositioned_graph() -> GraphLayer {
        GraphLayer {
            nodes: vec![
                GraphNode {
                    id: "a".into(),
                    label: Some("A".into()),
                    pos: None,
                    size: None,
                    color: None,
                },
                GraphNode {
                    id: "b".into(),
                    label: Some("B".into()),
                    pos: None,
                    size: None,
                    color: None,
                },
                GraphNode {
                    id: "c".into(),
                    label: Some("C".into()),
                    pos: None,
                    size: None,
                    color: None,
                },
                GraphNode {
                    id: "d".into(),
                    label: Some("D".into()),
                    pos: None,
                    size: None,
                    color: None,
                },
            ],
            edges: vec![
                GraphEdge {
                    from: "a".into(),
                    to: "b".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
                GraphEdge {
                    from: "b".into(),
                    to: "c".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
                GraphEdge {
                    from: "c".into(),
                    to: "d".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
                GraphEdge {
                    from: "d".into(),
                    to: "a".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
            ],
        }
    }

    #[test]
    fn layout_is_deterministic_and_non_degenerate() {
        let mut g1 = sample_unpositioned_graph();
        let mut g2 = sample_unpositioned_graph();
        assert!(layout_graph(&mut g1));
        assert!(layout_graph(&mut g2));
        assert_eq!(g1.nodes, g2.nodes);

        // Verify all nodes are distinct and finite.
        for (i, n) in g1.nodes.iter().enumerate() {
            let p = n.pos.expect("position assigned");
            assert!(p.iter().all(|v| v.is_finite()));
            for other in &g1.nodes[(i + 1)..] {
                let q = other.pos.expect("position assigned");
                let dist = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2))
                    .sqrt();
                assert!(dist > 0.05, "nodes collapsed together: {dist}");
            }
        }
    }

    #[test]
    fn layout_preserves_pinned_nodes() {
        let mut g = sample_unpositioned_graph();
        g.nodes[0].pos = Some([3.0, -2.0, 1.0]);
        assert!(layout_graph(&mut g));
        assert_eq!(g.nodes[0].pos, Some([3.0, -2.0, 1.0]));
        assert!(g.nodes[1].pos.is_some());
    }
}
