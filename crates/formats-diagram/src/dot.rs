//! Graphviz DOT: a full DOT-language parser (with line numbers, subgraphs, clusters, attribute scoping)
//! for the structural model, and layout-rs for layout and SVG.

use crate::layout::{layout_dot, layout_graph};
use crate::model::{Cluster, Diagnostic, Graph};
use crate::{Backend, Theme};
use formats::{FmtError, FormatInfo, Op};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

pub struct Dot;

static INFO: FormatInfo = FormatInfo {
    id: "dot",
    name: "Graphviz DOT",
    family: "diagram",
    extensions: &["dot", "gv"],
    used_for: "Graph descriptions (dependency graphs, state machines, call graphs, network maps) laid out by Graphviz.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png", "json", "dot"],
};

impl Backend for Dot {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        let text = String::from_utf8_lossy(head);
        let looks = looks_like_dot(&text);
        match (ext.as_str(), looks) {
            ("dot" | "gv", true) => 100,
            ("dot" | "gv", false) => 60,
            (_, true) => 40,
            _ => 0,
        }
    }

    fn parse(&self, src: &str) -> Graph {
        parse(src)
    }

    fn render_svg(&self, src: &str, _theme: Theme) -> Result<(String, bool), FmtError> {
        let g = parse(src);
        if let Some(e) = g.errors.first().filter(|_| g.nodes.is_empty()) {
            return Err(FmtError::Parse(match e.line {
                Some(l) => format!("line {l}: {}", e.message),
                None => e.message.clone(),
            }));
        }
        // Clusters need the normalized graph (layout-rs ignores subgraphs; we draw their boxes). Otherwise
        // layout-rs takes the source as written, falling back to the normalized graph for constructs it rejects
        // (HTML labels, ...).
        if g.clusters.is_empty()
            && let Ok(svg) = layout_dot(src)
        {
            return Ok((svg, false));
        }
        layout_graph(&g).map(|s| (s, false))
    }
}

fn looks_like_dot(text: &str) -> bool {
    let t = strip_leading_comments(text);
    let lower = t.to_ascii_lowercase();
    let lower = lower
        .strip_prefix("strict")
        .map(str::trim_start)
        .unwrap_or(&lower);
    (lower.starts_with("digraph") || lower.starts_with("graph")) && t.contains('{')
}

fn strip_leading_comments(mut t: &str) -> &str {
    loop {
        t = t.trim_start();
        if let Some(r) = t.strip_prefix("//").or_else(|| t.strip_prefix('#')) {
            t = r.split_once('\n').map(|x| x.1).unwrap_or("");
        } else if let Some(r) = t.strip_prefix("/*") {
            t = r.split_once("*/").map(|x| x.1).unwrap_or("");
        } else {
            return t;
        }
    }
}

// ---------------------------------------------------------------- lexer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Id(String),
    /// Quoted or HTML id; HTML keeps its angle-bracket body.
    Html(String),
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Eq,
    Colon,
    Arrow,
    Line,
    Eof,
}

