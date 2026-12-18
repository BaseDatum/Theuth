//! SysML v2 textual notation (.sysml): a tokenizer and tolerant recursive-descent parser for the KerML/SysML v2
//! subset used by the OMG SysML-v2-Release examples (packages, definitions and usages of parts, attributes, ports,
//! items, connections/interfaces, flows, actions with successions, states with transitions, requirements with
//! subject/require constraint, satisfy/verify/allocate, imports, aliases, comments and doc). Names resolve through
//! lexical scopes, imports and inherited members (typing/specialization/redefinition); references into the standard
//! library are counted as external rather than unresolved. Edit renames an element with its references, or sets a
//! feature value, by splicing the source text and re-parsing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};

use crate::model::{Element, End, Link, Model, Unresolved};
use crate::ops;

// ------------------------------------------------------------------------------------------------ lexer

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TK {
    Ident,
    /// 'unrestricted name' (text is unquoted)
    Name,
    Num,
    Str,
    Sym,
    /// /* block comment */ (text is the cleaned body)
    Comment,
}

#[derive(Clone, Debug)]
struct Tok {
    k: TK,
    s: String,
    a: usize,
    b: usize,
}

const SYMS: [&str; 44] = [
    "::>", ":>>", "===", "!==", "::", ":>", ":=", "=>", "->", "==", "!=", "<=", ">=", "..", "**",
    "@@", "{", "}", "(", ")", "[", "]", ";", ",", ".", ":", "=", "<", ">", "+", "-", "*", "/", "%",
    "^", "!", "~", "?", "#", "@", "&", "|", "$", "'",
];

fn clean_comment(body: &str) -> String {
    body.lines()
        .map(|l| {
            let t = l.trim();
            let t = t.strip_prefix('*').unwrap_or(t);
            t.trim()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn lex(src: &str) -> Result<Vec<Tok>, FmtError> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            if b.get(i + 2) == Some(&b'*') {
                // //* note */
                match src[i + 3..].find("*/") {
                    Some(e) => i = i + 3 + e + 2,
                    None => i = b.len(),
                }
            } else {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let e = src[i + 2..]
                .find("*/")
                .map(|e| i + 2 + e)
                .ok_or_else(|| FmtError::Parse(format!("unterminated comment at byte {i}")))?;
            out.push(Tok {
                k: TK::Comment,
                s: clean_comment(&src[i + 2..e]),
                a: i,
                b: e + 2,
            });
            i = e + 2;
            continue;
        }
        if c == b'\'' || c == b'"' {
            let q = c;
            let mut j = i + 1;
            let mut s = String::new();
            while j < b.len() && b[j] != q {
                if b[j] == b'\\' && j + 1 < b.len() {
                    j += 1;
                }
                let ch = src[j..].chars().next().unwrap_or(' ');
                s.push(ch);
                j += ch.len_utf8();
            }
            if j >= b.len() {
                return Err(FmtError::Parse(format!(
                    "unterminated {} at byte {i}",
                    if q == b'"' { "string" } else { "name" }
                )));
            }
            out.push(Tok {
                k: if q == b'"' { TK::Str } else { TK::Name },
                s,
                a: i,
                b: j + 1,
            });
            i = j + 1;
            continue;
        }
        if c.is_ascii_digit() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
            }
            if j < b.len() && (b[j] == b'e' || b[j] == b'E') {
                let mut k = j + 1;
                if k < b.len() && (b[k] == b'+' || b[k] == b'-') {
                    k += 1;
                }
                if k < b.len() && b[k].is_ascii_digit() {
                    j = k;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                }
            }
            out.push(Tok {
                k: TK::Num,
                s: src[i..j].to_string(),
                a: i,
                b: j,
            });
            i = j;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let mut j = i;
            while j < b.len() {
                let ch = src[j..].chars().next().unwrap_or(' ');
                if ch.is_alphanumeric() || ch == '_' {
                    j += ch.len_utf8();
                } else {
                    break;
                }
            }
            if j == i {
                j = i + src[i..].chars().next().map_or(1, char::len_utf8);
            }
            out.push(Tok {
                k: TK::Ident,
                s: src[i..j].to_string(),
                a: i,
                b: j,
            });
            i = j;
            continue;
        }
        match SYMS.iter().find(|s| src[i..].starts_with(*s)) {
            Some(s) => {
                out.push(Tok {
                    k: TK::Sym,
                    s: s.to_string(),
                    a: i,
                    b: i + s.len(),
                });
                i += s.len();
            }
            None => {
                let ch = src[i..].chars().next().unwrap_or(' ');
                out.push(Tok {
                    k: TK::Sym,
                    s: ch.to_string(),
                    a: i,
                    b: i + ch.len_utf8(),
                });
                i += ch.len_utf8();
            }
        }
    }
    Ok(out)
}

const KEYWORDS: &[&str] = &[
    "about",
    "abstract",
    "accept",
    "action",
    "actor",
    "after",
    "alias",
    "all",
    "allocate",
    "allocation",
    "analysis",
    "and",
    "as",
    "assert",
    "assign",
    "assume",
    "at",
    "attribute",
    "bind",
    "binding",
    "by",
    "calc",
    "case",
    "comment",
    "composite",
    "concern",
    "connect",
    "connection",
    "constant",
    "constraint",
    "crosses",
    "decide",
    "def",
    "default",
    "defined",
    "dependency",
    "derived",
    "do",
    "doc",
    "else",
    "end",
    "entry",
    "enum",
    "event",
    "exhibit",
    "exit",
    "expose",
    "false",
    "filter",
    "first",
    "flow",
    "for",
    "fork",
    "frame",
    "from",
    "hastype",
    "if",
    "implies",
    "import",
    "in",
    "include",
    "individual",
    "inout",
    "interface",
    "istype",
    "item",
    "join",
    "language",
    "library",
    "locale",
    "loop",
    "merge",
    "message",
    "meta",
    "metadata",
    "new",
    "nonunique",
    "not",
    "null",
    "objective",
    "occurrence",
    "of",
    "or",
    "ordered",
    "out",
    "package",
    "parallel",
    "part",
    "perform",
    "port",
    "portion",
    "private",
    "protected",
    "public",
    "readonly",
    "redefines",
    "ref",
    "references",
    "render",
    "rendering",
    "rep",
    "require",
    "requirement",
    "return",
    "satisfy",
    "send",
    "snapshot",
    "specializes",
    "stakeholder",
    "standard",
    "state",
    "subject",
    "subsets",
    "succession",
    "terminate",
    "then",
    "timeslice",
    "to",
    "transition",
    "true",
    "typed",
    "until",
    "use",
    "var",
    "variant",
    "variation",
    "verification",
    "verify",
    "via",
    "view",
    "viewpoint",
    "when",
    "while",
    "xor",
];

