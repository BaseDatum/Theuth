//! OpenUI fence parser and renderer (`OpenUIFence`).
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/{OpenUIFence,OpenUIFenceImpl,OpenUIFenceShared}.*`.

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use rune::{Cursor, Cx, El, TextStyle, Tx, col, el, hairline, rich, row, text};
use rune_kit::Markdown;
use rune_kit::syntax::SyntaxTheme;
use serde_json::{Map, Value};

use crate::app::State;
use crate::icons;
use crate::session::surface::catalog;
use crate::session::surface::diagrams;
use crate::session::surface::parse::str_hash;
use crate::session::surface::registry::{render_tag, tone_colors, with_builtin_highlighter};
use crate::session::surface::view_fence_fallback;
use crate::theme::{font, tok};
use crate::theme_kit::kit;
use crate::wire::methods::PublishApp;

/// Tooltip/helper text for inert interactive controls inside chat (`OpenUIFenceShared.ts`).
pub const INERT: &str = "This control is static in chat — open as an app to interact.";

const MAX_AST_DEPTH: usize = 32;

/// Derive a slug app name from an OpenUI fence source (`OpenUIFenceShared.ts#appName`).
pub fn app_name(source: &str) -> String {
    for line in source.lines() {
        let trimmed = line.trim();
        for prefix in ["TextContent(", "CardHeader(", "InlineHeader("] {
            if let Some(idx) = trimmed.find(prefix) {
                let after = &trimmed[idx + prefix.len()..];
                if let Some(title) = extract_first_string_literal(after) {
                    let clean = title.trim_start_matches('#').trim();
                    let slug = slugify(clean);
                    if !slug.is_empty() {
                        return slug;
                    }
                }
            }
        }
    }
    format!("reply-{:08x}", fnv1a_32(source.as_bytes()))
}

fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn extract_first_string_literal(s: &str) -> Option<String> {
    let trimmed = s.trim_start();
    if !trimmed.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = trimmed[1..].chars();
    let mut esc = false;
    for ch in chars.by_ref() {
        if esc {
            out.push(match ch {
                'n' => '\n',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                other => other,
            });
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Streaming OpenUI Lang parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Expr {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
    Ident(String),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Call { name: String, args: Vec<Expr> },
}

#[derive(Clone, Debug, Default)]
struct OpenUiDoc {
    bindings: BTreeMap<String, Expr>,
    order: Vec<String>,
    root_expr: Option<Expr>,
    has_diagram: bool,
}

fn expr_has_diagram(expr: &Expr) -> bool {
    match expr {
        Expr::Call { name, args } => {
            name == "AreaChart"
                || catalog::is_diagram_kind(name)
                || args.iter().any(expr_has_diagram)
        }
        Expr::Array(items) => items.iter().any(expr_has_diagram),
        Expr::Object(entries) => entries.iter().any(|(_, v)| expr_has_diagram(v)),
        _ => false,
    }
}

const OPENUI_PARSE_CACHE_CAP: usize = 64;

struct OpenUiParseEntry {
    hash: u64,
    len: usize,
    streaming: bool,
    raw: String,
    result: Result<Arc<OpenUiDoc>, String>,
}

thread_local! {
    static OPENUI_PARSE_CACHE: RefCell<VecDeque<OpenUiParseEntry>> = const { RefCell::new(VecDeque::new()) };
    static OPENUI_REV: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

fn openui_rev(fence_key: &str) -> u64 {
    OPENUI_REV.with(|m| m.borrow().get(fence_key).copied().unwrap_or(0))
}

fn bump_openui_rev(fence_key: &str) {
    OPENUI_REV.with(|m| {
        let mut map = m.borrow_mut();
        if map.len() >= 256 && !map.contains_key(fence_key) {
            map.clear();
        }
        let e = map.entry(fence_key.to_owned()).or_insert(0);
        *e = e.wrapping_add(1);
    });
}

fn fence_root_key(key: &str) -> &str {
    key.split("/root").next().unwrap_or(key)
}

fn parse_openui_cached(source: &str, streaming: bool) -> Result<Arc<OpenUiDoc>, String> {
    let hash = str_hash(source);
    let len = source.len();
    OPENUI_PARSE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|e| {
            e.hash == hash && e.len == len && e.streaming == streaming && e.raw == source
        }) {
            let entry = cache.remove(pos).expect("valid cache index");
            let res = entry.result.clone();
            cache.push_back(entry);
            return res;
        }
        let res = parse_openui(source, streaming).map(Arc::new);
        if cache.len() >= OPENUI_PARSE_CACHE_CAP {
            cache.pop_front();
        }
        cache.push_back(OpenUiParseEntry {
            hash,
            len,
            streaming,
            raw: source.to_owned(),
            result: res.clone(),
        });
        res
    })
}

fn parse_openui(source: &str, streaming: bool) -> Result<OpenUiDoc, String> {
    let mut doc = OpenUiDoc::default();
    let mut had_any = false;

    // Accumulate multi-line statements when parentheses/brackets/braces span lines.
    let statements = split_statements(source);
    let total = statements.len();

    for (idx, stmt) in statements.iter().enumerate() {
        let trimmed = stmt.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        let is_last = idx + 1 == total;

        let parsed = parse_statement(trimmed, streaming && is_last);
        match parsed {
            Ok((maybe_name, expr)) => {
                had_any = true;
                if !doc.has_diagram && expr_has_diagram(&expr) {
                    doc.has_diagram = true;
                }
                if let Some(name) = maybe_name {
                    doc.order.push(name.clone());
                    doc.bindings.insert(name, expr);
                } else {
                    doc.root_expr = Some(expr);
                }
            }
            Err(err) => {
                if streaming && is_last {
                    break;
                }
                if streaming {
                    continue;
                }
                return Err(format!("OpenUI parse error at statement {}: {err}", idx + 1));
            }
        }
    }

    if !had_any {
        return Err("empty OpenUI document".to_owned());
    }
    Ok(doc)
}

fn split_statements(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;

    for line in source.lines() {
        let trimmed = line.trim();
        if depth == 0 && (trimmed.is_empty() || trimmed.starts_with("//")) {
            if !buf.trim().is_empty() {
                out.push(std::mem::take(&mut buf));
            }
            continue;
        }
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(line);

        for ch in line.chars() {
            if in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
            } else {
                match ch {
                    '"' => in_str = true,
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth = (depth - 1).max(0),
                    _ => {}
                }
            }
        }

        if depth == 0 && !in_str && !buf.trim().is_empty() {
            out.push(std::mem::take(&mut buf));
        }
    }

    if !buf.trim().is_empty() {
        out.push(buf);
    }
    out
}

