//! GIS formats for theuth: GeoJSON, Esri Shapefile, KML/KMZ, GeoPackage and GeoTIFF/COG, with pure-Rust reprojection
//! (proj-core's embedded EPSG registry, proj-wkt for .prj WKT).
//!
//! Vector formats share one model ([`model::Layer`]) so convert, diff and query work across them; maps are composed
//! as SVG (graticule, scale bar, north arrow, legend) and rasterised to PNG by `formats::render::svg_to_png`.

pub mod geoops;
pub mod gpkg;
pub mod io;
pub mod map;
pub mod model;
pub mod raster;
pub mod sqlite;
pub mod vector;

/// Register every GIS format.
pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(vector::VectorFormat(vector::Kind::GeoJson)));
    reg.add(Box::new(vector::VectorFormat(vector::Kind::Shapefile)));
    reg.add(Box::new(vector::VectorFormat(vector::Kind::Kml)));
    reg.add(Box::new(vector::VectorFormat(vector::Kind::GeoPackage)));
    reg.add(Box::new(raster::GeoTiffFormat));
}

pub(crate) fn ext(path: &std::path::Path) -> String {
    formats::ext_of(path)
}