fn is_kw(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

// ------------------------------------------------------------------------------------------------ parser

#[derive(Clone, Debug)]
struct Seg {
    name: String,
    span: (usize, usize),
}

#[derive(Clone, Debug)]
enum RefT {
    Path {
        segs: Vec<Seg>,
        wildcard: Option<String>,
    },
    /// The n-th declaration in the same body.
    Local(usize),
    /// The owning element.
    Owner,
}

impl RefT {
    fn text(&self) -> String {
        match self {
            RefT::Path { segs, wildcard } => {
                let mut s = segs
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(".");
                if let Some(w) = wildcard {
                    s.push_str(w);
                }
                s
            }
            RefT::Local(n) => format!("#{n}"),
            RefT::Owner => "(owner)".into(),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Decl {
    kind: String,
    name: Option<String>,
    name_span: Option<(usize, usize)>,
    /// Name inferred from a redefinition (no token of its own).
    implicit_name: bool,
    short_name: Option<String>,
    refs: Vec<(String, RefT)>,
    value: Option<(String, (usize, usize))>,
    /// Byte offset of the `;` or `{` that ends the header.
    header_end: usize,
    /// (`{` offset, `}` offset)
    body: Option<(usize, usize)>,
    children: Vec<Decl>,
    doc: Option<String>,
    attrs: BTreeMap<String, String>,
}

struct Parser<'s> {
    src: &'s str,
    t: Vec<Tok>,
    p: usize,
    diags: Vec<String>,
}

const MODIFIERS: &[&str] = &[
    "abstract",
    "variation",
    "readonly",
    "derived",
    "end",
    "in",
    "out",
    "inout",
    "ref",
    "individual",
    "snapshot",
    "timeslice",
    "constant",
    "composite",
    "portion",
    "var",
    "nonunique",
    "ordered",
    "variant",
];

/// Kinds whose first bare name in the header is a reference, not a new name; with the initial role.
fn initial_role(kind: &str) -> &'static str {
    match kind {
        "satisfy" | "assert satisfy" | "not satisfy" | "verify" => "req",
        "perform" | "exhibit" | "include" | "require" | "assume" | "expose" | "frame"
        | "filter" | "render" => "ref",
        "connect" | "bind" | "allocate" => "end",
        "first" => "source",
        "accept" => "trigger",
        "send" => "payload",
        "if" => "guard",
        "metadata usage" => "typed_by",
        _ => "name",
    }
}

impl<'s> Parser<'s> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }
    fn peek_at(&self, k: usize) -> Option<&Tok> {
        self.t.get(self.p + k)
    }
    fn is_kw(&self, s: &str) -> bool {
        self.peek().is_some_and(|t| t.k == TK::Ident && t.s == s)
    }
    fn is_sym(&self, s: &str) -> bool {
        self.peek().is_some_and(|t| t.k == TK::Sym && t.s == s)
    }
    fn at_name(&self) -> bool {
        self.peek()
            .is_some_and(|t| (t.k == TK::Ident && !is_kw(&t.s)) || t.k == TK::Name)
    }
    fn src_end(&self) -> usize {
        self.src.len()
    }

    /// Parse members until `}` (not consumed) or EOF.
    fn body(&mut self, owner_kind: &str) -> (Vec<Decl>, Option<String>, Vec<String>) {
        let mut out: Vec<Decl> = Vec::new();
        let mut doc: Option<String> = None;
        let mut exprs: Vec<String> = Vec::new();
        let mut prev: Option<RefT> = None;
        while let Some(t) = self.peek() {
            if t.k == TK::Sym && t.s == "}" {
                break;
            }
            if t.k == TK::Sym && t.s == ";" {
                self.p += 1;
                continue;
            }
            let before = self.p;
            match self.member(owner_kind, &mut out, &mut prev) {
                Member::Doc(d) => {
                    doc = Some(match doc {
                        Some(o) => format!("{o}\n{d}"),
                        None => d,
                    })
                }
                Member::Expr(e) => exprs.push(e),
                Member::Done => {}
            }
            if self.p == before {
                // Never stall: skip the offending token.
                let t = &self.t[self.p];
                self.diags
                    .push(format!("skipped unexpected {:?} at byte {}", t.s, t.a));
                self.p += 1;
            }
        }
        (out, doc, exprs)
    }

    fn qname(&mut self) -> Option<RefT> {
        let mut segs = Vec::new();
        let mut wildcard = None;
        if !self.at_name() {
            return None;
        }
        loop {
            let t = self.peek()?.clone();
            segs.push(Seg {
                name: t.s.clone(),
                span: (t.a, t.b),
            });
            self.p += 1;
            if self.is_sym("::") || self.is_sym(".") {
                let next = self.peek_at(1);
                match next {
                    Some(n) if (n.k == TK::Ident && !is_kw(&n.s)) || n.k == TK::Name => {
                        self.p += 1;
                        continue;
                    }
                    Some(n)
                        if n.k == TK::Sym && (n.s == "*" || n.s == "**") && self.is_sym("::") =>
                    {
                        wildcard = Some(format!("::{}", n.s));
                        self.p += 2;
                        if self.is_sym("::") && self.peek_at(1).is_some_and(|n| n.s == "**") {
                            self.p += 2;
                        }
                    }
                    _ => {}
                }
            }
            break;
        }
        Some(RefT::Path { segs, wildcard })
    }

    /// Source text from token `from` (inclusive) to just before the current token.
    fn text_since(&self, from: usize) -> (String, (usize, usize)) {
        if from >= self.p || from >= self.t.len() {
            let at = self.t.get(from).map_or(self.src_end(), |t| t.a);
            return (String::new(), (at, at));
        }
        let a = self.t[from].a;
        let b = self.t[self.p - 1].b;
        (self.src[a..b].trim().to_string(), (a, b))
    }

    /// Skip an expression: stop at depth-0 `;`, `{`, `}` or one of `stops` keywords.
    fn skip_expr(&mut self, stops: &[&str], stop_on_brace: bool) {
        let mut depth = 0i32;
        while let Some(t) = self.peek() {
            if t.k == TK::Sym {
                match t.s.as_str() {
                    "(" | "[" => depth += 1,
                    ")" | "]" => depth -= 1,
                    ";" if depth <= 0 => return,
                    "{" if depth <= 0 && stop_on_brace => return,
                    "{" => depth += 1,
                    "}" if depth <= 0 => return,
                    "}" => depth -= 1,
                    _ => {}
                }
            } else if t.k == TK::Ident && depth <= 0 && stops.contains(&t.s.as_str()) {
                return;
            }
            self.p += 1;
        }
    }

    fn member(&mut self, owner_kind: &str, out: &mut Vec<Decl>, prev: &mut Option<RefT>) -> Member {
        while self.is_kw("public") || self.is_kw("private") || self.is_kw("protected") {
            self.p += 1;
        }
        // Leading comment block or doc.
        if let Some(t) = self.peek() {
            if t.k == TK::Comment {
                let text = t.s.clone();
                self.p += 1;
                out.push(Decl {
                    kind: "comment".into(),
                    doc: Some(text),
                    header_end: self.t[self.p - 1].b,
                    ..Default::default()
                });
                return Member::Done;
            }
        }
        if self.is_kw("doc") {
            self.p += 1;
            if self.at_name() {
                self.p += 1;
            }
            if self.peek().is_some_and(|t| t.k == TK::Comment) {
                let s = self.t[self.p].s.clone();
                self.p += 1;
                return Member::Doc(s);
            }
            return Member::Done;
        }
        if self.is_kw("import") {
            self.p += 1;
            if self.is_kw("all") {
                self.p += 1;
            }
            let start = self.peek().map_or(0, |t| t.a);
            let r = self.qname();
            if self.is_sym("[") {
                self.skip_expr(&[], true);
            }
            let end = self.peek().map_or(self.src_end(), |t| t.a);
            if self.is_sym(";") {
                self.p += 1;
            }
            if let Some(r) = r {
                let mut d = Decl {
                    kind: "import".into(),
                    header_end: end,
                    ..Default::default()
                };
                d.attrs
                    .insert("import".into(), self.src[start..end].trim().to_string());
                d.refs.push(("imports".into(), r));
                out.push(d);
            }
            return Member::Done;
        }
        let mut then_prefix = false;
        if self.is_kw("then") {
            then_prefix = true;
            self.p += 1;
            // `then x;` — succession to an existing element.
            if self.at_name()
                && self
                    .peek_at(1)
                    .is_some_and(|t| t.k == TK::Sym && t.s == ";")
            {
                let r = self.qname().expect("at name");
                let end = self.peek().map_or(self.src_end(), |t| t.a);
                self.p += 1;
                let mut d = Decl {
                    kind: "succession".into(),
                    header_end: end,
                    ..Default::default()
                };
                d.refs
                    .push(("source".into(), prev.clone().unwrap_or(RefT::Owner)));
                d.refs.push(("target".into(), r.clone()));
                out.push(d);
                *prev = Some(r);
                return Member::Done;
            }
        }
        // Prefix metadata (#Name) and modifiers.
        let mut mods: Vec<String> = Vec::new();
        loop {
            if self.is_sym("#") {
                self.p += 1;
                let _ = self.qname();
                continue;
            }
            match self.peek() {
                Some(t) if t.k == TK::Ident && MODIFIERS.contains(&t.s.as_str()) => {
                    // `end` and `in` are also used as names-less statements; a following `;` makes `end` the kind.
                    mods.push(t.s.clone());
                    self.p += 1;
                }
                _ => break,
            }
        }
        // Kind keywords.
        let kind = self.kind_words(owner_kind, &mods);
        let kind = match kind {
            Some(k) => k,
            None => {
                let starts_feature = self.is_sym(":>>")
                    || self.is_sym(":>")
                    || self.is_kw("redefines")
                    || self.is_kw("subsets");
                let named = self.at_name()
                    && self.peek_at(1).is_some_and(|t| {
                        t.k == TK::Sym
                            && [":", ":>", ":>>", "::>", "[", "=", ":=", ";", "{", "~"]
                                .contains(&t.s.as_str())
                            || t.k == TK::Ident
                                && [
                                    "default",
                                    "redefines",
                                    "subsets",
                                    "references",
                                    "defined",
                                    "typed",
                                ]
                                .contains(&t.s.as_str())
                    });
                if starts_feature
                    || named
                    || (!mods.is_empty()
                        && (self.at_name() || self.is_sym("[") || self.is_sym(":")))
                {
                    if mods.iter().any(|m| m == "in" || m == "out" || m == "inout") {
                        "parameter".to_string()
                    } else if mods.iter().any(|m| m == "end") {
                        "end".to_string()
                    } else if mods.iter().any(|m| m == "ref") {
                        "ref".to_string()
                    } else if owner_kind == "enum def" {
                        "enum".to_string()
                    } else {
                        "feature".to_string()
                    }
                } else if mods.iter().any(|m| m == "end") && self.is_sym(";") {
                    "end".to_string()
                } else {
                    // An expression statement (constraint bodies, calc results, assignments).
                    let from = self.p;
                    self.skip_expr(&[], false);
                    let (text, _) = self.text_since(from);
                    if self.is_sym(";") {
                        self.p += 1;
                    }
                    return if text.is_empty() {
                        Member::Done
                    } else {
                        Member::Expr(text)
                    };
                }
            }
        };
        let mut d = Decl {
            kind: kind.clone(),
            ..Default::default()
        };
        if !mods.is_empty() {
            d.attrs.insert("modifiers".into(), mods.join(" "));
        }
        self.header(&mut d);
        // The payload type of `accept x : T` / `of x : T` types the payload parameter, not the element.
        let payload_types: Vec<RefT> = d
            .refs
            .iter()
            .filter(|r| r.0 == "payload_type")
            .map(|r| r.1.clone())
            .collect();
        if !payload_types.is_empty() {
            d.refs.retain(|r| r.0 != "payload_type");
            if let Some(c) = d
                .children
                .iter_mut()
                .rev()
                .find(|c| c.attrs.contains_key("payload"))
            {
                c.refs.extend(
                    payload_types
                        .into_iter()
                        .map(|r| ("typed_by".to_string(), r)),
                );
            }
        }
        if d.name.is_none() {
            if let Some((_, RefT::Path { segs, .. })) =
                d.refs.iter().find(|(r, _)| r == "redefines")
            {
                d.name = segs.last().map(|s| s.name.clone());
                d.implicit_name = true;
            }
        }
        // `perform a.b;` is named after the performed feature (its effective name).
        if d.name.is_none() && matches!(d.kind.as_str(), "perform" | "exhibit" | "include") {
            if let Some((_, RefT::Path { segs, .. })) = d.refs.iter().find(|(r, _)| r == "ref") {
                d.name = segs.last().map(|s| s.name.clone());
                d.implicit_name = true;
            }
        }
        if self.is_sym("{") {
            let open = self.t[self.p].a;
            self.p += 1;
            let (children, doc, exprs) = self.body(&d.kind.clone());
            // Header-declared members (payload parameters, named connection ends) come first.
            d.children.extend(children);
            if let Some(doc) = doc {
                d.doc = Some(doc);
            }
            if !exprs.is_empty() {
                d.attrs.insert("expression".into(), exprs.join("; "));
            }
            let close = self.peek().map_or(self.src_end(), |t| t.a);
            if self.is_sym("}") {
                self.p += 1;
            } else {
                self.diags
                    .push(format!("unclosed body of {} {:?}", d.kind, d.name));
            }
            d.body = Some((open, close));
        } else if self.is_sym(";") {
            self.p += 1;
        }
        // Successions implied by position.
        let is_step = matches!(
            d.kind.as_str(),
            "action"
                | "state"
                | "entry"
                | "entry action"
                | "exit"
                | "merge"
                | "decide"
                | "join"
                | "fork"
                | "accept"
                | "send"
                | "if"
                | "assign"
                | "perform action"
                | "exhibit state"
                | "then"
                | "terminate"
                | "do"
        );
        let idx = out.len();
        if d.kind == "first" {
            // `first x;` sets the start of the next succession; `first a then b;` is a succession.
            let src = d.refs.iter().find(|r| r.0 == "source").map(|r| r.1.clone());
            if d.refs.iter().any(|r| r.0 == "target") {
                d.kind = "succession".into();
                if let Some(t) = d.refs.iter().rev().find(|r| r.0 == "target") {
                    *prev = Some(t.1.clone());
                }
                out.push(d);
            } else {
                *prev = src;
            }
            return Member::Done;
        }
        if matches!(d.kind.as_str(), "accept" | "if") && !d.refs.iter().any(|r| r.0 == "source") {
            d.refs
                .insert(0, ("source".into(), prev.clone().unwrap_or(RefT::Owner)));
        }
        out.push(d);
        if then_prefix {
            let mut s = Decl {
                kind: "succession".into(),
                header_end: out[idx].header_end,
                ..Default::default()
            };
            s.refs
                .push(("source".into(), prev.clone().unwrap_or(RefT::Owner)));
            s.refs.push(("target".into(), RefT::Local(idx)));
            out.push(s);
        }
        if is_step {
            let k = out[idx].kind.clone();
            // An accept/if statement continues from its target.
            *prev = match (
                k.as_str(),
                out[idx].refs.iter().rev().find(|r| r.0 == "target"),
            ) {
                ("accept" | "if", Some(t)) => Some(t.1.clone()),
                _ => Some(RefT::Local(idx)),
            };
        }
        Member::Done
    }

    /// Consume kind keywords; None when the member has no kind keyword.
    fn kind_words(&mut self, _owner_kind: &str, mods: &[String]) -> Option<String> {
        let t = self.peek()?;
        if t.k == TK::Sym && t.s == "@" {
            self.p += 1;
            return Some("metadata usage".into());
        }
        if t.k != TK::Ident {
            return None;
        }
        let w = t.s.clone();
        let next = self
            .peek_at(1)
            .filter(|t| t.k == TK::Ident)
            .map(|t| t.s.clone())
            .unwrap_or_default();
        let two = |s: &mut Self, k: &str| {
            s.p += 2;
            Some(k.to_string())
        };
        let one = |s: &mut Self, k: &str| {
            s.p += 1;
            Some(k.to_string())
        };
        let mut k = match (w.as_str(), next.as_str()) {
            ("standard", "library") => {
                self.p += 2;
                if self.is_kw("package") {
                    self.p += 1;
                }
                Some("library package".into())
            }
            ("library", "package") => two(self, "library package"),
            ("package", _) => one(self, "package"),
            ("use", "case") => two(self, "use case"),
            ("analysis", "case") => two(self, "analysis"),
            ("verification", "case") => two(self, "verification"),
            ("succession", "flow") => two(self, "succession flow"),
            ("event", "occurrence") => two(self, "event occurrence"),
            ("assert", "constraint") => two(self, "assert constraint"),
            ("assert", "satisfy") => two(self, "satisfy"),
            ("assert", "not") => {
                self.p += 2;
                if self.is_kw("satisfy") {
                    self.p += 1;
                }
                Some("not satisfy".into())
            }
            ("require", "constraint") => two(self, "require constraint"),
            ("assume", "constraint") => two(self, "assume constraint"),
            ("perform", "action") => two(self, "perform action"),
            ("exhibit", "state") => two(self, "exhibit state"),
            ("include", "use") => {
                self.p += 2;
                if self.is_kw("case") {
                    self.p += 1;
                }
                Some("include use case".into())
            }
            ("satisfy", "requirement") => two(self, "satisfy requirement"),
            ("verify", "requirement") => two(self, "verify requirement"),
            ("entry", "action") | ("entry", "state") => two(self, "entry action"),
            ("exit", "action") => two(self, "exit action"),
            ("do", "action") => two(self, "do action"),
            ("then", _) => one(self, "then"),
            (
                "part" | "attribute" | "port" | "item" | "action" | "state" | "requirement"
                | "constraint" | "connection" | "interface" | "allocation" | "flow" | "message"
                | "occurrence" | "calc" | "case" | "analysis" | "verification" | "view"
                | "viewpoint" | "rendering" | "metadata" | "enum" | "concern" | "dependency"
                | "subject" | "actor" | "stakeholder" | "objective" | "return" | "require"
                | "assume" | "satisfy" | "verify" | "perform" | "exhibit" | "include" | "allocate"
                | "connect" | "bind" | "binding" | "first" | "succession" | "transition" | "accept"
                | "send" | "if" | "while" | "loop" | "for" | "merge" | "decide" | "join" | "fork"
                | "expose" | "filter" | "terminate" | "assign" | "entry" | "exit" | "do" | "alias"
                | "comment" | "frame" | "render" | "event" | "snapshot",
                _,
            ) => one(self, &w),
            _ => None,
        }?;
        if self.is_kw("def") {
            self.p += 1;
            k.push_str(" def");
        }
        let _ = mods;
        Some(k)
    }

    fn header(&mut self, d: &mut Decl) {
        let mut role: String = initial_role(&d.kind).into();
        if d.kind.ends_with(" def") || d.kind == "alias" {
            role = "name".into();
        }
        let mut guard_from: Option<usize> = None;
        loop {
            let Some(t) = self.peek().cloned() else {
                d.header_end = self.src_end();
                return;
            };
            if guard_from.is_some()
                && !(t.k == TK::Ident && ["then", "do", "else"].contains(&t.s.as_str()))
                && !(t.k == TK::Sym && (t.s == ";" || t.s == "{"))
            {
                self.skip_expr(&["then", "do", "else"], true);
                continue;
            }
            if let Some(g) = guard_from.take() {
                let (text, _) = self.text_since(g);
                d.attrs.insert("guard".into(), text);
            }
            match (t.k, t.s.as_str()) {
                (TK::Sym, ";") | (TK::Sym, "{") => {
                    d.header_end = t.a;
                    return;
                }
                (TK::Sym, "}") => {
                    d.header_end = t.a;
                    return;
                }
                (TK::Sym, "<") if d.name.is_none() && d.short_name.is_none() && role == "name" => {
                    self.p += 1;
                    if let Some(n) = self.peek().filter(|n| n.k == TK::Ident || n.k == TK::Name) {
                        d.short_name = Some(n.s.clone());
                        self.p += 1;
                    }
                    if self.is_sym(">") {
                        self.p += 1;
                    }
                }
                (TK::Sym, ":") => {
                    // `accept sig : Sig`, `of payload : T`, `send x : T`: the bare name was the payload parameter.
                    let mut payload = false;
                    if matches!(role.as_str(), "trigger" | "of" | "payload") {
                        if let Some(pos) = d.refs.iter().rposition(|r| r.0 == role) {
                            if let (_, RefT::Path { segs, .. }) = &d.refs[pos] {
                                if segs.len() == 1 {
                                    let mut c = Decl {
                                        kind: "parameter".into(),
                                        name: Some(segs[0].name.clone()),
                                        name_span: Some(segs[0].span),
                                        header_end: t.a,
                                        ..Default::default()
                                    };
                                    c.attrs.insert("payload".into(), "true".into());
                                    d.children.push(c);
                                    d.refs.remove(pos);
                                    payload = true;
                                }
                            }
                        }
                    }
                    role = if payload {
                        "payload_type".into()
                    } else {
                        "typed_by".into()
                    };
                    self.p += 1;
                }
                (TK::Sym, ":>") => {
                    role = "specializes".into();
                    self.p += 1;
                }
                (TK::Sym, ":>>") => {
                    role = "redefines".into();
                    self.p += 1;
                }
                (TK::Sym, "::>") | (TK::Sym, "=>") => {
                    // `connect lug ::> wheel.lug to …`: `lug` is an end feature referencing `wheel.lug`.
                    let named_end = role == "end"
                        && matches!(d.refs.last(), Some((r, RefT::Path { segs, .. })) if r == "end" && segs.len() == 1);
                    if named_end {
                        if let Some((_, RefT::Path { segs, .. })) = d.refs.pop() {
                            d.children.push(Decl {
                                kind: "end".into(),
                                name: Some(segs[0].name.clone()),
                                name_span: Some(segs[0].span),
                                header_end: t.a,
                                ..Default::default()
                            });
                        }
                        role = "end_ref".into();
                    } else {
                        role = "references".into();
                    }
                    self.p += 1;
                }
                (TK::Sym, "~") => {
                    d.attrs.insert("conjugated".into(), "true".into());
                    self.p += 1;
                }
                (TK::Sym, "[") => {
                    let from = self.p;
                    let mut depth = 0;
                    while let Some(x) = self.peek() {
                        if x.k == TK::Sym && x.s == "[" {
                            depth += 1;
                        } else if x.k == TK::Sym && x.s == "]" {
                            depth -= 1;
                            if depth == 0 {
                                self.p += 1;
                                break;
                            }
                        } else if x.k == TK::Sym && (x.s == ";" || x.s == "{") {
                            break;
                        }
                        self.p += 1;
                    }
                    let (text, _) = self.text_since(from);
                    d.attrs.insert("multiplicity".into(), text);
                }
                (TK::Sym, "=") | (TK::Sym, ":=")
                    if d.kind == "bind" || d.kind == "binding" || role == "end" =>
                {
                    role = "end".into();
                    self.p += 1;
                }
                (TK::Sym, "=") | (TK::Sym, ":=") => {
                    self.p += 1;
                    let from = self.p;
                    self.skip_expr(&[], true);
                    let (text, span) = self.text_since(from);
                    d.attrs.insert("value".into(), text.clone());
                    d.value = Some((text, span));
                }
                (TK::Sym, ",") | (TK::Sym, "(") | (TK::Sym, ")") if role == "end" => {
                    self.p += 1;
                }
                (TK::Sym, "(") => {
                    let from = self.p;
                    self.p += 1;
                    let mut depth = 1;
                    while let Some(x) = self.peek() {
                        if x.k == TK::Sym && x.s == "(" {
                            depth += 1;
                        } else if x.k == TK::Sym && x.s == ")" {
                            depth -= 1;
                            if depth == 0 {
                                self.p += 1;
                                break;
                            }
                        } else if x.k == TK::Sym && x.s == ";" {
                            break;
                        }
                        self.p += 1;
                    }
                    let (text, _) = self.text_since(from);
                    d.attrs.insert("arguments".into(), text);
                }
                (TK::Sym, "#") => {
                    self.p += 1;
                    let _ = self.qname();
                }
                (TK::Sym, _) => {
                    self.p += 1;
                }
                (TK::Comment, _) => {
                    d.doc = Some(t.s.clone());
                    self.p += 1;
                }
                (TK::Ident, w) if is_kw(w) => {
                    self.p += 1;
                    // `transition s1 then s2` (no `first`): the leading name is the source, not a name.
                    if d.kind == "transition"
                        && matches!(w, "then" | "accept" | "if" | "do" | "via")
                        && !d.refs.iter().any(|r| r.0 == "source")
                    {
                        if let (Some(n), Some(sp)) = (d.name.take(), d.name_span.take()) {
                            d.refs.push((
                                "source".into(),
                                RefT::Path {
                                    segs: vec![Seg { name: n, span: sp }],
                                    wildcard: None,
                                },
                            ));
                        } else if let Some(pos) = d.refs.iter().position(|r| r.0 == "ref") {
                            d.refs[pos].0 = "source".into();
                        }
                    }
                    match w {
                        "def" => {
                            if !d.kind.ends_with(" def") {
                                d.kind.push_str(" def");
                            }
                        }
                        "defined" | "typed" => {
                            if self.is_kw("by") {
                                self.p += 1;
                            }
                            role = "typed_by".into();
                        }
                        "subsets" | "specializes" => role = "specializes".into(),
                        "redefines" => role = "redefines".into(),
                        "references" => role = "references".into(),
                        "connect" | "bind" | "allocate" => role = "end".into(),
                        "to" => {
                            role = match d.kind.as_str() {
                                "flow" | "message" | "succession flow" | "flow def"
                                | "dependency" | "send" => "to".into(),
                                _ => "end".into(),
                            }
                        }
                        "from" => role = "from".into(),
                        "first" => role = "source".into(),
                        "then" | "else" => role = "target".into(),
                        "accept" => role = "trigger".into(),
                        "via" => role = "via".into(),
                        "send" => role = "payload".into(),
                        "if" => guard_from = Some(self.p),
                        "do" => role = "effect".into(),
                        "by" => role = "by".into(),
                        "of" => role = "of".into(),
                        "about" => role = "about".into(),
                        "for" => role = "for".into(),
                        "parallel" => {
                            d.attrs.insert("parallel".into(), "true".into());
                        }
                        "default" => {
                            let from = self.p;
                            self.skip_expr(&[], true);
                            let (text, span) = self.text_since(from);
                            d.attrs.insert("value".into(), text.clone());
                            d.value = Some((text, span));
                        }
                        "at" | "after" | "when" | "until" | "new" => {
                            let from = self.p - 1;
                            self.skip_expr(&["then", "do", "via", "to"], true);
                            let (text, _) = self.text_since(from);
                            d.attrs.insert("trigger_expression".into(), text);
                        }
                        _ => {}
                    }
                }
                (TK::Ident, _) | (TK::Name, _) => {
                    if role == "name" && d.name.is_none() {
                        d.name = Some(t.s.clone());
                        d.name_span = Some((t.a, t.b));
                        self.p += 1;
                        // A qualified "name" is a reference (e.g. `perform a.b`): fold back.
                        if self.is_sym(".") || self.is_sym("::") {
                            self.p -= 1;
                            d.name = None;
                            d.name_span = None;
                            if let Some(r) = self.qname() {
                                d.refs.push(("ref".into(), r));
                            }
                        }
                    } else if let Some(r) = self.qname() {
                        if role == "end_ref" {
                            if let Some(c) = d.children.last_mut() {
                                c.refs.push(("references".into(), r.clone()));
                            }
                            d.refs.push(("end".into(), r));
                            role = "end".into();
                            continue;
                        }
                        let rl = if role == "name" {
                            "ref".to_string()
                        } else if role == "typed_by"
                            && (d.kind.contains("satisfy") || d.kind.starts_with("verify"))
                        {
                            "req".to_string()
                        } else {
                            role.clone()
                        };
                        d.refs.push((rl, r));
                    } else {
                        self.p += 1;
                    }
                }
                (TK::Num, _) | (TK::Str, _) => {
                    self.p += 1;
                }
            }
        }
    }
}

