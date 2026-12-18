//! `edit`: byte-splice attribute values into a copy of a STEP file.
//!
//! ifc-lite has no Rust STEP writer, so edits are spliced: ifc-lite's entity
//! index locates each record, the attribute token is replaced, and every other
//! byte of the file is copied unchanged. The copy is re-parsed and each new
//! value checked before the call returns.

use crate::model::Model;
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// Attribute positions shared by IFC2x3 and IFC4/4.3.
const ROOT_ATTRS: [(&str, usize); 3] = [("name", 2), ("description", 3), ("objecttype", 4)];
const PSV_NAME: usize = 0;
const PSV_NOMINAL: usize = 2;
const PSET_HAS_PROPERTIES: usize = 4;

const INTEGER_TYPES: &[&str] = &[
    "IFCINTEGER",
    "IFCCOUNTMEASURE",
    "IFCTIMESTAMP",
    "IFCPOSITIVEINTEGER",
    "IFCDAYINMONTHNUMBER",
    "IFCMONTHINYEARNUMBER",
    "IFCDAYINWEEKNUMBER",
    "IFCHOURINDAY",
    "IFCMINUTEINHOUR",
    "IFCNUMERICMEASURE_INT",
    "IFCCARDINALPOINTREFERENCE",
    "IFCINTEGERCOUNTRATEMEASURE",
];
const BOOL_TYPES: &[&str] = &["IFCBOOLEAN", "IFCLOGICAL"];
const STRING_TYPES: &[&str] = &[
    "IFCLABEL",
    "IFCTEXT",
    "IFCIDENTIFIER",
    "IFCDESCRIPTIVEMEASURE",
    "IFCURIREFERENCE",
    "IFCDATE",
    "IFCDATETIME",
    "IFCTIME",
    "IFCDURATION",
    "IFCTEXTFONTNAME",
    "IFCGLOBALLYUNIQUEID",
    "IFCPRESENTABLETEXT",
    "IFCBOXALIGNMENT",
    "IFCFONTSTYLE",
    "IFCFONTVARIANT",
    "IFCFONTWEIGHT",
    "IFCTEXTALIGNMENT",
    "IFCTEXTDECORATION",
    "IFCTEXTTRANSFORMATION",
    "IFCWELLKNOWNTEXTLITERAL",
];

pub fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["edits"],
        "description": "Writes an edited copy (input untouched): only the edited attribute tokens change, every other byte is copied. The copy is re-parsed and each value verified. .ifczip inputs are not editable.",
        "properties": {
            "edits": {
                "type": "array",
                "minItems": 1,
                "description": "Edits applied together. Element attribute: {global_id, attribute, value}. Property value: {global_id, pset, property, value, ifc_type?}.",
                "items": {
                    "type": "object",
                    "required": ["global_id", "value"],
                    "properties": {
                        "global_id": {"type": "string", "description": "GlobalId of the element."},
                        "attribute": {"type": "string", "enum": ["Name", "Description", "ObjectType"], "description": "Element attribute to set (omit when setting a property)."},
                        "pset": {"type": "string", "description": "Property set name (case-insensitive) on the element or its type, e.g. Pset_WallCommon."},
                        "property": {"type": "string", "description": "IfcPropertySingleValue name inside the pset, e.g. FireRating."},
                        "value": {"type": ["string", "number", "boolean", "null"], "description": "New value. null clears it ($). Property values keep their existing IFC type (IFCLABEL, IFCREAL, IFCBOOLEAN, ...)."},
                        "ifc_type": {"type": "string", "description": "IFC value type to use when the property currently has no value ($), e.g. IFCLABEL, IFCREAL, IFCBOOLEAN, IFCLENGTHMEASURE. Default: inferred from the JSON value."}
                    }
                }
            },
            "out": {"type": "string", "description": "Output path. Default <stem>.edited.ifc next to the input."},
            "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input instead of writing a copy."}
        }
    })
}

struct Splice {
    start: usize,
    end: usize,
    text: String,
}

struct Planned {
    report: Value,
    check: Check,
}

enum Check {
    Attr {
        gid: String,
        attr: &'static str,
        value: Option<String>,
    },
    Prop {
        gid: String,
        key: String,
        value: Option<Value>,
        ty: String,
    },
}

