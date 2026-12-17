//! Text-level DBC edits that keep every untouched byte: rename a signal, change its scaling/range/unit/comment,
//! add a value-table entry. The result is re-parsed and each edit checked before it is written.

use formats::FmtError;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

use crate::db::{Db, Msg};
use crate::fnum;

static SG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?P<pre>\s*SG_\s+)(?P<name>[A-Za-z0-9_]+)(?P<mid>\s*(?:M|m\d+M?)?\s*:\s*\d+\|\d+@[01][+-]\s*)\((?P<factor>[^,]*),(?P<offset>[^)]*)\)(?P<ws1>\s*)\[(?P<min>[^|]*)\|(?P<max>[^\]]*)\](?P<ws2>\s*)"(?P<unit>[^"]*)"(?P<rest>.*)$"#,
    )
    .expect("signal regex")
});

/// One requested edit.
#[derive(Debug, Clone)]
pub(crate) enum Edit {
    RenameSignal {
        message: String,
        signal: String,
        new_name: String,
    },
    SetSignal {
        message: String,
        signal: String,
        fields: Value,
    },
    AddValue {
        message: String,
        signal: String,
        value: i64,
        label: String,
    },
}

impl Edit {
    pub(crate) fn from_json(v: &Value) -> Result<Self, FmtError> {
        let s = |k: &str| -> Result<String, FmtError> {
            v.get(k)
                .and_then(|x| match x {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .filter(|x| !x.is_empty())
                .ok_or_else(|| FmtError::Args(format!("edit {v}: `{k}` is required")))
        };
        match v.get("op").and_then(Value::as_str).unwrap_or("") {
            "rename_signal" => Ok(Edit::RenameSignal {
                message: s("message")?,
                signal: s("signal")?,
                new_name: s("new_name")?,
            }),
            "set_signal" => {
                let mut fields = serde_json::Map::new();
                for k in ["factor", "offset", "min", "max", "unit", "comment"] {
                    if let Some(x) = v.get(k) {
                        fields.insert(k.into(), x.clone());
                    }
                }
                if fields.is_empty() {
                    return Err(FmtError::Args(
                        "set_signal needs one of factor, offset, min, max, unit, comment".into(),
                    ));
                }
                Ok(Edit::SetSignal {
                    message: s("message")?,
                    signal: s("signal")?,
                    fields: Value::Object(fields),
                })
            }
            "add_value" => Ok(Edit::AddValue {
                message: s("message")?,
                signal: s("signal")?,
                value: v
                    .get("value")
                    .and_then(|x| {
                        x.as_i64()
                            .or_else(|| x.as_str().and_then(|t| t.trim().parse().ok()))
                    })
                    .ok_or_else(|| FmtError::Args("add_value needs an integer `value`".into()))?,
                label: s("label")?,
            }),
            other => Err(FmtError::Args(format!(
                "unknown edit op {other:?}: expected rename_signal, set_signal or add_value"
            ))),
        }
    }
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
}

fn num_field(fields: &Value, k: &str) -> Result<Option<f64>, FmtError> {
    match fields.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(Value::String(s)) => s
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| FmtError::Args(format!("`{k}` must be a number"))),
        Some(v) => Err(FmtError::Args(format!("`{k}` must be a number, got {v}"))),
    }
}

fn clean_text(s: &str) -> String {
    s.replace('"', "'")
}

/// Lines with their terminators.
fn lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Split a line into its body and its line terminator.
fn split_eol(l: &str) -> (&str, &str) {
    let body = l.trim_end_matches(['\n', '\r']);
    (body, &l[body.len()..])
}

