//! iCalendar (`.ics`, RFC 5545) and vCard (`.vcf`, RFC 6350 / 2426) as tables: events, to-dos and contacts.
//!
//! A content-line reader (unfolding, parameters with quoted values, text unescaping, `BEGIN`/`END` nesting) is
//! enough for display tables and keeps every property's text exactly as written; recurrence is shown as the RRULE
//! text, not expanded. Inline photos and attachments are reported by size, never printed.

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry, TextUnit};
use serde_json::{Map, Value, json};

use crate::{arg_usize, clip, read_capped};

static ICS: FormatInfo = FormatInfo {
    id: "ics",
    name: "iCalendar",
    family: "pim",
    extensions: &["ics", "ical", "icalendar", "ifb"],
    used_for: "calendar files and feeds: events (start, end, location, organizer, attendees, RRULE), to-dos; filter by date or text, CSV",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["csv", "json"],
};
static VCF: FormatInfo = FormatInfo {
    id: "vcf",
    name: "vCard",
    family: "pim",
    extensions: &["vcf", "vcard"],
    used_for: "address books: contacts (name, org, emails, phones, addresses, birthday); filter by text, CSV",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["csv", "json"],
};

/// Largest file read.
const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Longest cell text in a summary.
const CELL: usize = 400;
/// CSV column order: event / to-do fields, then contact fields.
const COLUMNS: &[&str] = &[
    "summary",
    "start",
    "end",
    "duration",
    "location",
    "status",
    "organizer",
    "attendees",
    "rrule",
    "recurrence_id",
    "priority",
    "completed",
    "categories",
    "alarms",
    "name",
    "structured_name",
    "org",
    "title",
    "emails",
    "phones",
    "addresses",
    "birthday",
    "url",
    "note",
    "photo",
    "uid",
    "version",
    "description",
];

pub(crate) fn register(reg: &mut Registry) {
    reg.add(Box::new(Pim(Kind::Ics)));
    reg.add(Box::new(Pim(Kind::Vcf)));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ics,
    Vcf,
}

struct Pim(Kind);

/// One content line.
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

/// A component with its own properties and children.
struct Comp {
    name: String,
    props: Vec<Prop>,
    children: Vec<Comp>,
}

impl Comp {
    fn get(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }
    fn all(&self, name: &str) -> impl Iterator<Item = &Prop> {
        self.props.iter().filter(move |p| p.name == name)
    }
    fn text(&self, name: &str) -> Option<String> {
        self.get(name).map(|p| unescape(&p.value))
    }
}

/// Unfold continuation lines (CRLF/LF followed by a space or tab).
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match line.as_bytes().first() {
            Some(b' ' | b'\t') if !out.is_empty() => out
                .last_mut()
                .unwrap_or_else(|| unreachable!())
                .push_str(&line[1..]),
            _ if line.is_empty() => {}
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// `NAME;P=V;Q="a:b":value` → `Prop` (a vCard group prefix `item1.` is dropped from the name).
fn content_line(line: &str) -> Option<Prop> {
    let mut quoted = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut parts = Vec::new();
    let mut cur = String::new();
    quoted = false;
    for c in head.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    let mut it = parts.into_iter();
    let name = it.next()?.to_ascii_uppercase();
    let name = name.rsplit('.').next().unwrap_or(&name).to_string();
    let params = it
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.to_ascii_uppercase(), v.to_string()),
            None => (p.to_ascii_uppercase(), String::new()), // vCard 2.1 bare type: TEL;CELL:…
        })
        .collect();
    Some(Prop {
        name,
        params,
        value: value.to_string(),
    })
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// Every top-level component (`VCALENDAR`s or `VCARD`s).
fn parse(ctx: &Ctx, text: &str) -> Result<Vec<Comp>, FmtError> {
    let mut roots = Vec::new();
    let mut stack: Vec<Comp> = Vec::new();
    for (n, line) in unfold(text).iter().enumerate() {
        if n % 4096 == 0 {
            ctx.check_deadline()?;
        }
        let Some(p) = content_line(line) else {
            continue;
        };
        match p.name.as_str() {
            "BEGIN" => {
                if stack.len() >= 32 {
                    return Err(FmtError::Parse("components nested deeper than 32".into()));
                }
                stack.push(Comp {
                    name: p.value.trim().to_ascii_uppercase(),
                    props: Vec::new(),
                    children: Vec::new(),
                });
            }
            "END" => {
                let Some(done) = stack.pop() else { continue };
                match stack.last_mut() {
                    Some(parent) => parent.children.push(done),
                    None => roots.push(done),
                }
            }
            _ => {
                if let Some(c) = stack.last_mut() {
                    c.props.push(p);
                }
            }
        }
    }
    // An unterminated component still shows.
    while let Some(done) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.children.push(done),
            None => roots.push(done),
        }
    }
    Ok(roots)
}

