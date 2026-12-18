//! IEC 61131-3 Structured Text parser: declarations (PROGRAM / FUNCTION_BLOCK / FUNCTION / CLASS / INTERFACE /
//! METHOD / ACTION(S) / TYPE / VAR_GLOBAL / CONFIGURATION) into the shared model, and statements + expressions into
//! a small AST that the analyzer walks for variable reads/writes and calls. Errors recover at the next `;`.

use crate::model::{
    Access, Body, Call, Configuration, DataType, Instance, Pou, Project, Resource, Task, Var, Xref,
};
use crate::stlex::{Tk, Tok, lex};

#[derive(Debug, Clone)]
pub enum Expr {
    Lit(String),
    Name(String, usize),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Vec<Expr>),
    Deref(Box<Expr>),
    Call(Box<Expr>, Vec<Arg>, usize),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    /// `[a, b]` / `(x := 1, y := 2)` initialisers and `n(expr)` repetition.
    List(Vec<Arg>),
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub output: bool,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Assign(Expr, Expr),
    Call(Expr),
    If(Vec<(Expr, Vec<Stmt>)>, Vec<Stmt>),
    Case(Expr, Vec<(Vec<Expr>, Vec<Stmt>)>, Vec<Stmt>),
    For(Expr, Expr, Expr, Option<Expr>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    Repeat(Vec<Stmt>, Expr),
    Exit,
    Continue,
    Return,
}

struct P<'a> {
    src: &'a str,
    t: Vec<Tok>,
    i: usize,
    diags: Vec<String>,
}

type R<T> = Result<T, String>;

const STMT_END: &[&str] = &[
    "END_PROGRAM",
    "END_FUNCTION_BLOCK",
    "END_FUNCTION",
    "END_METHOD",
    "END_ACTION",
    "END_ACTIONS",
    "END_CLASS",
    "END_IF",
    "ELSIF",
    "ELSE",
    "END_CASE",
    "END_FOR",
    "END_WHILE",
    "UNTIL",
    "END_REPEAT",
    "METHOD",
    "ACTION",
    "END_TRANSITION",
    "END_STEP",
    "PROPERTY",
    "END_PROPERTY",
    "END_INTERFACE",
];

