//! BIM family: IFC on ifc-lite. STEP (`.ifc`, `.ifczip`; IFC2x3, IFC4, IFC4.3),
//! IFC5 IFCX (`.ifcx`), ifcJSON and ifcXML all load into one model, so every
//! op runs on each.
//!
//! inspect, query, render, convert (glb/csv/json/ifcjson), diff and edit. Edits are
//! byte splices into a STEP copy (ifc-lite has no Rust STEP writer), see `edit`.
//! ifcJSON and ifcXML carry no tessellation this crate can mesh, so they have
//! no render/glb.

mod edit;
mod export;
mod geom;
mod graph;
mod ifcx;
mod model;
mod ops;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::{Value, json};
use std::path::Path;

pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Ifc {
        info: &INFO,
        kind: Kind::Step,
    }));
    reg.add(Box::new(Ifc {
        info: &INFO_IFCX,
        kind: Kind::Ifcx,
    }));
    reg.add(Box::new(Ifc {
        info: &INFO_IFCJSON,
        kind: Kind::IfcJson,
    }));
    reg.add(Box::new(Ifc {
        info: &INFO_IFCXML,
        kind: Kind::IfcXml,
    }));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Step,
    Ifcx,
    IfcJson,
    IfcXml,
}

pub struct Ifc {
    info: &'static FormatInfo,
    kind: Kind,
}

static INFO: FormatInfo = FormatInfo {
    id: "ifc",
    name: "IFC (Industry Foundation Classes)",
    family: "bim",
    extensions: &["ifc", "ifczip"],
    used_for: "openBIM building/infrastructure models (IFC2x3, IFC4, IFC4.3): spatial tree, elements, property sets, quantities, 3D geometry",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["glb", "csv", "json", "ifcjson"],
};

static INFO_IFCX: FormatInfo = FormatInfo {
    id: "ifcx",
    name: "IFC5 / IFCX (JSON)",
    family: "bim",
    extensions: &["ifcx"],
    used_for: "IFC5 alpha models (layered JSON with USD meshes): spatial tree, elements, properties, 3D geometry",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["glb", "csv", "json", "ifcjson"],
};

static INFO_IFCJSON: FormatInfo = FormatInfo {
    id: "ifcjson",
    name: "ifcJSON (buildingSMART IFC in JSON)",
    family: "bim",
    extensions: &["ifcjson"],
    used_for: "IFC data as JSON (IFC2x3/IFC4): spatial tree, elements, property sets, quantities (no geometry rendering)",
    ops: &[Op::Inspect, Op::Query, Op::Convert, Op::Diff],
    convert_to: &["csv", "json", "ifcjson"],
};

static INFO_IFCXML: FormatInfo = FormatInfo {
    id: "ifcxml",
    name: "ifcXML (IFC4 ISO 10303-28)",
    family: "bim",
    extensions: &["ifcxml"],
    used_for: "IFC data as XML (IFC4 ifcXML): spatial tree, elements, property sets, quantities (no geometry rendering)",
    ops: &[Op::Inspect, Op::Query, Op::Convert, Op::Diff],
    convert_to: &["csv", "json", "ifcjson"],
};

