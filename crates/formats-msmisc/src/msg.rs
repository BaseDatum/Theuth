//! Outlook .msg (MS-OXMSG, an OLE compound file) through `msg_parser`: inspect, query, convert to eml/md/txt/json
//! with the attachments written next to the converted file.

use crate::{OLE_MAGIC, arg_str, guarded, stem, write_json};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use msg_parser::{Attachment, Outlook, Person};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::Path;

/// Outlook message (.msg).
pub struct Msg;

static INFO: FormatInfo = FormatInfo {
    id: "msg",
    name: "Outlook message (.msg)",
    family: "office",
    extensions: &["msg"],
    used_for: "Outlook e-mail saved as .msg: headers, recipients, bodies, attachments; convert to .eml/Markdown/text/JSON",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["eml", "md", "txt", "json"],
};

/// Fields `query` accepts.
const FIELDS: &[&str] = &[
    "subject",
    "from",
    "to",
    "cc",
    "bcc",
    "date",
    "message_class",
    "importance",
    "sensitivity",
    "headers",
    "body",
    "html",
    "attachments",
    "named_properties",
];

fn open(path: &Path) -> Result<Outlook, FmtError> {
    let bytes = std::fs::read(path)?;
    if !bytes.starts_with(&OLE_MAGIC) {
        return Err(FmtError::Parse(
            "not an Outlook .msg: no OLE compound-file signature".into(),
        ));
    }
    guarded("msg", || {
        Outlook::from_slice(&bytes).map_err(|e| FmtError::Parse(format!("msg: {e}")))
    })
}

fn person(p: &Person) -> Value {
    json!({"name": p.name.to_string(), "email": p.email.to_string()})
}

fn people(v: &[Person]) -> Value {
    Value::Array(v.iter().map(person).collect())
}

/// "Name <email>", or whichever part exists.
fn addr(p: &Person) -> String {
    let (n, e) = (p.name.trim(), p.email.trim());
    match (n.is_empty(), e.is_empty()) {
        (false, false) if n != e => format!("{n} <{e}>"),
        (_, false) => e.to_string(),
        _ => n.to_string(),
    }
}

fn addrs(v: &[Person]) -> String {
    v.iter()
        .map(addr)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The message date (submit time, else delivery, else creation), ISO 8601 as msg_parser gives it.
fn date(m: &Outlook) -> &str {
    [
        &m.client_submit_time,
        &m.message_delivery_time,
        &m.creation_time,
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .map_or("", String::as_str)
}

/// The attachment's file name: long name, short name, display name, else `attachment-<n>`.
fn att_name(a: &Attachment, i: usize) -> String {
    let base = [&a.long_file_name, &a.file_name, &a.display_name]
        .into_iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("attachment-{}", i + 1));
    if a.is_embedded_message() && !base.to_ascii_lowercase().ends_with(".msg") {
        format!("{base}.msg")
    } else {
        base
    }
}

fn att_mime(a: &Attachment, name: &str) -> String {
    if !a.mime_tag.trim().is_empty() {
        return a.mime_tag.trim().to_string();
    }
    if a.is_embedded_message() {
        return "application/vnd.ms-outlook".into();
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" => "text/plain",
        "htm" | "html" => "text/html",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
    .into()
}

/// The plain-text body: the text body, else the HTML (or RTF-derived HTML) with tags stripped.
fn plain_body(m: &Outlook) -> String {
    if !m.body.trim().is_empty() {
        return m.body.replace("\r\n", "\n");
    }
    html_body(m).map(|h| strip_html(&h)).unwrap_or_default()
}

/// The HTML body, else HTML recovered from the compressed RTF body.
fn html_body(m: &Outlook) -> Option<String> {
    if !m.html.trim().is_empty() {
        return Some(m.html.clone());
    }
    if m.rtf_compressed.is_empty() {
        return None;
    }
    guarded("msg rtf", || Ok(m.html_from_rtf()))
        .ok()
        .flatten()
        .filter(|h| !h.trim().is_empty())
}

/// Crude HTML → text: drop tags, `<script>`/`<style>` bodies, decode the common entities, squeeze blank lines.
pub(crate) fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let b = html.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            let rest = &lower[i..];
            let skip_to = if rest.starts_with("<script") {
                rest.find("</script>").map(|p| p + 9)
            } else if rest.starts_with("<style") {
                rest.find("</style>").map(|p| p + 8)
            } else {
                None
            };
            if let Some(n) = skip_to {
                i += n;
                continue;
            }
            let end = rest.find('>').map_or(b.len(), |p| i + p + 1);
            let tag = &lower[i..end];
            if ["<br", "<p", "</p", "<div", "</div", "<tr", "<li", "<h"]
                .iter()
                .any(|t| tag.starts_with(t))
            {
                out.push('\n');
            }
            i = end;
        } else {
            let next = lower[i..].find('<').map_or(b.len(), |p| i + p);
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
        .replace('\r', "");
    let mut text = String::new();
    let mut blank = 0;
    for line in out.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(line);
        text.push('\n');
    }
    text.trim().to_string()
}

