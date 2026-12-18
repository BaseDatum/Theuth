//! The C-preprocessor subset device-tree sources rely on: `#include`, `/include/`, object- and
//! function-like `#define` (with `#`, `##` and `__VA_ARGS__`), `#undef` and `#if`/`#ifdef`/`#elif`
//! conditionals. Output keeps a per-line map back to the source file and line.

use formats::{Ctx, FmtError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Loc {
    pub file: u32,
    pub line: u32,
}

#[derive(Clone, Debug)]
struct Macro {
    params: Option<Vec<String>>,
    variadic: bool,
    body: String,
}

#[derive(Debug, Clone)]
pub struct Include {
    pub from: u32,
    pub line: u32,
    pub spec: String,
    pub resolved: Option<PathBuf>,
}

pub struct Preprocessed {
    pub text: String,
    /// Source location of each output line.
    pub lines: Vec<Loc>,
    pub files: Vec<PathBuf>,
    pub includes: Vec<Include>,
    pub warnings: Vec<String>,
    pub macro_count: usize,
}

pub struct Pp<'c> {
    ctx: &'c Ctx,
    macros: HashMap<String, Macro>,
    dirs: Vec<PathBuf>,
    out: String,
    lines: Vec<Loc>,
    files: Vec<PathBuf>,
    includes: Vec<Include>,
    warnings: Vec<String>,
    depth: usize,
}

struct Incomplete;

pub fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
pub fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Replace comments with spaces (newlines kept) and join backslash-continued lines.
/// Returns the text and, per output line, its 1-based source line.
fn clean(src: &str) -> (Vec<String>, Vec<u32>) {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'"' || c == b'\'' {
            out.push(c);
            i += 1;
            while i < b.len() && b[i] != c && b[i] != b'\n' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    out.push(b[i]);
                    i += 1;
                }
                out.push(b[i]);
                i += 1;
            }
            if i < b.len() && b[i] == c {
                out.push(c);
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            out.push(b' ');
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    out.push(b'\n');
                }
                i += 1;
            }
            i += 2;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    let text = String::from_utf8_lossy(&out).replace("\r\n", "\n");
    let mut lines = Vec::new();
    let mut nums = Vec::new();
    let mut pending: Option<(String, u32)> = None;
    for (n, l) in text.split('\n').enumerate() {
        let (mut acc, start) = pending.take().unwrap_or((String::new(), n as u32 + 1));
        if let Some(body) = l.strip_suffix('\\') {
            acc.push_str(body);
            acc.push(' ');
            pending = Some((acc, start));
            continue;
        }
        acc.push_str(l);
        lines.push(acc);
        nums.push(start);
    }
    if let Some((acc, start)) = pending {
        lines.push(acc);
        nums.push(start);
    }
    (lines, nums)
}

/// Read a quoted or angle-bracketed include spec. Returns (spec, is_system).
fn include_spec(s: &str) -> Option<(String, bool)> {
    let s = s.trim();
    let (open, close, sys) = match s.as_bytes().first()? {
        b'"' => ('"', '"', false),
        b'<' => ('<', '>', true),
        _ => return None,
    };
    let rest = s.strip_prefix(open)?;
    let end = rest.find(close)?;
    Some((rest[..end].to_string(), sys))
}

#[derive(Clone, Copy)]
struct Cond {
    active: bool,
    taken: bool,
    parent: bool,
}

impl<'c> Pp<'c> {
    pub fn new(ctx: &'c Ctx, dirs: Vec<PathBuf>, defines: &[(String, String)]) -> Self {
        let mut macros = HashMap::new();
        for (k, v) in defines {
            macros.insert(
                k.clone(),
                Macro {
                    params: None,
                    variadic: false,
                    body: v.clone(),
                },
            );
        }
        Pp {
            ctx,
            macros,
            dirs,
            out: String::new(),
            lines: vec![],
            files: vec![],
            includes: vec![],
            warnings: vec![],
            depth: 0,
        }
    }

