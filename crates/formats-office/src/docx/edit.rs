//! `file_edit` ops on the package XML. Text ops work on the `w:t` nodes of each paragraph, so a match that spans
//! runs is replaced in its first run (keeping that run's `w:rPr`) and cut out of the others.

use std::collections::HashMap;

use formats::FmtError;
use quick_xml::events::Event;
use serde_json::{Value, json};

use super::create::{Build, add_blocks, builtin_styles};
use super::pkg::{Package, rels_entries, rels_name, resolve, set_core_properties, xml_escape};

/// One `<w:t>` node with text.
struct TNode {
    /// Byte offset of `<w:t`.
    tag_start: usize,
    /// Byte range of the escaped content.
    content: (usize, usize),
    text: String,
    para: usize,
}

/// One `<w:p>` element.
struct PNode {
    start: usize,
    end: usize,
    depth: usize,
    in_cell: bool,
}

struct Scan {
    nodes: Vec<TNode>,
    paras: Vec<PNode>,
}

fn scan(xml: &str) -> Result<Scan, FmtError> {
    let mut r = quick_xml::Reader::from_str(xml);
    let mut nodes = Vec::new();
    let mut paras: Vec<PNode> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut cells = 0usize;
    let mut open_t: Option<(usize, usize)> = None;
    loop {
        let before = r.buffer_position() as usize;
        let ev = r
            .read_event()
            .map_err(|e| FmtError::Parse(format!("XML at {before}: {e}")))?;
        let after = r.buffer_position() as usize;
        match ev {
            Event::Start(e) => match e.name().as_ref() {
                "w:p" => {
                    stack.push(paras.len());
                    paras.push(PNode {
                        start: before,
                        end: before,
                        depth: stack.len() - 1,
                        in_cell: cells > 0,
                    });
                }
                "w:t" => open_t = Some((before, after)),
                "w:tc" => cells += 1,
                _ => {}
            },
            Event::End(e) => match e.name().as_ref() {
                "w:p" => {
                    if let Some(i) = stack.pop() {
                        paras[i].end = after;
                    }
                }
                "w:tc" => cells = cells.saturating_sub(1),
                "w:t" => {
                    if let (Some((tag_start, cs)), Some(&para)) = (open_t.take(), stack.last()) {
                        let raw = &xml[cs..before];
                        let text = quick_xml::escape::unescape(raw)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| raw.to_string());
                        nodes.push(TNode {
                            tag_start,
                            content: (cs, before),
                            text,
                            para,
                        });
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(Scan { nodes, paras })
}

fn find_all(hay: &str, needle: &str, match_case: bool) -> Vec<usize> {
    if needle.is_empty() {
        return Vec::new();
    }
    let (h, n) = if match_case {
        (hay.to_string(), needle.to_string())
    } else {
        (hay.to_ascii_lowercase(), needle.to_ascii_lowercase())
    };
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = h[from..].find(&n) {
        out.push(from + i);
        from += i + n.len();
    }
    out
}

/// Replace `find` with `repl` in one XML part; `limit` caps the number of replacements. Returns (new xml, count).
fn replace_in_part(
    xml: &str,
    find: &str,
    repl: &str,
    match_case: bool,
    limit: usize,
) -> Result<(String, usize), FmtError> {
    let sc = scan(xml)?;
    let mut texts: Vec<String> = sc.nodes.iter().map(|n| n.text.clone()).collect();
    let mut changed = vec![false; texts.len()];
    let mut count = 0;
    let mut i = 0;
    while i < sc.nodes.len() && count < limit {
        let p = sc.nodes[i].para;
        let mut j = i;
        while j < sc.nodes.len() && sc.nodes[j].para == p {
            j += 1;
        }
        // Paragraph text and where each node starts in it.
        let mut starts = Vec::with_capacity(j - i);
        let mut lens = Vec::with_capacity(j - i);
        let mut full = String::new();
        for t in &texts[i..j] {
            starts.push(full.len());
            lens.push(t.len());
            full.push_str(t);
        }
        let mut hits = find_all(&full, find, match_case);
        hits.truncate(limit - count);
        count += hits.len();
        // Right to left keeps earlier offsets valid.
        for &h in hits.iter().rev() {
            let end = h + find.len();
            let a = (0..starts.len())
                .find(|&k| starts[k] <= h && h < starts[k] + lens[k])
                .unwrap_or(0);
            let b = (0..starts.len())
                .rev()
                .find(|&k| starts[k] < end)
                .unwrap_or(a)
                .max(a);
            for k in a..=b {
                let t = &texts[i + k];
                let (lo, hi) = (
                    h.saturating_sub(starts[k]).min(t.len()),
                    end.saturating_sub(starts[k]).min(t.len()),
                );
                let new = if k == a {
                    format!("{}{}{}", &t[..lo], repl, &t[hi..])
                } else {
                    t[hi..].to_string()
                };
                texts[i + k] = new;
                changed[i + k] = true;
            }
        }
        i = j;
    }
    if count == 0 {
        return Ok((xml.to_string(), 0));
    }
    let mut out = xml.to_string();
    for (k, n) in sc.nodes.iter().enumerate().rev() {
        if changed[k] {
            out.replace_range(
                n.tag_start..n.content.1,
                &format!("<w:t xml:space=\"preserve\">{}", xml_escape(&texts[k])),
            );
        }
    }
    Ok((out, count))
}

/// Parts text ops touch: the main document, headers, footers, footnotes, endnotes.
fn text_parts(pkg: &Package) -> Vec<String> {
    let mut v = vec![pkg.doc_name()];
    v.extend(pkg.header_footer_parts());
    for n in ["word/footnotes.xml", "word/endnotes.xml"] {
        if pkg.get(n).is_some() {
            v.push(n.to_string());
        }
    }
    v
}

fn replace_everywhere(
    pkg: &mut Package,
    find: &str,
    repl: &str,
    match_case: bool,
    all: bool,
) -> Result<usize, FmtError> {
    let mut total = 0;
    for part in text_parts(pkg) {
        let limit = if all { usize::MAX } else { 1 - total.min(1) };
        if limit == 0 {
            break;
        }
        let xml = pkg.get_str(&part).unwrap_or_default();
        let (new, n) = replace_in_part(&xml, find, repl, match_case, limit)?;
        if n > 0 {
            pkg.set(&part, new.into_bytes());
            total += n;
        }
    }
    Ok(total)
}

fn para_text(sc: &Scan, p: usize) -> String {
    sc.nodes
        .iter()
        .filter(|n| n.para == p)
        .map(|n| n.text.as_str())
        .collect()
}

fn delete_paragraphs(
    pkg: &mut Package,
    containing: &str,
    warnings: &mut Vec<String>,
) -> Result<usize, FmtError> {
    let name = pkg.doc_name();
    let mut xml = pkg.get_str(&name).unwrap_or_default();
    let sc = scan(&xml)?;
    let mut hits: Vec<&PNode> = Vec::new();
    for (i, p) in sc.paras.iter().enumerate() {
        if p.depth == 0 && para_text(&sc, i).contains(containing) {
            hits.push(p);
        }
    }
    let mut n = 0;
    for p in hits.iter().rev() {
        let body = &xml[p.start..p.end];
        if body.contains("<w:sectPr") {
            warnings.push("a matching paragraph carries a section break; kept".into());
            continue;
        }
        // A table cell must keep one paragraph.
        let repl = if p.in_cell { "<w:p/>" } else { "" };
        xml.replace_range(p.start..p.end, repl);
        n += 1;
    }
    if n > 0 {
        pkg.set(&name, xml.into_bytes());
    }
    Ok(n)
}

/// Byte offset of the body-level `<w:sectPr` (or `</w:body>`).
fn body_end(xml: &str) -> Option<usize> {
    let end = xml.rfind("</w:body>")?;
    if let Some(s) = xml[..end].rfind("<w:sectPr")
        && !xml[s..end].contains("</w:p>")
        && !xml[s..end].contains("</w:tbl>")
    {
        return Some(s);
    }
    Some(end)
}

/// Rewrite `attr="old"` values through `map` in one pass.
fn remap_attr(xml: &str, attr: &str, map: &HashMap<String, String>) -> String {
    let pat = format!("{attr}=\"");
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = rest.find(&pat) {
        let vstart = i + pat.len();
        let Some(vlen) = rest[vstart..].find('"') else {
            break;
        };
        let v = &rest[vstart..vstart + vlen];
        out.push_str(&rest[..vstart]);
        out.push_str(map.get(v).map(String::as_str).unwrap_or(v));
        rest = &rest[vstart + vlen..];
    }
    out.push_str(rest);
    out
}

/// Elements `<tag ...>...</tag>` (top level, non-nested) in `xml`.
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag} ");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let s = from + i;
        let Some(e) = xml[s..].find(&close) else {
            break;
        };
        out.push(&xml[s..s + e + close.len()]);
        from = s + e + close.len();
    }
    out
}

fn max_attr(xml: &str, attr: &str) -> usize {
    let pat = format!("{attr}=\"");
    let mut m = 0;
    let mut rest = xml;
    while let Some(i) = rest.find(&pat) {
        let v = &rest[i + pat.len()..];
        let n: String = v.chars().take_while(char::is_ascii_digit).collect();
        m = m.max(n.parse().unwrap_or(0));
        rest = &v[n.len()..];
    }
    m
}

/// Give every `<wp:docPr>` in `frag` an `id` above the largest one in `existing` (Word requires drawing ids to be
/// unique within the document; the scratch build numbers its pictures from 1).
fn renumber_doc_pr(existing: &str, frag: &str) -> String {
    const TAG: &str = "<wp:docPr ";
    let tag_id = |tag: &str| -> Option<(usize, usize)> {
        // (offset of the value, length of the value) of ` id="…"` inside one start tag.
        let end = tag.find('>').unwrap_or(tag.len());
        let i = tag[..end].find(" id=\"")? + " id=\"".len();
        Some((i, tag[i..end].find('"')?))
    };
    let mut next = existing
        .match_indices(TAG)
        .filter_map(|(i, _)| {
            tag_id(&existing[i..])
                .and_then(|(v, n)| existing[i + v..i + v + n].parse::<usize>().ok())
        })
        .max()
        .unwrap_or(0);
    let mut out = String::with_capacity(frag.len());
    let mut rest = frag;
    while let Some(i) = rest.find(TAG) {
        let Some((v, n)) = tag_id(&rest[i..]) else {
            out.push_str(&rest[..i + TAG.len()]);
            rest = &rest[i + TAG.len()..];
            continue;
        };
        next += 1;
        out.push_str(&rest[..i + v]);
        out.push_str(&next.to_string());
        rest = &rest[i + v + n..];
    }
    out.push_str(rest);
    out
}

const REL_NUMBERING: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering";
const REL_STYLES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles";
const CT_NUMBERING: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml";
const CT_STYLES: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml";

/// Build `blocks` with the create builder into a scratch package, then move its body, relationships, media, styles
/// and numbering into `pkg`. Returns the body XML to insert and the number of blocks.
fn blocks_fragment(
    pkg: &mut Package,
    blocks: &[Value],
    warnings: &mut Vec<String>,
) -> Result<String, FmtError> {
    let mut b = Build::default();
    let mut d = docx_rs::Docx::new();
    for st in builtin_styles() {
        d = d.add_style(st);
    }
    let d = add_blocks(d, blocks, &mut b)?;
    warnings.append(&mut b.warnings);
    let mut buf = std::io::Cursor::new(Vec::new());
    d.pack(&mut buf)
        .map_err(|e| FmtError::Other(format!("docx build: {e}")))?;
    let scratch = Package::from_bytes(buf.into_inner())?;
    let sxml = scratch.get_str("word/document.xml").unwrap_or_default();
    let (Some(bs), Some(be)) = (sxml.find("<w:body>"), body_end(&sxml)) else {
        return Err(FmtError::Other("scratch document has no body".into()));
    };
    let mut frag = sxml[bs + "<w:body>".len()..be].to_string();

    let target = pkg.doc_name();
    // Relationships the fragment uses.
    let srels = rels_entries(
        &scratch
            .get_str("word/_rels/document.xml.rels")
            .unwrap_or_default(),
    );
    let mut idmap = HashMap::new();
    let mut media_n = pkg.parts.len();
    for r in srels {
        if !frag.contains(&format!("\"{}\"", r.id)) {
            continue;
        }
        let new_id = if r.external {
            pkg.add_rel(&target, &r.ty, &r.target, true)
        } else if r.ty.ends_with("/image") {
            let src = resolve("word/document.xml", &r.target);
            let Some(bytes) = scratch.get(&src).map(<[u8]>::to_vec) else {
                continue;
            };
            let ext = src.rsplit('.').next().unwrap_or("png").to_ascii_lowercase();
            let name = loop {
                media_n += 1;
                let n = format!("word/media/theuth_{media_n}.{ext}");
                if pkg.get(&n).is_none() {
                    break n;
                }
            };
            pkg.set(&name, bytes);
            pkg.ensure_default_ct(
                &ext,
                if ext == "png" {
                    "image/png"
                } else {
                    "image/jpeg"
                },
            );
            let rel_target = relative_target(&target, &name);
            pkg.add_rel(&target, &r.ty, &rel_target, false)
        } else {
            continue;
        };
        idmap.insert(r.id, new_id);
    }
    frag = remap_attr(&frag, "r:id", &idmap);
    frag = remap_attr(&frag, "r:embed", &idmap);

    // Numbering.
    if frag.contains("<w:numId ") {
        let snum = scratch.get_str("word/numbering.xml").unwrap_or_default();
        let num_part = part_by_rel(pkg, &target, REL_NUMBERING);
        match num_part
            .as_ref()
            .and_then(|p| pkg.get_str(p).map(|x| (p.clone(), x)))
        {
            None => {
                let name = "word/numbering.xml";
                pkg.set(name, snum.into_bytes());
                pkg.ensure_override_ct(name, CT_NUMBERING);
                pkg.add_rel(&target, REL_NUMBERING, "numbering.xml", false);
            }
            Some((name, mut tx)) => {
                let a_off = max_attr(&tx, "w:abstractNumId");
                let n_off = max_attr(&tx, "w:numId");
                let mut amap = HashMap::new();
                let mut nmap = HashMap::new();
                for k in 0..=max_attr(&snum, "w:abstractNumId").max(max_attr(&snum, "w:numId")) {
                    amap.insert(k.to_string(), (k + a_off).to_string());
                    nmap.insert(k.to_string(), (k + n_off).to_string());
                }
                let abs: String = elements(&snum, "w:abstractNum")
                    .iter()
                    .map(|e| remap_attr(e, "w:abstractNumId", &amap))
                    .collect();
                let nums: String = elements(&snum, "w:num")
                    .iter()
                    .map(|e| {
                        let e = remap_attr(e, "w:numId", &nmap);
                        let (head, tail) = e.split_once('>').unwrap_or((&e, ""));
                        format!("{head}>{}", remap_attr(tail, "w:val", &amap))
                    })
                    .collect();
                let at = tx
                    .find("<w:num ")
                    .or_else(|| tx.rfind("</w:numbering>"))
                    .unwrap_or(tx.len());
                tx.insert_str(at, &abs);
                let at = tx.rfind("</w:numbering>").unwrap_or(tx.len());
                tx.insert_str(at, &nums);
                pkg.set(&name, tx.into_bytes());
                // numId values in the fragment.
                let mut out = String::with_capacity(frag.len());
                let mut rest = frag.as_str();
                let pat = "<w:numId w:val=\"";
                while let Some(i) = rest.find(pat) {
                    let v0 = i + pat.len();
                    let vlen = rest[v0..].find('"').unwrap_or(0);
                    out.push_str(&rest[..v0]);
                    let v = &rest[v0..v0 + vlen];
                    out.push_str(nmap.get(v).map(String::as_str).unwrap_or(v));
                    rest = &rest[v0 + vlen..];
                }
                out.push_str(rest);
                frag = out;
            }
        }
    }

    // Styles the fragment refers to.
    let sstyles = scratch.get_str("word/styles.xml").unwrap_or_default();
    let style_part = part_by_rel(pkg, &target, REL_STYLES);
    match style_part
        .as_ref()
        .and_then(|p| pkg.get_str(p).map(|x| (p.clone(), x)))
    {
        None => {
            pkg.set("word/styles.xml", sstyles.into_bytes());
            pkg.ensure_override_ct("word/styles.xml", CT_STYLES);
            pkg.add_rel(&target, REL_STYLES, "styles.xml", false);
        }
        Some((name, mut tx)) => {
            let mut added = false;
            for st in elements(&sstyles, "w:style") {
                let Some(id) = st
                    .split("w:styleId=\"")
                    .nth(1)
                    .and_then(|r| r.split('"').next())
                else {
                    continue;
                };
                let used = frag.contains(&format!("w:val=\"{id}\""));
                if used && !tx.contains(&format!("w:styleId=\"{id}\"")) {
                    let at = tx.rfind("</w:styles>").unwrap_or(tx.len());
                    tx.insert_str(at, st);
                    added = true;
                }
            }
            if added {
                pkg.set(&name, tx.into_bytes());
            }
        }
    }
    Ok(frag)
}

fn part_by_rel(pkg: &Package, source: &str, ty: &str) -> Option<String> {
    rels_entries(&pkg.get_str(&rels_name(source))?)
        .into_iter()
        .find(|r| r.ty == ty)
        .map(|r| resolve(source, &r.target))
}

/// `media/x.png` for `word/document.xml` → `word/media/x.png`.
fn relative_target(source: &str, part: &str) -> String {
    match source.rsplit_once('/') {
        Some((dir, _)) => part
            .strip_prefix(&format!("{dir}/"))
            .map(str::to_string)
            .unwrap_or_else(|| format!("/{part}")),
        None => part.to_string(),
    }
}

fn insert_blocks(
    pkg: &mut Package,
    after: Option<&str>,
    blocks: &[Value],
    warnings: &mut Vec<String>,
) -> Result<usize, FmtError> {
    let name = pkg.doc_name();
    let xml = pkg.get_str(&name).unwrap_or_default();
    let at = match after {
        None => body_end(&xml).ok_or_else(|| FmtError::Parse("document has no w:body".into()))?,
        Some(find) => {
            let sc = scan(&xml)?;
            let hit = (0..sc.paras.len())
                .find(|&i| sc.paras[i].depth == 0 && para_text(&sc, i).contains(find));
            match hit {
                Some(i) => sc.paras[i].end,
                None => return Ok(0),
            }
        }
    };
    let frag = blocks_fragment(pkg, blocks, warnings)?;
    let mut xml = pkg.get_str(&name).unwrap_or_default();
    let frag = renumber_doc_pr(&xml, &frag);
    xml.insert_str(at, &frag);
    pkg.set(&name, xml.into_bytes());
    Ok(blocks.len())
}

fn str_arg(op: &Value, k: &str, i: usize) -> Result<String, FmtError> {
    op.get(k)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| FmtError::Args(format!("ops[{i}] needs string `{k}`")))
}