fn body_kinds(m: &Outlook) -> Vec<&'static str> {
    let mut k = Vec::new();
    if !m.body.trim().is_empty() {
        k.push("plain");
    }
    if !m.html.trim().is_empty() {
        k.push("html");
    }
    if !m.rtf_compressed.is_empty() {
        k.push("rtf");
    }
    k
}

fn attachments_json(m: &Outlook) -> Value {
    Value::Array(
        m.attachments
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let name = att_name(a, i);
                json!({
                    "name": name,
                    "size": a.payload_bytes.len(),
                    "mime": att_mime(a, &name),
                    "content_id": a.content_id,
                    "embedded_message": a.is_embedded_message(),
                    "attach_method": a.attach_method,
                })
            })
            .collect(),
    )
}

fn headers_json(m: &Outlook) -> Value {
    json!({
        "content_type": m.headers.content_type,
        "date": m.headers.date,
        "message_id": m.headers.message_id,
        "reply_to": m.headers.reply_to,
        "raw": m.headers.raw,
    })
}

/// Every field as JSON; text fields capped by `ctx` when `cap` is set (returns whether anything was cut).
fn full_json(ctx: &Ctx, m: &Outlook, cap: bool) -> (Value, bool) {
    let mut cut = false;
    let mut c = |s: String| {
        let mut s = s;
        if cap {
            cut |= ctx.cap_text(&mut s);
        }
        s
    };
    let body = c(plain_body(m));
    let html = c(html_body(m).unwrap_or_default());
    let raw = c(m.headers.raw.clone());
    let mut headers = headers_json(m);
    headers["raw"] = Value::String(raw);
    let named: serde_json::Map<String, Value> = m
        .named_properties
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let v = json!({
        "subject": m.subject,
        "from": person(&m.sender),
        "to": people(&m.to),
        "cc": people(&m.cc),
        "bcc": people(&m.bcc),
        "date": date(m),
        "client_submit_time": m.client_submit_time,
        "message_delivery_time": m.message_delivery_time,
        "message_class": m.message_class,
        "importance": m.importance,
        "sensitivity": m.sensitivity,
        "headers": headers,
        "body_kinds": body_kinds(m),
        "body": body,
        "html": html,
        "attachments": attachments_json(m),
        "named_properties": named,
    });
    (v, cut)
}

