//! Outlook personal folders (.pst) and offline stores (.ost) through `outlook-pst` (read only, Unicode and ANSI):
//! inspect the folder tree, query messages, convert the message list to CSV/JSON.

use crate::{arg_str, arg_usize, contains_ci, filetime_iso, guarded, stem, write_json};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, TextUnit};
use outlook_pst::ltp::prop_context::PropertyValue;
use outlook_pst::ltp::table_context::{TableContext, TableRowData};
use outlook_pst::messaging::folder::Folder;
use outlook_pst::messaging::store::Store;
use outlook_pst::ndb::node_id::NodeId;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

/// Outlook .pst / .ost.
pub struct Pst;

static INFO: FormatInfo = FormatInfo {
    id: "pst",
    name: "Outlook data file (.pst/.ost)",
    family: "office",
    extensions: &["pst", "ost"],
    used_for: "Outlook mailbox archives: folder tree with message counts, message lists (subject, sender, date, size)",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["csv", "json"],
};

/// `!BDN`: the PST/OST file signature (MS-PST 2.2.2.6 dwMagic).
const MAGIC: &[u8; 4] = b"!BDN";
/// Deepest folder nesting walked (guards against cyclic hierarchy tables in damaged files).
const MAX_DEPTH: usize = 64;

const PR_SUBJECT: u16 = 0x0037;
const PR_CLIENT_SUBMIT_TIME: u16 = 0x0039;
const PR_SENT_REPRESENTING_NAME: u16 = 0x0042;
const PR_SENDER_NAME: u16 = 0x0C1A;
const PR_DISPLAY_TO: u16 = 0x0E04;
const PR_MESSAGE_DELIVERY_TIME: u16 = 0x0E06;
const PR_MESSAGE_FLAGS: u16 = 0x0E07;
const PR_MESSAGE_SIZE: u16 = 0x0E08;
const PR_HASATTACH: u16 = 0x0E1B;
const MSGFLAG_HASATTACH: i32 = 0x10;
const PR_BODY: u16 = 0x1000;
const PR_HTML: u16 = 0x1013;
const MESSAGE_PROPS: &[u16] = &[
    PR_SUBJECT,
    PR_CLIENT_SUBMIT_TIME,
    PR_SENT_REPRESENTING_NAME,
    PR_SENDER_NAME,
    PR_DISPLAY_TO,
    PR_MESSAGE_DELIVERY_TIME,
    PR_MESSAGE_FLAGS,
    PR_MESSAGE_SIZE,
    PR_HASATTACH,
];

/// One folder of the tree, flattened.
struct FolderRow {
    path: String,
    name: String,
    depth: usize,
    count: i64,
    unread: i64,
    folder: Rc<dyn Folder>,
}

/// One message row of a contents table.
#[derive(Default)]
struct MsgRow {
    folder: String,
    subject: String,
    from: String,
    to: String,
    date: String,
    size: i64,
    has_attachments: bool,
}

impl MsgRow {
    fn to_json(&self) -> Value {
        json!({
            "folder": self.folder,
            "subject": self.subject,
            "from": self.from,
            "to": self.to,
            "date": self.date,
            "size": self.size,
            "has_attachments": self.has_attachments,
        })
    }
}

fn io_err(e: std::io::Error) -> FmtError {
    FmtError::Parse(format!("pst: {e}"))
}

fn open(path: &Path) -> Result<Rc<dyn Store>, FmtError> {
    let head = formats::read_head(path)?;
    if !head.starts_with(MAGIC) {
        return Err(FmtError::Parse(
            "not an Outlook .pst/.ost: no !BDN signature".into(),
        ));
    }
    match version(&head) {
        Some(14 | 15 | 23) => {}
        Some(36) => {
            return Err(FmtError::Unsupported(
                "Outlook 2013+ .ost with 4 KiB pages (wVer 36) is not readable by outlook-pst; only ANSI (14/15) and \
                 Unicode (23) files are"
                    .into(),
            ));
        }
        v => return Err(FmtError::Parse(format!("unknown PST/OST version {v:?}"))),
    }
    guarded("pst", || outlook_pst::open_store(path).map_err(io_err))
}

