//! Device-tree source (.dts / .dtsi / .dtso): preprocessing, parsing, label and phandle
//! resolution, overlays (`&label { }` merges and `/plugin/` fragments) and compilation into the
//! same [`dtb::Fdt`] model the blob reader produces, so every DTB operation works on sources too.

use crate::dtb::{self, Fdt, Node};
use crate::dtspp::{self, is_ident, is_ident_start, Loc, Pp, Preprocessed};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
enum Piece {
    Bytes(Vec<u8>),
    /// A 32-bit phandle cell referring to a label, `label/rel/path` or `/abs/path`.
    Phandle(String),
    /// A NUL-terminated path string for a reference outside `< >`.
    PathRef(String),
}

#[derive(Clone, Debug)]
struct PProp {
    name: String,
    pieces: Vec<Piece>,
    loc: Loc,
    deleted: bool,
}

#[derive(Clone, Debug, Default)]
struct PNode {
    name: String,
    labels: Vec<String>,
    props: Vec<PProp>,
    children: Vec<PNode>,
    loc: Loc,
    deleted: bool,
    omit: bool,
}

#[derive(Debug)]
enum Item {
    Prop(PProp),
    DelProp(String),
    Child {
        name: String,
        labels: Vec<String>,
        items: Vec<Item>,
        loc: Loc,
        omit: bool,
    },
    DelNode(String),
}

/// A compiled source tree plus what only the source knows.
pub struct Compiled {
    pub fdt: Fdt,
    pub plugin: bool,
    /// label -> node path
    pub labels: BTreeMap<String, String>,
    /// node path -> where it was first defined
    pub node_locs: HashMap<String, Loc>,
    /// (node path, property) -> where it was last assigned
    pub prop_locs: HashMap<(String, String), Loc>,
    pub files: Vec<PathBuf>,
    pub includes: Vec<dtspp::Include>,
    pub include_dirs: Vec<PathBuf>,
    pub warnings: Vec<String>,
    /// References no label or path resolved (with where they were used).
    pub unresolved: Vec<(String, String)>,
    pub fragments: Vec<(String, String)>,
    pub macro_count: usize,
}

impl Compiled {
    pub fn loc_str(&self, l: Loc) -> String {
        let f = self
            .files
            .get(l.file as usize)
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        format!("{f}:{}", l.line)
    }
}

pub struct Options {
    pub include_dirs: Vec<PathBuf>,
    pub defines: Vec<(String, String)>,
    pub overlays: Vec<PathBuf>,
    pub symbols: bool,
}

/// Include directories found by walking up from the source: Linux (`include/`,
/// `scripts/dtc/include-prefixes`) and Zephyr (`dts/*`, `include/zephyr`) layouts.
pub fn auto_include_dirs(path: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_dir() && !v.contains(&p) {
            v.push(p);
        }
    };
    let mut cur = path.parent();
    for _ in 0..7 {
        let Some(d) = cur else { break };
        push(d.join("include"));
        push(d.join("scripts/dtc/include-prefixes"));
        push(d.join("include/zephyr"));
        let dts = d.join("dts");
        if dts.is_dir() {
            push(dts.clone());
            if let Ok(rd) = std::fs::read_dir(&dts) {
                let mut subs: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                subs.sort();
                subs.into_iter().for_each(&mut push);
            }
        }
        cur = d.parent();
    }
    v
}

pub fn compile(ctx: &Ctx, path: &Path, opts: &Options) -> Result<Compiled, FmtError> {
    let mut dirs = opts.include_dirs.clone();
    for d in auto_include_dirs(path) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    let pp = Pp::new(ctx, dirs.clone(), &opts.defines).run(path)?;
    let mut st = State::default();
    let mut warnings = pp.warnings.clone();
    let mut files = pp.files.clone();
    let mut includes = pp.includes.clone();
    let mut macro_count = pp.macro_count;
    parse_into(&mut st, &pp, &files, ctx)?;
    for ov in &opts.overlays {
        let mut pp2 = Pp::new(ctx, dirs.clone(), &opts.defines).run(ov)?;
        // Shift file ids into one table.
        let base = files.len() as u32;
        for l in &mut pp2.lines {
            l.file += base;
        }
        for inc in &mut pp2.includes {
            inc.from += base;
        }
        files.extend(pp2.files.iter().cloned());
        includes.extend(pp2.includes.iter().cloned());
        warnings.extend(pp2.warnings.iter().cloned());
        macro_count += pp2.macro_count;
        // An overlay applied onto a base merges by label instead of producing fragments.
        st.overlay_mode = true;
        parse_into(&mut st, &pp2, &files, ctx)?;
    }
    warnings.append(&mut st.warnings);
    let mut c = resolve(st, opts.symbols, ctx)?;
    c.warnings.splice(0..0, warnings);
    c.files = files;
    c.includes = includes;
    c.include_dirs = dirs;
    c.macro_count = macro_count;
    Ok(c)
}

#[derive(Default)]
struct State {
    root: PNode,
    have_root: bool,
    plugin: bool,
    overlay_mode: bool,
    reserved: Vec<(u64, u64)>,
    next_fragment: u32,
    fragments: Vec<(String, String)>,
    warnings: Vec<String>,
}

const NAME_CHARS: &[u8] = b",._+*#?@-";
fn is_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || NAME_CHARS.contains(&c)
}
fn is_path(c: u8) -> bool {
    is_name(c) || c == b'/'
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    nl: Vec<usize>,
    pp: &'a Preprocessed,
    files: &'a [PathBuf],
    ctx: &'a Ctx,
    warnings: Vec<String>,
}

