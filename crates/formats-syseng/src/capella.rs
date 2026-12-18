//! Capella models (.capella semantic XMI, .aird Sirius representations): architecture layers OA/SA/LA/PA/EPBS,
//! components and actors, functions, functional exchanges, component exchanges, physical links, requirements
//! (Requirements viewpoint) and allocation/realization links. `.aird` lists the diagrams and loads the semantic
//! model next to it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Value};

use crate::model::{squash, Element, End, Link, Model, Unresolved};
use crate::ops;

pub struct CapellaFormat;

static INFO: FormatInfo = FormatInfo {
    id: "capella",
    name: "Capella model (Arcadia MBSE, EMF XMI)",
    family: "systems",
    extensions: &["capella", "aird", "capellafragment", "melodymodeller"],
    used_for: "Arcadia/Capella MBSE models: operational, system, logical and physical architecture, functions, exchanges, components, physical links, requirements",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["json", "csv"],
};

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

fn local_type(n: Node) -> String {
    let t = n
        .attribute((XSI, "type"))
        .or_else(|| n.attribute((crate::capella::XMI, "type")));
    match t {
        Some(t) => t.rsplit(':').next().unwrap_or(t).to_string(),
        None => n.tag_name().name().to_string(),
    }
}

const XMI: &str = "http://www.omg.org/XMI";

fn layer_of(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "OperationalAnalysis" => "OA",
        "SystemAnalysis" => "SA",
        "LogicalArchitecture" => "LA",
        "PhysicalArchitecture" => "PA",
        "EPBSArchitecture" => "EPBS",
        _ => return None,
    })
}

fn is_block(kind: &str) -> bool {
    matches!(
        kind,
        "LogicalComponent"
            | "PhysicalComponent"
            | "SystemComponent"
            | "Entity"
            | "OperationalActor"
            | "ConfigurationItem"
            | "LogicalActor"
            | "PhysicalActor"
            | "SystemActor"
    ) || kind.ends_with("Function")
        || kind == "OperationalActivity"
}

fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    squash(
        &out.replace("&nbsp;", " ")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&"),
    )
}

fn link_kind(kind: &str) -> Option<(&'static str, bool)> {
    Some(match kind {
        "ComponentFunctionalAllocation"
        | "ComponentExchangeFunctionalExchangeAllocation"
        | "ComponentExchangeAllocation"
        | "PortAllocation"
        | "ComponentPortAllocation"
        | "FunctionalChainAllocation" => ("allocates", true),
        "PartDeploymentLink" => ("deploys", false),
        "TransfoLink" => ("transforms", false),
        k if k.ends_with("Realization") => ("realizes", true),
        k if k.ends_with("Involvement")
            || k.contains("InvolvementLink")
            || k.contains("InvolvementFunction") =>
        {
            ("involves", false)
        }
        "Trace" | "GenericTrace" | "JustificationLink" => ("traces", true),
        _ => return None,
    })
}

struct Raw {
    elem: usize,
    attr: String,
    targets: Vec<String>,
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<Model, FmtError> {
    let ext = formats::ext_of(path);
    if ext == "aird" {
        return load_aird(path, ctx);
    }
    let text = read_text(path)?;
    let mut m = Model::new("/");
    load_capella(&mut m, &text, ctx)?;
    m.meta.insert(
        "file".into(),
        json!(path.file_name().and_then(|n| n.to_str())),
    );
    Ok(m)
}

fn read_text(path: &Path) -> Result<String, FmtError> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > 1 << 30 {
        return Err(FmtError::TooLarge(format!("{} bytes of XMI", meta.len())));
    }
    std::fs::read_to_string(path).map_err(|e| FmtError::Parse(format!("not UTF-8: {e}")))
}