struct Parser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    lenient: bool,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, lenient: bool) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            lenient,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_ident(&mut self) -> Option<String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || (self.pos > start && b == b'.') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos > start {
            Some(self.src[start..self.pos].to_owned())
        } else {
            None
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.skip_ws();
        let quote = self.peek().ok_or_else(|| "unexpected EOF in string".to_owned())?;
        if quote != b'"' && quote != b'\'' {
            return Err("expected string quote".to_owned());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let ch = self.src[self.pos..].chars().next().unwrap();
            self.pos += ch.len_utf8();
            if ch == '\\' {
                if self.pos >= self.bytes.len() {
                    if self.lenient {
                        return Ok(out);
                    }
                    return Err("dangling escape".to_owned());
                }
                let esc = self.src[self.pos..].chars().next().unwrap();
                self.pos += esc.len_utf8();
                out.push(match esc {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '"' => '"',
                    '\'' => '\'',
                    '\\' => '\\',
                    other => other,
                });
            } else if ch as u32 == u32::from(quote) {
                return Ok(out);
            } else {
                out.push(ch);
            }
        }
        if self.lenient {
            Ok(out)
        } else {
            Err("unterminated string".to_owned())
        }
    }

    fn parse_expr(&mut self, depth: usize) -> Result<Expr, String> {
        if depth > MAX_AST_DEPTH {
            return Err("expression nesting too deep".to_owned());
        }
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err("unexpected end of expression".to_owned());
        };
        match b {
            b'"' | b'\'' => Ok(Expr::Str(self.parse_string()?)),
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        break;
                    }
                    if self.pos >= self.bytes.len() {
                        if self.lenient {
                            break;
                        }
                        return Err("unclosed `[`".to_owned());
                    }
                    match self.parse_expr(depth + 1) {
                        Ok(item) => items.push(item),
                        Err(_) if self.lenient => break,
                        Err(e) => return Err(e),
                    }
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else if self.peek() == Some(b']') {
                        self.pos += 1;
                        break;
                    } else if self.lenient {
                        break;
                    } else {
                        return Err("expected `,` or `]`".to_owned());
                    }
                }
                Ok(Expr::Array(items))
            }
            b'{' => {
                self.pos += 1;
                let mut entries = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        break;
                    }
                    if self.pos >= self.bytes.len() {
                        if self.lenient {
                            break;
                        }
                        return Err("unclosed `{`".to_owned());
                    }
                    let key = if matches!(self.peek(), Some(b'"' | b'\'')) {
                        self.parse_string()?
                    } else if let Some(id) = self.parse_ident() {
                        id
                    } else if self.lenient {
                        break;
                    } else {
                        return Err("expected object key".to_owned());
                    };
                    self.skip_ws();
                    if self.peek() == Some(b':') {
                        self.pos += 1;
                    } else if self.lenient {
                        break;
                    } else {
                        return Err("expected `:` after key".to_owned());
                    }
                    let val = match self.parse_expr(depth + 1) {
                        Ok(v) => v,
                        Err(_) if self.lenient => break,
                        Err(e) => return Err(e),
                    };
                    entries.push((key, val));
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else if self.peek() == Some(b'}') {
                        self.pos += 1;
                        break;
                    } else if self.lenient {
                        break;
                    } else {
                        return Err("expected `,` or `}`".to_owned());
                    }
                }
                Ok(Expr::Object(entries))
            }
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                if self.peek() == Some(b'-') {
                    self.pos += 1;
                }
                while self.pos < self.bytes.len()
                    && (self.bytes[self.pos].is_ascii_digit()
                        || matches!(self.bytes[self.pos], b'.' | b'e' | b'E' | b'+' | b'-'))
                {
                    self.pos += 1;
                }
                let raw = &self.src[start..self.pos];
                let num = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid number `{raw}`"))?;
                Ok(Expr::Num(num))
            }
            _ => {
                let ident = self
                    .parse_ident()
                    .ok_or_else(|| format!("unexpected token at offset {}", self.pos))?;
                self.skip_ws();
                if self.peek() == Some(b'(') {
                    self.pos += 1;
                    let mut args = Vec::new();
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(b')') {
                            self.pos += 1;
                            break;
                        }
                        if self.pos >= self.bytes.len() {
                            if self.lenient {
                                break;
                            }
                            return Err(format!("unclosed `(` in {ident}"));
                        }
                        match self.parse_expr(depth + 1) {
                            Ok(arg) => args.push(arg),
                            Err(_) if self.lenient => break,
                            Err(e) => return Err(e),
                        }
                        self.skip_ws();
                        if self.peek() == Some(b',') {
                            self.pos += 1;
                        } else if self.peek() == Some(b')') {
                            self.pos += 1;
                            break;
                        } else if self.lenient {
                            break;
                        } else {
                            return Err(format!("expected `,` or `)` in {ident}"));
                        }
                    }
                    Ok(Expr::Call { name: ident, args })
                } else {
                    match ident.as_str() {
                        "true" => Ok(Expr::Bool(true)),
                        "false" => Ok(Expr::Bool(false)),
                        "null" | "undefined" => Ok(Expr::Null),
                        _ => Ok(Expr::Ident(ident)),
                    }
                }
            }
        }
    }
}