impl<'a> Parser<'a> {
    fn loc(&self) -> Loc {
        let line = self.nl.partition_point(|&o| o < self.i);
        self.pp.lines.get(line).copied().unwrap_or_default()
    }
    fn where_(&self) -> String {
        let l = self.loc();
        let f = self
            .files
            .get(l.file as usize)
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        format!("{f}:{}", l.line)
    }
    fn err(&self, msg: impl std::fmt::Display) -> FmtError {
        let near: String =
            String::from_utf8_lossy(&self.s[self.i..(self.i + 30).min(self.s.len())])
                .replace('\n', " ");
        FmtError::Parse(format!("{}: {msg} (near `{}`)", self.where_(), near.trim()))
    }
    fn warn(&mut self, msg: impl std::fmt::Display) {
        let w = format!("{}: {msg}", self.where_());
        if self.warnings.len() < 200 {
            self.warnings.push(w);
        }
    }
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t.as_bytes()) {
            self.i += t.len();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: &str) -> Result<(), FmtError> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(self.err(format!("expected `{t}`")))
        }
    }
    fn take_while(&mut self, f: impl Fn(u8) -> bool) -> String {
        let st = self.i;
        while self.i < self.s.len() && f(self.s[self.i]) {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[st..self.i]).into_owned()
    }
    /// Zero or more `label:` prefixes.
    fn labels(&mut self) -> Vec<String> {
        let mut v = Vec::new();
        loop {
            self.ws();
            let st = self.i;
            if !self.s.get(self.i).is_some_and(|&c| is_ident_start(c)) {
                return v;
            }
            let n = self.s[self.i..]
                .iter()
                .take_while(|&&c| is_ident(c))
                .count();
            if self.s.get(self.i + n) == Some(&b':') {
                v.push(String::from_utf8_lossy(&self.s[st..st + n]).into_owned());
                self.i += n + 1;
            } else {
                return v;
            }
        }
    }
    /// Reference after `&`: `label`, `label/rel/path` (when `allow_rel`) or `{/path}`.
    fn reference(&mut self, allow_rel: bool) -> Result<String, FmtError> {
        if !self.eat("&") {
            return Err(self.err("expected `&`"));
        }
        if self.s.get(self.i) == Some(&b'{') {
            self.i += 1;
            let p = self.take_while(|c| c != b'}');
            self.expect("}")?;
            return Ok(p.trim().to_string());
        }
        let l = self.take_while(is_ident);
        if l.is_empty() {
            return Err(self.err("expected a label after `&`"));
        }
        if allow_rel && self.s.get(self.i) == Some(&b'/') {
            let rest = self.take_while(is_path);
            return Ok(format!("{l}{rest}"));
        }
        Ok(l)
    }
    /// Integer literal, char literal or parenthesised expression.
    fn int_prim(&mut self) -> Result<u64, FmtError> {
        self.ws();
        let rest = &self.s[self.i..];
        match rest.first() {
            Some(b'(') => {
                let mut depth = 0;
                let mut j = 0;
                while j < rest.len() {
                    match rest[j] {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        b'\'' => {
                            if let Some((_, n)) = dtspp::parse_char(&rest[j..]) {
                                j += n - 1;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= rest.len() {
                    return Err(self.err("unbalanced `(`"));
                }
                let expr = String::from_utf8_lossy(&rest[..=j]).into_owned();
                self.i += j + 1;
                let undefined = std::cell::RefCell::new(Vec::new());
                let r = dtspp::eval_expr(&expr, &|n| {
                    undefined.borrow_mut().push(n.to_string());
                    Some(0)
                });
                let undefined = undefined.into_inner();
                if undefined.is_empty() {
                    return r.map_err(|e| self.err(format!("in `{expr}`: {e}")));
                }
                let names = undefined.join(", ");
                match r {
                    Ok(v) => {
                        self.warn(format!("undefined macro(s) {names} in `{expr}` taken as 0 (missing #include or include_dirs?)"));
                        Ok(v)
                    }
                    Err(e) => Err(self.err(format!("in `{expr}`: {e}; undefined macro(s) {names} (missing #include or include_dirs?)"))),
                }
            }
            Some(b'\'') => {
                let (v, n) =
                    dtspp::parse_char(rest).ok_or_else(|| self.err("bad character literal"))?;
                self.i += n;
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() => {
                let (v, n) =
                    dtspp::parse_int(rest).ok_or_else(|| self.err("bad integer literal"))?;
                self.i += n;
                Ok(v)
            }
            Some(c) if is_ident_start(*c) => {
                let name = self.take_while(is_ident);
                self.warn(format!(
                    "undefined macro `{name}` taken as 0 (missing #include or include_dirs?)"
                ));
                Ok(0)
            }
            _ => Err(self.err("expected an integer")),
        }
    }
    fn string(&mut self) -> Result<Vec<u8>, FmtError> {
        self.expect("\"")?;
        let mut out = Vec::new();
        loop {
            match self.s.get(self.i) {
                None | Some(b'\n') => return Err(self.err("unterminated string")),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                _ => {
                    let (b, n) = dtspp::unescape_one(&self.s[self.i..])
                        .ok_or_else(|| self.err("bad escape"))?;
                    out.push(b);
                    self.i += n;
                }
            }
        }
    }
    fn cells(&mut self, bits: u32, pieces: &mut Vec<Piece>) -> Result<(), FmtError> {
        self.expect("<")?;
        let mut buf = Vec::new();
        loop {
            self.labels();
            match self.peek() {
                Some(b'>') => {
                    self.i += 1;
                    break;
                }
                Some(b'&') => {
                    if bits != 32 {
                        return Err(self.err("phandle references are only allowed in 32-bit cells"));
                    }
                    let r = self.reference(false)?;
                    if !buf.is_empty() {
                        pieces.push(Piece::Bytes(std::mem::take(&mut buf)));
                    }
                    pieces.push(Piece::Phandle(r));
                }
                None => return Err(self.err("unterminated `<`")),
                _ => {
                    let v = self.int_prim()?;
                    let mask = if bits == 64 {
                        u64::MAX
                    } else {
                        (1u64 << bits) - 1
                    };
                    let hi = if bits == 64 { 0 } else { v >> bits };
                    if hi != 0 && hi != u64::MAX >> bits {
                        self.warn(format!("value {v:#x} truncated to {bits} bits"));
                    }
                    let be = (v & mask).to_be_bytes();
                    buf.extend_from_slice(&be[8 - bits as usize / 8..]);
                }
            }
        }
        if !buf.is_empty() {
            pieces.push(Piece::Bytes(buf));
        }
        Ok(())
    }
    fn value(&mut self) -> Result<Vec<Piece>, FmtError> {
        let mut pieces = Vec::new();
        loop {
            self.labels();
            match self.peek() {
                Some(b'"') => {
                    let mut s = self.string()?;
                    s.push(0);
                    pieces.push(Piece::Bytes(s));
                }
                Some(b'<') => self.cells(32, &mut pieces)?,
                Some(b'[') => {
                    self.i += 1;
                    let mut bytes = Vec::new();
                    loop {
                        self.labels();
                        self.ws();
                        if self.eat("]") {
                            break;
                        }
                        let h = self.take_while(|c| c.is_ascii_hexdigit());
                        if h.is_empty() || !h.len().is_multiple_of(2) {
                            return Err(self.err("bytestring needs pairs of hex digits"));
                        }
                        for k in (0..h.len()).step_by(2) {
                            bytes.push(u8::from_str_radix(&h[k..k + 2], 16).unwrap());
                        }
                    }
                    pieces.push(Piece::Bytes(bytes));
                }
                Some(b'&') => {
                    let r = self.reference(false)?;
                    pieces.push(Piece::PathRef(r));
                }
                Some(b'/') if self.eat("/bits/") => {
                    let bits = self.int_prim()?;
                    if ![8, 16, 32, 64].contains(&bits) {
                        return Err(self.err(format!("/bits/ must be 8, 16, 32 or 64, not {bits}")));
                    }
                    self.cells(bits as u32, &mut pieces)?;
                }
                Some(b'/') if self.eat("/incbin/") => {
                    self.expect("(")?;
                    let name = String::from_utf8_lossy(&self.string()?).into_owned();
                    let (mut off, mut len) = (0u64, None);
                    if self.eat(",") {
                        off = self.int_prim()?;
                        self.expect(",")?;
                        len = Some(self.int_prim()?);
                    }
                    self.expect(")")?;
                    let here = self
                        .files
                        .get(self.loc().file as usize)
                        .and_then(|p| p.parent())
                        .map(Path::to_path_buf)
                        .unwrap_or_default();
                    let p = here.join(&name);
                    let data = std::fs::read(&p)
                        .map_err(|e| self.err(format!("/incbin/ {}: {e}", p.display())))?;
                    let st = (off as usize).min(data.len());
                    let en = len
                        .map(|l| (st + l as usize).min(data.len()))
                        .unwrap_or(data.len());
                    pieces.push(Piece::Bytes(data[st..en].to_vec()));
                }
                _ => return Err(self.err("expected a property value")),
            }
            self.labels();
            if !self.eat(",") {
                return Ok(pieces);
            }
        }
    }
    fn body(&mut self) -> Result<Vec<Item>, FmtError> {
        self.expect("{")?;
        let mut items = Vec::new();
        loop {
            self.ctx.check_deadline()?;
            if self.eat("}") {
                return Ok(items);
            }
            if self.peek().is_none() {
                return Err(self.err("unterminated node (missing `}`)"));
            }
            if self.eat("/delete-property/") {
                self.ws();
                let n = self.take_while(is_name);
                self.expect(";")?;
                items.push(Item::DelProp(n));
                continue;
            }
            if self.eat("/delete-node/") {
                self.ws();
                let n = self.take_while(is_name);
                self.expect(";")?;
                items.push(Item::DelNode(n));
                continue;
            }
            let omit = self.eat("/omit-if-no-ref/");
            let labels = self.labels();
            self.ws();
            let loc = self.loc();
            let name = self.take_while(is_name);
            if name.is_empty() {
                return Err(self.err("expected a property or node name"));
            }
            match self.peek() {
                Some(b'{') => {
                    let sub = self.body()?;
                    self.expect(";")?;
                    items.push(Item::Child {
                        name,
                        labels,
                        items: sub,
                        loc,
                        omit,
                    });
                }
                Some(b'=') => {
                    self.i += 1;
                    let pieces = self.value()?;
                    self.expect(";")?;
                    items.push(Item::Prop(PProp {
                        name,
                        pieces,
                        loc,
                        deleted: false,
                    }));
                }
                Some(b';') => {
                    self.i += 1;
                    items.push(Item::Prop(PProp {
                        name,
                        pieces: vec![],
                        loc,
                        deleted: false,
                    }));
                }
                _ => return Err(self.err(format!("expected `{{`, `=` or `;` after `{name}`"))),
            }
        }
    }
}

fn apply(dst: &mut PNode, items: Vec<Item>) {
    dst.deleted = false;
    for it in items {
        match it {
            Item::Prop(prop) => match dst.props.iter_mut().find(|p| p.name == prop.name) {
                Some(p) => *p = prop,
                None => dst.props.push(prop),
            },
            Item::DelProp(n) => {
                if let Some(p) = dst.props.iter_mut().find(|p| p.name == n) {
                    p.deleted = true;
                }
            }
            Item::DelNode(n) => {
                if let Some(c) = dst.children.iter_mut().find(|c| c.name == n && !c.deleted) {
                    delete(c);
                }
            }
            Item::Child {
                name,
                labels,
                items,
                loc,
                omit,
            } => {
                let idx = match dst.children.iter().position(|c| c.name == name) {
                    Some(i) => i,
                    None => {
                        dst.children.push(PNode {
                            name,
                            loc,
                            ..Default::default()
                        });
                        dst.children.len() - 1
                    }
                };
                let c = &mut dst.children[idx];
                for l in labels {
                    if !c.labels.contains(&l) {
                        c.labels.push(l);
                    }
                }
                c.omit |= omit;
                apply(c, items);
            }
        }
    }
}

fn delete(n: &mut PNode) {
    n.deleted = true;
    n.labels.clear();
    for p in &mut n.props {
        p.deleted = true;
    }
    for c in &mut n.children {
        delete(c);
    }
}

fn find_label(n: &PNode, label: &str, at: &mut Vec<usize>) -> bool {
    if n.deleted {
        return false;
    }
    if n.labels.iter().any(|l| l == label) {
        return true;
    }
    for (i, c) in n.children.iter().enumerate() {
        at.push(i);
        if find_label(c, label, at) {
            return true;
        }
        at.pop();
    }
    false
}

fn find_rel(n: &PNode, rel: &str, at: &mut Vec<usize>) -> bool {
    let mut cur = n;
    for comp in rel.split('/').filter(|c| !c.is_empty()) {
        let live = || cur.children.iter().enumerate().filter(|(_, c)| !c.deleted);
        let hit = live().find(|(_, c)| c.name == comp).or_else(|| {
            let mut m = live().filter(|(_, c)| c.name.split('@').next() == Some(comp));
            let first = m.next();
            if m.next().is_some() {
                None
            } else {
                first
            }
        });
        match hit {
            Some((i, c)) => {
                at.push(i);
                cur = c;
            }
            None => return false,
        }
    }
    true
}

/// Index path of the node a reference names.
fn lookup(root: &PNode, r: &str) -> Option<Vec<usize>> {
    let mut at = Vec::new();
    if r.starts_with('/') {
        return find_rel(root, r, &mut at).then_some(at);
    }
    let (label, rel) = r.split_once('/').unwrap_or((r, ""));
    if !find_label(root, label, &mut at) {
        return None;
    }
    let base = node_at(root, &at);
    let mut sub = Vec::new();
    find_rel(base, rel, &mut sub).then(|| {
        at.extend(sub);
        at
    })
}

fn node_at<'n>(root: &'n PNode, at: &[usize]) -> &'n PNode {
    at.iter().fold(root, |n, &i| &n.children[i])
}
fn node_at_mut<'n>(root: &'n mut PNode, at: &[usize]) -> &'n mut PNode {
    at.iter().fold(root, |n, &i| &mut n.children[i])
}
fn path_of(root: &PNode, at: &[usize]) -> String {
    let mut s = String::new();
    let mut n = root;
    for &i in at {
        n = &n.children[i];
        s.push('/');
        s.push_str(&n.name);
    }
    if s.is_empty() {
        "/".into()
    } else {
        s
    }
}

