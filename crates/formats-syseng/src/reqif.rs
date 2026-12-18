//! ReqIF (.reqif, .reqifz): header, datatypes, spec types, spec objects with attribute values (XHTML as text),
//! specification hierarchies, spec relations and relation groups. Edit sets one attribute value of a spec object by
//! splicing the XML text (everything else stays byte-identical) and re-parses the result.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Map, Value};

use crate::model::{squash, Element, Model, Unresolved};
use crate::ops;

pub struct ReqifFormat;

static INFO: FormatInfo = FormatInfo {
    id: "reqif",
    name: "ReqIF (Requirements Interchange Format)",
    family: "systems",
    extensions: &["reqif", "reqifz"],
    used_for: "Requirements exchanged between DOORS, Polarion, Jama, Capella, codebeamer: specs, requirement objects, attributes, trace relations",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["json", "csv", "md"],
};

fn parse_err(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(e.to_string())
}

fn xml_opts<'a>() -> ParsingOptions<'a> {
    ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    }
}

/// The `.reqif` documents in the file: one for `.reqif`, every `.reqif` entry for `.reqifz`.
fn read_docs(path: &Path) -> Result<Vec<(String, String)>, FmtError> {
    let bytes = std::fs::read(path)?;
    if bytes.starts_with(b"PK") {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(parse_err)?;
        let mut out = Vec::new();
        for i in 0..z.len() {
            let mut f = z.by_index(i).map_err(parse_err)?;
            let name = String::from_utf8_lossy(f.name_raw()).into_owned();
            if name.to_lowercase().ends_with(".reqif") {
                if f.size() > 1 << 30 {
                    return Err(FmtError::TooLarge(format!("{name} is {} bytes", f.size())));
                }
                let mut s = String::new();
                f.read_to_string(&mut s).map_err(parse_err)?;
                out.push((name, s));
            }
        }
        if out.is_empty() {
            return Err(FmtError::Parse("reqifz archive has no .reqif entry".into()));
        }
        Ok(out)
    } else {
        let s = String::from_utf8(bytes).map_err(|e| FmtError::Parse(format!("not UTF-8: {e}")))?;
        Ok(vec![(
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            s,
        )])
    }
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn kids<'a, 'i>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn elems<'a, 'i>(n: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(|c| c.is_element())
}

/// Text of the first `*-REF` element under the named child (`TYPE`, `DEFINITION`, `OBJECT`, …).
fn ref_of(n: Node, holder: &str) -> Option<String> {
    let h = child(n, holder)?;
    elems(h)
        .find(|c| c.tag_name().name().ends_with("-REF"))
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
}

/// XHTML content as plain text: block elements become line breaks.
pub fn xhtml_text(n: Node) -> String {
    fn walk(n: Node, out: &mut String) {
        for c in n.children() {
            if c.is_text() {
                out.push_str(c.text().unwrap_or(""));
            } else if c.is_element() {
                let t = c.tag_name().name();
                let block = matches!(
                    t,
                    "p" | "div"
                        | "br"
                        | "li"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "ul"
                        | "ol"
                        | "table"
                );
                if t == "li" {
                    out.push_str("\n- ");
                } else if block && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
                if t == "object" {
                    if let Some(d) = c.attribute("data") {
                        out.push_str(&format!("[object: {d}]"));
                    }
                }
                walk(c, out);
                if block && t != "li" && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }
    let mut s = String::new();
    walk(n, &mut s);
    let lines: Vec<String> = s.lines().map(squash).filter(|l| !l.is_empty()).collect();
    lines.join("\n")
}

/// Datatype facts used while reading values.
#[derive(Default)]
struct Types {
    /// enum value id → long name
    enum_values: HashMap<String, String>,
    /// attribute definition id → (long name, value kind)
    attr_defs: HashMap<String, (String, String)>,
    /// spec type id → its attribute definition ids (with default values)
    type_defaults: HashMap<String, Vec<(String, String)>>,
}

/// One value under `VALUES` or `DEFAULT-VALUE`: (definition id, display value).
fn read_value(v: Node, t: &Types) -> Option<(String, String)> {
    let tag = v.tag_name().name();
    let kind = tag.strip_prefix("ATTRIBUTE-VALUE-")?;
    let def = ref_of(v, "DEFINITION").unwrap_or_default();
    let val = match kind {
        "XHTML" => child(v, "THE-VALUE").map(xhtml_text).unwrap_or_default(),
        "ENUMERATION" => child(v, "VALUES")
            .map(|vs| {
                elems(vs)
                    .filter_map(|r| r.text())
                    .map(|id| {
                        t.enum_values
                            .get(id.trim())
                            .cloned()
                            .unwrap_or_else(|| id.trim().to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default(),
        _ => v.attribute("THE-VALUE").unwrap_or("").to_string(),
    };
    Some((def, val))
}

/// Label for a spec object from its attribute values.
pub fn object_label(long_name: Option<&str>, attrs: &BTreeMap<String, String>, id: &str) -> String {
    if let Some(l) = long_name.filter(|s| !s.trim().is_empty()) {
        return squash(l);
    }
    let find = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            attrs
                .iter()
                .find(|(a, v)| a.eq_ignore_ascii_case(k) && !v.trim().is_empty())
                .map(|(_, v)| squash(v))
        })
    };
    if let Some(v) = find(&[
        "ReqIF.ChapterName",
        "ReqIF.Name",
        "Name",
        "Title",
        "Heading",
        "Object Heading",
    ]) {
        return v;
    }
    if let Some(v) = find(&[
        "ReqIF.Text",
        "Text",
        "Object Text",
        "Description",
        "ReqIF.Description",
    ]) {
        return crate::draw::fit(&v, 80);
    }
    if let Some(v) = attrs.values().find(|v| !v.trim().is_empty()) {
        return crate::draw::fit(v, 80);
    }
    id.to_string()
}

/// The main text of a spec object.
pub fn object_text(attrs: &BTreeMap<String, String>) -> Option<String> {
    for k in [
        "ReqIF.Text",
        "Text",
        "Object Text",
        "Description",
        "ReqIF.Description",
    ] {
        if let Some((_, v)) = attrs
            .iter()
            .find(|(a, v)| a.eq_ignore_ascii_case(k) && !v.trim().is_empty())
        {
            return Some(v.clone());
        }
    }
    None
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<Model, FmtError> {
    let docs = read_docs(path)?;
    let mut m = Model::new("/");
    for (name, text) in &docs {
        ctx.check_deadline()?;
        let doc = Document::parse_with_options(text, xml_opts())
            .map_err(|e| FmtError::Parse(format!("{name}: {e}")))?;
        load_doc(&mut m, &doc, name, docs.len() > 1, ctx)?;
    }
    m.meta.insert(
        "documents".into(),
        json!(docs.iter().map(|d| &d.0).collect::<Vec<_>>()),
    );
    Ok(m)
}

fn load_doc(
    m: &mut Model,
    doc: &Document,
    entry: &str,
    multi: bool,
    ctx: &Ctx,
) -> Result<(), FmtError> {
    let root = doc.root_element();
    if root.tag_name().name() != "REQ-IF" {
        return Err(FmtError::Parse(format!(
            "root element is {}, not REQ-IF",
            root.tag_name().name()
        )));
    }
    if let Some(h) = child(root, "THE-HEADER").and_then(|h| child(h, "REQ-IF-HEADER")) {
        let mut hm = Map::new();
        hm.insert("identifier".into(), json!(h.attribute("IDENTIFIER")));
        for c in elems(h) {
            hm.insert(
                c.tag_name().name().to_lowercase().replace('-', "_"),
                json!(c.text().unwrap_or("").trim()),
            );
        }
        if multi {
            m.meta.insert(format!("header:{entry}"), Value::Object(hm));
        } else {
            m.meta.insert("header".into(), Value::Object(hm));
        }
    }
    let Some(content) = child(root, "CORE-CONTENT").and_then(|c| child(c, "REQ-IF-CONTENT")) else {
        m.diagnostics
            .push(format!("{entry}: no CORE-CONTENT/REQ-IF-CONTENT"));
        return Ok(());
    };
    let group = |m: &mut Model, id: &str, name: &str| -> usize {
        let gid = if multi {
            format!("{entry}#{id}")
        } else {
            format!("#{id}")
        };
        match m.index.get(&gid) {
            Some(&g) => g,
            None => m.add(Element {
                id: gid,
                kind: "group".into(),
                name: name.into(),
                ..Default::default()
            }),
        }
    };
    let mut types = Types::default();
    let mut refs: Vec<(usize, String, String)> = Vec::new(); // (from element, role, target identifier)

    // Datatypes.
    if let Some(dts) = child(content, "DATATYPES") {
        let g = group(m, "datatypes", "Datatypes");
        for d in elems(dts) {
            let tag = d.tag_name().name();
            let dk = tag.strip_prefix("DATATYPE-DEFINITION-").unwrap_or(tag);
            let mut attrs = BTreeMap::new();
            attrs.insert("type".into(), dk.to_string());
            for a in ["MAX-LENGTH", "MIN", "MAX", "ACCURACY", "DESC"] {
                if let Some(v) = d.attribute(a) {
                    attrs.insert(a.to_lowercase(), v.to_string());
                }
            }
            let id = d.attribute("IDENTIFIER").unwrap_or("").to_string();
            let di = m.add(Element {
                id: id.clone(),
                kind: "datatype".into(),
                name: d.attribute("LONG-NAME").unwrap_or(&id).to_string(),
                parent: Some(g),
                attrs,
                ..Default::default()
            });
            if let Some(sv) = child(d, "SPECIFIED-VALUES") {
                for ev in kids(sv, "ENUM-VALUE") {
                    let eid = ev.attribute("IDENTIFIER").unwrap_or("").to_string();
                    let ln = ev.attribute("LONG-NAME").unwrap_or(&eid).to_string();
                    types.enum_values.insert(eid.clone(), ln.clone());
                    let mut attrs = BTreeMap::new();
                    if let Some(ec) =
                        child(ev, "PROPERTIES").and_then(|p| child(p, "EMBEDDED-VALUE"))
                    {
                        if let Some(k) = ec.attribute("KEY") {
                            attrs.insert("key".into(), k.to_string());
                        }
                        if let Some(o) = ec.attribute("OTHER-CONTENT") {
                            attrs.insert("other_content".into(), o.to_string());
                        }
                    }
                    m.add(Element {
                        id: eid,
                        kind: "enum-value".into(),
                        name: ln,
                        parent: Some(di),
                        attrs,
                        ..Default::default()
                    });
                }
            }
        }
    }
    // Spec types with attribute definitions.
    if let Some(sts) = child(content, "SPEC-TYPES") {
        let g = group(m, "spec-types", "Spec types");
        for st in elems(sts) {
            let id = st.attribute("IDENTIFIER").unwrap_or("").to_string();
            let ti = m.add(Element {
                id: id.clone(),
                kind: st.tag_name().name().to_lowercase(),
                name: st.attribute("LONG-NAME").unwrap_or(&id).to_string(),
                parent: Some(g),
                doc: st.attribute("DESC").map(str::to_string),
                ..Default::default()
            });
            let mut defaults = Vec::new();
            if let Some(sa) = child(st, "SPEC-ATTRIBUTES") {
                for ad in elems(sa) {
                    let tag = ad.tag_name().name();
                    let vk = tag
                        .strip_prefix("ATTRIBUTE-DEFINITION-")
                        .unwrap_or(tag)
                        .to_string();
                    let aid = ad.attribute("IDENTIFIER").unwrap_or("").to_string();
                    let ln = ad.attribute("LONG-NAME").unwrap_or(&aid).to_string();
                    types
                        .attr_defs
                        .insert(aid.clone(), (ln.clone(), vk.clone()));
                    let mut attrs = BTreeMap::new();
                    attrs.insert("type".into(), vk);
                    if let Some(e) = ad.attribute("MULTI-VALUED") {
                        attrs.insert("multi_valued".into(), e.to_string());
                    }
                    if let Some(dv) = child(ad, "DEFAULT-VALUE").and_then(|d| elems(d).next()) {
                        if let Some((_, v)) = read_value(dv, &types) {
                            attrs.insert("default".into(), v.clone());
                            defaults.push((aid.clone(), v));
                        }
                    }
                    let ai = m.add(Element {
                        id: aid,
                        kind: "attribute-definition".into(),
                        name: ln,
                        parent: Some(ti),
                        attrs,
                        doc: ad.attribute("DESC").map(str::to_string),
                        ..Default::default()
                    });
                    if let Some(dt) = ref_of(ad, "TYPE") {
                        refs.push((ai, "typed_by".into(), dt));
                    }
                }
            }
            types.type_defaults.insert(id, defaults);
        }
    }
    // Spec objects.
    let mut labels: HashMap<String, String> = HashMap::new();
    if let Some(sos) = child(content, "SPEC-OBJECTS") {
        let g = group(m, "spec-objects", "Spec objects");
        for (k, so) in kids(sos, "SPEC-OBJECT").enumerate() {
            if k % 2048 == 0 {
                ctx.check_deadline()?;
            }
            let id = so.attribute("IDENTIFIER").unwrap_or("").to_string();
            let ty = ref_of(so, "TYPE");
            let mut attrs = BTreeMap::new();
            let mut have = std::collections::HashSet::new();
            if let Some(vs) = child(so, "VALUES") {
                for v in elems(vs) {
                    if let Some((def, val)) = read_value(v, &types) {
                        let name = types
                            .attr_defs
                            .get(&def)
                            .map(|d| d.0.clone())
                            .unwrap_or_else(|| def.clone());
                        have.insert(def);
                        attrs.insert(name, val);
                    }
                }
            }
            if let Some(defaults) = ty.as_ref().and_then(|t| types.type_defaults.get(t)) {
                for (def, val) in defaults {
                    if !have.contains(def) {
                        let name = types
                            .attr_defs
                            .get(def)
                            .map(|d| d.0.clone())
                            .unwrap_or_else(|| def.clone());
                        attrs.entry(name).or_insert_with(|| val.clone());
                    }
                }
            }
            let label = object_label(so.attribute("LONG-NAME"), &attrs, &id);
            if let Some(lc) = so.attribute("LAST-CHANGE") {
                attrs.insert("LAST-CHANGE".into(), lc.to_string());
            }
            labels.insert(id.clone(), label.clone());
            let oi = m.add(Element {
                id,
                kind: "spec-object".into(),
                name: label,
                parent: Some(g),
                doc: so.attribute("DESC").map(str::to_string),
                attrs,
                requirement: true,
                ..Default::default()
            });
            if let Some(t) = ty {
                refs.push((oi, "typed_by".into(), t));
            }
        }
    }
    // Specifications with their hierarchy.
    if let Some(specs) = child(content, "SPECIFICATIONS") {
        let g = group(m, "specifications", "Specifications");
        for sp in kids(specs, "SPECIFICATION") {
            let id = sp.attribute("IDENTIFIER").unwrap_or("").to_string();
            let mut attrs = BTreeMap::new();
            if let Some(vs) = child(sp, "VALUES") {
                for v in elems(vs) {
                    if let Some((def, val)) = read_value(v, &types) {
                        attrs.insert(
                            types
                                .attr_defs
                                .get(&def)
                                .map(|d| d.0.clone())
                                .unwrap_or(def),
                            val,
                        );
                    }
                }
            }
            let name = object_label(sp.attribute("LONG-NAME"), &attrs, &id);
            let si = m.add(Element {
                id,
                kind: "specification".into(),
                name,
                parent: Some(g),
                attrs,
                ..Default::default()
            });
            if let Some(t) = ref_of(sp, "TYPE") {
                refs.push((si, "typed_by".into(), t));
            }
            fn walk(
                m: &mut Model,
                n: Node,
                parent: usize,
                labels: &HashMap<String, String>,
                refs: &mut Vec<(usize, String, String)>,
            ) {
                if let Some(ch) = child(n, "CHILDREN") {
                    for h in kids(ch, "SPEC-HIERARCHY") {
                        let id = h.attribute("IDENTIFIER").unwrap_or("").to_string();
                        let obj = ref_of(h, "OBJECT").unwrap_or_default();
                        let name = h
                            .attribute("LONG-NAME")
                            .filter(|s| !s.trim().is_empty() && labels.get(&obj).is_none())
                            .map(str::to_string)
                            .or_else(|| labels.get(&obj).cloned())
                            .unwrap_or_else(|| obj.clone());
                        let mut attrs = BTreeMap::new();
                        attrs.insert("object".into(), obj.clone());
                        if h.attribute("IS-TABLE-INTERNAL") == Some("true") {
                            attrs.insert("table_internal".into(), "true".into());
                        }
                        let hi = m.add(Element {
                            id,
                            kind: "spec-hierarchy".into(),
                            name,
                            parent: Some(parent),
                            attrs,
                            ..Default::default()
                        });
                        refs.push((hi, "object".into(), obj));
                        walk(m, h, hi, labels, refs);
                    }
                }
            }
            walk(m, sp, si, &labels, &mut refs);
        }
    }
    // Spec relations: elements (they carry attributes) and trace relations between objects.
    let mut rel_list: Vec<(String, Option<String>, String, String)> = Vec::new(); // (id, type, source, target)
    if let Some(srs) = child(content, "SPEC-RELATIONS") {
        let g = group(m, "spec-relations", "Spec relations");
        for sr in kids(srs, "SPEC-RELATION") {
            let id = sr.attribute("IDENTIFIER").unwrap_or("").to_string();
            let mut attrs = BTreeMap::new();
            if let Some(vs) = child(sr, "VALUES") {
                for v in elems(vs) {
                    if let Some((def, val)) = read_value(v, &types) {
                        attrs.insert(
                            types
                                .attr_defs
                                .get(&def)
                                .map(|d| d.0.clone())
                                .unwrap_or(def),
                            val,
                        );
                    }
                }
            }
            let src = ref_of(sr, "SOURCE").unwrap_or_default();
            let tgt = ref_of(sr, "TARGET").unwrap_or_default();
            attrs.insert("source".into(), src.clone());
            attrs.insert("target".into(), tgt.clone());
            let ty = ref_of(sr, "TYPE");
            let ri = m.add(Element {
                id: id.clone(),
                kind: "spec-relation".into(),
                name: sr.attribute("LONG-NAME").unwrap_or(&id).to_string(),
                parent: Some(g),
                attrs: attrs.clone(),
                ..Default::default()
            });
            if let Some(t) = &ty {
                refs.push((ri, "typed_by".into(), t.clone()));
            }
            rel_list.push((id, ty, src, tgt));
        }
    }
    if let Some(rgs) = child(content, "SPEC-RELATION-GROUPS") {
        let g = group(m, "relation-groups", "Relation groups");
        for rg in kids(rgs, "RELATION-GROUP") {
            let id = rg.attribute("IDENTIFIER").unwrap_or("").to_string();
            let gi = m.add(Element {
                id: id.clone(),
                kind: "relation-group".into(),
                name: rg.attribute("LONG-NAME").unwrap_or(&id).to_string(),
                parent: Some(g),
                ..Default::default()
            });
            if let Some(s) = ref_of(rg, "SOURCE-SPECIFICATION") {
                refs.push((gi, "source_specification".into(), s));
            }
            if let Some(s) = ref_of(rg, "TARGET-SPECIFICATION") {
                refs.push((gi, "target_specification".into(), s));
            }
            if let Some(sr) = child(rg, "SPEC-RELATIONS") {
                for r in elems(sr).filter_map(|r| r.text()) {
                    refs.push((gi, "contains".into(), r.trim().to_string()));
                }
            }
        }
    }
    // Resolve references.
    for (from, role, target) in refs {
        match m.index.get(&target) {
            Some(&t) => {
                m.relate(&role, from, t, false);
            }
            None => m.unresolved.push(Unresolved {
                from: m.elements[from].id.clone(),
                role,
                reference: target,
            }),
        }
    }
    for (id, ty, src, tgt) in rel_list {
        let kind = ty
            .as_ref()
            .and_then(|t| m.index.get(t))
            .map(|&t| m.elements[t].name.clone())
            .unwrap_or_else(|| "spec-relation".into());
        match (m.index.get(&src).copied(), m.index.get(&tgt).copied()) {
            (Some(s), Some(t)) => {
                let r = m.relate(&kind, s, t, true);
                r.id = Some(id);
            }
            (s, _) => m.unresolved.push(Unresolved {
                from: id,
                role: if s.is_none() {
                    "source".into()
                } else {
                    "target".into()
                },
                reference: if s.is_none() { src } else { tgt },
            }),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- convert

fn hierarchy_rows(m: &Model) -> Vec<(usize, String, usize, usize)> {
    // (spec element, section number, depth, spec-hierarchy element)
    let mut out = Vec::new();
    for (si, e) in m
        .elements
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == "specification")
    {
        let _ = e;
        fn walk(
            m: &Model,
            n: usize,
            spec: usize,
            prefix: &str,
            depth: usize,
            out: &mut Vec<(usize, String, usize, usize)>,
        ) {
            for (k, &c) in m.elements[n]
                .children
                .iter()
                .filter(|&&c| m.elements[c].kind == "spec-hierarchy")
                .enumerate()
            {
                let num = if prefix.is_empty() {
                    format!("{}", k + 1)
                } else {
                    format!("{prefix}.{}", k + 1)
                };
                out.push((spec, num.clone(), depth, c));
                walk(m, c, spec, &num, depth + 1, out);
            }
        }
        walk(m, si, si, "", 1, &mut out);
    }
    out
}

fn object_of(m: &Model, h: usize) -> Option<usize> {
    m.elements[h]
        .attrs
        .get("object")
        .and_then(|o| m.index.get(o))
        .copied()
}

fn requirements_table(m: &Model) -> (Vec<String>, Vec<Vec<String>>) {
    let rows = hierarchy_rows(m);
    let mut attr_cols: Vec<String> = Vec::new();
    let mut objs: Vec<(String, String, usize, usize)> = Vec::new();
    let mut placed = std::collections::HashSet::new();
    for (spec, num, depth, h) in &rows {
        if let Some(o) = object_of(m, *h) {
            placed.insert(o);
            objs.push((m.elements[*spec].name.clone(), num.clone(), *depth, o));
        }
    }
    for (i, e) in m.elements.iter().enumerate() {
        if e.kind == "spec-object" && !placed.contains(&i) {
            objs.push((String::new(), String::new(), 0, i));
        }
    }
    for (_, _, _, o) in &objs {
        for k in m.elements[*o].attrs.keys() {
            if !attr_cols.contains(k) {
                attr_cols.push(k.clone());
            }
        }
    }
    let mut headers: Vec<String> = [
        "specification",
        "section",
        "level",
        "identifier",
        "type",
        "label",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    headers.extend(attr_cols.iter().cloned());
    let type_of = |o: usize| {
        m.relations
            .iter()
            .find(|r| r.source == o && r.kind == "typed_by")
            .map(|r| m.elements[r.target].name.clone())
            .unwrap_or_default()
    };
    let out = objs
        .iter()
        .map(|(spec, num, depth, o)| {
            let e = &m.elements[*o];
            let mut r = vec![
                spec.clone(),
                num.clone(),
                depth.to_string(),
                e.id.clone(),
                type_of(*o),
                e.name.clone(),
            ];
            for c in &attr_cols {
                r.push(e.attrs.get(c).cloned().unwrap_or_default());
            }
            r
        })
        .collect();
    (headers, out)
}

fn markdown(m: &Model, title: &str) -> String {
    let mut s = String::new();
    let t = m
        .meta
        .get("header")
        .and_then(|h| h.get("title"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .unwrap_or(title);
    s.push_str(&format!("# {t}\n\n"));
    let n_obj = m
        .elements
        .iter()
        .filter(|e| e.kind == "spec-object")
        .count();
    let n_rel = m.relations.iter().filter(|r| r.trace).count();
    s.push_str(&format!("_{n_obj} requirements, {n_rel} relations._\n\n"));
    let rows = hierarchy_rows(m);
    let mut cur_spec = None;
    for (spec, num, depth, h) in &rows {
        if cur_spec != Some(*spec) {
            cur_spec = Some(*spec);
            s.push_str(&format!("## {}\n\n", m.elements[*spec].name));
        }
        let Some(o) = object_of(m, *h) else { continue };
        let e = &m.elements[o];
        let level = (2 + depth).min(6);
        s.push_str(&format!(
            "{} {num} {}\n\n",
            "#".repeat(level),
            e.name.replace('\n', " ")
        ));
        s.push_str(&format!("`{}`\n\n", e.id));
        let text = object_text(&e.attrs);
        if let Some(t) = &text {
            if squash(t) != e.name {
                s.push_str(t);
                s.push_str("\n\n");
            }
        }
        let rest: Vec<(&String, &String)> = e
            .attrs
            .iter()
            .filter(|(k, v)| {
                !v.is_empty()
                    && text.as_deref() != Some(v.as_str())
                    && squash(v) != e.name
                    && *k != "LAST-CHANGE"
            })
            .collect();
        if !rest.is_empty() {
            s.push_str("| Attribute | Value |\n|---|---|\n");
            for (k, v) in rest {
                s.push_str(&format!(
                    "| {} | {} |\n",
                    k.replace('|', "\\|"),
                    v.replace('|', "\\|").replace('\n', "<br>")
                ));
            }
            s.push('\n');
        }
        let links: Vec<String> = m
            .relations
            .iter()
            .filter(|r| r.trace && r.source == o)
            .map(|r| {
                format!(
                    "{} → {} (`{}`)",
                    r.kind, m.elements[r.target].name, m.elements[r.target].id
                )
            })
            .collect();
        for l in links {
            s.push_str(&format!("- {l}\n"));
        }
        s.push('\n');
    }
    let traces: Vec<_> = m.relations.iter().filter(|r| r.trace).collect();
    if !traces.is_empty() {
        s.push_str("## Relations\n\n| Relation | Source | Target |\n|---|---|---|\n");
        for r in traces {
            s.push_str(&format!(
                "| {} | {} (`{}`) | {} (`{}`) |\n",
                r.kind,
                m.elements[r.source].name.replace('|', "\\|"),
                m.elements[r.source].id,
                m.elements[r.target].name.replace('|', "\\|"),
                m.elements[r.target].id
            ));
        }
    }
    s
}

// ---------------------------------------------------------------- edit

fn xml_attr_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
        .replace('\n', "&#10;")
}

fn xml_text_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The qualified tag name of `n` as written in the source.
fn src_qname<'t>(text: &'t str, n: Node) -> &'t str {
    let r = n.range();
    let s = &text[r.start + 1..r.end];
    let end = s
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(s.len());
    &s[..end]
}

fn prefix_of(qname: &str) -> &str {
    match qname.find(':') {
        Some(p) => &qname[..=p],
        None => "",
    }
}

/// Splice an attribute-value change into one ReqIF document. Returns the new text and what changed.
fn edit_doc(
    text: &str,
    id: &str,
    attribute: &str,
    value: &str,
    raw_xhtml: bool,
) -> Result<Option<(String, Value)>, FmtError> {
    let doc = Document::parse_with_options(text, xml_opts()).map_err(parse_err)?;
    let Some(obj) = doc.descendants().find(|n| {
        n.is_element() && n.attribute("IDENTIFIER") == Some(id) && child(*n, "TYPE").is_some()
    }) else {
        return Ok(None);
    };
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let obj_q = src_qname(text, obj);
    let p = prefix_of(obj_q).to_string();
    let before;
    let kind;
    if attribute.eq_ignore_ascii_case("LONG-NAME") || attribute.eq_ignore_ascii_case("DESC") {
        let an = attribute.to_uppercase();
        kind = "XML-ATTRIBUTE".to_string();
        match obj.attributes().find(|a| a.name() == an) {
            Some(a) => {
                before = Some(a.value().to_string());
                edits.push((a.range_value(), xml_attr_escape(value)));
            }
            None => {
                before = None;
                let at = obj.range().start + 1 + obj_q.len();
                edits.push((at..at, format!(" {an}=\"{}\"", xml_attr_escape(value))));
            }
        }
    } else {
        let type_id =
            ref_of(obj, "TYPE").ok_or_else(|| FmtError::Parse(format!("{id} has no TYPE")))?;
        let defs: Vec<Node> = doc
            .descendants()
            .find(|n| n.is_element() && n.attribute("IDENTIFIER") == Some(type_id.as_str()))
            .and_then(|ty| child(ty, "SPEC-ATTRIBUTES"))
            .map(|sa| elems(sa).collect())
            .unwrap_or_default();
        let def: Option<Node> = defs
            .iter()
            .find(|d| d.attribute("IDENTIFIER") == Some(attribute))
            .or_else(|| {
                defs.iter().find(|d| {
                    d.attribute("LONG-NAME")
                        .is_some_and(|l| l.eq_ignore_ascii_case(attribute))
                })
            })
            .copied();
        let (def_id, kind_s) = match def {
            Some(d) => {
                let dtag = d.tag_name().name();
                (
                    d.attribute("IDENTIFIER").unwrap_or("").to_string(),
                    dtag.strip_prefix("ATTRIBUTE-DEFINITION-")
                        .unwrap_or(dtag)
                        .to_string(),
                )
            }
            None => {
                // The type is not in this file (partial exports): accept a definition id the object already has a value for.
                let v = child(obj, "VALUES")
                    .and_then(|vs| elems(vs).find(|v| ref_of(*v, "DEFINITION").as_deref() == Some(attribute)))
                    .ok_or_else(|| {
                        let names: Vec<&str> = defs.iter().filter_map(|d| d.attribute("LONG-NAME")).collect();
                        FmtError::Args(format!("type of {id} has no attribute {attribute:?}; attributes: {names:?} (or LONG-NAME/DESC)"))
                    })?;
                let tag = v.tag_name().name();
                (
                    attribute.to_string(),
                    tag.strip_prefix("ATTRIBUTE-VALUE-")
                        .unwrap_or(tag)
                        .to_string(),
                )
            }
        };
        kind = kind_s;
        // Validate typed values.
        match kind.as_str() {
            "INTEGER" => {
                value.trim().parse::<i64>().map_err(|_| {
                    FmtError::Args(format!("{attribute} is INTEGER; {value:?} is not"))
                })?;
            }
            "REAL" => {
                value.trim().parse::<f64>().map_err(|_| {
                    FmtError::Args(format!("{attribute} is REAL; {value:?} is not"))
                })?;
            }
            "BOOLEAN" if !matches!(value.trim(), "true" | "false") => {
                return Err(FmtError::Args(format!(
                    "{attribute} is BOOLEAN: use true or false"
                )));
            }
            "DATE" if chrono::DateTime::parse_from_rfc3339(value.trim()).is_err() => {
                return Err(FmtError::Args(format!(
                    "{attribute} is DATE: use xsd:dateTime like 2024-01-31T12:00:00+00:00"
                )));
            }
            _ => {}
        }
        let existing = child(obj, "VALUES").and_then(|vs| {
            elems(vs).find(|v| ref_of(*v, "DEFINITION").as_deref() == Some(def_id.as_str()))
        });
        let types_doc = &doc;
        // Enumeration value ids.
        let enum_ids = || -> Result<Vec<String>, FmtError> {
            let dt = def.and_then(|d| ref_of(d, "TYPE")).ok_or_else(|| {
                FmtError::Args(format!(
                    "the enumeration definition of {attribute} is not in this file"
                ))
            })?;
            let dtn = types_doc
                .descendants()
                .find(|n| n.is_element() && n.attribute("IDENTIFIER") == Some(dt.as_str()))
                .ok_or_else(|| FmtError::Parse(format!("enumeration datatype {dt} not found")))?;
            let evs: Vec<(String, String)> = child(dtn, "SPECIFIED-VALUES")
                .map(|sv| {
                    kids(sv, "ENUM-VALUE")
                        .map(|e| {
                            (
                                e.attribute("IDENTIFIER").unwrap_or("").to_string(),
                                e.attribute("LONG-NAME").unwrap_or("").to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|v| {
                    evs.iter()
                        .find(|(i, l)| i == v || l.eq_ignore_ascii_case(v))
                        .map(|(i, _)| i.clone())
                        .ok_or_else(|| {
                            FmtError::Args(format!(
                                "{v:?} is not a value of {attribute}; values: {:?}",
                                evs.iter().map(|e| &e.1).collect::<Vec<_>>()
                            ))
                        })
                })
                .collect()
        };
        let xhtml_body = || -> String {
            // Reuse the document's XHTML prefix when the root declares one.
            let root = doc.root_element();
            let xp = root
                .namespaces()
                .find(|ns| ns.uri() == "http://www.w3.org/1999/xhtml")
                .and_then(|ns| ns.name())
                .map(str::to_string);
            let (open, decl) = match &xp {
                Some(x) => (format!("{x}:"), String::new()),
                None => (
                    "xhtml:".to_string(),
                    " xmlns:xhtml=\"http://www.w3.org/1999/xhtml\"".to_string(),
                ),
            };
            let inner = if raw_xhtml {
                value.to_string()
            } else {
                value
                    .split("\n\n")
                    .map(|para| {
                        format!(
                            "<{open}p>{}</{open}p>",
                            xml_text_escape(para.trim()).replace('\n', &format!("<{open}br/>"))
                        )
                    })
                    .collect::<String>()
            };
            format!("<{open}div{decl}>{inner}</{open}div>")
        };
        match existing {
            Some(v) => {
                before = read_value(v, &Types::default()).map(|x| x.1);
                match kind.as_str() {
                    "XHTML" => {
                        let tv = child(v, "THE-VALUE");
                        let new = xhtml_body();
                        match tv {
                            Some(tv) => {
                                let q = src_qname(text, tv).to_string();
                                edits.push((tv.range(), format!("<{q}>{new}</{q}>")));
                            }
                            None => {
                                let r = v.range();
                                let close = text[..r.end].rfind("</").unwrap_or(r.end);
                                edits.push((
                                    close..close,
                                    format!("<{p}THE-VALUE>{new}</{p}THE-VALUE>"),
                                ));
                            }
                        }
                    }
                    "ENUMERATION" => {
                        let ids = enum_ids()?;
                        let refs: String = ids
                            .iter()
                            .map(|i| format!("<{p}ENUM-VALUE-REF>{i}</{p}ENUM-VALUE-REF>"))
                            .collect();
                        match child(v, "VALUES") {
                            Some(vs) => {
                                edits.push((vs.range(), format!("<{p}VALUES>{refs}</{p}VALUES>")))
                            }
                            None => {
                                let r = v.range();
                                let close = text[..r.end].rfind("</").unwrap_or(r.end);
                                edits
                                    .push((close..close, format!("<{p}VALUES>{refs}</{p}VALUES>")));
                            }
                        }
                    }
                    _ => match v.attributes().find(|a| a.name() == "THE-VALUE") {
                        Some(a) => edits.push((a.range_value(), xml_attr_escape(value))),
                        None => {
                            let q = src_qname(text, v);
                            let at = v.range().start + 1 + q.len();
                            edits.push((
                                at..at,
                                format!(" THE-VALUE=\"{}\"", xml_attr_escape(value)),
                            ));
                        }
                    },
                }
            }
            None => {
                before = None;
                let defn = format!("<{p}DEFINITION><{p}ATTRIBUTE-DEFINITION-{kind}-REF>{def_id}</{p}ATTRIBUTE-DEFINITION-{kind}-REF></{p}DEFINITION>");
                let new_val = match kind.as_str() {
                    "XHTML" => format!("<{p}ATTRIBUTE-VALUE-XHTML>{defn}<{p}THE-VALUE>{}</{p}THE-VALUE></{p}ATTRIBUTE-VALUE-XHTML>", xhtml_body()),
                    "ENUMERATION" => {
                        let refs: String = enum_ids()?.iter().map(|i| format!("<{p}ENUM-VALUE-REF>{i}</{p}ENUM-VALUE-REF>")).collect();
                        format!("<{p}ATTRIBUTE-VALUE-ENUMERATION>{defn}<{p}VALUES>{refs}</{p}VALUES></{p}ATTRIBUTE-VALUE-ENUMERATION>")
                    }
                    k => format!("<{p}ATTRIBUTE-VALUE-{k} THE-VALUE=\"{}\">{defn}</{p}ATTRIBUTE-VALUE-{k}>", xml_attr_escape(value)),
                };
                match child(obj, "VALUES") {
                    Some(vs) if text[vs.range()].trim_end().ends_with("/>") => {
                        edits.push((vs.range(), format!("<{p}VALUES>{new_val}</{p}VALUES>")));
                    }
                    Some(vs) => {
                        let r = vs.range();
                        let close = text[..r.end].rfind("</").unwrap_or(r.end);
                        edits.push((close..close, new_val));
                    }
                    None => {
                        let at = child(obj, "TYPE")
                            .map(|t| t.range().start)
                            .unwrap_or(obj.range().end);
                        edits.push((at..at, format!("<{p}VALUES>{new_val}</{p}VALUES>")));
                    }
                }
            }
        }
    }
    // Stamp LAST-CHANGE.
    let now = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3f+00:00")
        .to_string();
    if let Some(a) = obj.attributes().find(|a| a.name() == "LAST-CHANGE") {
        edits.push((a.range_value(), now.clone()));
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
    let mut out = text.to_string();
    for (r, s) in edits {
        out.replace_range(r, &s);
    }
    Ok(Some((
        out,
        json!({"identifier": id, "attribute": attribute, "attribute_type": kind, "before": before, "after": value, "last_change": now}),
    )))
}

fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("`id` (spec object IDENTIFIER) is required".into()))?;
    let attribute = args
        .get("attribute")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("`attribute` is required".into()))?;
    let value = match args.get("value") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => {
            return Err(FmtError::Args(
                "`value` (string, number or boolean) is required".into(),
            ))
        }
    };
    let raw = args.get("xhtml").and_then(Value::as_bool).unwrap_or(false);
    let target = formats::edit_target(path, args);
    let bytes = std::fs::read(path)?;
    let mut change = None;
    let new_bytes: Vec<u8> = if bytes.starts_with(b"PK") {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes.clone())).map_err(parse_err)?;
        let mut new_entry: Option<(String, String)> = None;
        for i in 0..z.len() {
            let mut f = z.by_index(i).map_err(parse_err)?;
            let name = String::from_utf8_lossy(f.name_raw()).into_owned();
            if name.to_lowercase().ends_with(".reqif") {
                let mut s = String::new();
                f.read_to_string(&mut s).map_err(parse_err)?;
                if let Some((t, c)) = edit_doc(&s, id, attribute, &value, raw)? {
                    new_entry = Some((name, t));
                    change = Some(c);
                    break;
                }
            }
        }
        let (entry, text) = new_entry
            .ok_or_else(|| FmtError::Args(format!("no element with IDENTIFIER {id:?}")))?;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for i in 0..z.len() {
            let f = z.by_index(i).map_err(parse_err)?;
            if f.name_raw() == entry.as_bytes() {
                drop(f);
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                w.start_file(entry.as_str(), opts).map_err(parse_err)?;
                w.write_all(text.as_bytes())?;
            } else {
                w.raw_copy_file(f).map_err(parse_err)?;
            }
        }
        w.finish().map_err(parse_err)?.into_inner()
    } else {
        let text =
            String::from_utf8(bytes).map_err(|e| FmtError::Parse(format!("not UTF-8: {e}")))?;
        let (t, c) = edit_doc(&text, id, attribute, &value, raw)?
            .ok_or_else(|| FmtError::Args(format!("no element with IDENTIFIER {id:?}")))?;
        change = Some(c);
        t.into_bytes()
    };
    let tmp = target.with_extension(format!("{}.tmp", formats::ext_of(&target)));
    std::fs::write(&tmp, &new_bytes)?;
    // Re-parse the written file before it replaces anything.
    let check = load(&tmp, ctx);
    let m = match check {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(FmtError::Other(format!(
                "edited file does not re-parse: {e}"
            )));
        }
    };
    std::fs::rename(&tmp, &target)?;
    let mut summary = change.unwrap_or(Value::Null);
    if let Some(&i) = m.index.get(id) {
        summary["element_after"] = m.element_json(i, ctx.max_text);
    }
    summary["written"] = json!(target);
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(target)],
        truncated: false,
    })
}

impl Format for ReqifFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        if head.starts_with(b"PK") {
            return if ext == "reqifz" { 90 } else { 0 };
        }
        let h = String::from_utf8_lossy(head);
        if h.contains("<REQ-IF") || h.contains("omg.org/spec/ReqIF") {
            95
        } else if ext == "reqif" {
            30
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => ops::inspect_schema(),
            Op::Query => ops::query_schema(),
            Op::Render => ops::render_schema("ReqIF has no parts: use tree or trace"),
            Op::Convert => ops::convert_schema(
                "json (whole model), csv (requirements table in specification order with section numbers, levels and one column per attribute, plus a relations table), md (requirements document: headings follow the specification hierarchy, attribute tables, trace links)",
            ),
            Op::Diff => ops::diff_schema(),
            Op::Edit => json!({"type": "object", "required": ["id", "attribute", "value"], "properties": {
                "id": {"type": "string", "description": "IDENTIFIER of the spec object (or specification / spec relation) to change."},
                "attribute": {"type": "string", "description": "Attribute definition LONG-NAME (e.g. 'ReqIF.Text', 'Status') or IDENTIFIER; or LONG-NAME / DESC to set the element's own XML attribute."},
                "value": {"type": ["string", "number", "boolean"], "description": "New value. ENUMERATION: enum LONG-NAME(s) or ids, comma-separated. XHTML: plain text (blank lines split paragraphs) unless `xhtml` is true. Validated against INTEGER/REAL/BOOLEAN/DATE types."},
                "xhtml": {"type": "boolean", "default": false, "description": "XHTML attributes: `value` is raw XHTML markup (xhtml: prefixed) placed inside the div."},
                "out": {"type": "string", "description": "Output path. Default: <stem>.edited.<ext> next to the input."},
                "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input file."}
            }}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        let mut r = ops::inspect(ctx, &m, args);
        // A requirement-centric overview: specifications with their top-level sections.
        let specs: Vec<Value> = m
            .elements
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == "specification")
            .map(|(i, e)| {
                let n = count_desc(&m, i);
                json!({"id": e.id, "name": e.name, "hierarchy_nodes": n})
            })
            .collect();
        r.summary["specifications"] = json!(specs);
        let types: Vec<Value> = m
            .elements
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind.ends_with("-type"))
            .map(|(i, e)| {
                let attrs: Vec<String> = m.elements[i]
                    .children
                    .iter()
                    .map(|&c| {
                        format!(
                            "{} ({})",
                            m.elements[c].name,
                            m.elements[c].attrs.get("type").cloned().unwrap_or_default()
                        )
                    })
                    .collect();
                json!({"id": e.id, "kind": e.kind, "name": e.name, "attributes": attrs})
            })
            .collect();
        r.summary["spec_types"] = json!(types);
        Ok(r)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        ops::query(ctx, &m, args, &ops::stem(path))
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(path, ctx)?;
        let mut a = args.clone();
        // Default tree: the specifications (the document structure), not the type system.
        if a.get("element").is_none()
            && a.get("view").and_then(Value::as_str).unwrap_or("auto") != "trace"
        {
            if let Some(g) = m.index.get("#specifications") {
                if a.get("view").and_then(Value::as_str).unwrap_or("auto") == "tree" {
                    a["element"] = json!(m.elements[*g].id);
                } else {
                    // auto: tree of the specifications plus the trace graph of everything.
                    let mut tree_args = a.clone();
                    tree_args["view"] = json!("tree");
                    tree_args["element"] = json!(m.elements[*g].id);
                    let mut r =
                        ops::render(ctx, &m, &tree_args, &ops::stem(path), &ops::stem(path))?;
                    if m.relations.iter().any(|x| x.trace) {
                        let mut ta = args.clone();
                        ta["view"] = json!("trace");
                        let t = ops::render(ctx, &m, &ta, &ops::stem(path), &ops::stem(path))?;
                        r.outputs.extend(t.outputs);
                        if let (Some(v), Some(w)) = (
                            r.summary["views"].as_array_mut(),
                            t.summary["views"].as_array(),
                        ) {
                            v.extend(w.iter().cloned());
                        }
                    }
                    return Ok(r);
                }
            }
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
        let stem = ops::stem(path);
        match to {
            "csv" => {
                let (h, rows) = requirements_table(&m);
                let p = ctx.out_path(&format!("{stem}-requirements"), "csv");
                formats::table::write_csv(&h, &rows, &p)?;
                let rels: Vec<&crate::model::Relation> =
                    m.relations.iter().filter(|r| r.trace).collect();
                let (rh, rr) = crate::model::relation_table(&m, &rels);
                let q = ctx.out_path(&format!("{stem}-relations"), "csv");
                formats::table::write_csv(&rh, &rr, &q)?;
                Ok(OpResult {
                    summary: json!({"to": "csv", "requirements": rows.len(), "columns": h, "relations": rels.len()}),
                    outputs: vec![
                        Output::file(p).with_role("requirements"),
                        Output::file(q).with_role("relations"),
                    ],
                    truncated: false,
                })
            }
            "md" | "markdown" => {
                let md = markdown(&m, &stem);
                let p = ctx.out_path(&stem, "md");
                std::fs::write(&p, &md)?;
                Ok(OpResult {
                    summary: json!({"to": "md", "bytes": md.len(), "requirements": m.elements.iter().filter(|e| e.kind == "spec-object").count()}),
                    outputs: vec![Output::file(p)],
                    truncated: false,
                })
            }
            _ => ops::convert_common(ctx, &m, to, &stem),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ma = load(a, ctx)?;
        let mb = load(b, ctx)?;
        ops::diff(ctx, &ma, &mb, args, &ops::stem(b))
    }

    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(ctx, path, args)
    }
}

fn count_desc(m: &Model, i: usize) -> usize {
    m.elements[i]
        .children
        .iter()
        .map(|&c| 1 + count_desc(m, c))
        .sum()
}
