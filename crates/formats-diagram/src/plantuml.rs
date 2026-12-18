//! PlantUML via plantuml-core. Its parsed model gives the structure. Diagrams PlantUML draws with its own
//! layout (sequence, activity, mind map, WBS, gantt, timing, JSON/YAML, salt, ...) render through plantuml-core;
//! the ones it hands to Graphviz (class, object, use case, component, deployment, state) render through layout-rs
//! from the normalized graph, because plantuml-core's Graphviz backend (graphviz-pure) is EPL-2.0 without a GPL
//! secondary-licence notice and is left out.

use crate::model::{Cluster, Diagnostic, Graph};
use crate::{Backend, Theme, guarded};
use formats::{FmtError, FormatInfo, Op};
use plantuml_core::abel::{Entity, GroupType, LeafType};
use plantuml_core::classdiagram::ClassDiagram;
use plantuml_core::cucadiagram::CucaDiagram;
use plantuml_core::diagram::{Diagram, DiagramType};
use plantuml_core::mindmap::MindMapDiagram;
use plantuml_core::sequencediagram::SequenceDiagram;
use plantuml_core::sequencediagram::model::Event;
use plantuml_core::statediagram::StateDiagram;
use std::path::Path;
use std::rc::Rc;

pub struct PlantUml;

static INFO: FormatInfo = FormatInfo {
    id: "plantuml",
    name: "PlantUML",
    family: "diagram",
    extensions: &["puml", "plantuml", "pu", "iuml", "wsd"],
    used_for: "UML as text: sequence, class, use case, component, state, activity diagrams, mind maps, WBS, gantt.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png", "json", "dot"],
};

impl Backend for PlantUml {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let text = String::from_utf8_lossy(head);
        let has_start = text.lines().any(|l| l.trim_start().starts_with("@start"));
        match (
            INFO.extensions.contains(&formats::ext_of(path).as_str()),
            has_start,
        ) {
            (true, true) => 100,
            (true, false) => 60,
            (false, true) => 50,
            _ => 0,
        }
    }

    fn parse(&self, src: &str) -> Graph {
        match guarded("plantuml parse", || parse_inner(src)) {
            Ok(g) => g,
            Err(e) => {
                let mut g = Graph::new("unknown", true);
                g.errors.push(Diagnostic {
                    line: None,
                    message: e.to_string(),
                });
                g
            }
        }
    }

    fn render_svg(&self, src: &str, _theme: Theme) -> Result<(String, bool), FmtError> {
        let parsed = guarded("plantuml parse", || parse_diagram(src))?;
        let (diagram, _) = parsed.map_err(|d| {
            FmtError::Parse(match d.line {
                Some(l) => format!("line {l}: {}", d.message),
                None => d.message,
            })
        })?;
        if needs_graphviz(diagram.base().diagram_type) {
            let g = parse_inner(src);
            return crate::layout::layout_graph(&styled(&g)).map(|s| (s, false));
        }
        let src = src.to_string();
        let svg = guarded("plantuml render", move || plantuml_core::render(&src))?
            .map_err(|e| FmtError::Parse(e.to_string()))?;
        Ok((svg, false))
    }
}

/// Diagram types plantuml-core lays out with Graphviz.
fn needs_graphviz(t: DiagramType) -> bool {
    matches!(
        t,
        DiagramType::Class
            | DiagramType::Object
            | DiagramType::Description
            | DiagramType::State
            | DiagramType::Composite
    )
}