fn walk<'a>(c: &'a Comp, name: &str, out: &mut Vec<&'a Comp>) {
    if c.name == name {
        out.push(c);
    }
    for ch in &c.children {
        walk(ch, name, out);
    }
}

fn find<'a>(roots: &'a [Comp], name: &str) -> Vec<&'a Comp> {
    let mut out = Vec::new();
    for r in roots {
        walk(r, name, &mut out);
    }
    out
}

/// One `NAME: value` line per property (unescaped; inline binary values reported by size).
fn prop_lines(c: &Comp) -> String {
    let mut out = String::new();
    for p in &c.props {
        if !out.is_empty() {
            out.push('\n');
        }
        let binary = p
            .param("ENCODING")
            .is_some_and(|e| e.eq_ignore_ascii_case("b") || e.eq_ignore_ascii_case("base64"))
            || p.param("VALUE")
                .is_some_and(|v| v.eq_ignore_ascii_case("binary"))
            || p.value.starts_with("data:");
        let v = if binary {
            format!("<inline data, {} bytes>", p.value.len())
        } else {
            unescape(&p.value)
        };
        out.push_str(&p.name);
        out.push_str(": ");
        out.push_str(&v.replace("\r\n", "\n").replace('\n', " "));
    }
    out
}

/// A date-time value with its TZID, e.g. `20240105T090000 (Europe/Berlin)`.
fn when(c: &Comp, name: &str) -> Option<String> {
    let p = c.get(name)?;
    Some(match p.param("TZID") {
        Some(tz) => format!("{} ({})", p.value, tz.trim_matches('"')),
        None => p.value.clone(),
    })
}

fn mail(v: &str) -> String {
    let v = v.trim();
    v.strip_prefix("mailto:")
        .or_else(|| v.strip_prefix("MAILTO:"))
        .unwrap_or(v)
        .to_string()
}

fn event_row(c: &Comp) -> Map<String, Value> {
    let mut m = Map::new();
    let mut put = |k: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            m.insert(k.into(), Value::String(v));
        }
    };
    put("summary", c.text("SUMMARY"));
    put("start", when(c, "DTSTART"));
    put("end", when(c, "DTEND").or_else(|| when(c, "DUE")));
    put("duration", c.text("DURATION"));
    put("location", c.text("LOCATION"));
    put("status", c.text("STATUS"));
    put(
        "organizer",
        c.get("ORGANIZER").map(|p| {
            p.param("CN").map_or_else(
                || mail(&p.value),
                |cn| format!("{} <{}>", cn.trim_matches('"'), mail(&p.value)),
            )
        }),
    );
    let att: Vec<String> = c.all("ATTENDEE").map(|p| mail(&p.value)).collect();
    put("attendees", (!att.is_empty()).then(|| att.join("; ")));
    put("rrule", c.text("RRULE"));
    put("recurrence_id", when(c, "RECURRENCE-ID"));
    put("priority", c.text("PRIORITY"));
    put("completed", c.text("COMPLETED"));
    put("categories", c.text("CATEGORIES"));
    put("url", c.text("URL"));
    put("uid", c.text("UID"));
    put("description", c.text("DESCRIPTION"));
    let alarms = c.children.iter().filter(|k| k.name == "VALARM").count();
    if alarms > 0 {
        m.insert("alarms".into(), json!(alarms));
    }
    m
}

