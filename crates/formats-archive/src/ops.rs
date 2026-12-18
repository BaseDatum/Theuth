//! Inspect and query over `archives`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::time::Instant;

use archives::{Codec, CopyBody, Detected, Entry, EntryKind, Kind, Limits, Step, Visitor};
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};

/// Default `max_bytes` of a member / stream read.
pub(crate) const DEFAULT_READ: usize = 64 << 10;
/// Ceiling of `max_bytes`.
pub(crate) const MAX_READ: usize = 8 << 20;
/// Manifest text shown by inspect.
const MANIFEST_BYTES: usize = 4 << 10;
/// Text preview of a stream in inspect.
const PREVIEW_BYTES: usize = 2 << 10;
/// Hex head of a binary member.
const HEX_BYTES: usize = 256;
/// Inspect stops counting a stream's unpacked size here.
const COUNT_CAP: u64 = 4 << 30;
/// Top-level folders shown.
const TOP_LEVEL_MAX: usize = 50;
/// Nested archive names shown.
const NESTED_MAX: usize = 50;

type Src = BufReader<File>;

fn limits(ctx: &Ctx) -> Limits {
    Limits {
        deadline: Some(ctx.deadline),
        ..Limits::default()
    }
}

/// Map an `archives` error: deadline → Timeout, bomb guard → TooLarge, refused members → Unsupported/Args, else
/// the file is corrupt (Parse).
fn fmt_err(e: anyhow::Error) -> FmtError {
    let timed_out = e.chain().any(|c| {
        c.downcast_ref::<io::Error>()
            .is_some_and(|io| io.kind() == io::ErrorKind::TimedOut)
    });
    let msg = format!("{e:#}");
    if timed_out || msg.contains("deadline passed") {
        FmtError::Timeout
    } else if msg.contains("bomb guard") {
        FmtError::TooLarge(msg)
    } else if msg.contains("encrypted member") {
        FmtError::Unsupported(format!(
            "{msg}; passwords are only accepted via secret_request"
        ))
    } else if msg.contains("no such member") || msg.ends_with("is a directory") {
        FmtError::Args(format!("{msg} (query op=list shows the member paths)"))
    } else if msg.contains("is a link") || msg.contains("not a regular file") {
        FmtError::Unsupported(msg)
    } else {
        FmtError::Parse(msg)
    }
}

fn open(path: &Path) -> Result<(Src, Detected, u64), FmtError> {
    let det = archives::detect_path(path)?.ok_or_else(|| {
        FmtError::Unsupported(format!(
            "{}: not a recognised archive or compressed stream",
            path.display()
        ))
    })?;
    let f = File::open(path)?;
    let size = f.metadata()?.len();
    Ok((BufReader::new(f), det, size))
}

/// A member path without a leading `./` or `/`.
fn lead(p: &str) -> &str {
    let mut p = p;
    loop {
        let q = p.trim_start_matches("./").trim_start_matches('/');
        if q.len() == p.len() {
            return p;
        }
        p = q;
    }
}

/// `bytes` as text when it is UTF-8 without NULs; a cut multi-byte character at the end is dropped when the
/// bytes are a prefix (`truncated`).
fn text_of(bytes: &[u8], truncated: bool) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Some(s),
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