pub fn edit(_ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let edits = args
        .get("edits")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| FmtError::Args("edits must be a non-empty array".into()))?;
    let raw = std::fs::read(path)?;
    if raw.starts_with(b"PK\x03\x04") {
        return Err(FmtError::Unsupported(
            "edit of .ifczip: unzip the .ifc first".into(),
        ));
    }
    let target = formats::edit_target(path, args);
    let in_place = args.get("in_place").and_then(Value::as_bool) == Some(true);
    if !in_place && same_file(&target, path) {
        return Err(FmtError::Args(
            "out is the input file; pass in_place: true to overwrite it".into(),
        ));
    }
    let m = Model::load(path)?;
    if m.source != crate::model::Source::Step {
        return Err(FmtError::Unsupported(format!(
            "edit writes STEP (.ifc) only; this file is {}",
            m.source.label()
        )));
    }
    let index = ifc_lite_core::build_entity_index(&raw);

    let mut pset_users: HashMap<u32, usize> = HashMap::new();
    for r in &m.dm.relationships {
        if r.rel_type == "IFCRELDEFINESBYPROPERTIES" {
            *pset_users.entry(r.relating_id).or_default() += 1;
        }
    }

    let mut splices: Vec<Splice> = Vec::new();
    let mut planned: Vec<Planned> = Vec::new();
    for (n, e) in edits.iter().enumerate() {
        let bad = |msg: String| FmtError::Args(format!("edits[{n}]: {msg}"));
        let gid = e
            .get("global_id")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("global_id is required".into()))?;
        let value = e
            .get("value")
            .ok_or_else(|| bad("value is required (null clears)".into()))?;
        let el = m
            .by_gid
            .get(gid)
            .map(|i| &m.elements[*i])
            .ok_or_else(|| bad(format!("no element with GlobalId {gid}")))?;
        if let Some(attr) = e.get("attribute").and_then(Value::as_str) {
            let key = attr.to_ascii_lowercase();
            let (canon, idx) = ROOT_ATTRS
                .iter()
                .zip(["Name", "Description", "ObjectType"])
                .find(|((k, _), _)| *k == key)
                .map(|((_, i), c)| (c, *i))
                .ok_or_else(|| {
                    bad(format!(
                        "attribute {attr:?} must be Name, Description or ObjectType"
                    ))
                })?;
            let text = match value {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                Value::Number(x) => Some(x.to_string()),
                Value::Bool(b) => Some(b.to_string()),
                _ => return Err(bad("value must be a string or null".into())),
            };
            let rec = record(&raw, &index, el.id)
                .ok_or_else(|| bad(format!("record #{} not found", el.id)))?;
            let span = *rec
                .attrs
                .get(idx)
                .ok_or_else(|| bad(format!("#{} has no attribute {canon}", el.id)))?;
            let new = text
                .as_deref()
                .map(step_string)
                .unwrap_or_else(|| "$".into());
            planned.push(Planned {
                report: json!({"global_id": gid, "target": canon, "entity": format!("#{}", el.id), "before": tok(&raw, span), "after": new}),
                check: Check::Attr { gid: gid.into(), attr: canon, value: text },
            });
            splices.push(Splice {
                start: span.0,
                end: span.1,
                text: new,
            });
            continue;
        }
        let pset = e
            .get("pset")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("give attribute, or pset + property".into()))?;
        let prop = e
            .get("property")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("property is required with pset".into()))?;
        // Occurrence sets first (set_ids lists type sets before occurrence sets).
        let mut found = None;
        for sid in el.set_ids.iter().rev() {
            let Some(pi) = m.psets.get(sid) else { continue };
            let ps = &m.dm.property_sets[*pi];
            if !ps.pset_name.eq_ignore_ascii_case(pset) {
                continue;
            }
            if let Some(hit) = find_single_value(&raw, &index, *sid, prop) {
                found = Some((*sid, ps.pset_name.clone(), hit));
                break;
            }
        }
        let (sid, pset_name, (psv_id, prop_name, span)) = found.ok_or_else(|| {
            bad(format!(
                "no IfcPropertySingleValue {prop:?} in pset {pset:?} on {gid} (or its type)"
            ))
        })?;
        let old = tok(&raw, span);
        let (new, ty) =
            encode_nominal(&old, value, e.get("ifc_type").and_then(Value::as_str)).map_err(bad)?;
        let shared = pset_users.get(&sid).copied().unwrap_or(0);
        let from_type = !m.dm.relationships.iter().any(|r| {
            r.rel_type == "IFCRELDEFINESBYPROPERTIES"
                && r.relating_id == sid
                && r.related_id == el.id
        });
        let mut rep = json!({"global_id": gid, "target": format!("{pset_name}.{prop_name}"), "entity": format!("#{psv_id}"), "before": old, "after": new});
        if from_type {
            rep["note"] = json!(
                "the property set belongs to the element's type: every occurrence of that type sees the new value"
            );
        } else if shared > 1 {
            rep["note"] = json!(format!(
                "the property set is shared by {shared} elements: all of them see the new value"
            ));
        }
        planned.push(Planned {
            report: rep,
            check: Check::Prop {
                gid: gid.into(),
                key: format!("{pset_name}.{prop_name}"),
                value: (!value.is_null()).then(|| value.clone()),
                ty,
            },
        });
        splices.push(Splice {
            start: span.0,
            end: span.1,
            text: new,
        });
    }

    splices.sort_by_key(|s| s.start);
    for w in splices.windows(2) {
        if w[1].start < w[0].end {
            return Err(FmtError::Args("two edits target the same value".into()));
        }
    }
    let mut out = Vec::with_capacity(raw.len() + 256);
    let mut at = 0;
    let mut splice_report = Vec::new();
    for s in &splices {
        out.extend_from_slice(&raw[at..s.start]);
        splice_report.push(
            json!({"offset": out.len(), "old_len": s.end - s.start, "new_len": s.text.len()}),
        );
        out.extend_from_slice(s.text.as_bytes());
        at = s.end;
    }
    out.extend_from_slice(&raw[at..]);

    // Verify on a scratch copy before touching the target.
    let tmp = target.with_extension("ifc.tmp-edit");
    std::fs::write(&tmp, &out)?;
    let verified = (|| -> Result<(), FmtError> {
        let m2 = Model::load(&tmp)?;
        if m2.dm.entities.len() != m.dm.entities.len() {
            return Err(FmtError::Other(format!(
                "entity count changed {} -> {}",
                m.dm.entities.len(),
                m2.dm.entities.len()
            )));
        }
        for p in &planned {
            verify(&m2, &p.check)?;
        }
        Ok(())
    })();
    if let Err(e) = verified {
        let _ = std::fs::remove_file(&tmp);
        return Err(FmtError::Other(format!(
            "edited copy failed verification, nothing written: {e}"
        )));
    }
    std::fs::rename(&tmp, &target)?;
    let summary = json!({
        "written": target.display().to_string(),
        "entity_count": m.dm.entities.len(),
        "verified": true,
        "edits": planned.iter().map(|p| p.report.clone()).collect::<Vec<_>>(),
        "splices": splice_report,
    });
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(&target)],
        truncated: false,
    })
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn verify(m: &Model, c: &Check) -> Result<(), FmtError> {
    match c {
        Check::Attr { gid, attr, value } => {
            let e = m
                .by_gid
                .get(gid)
                .map(|i| &m.elements[*i])
                .ok_or_else(|| FmtError::Other(format!("{gid} missing after edit")))?;
            let got = match *attr {
                "Name" => &e.name,
                "Description" => &e.description,
                _ => &e.object_type,
            };
            if got != value {
                return Err(FmtError::Other(format!(
                    "{gid}.{attr} reads back as {got:?}, expected {value:?}"
                )));
            }
        }
        Check::Prop {
            gid,
            key,
            value,
            ty,
        } => {
            let e = m
                .by_gid
                .get(gid)
                .map(|i| &m.elements[*i])
                .ok_or_else(|| FmtError::Other(format!("{gid} missing after edit")))?;
            let props = m.flat_props(e);
            let got = props.get(key).cloned().unwrap_or_default();
            let ok = match value {
                None => got.is_empty(),
                Some(v) if BOOL_TYPES.contains(&ty.as_str()) => {
                    let want = bool_of(v).map(|b| b.to_string()).unwrap_or_default();
                    got.eq_ignore_ascii_case(&want)
                        || (want == "true" && got == "T")
                        || (want == "false" && got == "F")
                }
                Some(v) if !STRING_TYPES.contains(&ty.as_str()) => {
                    match (got.parse::<f64>(), num_of(v)) {
                        (Ok(a), Some(b)) => (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0),
                        _ => false,
                    }
                }
                Some(v) => got == super_text(v),
            };
            if !ok {
                return Err(FmtError::Other(format!(
                    "{gid} {key} reads back as {got:?}, expected {value:?}"
                )));
            }
        }
    }
    Ok(())
}

