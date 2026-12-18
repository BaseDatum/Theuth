//! The `subtitle` format: SubRip (.srt) and WebVTT (.vtt) cue tables, checks and srt ↔ vtt conversion.

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, TextUnit};
use serde_json::{Value, json};

use crate::model::round3;

/// The `subtitle` format.
pub struct Subtitle;

static INFO: FormatInfo = FormatInfo {
    id: "subtitle",
    name: "Subtitles (SubRip SRT, WebVTT)",
    family: "media",
    extensions: &["srt", "vtt"],
    used_for: "Cue table of SRT/WebVTT captions: count, timing span, overlaps, reading speed; cues by time or text; \
               srt <-> vtt conversion.",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["srt", "vtt", "csv", "json"],
};

const MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Characters per second above which a cue is hard to read.
const MAX_CPS: f64 = 20.0;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cue {
    id: Option<String>,
    start: f64,
    end: f64,
    settings: Option<String>,
    text: String,
}

#[derive(Debug)]
pub(crate) struct Doc {
    vtt: bool,
    header: Vec<String>,
    cues: Vec<Cue>,
    notes: usize,
    styles: usize,
    bad_blocks: usize,
}

/// `01:02:03,456` / `02:03.456` / `01:02:03.456` → seconds.
fn parse_ts(s: &str) -> Option<f64> {
    let s = s.trim();
    let (hms, frac) = s.rsplit_once([',', '.']).unwrap_or((s, "0"));
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() < 2
        || parts.len() > 3
        || !frac.bytes().all(|b| b.is_ascii_digit())
        || frac.len() > 3
    {
        return None;
    }
    let nums: Option<Vec<u64>> = parts.iter().map(|p| p.trim().parse::<u64>().ok()).collect();
    let nums = nums?;
    let (h, m, sec) = if nums.len() == 3 {
        (nums[0], nums[1], nums[2])
    } else {
        (0, nums[0], nums[1])
    };
    if m >= 60 || sec >= 60 {
        return None;
    }
    let ms: f64 = format!("0.{frac:0<3}").parse().ok()?;
    Some((h * 3600 + m * 60 + sec) as f64 + ms)
}

/// `start --> end [settings]`.
fn parse_timing(line: &str) -> Option<(f64, f64, Option<String>)> {
    let (a, rest) = line.split_once("-->")?;
    let rest = rest.trim();
    let (b, settings) = rest
        .split_once(char::is_whitespace)
        .map(|(b, s)| (b, Some(s.trim().to_string())))
        .unwrap_or((rest, None));
    Some((
        parse_ts(a)?,
        parse_ts(b)?,
        settings.filter(|s| !s.is_empty()),
    ))
}

pub(crate) fn fmt_ts(t: f64, vtt: bool) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, f) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    format!("{h:02}:{m:02}:{s:02}{}{f:03}", if vtt { '.' } else { ',' })
}

/// Decode subtitle bytes (UTF-8 with or without BOM, UTF-16 with BOM, else Latin-1 fallback).
fn decode(b: &[u8]) -> String {
    if let Some(r) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(r).into_owned();
    }
    if b.starts_with(&[0xFF, 0xFE]) || b.starts_with(&[0xFE, 0xFF]) {
        let le = b[0] == 0xFF;
        let u: Vec<u16> = b[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if le {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        return String::from_utf16_lossy(&u);
    }
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

pub(crate) fn parse(text: &str) -> Doc {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let vtt = text.trim_start().starts_with("WEBVTT");
    let mut doc = Doc {
        vtt,
        header: Vec::new(),
        cues: Vec::new(),
        notes: 0,
        styles: 0,
        bad_blocks: 0,
    };
    let mut blocks = text
        .split("\n\n")
        .map(|b| b.trim_matches('\n'))
        .filter(|b| !b.trim().is_empty())
        .peekable();
    if vtt && let Some(h) = blocks.next() {
        doc.header = h.lines().skip(1).map(str::to_string).collect();
    }
    for block in blocks {
        let lines: Vec<&str> = block.lines().collect();
        let first = lines[0].trim();
        if vtt
            && (first.starts_with("NOTE")
                || first.starts_with("STYLE")
                || first.starts_with("REGION"))
        {
            if first.starts_with("NOTE") {
                doc.notes += 1;
            } else {
                doc.styles += 1;
            }
            continue;
        }
        let (id, ti) = if first.contains("-->") {
            (None, 0)
        } else {
            (Some(first.to_string()), 1)
        };
        match lines.get(ti).and_then(|l| parse_timing(l)) {
            Some((start, end, settings)) => doc.cues.push(Cue {
                id,
                start,
                end,
                settings: if vtt { settings } else { None },
                text: lines[ti + 1..].join("\n"),
            }),
            None => doc.bad_blocks += 1,
        }
    }
    doc
}

pub(crate) fn load(path: &Path) -> Result<Doc, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; subtitle files over {MAX_BYTES} bytes are not read"
        )));
    }
    let doc = parse(&decode(&std::fs::read(path)?));
    if doc.cues.is_empty() && !doc.vtt {
        return Err(FmtError::Parse("no SRT cues found".into()));
    }
    Ok(doc)
}