impl<'a> P<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn peek_at(&self, k: usize) -> Option<&Tok> {
        self.t.get(self.i + k)
    }
    fn at(&self, kw: &str) -> bool {
        self.peek().is_some_and(|t| t.is(kw))
    }
    fn at_op(&self, op: &str) -> bool {
        self.peek().is_some_and(|t| t.op(op))
    }
    fn eat(&mut self, kw: &str) -> bool {
        if self.at(kw) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn eat_op(&mut self, op: &str) -> bool {
        if self.at_op(op) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn line(&self) -> usize {
        self.peek().or(self.t.last()).map(|t| t.line).unwrap_or(1)
    }
    fn pos(&self) -> usize {
        self.peek().map(|t| t.start).unwrap_or(self.src.len())
    }
    fn err<T>(&self, what: &str) -> R<T> {
        match self.peek() {
            Some(t) => Err(format!(
                "line {}: expected {what}, found `{}`",
                t.line, t.text
            )),
            None => Err(format!("expected {what}, found end of file")),
        }
    }
    fn expect_op(&mut self, op: &str) -> R<()> {
        if self.eat_op(op) {
            Ok(())
        } else {
            self.err(&format!("`{op}`"))
        }
    }
    fn ident(&mut self) -> R<String> {
        match self.peek() {
            Some(t) if t.kind == Tk::Ident => {
                let s = t.text.clone();
                self.i += 1;
                Ok(s)
            }
            _ => self.err("identifier"),
        }
    }
    /// Dotted name (`a.b.c`).
    fn qname(&mut self) -> R<String> {
        let mut s = self.ident()?;
        while self.at_op(".") && self.peek_at(1).is_some_and(|t| t.kind == Tk::Ident) {
            self.i += 1;
            s.push('.');
            s.push_str(&self.ident()?);
        }
        Ok(s)
    }
    /// Source text from token index `a` up to (not incl.) token index `b`, whitespace collapsed.
    fn text(&self, a: usize, b: usize) -> String {
        if a >= b || a >= self.t.len() {
            return String::new();
        }
        let s = self.t[a].start;
        let e = self.t[b - 1].end;
        self.src[s..e]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }
    /// Skip to just past the next `;` (or to a stop keyword).
    fn recover(&mut self, stops: &[&str]) {
        while let Some(t) = self.peek() {
            if t.op(";") {
                self.i += 1;
                return;
            }
            if stops.iter().any(|s| t.is(s)) {
                return;
            }
            self.i += 1;
        }
    }
    fn at_any(&self, kws: &[&str]) -> bool {
        self.peek().is_some_and(|t| kws.iter().any(|k| t.is(k)))
    }

    // ---------- expressions ----------

    fn expr(&mut self) -> R<Expr> {
        self.bin(0)
    }

    fn bin(&mut self, level: usize) -> R<Expr> {
        const LEVELS: [&[&str]; 8] = [
            &["OR", "OR_ELSE"],
            &["XOR"],
            &["AND", "&", "AND_THEN"],
            &["=", "<>"],
            &["<", ">", "<=", ">="],
            &["+", "-"],
            &["*", "/", "MOD"],
            &["**"],
        ];
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut l = self.bin(level + 1)?;
        while let Some(t) = self.peek() {
            let hit = LEVELS[level].iter().find(|op| {
                if op.chars().all(|c| c.is_ascii_alphabetic() || c == '_') {
                    t.is(op)
                } else {
                    t.op(op)
                }
            });
            let Some(op) = hit else { break };
            let op = op.to_string();
            self.i += 1;
            let r = self.bin(level + 1)?;
            l = Expr::Binary(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn unary(&mut self) -> R<Expr> {
        if self.eat("NOT") {
            return Ok(Expr::Unary("NOT".into(), Box::new(self.unary()?)));
        }
        if self.eat_op("-") {
            return Ok(Expr::Unary("-".into(), Box::new(self.unary()?)));
        }
        if self.eat_op("+") {
            return self.unary();
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            if self.at_op(".")
                && self
                    .peek_at(1)
                    .is_some_and(|t| t.kind == Tk::Ident || t.kind == Tk::Lit)
            {
                self.i += 1;
                let m = self.t[self.i].text.clone();
                self.i += 1;
                e = Expr::Member(Box::new(e), m);
            } else if self.at_op("^") {
                self.i += 1;
                e = Expr::Deref(Box::new(e));
            } else if self.at_op("[") {
                self.i += 1;
                let mut idx = vec![self.expr()?];
                while self.eat_op(",") {
                    idx.push(self.expr()?);
                }
                self.expect_op("]")?;
                e = Expr::Index(Box::new(e), idx);
            } else if self.at_op("(") {
                let line = self.line();
                self.i += 1;
                let args = self.args(")")?;
                e = Expr::Call(Box::new(e), args, line);
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn args(&mut self, close: &str) -> R<Vec<Arg>> {
        let mut args = Vec::new();
        if self.eat_op(close) {
            return Ok(args);
        }
        loop {
            let named = self.peek().is_some_and(|t| t.kind == Tk::Ident)
                && self.peek_at(1).is_some_and(|t| t.op(":=") || t.op("=>"));
            let negated_named = self.at("NOT")
                && self.peek_at(1).is_some_and(|t| t.kind == Tk::Ident)
                && self.peek_at(2).is_some_and(|t| t.op("=>"));
            if negated_named {
                self.i += 1;
            }
            if named || negated_named {
                self.ident()?;
                let output = self.t[self.i].op("=>");
                self.i += 1;
                // Empty output binding `Q => ,` is legal.
                if output && (self.at_op(",") || self.at_op(close)) {
                    args.push(Arg {
                        output,
                        value: Expr::Lit(String::new()),
                    });
                } else {
                    let value = self.expr()?;
                    args.push(Arg { output, value });
                }
            } else {
                let value = self.expr()?;
                // Repetition in array initialisers: `3(0)`.
                args.push(Arg {
                    output: false,
                    value,
                });
            }
            if self.eat_op(",") {
                continue;
            }
            self.expect_op(close)?;
            return Ok(args);
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let Some(t) = self.peek().cloned() else {
            return self.err("expression");
        };
        match t.kind {
            Tk::Lit | Tk::Str => {
                self.i += 1;
                Ok(Expr::Lit(t.text))
            }
            Tk::Ident => {
                if t.is("TRUE") || t.is("FALSE") {
                    self.i += 1;
                    return Ok(Expr::Lit(t.text.to_ascii_uppercase()));
                }
                if STMT_END.iter().any(|k| t.is(k))
                    || t.is("THEN")
                    || t.is("DO")
                    || t.is("OF")
                    || t.is("END_VAR")
                {
                    return self.err("expression");
                }
                self.i += 1;
                Ok(Expr::Name(t.text, t.line))
            }
            Tk::Op if t.text == "(" => {
                self.i += 1;
                // Parenthesised expression or struct initialiser `(a := 1, b := 2)`.
                let is_struct = self.peek().is_some_and(|x| x.kind == Tk::Ident)
                    && self.peek_at(1).is_some_and(|x| x.op(":="));
                if is_struct {
                    return Ok(Expr::List(self.args(")")?));
                }
                let e = self.expr()?;
                if self.eat_op(",") {
                    let mut items = vec![Arg {
                        output: false,
                        value: e,
                    }];
                    items.extend(self.args(")")?);
                    return Ok(Expr::List(items));
                }
                self.expect_op(")")?;
                Ok(e)
            }
            Tk::Op if t.text == "[" => {
                self.i += 1;
                Ok(Expr::List(self.args("]")?))
            }
            _ => self.err("expression"),
        }
    }

    // ---------- statements ----------

    fn stmts(&mut self, stops: &[&str]) -> Vec<Stmt> {
        let mut out = Vec::new();
        while let Some(t) = self.peek() {
            if stops.iter().any(|s| t.is(s)) || STMT_END.iter().any(|s| t.is(s)) {
                break;
            }
            if t.op(";") {
                self.i += 1;
                continue;
            }
            let at = self.i;
            match self.stmt() {
                Ok(s) => out.push(s),
                Err(e) => {
                    self.diags.push(e);
                    if self.i == at {
                        self.i += 1;
                    }
                    self.recover(&[]);
                }
            }
        }
        out
    }

    fn end(&mut self, kw: &str) -> R<()> {
        if self.eat(kw) {
            self.eat_op(";");
            Ok(())
        } else {
            self.err(kw)
        }
    }

    fn stmt(&mut self) -> R<Stmt> {
        let line = self.line();
        if self.eat("IF") {
            let mut branches = Vec::new();
            let c = self.expr()?;
            if !self.eat("THEN") {
                return self.err("THEN");
            }
            branches.push((c, self.stmts(&[])));
            let mut els = Vec::new();
            loop {
                if self.eat("ELSIF") {
                    let c = self.expr()?;
                    if !self.eat("THEN") {
                        return self.err("THEN");
                    }
                    branches.push((c, self.stmts(&[])));
                } else if self.eat("ELSE") {
                    els = self.stmts(&[]);
                } else {
                    self.end("END_IF")?;
                    break;
                }
            }
            return Ok(Stmt::If(branches, els));
        }
        if self.eat("CASE") {
            let sel = self.expr()?;
            if !self.eat("OF") {
                return self.err("OF");
            }
            let mut arms = Vec::new();
            let mut els = Vec::new();
            loop {
                if self.eat("ELSE") {
                    els = self.stmts(&[]);
                    continue;
                }
                if self.at("END_CASE") {
                    self.end("END_CASE")?;
                    break;
                }
                if self.peek().is_none() {
                    return self.err("END_CASE");
                }
                let mut labels = vec![self.case_label()?];
                while self.eat_op(",") {
                    labels.push(self.case_label()?);
                }
                self.expect_op(":")?;
                // Statements run until the next label (`expr :` / `expr ..`), ELSE or END_CASE.
                let mut body = Vec::new();
                while let Some(t) = self.peek() {
                    if t.is("ELSE")
                        || t.is("END_CASE")
                        || STMT_END.iter().any(|s| t.is(s))
                        || self.at_case_label()
                    {
                        break;
                    }
                    if t.op(";") {
                        self.i += 1;
                        continue;
                    }
                    let at = self.i;
                    match self.stmt() {
                        Ok(s) => body.push(s),
                        Err(e) => {
                            self.diags.push(e);
                            if self.i == at {
                                self.i += 1;
                            }
                            self.recover(&[]);
                        }
                    }
                }
                arms.push((labels, body));
            }
            return Ok(Stmt::Case(sel, arms, els));
        }
        if self.eat("FOR") {
            let v = self.postfix()?;
            self.expect_op(":=")?;
            let from = self.expr()?;
            if !self.eat("TO") {
                return self.err("TO");
            }
            let to = self.expr()?;
            let by = if self.eat("BY") {
                Some(self.expr()?)
            } else {
                None
            };
            if !self.eat("DO") {
                return self.err("DO");
            }
            let body = self.stmts(&[]);
            self.end("END_FOR")?;
            return Ok(Stmt::For(v, from, to, by, body));
        }
        if self.eat("WHILE") {
            let c = self.expr()?;
            if !self.eat("DO") {
                return self.err("DO");
            }
            let body = self.stmts(&[]);
            self.end("END_WHILE")?;
            return Ok(Stmt::While(c, body));
        }
        if self.eat("REPEAT") {
            let body = self.stmts(&[]);
            if !self.eat("UNTIL") {
                return self.err("UNTIL");
            }
            let c = self.expr()?;
            self.end("END_REPEAT")?;
            return Ok(Stmt::Repeat(body, c));
        }
        for (kw, s) in [
            ("EXIT", Stmt::Exit),
            ("CONTINUE", Stmt::Continue),
            ("RETURN", Stmt::Return),
        ] {
            if self.eat(kw) {
                self.eat_op(";");
                return Ok(s);
            }
        }
        let lhs = self.postfix()?;
        if self.eat_op(":=") {
            let rhs = self.expr()?;
            self.eat_op(";");
            return Ok(Stmt::Assign(lhs, rhs));
        }
        // `x REF= y` (reference assignment) and `x ?= y` (assignment attempt) lex as two tokens.
        if (self.at("REF") || self.at_op("?")) && self.peek_at(1).is_some_and(|t| t.op("=")) {
            self.i += 2;
            let rhs = self.expr()?;
            self.eat_op(";");
            return Ok(Stmt::Assign(lhs, rhs));
        }
        if matches!(lhs, Expr::Call(..)) {
            self.eat_op(";");
            return Ok(Stmt::Call(lhs));
        }
        // A bare action/FB name as a statement (`action1;`) in some dialects.
        if matches!(lhs, Expr::Name(..)) && self.at_op(";") {
            self.i += 1;
            return Ok(Stmt::Call(Expr::Call(Box::new(lhs), Vec::new(), line)));
        }
        self.err("`:=` or `;`")
    }

    fn case_label(&mut self) -> R<Expr> {
        let a = self.expr()?;
        if self.eat_op("..") {
            let b = self.expr()?;
            return Ok(Expr::Binary("..".into(), Box::new(a), Box::new(b)));
        }
        Ok(a)
    }

    /// True if the upcoming tokens look like `label [, label]* :` (not `:=`).
    fn at_case_label(&self) -> bool {
        let mut k = self.i;
        let mut depth = 0;
        while let Some(t) = self.t.get(k) {
            if t.op("(") || t.op("[") {
                depth += 1;
            } else if t.op(")") || t.op("]") {
                depth -= 1;
            } else if depth == 0 && (t.op(";") || t.op(":=")) {
                return false;
            } else if depth == 0 && t.op(":") {
                return true;
            } else if depth == 0
                && t.kind == Tk::Ident
                && (t.is("THEN") || t.is("DO") || STMT_END.iter().any(|s| t.is(s)))
            {
                return false;
            }
            k += 1;
            if k - self.i > 64 {
                return false;
            }
        }
        false
    }

    // ---------- declarations ----------

    /// Type spec up to `:=` or `;` at depth 0. STRUCT … END_STRUCT and enum lists are kept as text.
    fn type_spec(&mut self) -> String {
        let a = self.i;
        let mut depth = 0i32;
        while let Some(t) = self.peek() {
            if t.is("STRUCT") || t.is("UNION") {
                depth += 1;
            } else if t.is("END_STRUCT") || t.is("END_UNION") {
                depth -= 1;
            } else if t.op("(") || t.op("[") {
                depth += 1;
            } else if t.op(")") || t.op("]") {
                depth -= 1;
            } else if depth <= 0 && (t.op(":=") || t.op(";") || t.is("END_VAR") || t.is("END_TYPE"))
            {
                break;
            }
            self.i += 1;
        }
        self.text(a, self.i)
    }

    /// A type reference that ends without a terminator (function return types): `[REF_TO|POINTER TO|ARRAY[..] OF]*
    /// name [\[len\]|(len)]`.
    fn simple_type(&mut self) -> String {
        let a = self.i;
        loop {
            if self.eat("REF_TO") || self.eat("REFERENCE") || self.eat("POINTER") {
                self.eat("TO");
            } else if self.eat("ARRAY") {
                self.balanced("[", "]");
                self.eat("OF");
            } else {
                break;
            }
        }
        if self.qname().is_ok() && (self.at_op("[") || self.at_op("(")) {
            let (o, c) = if self.at_op("[") {
                ("[", "]")
            } else {
                ("(", ")")
            };
            self.balanced(o, c);
        }
        self.text(a, self.i)
    }

    fn balanced(&mut self, open: &str, close: &str) {
        if !self.eat_op(open) {
            return;
        }
        let mut depth = 1;
        while let Some(t) = self.peek() {
            if t.op(open) {
                depth += 1;
            } else if t.op(close) {
                depth -= 1;
            }
            self.i += 1;
            if depth == 0 {
                break;
            }
        }
    }

    /// Initialiser text up to `;` at depth 0; returns text and byte span.
    fn init_spec(&mut self) -> (String, (usize, usize)) {
        let a = self.i;
        let mut depth = 0i32;
        while let Some(t) = self.peek() {
            if t.op("(") || t.op("[") {
                depth += 1;
            } else if t.op(")") || t.op("]") {
                depth -= 1;
            } else if depth <= 0
                && (t.op(";") || t.is("END_VAR") || t.is("END_TYPE") || t.is("END_STRUCT"))
            {
                break;
            }
            self.i += 1;
        }
        let span = if self.i > a {
            (self.t[a].start, self.t[self.i - 1].end)
        } else {
            (self.pos(), self.pos())
        };
        (self.text(a, self.i), span)
    }

    /// One `VAR_xxx [CONSTANT|RETAIN…] decls END_VAR` block, the keyword already current.
    fn var_block(&mut self) -> Vec<Var> {
        let kw = self.t[self.i].text.to_ascii_uppercase();
        self.i += 1;
        let section = match kw.as_str() {
            "VAR_INPUT" => "input",
            "VAR_OUTPUT" => "output",
            "VAR_IN_OUT" => "in_out",
            "VAR_TEMP" => "temp",
            "VAR_EXTERNAL" => "external",
            "VAR_GLOBAL" => "global",
            "VAR_STAT" => "stat",
            "VAR_INST" => "inst",
            "VAR_CONFIG" => "config",
            "VAR_ACCESS" => "access",
            _ => "local",
        };
        let (mut constant, mut retain) = (false, false);
        while let Some(t) = self.peek() {
            if t.is("CONSTANT") {
                constant = true;
            } else if t.is("RETAIN") || t.is("PERSISTENT") {
                retain = true;
            } else if !t.is("NON_RETAIN") {
                break;
            }
            self.i += 1;
        }
        let mut vars = Vec::new();
        while let Some(t) = self.peek() {
            if t.is("END_VAR") {
                self.i += 1;
                self.eat_op(";");
                break;
            }
            if STMT_END.iter().any(|s| t.is(s)) || t.is("VAR") || t.is("END_TYPE") {
                self.diags.push(format!("line {}: missing END_VAR", t.line));
                break;
            }
            let line = t.line;
            let mut names = Vec::new();
            loop {
                match self.qname() {
                    Ok(n) => names.push(n),
                    Err(e) => {
                        self.diags.push(e);
                        break;
                    }
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            if names.is_empty() {
                self.i += 1;
                self.recover(&["END_VAR"]);
                continue;
            }
            let mut address = None;
            if self.eat("AT")
                && let Some(t) = self.peek()
            {
                address = Some(t.text.clone());
                self.i += 1;
            }
            if !self.eat_op(":") {
                self.diags.push(format!(
                    "line {line}: expected `:` after {}",
                    names.join(", ")
                ));
                self.recover(&["END_VAR"]);
                continue;
            }
            let ty = self.type_spec();
            let (init, init_span) = if self.eat_op(":=") {
                let (s, sp) = self.init_spec();
                (Some(s), Some(sp))
            } else {
                (None, Some((self.pos(), self.pos())))
            };
            self.eat_op(";");
            for n in names {
                vars.push(Var {
                    name: n,
                    section: section.into(),
                    type_name: ty.clone(),
                    init: init.clone(),
                    address: address.clone(),
                    constant,
                    retain,
                    doc: None,
                    line: Some(line),
                    init_span,
                });
            }
        }
        vars
    }

    fn at_var_block(&self) -> bool {
        self.peek()
            .is_some_and(|t| t.kind == Tk::Ident && t.text.to_ascii_uppercase().starts_with("VAR"))
    }

    /// PROGRAM / FUNCTION_BLOCK / FUNCTION / CLASS / INTERFACE / METHOD, the keyword current.
    fn pou(&mut self, out: &mut Vec<Pou>, parent: Option<&str>) -> R<()> {
        let start = self.pos();
        let kw = self.t[self.i].text.to_ascii_uppercase();
        let line = self.t[self.i].line;
        self.i += 1;
        let (kind, end_kw) = match kw.as_str() {
            "PROGRAM" => ("program", "END_PROGRAM"),
            "FUNCTION_BLOCK" => ("function_block", "END_FUNCTION_BLOCK"),
            "FUNCTION" => ("function", "END_FUNCTION"),
            "CLASS" => ("class", "END_CLASS"),
            "INTERFACE" => ("interface", "END_INTERFACE"),
            _ => ("method", "END_METHOD"),
        };
        // Access / modifier keywords.
        while self.at_any(&[
            "PUBLIC",
            "PRIVATE",
            "PROTECTED",
            "INTERNAL",
            "ABSTRACT",
            "FINAL",
            "OVERRIDE",
        ]) {
            self.i += 1;
        }
        let name = self.ident()?;
        let mut pou = Pou {
            name: name.clone(),
            kind: kind.into(),
            line: Some(line),
            lang: "ST".into(),
            ..Default::default()
        };
        if let Some(p) = parent {
            pou.parent = Some(p.to_string());
            pou.name = format!("{p}.{name}");
        }
        if self.eat_op(":") {
            pou.return_type = Some(self.simple_type());
        }
        loop {
            if self.eat("EXTENDS") {
                pou.extends = Some(self.qname()?);
            } else if self.eat("IMPLEMENTS") {
                self.qname()?;
                while self.eat_op(",") {
                    self.qname()?;
                }
            } else {
                break;
            }
        }
        self.eat_op(";");
        while self.at_var_block() {
            pou.vars.extend(self.var_block());
        }
        let mut children = Vec::new();
        let body_start = self.pos();
        let stmts = self.stmts(&[]);
        let body_end = self
            .t
            .get(self.i.saturating_sub(1))
            .map(|t| t.end)
            .unwrap_or(body_start)
            .max(body_start);
        let body_text = self.src[body_start..body_end].trim().to_string();
        if !body_text.is_empty() {
            pou.body = Some(body_text);
        } else {
            pou.lang = if kind == "interface" {
                "none".into()
            } else {
                "ST".into()
            };
        }
        let pname = pou.name.clone();
        loop {
            if self.at("METHOD") || self.at("PROPERTY") {
                if self.at("PROPERTY") {
                    self.skip_until_end("END_PROPERTY");
                    continue;
                }
                if let Err(e) = self.pou(&mut children, Some(&pname)) {
                    self.diags.push(e);
                    self.skip_until_end("END_METHOD");
                }
                continue;
            }
            if self.at("ACTION") {
                self.action(&mut pou)?;
                continue;
            }
            if self.at_any(STMT_END) && !self.at(end_kw) {
                // Stray terminator: record and skip.
                let t = self.peek().cloned();
                if let Some(t) = t {
                    self.diags.push(format!(
                        "line {}: unexpected `{}` in {}",
                        t.line, t.text, pname
                    ));
                }
                self.i += 1;
                let more = self.stmts(&[]);
                let _ = more;
                continue;
            }
            break;
        }
        if !self.eat(end_kw) {
            self.diags.push(format!(
                "line {}: missing {end_kw} for {pname}",
                self.line()
            ));
        }
        self.eat_op(";");
        pou.span = Some((
            start,
            self.t
                .get(self.i.saturating_sub(1))
                .map(|t| t.end)
                .unwrap_or(self.src.len()),
        ));
        analyze(&mut pou, &stmts, "body");
        out.push(pou);
        out.extend(children);
        Ok(())
    }

    fn skip_until_end(&mut self, kw: &str) {
        while let Some(t) = self.peek() {
            let hit = t.is(kw);
            self.i += 1;
            if hit {
                break;
            }
        }
        self.eat_op(";");
    }

    /// `ACTION name [:] stmts END_ACTION` attached to `pou`.
    fn action(&mut self, pou: &mut Pou) -> R<()> {
        self.i += 1;
        let name = self.qname()?;
        self.eat_op(":");
        let start = self.pos();
        let stmts = self.stmts(&[]);
        let end = self
            .t
            .get(self.i.saturating_sub(1))
            .map(|t| t.end)
            .unwrap_or(start)
            .max(start);
        let text = self.src[start..end].trim().to_string();
        if !self.eat("END_ACTION") {
            self.diags.push(format!(
                "line {}: missing END_ACTION for {name}",
                self.line()
            ));
        }
        self.eat_op(";");
        let short = name.rsplit('.').next().unwrap_or(&name).to_string();
        analyze(pou, &stmts, &short);
        pou.actions.push(Body {
            name: short,
            lang: "ST".into(),
            body: Some(text),
            network: None,
        });
        Ok(())
    }

    fn type_block(&mut self, out: &mut Vec<DataType>) {
        self.i += 1;
        while let Some(t) = self.peek() {
            if t.is("END_TYPE") {
                self.i += 1;
                self.eat_op(";");
                return;
            }
            let Ok(name) = self.ident() else {
                let e = format!("line {}: bad TYPE entry", self.line());
                self.diags.push(e);
                self.recover(&["END_TYPE"]);
                continue;
            };
            if !self.eat_op(":") {
                self.diags
                    .push(format!("line {}: expected `:` in TYPE {name}", self.line()));
                self.recover(&["END_TYPE"]);
                continue;
            }
            let mut dt = DataType {
                name,
                ..Default::default()
            };
            if self.at("STRUCT") || self.at("UNION") {
                dt.kind = if self.at("STRUCT") { "struct" } else { "union" }.into();
                let end = if self.at("STRUCT") {
                    "END_STRUCT"
                } else {
                    "END_UNION"
                };
                self.i += 1;
                if self.eat("EXTENDS") {
                    dt.base = self.qname().unwrap_or_default();
                }
                while let Some(t) = self.peek() {
                    if t.is(end) || t.is("END_TYPE") {
                        break;
                    }
                    // Reuse the VAR parser on a synthetic block: members look like var decls.
                    let line = t.line;
                    let Ok(n) = self.ident() else {
                        self.i += 1;
                        continue;
                    };
                    let mut names = vec![n];
                    while self.eat_op(",") {
                        if let Ok(n) = self.ident() {
                            names.push(n);
                        }
                    }
                    if !self.eat_op(":") {
                        self.recover(&[end]);
                        continue;
                    }
                    let ty = self.type_spec();
                    let (init, span) = if self.eat_op(":=") {
                        let (s, sp) = self.init_spec();
                        (Some(s), Some(sp))
                    } else {
                        (None, None)
                    };
                    self.eat_op(";");
                    for n in names {
                        dt.members.push(Var {
                            name: n,
                            section: "member".into(),
                            type_name: ty.clone(),
                            init: init.clone(),
                            line: Some(line),
                            init_span: span,
                            ..Default::default()
                        });
                    }
                }
                self.eat(end);
            } else if self.at_op("(") {
                dt.kind = "enum".into();
                self.i += 1;
                while let Some(t) = self.peek() {
                    if t.op(")") {
                        self.i += 1;
                        break;
                    }
                    if t.kind == Tk::Ident {
                        dt.values.push(t.text.clone());
                        self.i += 1;
                        if self.eat_op(":=") {
                            self.init_enum_value();
                        }
                    } else {
                        self.i += 1;
                    }
                }
                // Typed enum `(a, b) INT`.
                if self
                    .peek()
                    .is_some_and(|t| t.kind == Tk::Ident && !t.is("END_TYPE"))
                    && !self.at_op(":=")
                {
                    dt.base = self.type_spec();
                }
            } else {
                let spec = self.type_spec();
                let up = spec.to_ascii_uppercase();
                dt.kind = if up.starts_with("ARRAY") {
                    "array"
                } else if up.starts_with("REF_TO") || up.starts_with("POINTER") {
                    "pointer"
                } else if up.contains("..") && up.contains('(') {
                    "subrange"
                } else if up.starts_with("STRING") || up.starts_with("WSTRING") {
                    "string"
                } else {
                    "alias"
                }
                .into();
                dt.base = spec;
            }
            if self.eat_op(":=") {
                dt.init = Some(self.init_spec().0);
            }
            self.eat_op(";");
            out.push(dt);
        }
    }

    fn init_enum_value(&mut self) {
        while let Some(t) = self.peek() {
            if t.op(",") || t.op(")") {
                break;
            }
            self.i += 1;
        }
        self.eat_op(",");
    }

    /// `CONFIGURATION name … END_CONFIGURATION`.
    fn configuration(&mut self) -> R<Configuration> {
        self.i += 1;
        let mut cfg = Configuration {
            name: self.ident()?,
            ..Default::default()
        };
        let mut default_res: Option<Resource> = None;
        while let Some(t) = self.peek().cloned() {
            if t.is("END_CONFIGURATION") {
                self.i += 1;
                self.eat_op(";");
                break;
            }
            if self.at_var_block() {
                cfg.globals.extend(self.var_block());
            } else if t.is("RESOURCE") {
                self.i += 1;
                let mut res = Resource {
                    name: self.ident()?,
                    ..Default::default()
                };
                if self.eat("ON") {
                    res.on = Some(self.ident()?);
                }
                self.eat_op(";");
                while let Some(u) = self.peek().cloned() {
                    if u.is("END_RESOURCE") {
                        self.i += 1;
                        self.eat_op(";");
                        break;
                    }
                    if u.is("END_CONFIGURATION") {
                        break;
                    }
                    if !self.config_item(&mut res)? {
                        self.i += 1;
                    }
                }
                cfg.resources.push(res);
            } else {
                let res = default_res.get_or_insert_with(|| Resource {
                    name: String::new(),
                    ..Default::default()
                });
                let mut r = std::mem::take(res);
                let ok = self.config_item(&mut r)?;
                *default_res.as_mut().expect("set above") = r;
                if !ok {
                    self.i += 1;
                }
            }
        }
        if let Some(r) = default_res {
            cfg.resources.push(r);
        }
        Ok(cfg)
    }

    /// One TASK / PROGRAM … WITH / VAR_GLOBAL entry inside a resource. Returns false if nothing matched.
    fn config_item(&mut self, res: &mut Resource) -> R<bool> {
        if self.at_var_block() {
            res.globals.extend(self.var_block());
            return Ok(true);
        }
        if self.eat("TASK") {
            let mut task = Task {
                name: self.ident()?,
                ..Default::default()
            };
            if self.eat_op("(") {
                loop {
                    if self.at_op(")") {
                        if task.interval_span.is_none() {
                            let p = self.pos();
                            task.interval_span = Some((p, p));
                        }
                        self.i += 1;
                        break;
                    }
                    let key = self.ident()?.to_ascii_uppercase();
                    self.expect_op(":=")?;
                    let a = self.i;
                    let e = self.expr()?;
                    let _ = e;
                    let text = self.text(a, self.i);
                    let span = (self.t[a].start, self.t[self.i - 1].end);
                    match key.as_str() {
                        "INTERVAL" => {
                            task.interval_ms = crate::model::duration_ms(&text);
                            task.interval = Some(text);
                            task.interval_span = Some(span);
                        }
                        "PRIORITY" => task.priority = Some(text),
                        "SINGLE" => task.single = Some(text),
                        _ => {}
                    }
                    self.eat_op(",");
                }
            }
            self.eat_op(";");
            res.tasks.push(task);
            return Ok(true);
        }
        if self.eat("PROGRAM") {
            self.eat("RETAIN");
            self.eat("NON_RETAIN");
            let name = self.ident()?;
            let mut task = None;
            if self.eat("WITH") {
                task = Some(self.ident()?);
            }
            self.expect_op(":")?;
            let ty = self.qname()?;
            if self.at_op("(") {
                self.i += 1;
                self.args(")")?;
            }
            self.eat_op(";");
            res.instances.push(Instance {
                name,
                type_name: ty,
                task,
            });
            return Ok(true);
        }
        Ok(false)
    }
}

/// Parse a complete ST source file.
pub fn parse_file(src: &str, name: &str) -> Project {
    let mut p = P {
        src,
        t: lex(src),
        i: 0,
        diags: Vec::new(),
    };
    let mut proj = Project {
        name: name.to_string(),
        format: "st",
        ..Default::default()
    };
    while let Some(t) = p.peek().cloned() {
        let r = if t.is("PROGRAM")
            || t.is("FUNCTION_BLOCK")
            || t.is("FUNCTION")
            || t.is("CLASS")
            || t.is("INTERFACE")
        {
            p.pou(&mut proj.pous, None)
        } else if t.is("TYPE") {
            p.type_block(&mut proj.data_types);
            Ok(())
        } else if p.at_var_block() {
            let vars = p.var_block();
            proj.globals.extend(vars);
            Ok(())
        } else if t.is("CONFIGURATION") {
            p.configuration().map(|c| proj.configurations.push(c))
        } else if t.is("ACTIONS") {
            p.i += 1;
            let owner = if p
                .peek()
                .is_some_and(|t| t.kind == Tk::Ident && !t.is("ACTION"))
            {
                p.ident().ok()
            } else {
                None
            };
            p.eat_op(";");
            let owner = owner.or_else(|| {
                proj.pous
                    .iter()
                    .rev()
                    .find(|q| q.parent.is_none())
                    .map(|q| q.name.clone())
            });
            while p.at("ACTION") {
                let idx = owner.as_ref().and_then(|o| {
                    proj.pous
                        .iter()
                        .position(|q| q.name.eq_ignore_ascii_case(o))
                });
                let r = match idx {
                    Some(k) => p.action(&mut proj.pous[k]),
                    None => {
                        let mut tmp = Pou::default();
                        p.action(&mut tmp)
                    }
                };
                if let Err(e) = r {
                    p.diags.push(e);
                    p.skip_until_end("END_ACTION");
                }
            }
            p.eat("END_ACTIONS");
            p.eat_op(";");
            Ok(())
        } else if t.is("ACTION") {
            // `ACTION owner.name … END_ACTION` at top level.
            let owner = p.peek_at(1).map(|t| t.text.clone()).unwrap_or_default();
            match proj
                .pous
                .iter()
                .position(|q| q.name.eq_ignore_ascii_case(&owner))
            {
                Some(k) => p.action(&mut proj.pous[k]),
                None => {
                    let mut tmp = Pou {
                        name: owner,
                        kind: "action".into(),
                        lang: "ST".into(),
                        ..Default::default()
                    };
                    let r = p.action(&mut tmp);
                    proj.pous.push(tmp);
                    r
                }
            }
        } else {
            p.i += 1;
            Err(format!(
                "line {}: unexpected `{}` at top level",
                t.line, t.text
            ))
        };
        if let Err(e) = r {
            p.diags.push(e);
            p.recover(&[
                "PROGRAM",
                "FUNCTION_BLOCK",
                "FUNCTION",
                "TYPE",
                "CONFIGURATION",
                "VAR_GLOBAL",
                "ACTIONS",
            ]);
        }
    }
    resolve_calls(&mut proj);
    proj.diagnostics = p.diags;
    proj
}

/// Parse a standalone ST body (statements only), as found in PLCopen `<ST>` elements. Returns statements and
/// diagnostics.
pub fn parse_body(src: &str) -> (Vec<Stmt>, Vec<String>) {
    let mut p = P {
        src,
        t: lex(src),
        i: 0,
        diags: Vec::new(),
    };
    let mut all = Vec::new();
    while p.peek().is_some() {
        all.extend(p.stmts(&[]));
        if p.peek().is_some() {
            let t = p.peek().cloned().expect("peeked");
            p.diags
                .push(format!("line {}: unexpected `{}`", t.line, t.text));
            p.i += 1;
        }
    }
    (all, p.diags)
}

/// Parse a single expression (SFC transition conditions).
pub fn parse_expr(src: &str) -> Option<Expr> {
    let mut p = P {
        src,
        t: lex(src),
        i: 0,
        diags: Vec::new(),
    };
    let e = p.expr().ok()?;
    if p.peek().is_some_and(|t| !t.op(";")) {
        return None;
    }
    Some(e)
}

// ---------- analysis ----------

/// Path text of an access expression.
pub fn path_text(e: &Expr) -> String {
    match e {
        Expr::Name(n, _) => n.clone(),
        Expr::Member(b, m) => format!("{}.{m}", path_text(b)),
        Expr::Index(b, _) => format!("{}[]", path_text(b)),
        Expr::Deref(b) => format!("{}^", path_text(b)),
        Expr::Call(b, _, _) => format!("{}()", path_text(b)),
        Expr::Lit(s) => s.clone(),
        Expr::Unary(op, x) => format!("{op} {}", path_text(x)),
        Expr::Binary(op, a, b) => format!("{} {op} {}", path_text(a), path_text(b)),
        Expr::List(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|a| path_text(&a.value))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn root(e: &Expr) -> Option<(&str, usize)> {
    match e {
        Expr::Name(n, l) => Some((n, *l)),
        Expr::Member(b, _) | Expr::Index(b, _) | Expr::Deref(b) | Expr::Call(b, _, _) => root(b),
        _ => None,
    }
}

struct Walker<'a> {
    ctx: &'a str,
    refs: Vec<Xref>,
    calls: Vec<Call>,
}

impl Walker<'_> {
    fn access(&mut self, e: &Expr, acc: Access) {
        if let Some((n, l)) = root(e) {
            self.refs.push(Xref {
                var: n.to_string(),
                path: path_text(e),
                access: acc,
                context: self.ctx.to_string(),
                line: Some(l),
            });
        }
        self.indices(e);
    }
    fn indices(&mut self, e: &Expr) {
        match e {
            Expr::Index(b, idx) => {
                for i in idx {
                    self.expr(i);
                }
                self.indices(b);
            }
            Expr::Member(b, _) | Expr::Deref(b) => self.indices(b),
            Expr::Call(..) => self.expr(e),
            _ => {}
        }
    }
    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Lit(_) => {}
            Expr::Name(..) | Expr::Member(..) | Expr::Index(..) | Expr::Deref(..) => {
                self.access(e, Access::Read)
            }
            Expr::Call(target, args, line) => {
                let callee = path_text(target);
                // Instance/method call: record an access on the root too (resolved later).
                self.calls.push(Call {
                    callee,
                    instance: None,
                    context: self.ctx.to_string(),
                    line: Some(*line),
                });
                if let Some((n, l)) = root(target) {
                    self.refs.push(Xref {
                        var: n.to_string(),
                        path: path_text(target),
                        access: Access::Call,
                        context: self.ctx.to_string(),
                        line: Some(l),
                    });
                }
                self.indices(target);
                for a in args {
                    if a.output {
                        if !matches!(a.value, Expr::Lit(_)) {
                            self.access(&a.value, Access::Write);
                        }
                    } else {
                        self.expr(&a.value);
                    }
                }
            }
            Expr::Unary(_, x) => self.expr(x),
            Expr::Binary(_, a, b) => {
                self.expr(a);
                self.expr(b);
            }
            Expr::List(items) => {
                for a in items {
                    self.expr(&a.value);
                }
            }
        }
    }
    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            match s {
                Stmt::Assign(l, r) => {
                    self.expr(r);
                    self.access(l, Access::Write);
                }
                Stmt::Call(c) => self.expr(c),
                Stmt::If(br, els) => {
                    for (c, b) in br {
                        self.expr(c);
                        self.stmts(b);
                    }
                    self.stmts(els);
                }
                Stmt::Case(sel, arms, els) => {
                    self.expr(sel);
                    for (_, b) in arms {
                        self.stmts(b);
                    }
                    self.stmts(els);
                }
                Stmt::For(v, a, b, by, body) => {
                    self.access(v, Access::Write);
                    self.expr(a);
                    self.expr(b);
                    if let Some(x) = by {
                        self.expr(x);
                    }
                    self.stmts(body);
                }
                Stmt::While(c, b) => {
                    self.expr(c);
                    self.stmts(b);
                }
                Stmt::Repeat(b, c) => {
                    self.stmts(b);
                    self.expr(c);
                }
                Stmt::Exit | Stmt::Continue | Stmt::Return => {}
            }
        }
    }
}

/// Add the reads, writes and calls of `stmts` to `pou` under `ctx`.
pub fn analyze(pou: &mut Pou, stmts: &[Stmt], ctx: &str) {
    let mut w = Walker {
        ctx,
        refs: Vec::new(),
        calls: Vec::new(),
    };
    w.stmts(stmts);
    pou.refs.extend(w.refs);
    pou.calls.extend(w.calls);
}

/// Add the reads/calls of one expression (an SFC transition condition).
pub fn analyze_expr(pou: &mut Pou, e: &Expr, ctx: &str) {
    let mut w = Walker {
        ctx,
        refs: Vec::new(),
        calls: Vec::new(),
    };
    w.expr(e);
    pou.refs.extend(w.refs);
    pou.calls.extend(w.calls);
}

/// Resolve call targets: `inst(...)` / `inst.method(...)` where `inst` is a variable of an FB type become calls
/// of that type; bare action names stay as `<pou>.<action>`; the rest keep their name.
pub fn resolve_calls(proj: &mut Project) {
    let globals: Vec<Var> = proj
        .globals
        .iter()
        .cloned()
        .chain(proj.configurations.iter().flat_map(|c| {
            c.globals
                .iter()
                .cloned()
                .chain(c.resources.iter().flat_map(|r| r.globals.clone()))
        }))
        .collect();
    let pou_names: Vec<String> = proj.pous.iter().map(|p| p.name.clone()).collect();
    let find_pou = |n: &str| {
        pou_names
            .iter()
            .find(|p| p.eq_ignore_ascii_case(n))
            .cloned()
    };
    for k in 0..proj.pous.len() {
        let (vars, actions, parent) = {
            let p = &proj.pous[k];
            (
                p.vars.clone(),
                p.actions.iter().map(|a| a.name.clone()).collect::<Vec<_>>(),
                p.parent.clone(),
            )
        };
        let parent_vars: Vec<Var> = parent
            .as_ref()
            .and_then(|pn| proj.pous.iter().find(|q| &q.name == pn))
            .map(|q| q.vars.clone())
            .unwrap_or_default();
        let lookup = |n: &str| {
            vars.iter()
                .chain(parent_vars.iter())
                .chain(globals.iter())
                .find(|v| v.name.eq_ignore_ascii_case(n))
                .map(|v| v.type_name.clone())
        };
        let self_name = proj.pous[k].name.clone();
        for c in &mut proj.pous[k].calls {
            let callee = c.callee.trim_end_matches("()").to_string();
            let mut parts = callee.split('.');
            let head = parts.next().unwrap_or("").to_string();
            let rest: Vec<&str> = parts.collect();
            if let Some(ty) = lookup(&head) {
                let ty = ty.trim().to_string();
                c.instance = Some(head.clone());
                c.callee = if rest.is_empty() {
                    ty
                } else {
                    let m = format!("{ty}.{}", rest.join("."));
                    find_pou(&m).unwrap_or(m)
                };
            } else if rest.is_empty() && actions.iter().any(|a| a.eq_ignore_ascii_case(&head)) {
                c.callee = format!("{self_name}.{head}");
            } else if let Some(p) = find_pou(&callee) {
                c.callee = p;
            } else {
                c.callee = callee;
            }
        }
        // Calls to the POU's own actions are internal, not edges to another node.
        let own = format!("{self_name}.");
        proj.pous[k].calls.retain(|c| !c.callee.starts_with(&own));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pou_with_statements() {
        let src = r#"
TYPE
  Mode : (IDLE, RUN := 5, STOP);
  Pt : STRUCT x, y : REAL := 1.0; END_STRUCT;
END_TYPE
FUNCTION_BLOCK Ctl
VAR_INPUT go : BOOL; END_VAR
VAR_OUTPUT q : INT := 3; END_VAR
VAR t : TON; m : Mode := IDLE; arr : ARRAY[0..3] OF INT; i : INT; END_VAR
t(IN := go, PT := T#2s, Q => q_done);
IF t.Q AND NOT go THEN q := q + 1; ELSIF go THEN q := 0; ELSE RETURN; END_IF;
CASE m OF IDLE, STOP: q := 1; RUN..RUN: q := Scale(q, 2); ELSE q := -1; END_CASE
FOR i := 0 TO 3 BY 1 DO arr[i] := i * 2; END_FOR;
WHILE q > 0 DO q := q - 1; END_WHILE
REPEAT q := q + 1; UNTIL q >= 10 END_REPEAT;
END_FUNCTION_BLOCK
FUNCTION Scale : INT VAR_INPUT a, b : INT; END_VAR Scale := a * b; END_FUNCTION
CONFIGURATION C
  RESOURCE R ON PLC
    TASK fast(INTERVAL := T#10ms, PRIORITY := 1);
    PROGRAM p1 WITH fast : Ctl;
  END_RESOURCE
END_CONFIGURATION
"#;
        let p = parse_file(src, "t");
        assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
        assert_eq!(p.data_types.len(), 2);
        assert_eq!(p.data_types[0].values, ["IDLE", "RUN", "STOP"]);
        assert_eq!(p.data_types[1].members.len(), 2);
        let ctl = p.pou("Ctl").unwrap();
        assert_eq!(ctl.vars.len(), 6);
        assert_eq!(ctl.vars[1].init.as_deref(), Some("3"));
        let callees: Vec<&str> = ctl.calls.iter().map(|c| c.callee.as_str()).collect();
        assert_eq!(callees, ["TON", "Scale"]);
        assert!(
            ctl.refs
                .iter()
                .any(|r| r.var == "q_done" && r.access == Access::Write)
        );
        assert!(
            ctl.refs
                .iter()
                .any(|r| r.var == "arr" && r.access == Access::Write)
        );
        assert!(
            ctl.refs
                .iter()
                .any(|r| r.var == "i" && r.access == Access::Read)
        );
        let tasks = p.tasks();
        assert_eq!(tasks[0].2.interval_ms, Some(10.0));
        assert_eq!(
            p.configurations[0].resources[0].instances[0]
                .task
                .as_deref(),
            Some("fast")
        );
    }
}
