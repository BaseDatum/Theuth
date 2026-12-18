//! Loading an IFC file into one in-memory element table: header, spatial
//! tree, elements with their storey, property sets and quantities.

use formats::FmtError;
use ifc_lite_processing::data_model::{
    DataModel, PropertySet, QuantitySet, SpatialNode, extract_data_model,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// `HEADER` section of a STEP Part 21 file.
#[derive(Debug, Default, Clone)]
pub struct Header {
    pub file_name: Option<String>,
    pub time_stamp: Option<String>,
    pub author: Vec<String>,
    pub organization: Vec<String>,
    pub preprocessor: Option<String>,
    pub originating_system: Option<String>,
    pub authorization: Option<String>,
    pub description: Vec<String>,
    pub schema: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Element {
    pub id: u32,
    pub global_id: String,
    /// PascalCase class name (`IfcWall`).
    pub class: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub object_type: Option<String>,
    pub tag: Option<String>,
    pub predefined_type: Option<String>,
    pub storey: Option<String>,
    pub storey_id: Option<u32>,
    /// Express ids of the property and quantity sets that apply (type sets first,
    /// occurrence sets after, so occurrence values win when flattened).
    pub set_ids: Vec<u32>,
}

/// The encoding a model was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Step,
    Ifcx,
    IfcJson,
    IfcXml,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Step => "step",
            Source::Ifcx => "ifcx",
            Source::IfcJson => "ifcjson",
            Source::IfcXml => "ifcxml",
        }
    }
}

pub struct Model {
    /// STEP bytes (empty for the JSON/XML encodings).
    pub bytes: Vec<u8>,
    pub source: Source,
    pub file_size: u64,
    pub header: Header,
    /// The schema identifier the file declares (`IFC2X3`, `IFC4`, `IFC4X3_ADD2`, `IFCX`).
    pub schema: String,
    pub dm: DataModel,
    pub elements: Vec<Element>,
    pub by_gid: HashMap<String, usize>,
    pub psets: HashMap<u32, usize>,
    pub qsets: HashMap<u32, usize>,
    pub nodes: HashMap<u32, usize>,
    /// Meshes an encoding carries itself (IFCX); STEP is tessellated on demand.
    pub meshes: Option<Vec<crate::geom::WorldMesh>>,
}

/// A schema token ifc-lite's schema registry knows, for subtype lookups.
pub fn lookup_schema(schema: &str) -> &str {
    if ifc_lite_core::SchemaVersion::from_file_schema(schema).is_some() {
        schema
    } else if schema.starts_with("IFCX") || schema.starts_with("IFC5") {
        "IFC4X3_ADD2"
    } else {
        "IFC4"
    }
}

pub fn read_bytes(path: &Path) -> Result<Vec<u8>, FmtError> {
    let raw = std::fs::read(path)?;
    match ifc_lite_processing::unwrap_ifczip(&raw, ifc_lite_processing::IFCZIP_MAX_MODEL_BYTES) {
        Ok(Cow::Borrowed(_)) => Ok(raw),
        Ok(Cow::Owned(v)) => Ok(v),
        Err(e) => Err(FmtError::Parse(format!("ifczip: {e}"))),
    }
}

/// `IFCWALLSTANDARDCASE` -> `IfcWallStandardCase`.
pub fn pascal(upper: &str) -> String {
    ifc_lite_core::IfcType::from_str(upper).name().to_string()
}

impl Model {
    pub fn load(path: &Path) -> Result<Self, FmtError> {
        let file_size = std::fs::metadata(path)?.len();
        let bytes = read_bytes(path)?;
        let start = bytes
            .iter()
            .position(|b| !b.is_ascii_whitespace() && !matches!(b, 0xEF | 0xBB | 0xBF))
            .unwrap_or(0);
        match bytes.get(start) {
            Some(b'{') => return Self::load_json(bytes, file_size),
            Some(b'<') => return Self::load_xml(bytes, file_size),
            _ => {}
        }
        if !bytes.starts_with(b"ISO-10303-21")
            && !bytes[..bytes.len().min(4096)]
                .windows(12)
                .any(|w| w == b"ISO-10303-21")
        {
            return Err(FmtError::Parse(
                "not a STEP Part 21 file (missing ISO-10303-21 magic)".into(),
            ));
        }
        let header = parse_header(&bytes);
        let schema = header
            .schema
            .first()
            .cloned()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let dm = extract_data_model(&bytes);
        if let Some(r) = &dm.refused {
            return Err(FmtError::TooLarge(r.clone()));
        }
        Ok(Self::index(
            bytes,
            Source::Step,
            file_size,
            header,
            schema,
            dm,
            None,
        ))
    }

