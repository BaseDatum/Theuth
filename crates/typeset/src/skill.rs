//! The bundled `typst` skill and the starter data templates it names (design 250 §6).

/// The `typst` skill body (front matter `name: typst`), for `theuth` to write to
/// `<data_dir>/skills/typst.md`.
pub fn skill() -> String {
    include_str!("../typst.md").to_owned()
}

/// A starter data template: `<name>.typ` and the sample data it expects as `<name>.json`.
#[derive(Clone, Copy, Debug)]
pub struct Template {
    /// The name `typst_render{template}` resolves.
    pub name: &'static str,
    /// The template source; it reads its data from `data.json` or `sys.inputs.data`.
    pub source: &'static str,
    /// Sample data in the shape the template reads.
    pub sample: &'static str,
}

/// The starter templates `first_run` writes under `<data_dir>/typst/templates/` when absent.
pub const TEMPLATES: [Template; 3] = [
    Template {
        name: "report",
        source: include_str!("../examples/report.typ"),
        sample: include_str!("../examples/report.json"),
    },
    Template {
        name: "invoice",
        source: include_str!("../examples/invoice.typ"),
        sample: include_str!("../examples/invoice.json"),
    },
    Template {
        name: "status",
        source: include_str!("../examples/status.typ"),
        sample: include_str!("../examples/status.json"),
    },
];
