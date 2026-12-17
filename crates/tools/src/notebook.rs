//! Jupyter notebooks (`.ipynb`, nbformat 3 and 4) as Markdown: markdown cells as written, code cells fenced in
//! the kernel's language with their execution count, outputs as text capped per output, and image outputs
//! (`image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/svg+xml`) and cell attachments returned as
//! [`Image`]s behind `theuth-image:<index>` placeholders, so base64 never reaches the model.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value;

use crate::doc::{Converted, Image};

/// Characters kept per output (stream, text/plain, traceback, …).
const OUTPUT_CHARS: usize = 4000;
/// Images extracted per notebook.
const MAX_IMAGES: usize = 64;
/// Image MIME types extracted, in preference order.
const IMAGE_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/svg+xml",
];

/// `bytes` (a notebook) as Markdown plus extracted images. Bytes that are not notebook JSON come back as their
/// text under a one-line note, never an error, so a broken notebook can still be read and repaired.
pub(crate) fn convert(bytes: &[u8]) -> Converted {
    let nb: Value = match serde_json::from_slice(bytes) {
        Ok(v @ Value::Object(_)) => v,
        Ok(_) => return raw(bytes, "the JSON is not an object"),
        Err(e) => return raw(bytes, &e.to_string()),
    };
    let mut r = Render {
        md: String::new(),
        images: Vec::new(),
        dropped_images: 0,
    };
    let lang = nb
        .pointer("/metadata/kernelspec/language")
        .or_else(|| nb.pointer("/metadata/language_info/name"))
        .and_then(Value::as_str)
        .unwrap_or("python")
        .to_string();
    let major = nb.get("nbformat").and_then(Value::as_u64).unwrap_or(4);
    let minor = nb
        .get("nbformat_minor")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cells: &[Value] = match nb.get("cells").and_then(Value::as_array) {
        Some(c) => c,
        None => nb
            .pointer("/worksheets/0/cells")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice),
    };
    let kernel = nb
        .pointer("/metadata/kernelspec/display_name")
        .and_then(Value::as_str)
        .unwrap_or(&lang);
    let _ = writeln!(
        r.md,
        "_Jupyter notebook: {} cells, kernel {kernel}, nbformat {major}.{minor}._\n",
        cells.len()
    );
    for cell in cells {
        r.cell(cell, &lang);
    }
    if r.dropped_images > 0 {
        let _ = writeln!(
            r.md,
            "_{} more image outputs not extracted (limit {MAX_IMAGES})._",
            r.dropped_images
        );
    }
    Converted {
        markdown: r.md,
        images: r.images,
    }
}

fn raw(bytes: &[u8], why: &str) -> Converted {
    let markdown = format!(
        "_Not readable as notebook JSON ({why}); the raw text follows._\n\n{}",
        String::from_utf8_lossy(bytes)
    );
    Converted {
        markdown,
        images: Vec::new(),
    }
}

/// A multiline-string field: a string or an array of strings.
fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// `s` without ANSI escape sequences (tracebacks are coloured).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// `s` cut to [`OUTPUT_CHARS`] characters with a note saying how much was dropped.
fn capped(s: &str) -> String {
    let n = s.chars().count();
    if n <= OUTPUT_CHARS {
        return s.to_string();
    }
    let head: String = s.chars().take(OUTPUT_CHARS).collect();
    format!("{head}\n… [{} more characters]", n - OUTPUT_CHARS)
}

/// A backtick fence longer than any run inside `body`.
fn fence(body: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in body.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat((longest + 1).max(3))
}

struct Render {
    md: String,
    images: Vec<Image>,
    dropped_images: usize,
}

impl Render {
    fn block(&mut self, lang: &str, body: &str) {
        let body = body.trim_end_matches('\n');
        let f = fence(body);
        let _ = writeln!(self.md, "{f}{lang}\n{body}\n{f}\n");
    }