enum Member {
    Doc(String),
    Expr(String),
    Done,
}

// ------------------------------------------------------------------------------------------------ model

/// Source spans of one element for editing.
#[derive(Clone, Debug, Default)]
pub struct Spans {
    name: Option<(usize, usize)>,
    value: Option<(usize, usize)>,
    header_end: usize,
    body: Option<(usize, usize)>,
}

/// (reference segment span, element it resolved to)
type Hits = Vec<((usize, usize), usize)>;

pub struct SysmlDoc {
    pub model: Model,
    pub spans: Vec<Spans>,
    pub hits: Hits,
}

const LIBRARY: &[&str] = &[
    "ISQ",
    "SI",
    "ScalarValues",
    "ISQBase",
    "ISQSpaceTime",
    "ISQMechanics",
    "ISQElectromagnetism",
    "ISQThermodynamics",
    "ISQChemistryMolecular",
    "ISQAtomicNuclear",
    "ISQCharacteristicNumbers",
    "ISQCondensedMatter",
    "ISQInformation",
    "ISQLight",
    "ISQAcoustics",
    "USCustomaryUnits",
    "SIPrefixes",
    "Quantities",
    "MeasurementReferences",
    "MeasurementRefCalculations",
    "UnitsAndScales",
    "Base",
    "Links",
    "Occurrences",
    "Objects",
    "Items",
    "Parts",
    "Ports",
    "Actions",
    "States",
    "Requirements",
    "Constraints",
    "Calculations",
    "Cases",
    "AnalysisCases",
    "VerificationCases",
    "UseCases",
    "Views",
    "Metadata",
    "KerML",
    "SysML",
    "RiskMetadata",
    "ModelingMetadata",
    "ParametersOfInterestMetadata",
    "ImageMetadata",
    "TradeStudies",
    "StateSpaceRepresentation",
    "SampledFunctions",
    "CollectionFunctions",
    "ControlFunctions",
    "BaseFunctions",
    "ScalarFunctions",
    "RealFunctions",
    "NumericalFunctions",
    "TrigFunctions",
    "SequenceFunctions",
    "StringFunctions",
    "VectorFunctions",
    "VectorValues",
    "Collections",
    "Time",
    "Transfers",
    "ShapeItems",
    "SpatialItems",
    "Clocks",
    "Observation",
    "Triggers",
    "CausationConnections",
    "CauseAndEffect",
    "Allocations",
    "Interfaces",
    "Connections",
    "FlowConnections",
    "DerivationConnections",
    "RequirementDerivation",
    "Performances",
    "Objects",
    "Quantities",
    "TensorValues",
    "QuantityCalculations",
    "ComplexFunctions",
    "IntegerFunctions",
    "NaturalFunctions",
    "RationalFunctions",
    "BooleanFunctions",
    "DataFunctions",
    "OccurrenceFunctions",
    "Real",
    "Integer",
    "Natural",
    "Positive",
    "Rational",
    "Number",
    "Complex",
    "String",
    "Boolean",
    "ScalarValue",
    "NumericalValue",
    "Anything",
    "DataValue",
    "Occurrence",
    "Object",
    "Item",
    "Part",
    "Port",
    "Action",
    "State",
    "Performance",
];