/// Apply `ops` to `pkg` in order. Returns the per-op summary and warnings.
pub(crate) fn apply(
    pkg: &mut Package,
    ops: &[Value],
    strict: bool,
) -> Result<(Vec<Value>, Vec<String>), FmtError> {
    let mut summary = Vec::new();
    let mut warnings = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let name = op
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| FmtError::Args(format!("ops[{i}] needs `op`")))?;
        let count = match name {
            "replace" => {
                let find = str_arg(op, "find", i)?;
                if find.is_empty() {
                    return Err(FmtError::Args(format!("ops[{i}].find is empty")));
                }
                let repl = op.get("replace").and_then(Value::as_str).unwrap_or("");
                let all = op.get("all").and_then(Value::as_bool).unwrap_or(true);
                let mc = op
                    .get("match_case")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                replace_everywhere(pkg, &find, repl, mc, all)?
            }
            "fill" => {
                let vals = op
                    .get("values")
                    .and_then(Value::as_object)
                    .ok_or_else(|| FmtError::Args(format!("ops[{i}] needs object `values`")))?;
                let mut n = 0;
                for (k, v) in vals {
                    let v = v
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string());
                    let c = replace_everywhere(pkg, &format!("{{{{{k}}}}}"), &v, true, true)?;
                    if c == 0 {
                        warnings.push(format!("ops[{i}] fill: no {{{{{k}}}}} placeholder"));
                    }
                    n += c;
                }
                n
            }
            "append" | "insert_after" => {
                let blocks = op
                    .get("blocks")
                    .and_then(Value::as_array)
                    .ok_or_else(|| FmtError::Args(format!("ops[{i}] needs array `blocks`")))?;
                let after = if name == "insert_after" {
                    Some(str_arg(op, "find", i)?)
                } else {
                    None
                };
                insert_blocks(pkg, after.as_deref(), blocks, &mut warnings)?
            }
            "delete_paragraphs" => {
                let c = str_arg(op, "containing", i)?;
                if c.is_empty() {
                    return Err(FmtError::Args(format!("ops[{i}].containing is empty")));
                }
                delete_paragraphs(pkg, &c, &mut warnings)?
            }
            "set_properties" => {
                let mut f = Vec::new();
                for (k, el) in [
                    ("title", "dc:title"),
                    ("author", "dc:creator"),
                    ("subject", "dc:subject"),
                    ("keywords", "cp:keywords"),
                    ("description", "dc:description"),
                ] {
                    if let Some(v) = op.get(k).and_then(Value::as_str) {
                        f.push((el, v.to_string()));
                    }
                }
                set_core_properties(pkg, &f).len()
            }
            other => {
                return Err(FmtError::Args(format!(
                    "ops[{i}]: unknown op `{other}` (replace, fill, append, insert_after, delete_paragraphs, set_properties)"
                )));
            }
        };
        if count == 0 {
            let msg = format!("ops[{i}] {name} matched nothing");
            if strict {
                return Err(FmtError::Args(msg));
            }
            warnings.push(msg);
        }
        summary.push(json!({"op": name, "count": count}));
    }
    Ok((summary, warnings))
}