fn hex_head(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(HEX_BYTES * 2);
    for b in &bytes[..bytes.len().min(HEX_BYTES)] {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Unpacked bytes per stored byte.
fn ratio(unpacked: u64, stored: u64) -> Value {
    if stored == 0 {
        Value::Null
    } else {
        json!(round3(unpacked as f64 / stored as f64))
    }
}

/// `dir/a.csv.gz` → `a.csv`: the name a single stream unpacks to.
fn stream_inner_name(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stream".into())
}

// ---------------------------------------------------------------------------------------------------------------
// inspect

pub(crate) fn inspect(ctx: &Ctx, path: &Path) -> Result<OpResult, FmtError> {
    let (mut src, det, file_size) = open(path)?;
    match det {
        Detected::Container(Kind::BomStore) => Ok(OpResult {
            summary: json!({
                "format": Kind::BomStore.name(),
                "description": "Apple BOM store: a compiled asset catalog (Assets.car) or an installer bill of materials (.bom)",
                "file_size": file_size,
                "listable": false,
                "notes": ["Members of a BOM store cannot be listed or read by this tool."],
            }),
            ..OpResult::default()
        }),
        Detected::Container(kind) => inspect_container(ctx, &mut src, kind, file_size),
        Detected::Stream(codec) => inspect_stream(ctx, path, &mut src, codec, file_size),
    }
}

fn inspect_container(
    ctx: &Ctx,
    src: &mut Src,
    kind: Kind,
    file_size: u64,
) -> Result<OpResult, FmtError> {
    let lim = limits(ctx);
    // Keep up to MAX_ENTRIES for the top-level aggregate; show max_rows of them.
    let l = archives::list(src, kind, ctx.max_rows.max(archives::MAX_ENTRIES), &lim)
        .map_err(fmt_err)?;

    let mut top: Vec<(String, u64, u64)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for e in &l.entries {
        let p = lead(&e.path).trim_end_matches('/');
        let Some(first) = p.split('/').next().filter(|f| !f.is_empty()) else {
            continue;
        };
        let name = if p.contains('/') || e.is_dir() {
            format!("{first}/")
        } else {
            first.to_string()
        };
        let i = *at.entry(name.clone()).or_insert_with(|| {
            top.push((name, 0, 0));
            top.len() - 1
        });
        top[i].1 += 1;
        top[i].2 = top[i].2.saturating_add(e.size);
    }
    let top_total = top.len();
    top.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)));
    top.truncate(TOP_LEVEL_MAX);
    let top_level: Vec<Value> = top
        .into_iter()
        .map(|(name, entries, size)| json!({"name": name, "entries": entries, "size": size}))
        .collect();

    let manifest = l.manifest.as_deref().map(|m| {
        let what = archives::manifest_hint(m);
        match archives::read_member(src, kind, m, MANIFEST_BYTES, &lim) {
            Ok(mem) => match text_of(&mem.bytes, mem.truncated) {
                Some(t) => json!({"path": m, "kind": what, "size": mem.size, "text": t, "truncated": mem.truncated}),
                None => json!({"path": m, "kind": what, "size": mem.size, "binary": true,
                               "note": "binary manifest (e.g. compiled AndroidManifest.xml); read it with query op=member"}),
            },
            Err(e) => json!({"path": m, "kind": what, "error": fmt_err(e).to_string()}),
        }
    });

    let nested: Vec<&str> = l
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::File && archives::is_archive_name(&e.path))
        .take(NESTED_MAX)
        .map(|e| e.path.as_str())
        .collect();

    let shown = l.entries.len().min(ctx.max_rows);
    let truncated = l.truncated || shown < l.entries.len();
    let entries: Vec<&Entry> = l.entries.iter().take(shown).collect();

    let mut notes: Vec<String> = Vec::new();
    if truncated {
        notes.push(format!(
            "showing the first {shown} of {} entries; page with query op=list (offset/limit) or filter by prefix/pattern",
            l.total_entries
        ));
    }
    if l.truncated {
        notes.push(format!(
            "top_level aggregates the first {} entries only",
            l.entries.len()
        ));
    }
    if l.encrypted > 0 {
        notes.push(format!(
            "{} encrypted member(s): listed, not readable; passwords are only accepted via secret_request",
            l.encrypted
        ));
    }
    if l.nested_archives > 0 {
        notes.push(format!(
            "{} nested archive(s): listed, never opened; read one with query op=member to look inside",
            l.nested_archives
        ));
    }

    let mut summary = json!({
        "format": l.format,
        "file_size": file_size,
        "total_entries": l.total_entries,
        "files": l.files,
        "dirs": l.dirs,
        "total_size": l.total_size,
        "total_compressed": l.total_compressed,
        "ratio": ratio(l.total_size, l.total_compressed.unwrap_or(file_size)),
        "encrypted": l.encrypted,
        "nested_archives": l.nested_archives,
        "top_level": top_level,
        "top_level_total": top_total,
        "entries_shown": shown,
        "entries": entries,
    });
    if !nested.is_empty() {
        summary["nested_archive_members"] = json!(nested);
    }
    if let Some(m) = manifest {
        summary["manifest"] = m;
    }
    if !l.meta.is_empty() {
        summary["meta"] = Value::Object(l.meta);
    }
    if !notes.is_empty() {
        summary["notes"] = json!(notes);
    }
    Ok(OpResult {
        summary,
        outputs: Vec::new(),
        truncated,
    })
}