/// Preprocess and parse the first `@start…@end` block, as `plantuml_core::render` does.
fn parse_diagram(src: &str) -> Result<(Box<dyn Diagram>, Vec<Diagnostic>), Diagnostic> {
    use plantuml_core::command::UmlSource;
    use plantuml_core::tim::loader::{Defines, preprocess};
    let block = plantuml_core::preproc::split_blocks(src, &[])
        .into_iter()
        .next()
        .ok_or_else(|| Diagnostic {
            line: None,
            message: "no @start…@end block found".into(),
        })?;
    let pre = preprocess(
        block,
        &Defines::new(),
        Rc::new(plantuml_core::tim::resolver::BundledResolver),
        std::collections::HashMap::new(),
    );
    if let Some(e) = pre.error {
        return Err(Diagnostic {
            line: e.location.location().map(|l| l.position),
            message: e.message,
        });
    }
    let warnings = pre
        .artifact
        .warnings
        .iter()
        .map(|w| Diagnostic {
            line: None,
            message: w.join(" "),
        })
        .collect();
    let source = UmlSource::from_lines(pre.lines);
    // As `create_psystem`, but when every candidate factory fails, report the error that got furthest into the
    // source: `create_psystem` ranks by an internal score that often names the first line another factory rejected.
    let first = source.lines.first().map(|l| l.string()).unwrap_or_default();
    let types = DiagramType::find_start_types(first);
    let mut errors = Vec::new();
    for f in plantuml_core::psystem::factories() {
        if !types.contains(&f.diagram_type()) {
            continue;
        }
        match f.create(&source) {
            Ok(d) => return Ok((d, warnings)),
            Err(e) => errors.push(e),
        }
    }
    let best = errors.into_iter().max_by_key(|e| (e.position(), e.score));
    Err(match best {
        Some(e) => Diagnostic {
            line: Some(e.position()).filter(|&p| p > 0),
            message: e.message,
        },
        None => Diagnostic {
            line: Some(1),
            message: format!("unsupported diagram type: {first}"),
        },
    })
}

fn display_text(d: &plantuml_core::klimt::creole::display::Display) -> String {
    (0..d.size())
        .map(|i| d.text_at(i))
        .collect::<Vec<_>>()
        .join("\n")
}

