//! zlib-compressed VTK XML (ParaView's default) rewritten to uncompressed inline binary, so vtkio can read it
//! without its C-backed compression feature. Inline-binary and appended (raw or base64) arrays are handled.

use std::io::Read;

use base64::Engine;
use formats::FmtError;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

fn find(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    h.get(from..)?
        .windows(n.len())
        .position(|w| w == n)
        .map(|p| p + from)
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')? + i;
    Some(&tag[i..j])
}

fn remove_attr(tag: &str, name: &str) -> String {
    let key = format!(" {name}=\"");
    match tag.find(&key) {
        Some(i) => match tag[i + key.len()..].find('"') {
            Some(j) => format!("{}{}", &tag[..i], &tag[i + key.len() + j + 1..]),
            None => tag.to_string(),
        },
        None => tag.to_string(),
    }
}

struct Layout {
    word: usize,
    big: bool,
}

impl Layout {
    fn read(&self, b: &[u8], i: usize) -> Result<u64, FmtError> {
        let s = b
            .get(i * self.word..(i + 1) * self.word)
            .ok_or_else(|| FmtError::Parse("VTK zlib header cut short".into()))?;
        let mut v = [0u8; 8];
        if self.big {
            v[8 - self.word..].copy_from_slice(s);
            Ok(u64::from_be_bytes(v))
        } else {
            v[..self.word].copy_from_slice(s);
            Ok(u64::from_le_bytes(v))
        }
    }
    fn write(&self, n: u64) -> Vec<u8> {
        if self.big {
            n.to_be_bytes()[8 - self.word..].to_vec()
        } else {
            n.to_le_bytes()[..self.word].to_vec()
        }
    }
}

fn inflate(blocks: &[u8], sizes: &[u64]) -> Result<Vec<u8>, FmtError> {
    let mut out = Vec::new();
    let mut at = 0usize;
    for &n in sizes {
        let end = at + n as usize;
        let chunk = blocks
            .get(at..end)
            .ok_or_else(|| FmtError::Parse("VTK zlib block past the data".into()))?;
        flate2::read::ZlibDecoder::new(chunk)
            .read_to_end(&mut out)
            .map_err(|e| FmtError::Parse(format!("VTK zlib block: {e}")))?;
        at = end;
    }
    Ok(out)
}

/// Raw header + blocks (appended raw data).
fn decode_raw(b: &[u8], l: &Layout) -> Result<Vec<u8>, FmtError> {
    let nb = l.read(b, 0)? as usize;
    let sizes: Vec<u64> = (0..nb)
        .map(|i| l.read(b, 3 + i))
        .collect::<Result<_, _>>()?;
    let hlen = (3 + nb) * l.word;
    let total: u64 = sizes.iter().sum();
    inflate(
        b.get(hlen..hlen + total as usize)
            .ok_or_else(|| FmtError::Parse("VTK zlib data cut short".into()))?,
        &sizes,
    )
}

/// Base64 header and base64 blocks, encoded separately (inline binary and appended base64).
fn decode_b64(text: &[u8], l: &Layout) -> Result<Vec<u8>, FmtError> {
    let text: Vec<u8> = text
        .iter()
        .copied()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let enc_len = |bytes: usize| bytes.div_ceil(3) * 4;
    let first = B64
        .decode(
            text.get(..enc_len(3 * l.word))
                .ok_or_else(|| FmtError::Parse("VTK zlib header cut short".into()))?,
        )
        .map_err(|e| FmtError::Parse(format!("VTK base64: {e}")))?;
    let nb = l.read(&first, 0)? as usize;
    let hbytes = (3 + nb) * l.word;
    let hend = enc_len(hbytes);
    let header = B64
        .decode(
            text.get(..hend)
                .ok_or_else(|| FmtError::Parse("VTK zlib header cut short".into()))?,
        )
        .map_err(|e| FmtError::Parse(format!("VTK base64: {e}")))?;
    let sizes: Vec<u64> = (0..nb)
        .map(|i| l.read(&header, 3 + i))
        .collect::<Result<_, _>>()?;
    let total: u64 = sizes.iter().sum();
    let body = &text[hend..];
    let data = B64
        .decode(&body[..enc_len(total as usize).min(body.len())])
        .map_err(|e| FmtError::Parse(format!("VTK base64: {e}")))?;
    inflate(&data, &sizes)
}

/// Uncompressed raw: one size word, then the bytes.
fn plain_raw(b: &[u8], l: &Layout) -> Result<Vec<u8>, FmtError> {
    let n = l.read(b, 0)? as usize;
    b.get(l.word..l.word + n)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| FmtError::Parse("VTK appended data cut short".into()))
}

/// Uncompressed base64: size word and bytes encoded together.
fn plain_b64(text: &[u8], l: &Layout) -> Result<Vec<u8>, FmtError> {
    let text: Vec<u8> = text
        .iter()
        .copied()
        .take_while(|c| *c != b'<')
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let enc_len = |bytes: usize| bytes.div_ceil(3) * 4;
    let head = B64
        .decode(
            text.get(..enc_len(l.word))
                .ok_or_else(|| FmtError::Parse("VTK base64 cut short".into()))?,
        )
        .map_err(|e| FmtError::Parse(format!("VTK base64: {e}")))?;
    let n = l.read(&head, 0)? as usize;
    let all = B64
        .decode(&text[..enc_len(l.word + n).min(text.len())])
        .map_err(|e| FmtError::Parse(format!("VTK base64: {e}")))?;
    all.get(l.word..l.word + n)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| FmtError::Parse("VTK base64 data cut short".into()))
}