/// `wVer` of the header (MS-PST 2.2.2.6): 14/15 ANSI, 23 Unicode, 36 Unicode with 4 KiB pages (OST 2013+).
fn version(head: &[u8]) -> Option<u16> {
    head.get(10..12).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

/// Whether the file is a Unicode (wVer 23) or ANSI (14/15) PST.
fn flavour(path: &Path) -> &'static str {
    match formats::read_head(path).ok().as_deref().and_then(version) {
        Some(14 | 15) => "ansi",
        Some(23) => "unicode",
        _ => "unknown",
    }
}

fn text(v: &PropertyValue) -> Option<String> {
    match v {
        PropertyValue::String8(s) => Some(s.to_string()),
        PropertyValue::Unicode(s) => Some(s.to_string()),
        _ => None,
    }
}

/// A subject with its MAPI prefix marker (`\u{1}` + prefix length) removed.
fn subject(v: &PropertyValue) -> Option<String> {
    let s = text(v)?;
    let s = if s.starts_with('\u{1}') {
        s.chars().skip(2).collect()
    } else {
        s
    };
    Some(s.trim_end_matches('\0').to_string())
}

fn int(v: &PropertyValue) -> Option<i64> {
    match v {
        PropertyValue::Integer16(n) => Some(i64::from(*n)),
        PropertyValue::Integer32(n) => Some(i64::from(*n)),
        PropertyValue::Integer64(n) => Some(*n),
        PropertyValue::Boolean(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn time(v: &PropertyValue) -> Option<String> {
    match v {
        PropertyValue::Time(t) => filetime_iso(*t),
        _ => None,
    }
}

/// Walk the IPM subtree depth-first into a flat list of folders with their paths.
fn folders(ctx: &Ctx, store: &Rc<dyn Store>) -> Result<(String, Vec<FolderRow>), FmtError> {
    let props = store.properties();
    let store_name = props.display_name().unwrap_or_default();
    let ipm = props.ipm_sub_tree_entry_id().map_err(io_err)?;
    let root = store.open_folder(&ipm).map_err(io_err)?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    walk(ctx, store, &root, "", 0, &mut seen, &mut out)?;
    Ok((store_name, out))
}

fn walk(
    ctx: &Ctx,
    store: &Rc<dyn Store>,
    folder: &Rc<dyn Folder>,
    prefix: &str,
    depth: usize,
    seen: &mut HashSet<u32>,
    out: &mut Vec<FolderRow>,
) -> Result<(), FmtError> {
    ctx.check_deadline()?;
    if depth >= MAX_DEPTH {
        return Ok(());
    }
    let Some(table) = folder.hierarchy_table() else {
        return Ok(());
    };
    let mut subs = Vec::new();
    for row in table.rows_matrix() {
        let id = u32::from(row.id());
        if !seen.insert(id) {
            continue;
        }
        let entry = store
            .properties()
            .make_entry_id(NodeId::from(id))
            .map_err(io_err)?;
        // A folder that does not open (damaged node) is skipped, not fatal.
        if let Ok(f) = store.open_folder(&entry) {
            subs.push(f);
        }
    }
    let mut named: Vec<(String, Rc<dyn Folder>)> = subs
        .into_iter()
        .map(|f| (f.properties().display_name().unwrap_or_default(), f))
        .collect();
    named.sort_by_key(|a| a.0.to_lowercase());
    for (name, f) in named {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let p = f.properties();
        out.push(FolderRow {
            path: path.clone(),
            name,
            depth,
            count: p.content_count().map(i64::from).unwrap_or(0),
            unread: p.unread_count().map(i64::from).unwrap_or(0),
            folder: f.clone(),
        });
        walk(ctx, store, &f, &path, depth + 1, seen, out)?;
    }
    Ok(())
}

/// Read the message rows of one folder's contents table, calling `keep` on each (stop when it returns false).
fn messages(
    ctx: &Ctx,
    store: &Rc<dyn Store>,
    f: &FolderRow,
    mut keep: impl FnMut(MsgRow) -> bool,
) -> Result<(), FmtError> {
    let Some(table) = f.folder.contents_table() else {
        return Ok(());
    };
    for row in table.rows_matrix() {
        ctx.check_deadline()?;
        let mut m = read_row(store, table.as_ref(), row);
        m.folder = f.path.clone();
        if !keep(m) {
            break;
        }
    }
    Ok(())
}

fn read_row(store: &Rc<dyn Store>, table: &dyn TableContext, row: &TableRowData) -> MsgRow {
    let context = table.context();
    let mut vals: Vec<(u16, PropertyValue)> = Vec::new();
    if let Ok(cols) = row.columns(context) {
        for (col, v) in context.columns().iter().zip(cols) {
            if !MESSAGE_PROPS.contains(&col.prop_id()) {
                continue;
            }
            if let Some(v) = v
                && let Ok(pv) = table.read_column(&v, col.prop_type())
            {
                vals.push((col.prop_id(), pv));
            }
        }
    }
    // A contents table without the subject column: read the properties from the message itself.
    if !vals.iter().any(|(id, _)| *id == PR_SUBJECT)
        && let Ok(entry) = store
            .properties()
            .make_entry_id(NodeId::from(u32::from(row.id())))
        && let Ok(msg) = store.open_message(&entry, Some(MESSAGE_PROPS))
    {
        for id in MESSAGE_PROPS {
            if let Some(v) = msg.properties().get(*id) {
                vals.push((*id, v.clone()));
            }
        }
    }
    let get = |id: u16| vals.iter().find(|(i, _)| *i == id).map(|(_, v)| v);
    let flags = get(PR_MESSAGE_FLAGS).and_then(int).unwrap_or(0);
    MsgRow {
        folder: String::new(),
        subject: get(PR_SUBJECT).and_then(subject).unwrap_or_default(),
        from: get(PR_SENT_REPRESENTING_NAME)
            .or(get(PR_SENDER_NAME))
            .and_then(text)
            .unwrap_or_default(),
        to: get(PR_DISPLAY_TO).and_then(text).unwrap_or_default(),
        date: get(PR_MESSAGE_DELIVERY_TIME)
            .or(get(PR_CLIENT_SUBMIT_TIME))
            .and_then(time)
            .unwrap_or_default(),
        size: get(PR_MESSAGE_SIZE).and_then(int).unwrap_or(0),
        has_attachments: flags & i64::from(MSGFLAG_HASATTACH) != 0
            || get(PR_HASATTACH).and_then(int) == Some(1),
    }
}

fn folder_matches(f: &FolderRow, want: &str) -> bool {
    f.path.eq_ignore_ascii_case(want) || f.name.eq_ignore_ascii_case(want)
}

/// Every message (optionally of one folder, optionally matching `contains`) up to `limit`; returns (rows, more).
fn collect(
    ctx: &Ctx,
    store: &Rc<dyn Store>,
    folders: &[FolderRow],
    folder: Option<&str>,
    contains: Option<&str>,
    limit: usize,
) -> Result<(Vec<MsgRow>, bool), FmtError> {
    if let Some(want) = folder
        && !folders.iter().any(|f| folder_matches(f, want))
    {
        let names: Vec<&str> = folders.iter().map(|f| f.path.as_str()).collect();
        return Err(FmtError::Args(format!(
            "no folder `{want}`; folders: {}",
            names.join(", ")
        )));
    }
    let mut rows = Vec::new();
    let mut more = false;
    for f in folders
        .iter()
        .filter(|f| folder.is_none_or(|w| folder_matches(f, w)))
    {
        messages(ctx, store, f, |m| {
            if contains.is_some_and(|c| {
                !contains_ci(&m.subject, c) && !contains_ci(&m.from, c) && !contains_ci(&m.to, c)
            }) {
                return true;
            }
            if rows.len() >= limit {
                more = true;
                return false;
            }
            rows.push(m);
            true
        })?;
        if more {
            break;
        }
    }
    Ok((rows, more))
}

/// The plain-text body of message node `id`: PR_BODY, else PR_HTML with tags stripped; empty when unreadable.
fn body(store: &Rc<dyn Store>, id: u32) -> String {
    let Ok(entry) = store.properties().make_entry_id(NodeId::from(id)) else {
        return String::new();
    };
    let Ok(msg) = store.open_message(&entry, Some(&[PR_BODY, PR_HTML])) else {
        return String::new();
    };
    let props = msg.properties();
    if let Some(b) = props
        .get(PR_BODY)
        .and_then(text)
        .filter(|b| !b.trim().is_empty())
    {
        return b.replace("\r\n", "\n").trim_end_matches('\0').to_string();
    }
    let html = match props.get(PR_HTML) {
        Some(PropertyValue::Binary(b)) => String::from_utf8_lossy(b.buffer()).into_owned(),
        Some(v) => text(v).unwrap_or_default(),
        None => String::new(),
    };
    crate::msg::strip_html(&html)
}

/// One `folder <path>, message N "Subject"` unit per message: From/To/Date/Subject lines, then the plain body.
fn text_units(ctx: &Ctx, store: &Rc<dyn Store>) -> Result<Vec<TextUnit>, FmtError> {
    let (_, folders) = folders(ctx, store)?;
    let mut out = Vec::new();
    let (mut n, mut bytes) = (0usize, 0usize);
    for f in &folders {
        let Some(table) = f.folder.contents_table() else {
            continue;
        };
        for row in table.rows_matrix() {
            ctx.check_deadline()?;
            if bytes > ctx.max_text {
                return Ok(out);
            }
            n += 1;
            let m = read_row(store, table.as_ref(), row);
            let mut t = format!(
                "From: {}\nTo: {}\nDate: {}\nSubject: {}\n",
                m.from, m.to, m.date, m.subject
            );
            let b = body(store, u32::from(row.id()));
            if !b.is_empty() {
                t.push('\n');
                t.push_str(b.trim_end());
            }
            bytes += t.len();
            out.push(TextUnit::lines(
                format!("folder {}, message {n} \"{}\"", f.path, m.subject),
                t,
            ));
        }
    }
    Ok(out)
}

impl Format for Pst {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(MAGIC) { 95 } else { 0 }
    }

    fn has_text(&self) -> bool {
        true
    }

    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        let store = open(path)?;
        guarded("pst", || text_units(ctx, &store))
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "folder": {"type": "string", "description": "Folder name or path as inspect lists it (e.g. `Inbox` or `Top of Outlook data file/Inbox`); omit for all folders"},
                "contains": {"type": "string", "description": "Case-insensitive text in subject, sender or To line"},
                "limit": {"type": "integer", "minimum": 1, "description": "Most messages returned (default 500)"}}}),
            Op::Convert => json!({"type": "object", "properties": {
                "folder": {"type": "string", "description": "Only this folder"},
                "limit": {"type": "integer", "minimum": 1, "description": "Most messages written (default: all)"}}}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let store = open(path)?;
        guarded("pst", || {
            let (name, folders) = folders(ctx, &store)?;
            let truncated = folders.len() > ctx.max_rows;
            let total: i64 = folders.iter().map(|f| f.count).sum();
            let list: Vec<Value> = folders
                .iter()
                .take(ctx.max_rows)
                .map(|f| json!({"path": f.path, "name": f.name, "depth": f.depth, "messages": f.count, "unread": f.unread}))
                .collect();
            let summary = json!({
                "store": name,
                "kind": if formats::ext_of(path) == "ost" { "ost" } else { "pst" },
                "encoding": flavour(path),
                "folder_count": folders.len(),
                "message_count": total,
                "folders": list,
            });
            Ok(OpResult {
                summary,
                outputs: vec![],
                truncated,
            })
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let limit = arg_usize(args, "limit")?
            .unwrap_or(ctx.max_rows)
            .clamp(1, ctx.max_rows.max(1));
        let store = open(path)?;
        guarded("pst", || {
            let (_, folders) = folders(ctx, &store)?;
            let (rows, more) = collect(
                ctx,
                &store,
                &folders,
                arg_str(args, "folder"),
                arg_str(args, "contains"),
                limit,
            )?;
            let summary = json!({
                "count": rows.len(),
                "more": more,
                "messages": rows.iter().map(MsgRow::to_json).collect::<Vec<_>>(),
            });
            Ok(OpResult {
                summary,
                outputs: vec![],
                truncated: more,
            })
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let to = to.trim().trim_start_matches('.').to_ascii_lowercase();
        if to != "csv" && to != "json" {
            return Err(FmtError::Unsupported(format!(
                "pst converts to csv, json; not `{to}`"
            )));
        }
        let limit = arg_usize(args, "limit")?.unwrap_or(usize::MAX).max(1);
        let store = open(path)?;
        guarded("pst", || {
            let (name, folders) = folders(ctx, &store)?;
            let (rows, more) =
                collect(ctx, &store, &folders, arg_str(args, "folder"), None, limit)?;
            let out = ctx.out_path(&stem(path), &to);
            if to == "csv" {
                let headers: Vec<String> = [
                    "folder",
                    "subject",
                    "from",
                    "to",
                    "date",
                    "size",
                    "has_attachments",
                ]
                .map(String::from)
                .to_vec();
                let table: Vec<Vec<String>> = rows
                    .iter()
                    .map(|m| {
                        vec![
                            m.folder.clone(),
                            m.subject.clone(),
                            m.from.clone(),
                            m.to.clone(),
                            m.date.clone(),
                            m.size.to_string(),
                            m.has_attachments.to_string(),
                        ]
                    })
                    .collect();
                formats::table::write_csv(&headers, &table, &out)?;
            } else {
                let v = json!({
                    "store": name,
                    "folders": folders.iter().map(|f| json!({"path": f.path, "messages": f.count, "unread": f.unread})).collect::<Vec<_>>(),
                    "messages": rows.iter().map(MsgRow::to_json).collect::<Vec<_>>(),
                });
                write_json(&v, &out)?;
            }
            let summary = json!({"to": to, "path": out.display().to_string(), "messages": rows.len(), "more": more});
            Ok(OpResult {
                summary,
                outputs: vec![Output::file(&out)],
                truncated: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pst_text_units_per_message() {
        let dir = tempfile::tempdir().unwrap();
        let gz = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dist-list.pst.gz");
        let p = dir.path().join("dist-list.pst");
        let mut d = flate2::read::GzDecoder::new(std::fs::File::open(gz).unwrap());
        std::io::copy(&mut d, &mut std::fs::File::create(&p).unwrap()).unwrap();
        let c = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        let units = Pst.text(&c, &p).unwrap();
        assert_eq!(units.len(), 3);
        assert_eq!(
            units[0].loc.as_deref(),
            Some("folder Calendar, message 1 \"Test appointment\"")
        );
        assert!(units[0].numbered);
        assert!(
            units[0].text.contains("Subject: Test appointment\n"),
            "{}",
            units[0].text
        );
        assert!(units[0].text.starts_with("From: "));
        assert!(
            units[0].text.ends_with("\n\nThis is a complete test"),
            "{}",
            units[0].text
        );
        assert_eq!(
            units[2].loc.as_deref(),
            Some("folder Contacts, message 3 \"test dist list\"")
        );
    }
}
