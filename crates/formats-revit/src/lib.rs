//! Autodesk Revit (`.rvt` projects, `.rfa` families, `.rte`/`.rft` templates) for the formats registry.
//!
//! EXPERIMENTAL and read-only. Built on the clean-room `rvt` crate (rvt-rs, Apache-2.0):
//! - always readable (Revit 2016+ per upstream; older files best-effort): `BasicFileInfo` (release, build,
//!   worksharing, central path, GUID), `PartAtom` (family category, OmniClass, family types and their
//!   parameters), `ProjectInformation`, the OLE stream table, the embedded schema class names, and the
//!   `RevitPreview4.0` thumbnail;
//! - projects only, decoded per release by rvt's element reader (partial on 2023-2025, experimental on the
//!   rest): building elements with IFC classes, names, storeys, materials, property sets and bodies (mostly
//!   bounding boxes or saved meshes), exported as glTF and IFC4.
//!
//! Without the `rvt` feature, [`register`] adds nothing.

#[cfg(feature = "rvt")]
mod imp;

/// Register the Revit format (when built with the `rvt` feature).
pub fn register(reg: &mut formats::Registry) {
    #[cfg(feature = "rvt")]
    reg.add(Box::new(imp::Revit));
    #[cfg(not(feature = "rvt"))]
    let _ = reg;
}