fn inspect_stream(
    ctx: &Ctx,
    path: &Path,
    src: &mut Src,
    codec: Codec,
    file_size: u64,
) -> Result<OpResult, FmtError> {
    // Counting is CPU only (bounded by COUNT_CAP); leave a quarter of the remaining time for the rest of the call.
    let now = Instant::now();
    let stop_at = now + ctx.deadline.saturating_duration_since(now) * 3 / 4;
    let mut dec = archives::decoder(codec, Box::new(&mut *src))
        .map_err(|e| FmtError::Parse(format!("{} stream: {e}", codec.name())))?;
    let mut head: Vec<u8> = Vec::with_capacity(archives::HEAD_BYTES);
    let mut buf = vec![0u8; 64 << 10];
    let mut unpacked: u64 = 0;
    let mut stopped: Option<String> = None;
    loop {
        if Instant::now() >= stop_at {
            stopped = Some("deadline reached while counting the unpacked size".into());
            break;
        }
        if unpacked >= COUNT_CAP {
            stopped = Some(format!("stopped counting at {COUNT_CAP} unpacked bytes"));
            break;
        }
        match dec.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = archives::HEAD_BYTES - head.len();
                head.extend_from_slice(&buf[..n.min(room)]);
                unpacked += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if unpacked == 0 => {
                return Err(FmtError::Parse(format!("{} stream: {e}", codec.name())));
            }
            Err(e) => {
                stopped = Some(format!("stream error after {unpacked} unpacked bytes: {e}"));
                break;
            }
        }
    }

    let inner_name = stream_inner_name(path);
    let head_cut = (head.len() as u64) < unpacked || stopped.is_some();
    let text = text_of(&head, head_cut);
    let inner = match archives::detect(&head, &inner_name) {
        Some(Detected::Container(k)) => k.name().to_string(),
        Some(Detected::Stream(c)) => format!("{} stream", c.name()),
        None if text.is_some() => "text".into(),
        None => "binary".into(),
    };
    let mut summary = json!({
        "format": codec.name(),
        "container": false,
        "codec": codec.name(),
        "compressed_size": file_size,
        "inner_name": inner_name,
        "inner": inner,
    });
    if let Some(why) = &stopped {
        summary["unpacked_size_at_least"] = json!(unpacked);
        summary["notes"] = json!([why]);
    } else {
        summary["unpacked_size"] = json!(unpacked);
        summary["ratio"] = ratio(unpacked, file_size);
    }
    if let Some(t) = text {
        let mut end = t.len().min(PREVIEW_BYTES);
        while !t.is_char_boundary(end) {
            end -= 1;
        }
        summary["preview"] = json!(&t[..end]);
        summary["preview_truncated"] = json!(end < t.len() || head_cut);
    }
    Ok(OpResult {
        summary,
        ..OpResult::default()
    })
}

// ---------------------------------------------------------------------------------------------------------------
// query

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(v) => Err(FmtError::Args(format!("`{key}` must be a string, got {v}"))),
    }
}

fn arg_uint(args: &Value, key: &str) -> Result<Option<u64>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            FmtError::Args(format!("`{key}` must be a non-negative integer, got {v}"))
        }),
    }
}

fn max_bytes(args: &Value) -> Result<usize, FmtError> {
    let n = arg_uint(args, "max_bytes")?.unwrap_or(DEFAULT_READ as u64);
    if n == 0 {
        return Err(FmtError::Args("`max_bytes` must be at least 1".into()));
    }
    Ok(usize::try_from(n).unwrap_or(MAX_READ).min(MAX_READ))
}

pub(crate) fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let op = arg_str(args, "op")?.unwrap_or("list");
    let (mut src, det, file_size) = open(path)?;
    match (op, det) {
        (_, Detected::Container(Kind::BomStore)) => Err(FmtError::Unsupported(
            "Apple BOM store (Assets.car / .bom): members cannot be listed or read".into(),
        )),
        ("list", Detected::Container(kind)) => query_list(ctx, &mut src, kind, args),
        ("member", Detected::Container(kind)) => query_member(ctx, &mut src, kind, args),
        ("stream", Detected::Stream(codec)) => {
            query_stream(ctx, path, &mut src, codec, file_size, args)
        }
        ("list" | "member", Detected::Stream(codec)) => Err(FmtError::Args(format!(
            "{} is a single {} stream, not a container: use op=stream for its decompressed content",
            path.display(),
            codec.name()
        ))),
        ("stream", Detected::Container(kind)) => Err(FmtError::Args(format!(
            "{} is a {} archive, not a single stream: use op=list and op=member",
            path.display(),
            kind.name()
        ))),
        (other, _) => Err(FmtError::Args(format!(
            "unknown op {other:?}: expected list, member or stream"
        ))),
    }
}

/// `*` = any run, `?` = one character.
pub(crate) fn glob(pat: &[char], s: &[char]) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == s[i]) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

struct Pager<'a> {
    prefix: &'a str,
    pattern: Option<(Vec<char>, bool)>,
    offset: u64,
    limit: usize,
    total: u64,
    matched: u64,
    rows: Vec<Entry>,
}

impl Pager<'_> {
    fn matches(&self, path: &str) -> bool {
        let p = lead(path);
        if !p.starts_with(self.prefix) {
            return false;
        }
        let Some((pat, full)) = &self.pattern else {
            return true;
        };
        let p = p.trim_end_matches('/');
        let target = if *full {
            p
        } else {
            p.rsplit('/').next().unwrap_or(p)
        };
        glob(pat, &target.chars().collect::<Vec<_>>())
    }
}

