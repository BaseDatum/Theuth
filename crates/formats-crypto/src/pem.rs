//! PEM (RFC 7468) blocks: label, RFC 1421 headers (legacy encrypted keys), decoded body. Text outside the blocks is
//! ignored (openssl's "Bag Attributes", comments).

use base64::Engine;

pub struct Block {
    pub label: String,
    /// `Proc-Type`, `DEK-Info`, … (legacy OpenSSL encrypted keys).
    pub headers: Vec<(String, String)>,
    pub der: Vec<u8>,
    /// 1-based line of the BEGIN marker.
    pub line: usize,
}

/// Whether `text` contains a PEM BEGIN marker; returns the first label.
pub fn first_label(head: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(head);
    let i = s.find("-----BEGIN ")?;
    let rest = &s[i + 11..];
    let end = rest.find("-----")?;
    let label = &rest[..end];
    (label.len() < 64 && !label.contains('\n')).then(|| label.to_string())
}

/// All PEM blocks; blocks with a bad body are reported as errors with their line.
pub fn parse(text: &str, max_blocks: usize) -> (Vec<Block>, Vec<String>) {
    let mut blocks = Vec::new();
    let mut errors = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((n, line)) = lines.next() {
        let line = line.trim();
        let Some(label) = line
            .strip_prefix("-----BEGIN ")
            .and_then(|r| r.strip_suffix("-----"))
        else {
            continue;
        };
        if blocks.len() >= max_blocks {
            errors.push(format!(
                "more than {max_blocks} PEM blocks; the rest were skipped"
            ));
            break;
        }
        let end = format!("-----END {label}-----");
        let mut headers = Vec::new();
        let mut body = String::new();
        let mut closed = false;
        let mut in_headers = true;
        for (_, l) in lines.by_ref() {
            let l = l.trim();
            if l == end {
                closed = true;
                break;
            }
            if in_headers {
                if let Some((k, v)) = l.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                    continue;
                }
                in_headers = false;
                if l.is_empty() {
                    continue;
                }
            }
            body.push_str(l);
        }
        if !closed {
            errors.push(format!("line {}: BEGIN {label} has no END marker", n + 1));
            break;
        }
        match base64::engine::general_purpose::STANDARD.decode(body.as_bytes()) {
            Ok(der) => blocks.push(Block {
                label: label.to_string(),
                headers,
                der,
                line: n + 1,
            }),
            Err(e) => errors.push(format!("line {}: {label}: bad base64 ({e})", n + 1)),
        }
    }
    (blocks, errors)
}

/// PEM-encode `der` under `label`.
pub fn encode(label: &str, der: &[u8]) -> String {
    let b = base64::engine::general_purpose::STANDARD.encode(der);
    let mut s = format!("-----BEGIN {label}-----\n");
    for chunk in b.as_bytes().chunks(64) {
        s.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        s.push('\n');
    }
    s.push_str(&format!("-----END {label}-----\n"));
    s
}