fn parse_into(
    st: &mut State,
    pp: &Preprocessed,
    files: &[PathBuf],
    ctx: &Ctx,
) -> Result<(), FmtError> {
    let s = pp.text.as_bytes();
    let nl: Vec<usize> = s
        .iter()
        .enumerate()
        .filter(|(_, &c)| c == b'\n')
        .map(|(i, _)| i)
        .collect();
    let mut p = Parser {
        s,
        i: 0,
        nl,
        pp,
        files,
        ctx,
        warnings: vec![],
    };
    loop {
        ctx.check_deadline()?;
        if p.peek().is_none() {
            break;
        }
        if p.eat("/dts-v1/") {
            p.expect(";")?;
            continue;
        }
        if p.eat("/plugin/") {
            p.expect(";")?;
            if !st.overlay_mode {
                st.plugin = true;
            }
            continue;
        }
        let labels = p.labels();
        if p.eat("/memreserve/") {
            let a = p.int_prim()?;
            let b = p.int_prim()?;
            p.expect(";")?;
            st.reserved.push((a, b));
            continue;
        }
        if p.eat("/delete-node/") {
            let r = p.reference(true)?;
            p.expect(";")?;
            match lookup(&st.root, &r) {
                Some(at) => delete(node_at_mut(&mut st.root, &at)),
                None => p.warn(format!("/delete-node/ &{r}: no such label or path")),
            }
            continue;
        }
        if p.eat("/omit-if-no-ref/") {
            let r = p.reference(true)?;
            p.expect(";")?;
            match lookup(&st.root, &r) {
                Some(at) => node_at_mut(&mut st.root, &at).omit = true,
                None => p.warn(format!("/omit-if-no-ref/ &{r}: no such label or path")),
            }
            continue;
        }
        match p.peek() {
            Some(b'/') => {
                p.i += 1;
                if !st.have_root {
                    st.root.loc = p.loc();
                    st.have_root = true;
                }
                let items = p.body()?;
                p.expect(";")?;
                st.root.labels.extend(labels);
                apply(&mut st.root, items);
            }
            Some(b'&') => {
                let r = p.reference(true)?;
                let loc = p.loc();
                let items = p.body()?;
                p.expect(";")?;
                let target = if st.plugin && r.starts_with('/') {
                    None
                } else {
                    lookup(&st.root, &r)
                };
                match target {
                    Some(at) => {
                        let n = node_at_mut(&mut st.root, &at);
                        n.labels.extend(labels);
                        apply(n, items);
                    }
                    None if st.plugin => {
                        let name = format!("fragment@{}", st.next_fragment);
                        st.next_fragment += 1;
                        let (tprop, bytes) = if r.starts_with('/') {
                            let mut b = r.as_bytes().to_vec();
                            b.push(0);
                            ("target-path", vec![Piece::Bytes(b)])
                        } else {
                            ("target", vec![Piece::Phandle(r.clone())])
                        };
                        let mut ov = PNode {
                            name: "__overlay__".into(),
                            labels,
                            loc,
                            ..Default::default()
                        };
                        apply(&mut ov, items);
                        st.root.children.push(PNode {
                            name: name.clone(),
                            props: vec![PProp {
                                name: tprop.into(),
                                pieces: bytes,
                                loc,
                                deleted: false,
                            }],
                            children: vec![ov],
                            loc,
                            ..Default::default()
                        });
                        st.fragments.push((name, r));
                    }
                    None => return Err(p.err(format!("label or path `&{r}` not found"))),
                }
            }
            _ => return Err(p.err("expected `/ {`, `&label {`, /memreserve/ or a directive")),
        }
    }
    st.warnings.append(&mut p.warnings);
    Ok(())
}