fn contact_row(c: &Comp) -> Map<String, Value> {
    let mut m = Map::new();
    let typed = |p: &Prop| {
        let t: Vec<&str> = p
            .params
            .iter()
            .filter(|(k, v)| k == "TYPE" || v.is_empty())
            .map(|(k, v)| if v.is_empty() { k.as_str() } else { v.as_str() })
            .collect();
        let v = unescape(&p.value);
        if t.is_empty() {
            v
        } else {
            format!("{v} ({})", t.join(",").to_ascii_lowercase())
        }
    };
    let mut put = |k: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
            m.insert(k.into(), Value::String(v));
        }
    };
    put("name", c.text("FN"));
    put(
        "structured_name",
        c.get("N").map(|p| {
            p.value
                .split(';')
                .map(unescape)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        }),
    );
    put(
        "org",
        c.get("ORG").map(|p| {
            p.value
                .split(';')
                .map(unescape)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        }),
    );
    put("title", c.text("TITLE"));
    let join = |name: &str| {
        let v: Vec<String> = c.all(name).map(typed).collect();
        (!v.is_empty()).then(|| v.join("; "))
    };
    put("emails", join("EMAIL"));
    put("phones", join("TEL"));
    put(
        "addresses",
        Some(
            c.all("ADR")
                .map(|p| {
                    p.value
                        .split(';')
                        .map(unescape)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
    );
    put("birthday", c.text("BDAY"));
    put("url", c.text("URL"));
    put("note", c.text("NOTE"));
    put("uid", c.text("UID"));
    put("version", c.text("VERSION"));
    if let Some(p) = c.get("PHOTO") {
        let inline = p.value.starts_with("data:") || p.param("ENCODING").is_some();
        let desc = if inline {
            format!("inline, {} base64 chars", p.value.len())
        } else {
            clip(&p.value, 200)
        };
        put("photo", Some(desc));
    }
    m
}

fn clip_row(mut m: Map<String, Value>) -> Value {
    for v in m.values_mut() {
        if let Value::String(s) = v
            && s.len() > CELL
        {
            *s = clip(s, CELL);
        }
    }
    Value::Object(m)
}

/// The rows of `component` (`event`, `todo`, `journal`, `contact`).
fn rows(kind: Kind, roots: &[Comp], component: &str) -> Result<Vec<Map<String, Value>>, FmtError> {
    Ok(match (kind, component) {
        (Kind::Ics, "event") => find(roots, "VEVENT").into_iter().map(event_row).collect(),
        (Kind::Ics, "todo") => find(roots, "VTODO").into_iter().map(event_row).collect(),
        (Kind::Ics, "journal") => find(roots, "VJOURNAL").into_iter().map(event_row).collect(),
        (Kind::Vcf, "contact") => find(roots, "VCARD").into_iter().map(contact_row).collect(),
        (Kind::Ics, c) => {
            return Err(FmtError::Args(format!(
                "component {c:?}: use event, todo or journal"
            )));
        }
        (Kind::Vcf, c) => {
            return Err(FmtError::Args(format!(
                "component {c:?}: a vCard file has contacts"
            )));
        }
    })
}

/// Leading digits of a date value: `20240105T09…` → `20240105`.
fn day(v: &str) -> String {
    v.chars().filter(char::is_ascii_digit).take(8).collect()
}

fn filtered(args: &Value, rows: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
    let needle = args
        .get("contains")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let from = args.get("from").and_then(Value::as_str).map(day);
    let to = args.get("to").and_then(Value::as_str).map(day);
    rows.into_iter()
        .filter(|r| {
            let start = r
                .get("start")
                .and_then(Value::as_str)
                .map(day)
                .unwrap_or_default();
            from.as_ref().is_none_or(|f| start.as_str() >= f.as_str())
                && to
                    .as_ref()
                    .is_none_or(|t| !start.is_empty() && start.as_str() <= t.as_str())
                && needle.as_ref().is_none_or(|n| {
                    r.values()
                        .any(|v| v.as_str().is_some_and(|s| s.to_lowercase().contains(n)))
                })
        })
        .collect()
}

impl Pim {
    fn default_component(&self) -> &'static str {
        match self.0 {
            Kind::Ics => "event",
            Kind::Vcf => "contact",
        }
    }

    fn load(&self, ctx: &Ctx, path: &Path) -> Result<Vec<Comp>, FmtError> {
        let bytes = read_capped(path, MAX_FILE)?;
        let text = String::from_utf8_lossy(&bytes);
        let roots = parse(ctx, text.trim_start_matches('\u{feff}'))?;
        let want = match self.0 {
            Kind::Ics => "VCALENDAR",
            Kind::Vcf => "VCARD",
        };
        if !roots.iter().any(|r| r.name == want) {
            return Err(FmtError::Parse(format!("no BEGIN:{want} found")));
        }
        Ok(roots)
    }
}

impl Format for Pim {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Kind::Ics => &ICS,
            Kind::Vcf => &VCF,
        }
    }

    fn has_text(&self) -> bool {
        true
    }

    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        let roots = self.load(ctx, path)?;
        let groups: &[(&str, &str, &str)] = match self.0 {
            Kind::Ics => &[("VEVENT", "event", "SUMMARY"), ("VTODO", "todo", "SUMMARY")],
            Kind::Vcf => &[("VCARD", "card", "FN")],
        };
        let mut units = Vec::new();
        let mut total = 0usize;
        for (comp, label, title) in groups {
            for (i, c) in find(&roots, comp).into_iter().enumerate() {
                ctx.check_deadline()?;
                if total > ctx.max_text {
                    return Ok(units);
                }
                let name = c.text(title).unwrap_or_default().replace(['\r', '\n'], " ");
                let text = prop_lines(c);
                total += text.len();
                units.push(TextUnit::lines(
                    format!("{label} {} \"{}\"", i + 1, name.trim()),
                    text,
                ));
            }
        }
        Ok(units)
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let start = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
        let start: Vec<u8> = start
            .iter()
            .skip_while(|b| b.is_ascii_whitespace())
            .take(16)
            .map(u8::to_ascii_uppercase)
            .collect();
        let want: &[u8] = match self.0 {
            Kind::Ics => b"BEGIN:VCALENDAR",
            Kind::Vcf => b"BEGIN:VCARD",
        };
        if start.starts_with(want) { 95 } else { 0 }
    }

    fn args_schema(&self, op: Op) -> Value {
        let comp = match self.0 {
            Kind::Ics => {
                json!({"type": "string", "enum": ["event", "todo", "journal"], "description": "Rows to list (default event)."})
            }
            Kind::Vcf => {
                json!({"type": "string", "enum": ["contact"], "description": "Rows to list (contact)."})
            }
        };
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "component": comp,
                "contains": {"type": "string", "description": "Case-insensitive text every returned row contains in some field."},
                "from": {"type": "string", "description": "Events starting on or after this date (YYYY-MM-DD or YYYYMMDD; compares the start's date as written, before any time-zone shift)."},
                "to": {"type": "string", "description": "Events starting on or before this date."},
                "offset": {"type": "integer", "description": "Rows skipped first."},
                "limit": {"type": "integer", "description": "Rows returned (default 100, capped by max_rows)."}
            }}),
            Op::Convert => {
                json!({"type": "object", "properties": {"component": comp, "contains": {"type": "string"}, "from": {"type": "string"}, "to": {"type": "string"}}})
            }
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let roots = self.load(ctx, path)?;
        let mut counts = Map::new();
        fn count(c: &Comp, m: &mut Map<String, Value>) {
            let e = m.entry(c.name.clone()).or_insert(json!(0));
            *e = json!(e.as_u64().unwrap_or(0) + 1);
            for ch in &c.children {
                count(ch, m);
            }
        }
        for r in &roots {
            count(r, &mut counts);
        }
        let rows = rows(self.0, &roots, self.default_component())?;
        let mut summary = json!({"format": self.info().id, "components": counts});
        if self.0 == Kind::Ics {
            let mut cal = Map::new();
            for r in roots.iter().filter(|r| r.name == "VCALENDAR") {
                for key in [
                    "PRODID",
                    "VERSION",
                    "METHOD",
                    "X-WR-CALNAME",
                    "X-WR-TIMEZONE",
                    "CALSCALE",
                ] {
                    if let Some(v) = r.text(key) {
                        cal.entry(key.to_ascii_lowercase())
                            .or_insert(Value::String(clip(&v, CELL)));
                    }
                }
            }
            let mut starts: Vec<String> = rows
                .iter()
                .filter_map(|r| r.get("start").and_then(Value::as_str))
                .map(day)
                .filter(|d| d.len() == 8)
                .collect();
            starts.sort();
            summary["calendar"] = Value::Object(cal);
            summary["first_start"] = json!(starts.first());
            summary["last_start"] = json!(starts.last());
            summary["recurring"] = json!(rows.iter().filter(|r| r.contains_key("rrule")).count());
        }
        let n = rows.len().min(20).min(ctx.max_rows);
        summary["rows"] = json!(rows.len());
        summary["first_rows"] = Value::Array(rows.into_iter().take(n).map(clip_row).collect());
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated: false,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let roots = self.load(ctx, path)?;
        let component = args
            .get("component")
            .and_then(Value::as_str)
            .unwrap_or(self.default_component());
        let all = filtered(args, rows(self.0, &roots, component)?);
        let offset = arg_usize(args, "offset", 0, usize::MAX);
        let limit = arg_usize(args, "limit", 100, ctx.max_rows);
        let total = all.len();
        let mut used = 0;
        let mut out = Vec::new();
        for r in all.into_iter().skip(offset).take(limit) {
            let r = clip_row(r);
            used += r.to_string().len();
            if used > ctx.max_text && !out.is_empty() {
                break;
            }
            out.push(r);
        }
        let truncated = offset + out.len() < total;
        let summary =
            json!({"component": component, "matched": total, "offset": offset, "rows": out});
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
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
        let roots = self.load(ctx, path)?;
        let component = args
            .get("component")
            .and_then(Value::as_str)
            .unwrap_or(self.default_component());
        let all = filtered(args, rows(self.0, &roots, component)?);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("calendar");
        let out = ctx.out_path(&format!("{stem}-{component}s"), to);
        match to {
            "csv" => {
                // Fixed column order (a serde_json map may sort its keys), keeping only columns some row has.
                let headers: Vec<String> = COLUMNS
                    .iter()
                    .filter(|c| all.iter().any(|r| r.contains_key(**c)))
                    .map(|c| (*c).to_string())
                    .collect();
                let cells: Vec<Vec<String>> = all
                    .iter()
                    .map(|r| {
                        headers
                            .iter()
                            .map(|h| {
                                r.get(h)
                                    .map(|v| {
                                        v.as_str().map_or_else(|| v.to_string(), str::to_string)
                                    })
                                    .unwrap_or_default()
                            })
                            .collect()
                    })
                    .collect();
                formats::table::write_csv(&headers, &cells, &out)?;
            }
            "json" => std::fs::write(
                &out,
                serde_json::to_vec_pretty(&all).map_err(|e| FmtError::Other(e.to_string()))?,
            )?,
            other => {
                return Err(FmtError::Unsupported(format!(
                    "{} convert to {other}",
                    self.info().id
                )));
            }
        }
        Ok(OpResult {
            summary: json!({"rows": all.len(), "path": out}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const ICS_TEXT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//theuth//test//EN\r\nX-WR-CALNAME:Plant\r\n\
BEGIN:VEVENT\r\nUID:a@x\r\nDTSTART;TZID=Europe/Berlin:20240105T090000\r\nDTEND;TZID=Europe/Berlin:20240105T100000\r\n\
SUMMARY:Pump review\\, weekly\r\nLOCATION:Hall 3\r\nORGANIZER;CN=\"Ada L\":mailto:ada@example.com\r\n\
ATTENDEE;CN=Bob:mailto:bob@example.com\r\nATTENDEE:mailto:cy@example.com\r\nRRULE:FREQ=WEEKLY;BYDAY=FR\r\n\
DESCRIPTION:Line one\\nline two that is folded\r\n  and continues\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b@x\r\nDTSTART;VALUE=DATE:20240301\r\nSUMMARY:Shutdown\r\nEND:VEVENT\r\n\
BEGIN:VTODO\r\nUID:c@x\r\nSUMMARY:Order seals\r\nDUE:20240201\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

    const VCF_TEXT: &str = "BEGIN:VCARD\nVERSION:3.0\nFN:Ada Lovelace\nN:Lovelace;Ada;;;\nORG:Analytical Engines;R&D\n\
item1.EMAIL;TYPE=INTERNET,WORK:ada@example.com\nTEL;TYPE=CELL:+44 20 7946 0000\nADR;TYPE=WORK:;;1 Main St;London;;N1 9GU;UK\n\
PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQ\nEND:VCARD\nBEGIN:VCARD\nVERSION:2.1\nFN:Bob\nTEL;HOME:123\nEND:VCARD\n";

    fn ctx(d: &Path) -> Ctx {
        Ctx::new(d.join("out"), Duration::from_secs(20)).unwrap()
    }

    #[test]
    fn ics_events_and_todos() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("plant.ics");
        std::fs::write(&p, ICS_TEXT).unwrap();
        let f = Pim(Kind::Ics);
        assert_eq!(f.sniff(&p, ICS_TEXT.as_bytes()), 95);
        let c = ctx(d.path());
        let r = f.inspect(&c, &p, &json!({})).unwrap();
        assert_eq!(r.summary["components"]["VEVENT"], 2);
        assert_eq!(r.summary["calendar"]["x-wr-calname"], "Plant");
        assert_eq!(r.summary["first_start"], "20240105");
        let e = &r.summary["first_rows"][0];
        assert_eq!(e["summary"], "Pump review, weekly");
        assert_eq!(e["start"], "20240105T090000 (Europe/Berlin)");
        assert_eq!(e["organizer"], "Ada L <ada@example.com>");
        assert_eq!(e["attendees"], "bob@example.com; cy@example.com");
        assert_eq!(
            e["description"],
            "Line one\nline two that is folded and continues"
        );
        assert_eq!(e["alarms"], 1);
        let q = f.query(&c, &p, &json!({"from": "2024-02-01"})).unwrap();
        assert_eq!(q.summary["matched"], 1);
        assert_eq!(q.summary["rows"][0]["summary"], "Shutdown");
        let q = f.query(&c, &p, &json!({"component": "todo"})).unwrap();
        assert_eq!(q.summary["rows"][0]["end"], "20240201");
        let cv = f.convert(&c, &p, "csv", &json!({})).unwrap();
        let csv = std::fs::read_to_string(&cv.outputs[0].path).unwrap();
        assert!(csv.starts_with("summary,start,end,"), "{csv}");
        assert_eq!(csv.lines().count(), 4, "{csv}"); // header + 2 events, one with an embedded newline
    }

    #[test]
    fn vcf_contacts() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("people.vcf");
        std::fs::write(&p, VCF_TEXT).unwrap();
        let f = Pim(Kind::Vcf);
        let c = ctx(d.path());
        let r = f.inspect(&c, &p, &json!({})).unwrap();
        assert_eq!(r.summary["rows"], 2);
        let a = &r.summary["first_rows"][0];
        assert_eq!(a["name"], "Ada Lovelace");
        assert_eq!(a["org"], "Analytical Engines, R&D");
        assert_eq!(a["emails"], "ada@example.com (internet,work)");
        assert_eq!(a["addresses"], "1 Main St, London, N1 9GU, UK");
        assert!(a["photo"].as_str().unwrap().starts_with("inline"));
        assert_eq!(r.summary["first_rows"][1]["phones"], "123 (home)");
        let q = f.query(&c, &p, &json!({"contains": "bob"})).unwrap();
        assert_eq!(q.summary["matched"], 1);
        assert!(Pim(Kind::Ics).inspect(&c, &p, &json!({})).is_err());
    }

    #[test]
    fn text_units() {
        let d = tempfile::tempdir().unwrap();
        let c = ctx(d.path());
        let p = d.path().join("plant.ics");
        std::fs::write(&p, ICS_TEXT).unwrap();
        let u = Pim(Kind::Ics).text(&c, &p).unwrap();
        assert_eq!(u.len(), 3);
        assert_eq!(u[1].loc.as_deref(), Some("event 2 \"Shutdown\""));
        assert!(
            u[1].numbered && u[1].text.lines().any(|l| l == "SUMMARY: Shutdown"),
            "{}",
            u[1].text
        );
        assert!(
            u[0].text
                .contains("DESCRIPTION: Line one line two that is folded and continues"),
            "{}",
            u[0].text
        );
        assert_eq!(u[2].loc.as_deref(), Some("todo 1 \"Order seals\""));
        let p = d.path().join("people.vcf");
        std::fs::write(&p, VCF_TEXT).unwrap();
        let u = Pim(Kind::Vcf).text(&c, &p).unwrap();
        assert_eq!(u[0].loc.as_deref(), Some("card 1 \"Ada Lovelace\""));
        assert!(
            u[0].text.lines().any(|l| l == "EMAIL: ada@example.com"),
            "{}",
            u[0].text
        );
        assert!(u[0].text.contains("PHOTO: <inline data"), "{}", u[0].text);
        assert_eq!(u[1].loc.as_deref(), Some("card 2 \"Bob\""));
        assert_eq!(u[1].text, "VERSION: 2.1\nFN: Bob\nTEL: 123");
    }
}