fn parse_statement(stmt: &str, lenient: bool) -> Result<(Option<String>, Expr), String> {
    let mut p = Parser::new(stmt, lenient);
    p.skip_ws();
    let checkpoint = p.pos;
    if let Some(lhs) = p.parse_ident() {
        p.skip_ws();
        if p.peek() == Some(b'=') {
            p.pos += 1;
            let rhs = p.parse_expr(0)?;
            return Ok((Some(lhs), rhs));
        }
    }
    p.pos = checkpoint;
    let expr = p.parse_expr(0)?;
    Ok((None, expr))
}

fn expr_to_json(expr: &Expr, doc: &OpenUiDoc, visited: &mut BTreeSet<String>) -> Value {
    match expr {
        Expr::Str(s) => Value::String(s.clone()),
        Expr::Num(n) => serde_json::Number::from_f64(*n)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Null => Value::Null,
        Expr::Ident(id) => {
            if visited.insert(id.clone()) {
                let res = doc
                    .bindings
                    .get(id)
                    .map(|e| expr_to_json(e, doc, visited))
                    .unwrap_or_else(|| Value::String(id.clone()));
                visited.remove(id);
                res
            } else {
                Value::Null
            }
        }
        Expr::Array(arr) => {
            Value::Array(arr.iter().map(|e| expr_to_json(e, doc, visited)).collect())
        }
        Expr::Object(entries) => {
            let mut map = Map::new();
            for (k, v) in entries {
                map.insert(k.clone(), expr_to_json(v, doc, visited));
            }
            Value::Object(map)
        }
        Expr::Call { name, args } => {
            let mut map = Map::new();
            map.insert("_component".to_owned(), Value::String(name.clone()));
            map.insert(
                "args".to_owned(),
                Value::Array(args.iter().map(|a| expr_to_json(a, doc, visited)).collect()),
            );
            Value::Object(map)
        }
    }
}