    pub fn run(mut self, path: &Path) -> Result<Preprocessed, FmtError> {
        self.file(path)?;
        Ok(Preprocessed {
            text: self.out,
            lines: self.lines,
            files: self.files,
            includes: self.includes,
            warnings: self.warnings,
            macro_count: self.macros.len(),
        })
    }

    fn emit(&mut self, s: &str, loc: Loc) {
        for part in s.split('\n') {
            self.out.push_str(part);
            self.out.push('\n');
            self.lines.push(loc);
        }
    }

    fn resolve(&self, cur: &Path, spec: &str, sys: bool) -> Option<PathBuf> {
        let here = cur.parent().map(|d| d.join(spec));
        let dirs = self.dirs.iter().map(|d| d.join(spec));
        let cands: Vec<PathBuf> = if sys {
            dirs.chain(here).collect()
        } else {
            here.into_iter().chain(dirs).collect()
        };
        cands.into_iter().find(|p| p.is_file())
    }

    fn do_include(
        &mut self,
        cur: &Path,
        fid: u32,
        line: u32,
        spec: &str,
        sys: bool,
    ) -> Result<(), FmtError> {
        let resolved = self.resolve(cur, spec, sys);
        self.includes.push(Include {
            from: fid,
            line,
            spec: spec.to_string(),
            resolved: resolved.clone(),
        });
        match resolved {
            Some(p) => {
                if self.depth > 40 {
                    return Err(FmtError::Parse(format!(
                        "#include nesting deeper than 40 at {spec}"
                    )));
                }
                self.file(&p)
            }
            None => {
                self.warnings.push(format!(
                    "{}:{line}: include `{spec}` not found (pass include_dirs)",
                    cur.display()
                ));
                Ok(())
            }
        }
    }