fn collect_refs(n: &PNode, out: &mut Vec<String>) {
    if n.deleted {
        return;
    }
    for p in n.props.iter().filter(|p| !p.deleted) {
        for pc in &p.pieces {
            if let Piece::Phandle(r) | Piece::PathRef(r) = pc {
                out.push(r.clone());
            }
        }
    }
    for c in &n.children {
        collect_refs(c, out);
    }
}

fn explicit_phandle(n: &PNode) -> Option<u32> {
    n.props
        .iter()
        .filter(|p| !p.deleted && (p.name == "phandle" || p.name == "linux,phandle"))
        .find_map(|p| match p.pieces.as_slice() {
            [Piece::Bytes(b)] if b.len() == 4 => Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            _ => None,
        })
        .filter(|&v| v != 0 && v != u32::MAX)
}

fn collect_phandles(n: &PNode, out: &mut HashSet<u32>) {
    if n.deleted {
        return;
    }
    if let Some(v) = explicit_phandle(n) {
        out.insert(v);
    }
    n.children.iter().for_each(|c| collect_phandles(c, out));
}

/// Preorder walk of live nodes with their index paths.
fn preorder(n: &PNode, at: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    if n.deleted {
        return;
    }
    out.push(at.clone());
    for (i, c) in n.children.iter().enumerate() {
        at.push(i);
        preorder(c, at, out);
        at.pop();
    }
}

struct Fixup {
    node: Vec<usize>,
    prop: String,
    offset: usize,
    target: String,
    local: bool,
}