fn super_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn bool_of(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "true" | "t" | "yes" | "1" => Some(true),
            "false" | "f" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn num_of(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|f: &f64| f.is_finite())
}

/// `IFCLABEL('x')` / `$` + JSON value -> new token and its IFC type.
fn encode_nominal(
    old: &str,
    value: &Value,
    ty_arg: Option<&str>,
) -> Result<(String, String), String> {
    let old = old.trim();
    let existing = old.find('(').map(|p| {
        (
            old[..p].trim().to_ascii_uppercase(),
            old[p + 1..old.len().saturating_sub(1)].trim().to_string(),
        )
    });
    let ty = match (&existing, ty_arg) {
        (Some((t, _)), _) => t.clone(),
        (None, Some(t)) => t.trim().to_ascii_uppercase(),
        (None, None) => match value {
            Value::Bool(_) => "IFCBOOLEAN".into(),
            Value::Number(_) => "IFCREAL".into(),
            _ => "IFCLABEL".into(),
        },
    };
    if !ty.starts_with("IFC") || !ty[3..].bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("bad ifc_type {ty:?}"));
    }
    if value.is_null() {
        return Ok(("$".into(), ty));
    }
    let inner_old = existing.as_ref().map(|(_, i)| i.as_str()).unwrap_or("");
    let inner = if BOOL_TYPES.contains(&ty.as_str()) {
        let b = match value {
            Value::String(s) if ty == "IFCLOGICAL" && s.eq_ignore_ascii_case("unknown") => {
                return Ok((format!("{ty}(.U.)"), ty));
            }
            v => bool_of(v).ok_or_else(|| format!("{ty} needs true or false"))?,
        };
        if b {
            ".T.".to_string()
        } else {
            ".F.".to_string()
        }
    } else if STRING_TYPES.contains(&ty.as_str()) || inner_old.starts_with('\'') {
        step_string(&super_text(value))
    } else if inner_old.starts_with('.') {
        let s = super_text(value).to_ascii_uppercase();
        if !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!("{ty} is an enumeration; give a bare identifier"));
        }
        format!(".{s}.")
    } else {
        let x = num_of(value).ok_or_else(|| format!("{ty} needs a number"))?;
        let integer = INTEGER_TYPES.contains(&ty.as_str())
            || (!inner_old.is_empty() && !inner_old.contains(['.', 'E', 'e']));
        if integer {
            if x.fract() != 0.0 {
                return Err(format!("{ty} needs an integer"));
            }
            format!("{}", x as i64)
        } else {
            step_real(x)
        }
    };
    Ok((format!("{ty}({inner})"), ty))
}

