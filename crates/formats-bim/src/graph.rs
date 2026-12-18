//! ifcJSON and ifcXML (IFC4, ISO 10303-28) read into one entity graph, then
//! into the same `DataModel` the STEP path gets from ifc-lite, so every op
//! runs on them unchanged. Neither carries tessellation the crate can mesh
//! without a full geometry kernel, so these models have no geometry.

use formats::FmtError;
use ifc_lite_processing::data_model::{
    DataModel, EntityMetadata, Property, PropertySet, Quantity, QuantitySet, Relationship,
    SpatialHierarchyData, SpatialNode,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone)]
pub enum Val {
    Str(String),
    Num(f64),
    Bool(bool),
    Ref(usize),
    List(Vec<Val>),
    /// A defined-type value: `IfcLabel("x")`.
    Typed(String, Box<Val>),
    Null,
}

impl Val {
    fn text(&self) -> Option<String> {
        match self {
            Val::Str(s) => Some(s.clone()),
            Val::Num(n) => Some(fmt_num(*n)),
            Val::Bool(b) => Some(b.to_string()),
            Val::Typed(_, v) => v.text(),
            Val::List(l) => Some(
                l.iter()
                    .filter_map(Val::text)
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            _ => None,
        }
    }
    fn num(&self) -> Option<f64> {
        match self {
            Val::Num(n) => Some(*n),
            Val::Str(s) => s.trim().parse().ok(),
            Val::Typed(_, v) => v.num(),
            _ => None,
        }
    }
    fn refs(&self) -> Vec<usize> {
        match self {
            Val::Ref(r) => vec![*r],
            Val::List(l) => l.iter().flat_map(Val::refs).collect(),
            _ => Vec::new(),
        }
    }
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

#[derive(Debug, Default)]
pub struct Node {
    /// PascalCase IFC type.
    pub ty: String,
    /// Attribute name lowercased -> value.
    pub attrs: HashMap<String, Val>,
}

impl Node {
    fn get(&self, k: &str) -> Option<&Val> {
        self.attrs.get(k)
    }
    fn text(&self, k: &str) -> Option<String> {
        self.get(k).and_then(Val::text).filter(|s| !s.is_empty())
    }
}

#[derive(Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    by_key: HashMap<String, usize>,
    pub schema: String,
    pub originating_system: Option<String>,
    pub time_stamp: Option<String>,
}

const REL_PREFIX: &str = "ifcrel";

impl Graph {
    fn node_for(&mut self, key: Option<&str>) -> usize {
        if let Some(k) = key
            && let Some(i) = self.by_key.get(k)
        {
            return *i;
        }
        self.nodes.push(Node::default());
        let i = self.nodes.len() - 1;
        if let Some(k) = key {
            self.by_key.insert(k.to_string(), i);
        }
        i
    }

