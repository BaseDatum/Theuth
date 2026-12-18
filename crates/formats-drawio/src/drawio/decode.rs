//! Load draw.io files (.drawio/.xml mxfile, bare mxGraphModel, .drawio.svg,
//! .drawio.png) into one mxfile DOM whose diagrams hold plain mxGraphModel
//! children (compressed diagrams are decoded: base64 -> raw deflate -> URL decode).

use super::dom::{self, Element, Node};
use base64::Engine;
use formats::FmtError;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Xml,
    Svg,
    Png,
}

#[derive(Debug, Clone)]
pub struct DrawioFile {
    pub mxfile: Element,
    pub container: Container,
    /// Diagrams that were stored compressed in the source.
    pub compressed: usize,
}

pub fn load(path: &Path) -> Result<DrawioFile, FmtError> {
    let bytes = std::fs::read(path)?;
    load_bytes(&bytes)
}

pub fn load_bytes(bytes: &[u8]) -> Result<DrawioFile, FmtError> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let xml = png_mxfile(bytes)?;
        return from_xml_text(&xml, Container::Png);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| FmtError::Parse("not UTF-8 text and not a PNG".into()))?;
    let text = text.trim_start_matches('\u{feff}');
    from_xml_text(text, Container::Xml)
}

fn from_xml_text(text: &str, container: Container) -> Result<DrawioFile, FmtError> {
    let root = dom::parse(text)?;
    let (mxfile, container) = match local(&root.name) {
        "mxfile" => (root, container),
        "mxGraphModel" => {
            let mut d = Element::new("diagram");
            d.set_attr("id", "page-1");
            d.set_attr("name", "Page-1");
            d.children.push(Node::Element(root));
            let mut f = Element::new("mxfile");
            f.children.push(Node::Element(d));
            (f, container)
        }
        "svg" => {
            let content = root.attr("content").ok_or_else(|| {
                FmtError::Parse("SVG has no embedded draw.io model (content attribute)".into())
            })?;
            let inner = if content.trim_start().starts_with('<') {
                content.to_string()
            } else {
                inflate_text(content.trim())?
            };
            let f = from_xml_text(&inner, Container::Svg)?;
            return Ok(DrawioFile {
                container: Container::Svg,
                ..f
            });
        }
        other => {
            return Err(FmtError::Parse(format!(
                "root element <{other}> is not mxfile, mxGraphModel or svg"
            )));
        }
    };
    let mut mxfile = mxfile;
    let mut compressed = 0;
    for d in mxfile.elements_mut().filter(|e| e.name == "diagram") {
        if d.child("mxGraphModel").is_some() {
            continue;
        }
        let raw = d.text();
        let raw = raw.trim();
        if raw.is_empty() {
            // Empty page: give it an empty model so everything downstream is uniform.
            d.children = vec![Node::Element(empty_model())];
            continue;
        }
        let xml = if raw.starts_with('<') {
            raw.to_string()
        } else {
            inflate_text(raw)?
        };
        let model = dom::parse(&xml)?;
        if local(&model.name) != "mxGraphModel" {
            return Err(FmtError::Parse(format!(
                "diagram payload root is <{}>, expected mxGraphModel",
                model.name
            )));
        }
        d.children = vec![Node::Element(model)];
        compressed += 1;
    }
    Ok(DrawioFile {
        mxfile,
        container,
        compressed,
    })
}

fn empty_model() -> Element {
    dom::parse(
        r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/></root></mxGraphModel>"#,
    )
    .expect("static xml")
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// base64 -> raw deflate -> URL decode.
pub fn inflate_text(b64: &str) -> Result<String, FmtError> {
    let cleaned: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    let data = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|e| FmtError::Parse(format!("compressed diagram: base64: {e}")))?;
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(&data[..])
        .take(512 << 20)
        .read_to_end(&mut out)
        .map_err(|e| FmtError::Parse(format!("compressed diagram: inflate: {e}")))?;
    let s = String::from_utf8(out)
        .map_err(|_| FmtError::Parse("compressed diagram: not UTF-8".into()))?;
    Ok(url_decode(&s))
}

pub fn url_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// Find the embedded mxfile in a PNG's tEXt / zTXt / iTXt chunks (keyword "mxfile" or "mxGraphModel").
fn png_mxfile(bytes: &[u8]) -> Result<String, FmtError> {
    let mut pos = 8;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let start = pos + 8;
        let end = start
            .checked_add(len)
            .filter(|e| *e <= bytes.len())
            .ok_or_else(|| FmtError::Parse("truncated PNG chunk".into()))?;
        let data = &bytes[start..end];
        if matches!(kind, b"tEXt" | b"zTXt" | b"iTXt")
            && let Some(nul) = data.iter().position(|b| *b == 0)
        {
            let key = &data[..nul];
            if key == b"mxfile" || key == b"mxGraphModel" {
                let rest = &data[nul + 1..];
                let text = match kind {
                    b"tEXt" => String::from_utf8_lossy(rest).into_owned(),
                    b"zTXt" => zlib(rest.get(1..).unwrap_or_default())?,
                    _ => {
                        // iTXt: compression flag, method, language\0, translated keyword\0, text
                        let flag = rest.first().copied().unwrap_or(0);
                        let mut r = rest.get(2..).unwrap_or_default();
                        for _ in 0..2 {
                            let n = r.iter().position(|b| *b == 0).unwrap_or(r.len());
                            r = r.get(n + 1..).unwrap_or_default();
                        }
                        if flag == 1 {
                            zlib(r)?
                        } else {
                            String::from_utf8_lossy(r).into_owned()
                        }
                    }
                };
                let text = text.trim();
                return Ok(if text.starts_with('<') {
                    text.to_string()
                } else {
                    url_decode(text)
                });
            }
        }
        if kind == b"IEND" {
            break;
        }
        pos = end + 4;
    }
    Err(FmtError::Parse(
        "PNG has no embedded draw.io model (mxfile text chunk)".into(),
    ))
}

fn zlib(data: &[u8]) -> Result<String, FmtError> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .take(512 << 20)
        .read_to_end(&mut out)
        .map_err(|e| FmtError::Parse(format!("PNG zTXt: {e}")))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Serialise as an uncompressed .drawio file.
pub fn to_drawio_xml(mxfile: &Element) -> String {
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let mut f = mxfile.clone();
    f.remove_attr("compressed");
    f.set_attr("compressed", "false");
    f.write(&mut s);
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn compress(xml: &str) -> String {
        let enc: String =
            percent_encoding::utf8_percent_encode(xml, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(enc.as_bytes()).unwrap();
        base64::engine::general_purpose::STANDARD.encode(e.finish().unwrap())
    }

    #[test]
    fn decodes_compressed_diagram() {
        let model = r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="2" value="Hi" vertex="1" parent="1"><mxGeometry x="1" y="2" width="3" height="4" as="geometry"/></mxCell></root></mxGraphModel>"#;
        let file = format!(
            r#"<mxfile><diagram id="a" name="P">{}</diagram></mxfile>"#,
            compress(model)
        );
        let f = load_bytes(file.as_bytes()).unwrap();
        assert_eq!(f.compressed, 1);
        let d = f.mxfile.child("diagram").unwrap();
        assert_eq!(d.child("mxGraphModel").unwrap().to_xml(), model);
    }

    #[test]
    fn bare_model_is_wrapped() {
        let f =
            load_bytes(b"<mxGraphModel><root><mxCell id=\"0\"/></root></mxGraphModel>").unwrap();
        assert_eq!(f.mxfile.elements().count(), 1);
    }
}
