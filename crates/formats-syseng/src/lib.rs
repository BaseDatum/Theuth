//! Systems-engineering model formats: ReqIF requirements (.reqif/.reqifz), SysML v2 textual notation (.sysml) and
//! Capella models (.capella/.aird). Each reader builds the same element/relation model, so inspect, query, render
//! (containment tree, interconnection diagram, requirement trace graph), convert and diff behave alike.

mod capella;
mod draw;
mod model;
mod ops;
mod reqif;
mod sysml;

pub use capella::CapellaFormat;
pub use reqif::ReqifFormat;
pub use sysml::SysmlFormat;

/// Register every systems-engineering format.
pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(ReqifFormat));
    reg.add(Box::new(SysmlFormat));
    reg.add(Box::new(CapellaFormat));
}