/// Features every occurrence, action or message inherits from the standard library (Occurrences, Actions, Transfers).
const LIB_FEATURES: &[&str] = &[
    "sourceEvent",
    "targetEvent",
    "start",
    "done",
    "startShot",
    "endShot",
    "self",
    "that",
    "this",
    "snapshots",
    "timeSlices",
    "portionOfLife",
    "incomingTransfers",
    "outgoingTransfers",
    "subactions",
    "subparts",
    "entry",
    "exit",
    "payload",
];

fn block_kind(k: &str) -> bool {
    matches!(
        k,
        "part"
            | "item"
            | "occurrence"
            | "individual"
            | "snapshot"
            | "actor"
            | "stakeholder"
            | "event occurrence"
    )
}

fn requirement_kind(k: &str) -> bool {
    matches!(
        k,
        "requirement" | "requirement def" | "concern" | "concern def" | "satisfy" | "objective"
    ) && k != "satisfy"
}

fn trace_kind(k: &str) -> bool {
    matches!(
        k,
        "satisfies"
            | "verifies"
            | "allocates"
            | "depends_on"
            | "requires"
            | "derives"
            | "refines"
            | "frames"
    )
}

struct Pending {
    owner: usize,
    role: String,
    r: RefT,
    /// Body-local declarations of the owner (for RefT::Local).
    locals: usize,
}