    fn image(&mut self, mime: &str, data: &Value, name_hint: &str) -> bool {
        let raw = text(Some(data));
        let bytes = if mime == "image/svg+xml" {
            raw.into_bytes()
        } else {
            let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
            match BASE64.decode(compact) {
                Ok(b) => b,
                Err(_) => return false,
            }
        };
        if bytes.is_empty() {
            return false;
        }
        if self.images.len() >= MAX_IMAGES {
            self.dropped_images += 1;
            return true;
        }
        let idx = self.images.len();
        let ext = match mime {
            "image/jpeg" => "jpg",
            "image/svg+xml" => "svg",
            m => m.trim_start_matches("image/"),
        };
        let name = format!("{name_hint}-{}.{ext}", idx + 1);
        let _ = writeln!(self.md, "![{name}](theuth-image:{idx})\n");
        self.images.push(Image {
            name,
            mime: mime.to_string(),
            bytes,
        });
        true
    }

    fn cell(&mut self, cell: &Value, lang: &str) {
        let kind = cell
            .get("cell_type")
            .and_then(Value::as_str)
            .unwrap_or("code");
        let source = text(cell.get("source").or_else(|| cell.get("input")));
        match kind {
            "markdown" => {
                let _ = writeln!(self.md, "{}\n", source.trim_end());
                if let Some(Value::Object(att)) = cell.get("attachments") {
                    for (name, bundle) in att {
                        if let Some((mime, data)) = IMAGE_MIMES
                            .iter()
                            .find_map(|m| bundle.get(*m).map(|d| (*m, d)))
                        {
                            let hint: String = name
                                .chars()
                                .filter(|c| c.is_ascii_alphanumeric())
                                .take(40)
                                .collect();
                            self.image(
                                mime,
                                data,
                                if hint.is_empty() { "attachment" } else { &hint },
                            );
                        }
                    }
                }
            }
            "heading" => {
                let level = cell
                    .get("level")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 6) as usize;
                let _ = writeln!(self.md, "{} {}\n", "#".repeat(level), source.trim());
            }
            "raw" => self.block("", &source),
            _ => {
                match cell
                    .get("execution_count")
                    .or_else(|| cell.get("prompt_number"))
                    .and_then(Value::as_u64)
                {
                    Some(n) => {
                        let _ = writeln!(self.md, "**In [{n}]:**\n");
                    }
                    None => self.md.push_str("**In [ ]:**\n\n"),
                }
                self.block(lang, &source);
                if let Some(outs) = cell.get("outputs").and_then(Value::as_array)
                    && !outs.is_empty()
                {
                    self.md.push_str("**Out:**\n\n");
                    for o in outs {
                        self.output(o);
                    }
                }
            }
        }
    }

    fn output(&mut self, o: &Value) {
        match o.get("output_type").and_then(Value::as_str).unwrap_or("") {
            "stream" => {
                let name = o
                    .get("name")
                    .or_else(|| o.get("stream"))
                    .and_then(Value::as_str)
                    .unwrap_or("stdout");
                let body = capped(&strip_ansi(&text(o.get("text"))));
                if name == "stderr" {
                    self.md.push_str("_stderr:_\n\n");
                }
                self.block("text", &body);
            }
            "error" | "pyerr" => {
                let tb: Vec<String> = o
                    .get("traceback")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |a| {
                        a.iter().filter_map(Value::as_str).map(strip_ansi).collect()
                    });
                let head = format!(
                    "{}: {}",
                    o.get("ename").and_then(Value::as_str).unwrap_or("Error"),
                    o.get("evalue").and_then(Value::as_str).unwrap_or("")
                );
                let body = if tb.is_empty() { head } else { tb.join("\n") };
                self.md.push_str("_error:_\n\n");
                self.block("text", &capped(&body));
            }
            _ => {
                // execute_result / display_data (v4: `data` bundle; v3: mime keys on the output itself).
                let bundle = o.get("data").unwrap_or(o);
                let v3 = |k: &str| match k {
                    "image/png" => "png",
                    "image/jpeg" => "jpeg",
                    "image/svg+xml" => "svg",
                    "text/plain" => "text",
                    "text/html" => "html",
                    _ => k,
                };
                let get = |k: &str| bundle.get(k).or_else(|| bundle.get(v3(k)));
                if let Some((mime, data)) = IMAGE_MIMES.iter().find_map(|m| get(m).map(|d| (*m, d)))
                    && self.image(mime, data, "output")
                {
                    return;
                }
                if let Some(md) = get("text/markdown") {
                    let _ = writeln!(self.md, "{}\n", capped(&text(Some(md))).trim_end());
                } else if let Some(t) = get("text/plain") {
                    self.block("text", &capped(&strip_ansi(&text(Some(t)))));
                } else if let Some(j) = get("application/json") {
                    let s = serde_json::to_string_pretty(j).unwrap_or_default();
                    self.block("json", &capped(&s));
                } else if let Some(h) = get("text/html") {
                    let _ = writeln!(
                        self.md,
                        "_[HTML output, {} characters, not shown]_\n",
                        text(Some(h)).chars().count()
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    fn nb() -> Value {
        json!({
            "nbformat": 4, "nbformat_minor": 5,
            "metadata": {"kernelspec": {"display_name": "Python 3", "language": "python", "name": "python3"}},
            "cells": [
                {"cell_type": "markdown", "metadata": {}, "source": ["# Pump curve\n", "Fit a quadratic."],
                 "attachments": {"diagram.png": {"image/png": PNG_1X1}}},
                {"cell_type": "code", "execution_count": 3, "metadata": {}, "source": "print('```')\nx = 1",
                 "outputs": [
                    {"output_type": "stream", "name": "stdout", "text": ["```\n"]},
                    {"output_type": "stream", "name": "stderr", "text": "y".repeat(5000)},
                    {"output_type": "display_data", "data": {"image/png": [&PNG_1X1[..20], &PNG_1X1[20..]], "text/plain": "<Figure>"}, "metadata": {}},
                    {"output_type": "execute_result", "execution_count": 3, "data": {"text/plain": "42"}, "metadata": {}},
                    {"output_type": "error", "ename": "ValueError", "evalue": "bad", "traceback": ["\u{1b}[0;31mValueError\u{1b}[0m: bad"]}
                 ]},
                {"cell_type": "code", "execution_count": null, "metadata": {}, "source": [], "outputs": []}
            ]
        })
    }

    #[test]
    fn cells_and_outputs_become_markdown() {
        let c = convert(nb().to_string().as_bytes());
        let md = &c.markdown;
        assert!(
            md.starts_with("_Jupyter notebook: 3 cells, kernel Python 3, nbformat 4.5._"),
            "{md}"
        );
        assert!(md.contains("# Pump curve\nFit a quadratic."));
        assert!(
            md.contains("**In [3]:**\n\n````python\nprint('```')\nx = 1\n````"),
            "{md}"
        );
        assert!(md.contains("_stderr:_"));
        assert!(md.contains("… [1000 more characters]"));
        assert!(md.contains("```text\n42\n```"));
        assert!(md.contains("ValueError: bad") && !md.contains('\u{1b}'));
        assert!(md.contains("**In [ ]:**"));
        assert!(
            !md.contains("<Figure>"),
            "the image wins over its text/plain fallback"
        );
        assert!(!md.contains(PNG_1X1), "base64 never reaches the model");
        assert_eq!(c.images.len(), 2);
        assert!(md.contains("](theuth-image:0)") && md.contains("](theuth-image:1)"));
        assert!(
            c.images
                .iter()
                .all(|i| i.mime == "image/png" && i.bytes.starts_with(b"\x89PNG"))
        );
    }

    #[test]
    fn broken_json_falls_back_to_text() {
        let c = convert(b"{\"cells\": [");
        assert!(c.markdown.starts_with("_Not readable as notebook JSON"));
        assert!(c.markdown.ends_with("{\"cells\": ["));
    }

    #[test]
    fn nbformat3_worksheets_render() {
        let v3 = json!({"nbformat": 3, "nbformat_minor": 0, "metadata": {}, "worksheets": [{"cells": [
            {"cell_type": "heading", "level": 2, "source": "Intro"},
            {"cell_type": "code", "language": "python", "input": "1+1", "prompt_number": 1,
             "outputs": [{"output_type": "pyout", "text": "2", "prompt_number": 1}]}
        ]}]});
        let c = convert(v3.to_string().as_bytes());
        assert!(c.markdown.contains("## Intro"));
        assert!(c.markdown.contains("**In [1]:**\n\n```python\n1+1\n```"));
        assert!(c.markdown.contains("```text\n2\n```"), "{}", c.markdown);
    }
}