/// Visible characters of a cue (tags like `<i>`, `{\an8}` removed).
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    for c in text.chars() {
        match c {
            '<' | '{' => depth += 1,
            '>' | '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn cps(c: &Cue) -> f64 {
    let n = plain(&c.text)
        .chars()
        .filter(|c| !c.is_whitespace())
        .count() as f64;
    let d = c.end - c.start;
    if d > 0.0 { n / d } else { f64::INFINITY }
}

fn cue_json(i: usize, c: &Cue) -> Value {
    let mut v = json!({"index": i + 1, "start": fmt_ts(c.start, false), "end": fmt_ts(c.end, false),
                       "start_s": round3(c.start), "end_s": round3(c.end), "text": c.text});
    if let Some(id) = &c.id {
        v["id"] = json!(id);
    }
    if let Some(s) = &c.settings {
        v["settings"] = json!(s);
    }
    v
}

fn language(doc: &Doc, path: &Path) -> Option<String> {
    doc.header
        .iter()
        .find_map(|l| l.strip_prefix("Language:").map(|v| v.trim().to_string()))
        .or_else(|| {
            let stem = path.file_stem()?.to_str()?;
            let (_, lang) = stem.rsplit_once('.')?;
            (2..=8)
                .contains(&lang.len())
                .then(|| lang.to_string())
                .filter(|l| l.chars().all(|c| c.is_ascii_alphabetic() || c == '-'))
        })
}

pub(crate) fn to_srt(doc: &Doc) -> String {
    let mut s = String::new();
    for (i, c) in doc.cues.iter().enumerate() {
        s.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            fmt_ts(c.start, false),
            fmt_ts(c.end, false),
            c.text
        ));
    }
    s
}

pub(crate) fn to_vtt(doc: &Doc) -> String {
    let mut s = String::from("WEBVTT\n");
    for h in &doc.header {
        s.push_str(h);
        s.push('\n');
    }
    s.push('\n');
    for c in &doc.cues {
        if let Some(id) = &c.id
            && !id.chars().all(|ch| ch.is_ascii_digit())
        {
            s.push_str(id);
            s.push('\n');
        }
        s.push_str(&format!(
            "{} --> {}",
            fmt_ts(c.start, true),
            fmt_ts(c.end, true)
        ));
        if let Some(st) = &c.settings {
            s.push(' ');
            s.push_str(st);
        }
        // `-->` must not appear in VTT cue text; blank lines would end the cue.
        let text = c
            .text
            .replace("-->", "->")
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        s.push_str(&format!("\n{text}\n\n"));
    }
    s
}