/// Parse SysML v2 text into the model.
pub fn parse(src: &str) -> Result<SysmlDoc, FmtError> {
    let toks = lex(src)?;
    let mut p = Parser {
        src,
        t: toks,
        p: 0,
        diags: Vec::new(),
    };
    let mut top = Vec::new();
    loop {
        let (mut ds, _, exprs) = p.body("");
        top.append(&mut ds);
        if !exprs.is_empty() {
            p.diags
                .push(format!("{} top-level expression(s) ignored", exprs.len()));
        }
        if p.p >= p.t.len() {
            break;
        }
        // Stray `}` at top level.
        p.diags
            .push(format!("unbalanced '}}' at byte {}", p.t[p.p].a));
        p.p += 1;
    }
    let mut m = Model::new("::");
    let mut spans: Vec<Spans> = Vec::new();
    let mut pending: Vec<Pending> = Vec::new();
    let mut local_tables: Vec<Vec<usize>> = Vec::new();
    build(
        &mut m,
        &mut spans,
        &mut pending,
        &mut local_tables,
        &top,
        None,
    );
    m.diagnostics = p.diags;
    let mut doc = SysmlDoc {
        model: m,
        spans,
        hits: Vec::new(),
    };
    resolve(&mut doc, &pending, &local_tables);
    Ok(doc)
}

fn anon_label(d: &Decl, siblings: &[Decl]) -> String {
    let parts: Vec<String> = d
        .refs
        .iter()
        .filter(|(r, _)| !matches!(r.as_str(), "typed_by" | "specializes" | "imports"))
        .map(|(_, r)| match r {
            RefT::Local(n) => siblings
                .get(*n)
                .and_then(|s| s.name.clone())
                .unwrap_or_else(|| format!("#{n}")),
            other => other.text(),
        })
        .collect();
    if parts.is_empty() {
        match d.refs.iter().find(|r| r.0 == "typed_by") {
            Some((_, r)) => format!("{}: {}", d.kind, r.text()),
            None => d.kind.clone(),
        }
    } else {
        format!("{}({})", d.kind, parts.join("→"))
    }
}

fn build(
    m: &mut Model,
    spans: &mut Vec<Spans>,
    pending: &mut Vec<Pending>,
    locals: &mut Vec<Vec<usize>>,
    ds: &[Decl],
    parent: Option<usize>,
) {
    let table_idx = locals.len();
    locals.push(Vec::new());
    for d in ds {
        let (name, display) = match &d.name {
            Some(n) => (n.clone(), n.clone()),
            None => {
                let l = anon_label(d, ds);
                (format!("<{l}>"), l)
            }
        };
        if d.kind == "import" {
            // Imports are relations of the parent namespace, not elements.
            if let Some(p) = parent {
                for (role, r) in &d.refs {
                    pending.push(Pending {
                        owner: p,
                        role: role.clone(),
                        r: r.clone(),
                        locals: table_idx,
                    });
                }
                let e = &mut m.elements[p];
                let imp = d.attrs.get("import").cloned().unwrap_or_default();
                let cur = e.attrs.entry("imports".into()).or_default();
                if !cur.is_empty() {
                    cur.push_str(", ");
                }
                cur.push_str(&imp);
            } else {
                // Root-level import: attach to a synthetic root list.
                for (role, r) in &d.refs {
                    pending.push(Pending {
                        owner: usize::MAX,
                        role: role.clone(),
                        r: r.clone(),
                        locals: table_idx,
                    });
                }
            }
            locals[table_idx].push(usize::MAX);
            continue;
        }
        // Canonical qualified names: non-identifier names are quoted ('Flashlight Example'::context).
        let seg = if d.name.is_some() {
            quote_name(&name)
        } else {
            name.clone()
        };
        let id = match parent {
            Some(p) => format!("{}::{}", m.elements[p].id, seg),
            None => seg,
        };
        let mut attrs = d.attrs.clone();
        if let Some(s) = &d.short_name {
            attrs.insert("short_name".into(), s.clone());
        }
        let i = m.add(Element {
            id,
            kind: d.kind.clone(),
            name: display,
            parent,
            attrs,
            doc: d.doc.clone(),
            requirement: requirement_kind(&d.kind),
            block: block_kind(&d.kind),
            ..Default::default()
        });
        spans.push(Spans {
            name: if d.implicit_name { None } else { d.name_span },
            value: d.value.as_ref().map(|v| v.1),
            header_end: d.header_end,
            body: d.body,
        });
        locals[table_idx].push(i);
        for (role, r) in &d.refs {
            pending.push(Pending {
                owner: i,
                role: role.clone(),
                r: r.clone(),
                locals: table_idx,
            });
        }
        build(m, spans, pending, locals, &d.children, Some(i));
    }
}

struct Resolver<'a> {
    m: &'a Model,
    /// element → resolved types (typed_by/specializes/redefines targets)
    types: HashMap<usize, Vec<usize>>,
    /// namespace → (import target, wildcard kind)
    imports: HashMap<usize, Vec<(usize, String)>>,
    /// namespaces with an import of something not in this file
    lib_import: HashSet<usize>,
    /// The element whose reference is being resolved: never its own target (`perform x;`, `attribute :>> m`).
    exclude: std::cell::Cell<Option<usize>>,
    root_imports: Vec<(usize, String)>,
    root_lib_import: bool,
    by_name: HashMap<usize, HashMap<&'a str, Vec<usize>>>,
    roots: HashMap<&'a str, usize>,
}