impl Format for Msg {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(&OLE_MAGIC) {
            return 0;
        }
        if crate::ext_of_is(path, "msg") {
            return 60;
        }
        // "__substg1.0_" in UTF-16LE: the property streams of a .msg, when its directory sits in the first 8 KiB.
        let needle: Vec<u8> = "__substg1.0_"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        if head.windows(needle.len()).any(|w| w == needle.as_slice()) {
            50
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "field": {"type": "string", "enum": FIELDS,
                          "description": "One field; omit for every field (bodies capped)"}}}),
            Op::Convert => json!({"type": "object", "properties": {
                "attachments": {"type": "boolean", "default": true,
                                "description": "Also write each attachment into the output directory"}}}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let m = open(path)?;
        let mut raw = m.headers.raw.clone();
        let truncated = ctx.cap_text(&mut raw);
        let mut headers = headers_json(&m);
        headers["raw"] = Value::String(raw);
        let summary = json!({
            "subject": m.subject,
            "from": person(&m.sender),
            "to": people(&m.to),
            "cc": people(&m.cc),
            "bcc": people(&m.bcc),
            "date": date(&m),
            "message_class": m.message_class,
            "importance": m.importance,
            "sensitivity": m.sensitivity,
            "headers": headers,
            "body_kinds": body_kinds(&m),
            "body_chars": plain_body(&m).chars().count(),
            "attachments": attachments_json(&m),
        });
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = open(path)?;
        let (all, truncated) = full_json(ctx, &m, true);
        let Some(field) = arg_str(args, "field") else {
            return Ok(OpResult {
                summary: all,
                outputs: vec![],
                truncated,
            });
        };
        let field = field.to_ascii_lowercase();
        if !FIELDS.contains(&field.as_str()) {
            return Err(FmtError::Args(format!(
                "unknown field `{field}`; one of {}",
                FIELDS.join(", ")
            )));
        }
        let value = all.get(&field).cloned().unwrap_or(Value::Null);
        Ok(OpResult {
            summary: json!({"field": field, "value": value}),
            outputs: vec![],
            truncated,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let m = open(path)?;
        let to = to.trim().trim_start_matches('.').to_ascii_lowercase();
        let st = stem(path);
        let out = match to.as_str() {
            "eml" => {
                let p = ctx.out_path(&st, "eml");
                std::fs::write(&p, to_eml(&m))?;
                p
            }
            "md" => {
                let p = ctx.out_path(&st, "md");
                std::fs::write(&p, to_md(&m))?;
                p
            }
            "txt" => {
                let p = ctx.out_path(&st, "txt");
                std::fs::write(&p, to_txt(&m))?;
                p
            }
            "json" => {
                let p = ctx.out_path(&st, "json");
                write_json(&full_json(ctx, &m, false).0, &p)?;
                p
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "msg converts to eml, md, txt, json; not `{other}`"
                )));
            }
        };
        let mut outputs = vec![Output::file(&out)];
        let mut written = Vec::new();
        if args.get("attachments").and_then(Value::as_bool) != Some(false) {
            for (i, a) in m.attachments.iter().enumerate() {
                if a.payload_bytes.is_empty() {
                    continue;
                }
                let name = att_name(a, i);
                let (s, e) = name.rsplit_once('.').unwrap_or((name.as_str(), ""));
                let p = ctx.out_path(s, e);
                std::fs::write(&p, &a.payload_bytes)?;
                written.push(p.display().to_string());
                outputs.push(Output::file(&p).with_role("attachment"));
            }
        }
        let summary = json!({
            "to": to,
            "path": out.display().to_string(),
            "subject": m.subject,
            "attachments_written": written,
        });
        Ok(OpResult {
            summary,
            outputs,
            truncated: false,
        })
    }
}

/// Markdown: a title, a header table, the body, the attachment list.
fn to_md(m: &Outlook) -> String {
    let mut s = String::new();
    let subject = if m.subject.trim().is_empty() {
        "(no subject)"
    } else {
        m.subject.trim()
    };
    let _ = writeln!(s, "# {subject}\n");
    let _ = writeln!(s, "| Field | Value |\n|---|---|");
    let esc = |v: String| v.replace('|', "\\|");
    for (k, v) in [
        ("From", addr(&m.sender)),
        ("To", addrs(&m.to)),
        ("Cc", addrs(&m.cc)),
        ("Bcc", addrs(&m.bcc)),
        ("Date", date(m).to_string()),
    ] {
        if !v.is_empty() {
            let _ = writeln!(s, "| {k} | {} |", esc(v));
        }
    }
    let _ = writeln!(s, "\n{}\n", plain_body(m));
    if !m.attachments.is_empty() {
        let _ = writeln!(s, "## Attachments\n");
        for (i, a) in m.attachments.iter().enumerate() {
            let _ = writeln!(s, "- {} ({} bytes)", att_name(a, i), a.payload_bytes.len());
        }
    }
    s
}