fn type_name(t: DiagramType) -> String {
    match t {
        DiagramType::Description => "description".into(),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

fn parse_inner(src: &str) -> Graph {
    let (diagram, warnings) = match parse_diagram(src) {
        Ok(d) => d,
        Err(e) => {
            let mut g = Graph::new("unknown", true);
            g.errors.push(e);
            return g;
        }
    };
    let base = diagram.base();
    let mut g = Graph::new(&type_name(base.diagram_type), true);
    g.warnings = warnings;
    let title = display_text(&base.title.display);
    if !title.is_empty() {
        g.title = Some(title);
    }
    if src
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("left to right direction"))
    {
        g.attrs.insert("direction".into(), "left to right".into());
    }
    let any = diagram.as_any();
    if let Some(c) = any.downcast_ref::<ClassDiagram>() {
        if c.is_description() {
            g.diagram_type = "description".into();
        }
        cuca(&mut g, &c.cuca);
    } else if let Some(s) = any.downcast_ref::<StateDiagram>() {
        cuca(&mut g, &s.cuca);
    } else if let Some(s) = any.downcast_ref::<SequenceDiagram>() {
        sequence(&mut g, s);
    } else if let Some(m) = any.downcast_ref::<MindMapDiagram>() {
        mindmap(&mut g, m);
    } else if g.diagram_type == "activity" {
        activity_stats(&mut g, src);
    }
    g
}

fn kind_of(e: &Entity) -> String {
    match e.leaf_type() {
        Some(LeafType::Description) => {
            // Use case diagrams: actors, use cases, components share LeafType::Description; the symbol says which.
            e.usymbol()
                .and_then(|s| s.snames().last().map(|n| snake(&format!("{n:?}"))))
                .unwrap_or_else(|| "description".into())
        }
        Some(LeafType::CircleStart) => "start".into(),
        Some(LeafType::CircleEnd) => "end".into(),
        Some(t) => snake(&format!("{t:?}")),
        None => "node".into(),
    }
}

fn snake(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn cluster_id(e: &Entity) -> Option<String> {
    let p = e.parent_container()?;
    (!p.is_root() && p.group_type() != Some(GroupType::Root)).then(|| p.qualified_name())
}

fn cuca(g: &mut Graph, c: &CucaDiagram) {
    for grp in c.groups() {
        if grp.is_root() {
            continue;
        }
        let label = display_text(&grp.display());
        let mut cl = Cluster {
            id: grp.qualified_name(),
            label: if label.is_empty() { grp.name() } else { label },
            parent: cluster_id(&grp),
            ..Default::default()
        };
        if let Some(t) = grp.group_type() {
            cl.attrs.insert("type".into(), snake(&format!("{t:?}")));
        }
        g.clusters.push(cl);
    }
    for e in c.leafs() {
        let id = e.qualified_name();
        let label = display_text(&e.display());
        let kind = kind_of(&e);
        let label = match kind.as_str() {
            "start" | "end" => "[*]".to_string(),
            _ if label.is_empty() => e.name(),
            _ => label,
        };
        let i = g.ensure_node(&id, Some(&label), &kind);
        let n = &mut g.nodes[i];
        n.cluster = cluster_id(&e);
        n.line = e.location().map(|l| l.position);
        if let Some(s) = e.stereotype() {
            n.attrs.insert("stereotype".into(), format!("{s:?}"));
        }
        let data = e.get();
        let fields: Vec<String> = data
            .bodier
            .fields_to_display()
            .iter()
            .map(|m| m.display(true))
            .collect();
        let methods: Vec<String> = data
            .bodier
            .methods_to_display()
            .iter()
            .map(|m| m.display(true))
            .collect();
        if !fields.is_empty() {
            n.attrs.insert("attributes".into(), fields.join(", "));
        }
        if !methods.is_empty() {
            n.attrs.insert("methods".into(), methods.join(", "));
        }
        if fields.is_empty() && methods.is_empty() {
            let raw = data.bodier.raw_body_without_hidden();
            if !raw.is_empty() {
                n.attrs.insert("body".into(), raw.join(", "));
            }
        }
    }
    let known: std::collections::HashSet<String> = g
        .nodes
        .iter()
        .map(|n| n.id.clone())
        .chain(g.clusters.iter().map(|c| c.id.clone()))
        .collect();
    for l in c.links() {
        if l.is_invis() {
            continue;
        }
        let (a, b) = (l.entity1().qualified_name(), l.entity2().qualified_name());
        if !known.contains(&a) || !known.contains(&b) {
            continue;
        }
        let label = display_text(&l.label());
        let (relation, line) = link_kind(&format!("{:?}", l.type_()));
        let e = g.add_edge(&a, &b, &label, true);
        e.line = l.location().map(|x| x.position);
        e.attrs.insert("relation".into(), relation);
        e.attrs.insert("line".into(), line);
        if let Some(q) = l.quantifier1() {
            e.attrs.insert("cardinality_from".into(), q);
        }
        if let Some(q) = l.quantifier2() {
            e.attrs.insert("cardinality_to".into(), q);
        }
    }
}

/// (relation, line style) from a `LinkType` debug dump such as
/// `LinkType { decor1: None, decor2: Extends, middle: None, style: LinkStyle { kind: Dashed, .. } }`.
fn link_kind(debug: &str) -> (String, String) {
    let field = |name: &str| {
        debug
            .split(&format!("{name}: "))
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_alphanumeric()).next())
            .unwrap_or("None")
            .to_string()
    };
    let decors = [field("decor1"), field("decor2")];
    let relation = if decors.iter().any(|d| d == "Extends") {
        "extension"
    } else if decors.iter().any(|d| d == "Composition") {
        "composition"
    } else if decors
        .iter()
        .any(|d| d == "Agregation" || d == "Aggregation")
    {
        "aggregation"
    } else if decors.iter().any(|d| d.starts_with("Arrow")) {
        "dependency"
    } else {
        "association"
    };
    let line = match field("kind").as_str() {
        "Dashed" | "Dotted" => "dashed",
        "Bold" => "bold",
        _ => "solid",
    };
    (relation.to_string(), line.to_string())
}