    fn load_json(bytes: Vec<u8>, file_size: u64) -> Result<Self, FmtError> {
        let doc: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| FmtError::Parse(format!("JSON: {e}")))?;
        if doc
            .get("header")
            .and_then(|h| h.get("ifcxVersion"))
            .is_some()
        {
            let x = crate::ifcx::read(&doc)?;
            let header = Header {
                file_name: x.id,
                time_stamp: x.time_stamp,
                author: x.author.into_iter().collect(),
                schema: vec!["IFCX".into()],
                ..Default::default()
            };
            return Ok(Self::index(
                Vec::new(),
                Source::Ifcx,
                file_size,
                header,
                "IFCX".into(),
                x.model,
                Some(x.meshes),
            ));
        }
        if doc
            .get("type")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("ifcJSON"))
            || doc.get("schemaIdentifier").is_some()
        {
            let g = crate::graph::from_ifcjson(&doc)?;
            return Ok(Self::from_graph(g, Source::IfcJson, file_size));
        }
        Err(FmtError::Parse(
            "JSON is neither IFCX (header.ifcxVersion) nor ifcJSON (type: ifcJSON)".into(),
        ))
    }

    fn load_xml(bytes: Vec<u8>, file_size: u64) -> Result<Self, FmtError> {
        let text = String::from_utf8(bytes)
            .map_err(|e| FmtError::Parse(format!("ifcXML is not UTF-8: {e}")))?;
        let g = crate::graph::from_ifcxml(&text)?;
        Ok(Self::from_graph(g, Source::IfcXml, file_size))
    }

    fn from_graph(g: crate::graph::Graph, source: Source, file_size: u64) -> Self {
        let schema = g.schema.clone();
        let dm = crate::graph::to_data_model(&g, lookup_schema(&schema));
        let header = Header {
            originating_system: g.originating_system.clone(),
            time_stamp: g.time_stamp.clone(),
            schema: vec![schema.clone()],
            ..Default::default()
        };
        Self::index(Vec::new(), source, file_size, header, schema, dm, None)
    }

    fn index(
        bytes: Vec<u8>,
        source: Source,
        file_size: u64,
        header: Header,
        schema: String,
        dm: DataModel,
        meshes: Option<Vec<crate::geom::WorldMesh>>,
    ) -> Self {
        let psets = dm
            .property_sets
            .iter()
            .enumerate()
            .map(|(i, p)| (p.pset_id, i))
            .collect();
        let qsets = dm
            .quantity_sets
            .iter()
            .enumerate()
            .map(|(i, q)| (q.qset_id, i))
            .collect();
        let nodes: HashMap<u32, usize> = dm
            .spatial_hierarchy
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.entity_id, i))
            .collect();

        let mut direct: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut type_of: HashMap<u32, u32> = HashMap::new();
        let mut type_sets: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut part_of: HashMap<u32, u32> = HashMap::new();
        for r in &dm.relationships {
            match r.rel_type.as_str() {
                "IFCRELDEFINESBYPROPERTIES" => {
                    direct.entry(r.related_id).or_default().push(r.relating_id)
                }
                "IFCRELDEFINESBYTYPE" => {
                    type_of.insert(r.related_id, r.relating_id);
                }
                "TYPEHASPROPERTYSETS" => type_sets
                    .entry(r.related_id)
                    .or_default()
                    .push(r.relating_id),
                "IFCRELAGGREGATES" | "IFCRELNESTS" => {
                    part_of.insert(r.related_id, r.relating_id);
                }
                _ => {}
            }
        }
        let sh = &dm.spatial_hierarchy;
        let to_storey: HashMap<u32, u32> = sh.element_to_storey.iter().copied().collect();
        let to_space: HashMap<u32, u32> = sh.element_to_space.iter().copied().collect();
        let storey_of_node = |mut id: u32| -> Option<u32> {
            for _ in 0..64 {
                let n = &sh.nodes[*nodes.get(&id)?];
                if n.type_name == "IFCBUILDINGSTOREY" {
                    return Some(id);
                }
                if n.parent_id == 0 || n.parent_id == id {
                    return None;
                }
                id = n.parent_id;
            }
            None
        };
        let direct_storey = |id: u32| -> Option<u32> {
            to_storey
                .get(&id)
                .copied()
                .or_else(|| to_space.get(&id).and_then(|s| storey_of_node(*s)))
                .or_else(|| {
                    if nodes.contains_key(&id) {
                        storey_of_node(id).filter(|s| *s != id)
                    } else {
                        None
                    }
                })
        };

        let mut elements = Vec::new();
        for e in &dm.entities {
            let Some(gid) = &e.global_id else { continue };
            if !is_product(&schema, &e.type_name) || e.type_name == "IFCPROJECT" {
                continue;
            }
            // Parts (roof slabs, stair flights, ports) take their whole's storey.
            let mut storey_id = direct_storey(e.entity_id);
            let mut cur = e.entity_id;
            for _ in 0..16 {
                if storey_id.is_some() || nodes.contains_key(&cur) {
                    break;
                }
                let Some(p) = part_of.get(&cur) else { break };
                cur = *p;
                let is_storey = nodes
                    .get(&cur)
                    .is_some_and(|i| sh.nodes[*i].type_name == "IFCBUILDINGSTOREY");
                storey_id = if is_storey {
                    Some(cur)
                } else {
                    direct_storey(cur)
                };
            }
            let storey = storey_id
                .and_then(|s| nodes.get(&s))
                .and_then(|i| sh.nodes[*i].name.clone());
            let mut set_ids = Vec::new();
            if let Some(t) = type_of.get(&e.entity_id)
                && let Some(s) = type_sets.get(t)
            {
                set_ids.extend_from_slice(s);
            }
            if let Some(s) = direct.get(&e.entity_id) {
                set_ids.extend_from_slice(s);
            }
            elements.push(Element {
                id: e.entity_id,
                global_id: gid.clone(),
                class: pascal(&e.type_name),
                name: e.name.clone(),
                description: e.description.clone(),
                object_type: e.object_type.clone(),
                tag: e.tag.clone(),
                predefined_type: e.predefined_type.clone(),
                storey,
                storey_id,
                set_ids,
            });
        }
        let by_gid = elements
            .iter()
            .enumerate()
            .map(|(i, e)| (e.global_id.clone(), i))
            .collect();
        Self {
            bytes,
            source,
            file_size,
            header,
            schema,
            dm,
            elements,
            by_gid,
            psets,
            qsets,
            nodes,
            meshes,
        }
    }

    /// True when render/glb/geometry diff can run: STEP (tessellated) or meshes the file carries.
    pub fn has_geometry(&self) -> bool {
        self.source == Source::Step || self.meshes.is_some()
    }

    pub fn node(&self, id: u32) -> Option<&SpatialNode> {
        self.nodes
            .get(&id)
            .map(|i| &self.dm.spatial_hierarchy.nodes[*i])
    }

    pub fn element_psets(&self, e: &Element) -> impl Iterator<Item = &PropertySet> {
        e.set_ids
            .iter()
            .filter_map(|id| self.psets.get(id))
            .map(|i| &self.dm.property_sets[*i])
    }

    pub fn element_qsets(&self, e: &Element) -> impl Iterator<Item = &QuantitySet> {
        e.set_ids
            .iter()
            .filter_map(|id| self.qsets.get(id))
            .map(|i| &self.dm.quantity_sets[*i])
    }

    /// `Pset.Prop -> value`, type values overridden by occurrence values.
    pub fn flat_props(&self, e: &Element) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        for ps in self.element_psets(e) {
            for p in &ps.properties {
                let v = match &p.values {
                    Some(list) if p.property_value.is_empty() => list.join("; "),
                    _ => p.property_value.clone(),
                };
                m.insert(format!("{}.{}", ps.pset_name, p.property_name), v);
            }
        }
        m
    }

    /// `Qto.Quantity -> (value, kind)`.
    pub fn flat_quantities(&self, e: &Element) -> BTreeMap<String, (f64, String)> {
        let mut m = BTreeMap::new();
        for qs in self.element_qsets(e) {
            for q in &qs.quantities {
                m.insert(
                    format!("{}.{}", qs.qset_name, q.quantity_name),
                    (q.quantity_value, q.quantity_type.clone()),
                );
            }
        }
        m
    }

    /// True when `class` (PascalCase or upper) is `filter` or one of its subtypes.
    pub fn class_matches(&self, class: &str, filter: &str) -> bool {
        class.eq_ignore_ascii_case(filter)
            || ifc_lite_core::is_subtype_of_for_schema(
                lookup_schema(&self.schema),
                &class.to_ascii_uppercase(),
                &filter.to_ascii_uppercase(),
            )
    }
}

