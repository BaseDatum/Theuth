//! AutomationML (CAEX 2.15 / 3.0): instance hierarchies of InternalElements with attributes, interfaces, role
//! requirements and InternalLinks; InterfaceClass / RoleClass / SystemUnitClass / AttributeType libraries;
//! ExternalDataConnector references (COLLADA geometry, PLCopen logic).

use crate::plcopen::{Splice, apply, parse_doc, xml_attr_escape};
use crate::{arg_str, esc, rows_result, write_svg_png};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use roxmltree::Node;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Attr {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_type: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Attr>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Iface {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<Attr>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Link {
    pub name: String,
    pub a: String,
    pub b: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Elem {
    /// InstanceHierarchy | InternalElement | SystemUnitClass | RoleClass | InterfaceClass | AttributeType
    pub tag: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub path: String,
    /// RefBaseSystemUnitPath (elements) or RefBaseClassPath (classes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<Attr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub interfaces: Vec<Iface>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Elem>,
    pub line: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Lib {
    pub kind: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub classes: Vec<Elem>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Caex {
    pub file_name: String,
    pub schema_version: String,
    pub header: BTreeMap<String, String>,
    pub external_references: Vec<(String, String)>,
    pub hierarchies: Vec<Elem>,
    pub libraries: Vec<Lib>,
}

fn kids<'a, 'i: 'a>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn kid<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn text(n: Option<Node>) -> Option<String> {
    n.and_then(|x| x.text()).map(|s| s.trim().to_string())
}

fn attr_of(a: Node) -> Attr {
    Attr {
        name: a.attribute("Name").unwrap_or("").to_string(),
        value: text(kid(a, "Value"))
            .or_else(|| text(kid(a, "DefaultValue")).map(|d| format!("{d} (default)"))),
        unit: a.attribute("Unit").map(str::to_string),
        data_type: a.attribute("AttributeDataType").map(str::to_string),
        children: kids(a, "Attribute").map(attr_of).collect(),
    }
}

fn iface_of(i: Node) -> Iface {
    Iface {
        name: i.attribute("Name").unwrap_or("").to_string(),
        id: i.attribute("ID").map(str::to_string),
        class: i.attribute("RefBaseClassPath").map(str::to_string),
        attributes: kids(i, "Attribute").map(attr_of).collect(),
    }
}

/// Strip `{}` around a GUID.
fn norm_id(s: &str) -> String {
    s.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_ascii_lowercase()
}

fn elem_of(doc: &roxmltree::Document, n: Node, parent_path: &str) -> Elem {
    let tag = n.tag_name().name().to_string();
    let name = n.attribute("Name").unwrap_or("").to_string();
    let path = if parent_path.is_empty() {
        name.clone()
    } else {
        format!("{parent_path}/{name}")
    };
    let mut roles: Vec<String> = kids(n, "RoleRequirements")
        .filter_map(|r| r.attribute("RefBaseRoleClassPath"))
        .map(str::to_string)
        .collect();
    roles.extend(
        kids(n, "SupportedRoleClass")
            .filter_map(|r| r.attribute("RefRoleClassPath"))
            .map(str::to_string),
    );
    let child_tag = if tag == "InstanceHierarchy" {
        "InternalElement"
    } else {
        tag.as_str()
    };
    let mut children: Vec<Elem> = Vec::new();
    for c in n.children().filter(|c| c.is_element()) {
        let t = c.tag_name().name();
        if t == child_tag || (t == "InternalElement" && tag != "InterfaceClass") {
            children.push(elem_of(doc, c, &path));
        }
    }
    Elem {
        tag: tag.clone(),
        name,
        id: n.attribute("ID").map(str::to_string),
        path,
        base: n
            .attribute("RefBaseSystemUnitPath")
            .or(n.attribute("RefBaseClassPath"))
            .or(n.attribute("RefAttributeType"))
            .map(str::to_string),
        roles,
        attributes: kids(n, "Attribute").map(attr_of).collect(),
        interfaces: kids(n, "ExternalInterface").map(iface_of).collect(),
        links: kids(n, "InternalLink")
            .map(|l| Link {
                name: l.attribute("Name").unwrap_or("").into(),
                a: l.attribute("RefPartnerSideA").unwrap_or("").into(),
                b: l.attribute("RefPartnerSideB").unwrap_or("").into(),
            })
            .collect(),
        children,
        line: doc.text_pos_at(n.range().start).row as usize,
    }
}

pub fn is_caex(head: &[u8]) -> bool {
    String::from_utf8_lossy(head).contains("<CAEXFile")
}

pub fn parse(src: &str) -> Result<Caex, FmtError> {
    let doc = parse_doc(src)?;
    let root = doc.root_element();
    if root.tag_name().name() != "CAEXFile" {
        return Err(FmtError::Parse(format!(
            "root element is <{}>, not <CAEXFile>",
            root.tag_name().name()
        )));
    }
    let mut c = Caex {
        file_name: root.attribute("FileName").unwrap_or("").to_string(),
        schema_version: root.attribute("SchemaVersion").unwrap_or("").to_string(),
        ..Default::default()
    };
    for ai in kids(root, "AdditionalInformation") {
        for a in ai.attributes() {
            c.header.insert(a.name().to_string(), a.value().to_string());
        }
        for d in ai
            .descendants()
            .filter(|d| d.is_element() && d.children().all(|k| !k.is_element()))
        {
            if let Some(t) = d.text().map(str::trim).filter(|t| !t.is_empty()) {
                c.header
                    .insert(d.tag_name().name().to_string(), t.to_string());
            }
        }
    }
    for sdi in kids(root, "SourceDocumentInformation").chain(kids(root, "SuperiorStandardVersion"))
    {
        for a in sdi.attributes() {
            c.header.insert(a.name().to_string(), a.value().to_string());
        }
        if let Some(t) = sdi.text().map(str::trim).filter(|t| !t.is_empty()) {
            c.header
                .insert(sdi.tag_name().name().to_string(), t.to_string());
        }
    }
    for e in kids(root, "ExternalReference") {
        c.external_references.push((
            e.attribute("Alias").unwrap_or("").to_string(),
            e.attribute("Path").unwrap_or("").to_string(),
        ));
    }
    for ih in kids(root, "InstanceHierarchy") {
        c.hierarchies.push(elem_of(&doc, ih, ""));
    }
    for (lib_tag, class_tag) in [
        ("InterfaceClassLib", "InterfaceClass"),
        ("RoleClassLib", "RoleClass"),
        ("SystemUnitClassLib", "SystemUnitClass"),
        ("AttributeTypeLib", "AttributeType"),
    ] {
        for l in kids(root, lib_tag) {
            let name = l.attribute("Name").unwrap_or("").to_string();
            c.libraries.push(Lib {
                kind: lib_tag.into(),
                version: text(kid(l, "Version")),
                classes: kids(l, class_tag)
                    .map(|k| elem_of(&doc, k, &name))
                    .collect(),
                name,
            });
        }
    }
    Ok(c)
}

fn walk<'a>(e: &'a Elem, depth: usize, out: &mut Vec<(usize, &'a Elem)>) {
    out.push((depth, e));
    for c in &e.children {
        walk(c, depth + 1, out);
    }
}

impl Caex {
    /// Every hierarchy node (hierarchies themselves at depth 0).
    fn nodes(&self) -> Vec<(usize, &Elem)> {
        let mut v = Vec::new();
        for h in &self.hierarchies {
            walk(h, 0, &mut v);
        }
        v
    }
    fn classes(&self) -> Vec<(&Lib, usize, &Elem)> {
        let mut v = Vec::new();
        for l in &self.libraries {
            let mut w = Vec::new();
            for c in &l.classes {
                walk(c, 0, &mut w);
            }
            v.extend(w.into_iter().map(|(d, e)| (l, d, e)));
        }
        v
    }
    fn id_index(&self) -> HashMap<String, &Elem> {
        self.nodes()
            .into_iter()
            .filter_map(|(_, e)| e.id.as_ref().map(|i| (norm_id(i), e)))
            .collect()
    }
    /// All links with their owner path.
    fn links(&self) -> Vec<(&Elem, &Link)> {
        self.nodes()
            .into_iter()
            .flat_map(|(_, e)| e.links.iter().map(move |l| (e, l)))
            .collect()
    }
    /// Resolve `ID:Interface` (or `Path:Interface`) to (element path, interface name).
    fn resolve_side(&self, side: &str, ids: &HashMap<String, &Elem>) -> (Option<String>, String) {
        let (el, iface) = side
            .rsplit_once(':')
            .map(|(a, b)| (a, b.to_string()))
            .unwrap_or((side, String::new()));
        let p = ids.get(&norm_id(el)).map(|e| e.path.clone()).or_else(|| {
            self.nodes()
                .iter()
                .find(|(_, e)| e.path == el)
                .map(|(_, e)| e.path.clone())
        });
        (p, iface)
    }
    /// Interfaces that point at external documents (COLLADA, PLCopen XML, …), in the hierarchy and in
    /// SystemUnitClass libraries.
    fn external_connectors(&self) -> Vec<Value> {
        let mut v = Vec::new();
        let all = self
            .nodes()
            .into_iter()
            .map(|(_, e)| ("instance", e))
            .chain(self.classes().into_iter().map(|(_, _, e)| ("library", e)));
        for (scope, e) in all {
            for i in &e.interfaces {
                let class = i.class.clone().unwrap_or_default();
                let uri = i
                    .attributes
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case("refURI"))
                    .and_then(|a| a.value.clone());
                let is_ext = class.contains("ExternalDataConnector")
                    || class.contains("COLLADA")
                    || class.contains("PLCopen")
                    || uri.is_some();
                if is_ext {
                    let kind = if class.contains("COLLADA")
                        || uri
                            .as_deref()
                            .is_some_and(|u| u.to_ascii_lowercase().contains(".dae"))
                    {
                        "COLLADA"
                    } else if class.contains("PLCopen")
                        || uri
                            .as_deref()
                            .is_some_and(|u| u.to_ascii_lowercase().ends_with(".xml"))
                    {
                        "PLCopenXML"
                    } else {
                        "external"
                    };
                    v.push(json!({"scope": scope, "element": e.path, "element_id": e.id, "interface": i.name, "class": class, "kind": kind, "ref_uri": uri}));
                }
            }
        }
        v
    }
}

fn count_attrs(a: &[Attr]) -> usize {
    a.iter().map(|x| 1 + count_attrs(&x.children)).sum()
}

fn flat_attrs(prefix: &str, a: &[Attr], out: &mut Vec<(String, Attr)>) {
    for x in a {
        let p = if prefix.is_empty() {
            x.name.clone()
        } else {
            format!("{prefix}/{}", x.name)
        };
        out.push((
            p.clone(),
            Attr {
                children: Vec::new(),
                ..x.clone()
            },
        ));
        flat_attrs(&p, &x.children, out);
    }
}

fn last_seg(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

fn read_caex(path: &Path) -> Result<(String, Caex), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > 512 * 1024 * 1024 {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; CAEX files above 512 MiB are not loaded"
        )));
    }
    let bytes = std::fs::read(path)?;
    let s = String::from_utf8_lossy(&bytes).into_owned();
    let s = s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s);
    let c = parse(&s)?;
    Ok((s, c))
}