impl<'a> Resolver<'a> {
    fn new(m: &'a Model) -> Self {
        let mut by_name: HashMap<usize, HashMap<&str, Vec<usize>>> = HashMap::new();
        let mut roots = HashMap::new();
        for (i, e) in m.elements.iter().enumerate() {
            let mut names = vec![e.name.as_str()];
            if let Some(s) = e.attrs.get("short_name") {
                names.push(s.as_str());
            }
            for n in names {
                match e.parent {
                    Some(p) => by_name.entry(p).or_default().entry(n).or_default().push(i),
                    None => {
                        roots.entry(n).or_insert(i);
                    }
                }
            }
        }
        Resolver {
            m,
            types: HashMap::new(),
            imports: HashMap::new(),
            lib_import: HashSet::new(),
            exclude: std::cell::Cell::new(None),
            root_imports: vec![],
            root_lib_import: false,
            by_name,
            roots,
        }
    }

    /// Member `name` of `ns`: owned, imported into it, or inherited through its types.
    fn member(
        &self,
        ns: usize,
        name: &str,
        depth: usize,
        seen: &mut HashSet<usize>,
    ) -> Option<usize> {
        if depth > 12 || !seen.insert(ns) {
            return None;
        }
        if let Some(v) = self.by_name.get(&ns).and_then(|m| m.get(name)) {
            if let Some(&x) = v.iter().find(|&&x| Some(x) != self.exclude.get()) {
                return Some(x);
            }
        }
        // Alias members point at their target.
        for t in self.types.get(&ns).into_iter().flatten() {
            if let Some(x) = self.member(*t, name, depth + 1, seen) {
                return Some(x);
            }
        }
        for (imp, w) in self.imports.get(&ns).into_iter().flatten() {
            match w.as_str() {
                "" => {
                    if self.m.elements[*imp].name == name {
                        return Some(*imp);
                    }
                }
                "::**" => {
                    if let Some(x) = self.deep_member(*imp, name) {
                        return Some(x);
                    }
                }
                _ => {
                    if let Some(x) = self.member(*imp, name, depth + 1, seen) {
                        return Some(x);
                    }
                }
            }
        }
        None
    }

    /// `import P::**`: the nearest descendant of `ns` named `name` (breadth-first).
    fn deep_member(&self, ns: usize, name: &str) -> Option<usize> {
        let mut q = std::collections::VecDeque::from([ns]);
        while let Some(n) = q.pop_front() {
            for &c in &self.m.elements[n].children {
                if self.m.elements[c].name == name {
                    return Some(c);
                }
                q.push_back(c);
            }
        }
        None
    }

    fn lookup_first(&self, scope: Option<usize>, name: &str) -> Option<usize> {
        let mut cur = scope;
        while let Some(s) = cur {
            if self.m.elements[s].name == name && self.m.elements[s].parent.is_none() {
                return Some(s);
            }
            if let Some(x) = self.member(s, name, 0, &mut HashSet::new()) {
                return Some(x);
            }
            cur = self.m.elements[s].parent;
        }
        if let Some(&r) = self.roots.get(name) {
            return Some(r);
        }
        for (imp, w) in &self.root_imports {
            if w.is_empty() {
                if self.m.elements[*imp].name == name {
                    return Some(*imp);
                }
            } else if let Some(x) = self.member(*imp, name, 0, &mut HashSet::new()) {
                return Some(x);
            }
        }
        None
    }

    /// Resolve a path; returns per-segment hits (span, element) and the final element.
    fn resolve(&self, scope: Option<usize>, segs: &[Seg]) -> (Hits, Option<usize>) {
        let mut hits = Vec::new();
        let Some(first) = segs.first() else {
            return (hits, None);
        };
        let Some(mut cur) = self.lookup_first(scope, &first.name) else {
            return (hits, None);
        };
        hits.push((first.span, cur));
        for s in &segs[1..] {
            match self.member(cur, &s.name, 0, &mut HashSet::new()) {
                Some(x) => {
                    hits.push((s.span, x));
                    cur = x;
                }
                None => return (hits, None),
            }
        }
        (hits, Some(cur))
    }

    fn is_external(&self, scope: Option<usize>, first: &str) -> bool {
        // A name declared somewhere in this file is a resolution miss, not a library reference.
        if self.m.elements.iter().any(|e| e.name == first) {
            return false;
        }
        if LIBRARY.contains(&first) || self.root_lib_import {
            return true;
        }
        let mut cur = scope;
        while let Some(s) = cur {
            if self.lib_import.contains(&s) {
                return true;
            }
            cur = self.m.elements[s].parent;
        }
        false
    }
}