impl Format for Subtitle {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
        if head.starts_with(b"WEBVTT")
            && head
                .get(6)
                .is_none_or(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r')
        {
            return 100;
        }
        let text = String::from_utf8_lossy(&head[..head.len().min(512)]).replace('\r', "");
        let mut lines = text.lines().map(str::trim).skip_while(|l| l.is_empty());
        match (lines.next(), lines.next()) {
            (Some(a), Some(b))
                if a.chars().all(|c| c.is_ascii_digit())
                    && !a.is_empty()
                    && parse_timing(b).is_some() =>
            {
                90
            }
            (Some(a), _) if parse_timing(a).is_some() => 60,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "from_s": {"type": "number"}, "to_s": {"type": "number"},
                "contains": {"type": "string", "description": "Case-insensitive text match."}
            }}),
            Op::Convert => json!({"type": "object", "properties": {
                "shift_s": {"type": "number", "default": 0, "description": "Add this many seconds to every cue (negative = earlier; clamped at 0)."}
            }}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let doc = load(path)?;
        let cues = &doc.cues;
        let mut overlaps = Vec::new();
        let mut out_of_order = 0usize;
        for (i, w) in cues.windows(2).enumerate() {
            if w[1].start < w[0].start {
                out_of_order += 1;
            } else if w[1].start < w[0].end {
                overlaps.push(json!({"cue": i + 2, "starts_s": round3(w[1].start), "previous_ends_s": round3(w[0].end)}));
            }
        }
        let bad_duration: Vec<usize> = cues
            .iter()
            .enumerate()
            .filter(|(_, c)| c.end <= c.start)
            .map(|(i, _)| i + 1)
            .collect();
        let fast: Vec<Value> = cues
            .iter()
            .enumerate()
            .filter(|(_, c)| c.end > c.start && cps(c) > MAX_CPS)
            .map(|(i, c)| json!({"cue": i + 1, "cps": round3(cps(c))}))
            .collect();
        let chars: usize = cues.iter().map(|c| plain(&c.text).chars().count()).sum();
        let words: usize = cues
            .iter()
            .map(|c| plain(&c.text).split_whitespace().count())
            .sum();
        let markup = cues
            .iter()
            .any(|c| c.text.contains('<') || c.text.contains("{\\"));
        let first = cues.iter().map(|c| c.start).fold(f64::INFINITY, f64::min);
        let last = cues.iter().map(|c| c.end).fold(0.0, f64::max);
        let limit = ctx.max_rows.min(50);
        let truncated = overlaps.len() > limit || fast.len() > limit;
        let summary = json!({
            "format": if doc.vtt { "WebVTT" } else { "SubRip (SRT)" },
            "cue_count": cues.len(),
            "first_cue_s": if cues.is_empty() { Value::Null } else { json!(round3(first)) },
            "last_cue_end_s": round3(last),
            "language": language(&doc, path),
            "characters": chars,
            "words": words,
            "has_markup": markup,
            "overlapping_cues": overlaps.len(),
            "overlaps": overlaps.into_iter().take(limit).collect::<Vec<_>>(),
            "out_of_order_cues": out_of_order,
            "zero_or_negative_duration_cues": bad_duration.iter().take(limit).collect::<Vec<_>>(),
            "fast_cues_over_20_cps": fast.len(),
            "fast_cues": fast.into_iter().take(limit).collect::<Vec<_>>(),
            "unparsed_blocks": doc.bad_blocks,
            "vtt_notes": doc.notes,
            "vtt_style_or_region_blocks": doc.styles,
            "header": doc.header,
            "first_cues": cues.iter().take(5).enumerate().map(|(i, c)| cue_json(i, c)).collect::<Vec<_>>(),
        });
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let doc = load(path)?;
        let from = args.get("from_s").and_then(Value::as_f64).unwrap_or(0.0);
        let to = args
            .get("to_s")
            .and_then(Value::as_f64)
            .unwrap_or(f64::INFINITY);
        let needle = args
            .get("contains")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let hits: Vec<Value> = doc
            .cues
            .iter()
            .enumerate()
            .filter(|(_, c)| c.end >= from && c.start <= to)
            .filter(|(_, c)| {
                needle
                    .as_ref()
                    .is_none_or(|n| c.text.to_lowercase().contains(n))
            })
            .map(|(i, c)| cue_json(i, c))
            .collect();
        let total = hits.len();
        let rows: Vec<Value> = hits.into_iter().take(ctx.max_rows).collect();
        Ok(OpResult {
            truncated: total > rows.len(),
            summary: json!({"total": total, "rows": rows}),
            outputs: vec![],
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let mut doc = load(path)?;
        let shift = args.get("shift_s").and_then(Value::as_f64).unwrap_or(0.0);
        if shift != 0.0 {
            for c in &mut doc.cues {
                c.start = (c.start + shift).max(0.0);
                c.end = (c.end + shift).max(0.0);
            }
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("subtitles")
            .to_string();
        let (body, ext) = match to {
            "srt" => (to_srt(&doc), "srt"),
            "vtt" => (to_vtt(&doc), "vtt"),
            "csv" => {
                let mut s = String::from("index,start_s,end_s,text\n");
                for (i, c) in doc.cues.iter().enumerate() {
                    s.push_str(&format!(
                        "{},{:.3},{:.3},\"{}\"\n",
                        i + 1,
                        c.start,
                        c.end,
                        c.text.replace('"', "\"\"")
                    ));
                }
                (s, "csv")
            }
            "json" => (
                serde_json::to_string(
                    &doc.cues
                        .iter()
                        .enumerate()
                        .map(|(i, c)| cue_json(i, c))
                        .collect::<Vec<_>>(),
                )
                .unwrap_or_default(),
                "json",
            ),
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other:?}; supported: srt, vtt, csv, json"
                )));
            }
        };
        let out = ctx.out_path(&stem, ext);
        std::fs::write(&out, body)?;
        Ok(OpResult {
            summary: json!({"cues": doc.cues.len(), "written": out}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }

    fn has_text(&self) -> bool {
        true
    }

    /// One unit per cue at its start time (`00:01:02.500`), markup stripped.
    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        let doc = load(path)?;
        let mut out = Vec::new();
        let mut total = 0usize;
        for c in &doc.cues {
            ctx.check_deadline()?;
            let text = plain(&c.text);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            total += text.len();
            out.push(TextUnit::at(fmt_ts(c.start, true), text));
            if total >= ctx.max_text {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(parse_ts("01:02:03,456"), Some(3723.456));
        assert_eq!(parse_ts("02:03.5"), Some(123.5));
        assert_eq!(parse_ts("1:99:00,000"), None);
        assert_eq!(fmt_ts(3723.456, true), "01:02:03.456");
    }

    #[test]
    fn vtt_roundtrip_keeps_settings() {
        let d = parse(
            "WEBVTT\nLanguage: en\n\nNOTE hi\n\nintro\n00:01.000 --> 00:02.000 align:start\n<i>Hi</i>\n\n00:02.000 --> 00:03.000\nBye\n",
        );
        assert_eq!(d.cues.len(), 2);
        assert_eq!(d.notes, 1);
        assert_eq!(d.cues[0].settings.as_deref(), Some("align:start"));
        let again = parse(&to_vtt(&d));
        assert_eq!(again.cues, d.cues);
        let srt = parse(&to_srt(&d));
        assert_eq!(srt.cues[1].text, "Bye");
        assert_eq!(srt.cues[0].settings, None);
    }

    fn units(name: &str, body: &str) -> Vec<TextUnit> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        let ctx = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        Subtitle.text(&ctx, &path).unwrap()
    }

    #[test]
    fn srt_text_units_at_cue_start() {
        let u = units(
            "a.srt",
            "1\r\n00:00:01,000 --> 00:00:02,000\r\nHello\r\n\r\n2\r\n01:02:03,456 --> 01:02:05,000\r\n<i>The aardvark</i>\r\n{\\an8}sleeps\r\n",
        );
        assert_eq!(u.len(), 2);
        assert_eq!(u[1], TextUnit::at("01:02:03.456", "The aardvark\nsleeps"));
        assert_eq!(u[0].loc.as_deref(), Some("00:00:01.000"));
    }

    #[test]
    fn vtt_text_units_at_cue_start() {
        let u = units(
            "a.vtt",
            "WEBVTT\n\nNOTE skip me\n\n00:01.000 --> 00:02.000\nFirst\n\nid2\n00:02:07.250 --> 00:02:09.000 align:start\n<v Bob>A <b>zebra</b>\n",
        );
        assert_eq!(
            u,
            vec![
                TextUnit::at("00:00:01.000", "First"),
                TextUnit::at("00:02:07.250", "A zebra")
            ]
        );
    }

    #[test]
    fn text_stops_at_max_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.srt");
        std::fs::write(&path, "1\n00:00:01,000 --> 00:00:02,000\nabcdef\n\n2\n00:00:03,000 --> 00:00:04,000\nghijkl\n").unwrap();
        let mut ctx = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        ctx.max_text = 4;
        assert_eq!(
            Subtitle.text(&ctx, &path).unwrap(),
            vec![TextUnit::at("00:00:01.000", "abcdef")]
        );
    }
}