// ---------------- inspect ----------------

fn tree_json(e: &Elem, depth: usize, max_depth: usize, budget: &mut usize) -> Value {
    *budget = budget.saturating_sub(1);
    let mut o = json!({"name": e.name});
    if let Some(i) = &e.id {
        o["id"] = json!(i);
    }
    if let Some(b) = &e.base {
        o["class"] = json!(b);
    }
    if !e.roles.is_empty() {
        o["roles"] = json!(e.roles);
    }
    if !e.attributes.is_empty() {
        o["attributes"] = json!(count_attrs(&e.attributes));
    }
    if !e.interfaces.is_empty() {
        o["interfaces"] = json!(
            e.interfaces
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>()
        );
    }
    if !e.children.is_empty() {
        if depth < max_depth && *budget > 0 {
            let mut kids: Vec<Value> = Vec::new();
            for c in &e.children {
                if *budget == 0 {
                    break;
                }
                kids.push(tree_json(c, depth + 1, max_depth, budget));
            }
            let more = e.children.len() - kids.len();
            o["children"] = json!(kids);
            if more > 0 {
                o["more_children"] = json!(more);
            }
        } else {
            o["child_count"] = json!(e.children.len());
        }
    }
    o
}

fn inspect(ctx: &Ctx, c: &Caex, args: &Value) -> Result<OpResult, FmtError> {
    let max_depth = args.get("max_depth").and_then(Value::as_u64).unwrap_or(6) as usize;
    let nodes = c.nodes();
    let elems: Vec<&Elem> = nodes
        .iter()
        .filter(|(_, e)| e.tag == "InternalElement")
        .map(|(_, e)| *e)
        .collect();
    if let Some(sel) = arg_str(args, "element") {
        let e = find_elem(c, sel)?;
        let mut flat = Vec::new();
        flat_attrs("", &e.attributes, &mut flat);
        let ids = c.id_index();
        let links: Vec<Value> = c
            .links()
            .into_iter()
            .filter(|(_, l)| [&l.a, &l.b].iter().any(|s| c.resolve_side(s, &ids).0.as_deref() == Some(&e.path)))
            .map(|(o, l)| json!({"name": l.name, "owner": o.path, "a": c.resolve_side(&l.a, &ids), "b": c.resolve_side(&l.b, &ids)}))
            .collect();
        let s = json!({"element": {"name": e.name, "id": e.id, "path": e.path, "class": e.base, "roles": e.roles, "line": e.line},
            "attributes": flat.iter().map(|(p, a)| json!({"path": p, "value": a.value, "unit": a.unit, "data_type": a.data_type})).collect::<Vec<_>>(),
            "interfaces": e.interfaces, "links": links,
            "children": e.children.iter().map(|k| json!({"name": k.name, "id": k.id, "class": k.base})).collect::<Vec<_>>()});
        return Ok(OpResult {
            summary: s,
            outputs: vec![],
            truncated: false,
        });
    }
    let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_role: BTreeMap<String, usize> = BTreeMap::new();
    for e in &elems {
        *by_class
            .entry(e.base.clone().unwrap_or_else(|| "(none)".into()))
            .or_default() += 1;
        for r in &e.roles {
            *by_role.entry(r.clone()).or_default() += 1;
        }
    }
    let top = |m: BTreeMap<String, usize>| {
        let mut v: Vec<(String, usize)> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(25);
        v.into_iter()
            .map(|(k, n)| json!({"path": k, "count": n}))
            .collect::<Vec<_>>()
    };
    let mut budget = ctx.max_rows;
    let trees: Vec<Value> = c
        .hierarchies
        .iter()
        .map(|h| tree_json(h, 0, max_depth, &mut budget))
        .collect();
    let libs: Vec<Value> = c
        .libraries
        .iter()
        .map(|l| {
            let mut w = Vec::new();
            for k in &l.classes {
                walk(k, 0, &mut w);
            }
            json!({"kind": l.kind, "name": l.name, "version": l.version, "classes": w.len(), "top_classes": l.classes.iter().take(30).map(|k| k.name.as_str()).collect::<Vec<_>>()})
        })
        .collect();
    let s = json!({
        "format": "aml", "file_name": c.file_name, "schema_version": c.schema_version, "header": c.header,
        "external_references": c.external_references.iter().map(|(a, p)| json!({"alias": a, "path": p})).collect::<Vec<_>>(),
        "counts": {
            "instance_hierarchies": c.hierarchies.len(), "internal_elements": elems.len(),
            "attributes": elems.iter().map(|e| count_attrs(&e.attributes)).sum::<usize>(),
            "external_interfaces": elems.iter().map(|e| e.interfaces.len()).sum::<usize>(),
            "internal_links": c.links().len(),
            "max_depth": nodes.iter().map(|(d, _)| *d).max().unwrap_or(0),
            "libraries": c.libraries.len(), "classes": c.classes().len(),
        },
        "elements_by_class": top(by_class), "elements_by_role": top(by_role),
        "external_data_connectors": c.external_connectors(),
        "hierarchy": trees, "libraries": libs,
    });
    Ok(OpResult {
        summary: s,
        outputs: vec![],
        truncated: budget == 0,
    })
}