fn expr_as_string(expr: &Expr, doc: &OpenUiDoc) -> String {
    let mut v = BTreeSet::new();
    match expr_to_json(expr, doc, &mut v) {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn expr_as_list<'a>(expr: &'a Expr, doc: &'a OpenUiDoc) -> Vec<&'a Expr> {
    match expr {
        Expr::Array(items) => items.iter().collect(),
        Expr::Ident(id) => match doc.bindings.get(id) {
            Some(Expr::Array(items)) => items.iter().collect(),
            Some(other) => vec![other],
            None => Vec::new(),
        },
        other => vec![other],
    }
}

// ---------------------------------------------------------------------------
// Public entry point: view_openui_fence
// ---------------------------------------------------------------------------

/// Frozen public seam: parse and render an `openui` fence with hover/header actions
/// (`Open as app` via `PublishApp` + `Show source` toggle).
pub fn view_openui_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    streaming: bool,
    session_id: &str,
) -> El {
    let parsed = parse_openui_cached(source, streaming);
    let doc = match parsed {
        Ok(d) => d,
        Err(err) => {
            let t = tok(cx);
            if streaming {
                return row()
                    .key(key)
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(el().size(6.0, 6.0).radius(9999.0).fill(t.fg_accent))
                    .child(
                        text("Building view…")
                            .font(sans(11.5, 16.0, 400.0))
                            .color(t.fg_tertiary),
                    );
            }
            return view_fence_fallback(s, cx, key, source, "App unavailable", Some(&err));
        }
    };

    let dark = cx.system_dark();
    let snapshot_mode = crate::snapshot::is_snapshot_mode();
    let src_key = format!("{key}/openui-src");
    let show_src = s.ui.is_open(&src_key);
    let pub_key = format!("{key}/openui-pub");
    let pub_status = s.ui.highlighted(&pub_key).map(str::to_owned);

    let build_body = |cx: &mut Cx<State>, attach_root_key: bool| -> El {
        let t = tok(cx);

        // Top-right toolbar (`Open as app` + `Show source`)
        let mut toolbar = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_end()
            .gap(6.0);

        if let Some(status) = pub_status.as_deref() {
            let is_err = status.starts_with("err|");
            let msg = status
                .strip_prefix("ok|")
                .or_else(|| status.strip_prefix("err|"))
                .unwrap_or(status);
            toolbar = toolbar.child(
                text(msg.to_owned())
                    .font(sans(11.0, 15.0, 500.0))
                    .color(if is_err { t.status_danger_fg } else { t.status_success_fg }),
            );
        }

        if !session_id.is_empty() {
            let sid = session_id.to_owned();
            let name = app_name(source);
            let src_owned = source.to_owned();
            let pk = pub_key.clone();
            let mut open_btn = row()
                .key(format!("{key}/open-app"))
                .items_center()
                .gap(5.0)
                .px(8.0)
                .py(3.5)
                .radius(6.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_default)
                .child(icons::sparkles(12.0, t.fg_accent))
                .child(
                    text("Open as app")
                        .font(sans(11.0, 15.0, 500.0))
                        .color(t.fg_primary),
                );
            if streaming {
                open_btn = open_btn.opacity(0.45);
            } else {
                open_btn = open_btn
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .press_on_return()
                    .label("Open as app")
                    .on_press(move |s: &mut State| {
                        let pk_done = pk.clone();
                        let app_label = name.clone();
                        s.ui.set_highlighted(pk.clone(), "ok|Publishing…");
                        s.rpc.call::<PublishApp>(
                            (sid.clone(), name.clone(), src_owned.clone()),
                            move |s, res, _tx| match res {
                                Ok(doc) => {
                                    let opened = if doc.artifact.name.is_empty() {
                                        app_label
                                    } else {
                                        doc.artifact.name
                                    };
                                    s.ui.set_highlighted(pk_done, format!("ok|Opened {opened}"));
                                }
                                Err(err) => {
                                    s.ui.set_highlighted(pk_done, format!("err|{err}"));
                                }
                            },
                        );
                    });
            }
            toolbar = toolbar.child(open_btn);
        }

        let toggle_src_key = src_key.clone();
        toolbar = toolbar.child(
            row()
                .key(format!("{key}/src-toggle"))
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(3.5)
                .radius(6.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_default)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .press_on_return()
                .label(if show_src { "Hide source" } else { "Show source" })
                .on_press(move |s: &mut State| {
                    s.ui.toggle(toggle_src_key.clone());
                })
                .child(icons::code_2(12.0, t.fg_secondary))
                .child(
                    text(if show_src { "Hide source" } else { "Show source" })
                        .font(sans(11.0, 15.0, 500.0))
                        .color(t.fg_secondary),
                ),
        );

        let mut outer = col().w_full().min_w(0.0).gap(6.0);
        if attach_root_key {
            outer = outer.key(key);
        }
        if !snapshot_mode {
            outer = outer.child(toolbar);
        }

        if show_src {
            let src_view = rune::memo(
                format!("{key}/src-view"),
                (str_hash(source), source.len(), dark),
                || {
                    let t = tok(cx);
                    let k = kit(cx);
                    let syn = SyntaxTheme::from_kit(&k);
                    let spans = with_builtin_highlighter(|hl| {
                        let tokens = hl.highlight(Some("javascript"), source);
                        syn.spans(&tokens, 0)
                    });
                    let code_el = if spans.is_empty() {
                        text(source).font(mono(11.5, 17.0, 400.0)).color(t.fg_primary)
                    } else {
                        rich(source, spans)
                            .font(mono(11.5, 17.0, 400.0))
                            .color(t.fg_primary)
                    };
                    row()
                        .w_full()
                        .min_w(0.0)
                        .padding(10.0)
                        .radius(8.0)
                        .fill(t.bg_layer_1)
                        .border(1.0, t.border_subtle)
                        .scroll_x()
                        .child(code_el)
                },
            );
            outer = outer.child(src_view);
        }

        // Resolve root expression (`root` binding > explicit root_expr > first binding).
        let root = doc
            .bindings
            .get("root")
            .or(doc.root_expr.as_ref())
            .or_else(|| doc.order.first().and_then(|k| doc.bindings.get(k)));

        if let Some(root_expr) = root {
            let mut visited = BTreeSet::new();
            let body = render_expr(
                s,
                cx,
                &doc,
                root_expr,
                &format!("{key}/root"),
                session_id,
                0,
                &mut visited,
            );
            outer = outer.child(body.min_w(0.0));
        }

        if streaming {
            outer = outer.child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(el().size(6.0, 6.0).radius(9999.0).fill(t.fg_accent))
                    .child(
                        text("Streaming OpenUI…")
                            .font(sans(10.5, 14.0, 400.0))
                            .color(t.fg_tertiary),
                    ),
            );
        }

        outer
    };

    if !streaming && !doc.has_diagram {
        let pub_status_hash = pub_status.as_deref().map(str_hash);
        let version = (
            str_hash(source),
            source.len(),
            dark,
            show_src,
            snapshot_mode,
            pub_status_hash,
            openui_rev(key),
            str_hash(session_id),
        );
        rune::memo(key, version, || build_body(cx, false))
    } else {
        build_body(cx, true)
    }
}

// ---------------------------------------------------------------------------
// OpenUI component renderer
// ---------------------------------------------------------------------------

#[inline]
fn sans(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).family(font::SANS)
}

#[inline]
fn mono(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).mono()
}