fn resolve(doc: &mut SysmlDoc, pending: &[Pending], locals: &[Vec<usize>]) {
    let m = &doc.model;
    let mut rz = Resolver::new(m);
    let mut hits: Hits = Vec::new();
    let mut rels: Vec<(String, usize, usize)> = Vec::new();
    let mut unresolved: Vec<Unresolved> = Vec::new();
    let mut external: BTreeMap<String, usize> = BTreeMap::new();
    let scope_of = |p: &Pending, role: &str| -> Option<usize> {
        if p.owner == usize::MAX {
            return None;
        }
        // Typing resolves from the enclosing namespace; every other reference also sees the element's own members.
        match role {
            "typed_by" | "specializes" | "redefines" | "references" => {
                m.elements[p.owner].parent.or(Some(p.owner))
            }
            _ => Some(p.owner),
        }
    };
    // Pass 1: imports (twice, so imports of imported packages settle).
    for _ in 0..2 {
        for p in pending.iter().filter(|p| p.role == "imports") {
            if let RefT::Path { segs, wildcard } = &p.r {
                let (_, t) = rz.resolve(None, segs);
                let t = t.or_else(|| rz.resolve(scope_of(p, "imports"), segs).1);
                match t {
                    Some(t) => {
                        let w = wildcard.clone().unwrap_or_default();
                        let list = if p.owner == usize::MAX {
                            &mut rz.root_imports
                        } else {
                            rz.imports.entry(p.owner).or_default()
                        };
                        if !list.contains(&(t, w.clone())) {
                            list.push((t, w));
                        }
                    }
                    None => {
                        if p.owner == usize::MAX {
                            rz.root_lib_import = true;
                        } else {
                            rz.lib_import.insert(p.owner);
                        }
                    }
                }
            }
        }
    }
    // Pass 2: typing, specialization, redefinition (document order, twice).
    let typing = |p: &Pending| {
        matches!(
            p.role.as_str(),
            "typed_by" | "specializes" | "redefines" | "references"
        ) || (p.role == "ref"
            && p.owner != usize::MAX
            && matches!(
                m.elements[p.owner].kind.as_str(),
                "perform" | "exhibit" | "include"
            ))
    };
    for _ in 0..2 {
        for p in pending.iter().filter(|p| typing(p)) {
            if let RefT::Path { segs, .. } = &p.r {
                rz.exclude.set(Some(p.owner));
                // Redefinitions name a feature of the owner's own types: search there first.
                let mut t = None;
                if p.role == "redefines" || p.role == "specializes" {
                    if let Some(parent) = m.elements[p.owner].parent {
                        if segs.len() == 1 {
                            t = rz.types.get(&parent).into_iter().flatten().find_map(|ty| {
                                rz.member(*ty, &segs[0].name, 0, &mut HashSet::new())
                            });
                        }
                    }
                }
                let t = t.or_else(|| rz.resolve(scope_of(p, &p.role), segs).1);
                if let Some(t) = t.filter(|&t| t != p.owner) {
                    let v = rz.types.entry(p.owner).or_default();
                    if !v.contains(&t) {
                        v.push(t);
                    }
                }
            }
        }
    }
    // Pass 3: everything, recording hits and relations.
    for p in pending {
        let (target, h): (Option<usize>, Hits) = match &p.r {
            RefT::Owner => (
                if p.owner == usize::MAX {
                    None
                } else {
                    m.elements[p.owner].parent
                },
                vec![],
            ),
            RefT::Local(n) => (
                locals
                    .get(p.locals)
                    .and_then(|t| t.get(*n))
                    .copied()
                    .filter(|&x| x != usize::MAX),
                vec![],
            ),
            RefT::Path { segs, .. } => {
                rz.exclude.set(Some(p.owner));
                // A single-name redefinition/subsetting names a feature of the owner's container types first.
                let mut res = (Vec::new(), None);
                if (p.role == "redefines" || p.role == "specializes") && segs.len() == 1 {
                    if let Some(parent) = m.elements.get(p.owner).and_then(|e| e.parent) {
                        if let Some(x) =
                            rz.types.get(&parent).into_iter().flatten().find_map(|ty| {
                                rz.member(*ty, &segs[0].name, 0, &mut HashSet::new())
                            })
                        {
                            res = (vec![(segs[0].span, x)], Some(x));
                        }
                    }
                }
                if res.1.is_none() {
                    res = rz.resolve(scope_of(p, &p.role), segs);
                }
                (res.1, res.0)
            }
        };
        // A path whose head resolved but whose tail did not is a real miss, never a library reference, unless the
        // missing member is a standard-library feature every occurrence/message inherits.
        let resolved_segs = h.len();
        let partial = resolved_segs > 0;
        hits.extend(h);
        // Local/Owner refs are body-relative: their "owner" is the enclosing element of the declaration.
        let owner = p.owner;
        match target {
            Some(t) if owner != usize::MAX => rels.push((p.role.clone(), owner, t)),
            Some(_) => {}
            None => {
                if let RefT::Path { segs, .. } = &p.r {
                    let first = segs.first().map(|s| s.name.as_str()).unwrap_or("");
                    let scope = scope_of(p, &p.role);
                    let lib_tail = partial
                        && segs
                            .get(resolved_segs)
                            .is_some_and(|s| LIB_FEATURES.contains(&s.name.as_str()));
                    if lib_tail
                        || (!partial
                            && (rz.is_external(scope, first)
                                || (p.role == "redefines" && segs.len() == 1)
                                || p.role == "imports"))
                    {
                        *external
                            .entry(segs.first().map(|s| s.name.clone()).unwrap_or_default())
                            .or_default() += 1;
                    } else {
                        unresolved.push(Unresolved {
                            from: if owner == usize::MAX {
                                "(root)".into()
                            } else {
                                m.elements[owner].id.clone()
                            },
                            role: p.role.clone(),
                            reference: p.r.text(),
                        });
                    }
                }
            }
        }
    }
    drop(rz);
    let m = &mut doc.model;
    m.unresolved = unresolved;
    m.external = external;
    // Turn raw roles into model relations, links and trace.
    let mut ends: HashMap<usize, Vec<(String, usize)>> = HashMap::new();
    for (role, owner, target) in rels {
        let kind = m.elements[owner].kind.clone();
        match role.as_str() {
            "typed_by" | "specializes" | "redefines" | "references" | "imports" => {
                let k = if role == "specializes" && !kind.ends_with(" def") {
                    "subsets"
                } else {
                    role.as_str()
                };
                m.relate(k, owner, target, false);
            }
            "end" | "from" | "to" => ends.entry(owner).or_default().push((role, target)),
            "req" => {
                // satisfy R [by X] / verify R
                if kind.contains("satisfy") {
                    ends.entry(owner).or_default().push(("req".into(), target));
                } else {
                    let src = verifier(m, owner);
                    m.relate("verifies", src, target, true);
                }
            }
            "by" => ends.entry(owner).or_default().push(("by".into(), target)),
            "ref" => {
                let rk = match kind.as_str() {
                    "perform" | "perform action" => "performs",
                    "exhibit" | "exhibit state" => "exhibits",
                    "include" | "include use case" => "includes",
                    "require" | "assume" => "requires",
                    "expose" => "exposes",
                    "frame" => "frames",
                    _ => "references",
                };
                let src = if matches!(
                    rk,
                    "performs" | "exhibits" | "includes" | "requires" | "exposes" | "frames"
                ) {
                    m.elements[owner].parent.unwrap_or(owner)
                } else {
                    owner
                };
                m.relate(rk, src, target, trace_kind(rk));
            }
            "source" | "target" => ends.entry(owner).or_default().push((role, target)),
            "trigger" => {
                m.relate("triggered_by", owner, target, false);
            }
            "about" => {
                m.relate("about", owner, target, false);
            }
            "via" | "of" | "effect" | "payload" | "for" => {
                m.relate(&role, owner, target, false);
            }
            _ => {
                m.relate(&role, owner, target, false);
            }
        }
    }
    let mut owners: Vec<usize> = ends.keys().copied().collect();
    owners.sort_unstable();
    for owner in owners {
        let es = &ends[&owner];
        let kind = m.elements[owner].kind.clone();
        let get = |r: &str| {
            es.iter()
                .filter(|e| e.0 == r)
                .map(|e| e.1)
                .collect::<Vec<_>>()
        };
        if kind.contains("satisfy") {
            let by = get("by");
            let src = by
                .first()
                .copied()
                .unwrap_or_else(|| m.elements[owner].parent.unwrap_or(owner));
            let rk = if kind.starts_with("not") {
                "not_satisfies"
            } else {
                "satisfies"
            };
            for r in get("req") {
                m.relate(rk, src, r, true);
            }
            continue;
        }
        if kind.contains("allocat") || kind == "allocate" {
            let e = get("end");
            if e.len() >= 2 {
                m.relate("allocates", e[0], e[1], true);
            }
            continue;
        }
        if kind == "dependency" {
            let from = get("from");
            let from = if from.is_empty() { get("ref") } else { from };
            for f in &from {
                for t in get("to") {
                    m.relate("depends_on", *f, t, true);
                }
            }
            continue;
        }
        let src = get("source");
        let tgt = get("target");
        if !src.is_empty() || !tgt.is_empty() {
            let rk = if kind == "transition"
                || kind == "accept"
                || m.elements[owner]
                    .parent
                    .is_some_and(|p| m.elements[p].kind.starts_with("state"))
            {
                "transition"
            } else {
                "succession"
            };
            let s = src.first().copied().or(m.elements[owner].parent);
            if let Some(s) = s {
                let rid = m.elements[owner].id.clone();
                let label = m.elements[owner]
                    .attrs
                    .get("guard")
                    .map(|g| format!("[{g}]"));
                for t in tgt {
                    let r = m.relate(rk, s, t, false);
                    r.id = Some(rid.clone());
                    r.label = label.clone();
                }
            }
            continue;
        }
        let mut e: Vec<usize> = get("end");
        e.extend(get("from"));
        e.extend(get("to"));
        if e.len() >= 2 {
            let rk = if kind.contains("flow") || kind.contains("message") {
                "flows"
            } else if kind.starts_with("bind") {
                "binds"
            } else {
                "connects"
            };
            for w in e.windows(2) {
                m.relate(rk, w[0], w[1], false);
            }
        }
    }
    // Connection links for interconnection diagrams: ends resolved per segment.
    let mut links = Vec::new();
    for (i, e) in m.elements.iter().enumerate() {
        let k = e.kind.as_str();
        let is_conn = matches!(
            k,
            "connection"
                | "interface"
                | "connect"
                | "bind"
                | "binding"
                | "flow"
                | "message"
                | "succession flow"
        );
        if !is_conn {
            continue;
        }
        let end_refs: Vec<&Pending> = pending
            .iter()
            .filter(|p| p.owner == i && matches!(p.role.as_str(), "end" | "from" | "to"))
            .collect();
        if end_refs.len() < 2 {
            continue;
        }
        let mut endpoints: Vec<End> = Vec::new();
        for p in &end_refs {
            if let RefT::Path { segs, .. } = &p.r {
                // The block is the first segment's element; the rest is the port path.
                let first_span = segs[0].span;
                let block = hits.iter().find(|h| h.0 == first_span).map(|h| h.1);
                if let Some(mut b) = block {
                    let mut port: Vec<String> = segs[1..].iter().map(|s| s.name.clone()).collect();
                    if port.is_empty() && m.elements[b].kind.contains("port") {
                        if let Some(par) = m.elements[b].parent {
                            port.push(m.elements[b].name.clone());
                            b = par;
                        }
                    }
                    endpoints.push(End {
                        block: b,
                        port: if port.is_empty() {
                            None
                        } else {
                            Some(port.join("."))
                        },
                    });
                }
            }
        }
        if endpoints.len() >= 2 {
            let label = if e.name.starts_with(k) && e.name.contains('(') {
                String::new()
            } else {
                e.name.clone()
            };
            let kind = match k {
                "connect" => "connection",
                "succession flow" => "flow",
                other => other,
            };
            let a = endpoints[0].clone();
            for b in endpoints.into_iter().skip(1) {
                links.push(Link {
                    kind: kind.to_string(),
                    label: label.clone(),
                    a: a.clone(),
                    b,
                });
            }
        }
    }
    m.links = links;
    // Subject of a requirement: requirement --subject--> subject's type.
    let subjects: Vec<(usize, usize)> = m
        .elements
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == "subject")
        .filter_map(|(i, e)| e.parent.map(|p| (p, i)))
        .collect();
    for (req, subj) in subjects {
        let t = m
            .relations
            .iter()
            .find(|r| r.source == subj && r.kind == "typed_by")
            .map(|r| r.target);
        if let Some(t) = t {
            m.relate("subject", req, t, false);
        }
    }
    // Declared performed actions / exhibited states / included use cases belong to their owner.
    let declared: Vec<(usize, usize, &'static str)> = m
        .elements
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let rk = match e.kind.as_str() {
                "perform action" => "performs",
                "exhibit state" => "exhibits",
                "include use case" => "includes",
                _ => return None,
            };
            e.parent.map(|p| (p, i, rk))
        })
        .collect();
    for (p, i, rk) in declared {
        m.relate(rk, p, i, false);
    }
    doc.hits = hits;
}