/// Element by ID, path or unique name: instance hierarchy first, then library classes and their InternalElements.
fn find_elem<'a>(c: &'a Caex, sel: &str) -> Result<&'a Elem, FmtError> {
    let mut nodes = c.nodes();
    nodes.extend(c.classes().into_iter().map(|(_, d, e)| (d, e)));
    if let Some((_, e)) = nodes
        .iter()
        .find(|(_, e)| e.id.as_deref().is_some_and(|i| norm_id(i) == norm_id(sel)))
    {
        return Ok(e);
    }
    if let Some((_, e)) = nodes.iter().find(|(_, e)| e.path == sel) {
        return Ok(e);
    }
    let by_name: Vec<&&Elem> = nodes
        .iter()
        .map(|(_, e)| e)
        .filter(|e| e.name == sel)
        .collect();
    match by_name.len() {
        1 => Ok(by_name[0]),
        0 => Err(FmtError::Args(format!(
            "no element with ID, path or name `{sel}`"
        ))),
        n => Err(FmtError::Args(format!(
            "{n} elements are named `{sel}`; pass the ID or full path (e.g. {})",
            by_name[0].path
        ))),
    }
}

// ---------------- query ----------------

fn query(ctx: &Ctx, c: &Caex, args: &Value) -> Result<OpResult, FmtError> {
    use crate::plc::matches;
    let what = arg_str(args, "what").unwrap_or("elements");
    let name = arg_str(args, "name");
    let class = arg_str(args, "class");
    let role = arg_str(args, "role");
    let under = arg_str(args, "path");
    let attr = arg_str(args, "attribute");
    let value = arg_str(args, "value");
    let ids = c.id_index();
    let in_scope =
        |e: &Elem| under.is_none_or(|u| e.path == u || e.path.starts_with(&format!("{u}/")));
    let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match what {
        "elements" => {
            let rows = c
                .nodes()
                .into_iter()
                .filter(|(_, e)| {
                    e.tag == "InternalElement"
                        && in_scope(e)
                        && matches(name, &e.name)
                        && class
                            .is_none_or(|k| e.base.as_deref().is_some_and(|b| matches(Some(k), b)))
                        && role.is_none_or(|r| e.roles.iter().any(|x| matches(Some(r), x)))
                })
                .filter(|(_, e)| {
                    attr.is_none() || {
                        let mut f = Vec::new();
                        flat_attrs("", &e.attributes, &mut f);
                        f.iter().any(|(p, a)| {
                            matches(attr, p)
                                && value.is_none_or(|v| {
                                    a.value.as_deref().is_some_and(|x| matches(Some(v), x))
                                })
                        })
                    }
                })
                .map(|(d, e)| {
                    vec![
                        e.id.clone().unwrap_or_default(),
                        e.path.clone(),
                        e.name.clone(),
                        d.to_string(),
                        e.base.clone().unwrap_or_default(),
                        e.roles.join(" "),
                        count_attrs(&e.attributes).to_string(),
                        e.interfaces.len().to_string(),
                        e.children.len().to_string(),
                    ]
                })
                .collect();
            (
                vec![
                    "id",
                    "path",
                    "name",
                    "depth",
                    "class",
                    "roles",
                    "attributes",
                    "interfaces",
                    "children",
                ],
                rows,
            )
        }
        "attributes" => {
            let mut rows = Vec::new();
            for (_, e) in c
                .nodes()
                .into_iter()
                .filter(|(_, e)| in_scope(e) && matches(name, &e.name))
            {
                let mut f = Vec::new();
                flat_attrs("", &e.attributes, &mut f);
                for (p, a) in f {
                    if matches(attr, &p)
                        && value
                            .is_none_or(|v| a.value.as_deref().is_some_and(|x| matches(Some(v), x)))
                    {
                        rows.push(vec![
                            e.id.clone().unwrap_or_default(),
                            e.path.clone(),
                            p,
                            a.value.unwrap_or_default(),
                            a.unit.unwrap_or_default(),
                            a.data_type.unwrap_or_default(),
                        ]);
                    }
                }
            }
            (
                vec![
                    "element_id",
                    "element",
                    "attribute",
                    "value",
                    "unit",
                    "data_type",
                ],
                rows,
            )
        }
        "links" => {
            let rows = c
                .links()
                .into_iter()
                .filter(|(o, l)| in_scope(o) && matches(name, &l.name))
                .map(|(o, l)| {
                    let (pa, ia) = c.resolve_side(&l.a, &ids);
                    let (pb, ib) = c.resolve_side(&l.b, &ids);
                    vec![
                        l.name.clone(),
                        o.path.clone(),
                        pa.unwrap_or_else(|| format!("unresolved {}", l.a)),
                        ia,
                        pb.unwrap_or_else(|| format!("unresolved {}", l.b)),
                        ib,
                    ]
                })
                .collect();
            (
                vec![
                    "name",
                    "owner",
                    "a_element",
                    "a_interface",
                    "b_element",
                    "b_interface",
                ],
                rows,
            )
        }
        "interfaces" => {
            let mut rows = Vec::new();
            let all = c
                .nodes()
                .into_iter()
                .map(|(_, e)| e)
                .chain(c.classes().into_iter().map(|(_, _, e)| e));
            for e in all.filter(|e| in_scope(e)) {
                for i in e.interfaces.iter().filter(|i| {
                    matches(name, &i.name)
                        && class
                            .is_none_or(|k| i.class.as_deref().is_some_and(|b| matches(Some(k), b)))
                }) {
                    let uri = i
                        .attributes
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("refURI"))
                        .and_then(|a| a.value.clone())
                        .unwrap_or_default();
                    rows.push(vec![
                        e.path.clone(),
                        i.name.clone(),
                        i.id.clone().unwrap_or_default(),
                        i.class.clone().unwrap_or_default(),
                        uri,
                    ]);
                }
            }
            (vec!["element", "interface", "id", "class", "ref_uri"], rows)
        }
        "classes" => {
            let rows = c
                .classes()
                .into_iter()
                .filter(|(_, _, e)| matches(name, &e.name))
                .map(|(l, d, e)| {
                    vec![
                        l.kind.clone(),
                        e.path.clone(),
                        d.to_string(),
                        e.base.clone().unwrap_or_default(),
                        count_attrs(&e.attributes).to_string(),
                        e.interfaces.len().to_string(),
                        e.children.len().to_string(),
                    ]
                })
                .collect();
            (
                vec![
                    "library_kind",
                    "path",
                    "depth",
                    "base",
                    "attributes",
                    "interfaces",
                    "children",
                ],
                rows,
            )
        }
        other => {
            return Err(FmtError::Args(format!(
                "unknown `what` = {other:?}; use elements | attributes | links | interfaces | classes"
            )));
        }
    };
    let total = rows.len();
    let (rows_json, outputs, truncated) =
        rows_result(ctx, &format!("aml-{what}"), &headers, rows, false)?;
    Ok(OpResult {
        summary: json!({"what": what, "count": total, "rows": rows_json}),
        outputs,
        truncated,
    })
}