/// Plain text: header lines, a blank line, the body, the attachment list.
fn to_txt(m: &Outlook) -> String {
    let mut s = String::new();
    for (k, v) in [
        ("From", addr(&m.sender)),
        ("To", addrs(&m.to)),
        ("Cc", addrs(&m.cc)),
        ("Bcc", addrs(&m.bcc)),
        ("Date", date(m).to_string()),
        ("Subject", m.subject.clone()),
    ] {
        if !v.is_empty() {
            let _ = writeln!(s, "{k}: {v}");
        }
    }
    let _ = writeln!(s, "\n{}", plain_body(m));
    if !m.attachments.is_empty() {
        let _ = writeln!(s, "\nAttachments:");
        for (i, a) in m.attachments.iter().enumerate() {
            let _ = writeln!(s, "  {} ({} bytes)", att_name(a, i), a.payload_bytes.len());
        }
    }
    s
}

// ---------------------------------------------------------------- RFC 5322 / MIME

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Base64 in 76-column CRLF lines (RFC 2045).
fn base64_lines(data: &[u8]) -> String {
    let b = base64(data);
    let mut out = String::with_capacity(b.len() + b.len() / 38);
    for chunk in b.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

/// A header value: ASCII as is (control characters dropped), else an RFC 2047 UTF-8 encoded-word.
fn header_text(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.is_ascii() {
        s
    } else {
        format!("=?UTF-8?B?{}?=", base64(s.as_bytes()))
    }
}

/// An address header: display names that are not ASCII become encoded-words, addresses stay as they are.
/// Exchange-internal X.500 DNs (`/O=…/CN=…`, no `@`) are not RFC 5322 addresses: the display name alone stands in.
fn header_addr(p: &Person) -> String {
    let (n, e) = (p.name.trim(), p.email.trim());
    let e = if e.contains('@') && e.is_ascii() {
        e
    } else {
        ""
    };
    let n = if n.is_empty() && e.is_empty() {
        p.email.trim()
    } else {
        n
    };
    let quoted = |n: &str| {
        let n: String = n.chars().filter(|c| !c.is_control()).collect();
        if n.is_ascii() {
            format!("\"{}\"", n.replace(['"', '\\'], ""))
        } else {
            header_text(&n)
        }
    };
    match (n.is_empty(), e.is_empty()) {
        (true, true) => String::new(),
        (false, true) => quoted(n),
        (true, false) => e.to_string(),
        (false, false) if n == e => e.to_string(),
        (false, false) => format!("{} <{e}>", quoted(n)),
    }
}

/// ISO 8601 `YYYY-MM-DDThh:mm:ss…` → RFC 5322 `Thu, 17 Dec 2026 10:00:00 +0000`.
fn rfc5322_date(iso: &str) -> Option<String> {
    let n = |r: std::ops::Range<usize>| iso.get(r).and_then(|s| s.parse::<i64>().ok());
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, s) = (
        n(11..13).unwrap_or(0),
        n(14..16).unwrap_or(0),
        n(17..19).unwrap_or(0),
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from civil (Howard Hinnant), then the weekday of 1970-01-01 (a Thursday).
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let mon = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(mo - 1) as usize];
    Some(format!(
        "{wd}, {d:02} {mon} {y:04} {h:02}:{mi:02}:{s:02} +0000"
    ))
}