/// The verification case that owns a `verify` (through its objective).
fn verifier(m: &Model, owner: usize) -> usize {
    let mut cur = m.elements[owner].parent;
    while let Some(c) = cur {
        if m.elements[c].kind.starts_with("verification") {
            return c;
        }
        cur = m.elements[c].parent;
    }
    m.elements[owner].parent.unwrap_or(owner)
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<SysmlDoc, FmtError> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > 256 << 20 {
        return Err(FmtError::TooLarge(format!(
            "{} bytes of SysML text",
            meta.len()
        )));
    }
    let src = std::fs::read_to_string(path)
        .map_err(|e| FmtError::Parse(format!("not UTF-8 text: {e}")))?;
    ctx.check_deadline()?;
    let mut d = parse(&src)?;
    d.model.meta.insert("bytes".into(), json!(src.len()));
    d.model
        .meta
        .insert("lines".into(), json!(src.lines().count()));
    Ok(d)
}

// ------------------------------------------------------------------------------------------------ edit

fn quote_name(n: &str) -> String {
    let basic = n
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
        && n.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !is_kw(n);
    if basic {
        n.to_string()
    } else {
        format!("'{}'", n.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let src = std::fs::read_to_string(path)?;
    let doc = parse(&src)?;
    let m = &doc.model;
    let action =
        args.get("action")
            .and_then(Value::as_str)
            .unwrap_or(if args.get("new_name").is_some() {
                "rename"
            } else {
                "set_value"
            });
    let el_key = args
        .get("element")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("`element` (qualified name) is required".into()))?;
    let el = m.find(el_key)?;
    let mut edits: Vec<((usize, usize), String)> = Vec::new();
    let mut summary = json!({"action": action, "element": m.elements[el].id});
    let expect_id: String;
    match action {
        "rename" => {
            let new_name = args
                .get("new_name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| FmtError::Args("`new_name` is required".into()))?;
            let sp = doc.spans[el].name.ok_or_else(|| {
                FmtError::Args(format!(
                    "{} has no declared name to rename (anonymous or implicit)",
                    m.elements[el].id
                ))
            })?;
            if let Some(p) = m.elements[el].parent {
                if m.elements[p]
                    .children
                    .iter()
                    .any(|&c| c != el && m.elements[c].name == new_name)
                {
                    return Err(FmtError::Args(format!(
                        "{} already has a member named {new_name:?}",
                        m.elements[p].id
                    )));
                }
            }
            let q = quote_name(new_name);
            let mut seen = HashSet::new();
            seen.insert(sp);
            edits.push((sp, q.clone()));
            let mut nrefs = 0;
            for (span, t) in &doc.hits {
                if *t == el && seen.insert(*span) {
                    edits.push((*span, q.clone()));
                    nrefs += 1;
                }
            }
            summary["old_name"] = json!(m.elements[el].name);
            summary["new_name"] = json!(new_name);
            summary["references_updated"] = json!(nrefs);
            expect_id = match m.elements[el].parent {
                Some(p) => format!("{}::{}", m.elements[p].id, quote_name(new_name)),
                None => quote_name(new_name),
            };
        }
        "set_value" => {
            let value = match args.get("value") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                Some(Value::Bool(b)) => b.to_string(),
                _ => {
                    return Err(FmtError::Args(
                        "`value` (SysML expression text, e.g. \"1500 [kg]\") is required".into(),
                    ))
                }
            };
            if value.contains(';') || value.contains('{') || value.contains('}') {
                return Err(FmtError::Args(
                    "`value` must be a single expression (no ';' or braces)".into(),
                ));
            }
            let (target, created) = match args.get("attribute").and_then(Value::as_str) {
                None => (el, false),
                Some(a) => match m.elements[el]
                    .children
                    .iter()
                    .find(|&&c| m.elements[c].name == a)
                {
                    Some(&c) => (c, false),
                    None => (el, true),
                },
            };
            if created {
                let a = args
                    .get("attribute")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let sp = &doc.spans[el];
                let line_indent = |at: usize| -> String {
                    let ls = src[..at].rfind('\n').map_or(0, |p| p + 1);
                    src[ls..]
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect()
                };
                let ind = line_indent(sp.header_end);
                let decl = format!("attribute {} = {value};", quote_name(a));
                match sp.body {
                    Some((_, close)) => {
                        let at = src[..close].trim_end().len();
                        edits.push(((at, at), format!("\n{ind}    {decl}")));
                    }
                    None => {
                        edits.push((
                            (sp.header_end, sp.header_end + 1),
                            format!(" {{\n{ind}    {decl}\n{ind}}}"),
                        ));
                    }
                }
                expect_id = format!("{}::{}", m.elements[el].id, quote_name(a));
                summary["created"] = json!(true);
            } else {
                let sp = &doc.spans[target];
                summary["before"] = json!(m.elements[target].attrs.get("value"));
                match sp.value {
                    Some(v) => edits.push((v, value.clone())),
                    None => {
                        let at = src[..sp.header_end].trim_end().len();
                        edits.push(((at, at), format!(" = {value}")));
                    }
                }
                expect_id = m.elements[target].id.clone();
            }
            summary["after"] = json!(value);
        }
        other => {
            return Err(FmtError::Args(format!(
                "action must be rename or set_value, got {other:?}"
            )))
        }
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0 .0));
    let mut out = src.clone();
    for ((a, b), s) in &edits {
        out.replace_range(*a..*b, s);
    }
    let check = parse(&out)?;
    let Some(&ni) = check.model.index.get(&expect_id) else {
        return Err(FmtError::Other(format!(
            "edit verification failed: {expect_id} not found after re-parse"
        )));
    };
    if check.model.unresolved.len() > m.unresolved.len() {
        return Err(FmtError::Other(format!(
            "edit would add {} unresolved reference(s); not written",
            check.model.unresolved.len() - m.unresolved.len()
        )));
    }
    let target = formats::edit_target(path, args);
    std::fs::write(&target, &out)?;
    summary["element_after"] = check.model.element_json(ni, ctx.max_text);
    summary["edits"] = json!(edits.len());
    summary["written"] = json!(target);
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(target)],
        truncated: false,
    })
}

// ------------------------------------------------------------------------------------------------ format

pub struct SysmlFormat;

static INFO: FormatInfo = FormatInfo {
    id: "sysml",
    name: "SysML v2 textual notation",
    family: "systems",
    extensions: &["sysml", "kerml"],
    used_for: "MBSE models in SysML v2 text: packages, part/port/attribute definitions and usages, connections, actions, states, requirements with satisfy/verify",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit],
    convert_to: &["json", "csv"],
};

impl Format for SysmlFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        let h = String::from_utf8_lossy(head);
        let looks = [
            "package ",
            "part def ",
            "requirement def ",
            "port def ",
            "action def ",
            "library package",
        ]
        .iter()
        .any(|k| h.contains(k));
        match (ext.as_str(), looks) {
            ("sysml" | "kerml", true) => 95,
            ("sysml" | "kerml", false) => 60,
            (_, true) if h.contains("part def ") || h.contains("requirement def ") => 40,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => ops::inspect_schema(),
            Op::Query => ops::query_schema(),
            Op::Render => ops::render_schema("parts/items inside the element or its definition, connections/interfaces/flows/binds between their ports"),
            Op::Convert => ops::convert_schema("json (elements with qualified names, relations, connections, unresolved refs), csv (elements + relations tables)"),
            Op::Diff => ops::diff_schema(),
            Op::Edit => json!({"type": "object", "required": ["element"], "properties": {
                "action": {"type": "string", "enum": ["rename", "set_value"], "description": "rename: rename the element and every reference that resolves to it; set_value: set the value expression of a feature (`attribute mass = 1500 [kg];`)."},
                "element": {"type": "string", "description": "Qualified name (Pkg::Part::feature) or unique name of the element."},
                "new_name": {"type": "string", "description": "rename: the new name (quoted automatically when not a plain identifier)."},
                "attribute": {"type": "string", "description": "set_value: a feature name inside `element`; created as `attribute <name> = <value>;` when missing."},
                "value": {"type": ["string", "number", "boolean"], "description": "set_value: expression text, e.g. \"1500 [kg]\", 4, true, \"\\\"text\\\"\"."},
                "out": {"type": "string", "description": "Output path. Default: <stem>.edited.sysml next to the input."},
                "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input file."}
            }}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let d = load(path, ctx)?;
        Ok(ops::inspect(ctx, &d.model, args))
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let d = load(path, ctx)?;
        ops::query(ctx, &d.model, args, &ops::stem(path))
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let d = load(path, ctx)?;
        ops::render(ctx, &d.model, args, &ops::stem(path), &ops::stem(path))
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        let d = load(path, ctx)?;
        ops::convert_common(ctx, &d.model, to, &ops::stem(path))
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let da = load(a, ctx)?;
        let db = load(b, ctx)?;
        ops::diff(ctx, &da.model, &db.model, args, &ops::stem(b))
    }

    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(ctx, path, args)
    }
}
