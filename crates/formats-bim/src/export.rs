//! ifcJSON (buildingSMART ifcJSON 0.0.1 shape) from any loaded model: spatial
//! tree, elements, attributes, property sets and quantities.

use crate::model::{Model, pascal};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub fn ifcjson(m: &Model) -> Value {
    let gid_of: HashMap<u32, &str> =
        m.dm.entities
            .iter()
            .filter_map(|e| Some((e.entity_id, e.global_id.as_deref()?)))
            .collect();
    let class_of: HashMap<u32, String> =
        m.dm.entities
            .iter()
            .map(|e| (e.entity_id, pascal(&e.type_name)))
            .collect();
    let r = |id: &u32| -> Option<Value> {
        Some(json!({"type": class_of.get(id)?, "ref": gid_of.get(id)?}))
    };
    let mut parts: HashMap<u32, Vec<u32>> = HashMap::new();
    for rel in &m.dm.relationships {
        if rel.rel_type == "IFCRELAGGREGATES" || rel.rel_type == "IFCRELNESTS" {
            parts
                .entry(rel.relating_id)
                .or_default()
                .push(rel.related_id);
        }
    }
    let mut data = Vec::new();
    let base = |id: u32| -> Option<Map<String, Value>> {
        let e = m.dm.entities.iter().find(|e| e.entity_id == id)?;
        let mut o = Map::new();
        o.insert("type".into(), json!(pascal(&e.type_name)));
        o.insert("globalId".into(), json!(e.global_id.as_ref()?));
        for (k, v) in [
            ("name", &e.name),
            ("description", &e.description),
            ("objectType", &e.object_type),
            ("tag", &e.tag),
            ("predefinedType", &e.predefined_type),
        ] {
            if let Some(v) = v {
                o.insert(k.into(), json!(v));
            }
        }
        Some(o)
    };
    for n in &m.dm.spatial_hierarchy.nodes {
        let Some(mut o) = base(n.entity_id) else {
            continue;
        };
        if let Some(el) = n.elevation {
            o.insert("elevation".into(), json!(el));
        }
        let kids: Vec<Value> = n.children_ids.iter().filter_map(r).collect();
        if !kids.is_empty() {
            o.insert(
                "isDecomposedBy".into(),
                json!([{"type": "IfcRelAggregates", "relatedObjects": kids}]),
            );
        }
        let els: Vec<Value> = n.element_ids.iter().filter_map(r).collect();
        if !els.is_empty() {
            o.insert(
                "containsElements".into(),
                json!([{"type": "IfcRelContainedInSpatialStructure", "relatedElements": els}]),
            );
        }
        data.push(Value::Object(o));
    }
    for e in &m.elements {
        if m.nodes.contains_key(&e.id) {
            continue;
        }
        let Some(mut o) = base(e.id) else { continue };
        let mut defs = Vec::new();
        for ps in m.element_psets(e) {
            let props: Vec<Value> = ps
                .properties
                .iter()
                .map(|p| {
                    let (ty, val) = typed_value(p.data_type.as_deref(), &p.property_type, &p.property_value);
                    json!({"type": "IfcPropertySingleValue", "name": p.property_name, "nominalValue": {"type": ty, "value": val}})
                })
                .collect();
            defs.push(json!({"type": "IfcRelDefinesByProperties", "relatingPropertyDefinition": {"type": "IfcPropertySet", "name": ps.pset_name, "hasProperties": props}}));
        }
        for qs in m.element_qsets(e) {
            let qs_json: Vec<Value> = qs
                .quantities
                .iter()
                .map(|q| {
                    let kind = q.quantity_type.to_ascii_lowercase();
                    let mut cap = kind.clone();
                    if let Some(f) = cap.get_mut(0..1) {
                        f.make_ascii_uppercase();
                    }
                    json!({"type": format!("IfcQuantity{cap}"), "name": q.quantity_name, format!("{kind}Value"): q.quantity_value})
                })
                .collect();
            defs.push(json!({"type": "IfcRelDefinesByProperties", "relatingPropertyDefinition": {"type": "IfcElementQuantity", "name": qs.qset_name, "quantities": qs_json}}));
        }
        if !defs.is_empty() {
            o.insert("isDefinedBy".into(), Value::Array(defs));
        }
        if let Some(p) = parts.get(&e.id) {
            let kids: Vec<Value> = p.iter().filter_map(r).collect();
            if !kids.is_empty() {
                o.insert(
                    "isDecomposedBy".into(),
                    json!([{"type": "IfcRelAggregates", "relatedObjects": kids}]),
                );
            }
        }
        data.push(Value::Object(o));
    }
    let schema = match crate::model::lookup_schema(&m.schema) {
        s if s.starts_with("IFC4X3") => "IFC4X3",
        s => s,
    };
    json!({
        "type": "ifcJSON",
        "version": "0.0.1",
        "schemaIdentifier": schema,
        "originatingSystem": "theuth formats-bim",
        "data": data,
    })
}

fn typed_value(data_type: Option<&str>, property_type: &str, value: &str) -> (String, Value) {
    let ty = match data_type {
        Some(t) => pascal(t),
        None => match property_type {
            "boolean" => "IfcBoolean".into(),
            "number" | "real" => "IfcReal".into(),
            _ => "IfcLabel".into(),
        },
    };
    let val = match property_type {
        "boolean" => match value.to_ascii_lowercase().as_str() {
            "true" | "t" => json!(true),
            "false" | "f" => json!(false),
            _ => json!(value),
        },
        _ if !ty.eq_ignore_ascii_case("IfcLabel")
            && !ty.eq_ignore_ascii_case("IfcText")
            && !ty.eq_ignore_ascii_case("IfcIdentifier") =>
        {
            value
                .parse::<f64>()
                .map(|f| json!(f))
                .unwrap_or_else(|_| json!(value))
        }
        _ => json!(value),
    };
    (ty, val)
}

/// Pretty JSON with the header keys before `data`, so readers that sniff the
/// first bytes (and people) see `"type": "ifcJSON"` first.
pub fn to_text(doc: &Value) -> String {
    let mut s = String::from("{\n");
    for k in ["type", "version", "schemaIdentifier", "originatingSystem"] {
        if let Some(v) = doc.get(k) {
            s.push_str(&format!("  {}: {},\n", json!(k), v));
        }
    }
    let data = serde_json::to_string_pretty(&doc["data"]).unwrap_or_else(|_| "[]".into());
    s.push_str("  \"data\": ");
    s.push_str(&data.replace('\n', "\n  "));
    s.push_str("\n}\n");
    s
}