fn contains(head: &[u8], needle: &[u8]) -> bool {
    head.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

const FRAME_DOC: &str = "Camera framing of the PNGs. auto: the dense cluster of physical elements (annotations, grids and virtual elements never widen it; elements far from the rest, such as survey markers or north arrows, are left out and listed in summary.off_frame with their distance). all: fit every drawn element. The GLB always holds everything.";

fn str_array(desc: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": desc})
}

fn render_props() -> Value {
    json!({
        "views": {"type": "array", "items": {"type": "string", "enum": ["iso", "top", "front", "right"]}, "default": ["iso"],
                  "description": "Camera views to render as PNG (Z up; top looks down, front looks along +Y, right along -X)."},
        "width": {"type": "integer", "minimum": 64, "maximum": 8192, "default": 1600, "description": "PNG width in pixels."},
        "classes": str_array("Only these IFC classes (subtypes included: \"IfcBuildingElement\" matches walls, slabs, ...). Case-insensitive."),
        "exclude_classes": str_array("Hide these IFC classes (and their subtypes)."),
        "storeys": str_array("Only elements on these storeys (storey Name, case-insensitive, or GlobalId)."),
        "global_ids": str_array("Only these elements by GlobalId."),
        "include_spaces": {"type": "boolean", "default": false, "description": "Draw IfcSpace and IfcSpatialZone volumes (hidden by default; they enclose and hide the elements)."},
        "include_openings": {"type": "boolean", "default": false, "description": "Draw IfcOpeningElement voids (hidden by default)."},
        "color_by": {"type": "string", "enum": ["class", "style"], "default": "class", "description": "class: fixed palette per IFC class (legend in summary); style: the file's own surface colours."},
        "frame": {"type": "string", "enum": ["auto", "all"], "default": "auto", "description": FRAME_DOC}
    })
}

fn filter_props() -> Value {
    json!({
        "classes": str_array("IFC classes to include; subtypes match (\"IfcWall\" also matches IfcWallStandardCase; \"IfcElement\" matches all physical elements). Case-insensitive."),
        "name": {"type": "string", "description": "Case-insensitive substring of the element Name."},
        "storey": {"type": "string", "description": "Storey Name (case-insensitive substring) or storey GlobalId."},
        "global_ids": str_array("Only these GlobalIds."),
        "where": {
            "type": "array",
            "description": "Property / quantity conditions, all must hold. Property keys are \"Pset_Name.PropName\"; quantity keys \"Qto_Name.QuantityName\". Use \"*\" as the set name to match any set (\"*.FireRating\").",
            "items": {
                "type": "object",
                "required": ["key"],
                "properties": {
                    "key": {"type": "string", "description": "\"SetName.PropName\" (or \"*.PropName\")."},
                    "op": {"type": "string", "enum": ["eq", "ne", "contains", "gt", "gte", "lt", "lte", "exists", "missing"], "default": "eq",
                           "description": "eq/ne/contains compare text case-insensitively; gt/gte/lt/lte compare numbers."},
                    "value": {"description": "Value to compare with (string, number or boolean)."}
                }
            }
        }
    })
}

impl Format for Ifc {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        match self.kind {
            Kind::Step => {
                let step = head.windows(12).any(|w| w == b"ISO-10303-21");
                let ifc_schema = head
                    .windows(11)
                    .position(|w| w == b"FILE_SCHEMA")
                    .is_some_and(|p| {
                        let tail = &head[p..head.len().min(p + 64)];
                        tail.windows(5).any(|w| w.eq_ignore_ascii_case(b"('IFC"))
                    });
                match (step, ifc_schema, ext.as_str()) {
                    (true, true, _) => 100,
                    (true, false, "ifc") => 80,
                    (false, _, "ifczip") if head.starts_with(b"PK\x03\x04") => 90,
                    (false, _, "ifc") => 20,
                    _ => 0,
                }
            }
            Kind::Ifcx => match (contains(head, b"\"ifcxVersion\""), ext == "ifcx") {
                (true, _) => 100,
                (false, true) => 50,
                _ => 0,
            },
            Kind::IfcJson => match (
                contains(head, b"\"ifcJSON\"") || contains(head, b"\"schemaIdentifier\""),
                ext == "ifcjson",
            ) {
                (true, _) => 100,
                (false, true) => 50,
                _ => 0,
            },
            Kind::IfcXml => match (contains(head, b"ifcXML"), ext == "ifcxml") {
                (true, _) => 100,
                (false, true) => 50,
                _ => 0,
            },
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {
                    "tree_depth": {"type": "integer", "minimum": 0, "default": 4, "description": "How deep to expand the spatial tree (project=0, site=1, building=2, storey=3, space=4)."}
                }
            }),
            Op::Query => {
                let mut p = filter_props();
                let o = p.as_object_mut().unwrap();
                o.insert("psets".into(), str_array("Property columns to return: \"Pset_WallCommon\" (all its properties), \"Pset_WallCommon.FireRating\", or \"*\" for every property. Default none."));
                o.insert("quantities".into(), json!({"type": "boolean", "default": true, "description": "Return element quantities (length, area, volume, count, weight) from the Qto sets."}));
                o.insert("attributes".into(), json!({"type": "boolean", "default": false, "description": "Also return Description, ObjectType, Tag and PredefinedType."}));
                o.insert("include_spatial".into(), json!({"type": "boolean", "default": false, "description": "Include spatial containers (site, building, storey, facility parts). Spaces are always elements."}));
                o.insert("limit".into(), json!({"type": "integer", "minimum": 1, "description": "Stop after this many matches."}));
                o.insert("csv".into(), json!({"type": "boolean", "description": "Force (true) or suppress (false) the CSV output. Default: written when more than 50 rows match."}));
                json!({"type": "object", "properties": p})
            }
            Op::Render => json!({"type": "object", "properties": render_props()}),
            Op::Convert => json!({
                "type": "object",
                "description": "to=glb: the tessellated model (Z-up source, Y-up glTF; accepts the render filters). to=csv: one row per element with storey, attributes, quantities and (optionally) properties. to=json: the nested spatial tree with element ids per container.",
                "properties": {
                    "psets": str_array("csv only: property columns (\"Pset_X\", \"Pset_X.Prop\" or \"*\"). Default \"*\"."),
                    "classes": str_array("glb/csv: only these classes (subtypes match)."),
                    "storeys": str_array("glb: only these storeys."),
                    "include_spaces": {"type": "boolean", "default": false, "description": "glb: include IfcSpace and IfcSpatialZone volumes."},
                    "include_openings": {"type": "boolean", "default": false, "description": "glb: include IfcOpeningElement voids."},
                    "color_by": {"type": "string", "enum": ["class", "style"], "default": "class", "description": "glb: colour by class palette or the file's own styles."}
                }
            }),
            Op::Diff => json!({
                "type": "object",
                "description": "Elements are matched by GlobalId. Reports added, removed and changed elements (class, name, property and quantity values, geometry bbox moved/resized) and renders before/after PNGs at one shared camera: added green, removed red, changed orange, unchanged grey.",
                "properties": {
                    "tolerance": {"type": "number", "default": 0.001, "description": "Geometry tolerance in metres for 'moved'/'resized'."},
                    "properties": {"type": "boolean", "default": true, "description": "Compare property-set values."},
                    "quantities": {"type": "boolean", "default": true, "description": "Compare quantity values (relative tolerance 1e-6)."},
                    "geometry": {"type": "boolean", "default": true, "description": "Tessellate both files, compare element bboxes and render before/after images."},
                    "view": {"type": "string", "enum": ["iso", "top", "front", "right"], "default": "iso", "description": "Camera for the before/after images."},
                    "width": {"type": "integer", "minimum": 64, "maximum": 8192, "default": 1600, "description": "PNG width in pixels."},
                    "include_spaces": {"type": "boolean", "default": false, "description": "Draw IfcSpace and IfcSpatialZone volumes in the images."},
                    "frame": {"type": "string", "enum": ["auto", "all"], "default": "auto", "description": FRAME_DOC}
                }
            }),
            Op::Edit => edit::schema(),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::inspect(ctx, path, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        ops::convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::diff(ctx, a, b, args)
    }
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit::edit(ctx, path, args)
    }
}