// ---------------- render ----------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Added,
    Removed,
    Changed,
}

fn tree_svg(
    title: &str,
    c: &Caex,
    root: Option<&Elem>,
    max_nodes: usize,
    marks: &HashMap<String, Mark>,
) -> (String, usize) {
    let mut rows: Vec<(usize, &Elem)> = Vec::new();
    match root {
        Some(r) => walk(r, 0, &mut rows),
        None => {
            for h in &c.hierarchies {
                walk(h, 0, &mut rows);
            }
        }
    }
    let total = rows.len();
    rows.truncate(max_nodes);
    let (rh, indent, pad, top) = (24.0, 22.0, 24.0, 56.0);
    let row_of: HashMap<&str, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, (_, e))| (e.path.as_str(), i))
        .collect();
    let mut s = String::new();
    let mut body = String::new();
    let mut max_x: f64 = 400.0;
    for (i, (d, e)) in rows.iter().enumerate() {
        let x = pad + *d as f64 * indent;
        let y = top + i as f64 * rh;
        // Elbow from parent.
        if *d > 0
            && let Some(pp) = e.path.rsplit_once('/').map(|(p, _)| p)
            && let Some(&pi) = row_of.get(pp)
        {
            let px = pad + (*d - 1) as f64 * indent + 6.0;
            let py = top + pi as f64 * rh + 6.0;
            let _ = write!(
                body,
                r##"<path d="M{px},{py} L{px},{y} L{},{y}" fill="none" stroke="#9ca3af" stroke-width="1"/>"##,
                x - 2.0
            );
        }
        let (fill, stroke) = match (
            e.tag.as_str(),
            marks.get(e.id.as_deref().map(norm_id).unwrap_or_default().as_str()),
        ) {
            (_, Some(Mark::Added)) => ("#22c55e", "#15803d"),
            (_, Some(Mark::Removed)) => ("#ef4444", "#b91c1c"),
            (_, Some(Mark::Changed)) => ("#f59e0b", "#b45309"),
            ("InstanceHierarchy", _) => ("#1d4ed8", "#1e3a8a"),
            _ if e.children.is_empty() => ("#e5e7eb", "#6b7280"),
            _ => ("#93c5fd", "#1d4ed8"),
        };
        let _ = write!(
            body,
            r#"<rect x="{x}" y="{}" width="12" height="12" rx="2" fill="{fill}" stroke="{stroke}"/>"#,
            y - 0.0
        );
        let mut tx = x + 18.0;
        let weight = if e.tag == "InstanceHierarchy" || !e.children.is_empty() {
            "bold"
        } else {
            "normal"
        };
        let _ = write!(
            body,
            r##"<text x="{tx}" y="{}" font-size="13" font-weight="{weight}" fill="#111827">{}</text>"##,
            y + 10.5,
            esc(&e.name)
        );
        tx += crate::text_width(&e.name, 13.0, weight == "bold") + 10.0;
        if let Some(b) = &e.base {
            let t = format!(": {}", last_seg(b));
            let _ = write!(
                body,
                r##"<text x="{tx}" y="{}" font-size="11.5" fill="#6b7280">{}</text>"##,
                y + 10.5,
                esc(&t)
            );
            tx += crate::text_width(&t, 11.5, false) + 10.0;
        }
        for r in e.roles.iter().take(3) {
            let t = last_seg(r);
            let w = crate::text_width(t, 10.0, false) + 12.0;
            let _ = write!(
                body,
                r##"<rect x="{tx}" y="{}" width="{w}" height="15" rx="7" fill="#ede9fe" stroke="#7c3aed" stroke-width="0.8"/><text x="{}" y="{}" font-size="10" fill="#5b21b6">{}</text>"##,
                y - 1.5,
                tx + 5.0,
                y + 9.5,
                esc(t)
            );
            tx += w + 5.0;
        }
        let na = count_attrs(&e.attributes);
        if na > 0 || !e.interfaces.is_empty() {
            let mut parts = Vec::new();
            if na > 0 {
                parts.push(format!("{na} attr"));
            }
            if !e.interfaces.is_empty() {
                parts.push(format!(
                    "{} interface{}",
                    e.interfaces.len(),
                    if e.interfaces.len() == 1 { "" } else { "s" }
                ));
            }
            let t = parts.join(" · ");
            let _ = write!(
                body,
                r##"<text x="{tx}" y="{}" font-size="10.5" fill="#0f766e">{t}</text>"##,
                y + 10.0
            );
            tx += crate::text_width(&t, 10.5, false);
        }
        max_x = max_x.max(tx + 10.0);
    }
    // InternalLinks as arcs on the right.
    let ids = c.id_index();
    let mut arcs = String::new();
    let mut n_arcs = 0;
    let arc_x = max_x + 20.0;
    let mut max_bulge: f64 = 0.0;
    for (_, l) in c.links() {
        let (Some(pa), _) = c.resolve_side(&l.a, &ids) else {
            continue;
        };
        let (Some(pb), _) = c.resolve_side(&l.b, &ids) else {
            continue;
        };
        let (Some(&ra), Some(&rb)) = (row_of.get(pa.as_str()), row_of.get(pb.as_str())) else {
            continue;
        };
        let (ya, yb) = (top + ra as f64 * rh + 6.0, top + rb as f64 * rh + 6.0);
        let bulge = 20.0 + ((yb - ya).abs() / rh).sqrt() * 18.0;
        max_bulge = max_bulge.max(bulge);
        let _ = write!(
            arcs,
            r##"<path d="M{arc_x},{ya} C{},{ya} {},{yb} {arc_x},{yb}" fill="none" stroke="#db2777" stroke-width="1.3" opacity="0.75"/><circle cx="{arc_x}" cy="{ya}" r="2.5" fill="#db2777"/><circle cx="{arc_x}" cy="{yb}" r="2.5" fill="#db2777"/>"##,
            arc_x + bulge,
            arc_x + bulge
        );
        n_arcs += 1;
    }
    let w = arc_x + max_bulge + pad + 10.0;
    let more = total - rows.len();
    let h = top + rows.len() as f64 * rh + if more > 0 { 30.0 } else { 10.0 } + 30.0;
    let _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" font-family="Helvetica, Arial, sans-serif">"#
    );
    let _ = write!(
        s,
        r##"<rect width="{w}" height="{h}" fill="#ffffff"/><text x="{pad}" y="32" font-size="18" font-weight="bold" fill="#111827">{}</text>"##,
        esc(title)
    );
    s.push_str(&body);
    s.push_str(&arcs);
    if more > 0 {
        let _ = write!(
            s,
            r##"<text x="{pad}" y="{}" font-size="12" fill="#6b7280">… {more} more elements (raise max_nodes or render a sub-tree with `root`)</text>"##,
            top + rows.len() as f64 * rh + 14.0
        );
    }
    let _ = write!(
        s,
        r##"<text x="{pad}" y="{}" font-size="11" fill="#6b7280">{} elements · {} InternalLinks drawn (pink arcs) · purple pills = roles · grey = SystemUnitClass</text>"##,
        h - 12.0,
        total,
        n_arcs
    );
    s.push_str("</svg>");
    (s, total)
}