fn sequence(g: &mut Graph, s: &SequenceDiagram) {
    let parts = s.participants();
    for p in parts {
        let i = g.ensure_node(
            &p.code,
            Some(&display_text(&p.display(false))),
            &snake(&format!("{:?}", p.participant_type)),
        );
        g.nodes[i].line = p.location.map(|l| l.position);
    }
    let code = |id: usize| parts.iter().find(|p| p.id == id).map(|p| p.code.clone());
    let mut seq = 0;
    let mut notes = 0;
    let mut groups = 0;
    for ev in s.events() {
        match ev {
            Event::Message(m) => {
                let (Some(a), Some(b)) = (code(m.p1), code(m.p2)) else {
                    continue;
                };
                seq += 1;
                let label = display_text(&m.core.label);
                let e = g.add_edge(&a, &b, &label, true);
                e.line = m.core.location.map(|l| l.position);
                e.attrs.insert("seq".into(), seq.to_string());
                let arrow = format!("{:?}", m.core.arrow_configuration);
                e.attrs.insert(
                    "line".into(),
                    if arrow.contains("body: Dotted") {
                        "dotted"
                    } else {
                        "solid"
                    }
                    .into(),
                );
            }
            Event::Note(_) => notes += 1,
            Event::Notes(n) => notes += n.len(),
            Event::Grouping(_) => groups += 1,
            _ => {}
        }
    }
    if notes > 0 {
        g.stats.insert("notes".into(), notes);
    }
    if groups > 0 {
        // Each alt/else/end line is one grouping event.
        g.stats.insert("grouping_events".into(), groups);
    }
}

fn mindmap(g: &mut Graph, m: &MindMapDiagram) {
    g.directed = false;
    for (mi, map) in m.mindmaps().iter().enumerate() {
        for (side, branch) in [("right", map.regular()), ("left", map.reverse())] {
            let id = |i: usize| {
                if i == 0 {
                    format!("m{mi}")
                } else {
                    format!("m{mi}-{side}{i}")
                }
            };
            for (i, idea) in branch.ideas.iter().enumerate() {
                if i == 0 && side == "left" && g.nodes.iter().any(|n| n.id == id(0)) {
                    continue;
                }
                let n = g.ensure_node(
                    &id(i),
                    Some(&display_text(&idea.label)),
                    if i == 0 { "root" } else { "idea" },
                );
                g.nodes[n]
                    .attrs
                    .insert("level".into(), idea.level.to_string());
                if i > 0 {
                    g.nodes[n].attrs.insert("side".into(), side.into());
                }
            }
            for (i, idea) in branch.ideas.iter().enumerate() {
                for &c in &idea.children {
                    g.add_edge(&id(i), &id(c), "", false);
                }
            }
        }
    }
}

/// Activity (new syntax) diagrams have no node/edge model in plantuml-core's API; count their statements.
fn activity_stats(g: &mut Graph, src: &str) {
    let mut in_action = false;
    for line in src.lines().map(str::trim) {
        let lower = line.to_ascii_lowercase();
        if in_action {
            in_action = !line.ends_with(';');
            continue;
        }
        let key = if line.starts_with(':') {
            in_action = !line.ends_with(';') && !line.ends_with(']') && !line.ends_with('|');
            "actions"
        } else if lower.starts_with("if ")
            || lower.starts_with("if(")
            || lower.starts_with("elseif")
        {
            "decisions"
        } else if lower.starts_with("while") || lower.starts_with("repeat") {
            "loops"
        } else if lower.starts_with("fork") || lower.starts_with("split") {
            "forks"
        } else if lower.starts_with('|') {
            "swimlane_switches"
        } else if lower == "start" || lower == "stop" || lower == "end" {
            "terminals"
        } else {
            continue;
        };
        *g.stats.entry(key.into()).or_default() += 1;
    }
}