/// Index of the `SG_` line for (`raw_id`, `name`).
fn find_sg_line(ls: &[String], raw_id: u32, name: &str) -> Option<usize> {
    let mut cur: Option<u64> = None;
    for (i, l) in ls.iter().enumerate() {
        let t = l.trim_start();
        if let Some(rest) = t.strip_prefix("BO_ ") {
            cur = rest.split_whitespace().next().and_then(|x| x.parse().ok());
            continue;
        }
        if t.starts_with("SG_ ") {
            if cur == Some(u64::from(raw_id)) {
                if let Some(c) = SG_RE.captures(l.trim_end_matches(['\n', '\r'])) {
                    if &c["name"] == name {
                        return Some(i);
                    }
                }
            }
        } else if !t.trim().is_empty() {
            cur = None;
        }
    }
    None
}

/// Replace whole-word `old` with `new` outside quoted strings on statement lines of `kinds` that reference `raw_id`.
fn rename_refs(ls: &mut [String], raw_id: u32, old: &str, new: &str) -> usize {
    const KINDS: [&str; 8] = [
        "CM_",
        "VAL_",
        "BA_",
        "BA_REL_",
        "SIG_VALTYPE_",
        "SG_MUL_VAL_",
        "SIG_GROUP_",
        "SIG_TYPE_REF_",
    ];
    let id = raw_id.to_string();
    let mut in_quote = false;
    let mut changed = 0;
    for l in ls.iter_mut() {
        let starts_stmt = !in_quote;
        let first = l.split_whitespace().next().unwrap_or("");
        let eligible = starts_stmt && KINDS.contains(&first);
        let mut out = String::with_capacity(l.len());
        let mut seen_id = false;
        let mut word = String::new();
        let flush =
            |word: &mut String, out: &mut String, seen_id: &mut bool, changed: &mut usize| {
                if word.is_empty() {
                    return;
                }
                if eligible && *seen_id && word == old {
                    out.push_str(new);
                    *changed += 1;
                } else {
                    if eligible && word == &id {
                        *seen_id = true;
                    }
                    out.push_str(word);
                }
                word.clear();
            };
        for c in l.chars() {
            if in_quote {
                out.push(c);
                if c == '"' {
                    in_quote = false;
                }
                continue;
            }
            if c.is_ascii_alphanumeric() || c == '_' {
                word.push(c);
            } else {
                flush(&mut word, &mut out, &mut seen_id, &mut changed);
                out.push(c);
                if c == '"' {
                    in_quote = true;
                }
            }
        }
        flush(&mut word, &mut out, &mut seen_id, &mut changed);
        *l = out;
    }
    changed
}

/// Byte range of the statement starting at line `i` (until the first `;` outside quotes).
fn statement_end(ls: &[String], i: usize) -> usize {
    let mut in_quote = false;
    for (j, l) in ls.iter().enumerate().skip(i) {
        for c in l.chars() {
            if c == '"' {
                in_quote = !in_quote;
            } else if c == ';' && !in_quote {
                return j;
            }
        }
    }
    ls.len() - 1
}

/// Statement start lines (outside quotes) whose tokens begin with `prefix` tokens.
fn find_stmt(ls: &[String], prefix: &[&str]) -> Option<usize> {
    let mut in_quote = false;
    for (i, l) in ls.iter().enumerate() {
        if !in_quote {
            let toks: Vec<&str> = l.split_whitespace().take(prefix.len()).collect();
            if toks.len() == prefix.len() && toks.iter().zip(prefix).all(|(a, b)| a == b) {
                return Some(i);
            }
        }
        for c in l.chars() {
            if c == '"' {
                in_quote = !in_quote;
            }
        }
    }
    None
}

/// Last statement line starting with one of `kinds`, as the index of its last line.
fn last_stmt_of(ls: &[String], kinds: &[&str]) -> Option<usize> {
    let mut in_quote = false;
    let mut last = None;
    for (i, l) in ls.iter().enumerate() {
        if !in_quote && kinds.contains(&l.split_whitespace().next().unwrap_or("")) {
            last = Some(statement_end(ls, i));
        }
        for c in l.chars() {
            if c == '"' {
                in_quote = !in_quote;
            }
        }
    }
    last
}