fn render(ctx: &Ctx, c: &Caex, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let width = args
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(1600)
        .clamp(200, 8000) as u32;
    let max_nodes = args
        .get("max_nodes")
        .and_then(Value::as_u64)
        .unwrap_or(300)
        .max(1) as usize;
    let root = arg_str(args, "root").map(|r| find_elem(c, r)).transpose()?;
    if c.hierarchies.is_empty() && root.is_none() {
        return Err(FmtError::Unsupported("the file has no InstanceHierarchy to draw (library-only CAEX file); query `classes` lists its libraries".into()));
    }
    let st = path.file_stem().and_then(|s| s.to_str()).unwrap_or("aml");
    let title = format!(
        "{} — {}",
        if c.file_name.is_empty() {
            st
        } else {
            &c.file_name
        },
        root.map(|r| r.path.as_str())
            .unwrap_or("instance hierarchy")
    );
    let (svg, total) = tree_svg(&title, c, root, max_nodes, &HashMap::new());
    let outputs = write_svg_png(
        ctx,
        &format!("{st}-hierarchy"),
        &svg,
        width,
        Some("hierarchy"),
    )?;
    Ok(OpResult {
        summary: json!({"elements": total, "drawn": total.min(max_nodes)}),
        outputs,
        truncated: total > max_nodes,
    })
}

// ---------------- convert ----------------