/// Characters a layout-rs record label treats as structure.
fn record_safe(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '<' => '‹',
            '>' => '›',
            '{' => '(',
            '}' => ')',
            '|' => '¦',
            c => c,
        })
        .collect()
}

/// The normalized graph with PlantUML-like shapes and colours for layout-rs.
fn styled(g: &Graph) -> Graph {
    let mut out = g.clone();
    if g.attrs.get("direction").map(String::as_str) == Some("left to right") {
        out.attrs.insert("rankdir".into(), "LR".into());
    }
    // layout-rs draws no clusters, so a composite state or package that is itself an edge endpoint becomes a node.
    for c in &g.clusters {
        let referenced = g.edges.iter().any(|e| e.from == c.id || e.to == c.id);
        if referenced && !g.nodes.iter().any(|n| n.id == c.id) {
            let kind = if g.diagram_type == "state" {
                "state"
            } else {
                "package"
            };
            out.nodes.push(crate::model::Node {
                id: c.id.clone(),
                label: c.label.clone(),
                kind: kind.into(),
                cluster: c.parent.clone(),
                ..Default::default()
            });
        }
    }
    for n in &mut out.nodes {
        let mut set = |k: &str, v: &str| {
            n.attrs.insert(k.into(), v.into());
        };
        set("style", "filled");
        set("fillcolor", "#F1F1F1");
        set("color", "#181818");
        match n.kind.as_str() {
            "class" | "abstract_class" | "interface" | "enum" | "object" | "annotation"
            | "struct" | "exception" | "record" | "dataclass" | "protocol" | "metaclass" => {
                let mut sections = vec![record_safe(&n.label)];
                if n.kind != "class" {
                    sections[0] = format!("«{}»\n{}", n.kind.replace('_', " "), sections[0]);
                }
                let split = |s: &str| {
                    s.split(", ")
                        .map(record_safe)
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                sections.push(
                    n.attrs
                        .get("attributes")
                        .or(n.attrs.get("body"))
                        .map(|s| split(s))
                        .unwrap_or_default(),
                );
                sections.push(n.attrs.get("methods").map(|s| split(s)).unwrap_or_default());
                n.label = format!("{{{}}}", sections.join("|"));
                n.attrs.insert("shape".into(), "record".into());
            }
            "start" => {
                n.label = " ".into();
                n.attrs.insert("shape".into(), "circle".into());
                n.attrs.insert("fillcolor".into(), "#222222".into());
            }
            "end" => {
                n.label = " ".into();
                n.attrs.insert("shape".into(), "doublecircle".into());
                n.attrs.insert("fillcolor".into(), "#222222".into());
            }
            "usecase" | "usecase_business" => {
                n.attrs.insert("shape".into(), "ellipse".into());
            }
            "state" | "state_concurrent" => {
                n.label = format!("{{{}}}", record_safe(&n.label));
                n.attrs.insert("shape".into(), "Mrecord".into());
            }
            k if k.contains("actor") => {
                n.label = format!("«actor»\n{}", n.label);
                n.attrs.insert("shape".into(), "box".into());
                n.attrs.insert("fillcolor".into(), "#FFFFFF".into());
            }
            _ => {
                n.attrs.insert("shape".into(), "box".into());
            }
        }
    }
    for e in &mut out.edges {
        if e.attrs.get("line").map(String::as_str) == Some("dashed") {
            e.attrs.insert("style".into(), "dashed".into());
        }
        let ends: Vec<&str> = [
            e.attrs.get("cardinality_from"),
            e.attrs.get("cardinality_to"),
        ]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
        if !ends.is_empty() {
            e.label = if e.label.is_empty() {
                ends.join(" … ")
            } else {
                format!("{} ({})", e.label, ends.join(" … "))
            };
        }
    }
    out
}