/// Insert a new statement line after the last statement of `after_kinds`, else at the end.
fn insert_stmt(ls: &mut Vec<String>, after_kinds: &[&str], line: String, nl: &str) {
    match last_stmt_of(ls, after_kinds) {
        Some(j) => {
            let mut l = line;
            l.push_str(nl);
            ls.insert(j + 1, l);
        }
        None => {
            if let Some(last) = ls.last_mut() {
                if !last.ends_with('\n') {
                    last.push_str(nl);
                }
            }
            ls.push(format!("{line}{nl}"));
        }
    }
}

/// Apply `edits` to `text`; returns the new text and a per-edit change log. Fails without writing on any error.
pub(crate) fn apply(text: &str, db: &Db, edits: &[Edit]) -> Result<(String, Vec<Value>), FmtError> {
    let nl = eol(text);
    let mut ls = lines(text);
    let mut log = Vec::new();
    // Renames within this batch: later edits may refer to a signal by its new name.
    let mut renamed: Vec<(u32, String, String)> = Vec::new();
    for e in edits {
        let (mkey, skey) = match e {
            Edit::RenameSignal {
                message, signal, ..
            }
            | Edit::SetSignal {
                message, signal, ..
            }
            | Edit::AddValue {
                message, signal, ..
            } => (message, signal),
        };
        let m: &Msg = db
            .find_message(mkey)
            .ok_or_else(|| FmtError::Args(format!("no message {mkey:?}")))?;
        let raw = m.raw_id();
        let sname = renamed
            .iter()
            .find(|(r, _, new)| *r == raw && new == skey)
            .map(|(_, old, _)| old.clone())
            .unwrap_or_else(|| skey.clone());
        let sig = m
            .signal(&sname)
            .ok_or_else(|| FmtError::Args(format!("message {} has no signal {skey:?}", m.name)))?;
        let cur_name = renamed
            .iter()
            .find(|(r, old, _)| *r == raw && *old == sig.name)
            .map(|(_, _, new)| new.clone())
            .unwrap_or_else(|| sig.name.clone());
        let li = find_sg_line(&ls, raw, &cur_name).ok_or_else(|| {
            FmtError::Parse(format!(
                "SG_ line for {}.{} not found in the text",
                m.name, cur_name
            ))
        })?;
        match e {
            Edit::RenameSignal { new_name, .. } => {
                if !ident_ok(new_name) {
                    return Err(FmtError::Args(format!(
                        "{new_name:?} is not a valid DBC identifier"
                    )));
                }
                if m.signals.iter().any(|s| s.name == *new_name) {
                    return Err(FmtError::Args(format!(
                        "message {} already has a signal {new_name}",
                        m.name
                    )));
                }
                let (body, end) = split_eol(&ls[li]);
                let c = SG_RE
                    .captures(body)
                    .ok_or_else(|| FmtError::Parse("SG_ line".into()))?;
                let r = c.name("name").map(|x| x.range()).unwrap_or(0..0);
                let new_line = format!("{}{}{}{}", &body[..r.start], new_name, &body[r.end..], end);
                ls[li] = new_line;
                let refs = rename_refs(&mut ls, raw, &cur_name, new_name);
                log.push(json!({"op": "rename_signal", "message": m.name, "signal": cur_name, "new_name": new_name, "references_updated": refs}));
                renamed.push((raw, sig.name.clone(), new_name.clone()));
            }
            Edit::SetSignal { fields, .. } => {
                let (body, end) = split_eol(&ls[li]);
                let c = SG_RE
                    .captures(body)
                    .ok_or_else(|| FmtError::Parse("SG_ line".into()))?;
                let mut parts: Vec<(&str, String)> = ["factor", "offset", "min", "max", "unit"]
                    .iter()
                    .map(|k| (*k, c[*k].to_string()))
                    .collect();
                let mut changes = serde_json::Map::new();
                for (k, v) in parts.iter_mut() {
                    if *k == "unit" {
                        if let Some(u) = fields.get("unit") {
                            let u = u
                                .as_str()
                                .ok_or_else(|| FmtError::Args("`unit` must be a string".into()))?;
                            changes.insert("unit".into(), json!({"before": v.clone(), "after": u}));
                            *v = clean_text(u);
                        }
                    } else if let Some(x) = num_field(fields, k)? {
                        changes.insert((*k).into(), json!({"before": v.trim(), "after": fnum(x)}));
                        *v = fnum(x);
                    }
                }
                let g = |k: &str| {
                    parts
                        .iter()
                        .find(|(n, _)| *n == k)
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("")
                };
                let new_line = format!(
                    "{}{}{}({},{}){}[{}|{}]{}\"{}\"{}{}",
                    &c["pre"],
                    &c["name"],
                    &c["mid"],
                    g("factor"),
                    g("offset"),
                    &c["ws1"],
                    g("min"),
                    g("max"),
                    &c["ws2"],
                    g("unit"),
                    &c["rest"],
                    end
                );
                ls[li] = new_line;
                if let Some(cm) = fields.get("comment") {
                    let cm = cm
                        .as_str()
                        .ok_or_else(|| FmtError::Args("`comment` must be a string".into()))?;
                    let idt = raw.to_string();
                    match find_stmt(&ls, &["CM_", "SG_", &idt, &cur_name]) {
                        Some(i) => {
                            let j = statement_end(&ls, i);
                            let joined: String = ls[i..=j].concat();
                            let q1 = joined
                                .find('"')
                                .ok_or_else(|| FmtError::Parse("CM_ without text".into()))?;
                            let q2 = joined
                                .rfind('"')
                                .filter(|&q| q > q1)
                                .ok_or_else(|| FmtError::Parse("CM_ text".into()))?;
                            let before = joined[q1 + 1..q2].to_string();
                            let new_stmt =
                                format!("{}{}{}", &joined[..=q1], clean_text(cm), &joined[q2..]);
                            ls.splice(i..=j, [new_stmt]);
                            changes
                                .insert("comment".into(), json!({"before": before, "after": cm}));
                        }
                        None => {
                            insert_stmt(
                                &mut ls,
                                &["CM_"],
                                format!("CM_ SG_ {raw} {cur_name} \"{}\";", clean_text(cm)),
                                nl,
                            );
                            changes.insert(
                                "comment".into(),
                                json!({"before": Value::Null, "after": cm}),
                            );
                        }
                    }
                }
                log.push(json!({"op": "set_signal", "message": m.name, "signal": cur_name, "changes": changes}));
            }
            Edit::AddValue { value, label, .. } => {
                let idt = raw.to_string();
                let label = clean_text(label);
                match find_stmt(&ls, &["VAL_", &idt, &cur_name]) {
                    Some(i) => {
                        let j = statement_end(&ls, i);
                        let joined: String = ls[i..=j].concat();
                        let semi = joined
                            .rfind(';')
                            .ok_or_else(|| FmtError::Parse("VAL_ without ';'".into()))?;
                        // Existing entry for this value: replace its label.
                        let re = Regex::new(&format!(
                            r#"(\s){}\s+"([^"]*)""#,
                            regex::escape(&value.to_string())
                        ))
                        .map_err(|e| FmtError::Other(e.to_string()))?;
                        let (new_stmt, before) = if let Some(c) = re.captures(&joined) {
                            let all = c.get(0).map(|x| x.range()).unwrap_or(0..0);
                            let before = c[2].to_string();
                            (
                                format!(
                                    "{}{}{} \"{}\"{}",
                                    &joined[..all.start],
                                    &c[1],
                                    value,
                                    label,
                                    &joined[all.end..]
                                ),
                                Some(before),
                            )
                        } else {
                            let head = joined[..semi].trim_end();
                            (
                                format!("{head} {value} \"{label}\" {}", &joined[semi..]),
                                None,
                            )
                        };
                        ls.splice(i..=j, [new_stmt]);
                        log.push(json!({"op": "add_value", "message": m.name, "signal": cur_name, "value": value, "label": label, "replaced": before}));
                    }
                    None => {
                        insert_stmt(
                            &mut ls,
                            &["VAL_", "BA_", "CM_"],
                            format!("VAL_ {raw} {cur_name} {value} \"{label}\" ;"),
                            nl,
                        );
                        log.push(json!({"op": "add_value", "message": m.name, "signal": cur_name, "value": value, "label": label, "replaced": Value::Null}));
                    }
                }
            }
        }
    }
    Ok((ls.concat(), log))
}