    /// Relationships written inline under an inverse attribute (`isDefinedBy`,
    /// `containsElements`) often omit the side that is the enclosing entity.
    fn fill_inline_rel(&mut self, rel: usize, parent: usize) {
        if !self.nodes[rel]
            .ty
            .to_ascii_lowercase()
            .starts_with(REL_PREFIX)
        {
            return;
        }
        let attrs = &mut self.nodes[rel].attrs;
        let relating = attrs.keys().find(|k| k.starts_with("relating")).cloned();
        let related = attrs.keys().find(|k| k.starts_with("related")).cloned();
        match (relating, related) {
            (None, _) => {
                let key = relating_key(&self.nodes[rel].ty);
                self.nodes[rel].attrs.insert(key, Val::Ref(parent));
            }
            (Some(_), Some(k)) => {
                let cur = self.nodes[rel].attrs.get(&k).cloned().unwrap_or(Val::Null);
                if !cur.refs().contains(&parent) {
                    let mut l = match cur {
                        Val::List(l) => l,
                        Val::Null => Vec::new(),
                        other => vec![other],
                    };
                    l.push(Val::Ref(parent));
                    self.nodes[rel].attrs.insert(k, Val::List(l));
                }
            }
            (Some(_), None) => {
                let key = related_key(&self.nodes[rel].ty);
                self.nodes[rel]
                    .attrs
                    .insert(key, Val::List(vec![Val::Ref(parent)]));
            }
        }
    }
}

fn relating_key(ty: &str) -> String {
    match ty.to_ascii_lowercase().as_str() {
        "ifcrelcontainedinspatialstructure" => "relatingstructure",
        "ifcreldefinesbyproperties" => "relatingpropertydefinition",
        "ifcreldefinesbytype" => "relatingtype",
        _ => "relatingobject",
    }
    .into()
}

fn related_key(ty: &str) -> String {
    match ty.to_ascii_lowercase().as_str() {
        "ifcrelcontainedinspatialstructure" => "relatedelements",
        _ => "relatedobjects",
    }
    .into()
}

// ------------------------------------------------------------- ifcJSON

pub fn from_ifcjson(doc: &Value) -> Result<Graph, FmtError> {
    let data = doc
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| FmtError::Parse("ifcJSON: no data array".into()))?;
    let mut g = Graph {
        schema: doc
            .get("schemaIdentifier")
            .and_then(Value::as_str)
            .unwrap_or("IFC4")
            .to_ascii_uppercase(),
        originating_system: doc
            .get("originatingSystem")
            .and_then(Value::as_str)
            .map(str::to_string),
        time_stamp: doc
            .get("timeStamp")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Default::default()
    };
    for obj in data {
        if obj.get("type").is_some() {
            json_entity(&mut g, obj, None);
        }
    }
    Ok(g)
}

fn json_entity(g: &mut Graph, obj: &Value, parent: Option<usize>) -> usize {
    let key = obj
        .get("globalId")
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str);
    let i = g.node_for(key);
    g.nodes[i].ty = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(m) = obj.as_object() {
        for (k, v) in m {
            if k == "type" {
                continue;
            }
            let val = json_val(g, v, i);
            g.nodes[i].attrs.insert(k.to_ascii_lowercase(), val);
        }
    }
    if let Some(p) = parent {
        g.fill_inline_rel(i, p);
    }
    i
}

fn json_val(g: &mut Graph, v: &Value, owner: usize) -> Val {
    match v {
        Value::Null => Val::Null,
        Value::Bool(b) => Val::Bool(*b),
        Value::Number(n) => Val::Num(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => Val::Str(s.clone()),
        Value::Array(a) => Val::List(a.iter().map(|x| json_val(g, x, owner)).collect()),
        Value::Object(o) => {
            if let Some(r) = o.get("ref").and_then(Value::as_str) {
                let i = g.node_for(Some(r));
                if g.nodes[i].ty.is_empty() {
                    g.nodes[i].ty = o
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                return Val::Ref(i);
            }
            match (o.get("type").and_then(Value::as_str), o.get("value")) {
                (Some(t), Some(val)) if o.len() == 2 => {
                    Val::Typed(t.to_string(), Box::new(json_val(g, val, owner)))
                }
                (Some(_), _) => Val::Ref(json_entity(g, v, Some(owner))),
                _ => Val::Str(v.to_string()),
            }
        }
    }
}

// -------------------------------------------------------------- ifcXML

pub fn from_ifcxml(text: &str) -> Result<Graph, FmtError> {
    let text = text.trim_start_matches('\u{feff}');
    let doc =
        roxmltree::Document::parse(text).map_err(|e| FmtError::Parse(format!("ifcXML: {e}")))?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("ifcXML") {
        return Err(FmtError::Parse(format!(
            "ifcXML: root element is <{}>, expected <ifcXML>",
            root.tag_name().name()
        )));
    }
    let ns = root
        .tag_name()
        .namespace()
        .unwrap_or("")
        .to_ascii_uppercase();
    let schema = if ns.contains("IFC4X3") {
        "IFC4X3"
    } else if ns.contains("IFC2X3") {
        "IFC2X3"
    } else {
        "IFC4"
    };
    let mut g = Graph {
        schema: schema.into(),
        ..Default::default()
    };
    if let Some(h) = root
        .children()
        .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case("header"))
    {
        for c in h.children().filter(|c| c.is_element()) {
            let t = c
                .text()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string);
            match c.tag_name().name() {
                "originating_system" => g.originating_system = t,
                "time_stamp" => g.time_stamp = t,
                _ => {}
            }
        }
    }
    for c in root
        .children()
        .filter(|c| c.is_element() && is_entity_tag(*c))
    {
        xml_entity(&mut g, c, None);
    }
    Ok(g)
}

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