/// STEP REAL: always has a decimal point (`2.`, `0.25`, `1.5E-7`).
fn step_real(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return format!("{}.", x as i64);
    }
    let s = format!("{x}");
    if s.contains('e') || s.len() > 24 {
        let e = format!("{x:E}");
        let (mant, exp) = e.split_once('E').unwrap_or((&e, "0"));
        let mant = if mant.contains('.') {
            mant.to_string()
        } else {
            format!("{mant}.")
        };
        return format!("{mant}E{exp}");
    }
    s
}

/// STEP string literal: `'` doubled, `\` doubled, non-ASCII and control
/// characters as `\X2\hhhh\X0\` (UTF-16 units, supplementary chars as pairs).
pub fn step_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    let mut wide: Vec<u16> = Vec::new();
    let flush = |wide: &mut Vec<u16>, out: &mut String| {
        if !wide.is_empty() {
            out.push_str("\\X2\\");
            for u in wide.drain(..) {
                out.push_str(&format!("{u:04X}"));
            }
            out.push_str("\\X0\\");
        }
    };
    for c in s.chars() {
        if c.is_ascii() && !c.is_ascii_control() {
            flush(&mut wide, &mut out);
            match c {
                '\'' => out.push_str("''"),
                '\\' => out.push_str("\\\\"),
                c => out.push(c),
            }
        } else {
            let mut buf = [0u16; 2];
            wide.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut wide, &mut out);
    out.push('\'');
    out
}

fn tok(raw: &[u8], span: (usize, usize)) -> String {
    String::from_utf8_lossy(&raw[span.0..span.1]).into_owned()
}

struct Record {
    type_name: String,
    /// Absolute byte spans of the top-level attribute tokens (trimmed).
    attrs: Vec<(usize, usize)>,
}