fn resolve(mut st: State, symbols: bool, ctx: &Ctx) -> Result<Compiled, FmtError> {
    let mut warnings = Vec::new();
    // /omit-if-no-ref/ nodes nothing points at are dropped.
    let mut refs = Vec::new();
    collect_refs(&st.root, &mut refs);
    let referenced: HashSet<Vec<usize>> = refs.iter().filter_map(|r| lookup(&st.root, r)).collect();
    let mut order = Vec::new();
    preorder(&st.root, &mut vec![], &mut order);
    for at in &order {
        let n = node_at(&st.root, at);
        if n.omit && !n.deleted && !referenced.contains(at) {
            delete(node_at_mut(&mut st.root, at));
        }
    }
    // Phandle assignment in reference order, like dtc: the lowest free number.
    let mut used = HashSet::new();
    collect_phandles(&st.root, &mut used);
    let mut assigned: HashMap<Vec<usize>, u32> = HashMap::new();
    let mut next = 1u32;
    let mut order = Vec::new();
    preorder(&st.root, &mut vec![], &mut order);
    let mut fixups: Vec<Fixup> = Vec::new();
    let mut unresolved = Vec::new();
    let mut values: HashMap<(Vec<usize>, usize), Vec<u8>> = HashMap::new();
    let mut new_phandle_nodes: Vec<Vec<usize>> = Vec::new();
    for at in &order {
        ctx.check_deadline()?;
        let n = node_at(&st.root, at);
        for (pi, p) in n.props.iter().enumerate().filter(|(_, p)| !p.deleted) {
            let mut bytes = Vec::new();
            for pc in &p.pieces {
                match pc {
                    Piece::Bytes(b) => bytes.extend_from_slice(b),
                    Piece::Phandle(r) => {
                        let offset = bytes.len();
                        match lookup(&st.root, r) {
                            Some(t) => {
                                let ph = match explicit_phandle(node_at(&st.root, &t))
                                    .or_else(|| assigned.get(&t).copied())
                                {
                                    Some(v) => v,
                                    None => {
                                        while used.contains(&next) {
                                            next += 1;
                                        }
                                        used.insert(next);
                                        assigned.insert(t.clone(), next);
                                        new_phandle_nodes.push(t.clone());
                                        next
                                    }
                                };
                                bytes.extend_from_slice(&ph.to_be_bytes());
                                if st.plugin {
                                    fixups.push(Fixup {
                                        node: at.clone(),
                                        prop: p.name.clone(),
                                        offset,
                                        target: r.clone(),
                                        local: true,
                                    });
                                }
                            }
                            None => {
                                bytes.extend_from_slice(&u32::MAX.to_be_bytes());
                                if st.plugin {
                                    fixups.push(Fixup {
                                        node: at.clone(),
                                        prop: p.name.clone(),
                                        offset,
                                        target: r.clone(),
                                        local: false,
                                    });
                                } else {
                                    unresolved.push((
                                        r.clone(),
                                        format!("{}:{}", path_of(&st.root, at), p.name),
                                    ));
                                }
                            }
                        }
                    }
                    Piece::PathRef(r) => match lookup(&st.root, r) {
                        Some(t) => {
                            bytes.extend_from_slice(path_of(&st.root, &t).as_bytes());
                            bytes.push(0);
                        }
                        None => {
                            unresolved
                                .push((r.clone(), format!("{}:{}", path_of(&st.root, at), p.name)));
                            bytes.push(0);
                        }
                    },
                }
            }
            values.insert((at.clone(), pi), bytes);
        }
    }
    for (r, at) in &unresolved {
        warnings.push(format!(
            "reference &{r} (in {at}) does not resolve to any label or path"
        ));
    }
    // Build the output tree.
    let labels_of = |root: &PNode| {
        let mut m = BTreeMap::new();
        let mut order = Vec::new();
        preorder(root, &mut vec![], &mut order);
        for at in &order {
            for l in &node_at(root, at).labels {
                m.entry(l.clone()).or_insert_with(|| path_of(root, at));
            }
        }
        (m, order)
    };
    let (labels, order) = labels_of(&st.root);
    let mut node_locs = HashMap::new();
    let mut prop_locs = HashMap::new();
    for at in &order {
        let n = node_at(&st.root, at);
        let path = path_of(&st.root, at);
        node_locs.insert(path.clone(), n.loc);
        for p in n.props.iter().filter(|p| !p.deleted) {
            prop_locs.insert((path.clone(), p.name.clone()), p.loc);
        }
    }
    // dtc -@ gives every labelled node a phandle so later overlays can point at it.
    if symbols {
        for at in &order {
            let n = node_at(&st.root, at);
            if !n.labels.is_empty() && explicit_phandle(n).is_none() && !assigned.contains_key(at) {
                while used.contains(&next) {
                    next += 1;
                }
                used.insert(next);
                assigned.insert(at.clone(), next);
                new_phandle_nodes.push(at.clone());
            }
        }
    }
    let new_set: HashSet<Vec<usize>> = new_phandle_nodes.into_iter().collect();
    fn build(
        n: &PNode,
        at: &mut Vec<usize>,
        values: &HashMap<(Vec<usize>, usize), Vec<u8>>,
        assigned: &HashMap<Vec<usize>, u32>,
        new_set: &HashSet<Vec<usize>>,
    ) -> Node {
        let mut props: Vec<(String, Vec<u8>)> = n
            .props
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.deleted)
            .map(|(i, p)| {
                (
                    p.name.clone(),
                    values.get(&(at.clone(), i)).cloned().unwrap_or_default(),
                )
            })
            .collect();
        if new_set.contains(at) && !props.iter().any(|(k, _)| k == "phandle") {
            props.push(("phandle".into(), assigned[at].to_be_bytes().to_vec()));
        }
        let mut children = Vec::new();
        for (i, c) in n.children.iter().enumerate().filter(|(_, c)| !c.deleted) {
            at.push(i);
            children.push(build(c, at, values, assigned, new_set));
            at.pop();
        }
        Node {
            name: n.name.clone(),
            props,
            children,
        }
    }
    let mut root = build(&st.root, &mut vec![], &values, &assigned, &new_set);
    root.name = String::new();
    if symbols && !labels.is_empty() {
        let mut sym: Vec<(String, Vec<u8>)> = Vec::new();
        for at in &order {
            for l in &node_at(&st.root, at).labels {
                if !sym.iter().any(|(k, _)| k == l) {
                    let mut v = path_of(&st.root, at).into_bytes();
                    v.push(0);
                    sym.push((l.clone(), v));
                }
            }
        }
        upsert_child(&mut root, "__symbols__").props.extend(sym);
    }
    if fixups.iter().any(|f| !f.local) {
        let fx = upsert_child(&mut root, "__fixups__");
        for f in fixups.iter().filter(|f| !f.local) {
            let entry = format!("{}:{}:{}", path_of(&st.root, &f.node), f.prop, f.offset);
            match fx.props.iter_mut().find(|(k, _)| *k == f.target) {
                Some((_, v)) => {
                    v.extend_from_slice(entry.as_bytes());
                    v.push(0);
                }
                None => {
                    let mut v = entry.into_bytes();
                    v.push(0);
                    fx.props.push((f.target.clone(), v));
                }
            }
        }
    }
    if fixups.iter().any(|f| f.local) {
        let mut lf = Node {
            name: "__local_fixups__".into(),
            props: vec![],
            children: vec![],
        };
        for f in fixups.iter().filter(|f| f.local) {
            let mut cur = &mut lf;
            let mut n = &st.root;
            for &i in &f.node {
                n = &n.children[i];
                cur = upsert_child(cur, &n.name);
            }
            let off = (f.offset as u32).to_be_bytes();
            match cur.props.iter_mut().find(|(k, _)| *k == f.prop) {
                Some((_, v)) => v.extend_from_slice(&off),
                None => cur.props.push((f.prop.clone(), off.to_vec())),
            }
        }
        root.children.retain(|c| c.name != "__local_fixups__");
        root.children.push(lf);
    }
    let fdt = Fdt {
        version: 17,
        last_comp_version: 16,
        boot_cpuid: 0,
        total_size: 0,
        reserved: st.reserved,
        root,
    };
    Ok(Compiled {
        fdt,
        plugin: st.plugin,
        labels,
        node_locs,
        prop_locs,
        files: vec![],
        includes: vec![],
        include_dirs: vec![],
        warnings,
        unresolved,
        fragments: st.fragments,
        macro_count: 0,
    })
}