fn convert(ctx: &Ctx, c: &Caex, path: &Path, to: &str) -> Result<OpResult, FmtError> {
    let st = path.file_stem().and_then(|s| s.to_str()).unwrap_or("aml");
    match to {
        "json" => {
            let p = ctx.out_path(st, "json");
            let mut v = serde_json::to_value(c).map_err(|e| FmtError::Other(e.to_string()))?;
            v["external_data_connectors"] = json!(c.external_connectors());
            std::fs::write(
                &p,
                serde_json::to_string_pretty(&v).map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            Ok(OpResult {
                summary: json!({"to": "json", "elements": c.nodes().len()}),
                outputs: vec![Output::file(p)],
                truncated: false,
            })
        }
        "csv" => {
            let p = ctx.out_path(&format!("{st}-attributes"), "csv");
            let mut rows = Vec::new();
            for (_, e) in c.nodes() {
                let mut f = Vec::new();
                flat_attrs("", &e.attributes, &mut f);
                if f.is_empty() {
                    rows.push(vec![
                        e.id.clone().unwrap_or_default(),
                        e.path.clone(),
                        e.base.clone().unwrap_or_default(),
                        e.roles.join(" "),
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                    ]);
                }
                for (ap, a) in f {
                    rows.push(vec![
                        e.id.clone().unwrap_or_default(),
                        e.path.clone(),
                        e.base.clone().unwrap_or_default(),
                        e.roles.join(" "),
                        ap,
                        a.value.unwrap_or_default(),
                        a.unit.unwrap_or_default(),
                        a.data_type.unwrap_or_default(),
                    ]);
                }
            }
            let h: Vec<String> = [
                "element_id",
                "element",
                "class",
                "roles",
                "attribute",
                "value",
                "unit",
                "data_type",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            formats::table::write_csv(&h, &rows, &p)?;
            Ok(OpResult {
                summary: json!({"to": "csv", "rows": rows.len()}),
                outputs: vec![Output::file(p)],
                truncated: false,
            })
        }
        other => Err(FmtError::Unsupported(format!("convert to {other:?}"))),
    }
}

// ---------------- diff ----------------

fn elem_key(e: &Elem) -> String {
    e.id.as_deref()
        .map(norm_id)
        .unwrap_or_else(|| format!("path:{}", e.path))
}

fn diff(ctx: &Ctx, a: &Caex, b: &Caex, args: &Value) -> Result<OpResult, FmtError> {
    let idx = |c: &Caex| {
        c.nodes()
            .into_iter()
            .filter(|(_, e)| e.tag == "InternalElement")
            .map(|(_, e)| (elem_key(e), e.clone()))
            .collect::<BTreeMap<String, Elem>>()
    };
    let (ma, mb) = (idx(a), idx(b));
    let mut marks_a = HashMap::new();
    let mut marks_b = HashMap::new();
    let added: Vec<Value> = mb
        .iter()
        .filter(|(k, _)| !ma.contains_key(*k))
        .map(|(k, e)| {
            marks_b.insert(k.clone(), Mark::Added);
            json!({"id": e.id, "path": e.path, "class": e.base})
        })
        .collect();
    let removed: Vec<Value> = ma
        .iter()
        .filter(|(k, _)| !mb.contains_key(*k))
        .map(|(k, e)| {
            marks_a.insert(k.clone(), Mark::Removed);
            json!({"id": e.id, "path": e.path, "class": e.base})
        })
        .collect();
    let mut changed = Vec::new();
    for (k, ea) in &ma {
        let Some(eb) = mb.get(k) else { continue };
        let mut ch = serde_json::Map::new();
        if ea.name != eb.name {
            ch.insert("name".into(), json!([ea.name, eb.name]));
        }
        let parent = |e: &Elem| {
            e.path
                .rsplit_once('/')
                .map(|(p, _)| p.to_string())
                .unwrap_or_default()
        };
        if parent(ea) != parent(eb) {
            ch.insert("moved".into(), json!([parent(ea), parent(eb)]));
        }
        if ea.base != eb.base {
            ch.insert("class".into(), json!([ea.base, eb.base]));
        }
        if ea.roles != eb.roles {
            ch.insert("roles".into(), json!([ea.roles, eb.roles]));
        }
        let (mut fa, mut fb) = (Vec::new(), Vec::new());
        flat_attrs("", &ea.attributes, &mut fa);
        flat_attrs("", &eb.attributes, &mut fb);
        let (am, bm): (BTreeMap<_, _>, BTreeMap<_, _>) =
            (fa.into_iter().collect(), fb.into_iter().collect());
        let mut attrs = Vec::new();
        for (p, x) in &am {
            match bm.get(p) {
                None => attrs.push(json!({"attribute": p, "change": "removed", "before": x.value})),
                Some(y) if y != x => attrs.push(json!({"attribute": p, "change": "changed", "before": x.value, "after": y.value, "unit": [x.unit, y.unit]})),
                _ => {}
            }
        }
        for (p, y) in &bm {
            if !am.contains_key(p) {
                attrs.push(json!({"attribute": p, "change": "added", "after": y.value}));
            }
        }
        if !attrs.is_empty() {
            ch.insert("attributes".into(), json!(attrs));
        }
        let ifs = |e: &Elem| {
            e.interfaces
                .iter()
                .map(|i| format!("{} ({})", i.name, i.class.clone().unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        if ifs(ea) != ifs(eb) {
            ch.insert("interfaces".into(), json!([ifs(ea), ifs(eb)]));
        }
        if !ch.is_empty() {
            marks_a.insert(k.clone(), Mark::Changed);
            marks_b.insert(k.clone(), Mark::Changed);
            changed.push(json!({"id": eb.id, "path": eb.path, "changes": ch}));
        }
    }
    let link_set = |c: &Caex| {
        let ids = c.id_index();
        c.links()
            .into_iter()
            .map(|(_, l)| {
                let (pa, ia) = c.resolve_side(&l.a, &ids);
                let (pb, ib) = c.resolve_side(&l.b, &ids);
                format!(
                    "{}: {}:{ia} ↔ {}:{ib}",
                    l.name,
                    pa.unwrap_or_else(|| l.a.clone()),
                    pb.unwrap_or_else(|| l.b.clone())
                )
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let (la, lb) = (link_set(a), link_set(b));
    let cap = ctx.max_rows;
    let truncated = added.len() > cap || removed.len() > cap || changed.len() > cap;
    let summary = json!({
        "identical": added.is_empty() && removed.is_empty() && changed.is_empty() && la == lb,
        "counts": {"added": added.len(), "removed": removed.len(), "changed": changed.len(), "links_added": lb.difference(&la).count(), "links_removed": la.difference(&lb).count()},
        "added": added.into_iter().take(cap).collect::<Vec<_>>(),
        "removed": removed.into_iter().take(cap).collect::<Vec<_>>(),
        "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
        "links_added": lb.difference(&la).take(cap).collect::<Vec<_>>(),
        "links_removed": la.difference(&lb).take(cap).collect::<Vec<_>>(),
        "matched_by": "element ID (path when an element has no ID)",
    });
    let mut outputs = Vec::new();
    if args.get("images").and_then(Value::as_bool).unwrap_or(true)
        && !(a.hierarchies.is_empty() && b.hierarchies.is_empty())
    {
        let width = args
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(1600)
            .clamp(200, 8000) as u32;
        let max_nodes = args.get("max_nodes").and_then(Value::as_u64).unwrap_or(300) as usize;
        let (sa, _) = tree_svg("before", a, None, max_nodes, &marks_a);
        let (sb, _) = tree_svg("after", b, None, max_nodes, &marks_b);
        outputs.extend(write_svg_png(
            ctx,
            "aml-diff-before",
            &sa,
            width,
            Some("before"),
        )?);
        outputs.extend(write_svg_png(
            ctx,
            "aml-diff-after",
            &sb,
            width,
            Some("after"),
        )?);
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

// ---------------- edit ----------------

/// End of the start tag of element `n` (index just past `>`), and whether it is self-closing.
fn start_tag_end(src: &str, n: Node) -> (usize, bool) {
    let r = n.range();
    let bytes = src.as_bytes();
    let mut q: Option<u8> = None;
    let mut i = r.start;
    while i < r.end {
        let c = bytes[i];
        match q {
            Some(x) if c == x => q = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => q = Some(c),
            None if c == b'>' => return (i + 1, i > 0 && bytes[i - 1] == b'/'),
            None => {}
        }
        i += 1;
    }
    (r.end, true)
}

fn prefix(src: &str, n: Node) -> String {
    let s = &src[n.range().start + 1..];
    let name: String = s
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '>' && *c != '/')
        .collect();
    name.split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default()
}

fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Splices that set attribute `attr_path` (nested with `/`) of element `el` to `value` (and `unit`).
fn set_attribute(
    src: &str,
    el: Node,
    attr_path: &str,
    value: &str,
    unit: Option<&str>,
    data_type: Option<&str>,
) -> Result<(Vec<Splice>, bool), FmtError> {
    let mut cur = el;
    let parts: Vec<&str> = attr_path.split('/').collect();
    for (k, part) in parts.iter().enumerate() {
        match cur.children().find(|c| {
            c.is_element()
                && c.tag_name().name() == "Attribute"
                && c.attribute("Name") == Some(part)
        }) {
            Some(a) => cur = a,
            None => {
                // Create the missing attribute (and any missing nesting levels) in one splice.
                let p = prefix(src, cur);
                let mut inner = format!("<{p}Value>{}</{p}Value>", xml_text(value));
                let open = |name: &str, leaf: bool| {
                    let mut t = format!("<{p}Attribute Name=\"{}\"", xml_attr_escape(name));
                    if leaf {
                        t.push_str(&format!(
                            " AttributeDataType=\"{}\"",
                            xml_attr_escape(data_type.unwrap_or("xs:string"))
                        ));
                        if let Some(u) = unit {
                            t.push_str(&format!(" Unit=\"{}\"", xml_attr_escape(u)));
                        }
                    }
                    t.push('>');
                    t
                };
                for (j, name) in parts[k..].iter().enumerate().rev() {
                    let leaf = k + j == parts.len() - 1;
                    inner = format!("{}{inner}</{p}Attribute>", open(name, leaf));
                }
                // Position: after the last <Attribute>, else before the first later-ordered child, else before the close tag.
                let later = [
                    "ExternalInterface",
                    "InternalElement",
                    "SupportedRoleClass",
                    "RoleRequirements",
                    "InternalLink",
                    "MappingObject",
                    "Value",
                    "Constraint",
                    "RefSemantic",
                ];
                let indent = {
                    let ls = src[..cur.range().start]
                        .rfind('\n')
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    format!(
                        "{}\t",
                        src[ls..cur.range().start]
                            .chars()
                            .take_while(|c| c.is_whitespace())
                            .collect::<String>()
                    )
                };
                let (st_end, self_closing) = start_tag_end(src, cur);
                if self_closing {
                    let tag = format!("{p}{}", cur.tag_name().name());
                    let start_tag = &src[cur.range().start..st_end - 2];
                    let text = format!(
                        "{}>\n{indent}{inner}\n{}</{tag}>",
                        start_tag.trim_end(),
                        &indent[..indent.len() - 1]
                    );
                    return Ok((
                        vec![Splice {
                            start: cur.range().start,
                            end: cur.range().end,
                            text,
                        }],
                        true,
                    ));
                }
                let pos = if let Some(la) = cur
                    .children()
                    .rfind(|c| c.is_element() && c.tag_name().name() == "Attribute")
                {
                    la.range().end
                } else if let Some(f) = cur
                    .children()
                    .find(|c| c.is_element() && later.contains(&c.tag_name().name()))
                {
                    // Insert before it, keeping its indentation.
                    let fs = f.range().start;
                    return Ok((
                        vec![Splice {
                            start: fs,
                            end: fs,
                            text: format!("{inner}\n{indent}"),
                        }],
                        true,
                    ));
                } else {
                    let close = cur.range().end - format!("</{p}{}>", cur.tag_name().name()).len();
                    return Ok((
                        vec![Splice {
                            start: close,
                            end: close,
                            text: format!("\t{inner}\n{}", &indent[..indent.len() - 1]),
                        }],
                        true,
                    ));
                };
                return Ok((
                    vec![Splice {
                        start: pos,
                        end: pos,
                        text: format!("\n{indent}{inner}"),
                    }],
                    true,
                ));
            }
        }
    }
    let a = cur;
    let p = prefix(src, a);
    let mut edits = Vec::new();
    // Unit / data type XML attributes.
    for (xml_name, v) in [("Unit", unit), ("AttributeDataType", data_type)] {
        if let Some(v) = v {
            match a.attribute_node(xml_name) {
                Some(at) => {
                    let r = at.range_value();
                    edits.push(Splice {
                        start: r.start,
                        end: r.end,
                        text: xml_attr_escape(v),
                    });
                }
                None => {
                    let pos = a.range().start + 1 + format!("{p}Attribute").len();
                    edits.push(Splice {
                        start: pos,
                        end: pos,
                        text: format!(" {xml_name}=\"{}\"", xml_attr_escape(v)),
                    });
                }
            }
        }
    }
    let (st_end, self_closing) = start_tag_end(src, a);
    if let Some(v) = a
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "Value")
    {
        edits.push(Splice {
            start: v.range().start,
            end: v.range().end,
            text: format!("<{p}Value>{}</{p}Value>", xml_text(value)),
        });
    } else if self_closing {
        // `<Attribute … />` → `<Attribute …><Value>v</Value></Attribute>`; tag-attribute edits above land inside the
        // start tag, which this splice replaces, so fold them in by rebuilding the start tag text.
        let mut start_tag = src[a.range().start..st_end - 2].trim_end().to_string();
        let base = a.range().start;
        let mut inner_edits: Vec<Splice> = std::mem::take(&mut edits);
        inner_edits.sort_by_key(|e| std::cmp::Reverse(e.start));
        for e in inner_edits {
            if e.end - base <= start_tag.len() {
                start_tag.replace_range(e.start - base..e.end - base, &e.text);
            }
        }
        edits.push(Splice {
            start: a.range().start,
            end: a.range().end,
            text: format!(
                "{start_tag}><{p}Value>{}</{p}Value></{p}Attribute>",
                xml_text(value)
            ),
        });
    } else {
        // Value goes after Description/DefaultValue, before nested Attributes / RefSemantic / Constraint.
        let anchor = a.children().find(|c| {
            c.is_element()
                && matches!(
                    c.tag_name().name(),
                    "Attribute" | "RefSemantic" | "Constraint"
                )
        });
        let pos = anchor.map(|c| c.range().start).unwrap_or(st_end);
        edits.push(Splice {
            start: pos,
            end: pos,
            text: format!("<{p}Value>{}</{p}Value>", xml_text(value)),
        });
    }
    Ok((edits, false))
}

fn edit(path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let edits: Vec<Value> = match args.get("edits").and_then(Value::as_array) {
        Some(a) => a.clone(),
        None => vec![args.clone()],
    };
    let (mut src, _) = read_caex(path)?;
    let mut applied = Vec::new();
    for e in &edits {
        let action = arg_str(e, "action").unwrap_or("set_attribute");
        if action != "set_attribute" {
            return Err(FmtError::Args(format!(
                "unknown edit action {action:?}; use set_attribute"
            )));
        }
        let sel = arg_str(e, "element").ok_or_else(|| {
            FmtError::Args("set_attribute needs `element` (ID, path or unique name)".into())
        })?;
        let attr = arg_str(e, "attribute").ok_or_else(|| {
            FmtError::Args("set_attribute needs `attribute` (name; nested with `/`)".into())
        })?;
        let value = match e.get("value") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => {
                return Err(FmtError::Args("set_attribute needs `value`".into()));
            }
            Some(v) => v.to_string(),
        };
        let caex = parse(&src)?;
        let target = find_elem(&caex, sel)?;
        let (tid, tline, tpath) = (target.id.clone(), target.line, target.path.clone());
        let doc = parse_doc(&src)?;
        let node = doc
            .descendants()
            .find(|n| {
                n.is_element()
                    && match &tid {
                        Some(id) => n.attribute("ID").is_some_and(|x| norm_id(x) == norm_id(id)),
                        None => {
                            doc.text_pos_at(n.range().start).row as usize == tline
                                && n.attribute("Name").is_some()
                        }
                    }
            })
            .ok_or_else(|| FmtError::Other(format!("element {tpath} not found in the XML")))?;
        let before = {
            let mut f = Vec::new();
            flat_attrs("", &target.attributes, &mut f);
            f.into_iter()
                .find(|(p, _)| p == attr)
                .and_then(|(_, a)| a.value)
        };
        let (splices, created) = set_attribute(
            &src,
            node,
            attr,
            &value,
            arg_str(e, "unit"),
            arg_str(e, "data_type"),
        )?;
        src = apply(&src, splices);
        applied.push(json!({"element": tpath, "attribute": attr, "before": before, "after": value, "created": created}));
    }
    let check = parse(&src)?;
    let target = formats::edit_target(path, args);
    std::fs::write(&target, &src)?;
    Ok(OpResult {
        summary: json!({"applied": applied, "written": target, "elements_after": check.nodes().len()}),
        outputs: vec![Output::file(&target)],
        truncated: false,
    })
}

// ---------------- format ----------------

pub struct AmlFormat;

static AML: FormatInfo = FormatInfo {
    id: "aml",
    name: "AutomationML (CAEX 2.15 / 3.0)",
    family: "industrial",
    extensions: &["aml", "caex"],
    used_for: "Plant engineering exchange (IEC 62714): instance hierarchy of equipment with attributes, interfaces, roles and links; class libraries; COLLADA/PLCopen references. Tree view, attribute queries, diffs by element ID, set attributes",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["json", "csv"],
};

impl Format for AmlFormat {
    fn info(&self) -> &'static FormatInfo {
        &AML
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if is_caex(head) { 95 } else { 0 }
    }
    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "element": {"type": "string", "description": "ID, full path (`Hierarchy/Line1/Robot`) or unique name of one InternalElement for a detailed view (all attributes flattened, interfaces, links, children). Omit for the file overview."},
                "max_depth": {"type": "integer", "default": 6, "description": "Overview: depth of the returned hierarchy tree."}
            }}),
            Op::Query => json!({"type": "object", "properties": {
                "what": {"type": "string", "enum": ["elements", "attributes", "links", "interfaces", "classes"], "default": "elements", "description": "elements: InternalElements; attributes: flattened attribute values; links: InternalLinks with both partner elements resolved; interfaces: ExternalInterfaces (refURI for COLLADA/PLCopen connectors); classes: library classes."},
                "name": {"type": "string", "description": "Name filter (substring or glob with * ?, case-insensitive) on the element / link / interface / class."},
                "path": {"type": "string", "description": "Only elements at or under this hierarchy path."},
                "class": {"type": "string", "description": "elements: SystemUnitClass path filter; interfaces: InterfaceClass path filter."},
                "role": {"type": "string", "description": "elements: RoleClass path filter (RoleRequirements / SupportedRoleClass)."},
                "attribute": {"type": "string", "description": "elements / attributes: attribute path filter (nested names joined by `/`)."},
                "value": {"type": "string", "description": "elements / attributes: attribute value filter."}
            }}),
            Op::Render => json!({"type": "object", "properties": {
                "root": {"type": "string", "description": "Draw only the sub-tree under this element (ID, path or unique name)."},
                "max_nodes": {"type": "integer", "default": 300, "description": "Cap on drawn rows."},
                "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
            }}),
            Op::Convert => {
                json!({"type": "object", "properties": {}, "description": "to: json (full hierarchy, libraries, links, external data connectors) | csv (one row per element attribute)"})
            }
            Op::Diff => json!({"type": "object", "properties": {
                "images": {"type": "boolean", "default": true, "description": "Write before/after hierarchy trees with added (green), removed (red) and changed (amber) elements."},
                "max_nodes": {"type": "integer", "default": 300}, "width": {"type": "integer", "default": 1600}
            }}),
            Op::Edit => {
                let one = json!({"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["set_attribute"], "default": "set_attribute"},
                    "element": {"type": "string", "description": "Target InternalElement: ID, full path or unique name."},
                    "attribute": {"type": "string", "description": "Attribute name; nested attributes joined with `/`. Created (as xs:string unless data_type is given) when missing."},
                    "value": {"description": "New value (string or number)."},
                    "unit": {"type": "string", "description": "Optional Unit to set."},
                    "data_type": {"type": "string", "description": "Optional AttributeDataType, e.g. xs:double."}
                }, "required": ["element", "attribute", "value"]});
                let mut s = one.clone();
                s.as_object_mut().expect("object").remove("required");
                s["properties"]["edits"] = json!({"type": "array", "items": one, "description": "Several edits applied in order."});
                s["properties"]["out"] = json!({"type": "string", "description": "Output path; default <stem>.edited.aml next to the input."});
                s["properties"]["in_place"] = json!({"type": "boolean", "default": false});
                s
            }
        }
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, &read_caex(path)?.1, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, &read_caex(path)?.1, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, &read_caex(path)?.1, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, &read_caex(path)?.1, path, to)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, &read_caex(a)?.1, &read_caex(b)?.1, args)
    }
    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(path, args)
    }
}
