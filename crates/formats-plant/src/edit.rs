//! Attribute edits by tag: byte-range splices for Proteus, the byte-faithful `dexpi` tree for DEXPI 2.0.

use formats::FmtError;
use serde_json::{json, Value};

use crate::model::{Kind, Model};

#[derive(Debug, Clone)]
pub struct Change {
    /// Tag or id of the item.
    pub target: String,
    pub attribute: String,
    pub value: String,
    /// Restrict to one GenericAttributes set (Proteus).
    pub set: Option<String>,
    /// Add the attribute when the item lacks it.
    pub create: bool,
}

pub fn parse_changes(args: &Value) -> Result<Vec<Change>, FmtError> {
    let list: Vec<Value> = match args.get("changes") {
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(FmtError::Args("`changes` must be an array".into())),
        None => vec![args.clone()],
    };
    let mut out = Vec::new();
    for c in list {
        let target = c
            .get("tag")
            .or(c.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| FmtError::Args("each change needs `tag` (or `id`)".into()))?;
        let attribute = c
            .get("attribute")
            .and_then(Value::as_str)
            .ok_or_else(|| FmtError::Args("each change needs `attribute`".into()))?;
        let value = match c.get("value") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => {
                return Err(FmtError::Args("each change needs `value`".into()))
            }
            Some(v) => v.to_string(),
        };
        out.push(Change {
            target: target.to_string(),
            attribute: attribute.to_string(),
            value,
            set: c.get("set").and_then(Value::as_str).map(str::to_string),
            create: c.get("create").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    if out.is_empty() {
        return Err(FmtError::Args("no changes given".into()));
    }
    Ok(out)
}

/// Ids the change applies to. Lines also reach their segments (line attributes often live there).
fn targets(model: &Model, c: &Change) -> Result<Vec<String>, FmtError> {
    let ids = model.resolve(&c.target);
    if ids.is_empty() {
        return Err(FmtError::Args(format!(
            "no item with tag or id {:?}",
            c.target
        )));
    }
    Ok(ids)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Apply changes to Proteus XML text, returning the new text and a log of edits.
pub fn edit_proteus(
    text: &str,
    model: &Model,
    changes: &[Change],
) -> Result<(String, Vec<Value>), FmtError> {
    let bom = text.starts_with('\u{feff}');
    let body = text.trim_start_matches('\u{feff}');
    let doc = roxmltree::Document::parse_with_options(
        body,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .map_err(|e| FmtError::Parse(e.to_string()))?;
    // (range, replacement)
    let mut splices: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut log = Vec::new();
    for c in changes {
        let ids = targets(model, c)?;
        let mut applied = 0;
        for id in &ids {
            let mut elems: Vec<roxmltree::Node> = doc
                .descendants()
                .filter(|n| {
                    n.attribute("ID") == Some(id.as_str())
                        && !n.ancestors().any(|a| a.has_tag_name("ShapeCatalogue"))
                })
                .take(1)
                .collect();
            // Line attributes frequently sit on the segments: extend to them.
            if model.get(id).is_some_and(|i| i.kind == Kind::Line) {
                if let Some(e) = elems.first().copied() {
                    elems.extend(
                        e.children()
                            .filter(|s| s.has_tag_name("PipingNetworkSegment")),
                    );
                }
            }
            for e in elems {
                let eid = e.attribute("ID").unwrap_or("").to_string();
                // Direct XML attribute (TagName, ComponentClass, Status, ...).
                if c.set.as_deref().is_none_or(|s| s == "xml") {
                    if let Some(a) = e.attributes().find(|a| a.name() == c.attribute) {
                        log.push(json!({"id": eid, "attribute": c.attribute, "set": "xml", "old": a.value(), "new": c.value}));
                        splices.push((a.range_value(), xml_escape(&c.value)));
                        applied += 1;
                        continue;
                    }
                }
                let sets: Vec<roxmltree::Node> = e
                    .children()
                    .filter(|g| {
                        g.has_tag_name("GenericAttributes")
                            && c.set
                                .as_deref()
                                .is_none_or(|s| g.attribute("Set") == Some(s))
                    })
                    .collect();
                let mut hit = false;
                for g in &sets {
                    for a in g.children().filter(|a| {
                        a.has_tag_name("GenericAttribute")
                            && a.attribute("Name") == Some(c.attribute.as_str())
                    }) {
                        if let Some(v) = a.attributes().find(|x| x.name() == "Value") {
                            log.push(json!({"id": eid, "attribute": c.attribute, "set": g.attribute("Set").unwrap_or(""), "old": v.value(), "new": c.value}));
                            splices.push((v.range_value(), xml_escape(&c.value)));
                            hit = true;
                        }
                    }
                }
                if hit {
                    applied += 1;
                    continue;
                }
                if c.create && e.attribute("ID") == Some(id.as_str()) {
                    let Some(g) = sets.first() else { continue };
                    // Insert before the closing tag of the attribute set, bump its Number.
                    let r = g.range();
                    let close = body[r.clone()]
                        .rfind("</")
                        .map(|p| r.start + p)
                        .ok_or_else(|| {
                            FmtError::Other("self-closing GenericAttributes; cannot insert".into())
                        })?;
                    let indent = body[..close]
                        .rsplit('\n')
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take_while(|c| c.is_whitespace())
                        .collect::<String>();
                    splices.push((close..close, format!("  <GenericAttribute Name=\"{}\" Value=\"{}\" Format=\"string\" />\n{indent}", xml_escape(&c.attribute), xml_escape(&c.value))));
                    if let Some(nattr) = g.attributes().find(|a| a.name() == "Number") {
                        let n: usize = nattr.value().trim().parse().unwrap_or(0);
                        splices.push((nattr.range_value(), (n + 1).to_string()));
                    }
                    log.push(json!({"id": eid, "attribute": c.attribute, "set": g.attribute("Set").unwrap_or(""), "old": null, "new": c.value, "created": true}));
                    applied += 1;
                }
            }
        }
        if applied == 0 {
            return Err(FmtError::Args(format!(
                "{:?} has no attribute {:?} (pass \"create\": true to add it)",
                c.target, c.attribute
            )));
        }
    }
    splices.sort_by_key(|s| std::cmp::Reverse(s.0.start));
    for w in splices.windows(2) {
        if w[1].0.end > w[0].0.start {
            return Err(FmtError::Args(
                "two changes touch the same attribute".into(),
            ));
        }
    }
    let mut out = body.to_string();
    for (r, s) in splices {
        out.replace_range(r, &s);
    }
    if bom {
        out.insert(0, '\u{feff}');
    }
    Ok((out, log))
}

/// Apply changes to DEXPI 2.0 text via the byte-faithful `dexpi` tree.
pub fn edit_dexpi2(
    text: &str,
    model: &Model,
    changes: &[Change],
) -> Result<(String, Vec<Value>), FmtError> {
    let mut doc = dexpi::xml::parse(text).map_err(|e| FmtError::Parse(e.to_string()))?;
    let root = doc
        .root_mut()
        .ok_or_else(|| FmtError::Parse("empty document".into()))?;
    let mut log = Vec::new();
    for c in changes {
        let ids = targets(model, c)?;
        let mut applied = 0;
        for id in &ids {
            let mut want: Vec<String> = vec![id.clone()];
            if model.get(id).is_some_and(|i| i.kind == Kind::Line) {
                want.extend(
                    model
                        .items
                        .iter()
                        .filter(|i| {
                            i.kind == Kind::Segment && i.line.as_deref() == Some(id.as_str())
                        })
                        .map(|i| i.id.clone()),
                );
            }
            for w in &want {
                if let Some(obj) = find_object(root, w) {
                    if let Some(old) = set_data(obj, &c.attribute, &c.value, c.create && w == id)? {
                        log.push(
                            json!({"id": w, "attribute": c.attribute, "old": old, "new": c.value}),
                        );
                        applied += 1;
                    }
                }
            }
        }
        if applied == 0 {
            return Err(FmtError::Args(format!(
                "{:?} has no data property {:?} (pass \"create\": true to add it as a String)",
                c.target, c.attribute
            )));
        }
    }
    Ok((dexpi::xml::write(&doc), log))
}

fn find_object<'a>(
    e: &'a mut dexpi::xml::Element,
    id: &str,
) -> Option<&'a mut dexpi::xml::Element> {
    if e.name == "Object" && e.attribute("id").as_deref() == Some(id) {
        return Some(e);
    }
    for c in e.children_mut() {
        if let Some(f) = find_object(c, id) {
            return Some(f);
        }
    }
    None
}

/// Set `<Data property=name>` on an object. Returns the old value, or None when absent and not created.
fn set_data(
    obj: &mut dexpi::xml::Element,
    name: &str,
    value: &str,
    create: bool,
) -> Result<Option<String>, FmtError> {
    let data = obj
        .children_mut()
        .find(|d| d.name == "Data" && d.attribute("property").as_deref() == Some(name));
    let Some(data) = data else {
        if !create {
            return Ok(None);
        }
        let snippet = format!(
            "<Data property=\"{}\"><String>{}</String></Data>",
            xml_escape(name),
            xml_escape(value)
        );
        let parsed = dexpi::xml::parse(&snippet).map_err(|e| FmtError::Other(e.to_string()))?;
        let el = parsed
            .nodes
            .into_iter()
            .find(|n| matches!(n, dexpi::xml::Node::Element(_)))
            .ok_or_else(|| FmtError::Other("snippet".into()))?;
        let pos = obj
            .children
            .iter()
            .rposition(|n| matches!(n, dexpi::xml::Node::Element(e) if e.name == "Data"))
            .map(|p| p + 1)
            .unwrap_or(0);
        obj.children.insert(pos, el);
        return Ok(Some(String::new()));
    };
    let Some(v) = data.children_mut().next() else {
        return Ok(None);
    };
    match v.name.as_str() {
        "DataReference" => {
            let old = v.attribute("data").unwrap_or_default();
            // Accept a bare enum literal: keep the enumeration path of the old reference.
            let new = if value.contains('/') {
                value.to_string()
            } else {
                format!(
                    "{}.{}",
                    old.rsplit_once('.').map(|x| x.0).unwrap_or(""),
                    value
                )
            };
            v.set_attribute("data", &new);
            Ok(Some(old))
        }
        "AggregatedDataValue" => {
            let inner = v
                .children_mut()
                .find(|d| d.name == "Data" && d.attribute("property").as_deref() == Some("Value"))
                .and_then(|d| d.children_mut().next());
            match inner {
                Some(leaf) => {
                    let old = leaf.text();
                    leaf.set_text(value);
                    Ok(Some(old))
                }
                None => Err(FmtError::Unsupported(format!(
                    "property {name:?} holds a structured value; edit its parts"
                ))),
            }
        }
        _ => {
            let old = v.text();
            v.set_text(value);
            Ok(Some(old))
        }
    }
}