fn is_entity_tag(n: roxmltree::Node) -> bool {
    let t = n.tag_name().name();
    (t.starts_with("Ifc") && !t.ends_with("-wrapper"))
        || n.attribute((XSI, "type"))
            .is_some_and(|t| !t.ends_with("-wrapper"))
}

/// An element that is an entity (its tag or xsi:type names the class).
fn xml_entity(g: &mut Graph, n: roxmltree::Node, parent: Option<usize>) -> usize {
    if let Some(r) = n.attribute("href").or_else(|| n.attribute("ref")) {
        let i = g.node_for(Some(r));
        if g.nodes[i].ty.is_empty() {
            g.nodes[i].ty = n
                .attribute((XSI, "type"))
                .unwrap_or(n.tag_name().name())
                .to_string();
        }
        return i;
    }
    let i = g.node_for(n.attribute("id"));
    g.nodes[i].ty = n
        .attribute((XSI, "type"))
        .unwrap_or(n.tag_name().name())
        .to_string();
    for a in n.attributes() {
        if a.namespace().is_some() || a.name() == "id" {
            continue;
        }
        g.nodes[i].attrs.insert(
            a.name().to_ascii_lowercase(),
            Val::Str(a.value().to_string()),
        );
    }
    for c in n.children().filter(|c| c.is_element()) {
        let key = c.tag_name().name().to_ascii_lowercase();
        let val = xml_attr_value(g, c, i);
        g.nodes[i].attrs.insert(key, val);
    }
    if let Some(p) = parent {
        g.fill_inline_rel(i, p);
    }
    i
}

/// An attribute element: a single entity (xsi:type / href), a wrapper value or a list.
fn xml_attr_value(g: &mut Graph, c: roxmltree::Node, owner: usize) -> Val {
    if c.attribute((XSI, "type"))
        .is_some_and(|t| t.ends_with("-wrapper"))
    {
        let t = c
            .attribute((XSI, "type"))
            .unwrap()
            .trim_end_matches("-wrapper")
            .to_string();
        return Val::Typed(t, Box::new(Val::Str(c.text().unwrap_or("").to_string())));
    }
    if c.attribute((XSI, "type")).is_some()
        || c.attribute("href").is_some()
        || c.attribute("id").is_some()
    {
        return Val::Ref(xml_entity(g, c, Some(owner)));
    }
    let kids: Vec<roxmltree::Node> = c.children().filter(|k| k.is_element()).collect();
    if kids.is_empty() {
        return c
            .text()
            .map(|t| Val::Str(t.to_string()))
            .unwrap_or(Val::Null);
    }
    let items: Vec<Val> = kids
        .into_iter()
        .map(|k| {
            let t = k.tag_name().name();
            if let Some(ty) = t.strip_suffix("-wrapper") {
                Val::Typed(
                    ty.to_string(),
                    Box::new(Val::Str(k.text().unwrap_or("").to_string())),
                )
            } else {
                Val::Ref(xml_entity(g, k, Some(owner)))
            }
        })
        .collect();
    // A single wrapped value (NominalValue) is not a list.
    if items.len() == 1 && matches!(items[0], Val::Typed(..)) {
        return items.into_iter().next().unwrap();
    }
    Val::List(items)
}