fn record(raw: &[u8], index: &ifc_lite_core::EntityIndex, id: u32) -> Option<Record> {
    let (start, end) = *index.get(&id)?;
    let end = end.min(raw.len());
    let rec = &raw[start..end];
    let eq = rec.iter().position(|b| *b == b'=')?;
    let open = eq + rec[eq..].iter().position(|b| *b == b'(')?;
    let type_name = String::from_utf8_lossy(&rec[eq + 1..open])
        .trim()
        .to_ascii_uppercase();
    let mut attrs = Vec::new();
    let mut depth = 0usize;
    let mut tok_start = open + 1;
    let mut i = open + 1;
    let trim = |a: usize, b: usize| {
        let (mut a, mut b) = (a, b);
        while a < b && rec[a].is_ascii_whitespace() {
            a += 1;
        }
        while b > a && rec[b - 1].is_ascii_whitespace() {
            b -= 1;
        }
        (start + a, start + b)
    };
    while i < rec.len() {
        match rec[i] {
            b'\'' => {
                i += 1;
                while i < rec.len() {
                    if rec[i] == b'\'' {
                        if rec.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' if depth == 0 => {
                attrs.push(trim(tok_start, i));
                return Some(Record { type_name, attrs });
            }
            b')' => depth -= 1,
            b',' if depth == 0 => {
                attrs.push(trim(tok_start, i));
                tok_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// In pset `sid`, the IfcPropertySingleValue named `prop`:
/// (its express id, its exact name, the NominalValue token span).
fn find_single_value(
    raw: &[u8],
    index: &ifc_lite_core::EntityIndex,
    sid: u32,
    prop: &str,
) -> Option<(u32, String, (usize, usize))> {
    let ps = record(raw, index, sid)?;
    let list = ps.attrs.get(PSET_HAS_PROPERTIES)?;
    let text = tok(raw, *list);
    for r in text.split([',', '(', ')']) {
        let Some(id) = r
            .trim()
            .strip_prefix('#')
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(psv) = record(raw, index, id) else {
            continue;
        };
        if psv.type_name != "IFCPROPERTYSINGLEVALUE" {
            continue;
        }
        let name_tok = tok(raw, *psv.attrs.get(PSV_NAME)?);
        let name = unquote(&name_tok);
        if name.eq_ignore_ascii_case(prop) {
            return Some((id, name, *psv.attrs.get(PSV_NOMINAL)?));
        }
    }
    None
}

fn unquote(t: &str) -> String {
    let t = t.trim();
    let inner = t
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(t);
    ifc_lite_core::decode_ifc_string(&inner.replace("''", "'")).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_encoding() {
        assert_eq!(step_string("it's"), "'it''s'");
        assert_eq!(step_string("a\\b"), "'a\\\\b'");
        assert_eq!(step_string("Wand ä"), "'Wand \\X2\\00E4\\X0\\'");
        assert_eq!(step_string("😀"), "'\\X2\\D83DDE00\\X0\\'");
        assert_eq!(
            ifc_lite_core::decode_ifc_string("Wand \\X2\\00E4\\X0\\"),
            "Wand ä"
        );
        assert_eq!(step_real(2.0), "2.");
        assert_eq!(step_real(0.25), "0.25");
        assert_eq!(step_real(1.5e-7), "0.00000015");
        assert_eq!(step_real(1e-30), "1.E-30");
        assert_eq!(
            encode_nominal("IFCLABEL('')", &json!("REI90"), None)
                .unwrap()
                .0,
            "IFCLABEL('REI90')"
        );
        assert_eq!(
            encode_nominal("IFCBOOLEAN(.T.)", &json!(false), None)
                .unwrap()
                .0,
            "IFCBOOLEAN(.F.)"
        );
        assert_eq!(
            encode_nominal("IFCREAL(1.)", &json!(3), None).unwrap().0,
            "IFCREAL(3.)"
        );
        assert_eq!(
            encode_nominal("IFCINTEGER(4)", &json!(7), None).unwrap().0,
            "IFCINTEGER(7)"
        );
        assert_eq!(
            encode_nominal("$", &json!(2.5), Some("IfcLengthMeasure"))
                .unwrap()
                .0,
            "IFCLENGTHMEASURE(2.5)"
        );
        assert!(encode_nominal("IFCREAL(1.)", &json!("abc"), None).is_err());
    }
}