struct Lexer<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
    line: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Lexer {
            s: src.as_bytes(),
            src,
            i: 0,
            line: 1,
        }
    }

    fn bump(&mut self) -> u8 {
        let c = self.s[self.i];
        if c == b'\n' {
            self.line += 1;
        }
        self.i += 1;
        c
    }

    fn at_line_start(&self) -> bool {
        let mut j = self.i;
        while j > 0 {
            match self.s[j - 1] {
                b'\n' => return true,
                b' ' | b'\t' | b'\r' => j -= 1,
                _ => return false,
            }
        }
        true
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if c.is_ascii_whitespace() {
                self.bump();
            } else if (c == b'/' && self.s.get(self.i + 1) == Some(&b'/'))
                || (c == b'#' && self.at_line_start())
            {
                while self.i < self.s.len() && self.s[self.i] != b'\n' {
                    self.bump();
                }
            } else if c == b'/' && self.s.get(self.i + 1) == Some(&b'*') {
                self.bump();
                self.bump();
                while self.i < self.s.len()
                    && !(self.s[self.i] == b'*' && self.s.get(self.i + 1) == Some(&b'/'))
                {
                    self.bump();
                }
                if self.i < self.s.len() {
                    self.bump();
                    self.bump();
                }
            } else {
                break;
            }
        }
    }

    /// Next token and the line it starts on.
    fn next(&mut self) -> Result<(Tok, usize), Diagnostic> {
        self.skip_ws();
        let line = self.line;
        if self.i >= self.s.len() {
            return Ok((Tok::Eof, line));
        }
        let c = self.s[self.i];
        let tok = match c {
            b'{' => {
                self.bump();
                Tok::LBrace
            }
            b'}' => {
                self.bump();
                Tok::RBrace
            }
            b'[' => {
                self.bump();
                Tok::LBracket
            }
            b']' => {
                self.bump();
                Tok::RBracket
            }
            b';' => {
                self.bump();
                Tok::Semi
            }
            b',' => {
                self.bump();
                Tok::Comma
            }
            b'=' => {
                self.bump();
                Tok::Eq
            }
            b':' => {
                self.bump();
                Tok::Colon
            }
            b'-' if self.s.get(self.i + 1) == Some(&b'>') => {
                self.bump();
                self.bump();
                Tok::Arrow
            }
            b'-' if self.s.get(self.i + 1) == Some(&b'-') => {
                self.bump();
                self.bump();
                Tok::Line
            }
            b'"' => Tok::Id(self.quoted()?),
            b'<' => Tok::Html(self.html()?),
            c if c == b'-' || c == b'.' || c.is_ascii_digit() => {
                let start = self.i;
                self.bump();
                while self.i < self.s.len()
                    && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.')
                {
                    self.bump();
                }
                Tok::Id(self.src[start..self.i].to_string())
            }
            c if c == b'_' || c.is_ascii_alphabetic() || c >= 0x80 => {
                let start = self.i;
                while self.i < self.s.len() {
                    let c = self.s[self.i];
                    if c == b'_' || c.is_ascii_alphanumeric() || c >= 0x80 {
                        self.bump();
                    } else {
                        break;
                    }
                }
                Tok::Id(self.src[start..self.i].to_string())
            }
            other => {
                return Err(Diagnostic {
                    line: Some(line),
                    message: format!("unexpected character {:?}", other as char),
                });
            }
        };
        Ok((tok, line))
    }

    fn quoted(&mut self) -> Result<String, Diagnostic> {
        let line = self.line;
        let mut out = String::new();
        loop {
            self.bump(); // opening quote
            let start = self.i;
            let mut buf: Vec<u8> = Vec::new();
            loop {
                if self.i >= self.s.len() {
                    return Err(Diagnostic {
                        line: Some(line),
                        message: "unterminated string".into(),
                    });
                }
                let c = self.bump();
                match c {
                    b'"' => break,
                    b'\\' if self.i < self.s.len() => {
                        let n = self.bump();
                        match n {
                            b'"' => buf.push(b'"'),
                            b'\n' => {}
                            b'\r' => {
                                if self.i < self.s.len() && self.s[self.i] == b'\n' {
                                    self.bump();
                                }
                            }
                            other => {
                                // Keep escapes like \n \l \N for label semantics.
                                buf.push(b'\\');
                                buf.push(other);
                            }
                        }
                    }
                    c => buf.push(c),
                }
            }
            let _ = start;
            out.push_str(&String::from_utf8_lossy(&buf));
            // "a" + "b" concatenation
            let save = (self.i, self.line);
            self.skip_ws();
            if self.i < self.s.len() && self.s[self.i] == b'+' {
                self.bump();
                self.skip_ws();
                if self.i < self.s.len() && self.s[self.i] == b'"' {
                    continue;
                }
            }
            (self.i, self.line) = save;
            return Ok(out);
        }
    }

    fn html(&mut self) -> Result<String, Diagnostic> {
        let line = self.line;
        self.bump();
        let start = self.i;
        let mut depth = 1;
        while self.i < self.s.len() {
            match self.bump() {
                b'<' => depth += 1,
                b'>' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(self.src[start..self.i - 1].to_string());
                    }
                }
                _ => {}
            }
        }
        Err(Diagnostic {
            line: Some(line),
            message: "unterminated HTML string".into(),
        })
    }
}