fn upsert_child<'n>(n: &'n mut Node, name: &str) -> &'n mut Node {
    let i = match n.children.iter().position(|c| c.name == name) {
        Some(i) => i,
        None => {
            n.children.push(Node {
                name: name.into(),
                props: vec![],
                children: vec![],
            });
            n.children.len() - 1
        }
    };
    &mut n.children[i]
}

/// Parse a standalone DTS property value (`"okay"`, `<0x1 0x2>`, `[01 02]`, `"a", "b"`) to bytes.
/// References are not allowed (they need a tree).
pub fn parse_value(text: &str, ctx: &Ctx) -> Result<Vec<u8>, FmtError> {
    let pp = Preprocessed {
        text: text.to_string(),
        lines: vec![],
        files: vec![],
        includes: vec![],
        warnings: vec![],
        macro_count: 0,
    };
    let mut p = Parser {
        s: pp.text.as_bytes(),
        i: 0,
        nl: vec![],
        pp: &pp,
        files: &[],
        ctx,
        warnings: vec![],
    };
    let pieces = p.value()?;
    p.ws();
    if p.i < p.s.len() && !(p.s[p.i] == b';' && p.s[p.i + 1..].iter().all(u8::is_ascii_whitespace))
    {
        return Err(p.err("trailing text after value"));
    }
    if let Some(w) = p.warnings.first() {
        return Err(FmtError::Args(w.clone()));
    }
    let mut out = Vec::new();
    for pc in pieces {
        match pc {
            Piece::Bytes(b) => out.extend(b),
            Piece::Phandle(r) | Piece::PathRef(r) => {
                return Err(FmtError::Args(format!(
                    "`&{r}`: references need a source tree; edit the .dts instead"
                )));
            }
        }
    }
    Ok(out)
}

// ---------- the Format ----------

pub struct DtsFormat;

static INFO: FormatInfo = FormatInfo {
    id: "dts",
    name: "Device-tree source (DTS / DTSI / DTSO overlay)",
    family: "firmware",
    extensions: &["dts", "dtsi", "dtso"],
    used_for: "Linux/Zephyr/U-Boot board descriptions as source: resolves #include, macros, labels, phandles and overlays; nodes, properties with source locations, address map, compile to DTB, diff and edit",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["dtb", "dts", "csv"],
};