    fn file(&mut self, path: &Path) -> Result<(), FmtError> {
        self.ctx.check_deadline()?;
        let len = std::fs::metadata(path)?.len();
        if len > 32 << 20 {
            return Err(FmtError::TooLarge(format!(
                "{}: {len} bytes",
                path.display()
            )));
        }
        let src = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
        let fid = self.files.len() as u32;
        self.files.push(path.to_path_buf());
        self.depth += 1;
        let (lines, nums) = clean(&src);
        let mut conds: Vec<Cond> = Vec::new();
        let active = |c: &Vec<Cond>| c.last().is_none_or(|c| c.active);
        let mut pending: Option<(String, Loc)> = None;
        let mut i = 0;
        while i < lines.len() {
            let raw = &lines[i];
            let loc = Loc {
                file: fid,
                line: nums[i],
            };
            i += 1;
            let t = raw.trim_start();
            if let Some(d) = t.strip_prefix('#') {
                let d = d.trim_start();
                let word_len = d.bytes().take_while(|&c| is_ident(c)).count();
                let (word, rest) = d.split_at(word_len);
                let is_dir = matches!(
                    word,
                    "include"
                        | "define"
                        | "undef"
                        | "ifdef"
                        | "ifndef"
                        | "if"
                        | "elif"
                        | "else"
                        | "endif"
                        | "error"
                        | "warning"
                        | "pragma"
                        | "line"
                ) || (word_len > 0 && word.bytes().all(|c| c.is_ascii_digit()));
                if is_dir && pending.is_none() {
                    let on = active(&conds);
                    match word {
                        "ifdef" | "ifndef" => {
                            let name = rest
                                .trim()
                                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                                .next()
                                .unwrap_or("");
                            let v = self.macros.contains_key(name) == (word == "ifdef");
                            conds.push(Cond {
                                active: on && v,
                                taken: v,
                                parent: on,
                            });
                        }
                        "if" => {
                            let v = on && self.eval_if(rest, path, loc.line);
                            conds.push(Cond {
                                active: v,
                                taken: v,
                                parent: on,
                            });
                        }
                        "elif" => {
                            let Some(c) = conds.last().copied() else {
                                continue;
                            };
                            let v = !c.taken && c.parent && self.eval_if(rest, path, loc.line);
                            *conds.last_mut().unwrap() = Cond {
                                active: v,
                                taken: c.taken || v,
                                parent: c.parent,
                            };
                        }
                        "else" => {
                            if let Some(c) = conds.last_mut() {
                                c.active = c.parent && !c.taken;
                                c.taken = true;
                            }
                        }
                        "endif" => {
                            conds.pop();
                        }
                        _ if !on => {}
                        "include" => {
                            let expanded = if include_spec(rest).is_some() {
                                rest.to_string()
                            } else {
                                self.expand_line(rest)
                            };
                            match include_spec(&expanded) {
                                Some((spec, sys)) => {
                                    self.do_include(path, fid, loc.line, &spec, sys)?
                                }
                                None => self.warnings.push(format!(
                                    "{}:{}: malformed #include",
                                    path.display(),
                                    loc.line
                                )),
                            }
                        }
                        "define" => self.define(rest),
                        "undef" => {
                            self.macros.remove(rest.trim());
                        }
                        "error" => {
                            return Err(FmtError::Parse(format!(
                                "{}:{}: #error {}",
                                path.display(),
                                loc.line,
                                rest.trim()
                            )));
                        }
                        "warning" => self.warnings.push(format!(
                            "{}:{}: #warning {}",
                            path.display(),
                            loc.line,
                            rest.trim()
                        )),
                        _ => {}
                    }
                    self.emit("", loc);
                    continue;
                }
            }
            if !active(&conds) {
                self.emit("", loc);
                continue;
            }
            let mut raw = raw.clone();
            if pending.is_none() {
                // `/include/ "file"` is token-level in dtc: it may sit mid-line.
                while let Some((before, spec, after)) = split_include(&raw) {
                    let e = self.expand_line(&before);
                    self.emit(&e, loc);
                    self.do_include(path, fid, loc.line, &spec, false)?;
                    raw = after;
                }
            }
            let (text, at) = match pending.take() {
                Some((mut acc, at)) => {
                    acc.push('\n');
                    acc.push_str(&raw);
                    (acc, at)
                }
                None => (raw, loc),
            };
            match self.expand(&text, &mut Vec::new()) {
                Ok(e) => {
                    let joined = text.matches('\n').count();
                    self.emit(&e.replace('\n', " "), at);
                    for _ in 0..joined {
                        self.emit("", loc);
                    }
                }
                Err(Incomplete) if i < lines.len() && text.matches('\n').count() < 64 => {
                    pending = Some((text, at))
                }
                Err(Incomplete) => self.emit(&text, at),
            }
        }
        if let Some((text, at)) = pending {
            self.emit(&text, at);
        }
        if !conds.is_empty() {
            self.warnings.push(format!(
                "{}: {} unterminated #if block(s)",
                path.display(),
                conds.len()
            ));
        }
        self.depth -= 1;
        Ok(())
    }

    fn define(&mut self, rest: &str) {
        let rest = rest.trim_start();
        let n = rest.bytes().take_while(|&c| is_ident(c)).count();
        if n == 0 {
            return;
        }
        let name = rest[..n].to_string();
        let after = &rest[n..];
        let m = if let Some(p) = after.strip_prefix('(') {
            let close = p.find(')').unwrap_or(p.len());
            let mut params: Vec<String> = p[..close]
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let variadic = params.last().is_some_and(|l| l.ends_with("..."));
            if variadic {
                let l = params.pop().unwrap();
                let named = l.trim_end_matches("...").trim();
                params.push(if named.is_empty() {
                    "__VA_ARGS__".into()
                } else {
                    named.to_string()
                });
            }
            Macro {
                params: Some(params),
                variadic,
                body: p.get(close + 1..).unwrap_or("").trim().to_string(),
            }
        } else {
            Macro {
                params: None,
                variadic: false,
                body: after.trim().to_string(),
            }
        };
        self.macros.insert(name, m);
    }