/// Re-parse `text` and check every edit is visible in the parsed model.
pub(crate) fn verify(text: &str, before: &Db, edits: &[Edit]) -> Result<Db, FmtError> {
    let db = Db::parse_text(text)
        .map_err(|e| FmtError::Other(format!("edited DBC does not re-parse: {e}")))?;
    if db.msgs.len() != before.msgs.len() || db.signal_count() != before.signal_count() {
        return Err(FmtError::Other(
            "edited DBC lost messages or signals; nothing written".into(),
        ));
    }
    // Renames done so far: later edits may name a signal by its old or its new name.
    let mut names: Vec<(String, String, String)> = Vec::new();
    let resolve = |names: &[(String, String, String)], message: &str, signal: &str| -> String {
        names
            .iter()
            .find(|(m, old, _)| m == message && old == signal)
            .map(|(_, _, new)| new.clone())
            .unwrap_or_else(|| signal.to_string())
    };
    for e in edits {
        let check = |ok: bool, what: String| {
            if ok {
                Ok(())
            } else {
                Err(FmtError::Other(format!("edit not applied: {what}")))
            }
        };
        match e {
            Edit::RenameSignal {
                message,
                signal,
                new_name,
            } => {
                let m = db
                    .find_message(message)
                    .ok_or_else(|| FmtError::Other("message vanished".into()))?;
                check(
                    m.signal(new_name).is_some() && m.signal(signal).is_none(),
                    format!("rename {signal} → {new_name}"),
                )?;
                names.push((message.clone(), signal.clone(), new_name.clone()));
            }
            Edit::SetSignal {
                message,
                signal,
                fields,
            } => {
                let m = db
                    .find_message(message)
                    .ok_or_else(|| FmtError::Other("message vanished".into()))?;
                let signal = &resolve(&names, message, signal);
                let s = m.signal(signal).ok_or_else(|| {
                    FmtError::Other(format!("signal {signal} missing after edit"))
                })?;
                for (k, cur) in [
                    ("factor", s.factor),
                    ("offset", s.offset),
                    ("min", s.min),
                    ("max", s.max),
                ] {
                    if let Some(x) = num_field(fields, k)? {
                        check(
                            (cur - x).abs() <= 1e-9 * x.abs().max(1.0),
                            format!("{signal}.{k} = {x}"),
                        )?;
                    }
                }
                if let Some(u) = fields.get("unit").and_then(Value::as_str) {
                    check(s.unit == clean_text(u), format!("{signal}.unit"))?;
                }
                if let Some(c) = fields.get("comment").and_then(Value::as_str) {
                    check(
                        s.comment.as_deref() == Some(clean_text(c).as_str()),
                        format!("{signal}.comment"),
                    )?;
                }
            }
            Edit::AddValue {
                message,
                signal,
                value,
                label,
            } => {
                let m = db
                    .find_message(message)
                    .ok_or_else(|| FmtError::Other("message vanished".into()))?;
                let signal = &resolve(&names, message, signal);
                let s = m.signal(signal).ok_or_else(|| {
                    FmtError::Other(format!("signal {signal} missing after edit"))
                })?;
                check(
                    s.values
                        .iter()
                        .any(|(k, l)| k == value && *l == clean_text(label)),
                    format!("{signal} value {value}"),
                )?;
            }
        }
    }
    Ok(db)
}