// ------------------------------------------------------------ DataModel

pub fn to_data_model(g: &Graph, lookup_schema: &str) -> DataModel {
    let id = |i: usize| (i + 1) as u32;
    let upper = |t: &str| t.to_ascii_uppercase();
    let mut entities = Vec::new();
    for (i, n) in g.nodes.iter().enumerate() {
        if n.ty.is_empty() {
            continue;
        }
        entities.push(EntityMetadata {
            entity_id: id(i),
            type_name: upper(&n.ty),
            global_id: n.text("globalid"),
            name: n.text("name"),
            description: n.text("description"),
            object_type: n.text("objecttype"),
            tag: n.text("tag"),
            predefined_type: n.text("predefinedtype"),
            has_geometry: n.get("representation").is_some(),
        });
    }
    let mut property_sets = Vec::new();
    let mut quantity_sets = Vec::new();
    for (i, n) in g.nodes.iter().enumerate() {
        match n.ty.to_ascii_lowercase().as_str() {
            "ifcpropertyset" => property_sets.push(PropertySet {
                pset_id: id(i),
                pset_name: n.text("name").unwrap_or_default(),
                properties: n
                    .get("hasproperties")
                    .map(Val::refs)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|r| property(&g.nodes[r]))
                    .collect(),
            }),
            "ifcelementquantity" => quantity_sets.push(QuantitySet {
                qset_id: id(i),
                qset_name: n.text("name").unwrap_or_default(),
                method_of_measurement: n.text("methodofmeasurement"),
                quantities: n
                    .get("quantities")
                    .map(Val::refs)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|r| quantity(&g.nodes[r]))
                    .collect(),
            }),
            _ => {}
        }
    }
    let mut relationships = Vec::new();
    let mut seen = HashSet::new();
    for (i, n) in g.nodes.iter().enumerate() {
        let lt = n.ty.to_ascii_lowercase();
        if !lt.starts_with(REL_PREFIX) {
            continue;
        }
        let Some(relating) = n
            .attrs
            .iter()
            .find(|(k, _)| k.starts_with("relating"))
            .and_then(|(_, v)| v.refs().first().copied())
        else {
            continue;
        };
        let related: Vec<usize> = n
            .attrs
            .iter()
            .filter(|(k, _)| k.starts_with("related"))
            .flat_map(|(_, v)| v.refs())
            .collect();
        for r in related {
            if seen.insert((i, r)) {
                relationships.push(Relationship {
                    rel_type: upper(&n.ty),
                    rel_id: id(i),
                    relating_id: id(relating),
                    related_id: id(r),
                });
            }
        }
    }
    let spatial_hierarchy = spatial(g, &relationships, lookup_schema);
    DataModel {
        entities,
        property_sets,
        quantity_sets,
        relationships,
        classifications: Vec::new(),
        materials: Vec::new(),
        documents: Vec::new(),
        spatial_hierarchy,
        refused: None,
    }
}

fn property(n: &Node) -> Option<Property> {
    let name = n.text("name")?;
    let (value, data_type, values) = match n.ty.to_ascii_lowercase().as_str() {
        "ifcpropertysinglevalue" => match n.get("nominalvalue") {
            Some(Val::Typed(t, v)) => (
                v.text().unwrap_or_default(),
                Some(t.to_ascii_uppercase()),
                None,
            ),
            Some(v) => (v.text().unwrap_or_default(), None, None),
            None => (String::new(), None, None),
        },
        "ifcpropertyenumeratedvalue" => {
            let vals: Vec<String> = match n.get("enumerationvalues") {
                Some(Val::List(l)) => l.iter().filter_map(Val::text).collect(),
                Some(v) => v.text().into_iter().collect(),
                None => Vec::new(),
            };
            (vals.join("; "), None, Some(vals))
        }
        _ => return None,
    };
    let property_type = match data_type.as_deref() {
        Some("IFCBOOLEAN") | Some("IFCLOGICAL") => "boolean",
        Some(t) if t.contains("MEASURE") || t == "IFCREAL" || t == "IFCINTEGER" => "number",
        _ => "string",
    };
    Some(Property {
        property_name: name,
        property_value: value,
        property_type: property_type.into(),
        data_type,
        data_type_mixed: false,
        values,
    })
}