    fn eval_if(&mut self, expr: &str, path: &Path, line: u32) -> bool {
        // `defined X` / `defined(X)` before expansion.
        let b = expr.as_bytes();
        let mut s = String::new();
        let mut i = 0;
        while i < b.len() {
            if is_ident_start(b[i]) {
                let st = i;
                while i < b.len() && is_ident(b[i]) {
                    i += 1;
                }
                let w = &expr[st..i];
                if w == "defined" {
                    let mut j = i;
                    while j < b.len() && b[j] == b' ' {
                        j += 1;
                    }
                    let paren = b.get(j) == Some(&b'(');
                    if paren {
                        j += 1;
                    }
                    while j < b.len() && b[j] == b' ' {
                        j += 1;
                    }
                    let ns = j;
                    while j < b.len() && is_ident(b[j]) {
                        j += 1;
                    }
                    let name = &expr[ns..j];
                    if paren {
                        while j < b.len() && b[j] != b')' {
                            j += 1;
                        }
                        j += 1;
                    }
                    s.push_str(if self.macros.contains_key(name) {
                        " 1 "
                    } else {
                        " 0 "
                    });
                    i = j.min(b.len());
                } else {
                    s.push_str(w);
                }
            } else {
                s.push(b[i] as char);
                i += 1;
            }
        }
        let e = self.expand_line(&s);
        match eval_expr(&e, &|_| Some(0)) {
            Ok(v) => v != 0,
            Err(err) => {
                self.warnings.push(format!(
                    "{}:{line}: #if {}: {err}",
                    path.display(),
                    expr.trim()
                ));
                false
            }
        }
    }

    fn expand_line(&self, s: &str) -> String {
        self.expand(s, &mut Vec::new())
            .unwrap_or_else(|_| s.to_string())
    }