// ---------------------------------------------------------------- parser

type Attrs = BTreeMap<String, String>;

struct Scope {
    node: Attrs,
    edge: Attrs,
    cluster: Option<String>,
}

struct Parser<'a> {
    lx: Lexer<'a>,
    tok: Tok,
    line: usize,
    g: Graph,
    scopes: Vec<Scope>,
    html_labels: HashSet<String>,
    anon: usize,
    /// Node ids mentioned in edge statements, so subgraph operands know their members.
    mentioned: Vec<String>,
}

impl<'a> Parser<'a> {
    fn advance(&mut self) -> Result<(), Diagnostic> {
        let (t, l) = self.lx.next()?;
        self.tok = t;
        self.line = l;
        Ok(())
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, Diagnostic> {
        Err(Diagnostic {
            line: Some(self.line),
            message: msg.into(),
        })
    }

    fn expect(&mut self, t: Tok, what: &str) -> Result<(), Diagnostic> {
        if self.tok == t {
            self.advance()
        } else {
            self.err(format!("expected {what}, found {}", describe(&self.tok)))
        }
    }

    /// An ID token's text; HTML ids are returned as `<...>` markup.
    fn id(&mut self) -> Result<Option<String>, Diagnostic> {
        let v = match &self.tok {
            Tok::Id(s) => s.clone(),
            Tok::Html(s) => {
                self.html_labels.insert(s.clone());
                format!("<{s}>")
            }
            _ => return Ok(None),
        };
        self.advance()?;
        Ok(Some(v))
    }

    fn graph(&mut self) -> Result<(), Diagnostic> {
        if matches!(&self.tok, Tok::Id(s) if s.eq_ignore_ascii_case("strict")) {
            self.g.attrs.insert("strict".into(), "true".into());
            self.advance()?;
        }
        match &self.tok {
            Tok::Id(s) if s.eq_ignore_ascii_case("digraph") => {
                self.g.directed = true;
                self.g.diagram_type = "digraph".into();
            }
            Tok::Id(s) if s.eq_ignore_ascii_case("graph") => {
                self.g.directed = false;
                self.g.diagram_type = "graph".into();
            }
            _ => {
                return self.err(format!(
                    "expected 'graph' or 'digraph', found {}",
                    describe(&self.tok)
                ));
            }
        }
        self.advance()?;
        if let Some(name) = self.id()? {
            self.g.title = Some(name);
        }
        self.expect(Tok::LBrace, "'{'")?;
        self.stmt_list()?;
        self.expect(Tok::RBrace, "'}'")?;
        if self.tok != Tok::Eof {
            self.g.warnings.push(Diagnostic {
                line: Some(self.line),
                message: "file holds more than one graph; only the first is used".into(),
            });
        }
        Ok(())
    }

    fn stmt_list(&mut self) -> Result<(), Diagnostic> {
        loop {
            match self.tok {
                Tok::RBrace | Tok::Eof => return Ok(()),
                Tok::Semi => self.advance()?,
                _ => self.stmt()?,
            }
        }
    }

    fn attr_list(&mut self) -> Result<Attrs, Diagnostic> {
        let mut attrs = Attrs::new();
        while self.tok == Tok::LBracket {
            self.advance()?;
            while self.tok != Tok::RBracket {
                let Some(k) = self.id()? else {
                    return self.err(format!(
                        "expected attribute name, found {}",
                        describe(&self.tok)
                    ));
                };
                let v = if self.tok == Tok::Eq {
                    self.advance()?;
                    match self.id()? {
                        Some(v) => v,
                        None => {
                            return self.err(format!(
                                "expected value for {k}, found {}",
                                describe(&self.tok)
                            ));
                        }
                    }
                } else {
                    "true".to_string()
                };
                attrs.insert(k, v);
                if matches!(self.tok, Tok::Comma | Tok::Semi) {
                    self.advance()?;
                }
                if self.tok == Tok::Eof {
                    return self.err("unterminated attribute list");
                }
            }
            self.advance()?;
        }
        Ok(attrs)
    }

    fn cur_cluster(&self) -> Option<String> {
        self.scopes.last().and_then(|s| s.cluster.clone())
    }

    fn touch_node(&mut self, id: &str, explicit: Option<&Attrs>, line: usize) {
        let defaults = self
            .scopes
            .last()
            .map(|s| s.node.clone())
            .unwrap_or_default();
        let cluster = self.cur_cluster();
        let idx = match self.g.nodes.iter().position(|n| n.id == id) {
            Some(i) => i,
            None => {
                self.g.nodes.push(crate::model::Node {
                    id: id.to_string(),
                    label: id.to_string(),
                    kind: "node".into(),
                    cluster: cluster.clone(),
                    attrs: defaults.clone(),
                    line: Some(line),
                });
                self.g.nodes.len() - 1
            }
        };
        if let Some(a) = explicit {
            let n = &mut self.g.nodes[idx];
            for (k, v) in a {
                n.attrs.insert(k.clone(), v.clone());
            }
            // A node declared inside a cluster belongs to it even if an edge mentioned it first.
            if cluster.is_some() && n.cluster.is_none() {
                n.cluster = cluster;
            }
        }
    }

    /// node_id: ID [':' port [':' compass]]
    fn node_id(&mut self) -> Result<String, Diagnostic> {
        let Some(id) = self.id()? else {
            return self.err(format!("expected node id, found {}", describe(&self.tok)));
        };
        while self.tok == Tok::Colon {
            self.advance()?;
            if self.id()?.is_none() {
                return self.err("expected port after ':'");
            }
        }
        Ok(id)
    }

    fn stmt(&mut self) -> Result<(), Diagnostic> {
        let line = self.line;
        // attr_stmt
        if let Tok::Id(kw) = &self.tok {
            let kw = kw.to_ascii_lowercase();
            if kw == "graph" || kw == "node" || kw == "edge" {
                self.advance()?;
                let attrs = self.attr_list()?;
                let scope = self.scopes.last_mut().expect("scope");
                match kw.as_str() {
                    "node" => scope.node.extend(attrs),
                    "edge" => scope.edge.extend(attrs),
                    _ => self.set_graph_attrs(attrs),
                }
                return Ok(());
            }
        }
        // operand: subgraph or node id
        let first = self.operand()?;
        match self.tok {
            Tok::Arrow | Tok::Line => self.edge_rhs(first, line),
            Tok::Eq => {
                // ID '=' ID
                let Operand::Node(k) = first else {
                    return self.err("unexpected '=' after subgraph");
                };
                self.advance()?;
                let Some(v) = self.id()? else {
                    return self.err("expected value after '='");
                };
                let mut a = Attrs::new();
                a.insert(k, v);
                self.set_graph_attrs(a);
                Ok(())
            }
            _ => {
                if let Operand::Node(id) = first {
                    let attrs = self.attr_list()?;
                    self.touch_node(&id, Some(&attrs), line);
                }
                Ok(())
            }
        }
    }

    fn set_graph_attrs(&mut self, attrs: Attrs) {
        match self.cur_cluster() {
            Some(c) if self.scopes.len() > 1 => {
                if let Some(cl) = self.g.clusters.iter_mut().find(|k| k.id == c) {
                    if let Some(l) = attrs.get("label") {
                        cl.label = label_text(l, &cl.id);
                    }
                    cl.attrs.extend(attrs);
                }
            }
            _ if self.scopes.len() > 1 => {}
            _ => self.g.attrs.extend(attrs),
        }
    }

    fn operand(&mut self) -> Result<Operand, Diagnostic> {
        let is_sub = matches!(&self.tok, Tok::Id(s) if s.eq_ignore_ascii_case("subgraph"))
            || self.tok == Tok::LBrace;
        if is_sub {
            return Ok(Operand::Sub(self.subgraph()?));
        }
        Ok(Operand::Node(self.node_id()?))
    }

    /// Parses a subgraph; returns the ids of the nodes it mentions.
    fn subgraph(&mut self) -> Result<Vec<String>, Diagnostic> {
        let mut name = None;
        if matches!(&self.tok, Tok::Id(s) if s.eq_ignore_ascii_case("subgraph")) {
            self.advance()?;
            name = self.id()?;
        }
        self.expect(Tok::LBrace, "'{'")?;
        let parent = self.scopes.last().expect("scope");
        let mut scope = Scope {
            node: parent.node.clone(),
            edge: parent.edge.clone(),
            cluster: parent.cluster.clone(),
        };
        if let Some(n) = name.as_deref().filter(|n| n.starts_with("cluster")) {
            let id = n.to_string();
            if !self.g.clusters.iter().any(|c| c.id == id) {
                let label = n
                    .strip_prefix("cluster")
                    .map(|s| s.trim_start_matches(['_', ' ']))
                    .filter(|s| !s.is_empty())
                    .unwrap_or(n);
                self.g.clusters.push(Cluster {
                    id: id.clone(),
                    label: label.to_string(),
                    parent: scope.cluster.clone(),
                    attrs: Attrs::new(),
                });
            }
            scope.cluster = Some(id);
        } else if name.is_none() {
            self.anon += 1;
        }
        let before: HashSet<String> = self.g.nodes.iter().map(|n| n.id.clone()).collect();
        let edges_before = self.g.edges.len();
        let mentioned_start = self.mentioned.len();
        self.scopes.push(scope);
        self.stmt_list()?;
        self.scopes.pop();
        self.expect(Tok::RBrace, "'}'")?;
        let mut ids: Vec<String> = self.mentioned[mentioned_start..].to_vec();
        for n in &self.g.nodes {
            if !before.contains(&n.id) && !ids.contains(&n.id) {
                ids.push(n.id.clone());
            }
        }
        for e in &self.g.edges[edges_before..] {
            for id in [&e.from, &e.to] {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        Ok(ids)
    }

    fn edge_rhs(&mut self, first: Operand, line: usize) -> Result<(), Diagnostic> {
        let mut chain = vec![first];
        let mut ops = Vec::new();
        while matches!(self.tok, Tok::Arrow | Tok::Line) {
            ops.push(self.tok == Tok::Arrow);
            self.advance()?;
            chain.push(self.operand()?);
        }
        let attrs = self.attr_list()?;
        let mut edge_attrs = self
            .scopes
            .last()
            .map(|s| s.edge.clone())
            .unwrap_or_default();
        edge_attrs.extend(attrs);
        let label = edge_attrs
            .get("label")
            .map(|l| label_text(l, ""))
            .unwrap_or_default();
        let sets: Vec<Vec<String>> = chain
            .into_iter()
            .map(|o| match o {
                Operand::Node(id) => vec![id],
                Operand::Sub(ids) => ids,
            })
            .collect();
        for set in &sets {
            for id in set {
                self.touch_node(id, None, line);
                self.mentioned.push(id.clone());
            }
        }
        if ops.iter().any(|&arrow| arrow != self.g.directed) {
            self.g.warnings.push(Diagnostic {
                line: Some(line),
                message: format!(
                    "'{}' used in a {}",
                    if self.g.directed { "--" } else { "->" },
                    self.g.diagram_type
                ),
            });
        }
        for w in sets.windows(2) {
            for a in &w[0] {
                for b in &w[1] {
                    let e = self.g.add_edge(a, b, &label, self.g.directed);
                    e.attrs = edge_attrs.clone();
                    e.attrs.remove("label");
                    e.line = Some(line);
                }
            }
        }
        Ok(())
    }
}

enum Operand {
    Node(String),
    Sub(Vec<String>),
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Id(s) => format!("{s:?}"),
        Tok::Html(_) => "HTML string".into(),
        Tok::LBrace => "'{'".into(),
        Tok::RBrace => "'}'".into(),
        Tok::LBracket => "'['".into(),
        Tok::RBracket => "']'".into(),
        Tok::Semi => "';'".into(),
        Tok::Comma => "','".into(),
        Tok::Eq => "'='".into(),
        Tok::Colon => "':'".into(),
        Tok::Arrow => "'->'".into(),
        Tok::Line => "'--'".into(),
        Tok::Eof => "end of file".into(),
    }
}

/// Display text of a DOT label: HTML stripped to its text, escapes resolved, `\N` replaced.
pub fn label_text(raw: &str, id: &str) -> String {
    if let Some(inner) = raw.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        let mut out = String::new();
        let mut in_tag = false;
        let mut last_space = false;
        for c in inner.chars() {
            match c {
                '<' => {
                    in_tag = true;
                    if !last_space && !out.is_empty() {
                        out.push(' ');
                        last_space = true;
                    }
                }
                '>' => in_tag = false,
                c if in_tag => {
                    let _ = c;
                }
                c if c.is_whitespace() => {
                    if !last_space && !out.is_empty() {
                        out.push(' ');
                        last_space = true;
                    }
                }
                c => {
                    out.push(c);
                    last_space = false;
                }
            }
        }
        return out
            .trim()
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"");
    }
    raw.replace("\\N", id)
        .replace("\\G", "")
        .replace("\\n", "\n")
        .replace("\\l", "\n")
        .replace("\\r", "\n")
        .trim_end_matches('\n')
        .replace('\\', "")
}