/// The message as RFC 5322 text: multipart/mixed when it has attachments, the bodies as multipart/alternative.
pub fn to_eml(m: &Outlook) -> String {
    let mut s = String::new();
    let mut h = |k: &str, v: String| {
        if !v.is_empty() {
            let _ = write!(s, "{k}: {v}\r\n");
        }
    };
    h("From", header_addr(&m.sender));
    h(
        "To",
        m.to.iter().map(header_addr).collect::<Vec<_>>().join(", "),
    );
    h(
        "Cc",
        m.cc.iter().map(header_addr).collect::<Vec<_>>().join(", "),
    );
    h(
        "Bcc",
        m.bcc.iter().map(header_addr).collect::<Vec<_>>().join(", "),
    );
    h("Subject", header_text(&m.subject));
    let date = if !m.headers.date.trim().is_empty() {
        header_text(m.headers.date.trim())
    } else {
        rfc5322_date(date(m)).unwrap_or_default()
    };
    h("Date", date);
    h("Message-ID", header_text(m.headers.message_id.trim()));
    h("Reply-To", header_text(m.headers.reply_to.trim()));
    h("MIME-Version", "1.0".into());
    h("X-MS-Message-Class", header_text(&m.message_class));

    let plain = plain_body(m);
    let html = html_body(m);
    let text_part = |ct: &str, body: &str| {
        format!(
            "Content-Type: {ct}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
            base64_lines(body.as_bytes())
        )
    };
    let body_part = match &html {
        Some(html) => {
            let b = "=_theuth_alt";
            format!(
                "Content-Type: multipart/alternative; boundary=\"{b}\"\r\n\r\n--{b}\r\n{}\r\n--{b}\r\n{}\r\n--{b}--\r\n",
                text_part("text/plain", &plain),
                text_part("text/html", html)
            )
        }
        None => text_part("text/plain", &plain),
    };
    let atts: Vec<(usize, &Attachment)> = m
        .attachments
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.payload_bytes.is_empty())
        .collect();
    if atts.is_empty() {
        s.push_str(&body_part);
        return s;
    }
    let b = "=_theuth_mixed";
    let _ = write!(
        s,
        "Content-Type: multipart/mixed; boundary=\"{b}\"\r\n\r\nThis is a multi-part message in MIME format.\r\n"
    );
    let _ = write!(s, "--{b}\r\n{body_part}\r\n");
    for (i, a) in atts {
        let name = att_name(a, i);
        let mime = if a.is_embedded_message() {
            "application/vnd.ms-outlook".to_string()
        } else {
            att_mime(a, &name)
        };
        let fname = header_text(&name).replace('"', "");
        let disp = if a.content_id.trim().is_empty() {
            "attachment"
        } else {
            "inline"
        };
        let _ = write!(s, "--{b}\r\nContent-Type: {mime}; name=\"{fname}\"\r\n");
        let _ = write!(s, "Content-Disposition: {disp}; filename=\"{fname}\"\r\n");
        if !a.content_id.trim().is_empty() {
            let _ = write!(s, "Content-ID: <{}>\r\n", header_text(a.content_id.trim()));
        }
        let _ = write!(
            s,
            "Content-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            base64_lines(&a.payload_bytes)
        );
    }
    let _ = write!(s, "--{b}--\r\n");
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_and_dates() {
        assert_eq!(super::base64(b"Man"), "TWFu");
        assert_eq!(super::base64(b"Ma"), "TWE=");
        assert_eq!(super::base64(b"M"), "TQ==");
        assert_eq!(
            super::rfc5322_date("2026-12-17T10:00:00Z").unwrap(),
            "Thu, 17 Dec 2026 10:00:00 +0000"
        );
        assert_eq!(
            super::rfc5322_date("2000-02-29T01:02:03").unwrap(),
            "Tue, 29 Feb 2000 01:02:03 +0000"
        );
        assert!(super::rfc5322_date("garbage").is_none());
    }

    #[test]
    fn html_to_text() {
        let t = super::strip_html(
            "<html><style>p{}</style><p>Hello&nbsp;<b>you</b></p><br>x &amp; y</html>",
        );
        assert_eq!(t, "Hello you\n\nx & y");
    }
}