    fn expand(&self, s: &str, hide: &mut Vec<String>) -> Result<String, Incomplete> {
        let b = s.as_bytes();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c == b'"' || c == b'\'' {
                let st = i;
                i += 1;
                while i < b.len() && b[i] != c {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                out.push_str(&s[st..i]);
            } else if c.is_ascii_digit() {
                let st = i;
                while i < b.len() && (is_ident(b[i]) || b[i] == b'.') {
                    i += 1;
                }
                out.push_str(&s[st..i]);
            } else if is_ident_start(c) {
                let st = i;
                while i < b.len() && is_ident(b[i]) {
                    i += 1;
                }
                let name = &s[st..i];
                let Some(m) = self
                    .macros
                    .get(name)
                    .filter(|_| !hide.iter().any(|h| h == name))
                else {
                    out.push_str(name);
                    continue;
                };
                match &m.params {
                    None => {
                        hide.push(name.to_string());
                        let e = self.expand(&m.body, hide);
                        hide.pop();
                        out.push_str(&e?);
                    }
                    Some(params) => {
                        let mut j = i;
                        while j < b.len() && b[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j >= b.len() {
                            // Name at end of line: may be a call continued on the next line.
                            if j > i || !params.is_empty() {
                                return Err(Incomplete);
                            }
                            out.push_str(name);
                            continue;
                        }
                        if b[j] != b'(' {
                            out.push_str(name);
                            continue;
                        }
                        let (args, end) = split_args(s, j + 1).ok_or(Incomplete)?;
                        i = end;
                        let body = self.substitute(m, &args, hide)?;
                        hide.push(name.to_string());
                        let e = self.expand(&body, hide);
                        hide.pop();
                        out.push_str(&e?);
                    }
                }
            } else {
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Ok(out)
    }

    fn substitute(
        &self,
        m: &Macro,
        args: &[String],
        hide: &mut Vec<String>,
    ) -> Result<String, Incomplete> {
        let params = m.params.as_deref().unwrap_or(&[]);
        let mut args: Vec<String> = args.to_vec();
        if params.is_empty() && args.len() == 1 && args[0].is_empty() {
            args.clear();
        }
        if m.variadic && args.len() >= params.len() && !params.is_empty() {
            let tail = args.split_off(params.len() - 1).join(", ");
            args.push(tail);
        }
        while args.len() < params.len() {
            args.push(String::new());
        }
        let toks = tokens(&m.body);
        let prev_nonws = |k: usize| {
            toks[..k]
                .iter()
                .rev()
                .find(|t| !t.trim().is_empty())
                .map(String::as_str)
        };
        let next_nonws = |k: usize| {
            toks[k + 1..]
                .iter()
                .find(|t| !t.trim().is_empty())
                .map(String::as_str)
        };
        let mut parts: Vec<String> = Vec::new();
        let mut k = 0;
        while k < toks.len() {
            let t = &toks[k];
            if t == "#" {
                if let Some((off, name)) = toks[k + 1..]
                    .iter()
                    .enumerate()
                    .find(|(_, t)| !t.trim().is_empty())
                {
                    if let Some(pi) = params.iter().position(|p| p == name) {
                        parts.push(format!(
                            "\"{}\"",
                            args[pi].replace('\\', "\\\\").replace('"', "\\\"")
                        ));
                        k += off + 2;
                        continue;
                    }
                }
            }
            if let Some(pi) = params.iter().position(|p| p == t) {
                let raw = prev_nonws(k) == Some("##") || next_nonws(k) == Some("##");
                parts.push(if raw {
                    args[pi].clone()
                } else {
                    self.expand(&args[pi], hide)?
                });
            } else {
                parts.push(t.clone());
            }
            k += 1;
        }
        // Token pasting: drop `##` and the whitespace around it.
        let mut out = String::new();
        let mut skip_ws = false;
        for p in parts {
            if p == "##" {
                while out.ends_with(|c: char| c.is_whitespace()) {
                    out.pop();
                }
                skip_ws = true;
                continue;
            }
            if skip_ws && p.trim().is_empty() {
                continue;
            }
            skip_ws = false;
            out.push_str(&p);
        }
        Ok(out)
    }
}

/// Split a line at the first `/include/ "file"` outside a string: (before, file, after).
fn split_include(line: &str) -> Option<(String, String, String)> {
    let b = line.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if in_str => i += 1,
            b'"' => in_str = !in_str,
            b'/' if !in_str && line[i..].starts_with("/include/") => {
                let rest = line[i + 9..].trim_start();
                let (spec, _) = include_spec(rest).filter(|_| rest.starts_with('"'))?;
                let after = &rest[spec.len() + 2..];
                return Some((line[..i].to_string(), spec, after.to_string()));
            }
            _ => {}
        }
        i += 1;
    }
    None
}
/// Split a macro body into identifier, string, `#`/`##`, whitespace and single-char tokens.
fn tokens(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut v = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let st = i;
        let c = b[i];
        if is_ident(c) {
            while i < b.len() && (is_ident(b[i]) || (c.is_ascii_digit() && b[i] == b'.')) {
                i += 1;
            }
        } else if c == b'"' || c == b'\'' {
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
        } else if c == b'#' && b.get(i + 1) == Some(&b'#') {
            i += 2;
        } else if c.is_ascii_whitespace() {
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
        } else {
            i += s[i..].chars().next().unwrap().len_utf8();
        }
        v.push(s[st..i].to_string());
    }
    v
}

/// Arguments of a macro call starting just after `(`; returns them and the index after `)`.
fn split_args(s: &str, start: usize) -> Option<(Vec<String>, usize)> {
    let b = s.as_bytes();
    let mut depth = 0;
    let mut args = Vec::new();
    let mut cur = start;
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' if depth == 0 => {
                args.push(s[cur..i].trim().to_string());
                return Some((args, i + 1));
            }
            b')' => depth -= 1,
            b',' if depth == 0 => {
                args.push(s[cur..i].trim().to_string());
                cur = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// C integer-expression evaluator (u64, wrapping) for `#if` and DTS cell expressions.
/// `ident` resolves bare identifiers (None = error).
pub fn eval_expr(s: &str, ident: &dyn Fn(&str) -> Option<u64>) -> Result<u64, String> {
    let mut p = Ex {
        b: s.as_bytes(),
        i: 0,
        ident,
    };
    let v = p.ternary()?;
    p.ws();
    if p.i < p.b.len() {
        return Err(format!("unexpected `{}`", &s[p.i..]));
    }
    Ok(v)
}

struct Ex<'a> {
    b: &'a [u8],
    i: usize,
    ident: &'a dyn Fn(&str) -> Option<u64>,
}