fn quantity(n: &Node) -> Option<Quantity> {
    let name = n.text("name")?;
    let lt = n.ty.to_ascii_lowercase();
    let kind = lt.strip_prefix("ifcquantity")?;
    let value = n.get(&format!("{kind}value"))?.num()?;
    Some(Quantity {
        quantity_name: name,
        quantity_value: value,
        quantity_type: kind.into(),
    })
}

fn spatial(g: &Graph, rels: &[Relationship], schema: &str) -> SpatialHierarchyData {
    let is_spatial = |t: &str| {
        let u = t.to_ascii_uppercase();
        u == "IFCPROJECT"
            || ifc_lite_core::is_subtype_of_for_schema(schema, &u, "IFCSPATIALSTRUCTUREELEMENT")
            || ifc_lite_core::is_subtype_of_for_schema(schema, &u, "IFCSPATIALELEMENT")
    };
    let ty_of = |id: u32| g.nodes[(id - 1) as usize].ty.as_str();
    let mut parent: BTreeMap<u32, u32> = BTreeMap::new();
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut contained: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for r in rels {
        match r.rel_type.as_str() {
            "IFCRELAGGREGATES"
                if is_spatial(ty_of(r.relating_id)) && is_spatial(ty_of(r.related_id)) =>
            {
                parent.insert(r.related_id, r.relating_id);
                children
                    .entry(r.relating_id)
                    .or_default()
                    .push(r.related_id);
            }
            "IFCRELCONTAINEDINSPATIALSTRUCTURE" => contained
                .entry(r.relating_id)
                .or_default()
                .push(r.related_id),
            _ => {}
        }
    }
    let project_id = g
        .nodes
        .iter()
        .position(|n| n.ty.eq_ignore_ascii_case("IfcProject"))
        .map(|i| (i + 1) as u32)
        .unwrap_or(0);
    let mut nodes = Vec::new();
    let mut element_to_storey = Vec::new();
    let mut element_to_building = Vec::new();
    let mut element_to_site = Vec::new();
    let mut element_to_space = Vec::new();
    let mut stack: Vec<(u32, u32, u16, String)> = vec![(project_id, 0, 0, String::new())];
    let mut visited = HashSet::new();
    while let Some((id, par, level, path)) = stack.pop() {
        if id == 0 || !visited.insert(id) {
            continue;
        }
        let n = &g.nodes[(id - 1) as usize];
        let name = n.text("name");
        let path = if path.is_empty() {
            name.clone().unwrap_or_default()
        } else {
            format!("{path}/{}", name.clone().unwrap_or_default())
        };
        let kids = children.get(&id).cloned().unwrap_or_default();
        let els = contained.get(&id).cloned().unwrap_or_default();
        let ty = n.ty.to_ascii_uppercase();
        for e in &els {
            match ty.as_str() {
                "IFCBUILDINGSTOREY" => element_to_storey.push((*e, id)),
                "IFCBUILDING" => element_to_building.push((*e, id)),
                "IFCSITE" => element_to_site.push((*e, id)),
                "IFCSPACE" => element_to_space.push((*e, id)),
                _ => {}
            }
        }
        for k in kids.iter().rev() {
            stack.push((*k, id, level + 1, path.clone()));
        }
        nodes.push(SpatialNode {
            entity_id: id,
            parent_id: par,
            level,
            path,
            type_name: ty,
            name,
            elevation: n.get("elevation").and_then(Val::num),
            children_ids: kids,
            element_ids: els,
        });
    }
    SpatialHierarchyData {
        nodes,
        project_id,
        element_to_storey,
        element_to_building,
        element_to_site,
        element_to_space,
    }
}
