//! Package-level helpers: the workbook's main content type (xlsx/xlsm/xltx/xltm) and part listings.

use std::io::{Cursor, Read, Seek, Write};

use formats::FmtError;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml";
const XLSM: &str = "application/vnd.ms-excel.sheet.macroEnabled.main+xml";
const XLTX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.template.main+xml";
const XLTM: &str = "application/vnd.ms-excel.template.macroEnabled.main+xml";

/// The workbook main-part content type for an extension.
pub fn main_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "xlsx" => XLSX,
        "xlsm" => XLSM,
        "xltx" => XLTX,
        "xltm" => XLTM,
        _ => return None,
    })
}

fn zerr(e: zip::result::ZipError) -> FmtError {
    FmtError::Parse(format!("zip: {e}"))
}

/// Rewrite `[Content_Types].xml` so the workbook part has `ext`'s content type; every other part is copied raw.
pub fn retype_main(bytes: &[u8], ext: &str) -> Result<Vec<u8>, FmtError> {
    let want = main_type(ext)
        .ok_or_else(|| FmtError::Args(format!("no workbook content type for .{ext}")))?;
    let mut zin = ZipArchive::new(Cursor::new(bytes)).map_err(zerr)?;
    let mut zout = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len())));
    for i in 0..zin.len() {
        let name = zin
            .by_index_raw(i)
            .map_err(zerr)?
            .name()
            .map_err(zerr)?
            .to_string();
        if name == "[Content_Types].xml" {
            let mut xml = String::new();
            zin.by_index(i).map_err(zerr)?.read_to_string(&mut xml)?;
            for t in [XLSX, XLSM, XLTX, XLTM] {
                xml = xml.replace(&format!("\"{t}\""), &format!("\"{want}\""));
            }
            zout.start_file(name, SimpleFileOptions::default())
                .map_err(zerr)?;
            zout.write_all(xml.as_bytes())?;
        } else {
            let f = zin.by_index_raw(i).map_err(zerr)?;
            zout.raw_copy_file(f).map_err(zerr)?;
        }
    }
    Ok(zout.finish().map_err(zerr)?.into_inner())
}

/// Part names of a zip package (empty when it is not a zip, e.g. a legacy .xls).
pub fn part_names<R: Read + Seek>(r: R) -> Vec<String> {
    match ZipArchive::new(r) {
        Ok(z) => z
            .file_names()
            .filter_map(Result::ok)
            .map(|s| s.into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Number of chart parts (`xl/charts/chartN.xml` or `.bin`).
pub fn chart_count(names: &[String]) -> usize {
    names
        .iter()
        .filter(|n| n.starts_with("xl/charts/chart") && !n.contains("/_rels/"))
        .count()
}

/// The package carries a VBA project.
pub fn has_vba(names: &[String]) -> bool {
    names
        .iter()
        .any(|n| n.eq_ignore_ascii_case("xl/vbaProject.bin"))
}

/// One part's bytes, if present.
pub fn part<R: Read + Seek>(r: R, name: &str) -> Option<Vec<u8>> {
    let mut z = ZipArchive::new(r).ok()?;
    let mut f = z.by_name(name).ok()?;
    let mut v = Vec::new();
    f.read_to_end(&mut v).ok()?;
    Some(v)
}