impl Parser<'_> {
    fn finish(mut self) -> Graph {
        for n in &mut self.g.nodes {
            if let Some(l) = n.attrs.get("label") {
                if n.attrs.get("shape").map(String::as_str) == Some("record")
                    || n.attrs.get("shape").map(String::as_str) == Some("Mrecord")
                {
                    n.label = record_text(l);
                } else {
                    n.label = label_text(l, &n.id);
                }
            }
        }
        for c in &mut self.g.clusters {
            if let Some(l) = c.attrs.get("label") {
                c.label = label_text(l, &c.id);
            }
        }
        if let Some(l) = self.g.attrs.get("label") {
            self.g.title = Some(label_text(l, ""));
        }
        self.g
    }
}

/// Record labels: `{a|<p>b|c}` → "a | b | c".
fn record_text(l: &str) -> String {
    let mut out = String::new();
    let mut in_port = false;
    for c in l.chars() {
        match c {
            '<' => in_port = true,
            '>' => in_port = false,
            _ if in_port => {}
            '{' | '}' => {}
            '|' => out.push_str(" | "),
            c => out.push(c),
        }
    }
    label_text(out.trim(), "")
}

pub fn parse(src: &str) -> Graph {
    let mut p = Parser {
        lx: Lexer::new(src),
        tok: Tok::Eof,
        line: 1,
        g: Graph::new("digraph", true),
        scopes: vec![Scope {
            node: Attrs::new(),
            edge: Attrs::new(),
            cluster: None,
        }],
        html_labels: HashSet::new(),
        anon: 0,
        mentioned: Vec::new(),
    };
    let r = p.advance().and_then(|_| p.graph());
    if let Err(d) = r {
        p.g.errors.push(d);
    }
    if !p.html_labels.is_empty() {
        p.g.stats.insert("html_labels".into(), p.html_labels.len());
    }
    p.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clusters_defaults_and_chains() {
        let g = parse(
            "digraph G {\n  node [shape=box];\n  subgraph cluster_0 { label=\"Proc A\"; a0 -> a1; }\n  start -> a0 -> {x y} [label=\"go\"];\n  x [label=\"X \\N\"];\n}\n",
        );
        assert!(g.errors.is_empty(), "{:?}", g.errors);
        assert_eq!(g.clusters.len(), 1);
        assert_eq!(g.clusters[0].label, "Proc A");
        let a0 = g.nodes.iter().find(|n| n.id == "a0").unwrap();
        assert_eq!(a0.cluster.as_deref(), Some("cluster_0"));
        assert_eq!(a0.attrs.get("shape").map(String::as_str), Some("box"));
        assert_eq!(g.nodes.iter().find(|n| n.id == "x").unwrap().label, "X x");
        // a0->a1, start->a0, a0->x, a0->y
        assert_eq!(g.edges.len(), 4);
        assert_eq!(g.edges.iter().filter(|e| e.label == "go").count(), 3);
    }

    #[test]
    fn reports_error_line() {
        let g = parse("digraph {\n a -> b;\n c -> [x=1];\n}\n");
        assert_eq!(g.errors.len(), 1);
        assert_eq!(g.errors[0].line, Some(3), "{:?}", g.errors);
    }
}