fn load_capella(m: &mut Model, text: &str, ctx: &Ctx) -> Result<(), FmtError> {
    let doc = Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .map_err(|e| FmtError::Parse(e.to_string()))?;
    if let Some(v) = text
        .find("<!--Capella_Version_")
        .map(|p| &text[p + 20..])
        .and_then(|s| s.split("-->").next())
    {
        m.meta.insert("capella_version".into(), json!(v.trim()));
    }
    let mut raws: Vec<Raw> = Vec::new();
    let mut hrefs: Vec<(usize, String, String)> = Vec::new();
    let root = doc.root_element();
    // Iterative walk: (node, parent element, layer)
    let mut stack: Vec<(Node, Option<usize>, Option<&'static str>)> = vec![(root, None, None)];
    let mut n_visited = 0usize;
    while let Some((n, parent, layer)) = stack.pop() {
        n_visited += 1;
        if n_visited.is_multiple_of(4096) {
            ctx.check_deadline()?;
        }
        let mut here = parent;
        let mut layer = layer;
        if let Some(id) = n.attribute("id").or_else(|| n.attribute((XMI, "id"))) {
            let kind = local_type(n);
            if let Some(l) = layer_of(&kind) {
                layer = Some(l);
            }
            let name = [
                "name",
                "ReqIFLongName",
                "ReqIFName",
                "ReqIFChapterName",
                "ReqIFIdentifier",
            ]
            .iter()
            .find_map(|a| n.attribute(*a).filter(|s| !s.is_empty()))
            .unwrap_or("")
            .to_string();
            let mut attrs = BTreeMap::new();
            let mut doc_text = None;
            for a in n.attributes() {
                let an = a.name();
                if a.namespace().is_some() || matches!(an, "id" | "name") {
                    continue;
                }
                let v = a.value();
                if v.starts_with('#') && v.split_whitespace().all(|t| t.starts_with('#')) {
                    raws.push(Raw {
                        elem: usize::MAX,
                        attr: an.to_string(),
                        targets: v.split_whitespace().map(|t| t[1..].to_string()).collect(),
                    });
                    continue;
                }
                match an {
                    "description" => doc_text = Some(strip_html(v)),
                    "ReqIFText" => {
                        attrs.insert("text".into(), strip_html(v));
                    }
                    "sid" => {}
                    _ => {
                        attrs.insert(an.to_string(), v.to_string());
                    }
                }
            }
            // Text bodies of expressions/constraints.
            let bodies: Vec<String> = n
                .children()
                .filter(|c| c.is_element() && c.tag_name().name() == "bodies")
                .filter_map(|c| c.text())
                .map(strip_html)
                .collect();
            if !bodies.is_empty() {
                attrs.insert("body".into(), bodies.join("\n"));
            }
            let i = m.add(Element {
                id: id.to_string(),
                requirement: kind == "Requirement" || kind.ends_with("Requirement"),
                block: is_block(&kind),
                kind,
                name,
                parent,
                layer: layer.map(str::to_string),
                attrs,
                doc: doc_text.filter(|s| !s.is_empty()),
                ..Default::default()
            });
            for r in raws.iter_mut().rev() {
                if r.elem != usize::MAX {
                    break;
                }
                r.elem = i;
            }
            here = Some(i);
        } else if let (Some(h), Some(p)) = (n.attribute("href"), parent) {
            // Cross-resource reference as a child element (<ownedX href="file#id"/>).
            let (file, frag) = h.split_once('#').unwrap_or(("", h));
            hrefs.push((p, n.tag_name().name().to_string(), format!("{file}#{frag}")));
        }
        let kids: Vec<Node> = n.children().filter(|c| c.is_element()).collect();
        for c in kids.into_iter().rev() {
            stack.push((c, here, layer));
        }
    }
    // Resolve references.
    let mut port_owner: HashMap<usize, usize> = HashMap::new();
    for (i, e) in m.elements.iter().enumerate() {
        if e.kind.ends_with("Port") || e.kind == "PhysicalPort" {
            if let Some(p) = e.parent {
                port_owner.insert(i, p);
            }
        }
    }
    let relation_types: HashMap<String, String> = m
        .elements
        .iter()
        .filter(|e| e.kind == "RelationType")
        .map(|e| (e.id.clone(), e.name.clone()))
        .collect();
    let mut links: Vec<Link> = Vec::new();
    // Group raw references per element.
    let mut by_elem: HashMap<usize, Vec<&Raw>> = HashMap::new();
    for r in &raws {
        by_elem.entry(r.elem).or_default().push(r);
    }
    let mut order: Vec<usize> = by_elem
        .keys()
        .copied()
        .filter(|&e| e != usize::MAX)
        .collect();
    order.sort_unstable();
    for ei in order {
        let rs = &by_elem[&ei];
        let kind = m.elements[ei].kind.clone();
        let get = |a: &str| {
            rs.iter()
                .find(|r| r.attr == a)
                .map(|r| r.targets.clone())
                .unwrap_or_default()
        };
        let resolve = |m: &mut Model, id: &str, role: &str| -> Option<usize> {
            match m.index.get(id) {
                Some(&t) => Some(t),
                None => {
                    m.unresolved.push(Unresolved {
                        from: m.elements[ei].id.clone(),
                        role: role.into(),
                        reference: id.into(),
                    });
                    None
                }
            }
        };
        let mut handled: Vec<&str> = Vec::new();
        // Endpoints to the owning block.
        let lift = |m: &Model, t: usize| -> (usize, Option<String>) {
            if let Some(&o) = port_owner.get(&t) {
                return (o, Some(m.elements[t].name.clone()));
            }
            // A Part end: the component it types.
            if m.elements[t].kind == "Part" {
                if let Some(r) = m
                    .relations
                    .iter()
                    .find(|r| r.source == t && r.kind == "typed_by")
                {
                    return (r.target, None);
                }
            }
            (t, None)
        };
        let ends: Option<(Vec<String>, &str)> = match kind.as_str() {
            "FunctionalExchange" | "ComponentExchange" | "CommunicationMean" | "PhysicalLink" => {
                if kind == "PhysicalLink" {
                    handled.push("linkEnds");
                    Some((get("linkEnds"), "physical link"))
                } else {
                    handled.push("source");
                    handled.push("target");
                    let mut v = get("source");
                    v.extend(get("target"));
                    Some((
                        v,
                        if kind == "FunctionalExchange" {
                            "functional exchange"
                        } else {
                            "component exchange"
                        },
                    ))
                }
            }
            _ => None,
        };
        if let Some((ids, lk)) = ends {
            let ts: Vec<usize> = ids.iter().filter_map(|id| resolve(m, id, "end")).collect();
            if ts.len() == 2 {
                let (a, pa) = lift(m, ts[0]);
                let (b, pb) = lift(m, ts[1]);
                let rk = lk.replace(' ', "_");
                let (rid, rname) = (m.elements[ei].id.clone(), m.elements[ei].name.clone());
                let r = m.relate(&rk, a, b, false);
                r.id = Some(rid);
                r.label = Some(rname.clone()).filter(|s| !s.is_empty());
                links.push(Link {
                    kind: lk.into(),
                    label: rname,
                    a: End { block: a, port: pa },
                    b: End { block: b, port: pb },
                });
            }
        }
        // Requirement relations.
        if matches!(
            kind.as_str(),
            "CapellaIncomingRelation" | "CapellaOutgoingRelation" | "InternalRelation"
        ) {
            handled.extend(["source", "target", "relationType"]);
            let s = get("source")
                .first()
                .and_then(|id| resolve(m, id, "source"));
            let t = get("target")
                .first()
                .and_then(|id| resolve(m, id, "target"));
            if let (Some(s), Some(t)) = (s, t) {
                let (s, t) = if kind == "CapellaIncomingRelation" {
                    (t, s)
                } else {
                    (s, t)
                };
                let rk = get("relationType")
                    .first()
                    .and_then(|id| relation_types.get(id))
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "traces".into());
                let rid = m.elements[ei].id.clone();
                let r = m.relate(&rk, s, t, true);
                r.id = Some(rid);
            }
        }
        // Allocation / realization / involvement links.
        if let Some((rk, trace)) = link_kind(&kind) {
            let s = get("sourceElement").first().cloned();
            let t = get("targetElement")
                .first()
                .cloned()
                .or_else(|| get("involved").first().cloned());
            handled.extend(["sourceElement", "targetElement", "involved"]);
            let s = s
                .and_then(|id| resolve(m, &id, "sourceElement"))
                .or(m.elements[ei].parent);
            let t = t.and_then(|id| resolve(m, &id, "targetElement"));
            if let (Some(s), Some(t)) = (s, t) {
                let rid = m.elements[ei].id.clone();
                let r = m.relate(rk, s, t, trace);
                r.id = Some(rid);
                r.label = Some(kind.clone());
            }
        }
        // Every other reference attribute becomes a relation named after it.
        for r in rs.iter().filter(|r| !handled.contains(&r.attr.as_str())) {
            let rk = match r.attr.as_str() {
                "abstractType" | "type" => "typed_by",
                "super" => "specializes",
                other => other,
            };
            for id in &r.targets {
                if let Some(t) = resolve(m, id, &r.attr) {
                    m.relate(rk, ei, t, false);
                }
            }
        }
    }
    // Component exchanges with Part ends resolved after typing: re-lift.
    for l in &mut links {
        for end in [&mut l.a, &mut l.b] {
            if m.elements[end.block].kind == "Part" {
                if let Some(r) = m
                    .relations
                    .iter()
                    .find(|r| r.source == end.block && r.kind == "typed_by")
                {
                    end.block = r.target;
                }
            }
        }
    }
    m.links = links;
    for (p, role, h) in hrefs {
        let frag = h.split('#').nth(1).unwrap_or("");
        match m.index.get(frag) {
            Some(&t) => {
                m.relate(&role, p, t, false);
            }
            None => {
                let file = h.split('#').next().unwrap_or("").to_string();
                *m.external
                    .entry(if file.is_empty() {
                        "(same file)".into()
                    } else {
                        file
                    })
                    .or_default() += 1;
            }
        }
    }
    let mut layers: BTreeMap<String, usize> = BTreeMap::new();
    for e in &m.elements {
        if let Some(l) = &e.layer {
            *layers.entry(l.clone()).or_default() += 1;
        }
    }
    m.meta.insert("elements_per_layer".into(), json!(layers));
    Ok(())
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn load_aird(path: &Path, ctx: &Ctx) -> Result<Model, FmtError> {
    let text = read_text(path)?;
    let doc = Document::parse_with_options(
        &text,
        ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .map_err(|e| FmtError::Parse(e.to_string()))?;
    let mut sem: Vec<String> = Vec::new();
    let mut diagrams: Vec<(String, String, String, String)> = Vec::new(); // (uid, name, type, target id)
    for n in doc.descendants().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "semanticResources" => {
                if let Some(t) = n.text() {
                    sem.push(url_decode(t.trim()));
                }
            }
            "ownedRepresentationDescriptors" => {
                let name = n.attribute("name").unwrap_or("").to_string();
                let uid = n.attribute("uid").unwrap_or("").to_string();
                let mut ty = String::new();
                let mut target = String::new();
                for c in n.children().filter(|c| c.is_element()) {
                    let href = c.attribute("href").unwrap_or("");
                    match c.tag_name().name() {
                        "description" => {
                            ty = href
                                .rsplit("name='")
                                .next()
                                .and_then(|s| s.split('\'').next())
                                .unwrap_or("")
                                .to_string();
                        }
                        "target" => target = href.rsplit('#').next().unwrap_or("").to_string(),
                        _ => {}
                    }
                }
                diagrams.push((uid, name, ty, target));
            }
            _ => {}
        }
    }
    let mut m = Model::new("/");
    let dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut loaded = Vec::new();
    for s in sem.iter().filter(|s| {
        s.ends_with(".capella") || s.ends_with(".melodymodeller") || s.ends_with(".capellafragment")
    }) {
        let rel = s.trim_start_matches("platform:/resource/");
        let mut p = dir.join(rel);
        if !p.exists() {
            if let Some(f) = Path::new(rel).file_name() {
                p = dir.join(f);
            }
        }
        if p.exists() {
            let t = read_text(&p)?;
            load_capella(&mut m, &t, ctx)?;
            loaded.push(
                p.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string(),
            );
        } else {
            m.diagnostics
                .push(format!("semantic resource {s} not found next to the .aird"));
        }
    }
    let g = m.add(Element {
        id: "#diagrams".into(),
        kind: "group".into(),
        name: "Diagrams".into(),
        ..Default::default()
    });
    let mut by_type: BTreeMap<String, usize> = BTreeMap::new();
    for (uid, name, ty, target) in &diagrams {
        *by_type.entry(ty.clone()).or_default() += 1;
        let mut attrs = BTreeMap::new();
        attrs.insert("diagram_type".into(), ty.clone());
        let di = m.add(Element {
            id: uid.clone(),
            kind: "Diagram".into(),
            name: name.clone(),
            parent: Some(g),
            attrs,
            ..Default::default()
        });
        if let Some(&t) = m.index.get(target) {
            m.relate("represents", di, t, false);
        } else if !target.is_empty() {
            m.unresolved.push(Unresolved {
                from: uid.clone(),
                role: "target".into(),
                reference: target.clone(),
            });
        }
    }
    m.meta.insert("semantic_resources".into(), json!(sem));
    m.meta.insert("semantic_loaded".into(), json!(loaded));
    m.meta.insert("diagrams".into(), json!(diagrams.len()));
    m.meta.insert("diagram_types".into(), json!(by_type));
    Ok(m)
}