/// Parse an integer literal (decimal, 0x hex, 0 octal, 0b binary, with U/L suffixes) at `b`.
pub fn parse_int(b: &[u8]) -> Option<(u64, usize)> {
    let mut i = 0;
    let (radix, st) = if b.len() > 1 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X') {
        (16, 2)
    } else if b.len() > 1
        && b[0] == b'0'
        && (b[1] == b'b' || b[1] == b'B')
        && b.get(2).is_some_and(|c| *c == b'0' || *c == b'1')
    {
        (2, 2)
    } else if b.first() == Some(&b'0') {
        (8, 0)
    } else {
        (10, 0)
    };
    i += st;
    let ds = i;
    while i < b.len() && (b[i] as char).is_digit(radix) {
        i += 1;
    }
    if i == ds {
        return None;
    }
    let v = u64::from_str_radix(std::str::from_utf8(&b[ds..i]).ok()?, radix).ok()?;
    while i < b.len() && matches!(b[i], b'u' | b'U' | b'l' | b'L') {
        i += 1;
    }
    Some((v, i))
}

/// Parse a C char literal starting at `'`; returns (value, bytes consumed).
pub fn parse_char(b: &[u8]) -> Option<(u64, usize)> {
    if b.first() != Some(&b'\'') {
        return None;
    }
    let (v, n) = unescape_one(&b[1..])?;
    if b.get(1 + n) != Some(&b'\'') {
        return None;
    }
    Some((v as u64, n + 2))
}

/// One possibly-escaped byte; returns (byte, consumed).
pub fn unescape_one(b: &[u8]) -> Option<(u8, usize)> {
    let c = *b.first()?;
    if c != b'\\' {
        return Some((c, 1));
    }
    let e = *b.get(1)?;
    Some(match e {
        b'n' => (b'\n', 2),
        b't' => (b'\t', 2),
        b'r' => (b'\r', 2),
        b'a' => (7, 2),
        b'b' => (8, 2),
        b'v' => (11, 2),
        b'f' => (12, 2),
        b'x' => {
            let n = b[2..]
                .iter()
                .take(2)
                .take_while(|c| c.is_ascii_hexdigit())
                .count();
            let v = u8::from_str_radix(std::str::from_utf8(&b[2..2 + n]).ok()?, 16).ok()?;
            (v, 2 + n)
        }
        b'0'..=b'7' => {
            let n = b[1..]
                .iter()
                .take(3)
                .take_while(|c| (b'0'..=b'7').contains(c))
                .count();
            let v = u32::from_str_radix(std::str::from_utf8(&b[1..1 + n]).ok()?, 8).ok()?;
            (v as u8, 1 + n)
        }
        other => (other, 2),
    })
}