impl Visitor for Pager<'_> {
    fn entry(&mut self, e: &Entry) -> anyhow::Result<Step> {
        self.total += 1;
        if self.matches(&e.path) {
            self.matched += 1;
            if self.matched > self.offset && self.rows.len() < self.limit {
                self.rows.push(e.clone());
            }
        }
        Ok(Step::Skip)
    }

    fn body(&mut self, _e: &Entry, _copy: &mut CopyBody<'_>) -> anyhow::Result<Step> {
        Ok(Step::Skip)
    }
}

fn query_list(ctx: &Ctx, src: &mut Src, kind: Kind, args: &Value) -> Result<OpResult, FmtError> {
    let prefix = lead(arg_str(args, "prefix")?.unwrap_or(""));
    let pattern = arg_str(args, "pattern")?
        .filter(|p| !p.is_empty())
        .map(|p| {
            let p = lead(p);
            (p.chars().collect::<Vec<_>>(), p.contains('/'))
        });
    let offset = arg_uint(args, "offset")?.unwrap_or(0);
    let limit = match arg_uint(args, "limit")? {
        Some(0) => return Err(FmtError::Args("`limit` must be at least 1".into())),
        Some(n) => usize::try_from(n).unwrap_or(usize::MAX).min(ctx.max_rows),
        None => ctx.max_rows,
    };
    let mut pager = Pager {
        prefix,
        pattern,
        offset,
        limit,
        total: 0,
        matched: 0,
        rows: Vec::new(),
    };
    archives::walk(src, kind, &limits(ctx), &mut pager).map_err(fmt_err)?;
    let returned = pager.rows.len() as u64;
    let more = pager.matched > offset + returned;
    let mut summary = json!({
        "format": kind.name(),
        "total_entries": pager.total,
        "matched": pager.matched,
        "offset": offset,
        "returned": returned,
        "entries": pager.rows,
    });
    if more {
        summary["next_offset"] = json!(offset + returned);
    }
    Ok(OpResult {
        summary,
        outputs: Vec::new(),
        truncated: more,
    })
}

fn query_member(ctx: &Ctx, src: &mut Src, kind: Kind, args: &Value) -> Result<OpResult, FmtError> {
    let member = arg_str(args, "member")?
        .filter(|m| !m.is_empty())
        .ok_or_else(|| FmtError::Args("op=member needs `member` (a path from op=list)".into()))?;
    let cap = max_bytes(args)?;
    let m = archives::read_member(src, kind, member, cap, &limits(ctx)).map_err(fmt_err)?;
    let mut r = content(ctx, &m.path, &m.bytes, Some(m.size), m.truncated)?;
    r.summary["member"] = json!(m.path);
    r.summary["format"] = json!(kind.name());
    Ok(r)
}

fn query_stream(
    ctx: &Ctx,
    path: &Path,
    src: &mut Src,
    codec: Codec,
    file_size: u64,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let cap = max_bytes(args)?;
    let d = archives::decompress(src, codec, file_size, cap, &limits(ctx)).map_err(fmt_err)?;
    let name = stream_inner_name(path);
    let mut r = content(
        ctx,
        &name,
        &d.bytes,
        (!d.truncated).then_some(d.unpacked),
        d.truncated,
    )?;
    r.summary["codec"] = json!(codec.name());
    r.summary["inner_name"] = json!(name);
    Ok(r)
}

/// The shape of a member or stream read: sizes, text or a hex head, and the bytes read saved under `out_dir`.
fn content(
    ctx: &Ctx,
    name: &str,
    bytes: &[u8],
    size: Option<u64>,
    truncated: bool,
) -> Result<OpResult, FmtError> {
    let base = name
        .trim_end_matches('/')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name);
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e))
            if !s.is_empty()
                && (1..=16).contains(&e.len())
                && e.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            (s, e)
        }
        _ => (base, ""),
    };
    let out = ctx.out_path(stem, ext);
    std::fs::write(&out, bytes)?;

    let mut summary = json!({
        "read_bytes": bytes.len(),
        "truncated": truncated,
        "saved": out.display().to_string(),
    });
    match size {
        Some(n) => summary["size"] = json!(n),
        None => summary["size_at_least"] = json!(bytes.len() as u64 + 1),
    }
    let mut capped = false;
    match text_of(bytes, truncated) {
        Some(t) => {
            let mut t = t.to_string();
            capped = ctx.cap_text(&mut t);
            summary["text"] = json!(t);
            if capped {
                summary["text_truncated"] = json!(true);
            }
        }
        None => {
            summary["binary"] = json!(true);
            summary["hex"] = json!(hex_head(bytes));
        }
    }
    if truncated {
        summary["note"] = json!(
            "only the first read_bytes were read and saved; raise max_bytes (up to 8 MiB) for more"
        );
    }
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(out).with_role("content")],
        truncated: truncated || capped,
    })
}