/// Compile options from op arguments.
pub fn options(args: &Value) -> Result<Options, FmtError> {
    let paths = |k: &str| -> Result<Vec<PathBuf>, FmtError> {
        match args.get(k) {
            None | Some(Value::Null) => Ok(vec![]),
            Some(Value::String(s)) => Ok(vec![PathBuf::from(s)]),
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(PathBuf::from)
                        .ok_or_else(|| FmtError::Args(format!("`{k}` entries must be strings")))
                })
                .collect(),
            Some(_) => Err(FmtError::Args(format!("`{k}` must be a list of paths"))),
        }
    };
    let defines = match args.get("defines") {
        None | Some(Value::Null) => vec![],
        Some(Value::Object(m)) => m
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_str().map(str::to_string).unwrap_or_else(|| {
                        if v.is_null() {
                            "1".into()
                        } else {
                            v.to_string()
                        }
                    }),
                )
            })
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|s| {
                s.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .unwrap_or((s.to_string(), "1".into()))
            })
            .collect(),
        Some(_) => {
            return Err(FmtError::Args(
                "`defines` is an object NAME -> value or a list of \"NAME=value\"".into(),
            ))
        }
    };
    Ok(Options {
        include_dirs: paths("include_dirs")?,
        defines,
        overlays: paths("overlays")?,
        symbols: args
            .get("symbols")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn source_schema() -> serde_json::Map<String, Value> {
    let v = json!({
        "include_dirs": {"type": "array", "items": {"type": "string"}, "description": "Extra #include / /include/ search directories. Linux (include/, scripts/dtc/include-prefixes) and Zephyr (dts/*, include/zephyr) trees above the file are found automatically."},
        "defines": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Preprocessor macros, like cpp -D (NAME -> value)"},
        "overlays": {"type": "array", "items": {"type": "string"}, "description": "Overlay sources (.dtso/.dts with &label { } blocks) merged onto this tree in order, using its labels"}
    });
    v.as_object().cloned().unwrap_or_default()
}

fn with_source(mut s: Value) -> Value {
    if !s["properties"].is_object() {
        s["properties"] = json!({});
    }
    if let Some(p) = s["properties"].as_object_mut() {
        p.extend(source_schema());
    }
    s
}

fn labels_by_path(c: &Compiled) -> HashMap<String, Vec<String>> {
    let mut m: HashMap<String, Vec<String>> = HashMap::new();
    for (l, p) in &c.labels {
        m.entry(p.clone()).or_default().push(l.clone());
    }
    m
}

fn rel(c: &Compiled, p: &Path) -> String {
    let base = c.files.first().and_then(|f| f.parent());
    base.and_then(|b| p.strip_prefix(b).ok())
        .unwrap_or(p)
        .display()
        .to_string()
}

fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let c = compile(ctx, path, &options(args)?)?;
    let (mut s, truncated) = dtb::inspect_fdt(ctx, &c.fdt, args, false)?;
    let includes: Vec<Value> = c
        .includes
        .iter()
        .take(ctx.max_rows)
        .map(|i| {
            json!({"include": i.spec, "from": c.loc_str(dtspp::Loc { file: i.from, line: i.line }),
                   "resolved": i.resolved.as_ref().map(|p| rel(&c, p))})
        })
        .collect();
    let mut labels: BTreeMap<&String, &String> = BTreeMap::new();
    for (k, v) in c.labels.iter().take(ctx.max_rows) {
        labels.insert(k, v);
    }
    s["source"] = json!({
        "files": c.files.len(),
        "file_list": c.files.iter().take(100).map(|p| rel(&c, p)).collect::<Vec<_>>(),
        "includes": includes,
        "unresolved_includes": c.includes.iter().filter(|i| i.resolved.is_none()).map(|i| i.spec.clone()).collect::<Vec<_>>(),
        "include_dirs": c.include_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "macros_defined": c.macro_count,
    });
    s["plugin"] = json!(c.plugin);
    if !c.fragments.is_empty() {
        s["fragments"] = json!(c
            .fragments
            .iter()
            .map(|(f, t)| json!({"fragment": f, "target": format!("&{t}")}))
            .collect::<Vec<_>>());
    }
    s["label_count"] = json!(c.labels.len());
    s["labels"] = json!(labels);
    s["unresolved_references"] = json!(c
        .unresolved
        .iter()
        .map(|(r, at)| json!({"ref": format!("&{r}"), "used_in": at}))
        .collect::<Vec<_>>());
    s["warnings"] = json!(c.warnings.iter().take(50).collect::<Vec<_>>());
    s["warning_count"] = json!(c.warnings.len());
    s["dtb_size"] = json!(dtb::serialize(&c.fdt).len());
    Ok(OpResult {
        summary: s,
        outputs: vec![],
        truncated: truncated || c.labels.len() > ctx.max_rows,
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let c = compile(ctx, path, &options(args)?)?;
    let stem = crate::file_stem(path);
    let warn = json!(c.warnings.iter().take(50).collect::<Vec<_>>());
    match to {
        "dtb" | "dtbo" => {
            let blob = dtb::serialize(&c.fdt);
            let out = ctx.out_path(&stem, if c.plugin { "dtbo" } else { "dtb" });
            std::fs::write(&out, &blob)?;
            Ok(OpResult {
                summary: json!({"written": out.display().to_string(), "bytes": blob.len(), "plugin": c.plugin, "symbols": args.get("symbols").and_then(Value::as_bool).unwrap_or(false), "warnings": warn}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "dts" => {
            let text = dtb::to_dts_labeled(&c.fdt, &labels_by_path(&c));
            let o = dtb::text_output(ctx, &format!("{stem}.flat"), "dts", &text)?;
            Ok(OpResult {
                summary: json!({"written": o.path.display().to_string(), "lines": text.lines().count(),
                                "note": "includes, macros, overlays and deletions applied; labels kept; phandle references are numeric", "warnings": warn}),
                outputs: vec![o],
                truncated: false,
            })
        }
        "csv" => {
            let mut rows = Vec::new();
            dtb::walk(
                &c.fdt.root,
                "/",
                (2, 1),
                &mut |n, p, _, _| {
                    for (k, v) in &n.props {
                        let at = c
                            .prop_locs
                            .get(&(p.to_string(), k.clone()))
                            .map(|l| c.loc_str(*l))
                            .unwrap_or_default();
                        rows.push(vec![p.to_string(), k.clone(), dtb::value_dts(v), at]);
                    }
                },
                0,
            );
            let out = ctx.out_path(&stem, "csv");
            let n = rows.len();
            formats::table::write_csv(
                &[
                    "path".into(),
                    "property".into(),
                    "value".into(),
                    "source".into(),
                ],
                &rows,
                &out,
            )?;
            Ok(OpResult {
                summary: json!({"written": out.display().to_string(), "rows": n}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        other => Err(FmtError::Unsupported(format!(
            "convert DTS to `{other}`; use dtb, dts or csv"
        ))),
    }
}

/// Exact path of a node given a path (unit address optional), alias or `&label`.
fn target_ref(c: &Compiled, p: &str) -> Result<(String, String), FmtError> {
    if let Some(l) = p.strip_prefix('&') {
        let path = c
            .labels
            .get(l)
            .ok_or_else(|| FmtError::Args(format!("no label `{l}`")))?;
        return Ok((p.to_string(), path.clone()));
    }
    let abs = if p.starts_with('/') {
        p.to_string()
    } else {
        c.fdt
            .root
            .children
            .iter()
            .find(|n| n.name == "aliases")
            .and_then(|a| a.props.iter().find(|(k, _)| k == p))
            .map(|(_, v)| dtb::split_strings(v).into_iter().next().unwrap_or_default())
            .ok_or_else(|| FmtError::Args(format!("`{p}` is not a path, alias or &label")))?
    };
    let exact = dtb::find_path(&c.fdt.root, &abs)
        .ok_or_else(|| FmtError::Args(format!("no node {abs}")))?;
    Ok((format!("&{{{exact}}}"), exact))
}

fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let e = dtb::parse_edits(args)?;
    let mut opts = options(args)?;
    let c = compile(ctx, path, &opts)?;
    // Overlays target nodes of a base tree that isn't here: emit references unchecked.
    let resolve = |p: &str| -> Result<(String, String), FmtError> {
        if c.plugin {
            Ok(if p.starts_with('&') {
                (p.to_string(), p.to_string())
            } else {
                (format!("&{{{p}}}"), p.to_string())
            })
        } else {
            target_ref(&c, p)
        }
    };
    let mut blocks: Vec<(String, Vec<String>)> = Vec::new();
    let mut push = |r: String, line: String| match blocks.iter_mut().find(|(k, _)| *k == r) {
        Some((_, v)) => v.push(line),
        None => blocks.push((r, vec![line])),
    };
    let mut new_nodes: Vec<String> = Vec::new();
    for p in &e.add_node {
        let (parent, name) = p
            .rsplit_once('/')
            .ok_or_else(|| FmtError::Args(format!("`add_node` needs an absolute path, got {p}")))?;
        let (r, abs) = resolve(if parent.is_empty() { "/" } else { parent })?;
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b",._+-@".contains(&b))
            || name.is_empty()
        {
            return Err(FmtError::Args(format!("bad node name `{name}`")));
        }
        new_nodes.push(dtb::child_path(&abs, name));
        push(r, format!("\t{name} {{\n\t}};"));
    }
    let node_ref = |p: &str| -> Result<(String, String), FmtError> {
        match new_nodes.iter().find(|n| n.as_str() == p) {
            Some(n) => Ok((format!("&{{{n}}}"), n.clone())),
            None => resolve(p),
        }
    };
    let mut planned = Vec::new();
    for (p, k, v) in &e.set {
        let (r, abs) = node_ref(p)?;
        if !k
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b",._+*#?@-".contains(&b))
            || k.is_empty()
        {
            return Err(FmtError::Args(format!("bad property name `{k}`")));
        }
        push(
            r,
            if v.is_empty() {
                format!("\t{k};")
            } else {
                format!("\t{k} = {v};")
            },
        );
        planned.push((abs, k.clone()));
    }
    for (p, k) in &e.delete_property {
        let (r, abs) = node_ref(p)?;
        if !c.plugin
            && dtb::find_path(&c.fdt.root, &abs)
                .and_then(|x| dtb::prop_of(&c.fdt.root, &x, k))
                .is_none()
        {
            return Err(FmtError::Args(format!("{abs} has no property `{k}`")));
        }
        push(r, format!("\t/delete-property/ {k};"));
    }
    let mut text = std::fs::read_to_string(path)?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("\n/* Edited by theuth */\n");
    for (r, lines) in &blocks {
        text.push_str(&format!("{r} {{\n{}\n}};\n", lines.join("\n")));
    }
    for p in &e.delete_node {
        let (r, _) = node_ref(p)?;
        text.push_str(&format!("/delete-node/ {r};\n"));
    }
    let out = dtb::output_path(path, args, &crate::lower_ext(path));
    // Validate before writing: the edited source must still compile.
    let scratch = ctx.out_path("edit-check", &crate::lower_ext(path));
    std::fs::write(&scratch, &text)?;
    // Includes resolve as they would next to the original.
    opts.include_dirs = path
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(c.include_dirs.iter().cloned())
        .collect();
    let check = compile(ctx, &scratch, &opts);
    let _ = std::fs::remove_file(&scratch);
    let check = check.map_err(|e| FmtError::Args(format!("edit would not compile: {e}")))?;
    if let Some((r, at)) = check.unresolved.iter().find(|u| !c.unresolved.contains(u)) {
        return Err(FmtError::Args(format!(
            "edit references &{r} (in {at}), which resolves to no label or path"
        )));
    }
    std::fs::write(&out, &text)?;
    let after: Vec<Value> = planned
        .iter()
        .filter(|_| !c.plugin)
        .map(|(p, k)| json!({"path": p, "property": k, "value": dtb::prop_of(&check.fdt.root, p, k).map(|v| dtb::value_dts(&v))}))
        .collect();
    Ok(OpResult {
        summary: json!({
            "written": out.display().to_string(),
            "appended": text.lines().rev().take_while(|l| *l != "/* Edited by theuth */").collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"),
            "resulting_values": after,
            "node_count_after": count_nodes(&check.fdt.root),
            "note": "edits are appended as &{/path} override blocks so the original source, comments and includes stay intact",
        }),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}

fn count_nodes(n: &Node) -> usize {
    1 + n.children.iter().map(count_nodes).sum::<usize>()
}

impl Format for DtsFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let t = String::from_utf8_lossy(head);
        let ext = crate::lower_ext(path);
        if t.contains("/dts-v1/") {
            95
        } else if matches!(ext.as_str(), "dts" | "dtsi" | "dtso")
            && (t.contains('{') || t.contains("#include"))
        {
            70
        } else {
            0
        }
    }
    fn args_schema(&self, op: Op) -> Value {
        let mut s = match op {
            Op::Inspect => {
                json!({"type": "object", "description": "Preprocess and compile the source: tree overview, includes, labels, overlay fragments, warnings", "properties": {
                    "max_depth": {"type": "integer", "default": 8, "description": "Deepest node level listed in `tree`"}
                }})
            }
            Op::Query => {
                json!({"type": "object", "description": "Nodes matching every given filter, with decoded properties, labels and the file:line each property was set at", "properties": {
                    "path": {"type": "string", "description": "Absolute node path (\"/soc/serial@9000000\"; the @unit may be omitted), an alias (\"serial0\") or a label (\"&uart0\")"},
                    "label": {"type": "string", "description": "Node with this label (\"uart0\")"},
                    "recursive": {"type": "boolean", "default": false, "description": "With `path`: include every descendant"},
                    "compatible": {"type": "string", "description": "Nodes whose compatible list contains this string (substring match)"},
                    "property": {"type": "string", "description": "Nodes that have this property"},
                    "phandle": {"type": ["string", "integer"], "description": "The node with this phandle (after phandle assignment)"},
                    "status": {"type": "string", "description": "\"okay\" (enabled, including no status), \"disabled\", or an exact status value"}
                }})
            }
            Op::Render => dtb::render_schema(),
            Op::Convert => {
                json!({"type": "object", "description": "to=dtb: compile like dtc (a .dtbo with __fixups__/__local_fixups__ for /plugin/ overlays); to=dts: flattened single-file source with labels; to=csv: every property with its source file:line", "properties": {
                    "symbols": {"type": "boolean", "default": false, "description": "to=dtb: add a __symbols__ node (dtc -@) so overlays can be applied later"}
                }})
            }
            Op::Diff => return dtb::diff_schema(true),
            Op::Edit => {
                let mut e = dtb::edit_schema();
                e["description"] = json!("Append &{/path} override blocks (set/delete properties, add/delete nodes) to the source, keeping its text, comments and includes. The result is compiled to check it before writing; never modifies the input unless in_place=true.");
                e
            }
        };
        s = with_source(s);
        s
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let c = compile(ctx, path, &options(args)?)?;
        dtb::query_fdt(ctx, &c.fdt, args, Some(&c))
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let c = compile(ctx, path, &options(args)?)?;
        dtb::render_fdt(ctx, &c.fdt, &crate::file_stem(path), args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (fa, _) = dtb::load_any(ctx, a, args)?;
        let (fb, _) = dtb::load_any(ctx, b, args)?;
        dtb::diff_fdt(
            ctx,
            &fa,
            &fb,
            (&dtb::file_name(a), &dtb::file_name(b)),
            args,
        )
    }
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(ctx, path, args)
    }
}