impl Ex<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, op: &str) -> bool {
        self.ws();
        if self.b[self.i..].starts_with(op.as_bytes()) {
            // Don't split `<<` into `<`, `&&` into `&`, etc.
            let next = self.b.get(self.i + op.len()).copied();
            let ambiguous = match op {
                "<" => matches!(next, Some(b'<') | Some(b'=')),
                ">" => matches!(next, Some(b'>') | Some(b'=')),
                "&" => next == Some(b'&'),
                "|" => next == Some(b'|'),
                "!" => next == Some(b'='),
                "=" => true,
                _ => false,
            };
            if !ambiguous {
                self.i += op.len();
                return true;
            }
        }
        false
    }
    fn ternary(&mut self) -> Result<u64, String> {
        let c = self.bin(0)?;
        if self.eat("?") {
            let a = self.ternary()?;
            if !self.eat(":") {
                return Err("expected `:`".into());
            }
            let b = self.ternary()?;
            return Ok(if c != 0 { a } else { b });
        }
        Ok(c)
    }
    fn bin(&mut self, level: usize) -> Result<u64, String> {
        const LEVELS: [&[&str]; 10] = [
            &["||"],
            &["&&"],
            &["|"],
            &["^"],
            &["&"],
            &["==", "!="],
            &["<=", ">=", "<", ">"],
            &["<<", ">>"],
            &["+", "-"],
            &["*", "/", "%"],
        ];
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut l = self.bin(level + 1)?;
        'outer: loop {
            for op in LEVELS[level] {
                if self.eat(op) {
                    let r = self.bin(level + 1)?;
                    l = match *op {
                        "||" => ((l != 0) || (r != 0)) as u64,
                        "&&" => ((l != 0) && (r != 0)) as u64,
                        "|" => l | r,
                        "^" => l ^ r,
                        "&" => l & r,
                        "==" => (l == r) as u64,
                        "!=" => (l != r) as u64,
                        "<=" => (l <= r) as u64,
                        ">=" => (l >= r) as u64,
                        "<" => (l < r) as u64,
                        ">" => (l > r) as u64,
                        "<<" => l.checked_shl(r as u32).unwrap_or(0),
                        ">>" => l.checked_shr(r as u32).unwrap_or(0),
                        "+" => l.wrapping_add(r),
                        "-" => l.wrapping_sub(r),
                        "*" => l.wrapping_mul(r),
                        "/" => l.checked_div(r).ok_or("division by zero")?,
                        _ => l.checked_rem(r).ok_or("division by zero")?,
                    };
                    continue 'outer;
                }
            }
            return Ok(l);
        }
    }
    fn unary(&mut self) -> Result<u64, String> {
        if self.eat("-") {
            return Ok(self.unary()?.wrapping_neg());
        }
        if self.eat("+") {
            return self.unary();
        }
        if self.eat("~") {
            return Ok(!self.unary()?);
        }
        if self.eat("!") {
            return Ok((self.unary()? == 0) as u64);
        }
        self.ws();
        let rest = &self.b[self.i..];
        match rest.first() {
            Some(b'(') => {
                self.i += 1;
                let v = self.ternary()?;
                if !self.eat(")") {
                    return Err("expected `)`".into());
                }
                Ok(v)
            }
            Some(b'\'') => {
                let (v, n) = parse_char(rest).ok_or("bad character literal")?;
                self.i += n;
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() => {
                let (v, n) = parse_int(rest).ok_or("bad integer literal")?;
                self.i += n;
                Ok(v)
            }
            Some(c) if is_ident_start(*c) => {
                let n = rest.iter().take_while(|c| is_ident(**c)).count();
                let name = std::str::from_utf8(&rest[..n]).unwrap_or("");
                self.i += n;
                (self.ident)(name).ok_or_else(|| format!("undefined symbol `{name}`"))
            }
            Some(c) => Err(format!("unexpected `{}`", *c as char)),
            None => Err("unexpected end of expression".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions() {
        let none = |_: &str| None;
        assert_eq!(eval_expr("(1 << 4) | 3", &none), Ok(19));
        assert_eq!(eval_expr("2 + 3 * 4 - 1", &none), Ok(13));
        assert_eq!(eval_expr("0x10 >= 16 && 'a' == 97 ? 7 : 9", &none), Ok(7));
        assert_eq!(eval_expr("-1", &none), Ok(u64::MAX));
        assert_eq!(eval_expr("~0 & 0xff", &none), Ok(255));
        assert_eq!(eval_expr("010 + 1UL", &none), Ok(9));
        assert!(eval_expr("FOO + 1", &none).is_err());
    }
}