#[allow(clippy::too_many_arguments)]
fn render_expr(
    s: &State,
    cx: &mut Cx<State>,
    doc: &OpenUiDoc,
    expr: &Expr,
    key: &str,
    session_id: &str,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let t = tok(cx);
    if depth > MAX_AST_DEPTH {
        return el().key(key);
    }

    match expr {
        Expr::Ident(id) => {
            if !visited.insert(id.clone()) {
                return el().key(format!("{key}/cycle"));
            }
            let out = if let Some(target) = doc.bindings.get(id) {
                render_expr(s, cx, doc, target, &format!("{key}/{id}"), session_id, depth + 1, visited)
            } else {
                text(id).font(sans(12.5, 18.0, 400.0)).color(t.fg_primary).wrap()
            };
            visited.remove(id);
            out
        }
        Expr::Str(val) => text(val)
            .key(key)
            .font(sans(13.0, 19.0, 400.0))
            .color(t.fg_primary)
            .wrap(),
        Expr::Num(n) => text(n.to_string())
            .key(key)
            .font(sans(13.0, 19.0, 500.0).features("'tnum' 1"))
            .color(t.fg_primary),
        Expr::Bool(b) => render_tag(cx, if *b { "true" } else { "false" }, "neutral").key(key),
        Expr::Null => el().key(key),
        Expr::Array(items) => {
            let mut list = col().key(key).w_full().min_w(0.0).gap(8.0);
            for (i, item) in items.iter().enumerate() {
                list = list.child(
                    render_expr(s, cx, doc, item, &format!("{key}/{i}"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            list
        }
        Expr::Object(_) => el().key(key),
        Expr::Call { name, args } => {
            render_call(s, cx, doc, name, args, key, session_id, depth, visited)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_call(
    s: &State,
    cx: &mut Cx<State>,
    doc: &OpenUiDoc,
    name: &str,
    args: &[Expr],
    key: &str,
    session_id: &str,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let t = tok(cx);

    // Delegate OpenUI diagram/chart calls directly to `surface::diagrams::render_diagram`.
    let diagram_kind = match name {
        "AreaChart" => Some("LineChart"),
        k if catalog::is_diagram_kind(k) => Some(k),
        _ => None,
    };
    if let Some(kind) = diagram_kind {
        let mut vis = BTreeSet::new();
        let props = openui_diagram_props(kind, args, doc, &mut vis);
        return diagrams::render_diagram(s, cx, kind, &props, key, session_id).min_w(0.0);
    }

    match name {
        "Card" => {
            let children = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut card = col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .padding(14.0)
                .radius(10.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_default);
            for (i, ch) in children.iter().enumerate() {
                card = card.child(
                    render_expr(s, cx, doc, ch, &format!("{key}/c{i}"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            card
        }
        "CardHeader" | "InlineHeader" => {
            let title = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let subtitle = args.get(1).map(|a| expr_as_string(a, doc)).filter(|v| !v.is_empty());
            let mut hdr = col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .pb(6.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text(title)
                        .font(sans(14.0, 19.0, 600.0))
                        .color(t.fg_primary)
                        .wrap(),
                );
            if let Some(sub) = subtitle {
                hdr = hdr.child(
                    text(sub)
                        .font(sans(12.0, 17.0, 400.0))
                        .color(t.fg_secondary)
                        .wrap(),
                );
            }
            hdr
        }
        "Stack" | "SectionBlock" => {
            let children = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let dir = args.get(1).map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let horizontal = dir == "row" || dir == "horizontal";
            let mut box_el = if horizontal {
                row().key(key).w_full().min_w(0.0).flex_wrap().gap(10.0).items_start()
            } else {
                col().key(key).w_full().min_w(0.0).gap(10.0)
            };
            for (i, ch) in children.iter().enumerate() {
                let c = render_expr(s, cx, doc, ch, &format!("{key}/s{i}"), session_id, depth + 1, visited);
                box_el = box_el.child(c.min_w(0.0));
            }
            box_el
        }
        "TextContent" | "MarkDownRenderer" => {
            let src = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let dark = cx.system_dark();
            let version = (str_hash(&src), src.len(), dark);
            rune::memo(key, version, || {
                let k = kit(cx);
                col()
                    .w_full()
                    .min_w(0.0)
                    .child(Markdown::new(src).build(&k))
            })
        }
        "Callout" | "TextCallout" => {
            let variant = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_else(|| "info".to_owned());
            let title = args.get(1).map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let body = args.get(2).map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let (bg, border, fg) = tone_colors(t, &variant);
            let mut inner = col().grow(1.0).min_w(0.0).gap(3.0);
            if !title.is_empty() {
                inner = inner.child(text(title).font(sans(12.5, 18.0, 600.0)).color(fg).wrap());
            }
            if !body.is_empty() {
                inner = inner.child(text(body).font(sans(12.0, 18.0, 400.0)).color(t.fg_primary).wrap());
            }
            row()
                .key(key)
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(8.0)
                .fill(bg)
                .border_sides([0.0, 0.0, 0.0, 3.0], border)
                .child(icons::info(14.0, fg))
                .child(inner)
        }
        "CodeBlock" => {
            let lang = args.first().map(|a| expr_as_string(a, doc));
            let code = args.get(1).map(|a| expr_as_string(a, doc)).unwrap_or_else(|| lang.clone().unwrap_or_default());
            let lang_opt = if args.len() >= 2 { lang.as_deref() } else { None };
            let dark = cx.system_dark();
            let version = (lang_opt.map(str_hash), str_hash(&code), code.len(), dark);
            rune::memo(key, version, || {
                let t = tok(cx);
                let k = kit(cx);
                let syn = SyntaxTheme::from_kit(&k);
                let spans = with_builtin_highlighter(|hl| {
                    let tokens = hl.highlight(lang_opt, &code);
                    syn.spans(&tokens, 0)
                });
                let el_code = if spans.is_empty() {
                    text(code).font(mono(12.0, 18.0, 400.0)).color(t.fg_primary)
                } else {
                    rich(code, spans).font(mono(12.0, 18.0, 400.0)).color(t.fg_primary)
                };
                row()
                    .w_full()
                    .min_w(0.0)
                    .padding(10.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .scroll_x()
                    .child(el_code)
            })
        }
        "Separator" => row()
            .key(key)
            .w_full()
            .py(4.0)
            .child(hairline(t.border_subtle).w_full()),
        "Tag" => {
            let lbl = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let tone = args.get(1).map(|a| expr_as_string(a, doc)).unwrap_or_else(|| "neutral".to_owned());
            render_tag(cx, &lbl, &tone).key(key)
        }
        "TagBlock" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut r = row().key(key).w_full().min_w(0.0).flex_wrap().gap(6.0);
            for (i, it) in items.iter().enumerate() {
                match it {
                    Expr::Call { name, .. } if name == "Tag" => {
                        r = r.child(render_expr(s, cx, doc, it, &format!("{key}/t{i}"), session_id, depth + 1, visited));
                    }
                    _ => {
                        let lbl = expr_as_string(it, doc);
                        if !lbl.is_empty() {
                            r = r.child(render_tag(cx, &lbl, "neutral").key(format!("{key}/t{i}")));
                        }
                    }
                }
            }
            r
        }
        "MetricIndicatorInline" => {
            let label = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let val = args.get(1).map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let delta = args.get(2).map(|a| expr_as_string(a, doc)).filter(|v| !v.is_empty());
            let mut r = row()
                .key(key)
                .w_fit()
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(6.0)
                .radius(7.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(text(label).font(sans(11.5, 15.0, 500.0)).color(t.fg_secondary))
                .child(text(val).font(sans(14.0, 18.0, 600.0).features("'tnum' 1")).color(t.fg_primary));
            if let Some(d) = delta {
                r = r.child(render_tag(cx, &d, "info"));
            }
            r
        }
        "Table" => {
            let cols = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let rows_expr = args.get(1).map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let headers: Vec<String> = cols
                .iter()
                .map(|c| match c {
                    Expr::Call { name, args } if name == "Col" => {
                        args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default()
                    }
                    other => expr_as_string(other, doc),
                })
                .collect();

            let mut tbl = col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .radius(8.0)
                .clip_rounded(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .scroll_x();

            if !headers.is_empty() {
                let mut hrow = row()
                    .w_full()
                    .min_w(0.0)
                    .fill(t.bg_layer_2.alpha(0.45))
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_default);
                for (ci, h) in headers.iter().enumerate() {
                    hrow = hrow.child(
                        row()
                            .key(format!("{key}/th{ci}"))
                            .grow(1.0)
                            .min_w(72.0)
                            .px(10.0)
                            .py(7.0)
                            .child(text(h.clone()).font(sans(11.0, 15.0, 600.0)).color(t.fg_secondary)),
                    );
                }
                tbl = tbl.child(hrow);
            }

            for (ri, r_expr) in rows_expr.iter().enumerate() {
                let cells = expr_as_list(r_expr, doc);
                let mut rrow = row().key(format!("{key}/tr{ri}")).w_full().min_w(0.0);
                if ri > 0 {
                    rrow = rrow.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
                }
                for (ci, cell) in cells.iter().enumerate() {
                    let val = expr_as_string(cell, doc);
                    rrow = rrow.child(
                        row()
                            .key(format!("{key}/td{ri}_{ci}"))
                            .grow(1.0)
                            .min_w(72.0)
                            .px(10.0)
                            .py(7.0)
                            .child(text(val).font(sans(12.0, 17.0, 400.0)).color(t.fg_primary).wrap()),
                    );
                }
                tbl = tbl.child(rrow);
            }
            tbl
        }
        "Tabs" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            if items.is_empty() {
                return el().key(key);
            }
            let state_key = format!("{key}/tab");
            let active = s.ui.highlighted_index(&state_key).min(items.len() - 1);

            let mut bar = row()
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .scroll_x();
            let mut panels: Vec<Option<&Expr>> = Vec::with_capacity(items.len());

            for (idx, it) in items.iter().enumerate() {
                let (label, body) = match it {
                    Expr::Call { name, args } if name == "TabItem" => (
                        args.first().map(|a| expr_as_string(a, doc)).unwrap_or_else(|| format!("Tab {}", idx + 1)),
                        args.get(1),
                    ),
                    other => (format!("Tab {}", idx + 1), Some(*other)),
                };
                panels.push(body);
                let is_active = idx == active;
                let sk = state_key.clone();
                let fk = fence_root_key(key).to_owned();
                let mut tab_btn = row()
                    .key(format!("{key}/t{idx}"))
                    .px(10.0)
                    .py(7.0)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2.alpha(0.5))
                    .press_on_return()
                    .label(label.clone())
                    .on_press(move |s: &mut State| {
                        s.ui.set_highlighted_index(sk.clone(), idx);
                        bump_openui_rev(&fk);
                    })
                    .child(
                        text(label)
                            .font(sans(12.0, 16.0, if is_active { 600.0 } else { 400.0 }))
                            .color(if is_active { t.fg_primary } else { t.fg_secondary }),
                    );
                if is_active {
                    tab_btn = tab_btn.border_sides([0.0, 0.0, 2.0, 0.0], t.fg_accent);
                }
                bar = bar.child(tab_btn);
            }

            let mut container = col().key(key).w_full().min_w(0.0).gap(10.0).child(bar);
            if let Some(Some(body)) = panels.get(active) {
                container = container.child(
                    render_expr(s, cx, doc, body, &format!("{key}/p{active}"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            container
        }
        "Accordion" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut list = col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .radius(8.0)
                .clip_rounded(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle);

            for (idx, it) in items.iter().enumerate() {
                let (title, body) = match it {
                    Expr::Call { name, args } if name == "AccordionItem" => (
                        args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default(),
                        args.get(1),
                    ),
                    other => (expr_as_string(other, doc), None),
                };
                let ak = format!("{key}/a{idx}");
                let open = s.ui.is_open(&ak);
                let tk = ak.clone();
                let fk = fence_root_key(key).to_owned();
                let mut hdr = row()
                    .key(format!("{ak}/h"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .px(12.0)
                    .py(8.0)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2.alpha(0.5))
                    .press_on_return()
                    .label(title.clone())
                    .on_press(move |s: &mut State| {
                        s.ui.toggle(tk.clone());
                        bump_openui_rev(&fk);
                    })
                    .child(text(title).font(sans(12.5, 18.0, 500.0)).color(t.fg_primary).wrap())
                    .child(if open {
                        icons::chevron_down(13.0, t.fg_secondary)
                    } else {
                        icons::chevron_right(13.0, t.fg_secondary)
                    });
                if idx > 0 {
                    hdr = hdr.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
                }
                list = list.child(hdr);
                if open {
                    if let Some(b) = body {
                        list = list.child(
                            col()
                                .w_full()
                                .min_w(0.0)
                                .px(12.0)
                                .py(8.0)
                                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                                .child(
                                    render_expr(s, cx, doc, b, &format!("{ak}/b"), session_id, depth + 1, visited)
                                        .min_w(0.0),
                                ),
                        );
                    }
                }
            }
            list
        }
        "Steps" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut list = col().key(key).w_full().min_w(0.0).gap(8.0);
            for (idx, it) in items.iter().enumerate() {
                let (title, detail) = match it {
                    Expr::Call { name, args } if name == "StepsItem" => (
                        args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default(),
                        args.get(1).map(|a| expr_as_string(a, doc)).filter(|v| !v.is_empty()),
                    ),
                    other => (expr_as_string(other, doc), None),
                };
                let mut body = col().grow(1.0).min_w(0.0).gap(2.0).child(
                    text(title).font(sans(12.5, 18.0, 500.0)).color(t.fg_primary).wrap(),
                );
                if let Some(d) = detail {
                    body = body.child(text(d).font(sans(12.0, 17.0, 400.0)).color(t.fg_secondary).wrap());
                }
                list = list.child(
                    row()
                        .key(format!("{key}/st{idx}"))
                        .w_full()
                        .min_w(0.0)
                        .items_start()
                        .gap(8.0)
                        .child(
                            row()
                                .size(20.0, 20.0)
                                .radius(9999.0)
                                .items_center()
                                .justify_center()
                                .fill(t.status_info_bg)
                                .child(
                                    text(format!("{}", idx + 1))
                                        .font(sans(11.0, 14.0, 600.0).features("'tnum' 1"))
                                        .color(t.status_info_fg),
                                ),
                        )
                        .child(body),
                );
            }
            list
        }
        "EntityList" | "ListBlock" | "FollowUpBlock" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut list = col().key(key).w_full().min_w(0.0).gap(6.0);
            for (idx, it) in items.iter().enumerate() {
                list = list.child(
                    render_expr(s, cx, doc, it, &format!("{key}/li{idx}"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            list
        }
        "ListItem" => {
            let title = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let subtitle = args.get(1).map(|a| expr_as_string(a, doc)).filter(|v| !v.is_empty());
            let mut item = col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(7.0)
                .radius(7.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .gap(2.0)
                .child(text(title).font(sans(12.5, 18.0, 500.0)).color(t.fg_primary).wrap());
            if let Some(sub) = subtitle {
                item = item.child(text(sub).font(sans(11.5, 16.0, 400.0)).color(t.fg_secondary).wrap());
            }
            item
        }
        "Buttons" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut bar = row().key(key).w_full().min_w(0.0).flex_wrap().gap(8.0);
            for (idx, it) in items.iter().enumerate() {
                bar = bar.child(render_expr(s, cx, doc, it, &format!("{key}/b{idx}"), session_id, depth + 1, visited));
            }
            bar
        }
        "Button" | "IconButton" => {
            let label = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_else(|| name.to_owned());
            let variant = args.get(2).map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let is_primary = variant == "primary";
            row()
                .key(key)
                .w_fit()
                .items_center()
                .px(10.0)
                .py(6.0)
                .radius(7.0)
                .fill(if is_primary { t.fg_accent } else { t.bg_layer_1 })
                .border(1.0, if is_primary { t.fg_accent } else { t.border_default })
                .opacity(0.75)
                .label(format!("{label} — {INERT}"))
                .child(
                    text(label)
                        .font(sans(12.0, 16.0, 500.0))
                        .color(if is_primary { t.fg_inverse } else { t.fg_primary }),
                )
        }
        "Form" => {
            let fields = args.get(1).or_else(|| args.first()).map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut form = col().key(key).w_full().min_w(0.0).gap(10.0);
            for (idx, f) in fields.iter().enumerate() {
                form = form.child(
                    render_expr(s, cx, doc, f, &format!("{key}/f{idx}"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            form
        }
        "FormControl" => {
            let label = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let mut fc = col().key(key).w_full().min_w(0.0).gap(4.0).child(
                text(label).font(sans(11.5, 16.0, 500.0)).color(t.fg_secondary),
            );
            if let Some(ctrl) = args.get(1) {
                fc = fc.child(
                    render_expr(s, cx, doc, ctrl, &format!("{key}/ctrl"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            fc
        }
        "Label" => {
            let lbl = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            text(lbl).key(key).font(sans(12.0, 16.0, 500.0)).color(t.fg_secondary)
        }
        "Input" | "TextArea" | "Select" | "Slider" => {
            let placeholder = args
                .get(1)
                .or_else(|| args.first())
                .map(|a| expr_as_string(a, doc))
                .unwrap_or_else(|| name.to_owned());
            row()
                .key(key)
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(7.0)
                .radius(7.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_default)
                .opacity(0.8)
                .child(
                    text(placeholder)
                        .font(sans(12.0, 16.0, 400.0))
                        .color(t.fg_tertiary),
                )
        }
        "CheckBoxGroup" | "RadioGroup" | "SwitchGroup" | "Chips" | "OptionCards" => {
            let opts = args.get(1).or_else(|| args.first()).map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut wrap = row().key(key).w_full().min_w(0.0).flex_wrap().gap(6.0);
            for (idx, opt) in opts.iter().enumerate() {
                let lbl = expr_as_string(opt, doc);
                let ok_key = format!("{key}/opt/{idx}");
                let selected = s.ui.is_open(&ok_key);
                let tk = ok_key.clone();
                let fk = fence_root_key(key).to_owned();
                wrap = wrap.child(
                    row()
                        .key(ok_key)
                        .items_center()
                        .gap(5.0)
                        .px(9.0)
                        .py(5.0)
                        .radius(7.0)
                        .fill(if selected { t.status_info_bg } else { t.bg_layer_1 })
                        .border(1.0, if selected { t.status_info_border } else { t.border_default })
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.bg_layer_2.alpha(0.6))
                        .press_on_return()
                        .label(lbl.clone())
                        .on_press(move |s: &mut State| {
                            s.ui.toggle(tk.clone());
                            bump_openui_rev(&fk);
                        })
                        .child(
                            text(lbl)
                                .font(sans(12.0, 16.0, 500.0))
                                .color(if selected { t.status_info_fg } else { t.fg_primary }),
                        ),
                );
            }
            wrap
        }
        "Image" | "ImageBlock" => {
            let src = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_default();
            let alt = args.get(1).map(|a| expr_as_string(a, doc)).unwrap_or_else(|| "image".to_owned());
            let open_url = src.clone();
            let clickable = catalog::is_http_url(&src);
            let mut r = row()
                .key(key)
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .child(icons::image(15.0, t.fg_accent))
                        .child(text(alt).font(sans(12.0, 16.0, 500.0)).color(t.fg_primary)),
                );
            if clickable {
                r = r
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .press_on_return()
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&open_url);
                    })
                    .child(icons::external_link(13.0, t.fg_secondary));
            }
            r
        }
        "ImageGallery" => {
            let items = args.first().map(|a| expr_as_list(a, doc)).unwrap_or_default();
            let mut g = row().key(key).w_full().min_w(0.0).flex_wrap().gap(8.0);
            for (idx, it) in items.iter().enumerate() {
                g = g.child(render_expr(s, cx, doc, it, &format!("{key}/ig{idx}"), session_id, depth + 1, visited));
            }
            g
        }
        "Modal" => {
            let title = args.first().map(|a| expr_as_string(a, doc)).unwrap_or_else(|| "Details".to_owned());
            let mk = format!("{key}/modal");
            let open = s.ui.is_open(&mk);
            let tk = mk.clone();
            let fk = fence_root_key(key).to_owned();
            let mut out = col().key(key).w_full().min_w(0.0).gap(6.0).child(
                row()
                    .w_fit()
                    .px(10.0)
                    .py(6.0)
                    .radius(7.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_default)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .press_on_return()
                    .label(title.clone())
                    .on_press(move |s: &mut State| {
                        s.ui.toggle(tk.clone());
                        bump_openui_rev(&fk);
                    })
                    .child(text(title).font(sans(12.0, 16.0, 500.0)).color(t.fg_primary)),
            );
            if open {
                if let Some(body) = args.get(1) {
                    out = out.child(
                        col()
                            .w_full()
                            .min_w(0.0)
                            .padding(12.0)
                            .radius(8.0)
                            .fill(t.bg_elevated)
                            .border(1.0, t.border_strong)
                            .child(
                                render_expr(s, cx, doc, body, &format!("{key}/mb"), session_id, depth + 1, visited)
                                    .min_w(0.0),
                            ),
                    );
                }
            }
            out
        }
        _ => {
            // Generic fallback: render any child expression arguments so unknown OpenUI wrappers still show content.
            let mut wrap = col().key(key).w_full().min_w(0.0).gap(6.0);
            for (idx, arg) in args.iter().enumerate() {
                wrap = wrap.child(
                    render_expr(s, cx, doc, arg, &format!("{key}/arg{idx}"), session_id, depth + 1, visited)
                        .min_w(0.0),
                );
            }
            wrap
        }
    }
}

/// Convert positional OpenUI diagram arguments into a `serde_json::Value` props object suitable
/// for `surface::diagrams::render_diagram`.
fn openui_diagram_props(
    kind: &str,
    args: &[Expr],
    doc: &OpenUiDoc,
    visited: &mut BTreeSet<String>,
) -> Value {
    // If the first argument is already an object literal, pass it directly.
    if let Some(Expr::Object(_)) = args.first() {
        return expr_to_json(&args[0], doc, visited);
    }

    let mut map = Map::new();
    match kind {
        "BarChart" | "LineChart" => {
            if let Some(labels) = args.first() {
                map.insert("labels".to_owned(), expr_to_json(labels, doc, visited));
            }
            if let Some(series) = args.get(1) {
                map.insert("series".to_owned(), expr_to_json(series, doc, visited));
            }
        }
        "ScatterChart" => {
            if let Some(pts) = args.first() {
                map.insert("points".to_owned(), expr_to_json(pts, doc, visited));
            }
        }
        "RadarChart" => {
            if let Some(axes) = args.first() {
                map.insert("axes".to_owned(), expr_to_json(axes, doc, visited));
            }
            if let Some(series) = args.get(1) {
                map.insert("series".to_owned(), expr_to_json(series, doc, visited));
            }
        }
        "Graph" | "GraphDelta" => {
            if let Some(nodes) = args.first() {
                map.insert("nodes".to_owned(), expr_to_json(nodes, doc, visited));
            }
            if let Some(edges) = args.get(1) {
                map.insert("edges".to_owned(), expr_to_json(edges, doc, visited));
            }
        }
        "Sequence" => {
            if let Some(actors) = args.first() {
                map.insert("actors".to_owned(), expr_to_json(actors, doc, visited));
            }
            if let Some(steps) = args.get(1) {
                map.insert("steps".to_owned(), expr_to_json(steps, doc, visited));
            }
        }
        _ => {
            for (i, arg) in args.iter().enumerate() {
                map.insert(format!("arg{i}"), expr_to_json(arg, doc, visited));
            }
        }
    }
    Value::Object(map)
}