/// `Some(rewritten file)` when `bytes` is zlib-compressed VTK XML; `None` when nothing needs rewriting.
pub fn decompress(bytes: &[u8]) -> Result<Option<Vec<u8>>, FmtError> {
    let Some(root_at) = find(bytes, b"<VTKFile", 0) else {
        return Ok(None);
    };
    let root_end = find(bytes, b">", root_at)
        .ok_or_else(|| FmtError::Parse("VTKFile tag not closed".into()))?;
    let root = String::from_utf8_lossy(&bytes[root_at..=root_end]).to_string();
    let compressed = match attr(&root, "compressor") {
        // Uncompressed raw appended data (binary bytes inside the XML) is rewritten too: vtkio's XML parser
        // stops on it.
        None if find(bytes, b"encoding=\"raw\"", root_end).is_some() => false,
        None => return Ok(None),
        Some("vtkZLibDataCompressor") => true,
        Some(other) => {
            return Err(FmtError::Unsupported(format!(
                "{other} compression (only zlib is read natively); save uncompressed or zlib"
            )));
        }
    };
    let l = Layout {
        word: if attr(&root, "header_type") == Some("UInt64") {
            8
        } else {
            4
        },
        big: attr(&root, "byte_order") == Some("BigEndian"),
    };
    // Appended data block: after the '_' marker.
    let app = find(bytes, b"<AppendedData", 0);
    let (app_data, app_raw) = match app {
        Some(a) => {
            let tag_end = find(bytes, b">", a)
                .ok_or_else(|| FmtError::Parse("AppendedData tag not closed".into()))?;
            let tag = String::from_utf8_lossy(&bytes[a..=tag_end]).to_string();
            let us = find(bytes, b"_", tag_end)
                .ok_or_else(|| FmtError::Parse("AppendedData without '_' marker".into()))?;
            (Some(us + 1), attr(&tag, "encoding") != Some("base64"))
        }
        None => (None, true),
    };
    let xml_end = app.unwrap_or(bytes.len());
    let xml = std::str::from_utf8(&bytes[..xml_end])
        .map_err(|_| FmtError::Parse("VTK XML is not UTF-8".into()))?;

    let mut out = String::with_capacity(xml.len() * 2);
    out.push_str(&xml[..root_at]);
    let mut new_root = remove_attr(&root, "compressor");
    if attr(&root, "header_type").is_none() {
        // The VTK default is UInt32; say so, readers differ on the default.
        new_root = new_root.replacen("<VTKFile", "<VTKFile header_type=\"UInt32\"", 1);
    }
    out.push_str(&new_root);
    let mut pos = root_end + 1;
    while let Some(rel) = xml[pos..].find("<DataArray") {
        let start = pos + rel;
        out.push_str(&xml[pos..start]);
        let tag_end = start
            + xml[start..]
                .find('>')
                .ok_or_else(|| FmtError::Parse("DataArray tag not closed".into()))?;
        let tag = &xml[start..=tag_end];
        let self_closing = tag.ends_with("/>");
        let (content, after) = if self_closing {
            ("", tag_end + 1)
        } else {
            let close = tag_end
                + xml[tag_end..]
                    .find("</DataArray>")
                    .ok_or_else(|| FmtError::Parse("DataArray not closed".into()))?;
            (&xml[tag_end + 1..close], close + "</DataArray>".len())
        };
        let raw = match attr(tag, "format") {
            Some("binary") if compressed => Some(decode_b64(content.as_bytes(), &l)?),
            Some("binary") => None,
            Some("appended") => {
                let off: usize = attr(tag, "offset")
                    .and_then(|o| o.trim().parse().ok())
                    .ok_or_else(|| FmtError::Parse("appended DataArray without offset".into()))?;
                let base = app_data.ok_or_else(|| {
                    FmtError::Parse("appended DataArray without AppendedData".into())
                })?;
                let at = base + off;
                let data = bytes
                    .get(at..)
                    .ok_or_else(|| FmtError::Parse("appended offset past the file".into()))?;
                Some(match (compressed, app_raw) {
                    (true, true) => decode_raw(data, &l)?,
                    (true, false) => decode_b64(data, &l)?,
                    (false, true) => plain_raw(data, &l)?,
                    (false, false) => plain_b64(data, &l)?,
                })
            }
            _ => None,
        };
        match raw {
            Some(raw) => {
                let open = tag.trim_end_matches("/>").trim_end_matches('>');
                let open = remove_attr(&remove_attr(open, "format"), "offset");
                let mut payload = l.write(raw.len() as u64);
                payload.extend_from_slice(&raw);
                out.push_str(&format!(
                    "{open} format=\"binary\">{}</DataArray>",
                    B64.encode(&payload)
                ));
            }
            None => out.push_str(&xml[start..after]),
        }
        pos = after;
    }
    out.push_str(&xml[pos..]);
    if app.is_some() {
        out.push_str("\n</VTKFile>\n");
    }
    Ok(Some(out.into_bytes()))
}
