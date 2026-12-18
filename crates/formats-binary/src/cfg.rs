//! Control-flow graph of one function: basic blocks from a bounded decode, edges from branch flow, and a layered
//! SVG drawing (blocks top-down by depth from the entry, back edges routed down the left side).

use crate::disasm::{Flow, Insn};
use crate::{hex, xml_esc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) struct Block {
    pub start: u64,
    pub insns: Vec<Insn>,
}

impl Block {
    pub(crate) fn end(&self) -> u64 {
        self.insns
            .last()
            .map(|i| i.addr + i.bytes.len() as u64)
            .unwrap_or(self.start)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum EdgeKind {
    /// Conditional branch taken.
    Taken,
    /// Conditional branch not taken.
    NotTaken,
    /// Unconditional jump.
    Jump,
    /// Straight-line fall into the next block (a leader split the run).
    Fall,
}

impl EdgeKind {
    fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Taken => "taken",
            EdgeKind::NotTaken => "not_taken",
            EdgeKind::Jump => "jump",
            EdgeKind::Fall => "fallthrough",
        }
    }
}

pub(crate) struct Cfg {
    pub blocks: Vec<Block>,
    pub edges: Vec<(usize, usize, EdgeKind)>,
    /// Branch targets outside the function (tail calls, shared epilogues).
    pub external: Vec<(usize, u64)>,
    pub calls: BTreeSet<u64>,
    pub indirect: usize,
}

/// Split `insns` (one function, address order) into blocks.
pub(crate) fn build(insns: Vec<Insn>) -> Cfg {
    let (lo, hi) = match (insns.first(), insns.last()) {
        (Some(a), Some(b)) => (a.addr, b.addr + b.bytes.len() as u64),
        _ => {
            return Cfg {
                blocks: Vec::new(),
                edges: Vec::new(),
                external: Vec::new(),
                calls: BTreeSet::new(),
                indirect: 0,
            }
        }
    };
    let starts: BTreeSet<u64> = insns.iter().map(|i| i.addr).collect();
    let mut leaders = BTreeSet::from([lo]);
    let mut calls = BTreeSet::new();
    let mut indirect = 0;
    for (k, i) in insns.iter().enumerate() {
        match i.flow {
            Flow::Jump | Flow::CondJump => {
                if let Some(t) = i.target.filter(|t| starts.contains(t)) {
                    leaders.insert(t);
                }
            }
            Flow::Call => {
                if let Some(t) = i.target {
                    calls.insert(t);
                }
            }
            Flow::IndirectJump => indirect += 1,
            _ => {}
        }
        if i.flow.ends_block() {
            if let Some(n) = insns.get(k + 1) {
                leaders.insert(n.addr);
            }
        }
    }
    let mut blocks: Vec<Block> = Vec::new();
    for i in insns {
        if leaders.contains(&i.addr) || blocks.is_empty() {
            blocks.push(Block {
                start: i.addr,
                insns: Vec::new(),
            });
        }
        blocks.last_mut().expect("block").insns.push(i);
    }
    let index: HashMap<u64, usize> = blocks
        .iter()
        .enumerate()
        .map(|(k, b)| (b.start, k))
        .collect();
    let mut edges = Vec::new();
    let mut external = Vec::new();
    for (k, b) in blocks.iter().enumerate() {
        let last = b.insns.last().expect("non-empty block");
        let next = index.get(&b.end()).copied();
        let mut to = |t: Option<u64>, kind: EdgeKind, edges: &mut Vec<(usize, usize, EdgeKind)>| {
            if let Some(t) = t {
                match index.get(&t) {
                    Some(&d) => edges.push((k, d, kind)),
                    None if t < lo || t >= hi => external.push((k, t)),
                    None => {}
                }
            }
        };
        match last.flow {
            Flow::Jump => to(last.target, EdgeKind::Jump, &mut edges),
            Flow::CondJump => {
                to(last.target, EdgeKind::Taken, &mut edges);
                if let Some(n) = next {
                    edges.push((k, n, EdgeKind::NotTaken));
                }
            }
            Flow::IndirectJump | Flow::Return | Flow::Stop => {}
            _ => {
                if let Some(n) = next {
                    edges.push((k, n, EdgeKind::Fall));
                }
            }
        }
    }
    Cfg {
        blocks,
        edges,
        external,
        calls,
        indirect,
    }
}

