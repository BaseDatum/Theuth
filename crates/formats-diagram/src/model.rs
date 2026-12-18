//! The normalized graph every diagram language parses into: what inspect, query, diff and
//! convert-to-json/dot work on.

use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Default, Serialize)]
pub struct Node {
    pub id: String,
    pub label: String,
    /// Kind within the diagram: "node", "class", "participant", "state", "entity", ...
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub label: String,
    pub directed: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Cluster {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diagnostic {
    /// 1-based source line, when the parser reports one.
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Graph {
    /// Diagram type: "digraph", "flowchart", "sequence", "class", ...
    pub diagram_type: String,
    pub directed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub clusters: Vec<Cluster>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, String>,
    /// Extra counts for diagram types that are not graphs (pie slices, gantt tasks, ...).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stats: BTreeMap<String, usize>,
    pub errors: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
}

impl Graph {
    pub fn new(diagram_type: &str, directed: bool) -> Self {
        Graph {
            diagram_type: diagram_type.into(),
            directed,
            ..Default::default()
        }
    }

    /// Adds a node unless one with this id exists; returns its index.
    #[cfg_attr(
        not(any(feature = "mermaid", feature = "plantuml", feature = "d2")),
        allow(dead_code)
    )]
    pub fn ensure_node(&mut self, id: &str, label: Option<&str>, kind: &str) -> usize {
        if let Some(i) = self.nodes.iter().position(|n| n.id == id) {
            if let Some(l) = label
                && !l.is_empty()
            {
                self.nodes[i].label = l.to_string();
            }
            return i;
        }
        self.nodes.push(Node {
            id: id.to_string(),
            label: label.filter(|l| !l.is_empty()).unwrap_or(id).to_string(),
            kind: kind.to_string(),
            ..Default::default()
        });
        self.nodes.len() - 1
    }

    pub fn add_edge(&mut self, from: &str, to: &str, label: &str, directed: bool) -> &mut Edge {
        self.edges.push(Edge {
            from: from.to_string(),
            to: to.to_string(),
            label: label.to_string(),
            directed,
            ..Default::default()
        });
        self.edges.last_mut().expect("just pushed")
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// A DOT rendering of the normalized graph, carrying label, shape and colour attributes.
    pub fn to_dot(&self) -> String {
        self.to_dot_ordered().0
    }

    /// [`Self::to_dot`] plus the node ids in the order the DOT declares them (layout-rs numbers its nodes in
    /// order of first appearance, so index `i` of its layout is `order[i]`).
    pub fn to_dot_ordered(&self) -> (String, Vec<String>) {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut out = String::new();
        let kw = if self.directed { "digraph" } else { "graph" };
        let arrow = if self.directed { "->" } else { "--" };
        out.push_str(&format!(
            "{kw} {} {{\n",
            dot_id(self.title.as_deref().unwrap_or("G"))
        ));
        for (k, v) in &self.attrs {
            if DOT_GRAPH_ATTRS.contains(&k.as_str()) {
                out.push_str(&format!("  {}={};\n", dot_id(k), dot_id(v)));
            }
        }
        // Nodes grouped by cluster, clusters nested by parent.
        let mut children: BTreeMap<Option<&str>, Vec<&Cluster>> = BTreeMap::new();
        for c in &self.clusters {
            children.entry(c.parent.as_deref()).or_default().push(c);
        }
        fn emit(
            g: &Graph,
            cluster: Option<&str>,
            children: &BTreeMap<Option<&str>, Vec<&Cluster>>,
            depth: usize,
            out: &mut String,
            order: &mut Vec<String>,
        ) {
            let pad = "  ".repeat(depth);
            for n in g.nodes.iter().filter(|n| n.cluster.as_deref() == cluster) {
                // Record shapes keep their raw `{a|b}` label; the display label flattens it.
                let record = matches!(
                    n.attrs.get("shape").map(String::as_str),
                    Some("record" | "Mrecord")
                );
                let label = match n.attrs.get("label") {
                    Some(raw) if record => raw.clone(),
                    _ => n.label.clone(),
                };
                let mut attrs = vec![("label".to_string(), label)];
                for (k, v) in &n.attrs {
                    if DOT_NODE_ATTRS.contains(&k.as_str()) && k != "label" {
                        attrs.push((k.clone(), v.clone()));
                    }
                }
                out.push_str(&format!(
                    "{pad}{} [{}];\n",
                    dot_id(&n.id),
                    dot_attrs(&attrs)
                ));
                order.push(n.id.clone());
            }
            for c in children.get(&cluster).into_iter().flatten() {
                out.push_str(&format!(
                    "{pad}subgraph {} {{\n",
                    dot_id(&cluster_name(&c.id))
                ));
                out.push_str(&format!("{pad}  label={};\n", dot_id(&c.label)));
                emit(g, Some(c.id.as_str()), children, depth + 1, out, order);
                out.push_str(&format!("{pad}}}\n"));
            }
        }
        emit(self, None, &children, 1, &mut out, &mut order);
        // Nodes whose cluster id names no cluster would otherwise be lost.
        for n in &self.nodes {
            if let Some(c) = &n.cluster
                && !self.clusters.iter().any(|k| &k.id == c)
            {
                out.push_str(&format!(
                    "  {} [label={}];\n",
                    dot_id(&n.id),
                    dot_id(&n.label)
                ));
                order.push(n.id.clone());
            }
        }
        // An edge to a cluster (Mermaid allows `a --> subgraph1`) attaches to a member node, clipped at the
        // cluster border with lhead/ltail as Graphviz does.
        let member_of = |cluster: &str| -> Option<&str> {
            let mut stack = vec![cluster];
            while let Some(c) = stack.pop() {
                if let Some(n) = self.nodes.iter().find(|n| n.cluster.as_deref() == Some(c)) {
                    return Some(n.id.as_str());
                }
                stack.extend(
                    self.clusters
                        .iter()
                        .filter(|k| k.parent.as_deref() == Some(c))
                        .map(|k| k.id.as_str()),
                );
            }
            None
        };
        let is_node = |id: &str| self.nodes.iter().any(|n| n.id == id);
        let mut compound = false;
        for e in &self.edges {
            let mut attrs = Vec::new();
            if !e.label.is_empty() {
                attrs.push(("label".to_string(), e.label.clone()));
            }
            for (k, v) in &e.attrs {
                if DOT_EDGE_ATTRS.contains(&k.as_str()) && k != "label" {
                    attrs.push((k.clone(), v.clone()));
                }
            }
            if self.directed && !e.directed {
                attrs.push(("dir".into(), "none".into()));
            }
            let mut ends = [e.from.as_str(), e.to.as_str()];
            for (i, key) in [(0, "ltail"), (1, "lhead")] {
                let id = ends[i];
                if !is_node(id)
                    && self.clusters.iter().any(|c| c.id == id)
                    && let Some(m) = member_of(id)
                {
                    attrs.push((key.to_string(), cluster_name(id)));
                    ends[i] = m;
                    compound = true;
                }
            }
            let tail = if attrs.is_empty() {
                String::new()
            } else {
                format!(" [{}]", dot_attrs(&attrs))
            };
            out.push_str(&format!(
                "  {} {arrow} {}{tail};\n",
                dot_id(ends[0]),
                dot_id(ends[1])
            ));
        }
        if compound {
            out.push_str("  compound=true;\n");
        }
        out.push_str("}\n");
        (out, order)
    }
}

/// The DOT subgraph name of a cluster: DOT's own `cluster…` ids stay as they are.
fn cluster_name(id: &str) -> String {
    if id.starts_with("cluster") {
        id.to_string()
    } else {
        format!("cluster_{id}")
    }
}

const DOT_GRAPH_ATTRS: &[&str] = &["rankdir", "bgcolor", "label", "fontname", "splines"];
const DOT_NODE_ATTRS: &[&str] = &[
    "shape",
    "color",
    "fillcolor",
    "style",
    "fontcolor",
    "fontname",
    "fontsize",
    "width",
    "height",
];
const DOT_EDGE_ATTRS: &[&str] = &[
    "color",
    "style",
    "fontcolor",
    "arrowhead",
    "arrowtail",
    "dir",
    "penwidth",
];

pub fn dot_id(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.chars().next().is_some_and(|c| c.is_ascii_digit());
    if plain {
        s.to_string()
    } else {
        let mut q = String::with_capacity(s.len() + 2);
        q.push('"');
        for c in s.chars() {
            match c {
                '"' => q.push_str("\\\""),
                '\\' => q.push_str("\\\\"),
                '\n' => q.push_str("\\n"),
                '\r' => {}
                c => q.push(c),
            }
        }
        q.push('"');
        q
    }
}

fn dot_attrs(attrs: &[(String, String)]) -> String {
    attrs
        .iter()
        .map(|(k, v)| format!("{}={}", dot_id(k), dot_id(v)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Structural diff of two graphs: nodes by id, edges by (from, to, occurrence), clusters by id.
pub fn diff(a: &Graph, b: &Graph) -> Value {
    let an: HashMap<&str, &Node> = a.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let bn: HashMap<&str, &Node> = b.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let added_nodes: Vec<Value> = b
        .nodes
        .iter()
        .filter(|n| !an.contains_key(n.id.as_str()))
        .map(|n| json!({"id": n.id, "label": n.label}))
        .collect();
    let removed_nodes: Vec<Value> = a
        .nodes
        .iter()
        .filter(|n| !bn.contains_key(n.id.as_str()))
        .map(|n| json!({"id": n.id, "label": n.label}))
        .collect();
    let mut relabelled_nodes = Vec::new();
    let mut changed_nodes = Vec::new();
    for n in &a.nodes {
        if let Some(m) = bn.get(n.id.as_str()) {
            if n.label != m.label {
                relabelled_nodes.push(json!({"id": n.id, "before": n.label, "after": m.label}));
            }
            let mut changes = serde_json::Map::new();
            if n.kind != m.kind {
                changes.insert("kind".into(), json!({"before": n.kind, "after": m.kind}));
            }
            if n.cluster != m.cluster {
                changes.insert(
                    "cluster".into(),
                    json!({"before": n.cluster, "after": m.cluster}),
                );
            }
            for (k, before, after) in map_changes(&n.attrs, &m.attrs) {
                changes.insert(k, json!({"before": before, "after": after}));
            }
            if !changes.is_empty() {
                changed_nodes.push(json!({"id": n.id, "changes": changes}));
            }
        }
    }

    // Edges: key (from, to, k-th occurrence) so parallel edges pair up in order.
    fn keyed(g: &Graph) -> Vec<((String, String, usize), &Edge)> {
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        g.edges
            .iter()
            .map(|e| {
                let k = (e.from.clone(), e.to.clone());
                let n = seen.entry(k.clone()).or_insert(0);
                *n += 1;
                ((k.0, k.1, *n), e)
            })
            .collect()
    }
    let ae = keyed(a);
    let be = keyed(b);
    let ae_map: HashMap<_, _> = ae.iter().map(|(k, e)| (k.clone(), *e)).collect();
    let be_map: HashMap<_, _> = be.iter().map(|(k, e)| (k.clone(), *e)).collect();
    let edge_json = |e: &Edge| json!({"from": e.from, "to": e.to, "label": e.label});
    let added_edges: Vec<Value> = be
        .iter()
        .filter(|(k, _)| !ae_map.contains_key(k))
        .map(|(_, e)| edge_json(e))
        .collect();
    let removed_edges: Vec<Value> = ae
        .iter()
        .filter(|(k, _)| !be_map.contains_key(k))
        .map(|(_, e)| edge_json(e))
        .collect();
    let mut relabelled_edges = Vec::new();
    let mut changed_edges = Vec::new();
    for (k, e) in &ae {
        if let Some(f) = be_map.get(k) {
            if e.label != f.label {
                relabelled_edges
                    .push(json!({"from": e.from, "to": e.to, "before": e.label, "after": f.label}));
            }
            let changes: serde_json::Map<String, Value> = map_changes(&e.attrs, &f.attrs)
                .into_iter()
                .map(|(k, b, a)| (k, json!({"before": b, "after": a})))
                .collect();
            if !changes.is_empty() {
                changed_edges.push(json!({"from": e.from, "to": e.to, "changes": changes}));
            }
        }
    }

    let ac: HashMap<&str, &Cluster> = a.clusters.iter().map(|c| (c.id.as_str(), c)).collect();
    let bc: HashMap<&str, &Cluster> = b.clusters.iter().map(|c| (c.id.as_str(), c)).collect();
    let added_clusters: Vec<&str> = b
        .clusters
        .iter()
        .filter(|c| !ac.contains_key(c.id.as_str()))
        .map(|c| c.id.as_str())
        .collect();
    let removed_clusters: Vec<&str> = a
        .clusters
        .iter()
        .filter(|c| !bc.contains_key(c.id.as_str()))
        .map(|c| c.id.as_str())
        .collect();
    let relabelled_clusters: Vec<Value> = a
        .clusters
        .iter()
        .filter_map(|c| {
            let d = bc.get(c.id.as_str())?;
            (c.label != d.label).then(|| json!({"id": c.id, "before": c.label, "after": d.label}))
        })
        .collect();

    let identical = added_nodes.is_empty()
        && removed_nodes.is_empty()
        && relabelled_nodes.is_empty()
        && changed_nodes.is_empty()
        && added_edges.is_empty()
        && removed_edges.is_empty()
        && relabelled_edges.is_empty()
        && changed_edges.is_empty()
        && added_clusters.is_empty()
        && removed_clusters.is_empty()
        && relabelled_clusters.is_empty()
        && a.diagram_type == b.diagram_type;
    json!({
        "identical": identical,
        "diagram_type": {"before": a.diagram_type, "after": b.diagram_type},
        "counts": {
            "before": {"nodes": a.nodes.len(), "edges": a.edges.len(), "clusters": a.clusters.len()},
            "after": {"nodes": b.nodes.len(), "edges": b.edges.len(), "clusters": b.clusters.len()},
        },
        "nodes": {"added": added_nodes, "removed": removed_nodes, "relabelled": relabelled_nodes, "changed": changed_nodes},
        "edges": {"added": added_edges, "removed": removed_edges, "relabelled": relabelled_edges, "changed": changed_edges},
        "clusters": {"added": added_clusters, "removed": removed_clusters, "relabelled": relabelled_clusters},
    })
}

fn map_changes(
    a: &BTreeMap<String, String>,
    b: &BTreeMap<String, String>,
) -> Vec<(String, Option<String>, Option<String>)> {
    let mut out = Vec::new();
    for (k, v) in a {
        match b.get(k) {
            Some(w) if w == v => {}
            other => out.push((k.clone(), Some(v.clone()), other.cloned())),
        }
    }
    for (k, w) in b {
        if !a.contains_key(k) {
            out.push((k.clone(), None, Some(w.clone())));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_pairs_parallel_edges_and_reports_relabels() {
        let mut a = Graph::new("digraph", true);
        a.ensure_node("x", Some("X"), "node");
        a.ensure_node("y", None, "node");
        a.add_edge("x", "y", "one", true);
        a.add_edge("x", "y", "two", true);
        let mut b = a.clone();
        b.nodes[0].label = "Ex".into();
        b.edges[1].label = "deux".into();
        b.ensure_node("z", None, "node");
        b.add_edge("y", "z", "", true);
        let d = diff(&a, &b);
        assert_eq!(d["identical"], false);
        assert_eq!(d["nodes"]["added"][0]["id"], "z");
        assert_eq!(d["nodes"]["relabelled"][0]["after"], "Ex");
        assert_eq!(d["edges"]["relabelled"].as_array().unwrap().len(), 1);
        assert_eq!(d["edges"]["relabelled"][0]["after"], "deux");
        assert_eq!(d["edges"]["added"][0]["to"], "z");
        assert!(diff(&a, &a)["identical"].as_bool().unwrap());
    }

    #[test]
    fn to_dot_quotes_ids_and_nests_clusters() {
        let mut g = Graph::new("flowchart", true);
        g.clusters.push(Cluster {
            id: "c1".into(),
            label: "Group 1".into(),
            ..Default::default()
        });
        let i = g.ensure_node("a b", Some("A \"B\""), "node");
        g.nodes[i].cluster = Some("c1".into());
        g.ensure_node("c", None, "node");
        g.add_edge("a b", "c", "go", true);
        let dot = g.to_dot();
        assert!(dot.contains("subgraph cluster_c1 {"), "{dot}");
        assert!(dot.contains("\"a b\" [label=\"A \\\"B\\\"\"]"), "{dot}");
        assert!(dot.contains("\"a b\" -> c [label=go];"), "{dot}");
    }
}