/// JSON Schema of `edit` args.
pub(crate) fn schema() -> Value {
    json!({"type": "object", "required": ["ops"], "properties": {
        "ops": {"type": "array", "description": "applied in order; all-or-nothing", "items": {"oneOf": [
            {"type": "object", "properties": {"op": {"const": "replace"}, "find": {"type": "string"}, "replace": {"type": "string"},
                "all": {"type": "boolean", "default": true}, "match_case": {"type": "boolean", "default": true}},
             "required": ["op", "find", "replace"], "description": "text replace in body, tables, headers, footers; matches split across runs keep the first run's formatting"},
            {"type": "object", "properties": {"op": {"const": "fill"}, "values": {"type": "object"}}, "required": ["op", "values"],
             "description": "replace {{name}} placeholders"},
            {"type": "object", "properties": {"op": {"const": "append"}, "blocks": {"type": "array", "description": "office_create docx blocks"}}, "required": ["op", "blocks"]},
            {"type": "object", "properties": {"op": {"const": "insert_after"}, "find": {"type": "string", "description": "text of the paragraph to insert after"},
                "blocks": {"type": "array"}}, "required": ["op", "find", "blocks"]},
            {"type": "object", "properties": {"op": {"const": "delete_paragraphs"}, "containing": {"type": "string"}}, "required": ["op", "containing"]},
            {"type": "object", "properties": {"op": {"const": "set_properties"}, "title": {"type": "string"}, "author": {"type": "string"},
                "subject": {"type": "string"}, "keywords": {"type": "string"}, "description": {"type": "string"}}, "required": ["op"]}
        ]}},
        "strict": {"type": "boolean", "default": false, "description": "an op matching nothing is an error"},
        "out": {"type": "string", "description": "output path (default <stem>.edited.<ext> next to the input)"},
        "in_place": {"type": "boolean"}
    }})
}