impl Format for CapellaFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let h = String::from_utf8_lossy(head);
        let ext = formats::ext_of(path);
        if h.contains("polarsys.org/capella")
            || h.contains("Capella_Version")
            || h.contains("capellamodeller")
        {
            return 95;
        }
        if ext == "aird" && h.contains("sirius") {
            return 85;
        }
        if INFO.extensions.contains(&ext.as_str()) && h.contains("xmi") {
            return 40;
        }
        0
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => ops::inspect_schema(),
            Op::Query => ops::query_schema(),
            Op::Render => ops::render_schema("sub-components or sub-functions of the element with component exchanges, physical links and functional exchanges between them; default: the component with the most exchanges"),
            Op::Convert => ops::convert_schema("json (elements with layer, relations, exchanges), csv (elements + relations tables)"),
            Op::Diff => ops::diff_schema(),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        let mut r = ops::inspect(ctx, &m, args);
        // Per-layer headline counts of the Arcadia concepts.
        let mut layers: BTreeMap<String, BTreeMap<&str, usize>> = BTreeMap::new();
        for e in &m.elements {
            let Some(l) = &e.layer else { continue };
            let k = e.kind.as_str();
            let bucket = if k.ends_with("Component")
                || k == "Entity"
                || k.ends_with("Actor")
                || k == "ConfigurationItem"
            {
                "components"
            } else if k.ends_with("Function") || k == "OperationalActivity" {
                "functions"
            } else if k == "FunctionalExchange" {
                "functional_exchanges"
            } else if k == "ComponentExchange" || k == "CommunicationMean" {
                "component_exchanges"
            } else if k == "PhysicalLink" {
                "physical_links"
            } else if k.ends_with("Capability") {
                "capabilities"
            } else if k == "ComponentFunctionalAllocation" {
                "function_allocations"
            } else {
                continue;
            };
            *layers
                .entry(l.clone())
                .or_default()
                .entry(bucket)
                .or_default() += 1;
        }
        r.summary["layers"] = json!(layers);
        Ok(r)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        ops::query(ctx, &m, args, &ops::stem(path))
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        let mut a = args.clone();
        // The full XMI tree is huge; default the tree to depth 4.
        if a.get("depth").is_none() {
            a["depth"] = json!(4);
        }
        ops::render(ctx, &m, &a, &ops::stem(path), &ops::stem(path))
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        ops::convert_common(ctx, &m, to, &ops::stem(path))
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ma = load(a, ctx)?;
        let mb = load(b, ctx)?;
        ops::diff(ctx, &ma, &mb, args, &ops::stem(b))
    }
}