impl Cfg {
    pub(crate) fn to_json(&self, name_of: &dyn Fn(u64) -> Option<String>) -> Value {
        let blocks: Vec<Value> = self
            .blocks
            .iter()
            .enumerate()
            .map(|(k, b)| {
                json!({
                    "id": k,
                    "start": hex(b.start),
                    "end": hex(b.end()),
                    "insns": b.insns.len(),
                    "terminator": b.insns.last().map(|i| i.flow.as_str()),
                })
            })
            .collect();
        let edges: Vec<Value> = self
            .edges
            .iter()
            .map(|(a, b, k)| json!({"from": a, "to": b, "kind": k.as_str()}))
            .collect();
        let external: Vec<Value> = self
            .external
            .iter()
            .map(|(a, t)| json!({"from": a, "target": hex(*t), "name": name_of(*t)}))
            .collect();
        let calls: Vec<Value> = self
            .calls
            .iter()
            .map(|t| json!({"target": hex(*t), "name": name_of(*t)}))
            .collect();
        json!({"blocks": blocks, "edges": edges, "external_branches": external, "calls": calls, "indirect_jumps": self.indirect})
    }

    /// Depth of each block: longest forward path from the entry (back edges, found by DFS, ignored).
    fn layers(&self) -> Vec<usize> {
        let n = self.blocks.len();
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &(a, b, _) in &self.edges {
            succ[a].push(b);
        }
        let mut back = BTreeSet::new();
        let mut state = vec![0u8; n];
        let mut stack = vec![(0usize, 0usize)];
        if n > 0 {
            state[0] = 1;
        }
        while let Some((v, i)) = stack.pop() {
            if i < succ[v].len() {
                stack.push((v, i + 1));
                let w = succ[v][i];
                match state[w] {
                    0 => {
                        state[w] = 1;
                        stack.push((w, 0));
                    }
                    1 => {
                        back.insert((v, w));
                    }
                    _ => {}
                }
            } else {
                state[v] = 2;
            }
        }
        // Unreached blocks (after an indirect jump) start new roots in address order.
        let mut depth = vec![0usize; n];
        for _ in 0..n {
            let mut changed = false;
            for &(a, b, _) in &self.edges {
                if !back.contains(&(a, b)) && depth[b] < depth[a] + 1 {
                    depth[b] = depth[a] + 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        depth
    }

    /// Layered SVG. Each block lists up to `max_lines` instructions.
    pub(crate) fn svg(&self, title: &str, max_lines: usize) -> String {
        const CW: f64 = 7.2; // monospace char width at 12px
        const LH: f64 = 15.0;
        const PAD: f64 = 8.0;
        const VGAP: f64 = 46.0;
        const HGAP: f64 = 36.0;
        let depth = self.layers();
        let mut rows: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (k, d) in depth.iter().enumerate() {
            rows.entry(*d).or_default().push(k);
        }
        let lines: Vec<Vec<String>> = self
            .blocks
            .iter()
            .map(|b| {
                let mut v = vec![format!("{} ({} insns)", hex(b.start), b.insns.len())];
                for i in b.insns.iter().take(max_lines) {
                    let mut t = i.text.clone();
                    if let Some(n) = &i.note {
                        t.push_str(&format!("  ; {n}"));
                    }
                    if t.chars().count() > 72 {
                        t = t.chars().take(71).collect::<String>() + "…";
                    }
                    v.push(t);
                }
                if b.insns.len() > max_lines {
                    v.push(format!("… {} more", b.insns.len() - max_lines));
                }
                v
            })
            .collect();
        let size: Vec<(f64, f64)> = lines
            .iter()
            .map(|l| {
                let w =
                    l.iter().map(|s| s.chars().count()).max().unwrap_or(8) as f64 * CW + 2.0 * PAD;
                (w.max(120.0), l.len() as f64 * LH + 2.0 * PAD)
            })
            .collect();
        let margin = 40.0;
        let row_w: Vec<f64> = rows
            .values()
            .map(|r| {
                r.iter().map(|&k| size[k].0).sum::<f64>()
                    + HGAP * (r.len().saturating_sub(1)) as f64
            })
            .collect();
        let width = row_w.iter().cloned().fold(400.0, f64::max) + 2.0 * margin + 40.0;
        let mut pos = vec![(0.0f64, 0.0f64); self.blocks.len()];
        let mut y = 44.0;
        for (r, ks) in rows.values().enumerate() {
            let mut x = margin + 40.0 + (width - 2.0 * margin - 40.0 - row_w[r]) / 2.0;
            let h = ks.iter().map(|&k| size[k].1).fold(0.0, f64::max);
            for &k in ks {
                pos[k] = (x, y);
                x += size[k].0 + HGAP;
            }
            y += h + VGAP;
        }
        let height = y + 10.0;
        let mut s = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.0}" height="{height:.0}" viewBox="0 0 {width:.0} {height:.0}" font-family="Menlo, DejaVu Sans Mono, Consolas, monospace" font-size="12">
<defs>{}</defs>
<rect width="100%" height="100%" fill="#ffffff"/>
<text x="{margin}" y="26" font-size="15" font-weight="bold" fill="#111">{}</text>
"##,
            ["#2e7d32", "#c62828", "#1565c0", "#616161"]
                .iter()
                .enumerate()
                .map(|(k, c)| format!(r#"<marker id="a{k}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="{c}"/></marker>"#))
                .collect::<String>(),
            xml_esc(title)
        );
        let mut back_lane = 0.0f64;
        for &(a, b, kind) in &self.edges {
            let (k, color) = match kind {
                EdgeKind::Taken => (0, "#2e7d32"),
                EdgeKind::NotTaken => (1, "#c62828"),
                EdgeKind::Jump => (2, "#1565c0"),
                EdgeKind::Fall => (3, "#616161"),
            };
            let (ax, ay) = (pos[a].0 + size[a].0 / 2.0, pos[a].1 + size[a].1);
            let (bx, by) = (pos[b].0 + size[b].0 / 2.0, pos[b].1);
            if by > ay {
                let off = match kind {
                    EdgeKind::Taken => -10.0,
                    EdgeKind::NotTaken => 10.0,
                    _ => 0.0,
                };
                let (sx, ex) = (ax + off, bx + off / 2.0);
                let my = (ay + by) / 2.0;
                s.push_str(&format!(
                    r#"<path d="M{sx:.1},{ay:.1} C{sx:.1},{my:.1} {ex:.1},{my:.1} {ex:.1},{by:.1}" fill="none" stroke="{color}" stroke-width="1.6" marker-end="url(#a{k})"/>"#
                ));
            } else {
                // Back edge: out the left side of the source, up a lane, into the left side of the target.
                back_lane += 6.0;
                let lx = margin + 30.0 - back_lane.min(28.0);
                let (sy, ty) = (pos[a].1 + size[a].1 - 8.0, pos[b].1 + 10.0);
                let (sx, tx) = (pos[a].0, pos[b].0);
                s.push_str(&format!(
                    r#"<path d="M{sx:.1},{sy:.1} L{lx:.1},{sy:.1} L{lx:.1},{ty:.1} L{tx:.1},{ty:.1}" fill="none" stroke="{color}" stroke-width="1.6" stroke-dasharray="5,3" marker-end="url(#a{k})"/>"#
                ));
            }
            s.push('\n');
        }
        for (k, l) in lines.iter().enumerate() {
            let (x, y) = pos[k];
            let (w, h) = size[k];
            let term = self.blocks[k].insns.last().map(|i| i.flow);
            let fill = match term {
                Some(Flow::Return) => "#fff3e0",
                Some(Flow::Stop) => "#ffebee",
                _ if k == 0 => "#e8f5e9",
                _ => "#f5f7fa",
            };
            s.push_str(&format!(r##"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" rx="4" fill="{fill}" stroke="#90a4ae"/>"##));
            for (j, t) in l.iter().enumerate() {
                let ty = y + PAD + LH * (j as f64 + 0.8);
                let (weight, color) = if j == 0 {
                    ("bold", "#37474f")
                } else {
                    ("normal", "#111")
                };
                s.push_str(&format!(
                    r#"<text x="{:.1}" y="{ty:.1}" font-weight="{weight}" fill="{color}" xml:space="preserve">{}</text>"#,
                    x + PAD,
                    xml_esc(t)
                ));
            }
            s.push('\n');
        }
        s.push_str("</svg>\n");
        s
    }
}