pub fn is_product(schema: &str, upper: &str) -> bool {
    if upper.starts_with("IFCREL") {
        return false;
    }
    ifc_lite_core::is_subtype_of_for_schema(lookup_schema(schema), upper, "IFCPRODUCT")
}

/// True for project/site/building/storey/facility-like spatial containers (not IfcSpace).
pub fn is_spatial_container(schema: &str, class: &str) -> bool {
    let up = class.to_ascii_uppercase();
    if up == "IFCSPACE" {
        return false;
    }
    let s = lookup_schema(schema);
    ifc_lite_core::is_subtype_of_for_schema(s, &up, "IFCSPATIALSTRUCTUREELEMENT")
        || ifc_lite_core::is_subtype_of_for_schema(s, &up, "IFCSPATIALELEMENT")
}

// ---------------------------------------------------------------- header

#[derive(Debug, Clone, PartialEq)]
enum Arg {
    Str(String),
    List(Vec<Arg>),
    Null,
    Other(String),
}

impl Arg {
    fn text(&self) -> Option<String> {
        match self {
            Arg::Str(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        }
    }
    fn texts(&self) -> Vec<String> {
        match self {
            Arg::List(l) => l.iter().filter_map(Arg::text).collect(),
            a => a.text().into_iter().collect(),
        }
    }
}

fn parse_args(s: &[u8], mut i: usize) -> (Vec<Arg>, usize) {
    // `i` points just after an opening '('.
    let mut out = Vec::new();
    let mut tok = String::new();
    while i < s.len() {
        match s[i] {
            b'\'' => {
                let mut v = Vec::new();
                i += 1;
                while i < s.len() {
                    if s[i] == b'\'' {
                        if s.get(i + 1) == Some(&b'\'') {
                            v.push(b'\'');
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    v.push(s[i]);
                    i += 1;
                }
                let raw = String::from_utf8_lossy(&v).into_owned();
                out.push(Arg::Str(
                    ifc_lite_core::decode_ifc_string(&raw).into_owned(),
                ));
                i += 1;
            }
            b'(' => {
                let (l, j) = parse_args(s, i + 1);
                out.push(Arg::List(l));
                i = j;
            }
            b')' => {
                flush(&mut tok, &mut out);
                return (out, i + 1);
            }
            b',' => {
                flush(&mut tok, &mut out);
                i += 1;
            }
            c => {
                if !c.is_ascii_whitespace() {
                    tok.push(c as char);
                }
                i += 1;
            }
        }
    }
    (out, i)
}

fn flush(tok: &mut String, out: &mut Vec<Arg>) {
    if tok.is_empty() {
        return;
    }
    out.push(if tok == "$" || tok == "*" {
        Arg::Null
    } else {
        Arg::Other(tok.clone())
    });
    tok.clear();
}

pub fn parse_header(bytes: &[u8]) -> Header {
    let end = bytes.len().min(256 * 1024);
    let head = &bytes[..end];
    let hstart = find(head, b"HEADER;").unwrap_or(0);
    let hend = find(&head[hstart..], b"ENDSEC;")
        .map(|e| hstart + e)
        .unwrap_or(end);
    let sec = &head[hstart..hend];
    let record = |kw: &[u8]| -> Vec<Arg> {
        match find(sec, kw) {
            Some(p) => {
                let mut i = p + kw.len();
                while i < sec.len() && sec[i] != b'(' {
                    i += 1;
                }
                parse_args(sec, i + 1).0
            }
            None => Vec::new(),
        }
    };
    let mut h = Header::default();
    let fd = record(b"FILE_DESCRIPTION");
    if let Some(a) = fd.first() {
        h.description = a.texts();
    }
    let f = record(b"FILE_NAME");
    let g = |i: usize| f.get(i).cloned().unwrap_or(Arg::Null);
    h.file_name = g(0).text();
    h.time_stamp = g(1).text();
    h.author = g(2).texts();
    h.organization = g(3).texts();
    h.preprocessor = g(4).text();
    h.originating_system = g(5).text();
    h.authorization = g(6).text();
    if let Some(a) = record(b"FILE_SCHEMA").first() {
        h.schema = a.texts();
    }
    h
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_parses_lists_and_escapes() {
        let h = parse_header(
            b"ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION(('ViewDefinition [CoordinationView]'),'2;1');\nFILE_NAME('a.ifc','2024-01-01T00:00:00',('Jo''s'),('Org'),'pre','Revit \\X2\\00E9\\X0\\',$);\nFILE_SCHEMA(('IFC4'));\nENDSEC;\nDATA;\n",
        );
        assert_eq!(h.file_name.as_deref(), Some("a.ifc"));
        assert_eq!(h.author, vec!["Jo's".to_string()]);
        assert_eq!(h.originating_system.as_deref(), Some("Revit é"));
        assert_eq!(h.authorization, None);
        assert_eq!(h.schema, vec!["IFC4".to_string()]);
        assert_eq!(
            h.description,
            vec!["ViewDefinition [CoordinationView]".to_string()]
        );
    }
}
