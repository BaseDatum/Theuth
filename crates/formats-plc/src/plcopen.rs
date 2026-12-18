//! PLCopen TC6 XML (IEC 61131-10 exchange format, tc6_0200 / tc6_0201): data types, POUs with interfaces and
//! ST/IL/FBD/LD/SFC bodies, configurations / resources / tasks / instances. Also copy-on-write edits that splice
//! the original text so everything else stays byte-identical.

use crate::model::{
    Access, Body, Call, Configuration, DataType, Instance, Pou, Project, Resource, Task, Var, Xref,
};
use crate::net::{self, text_of};
use crate::stparse;
use formats::FmtError;
use roxmltree::{Document, Node};

fn el<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn els<'a, 'i: 'a>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

pub fn parse_doc(src: &str) -> Result<Document<'_>, FmtError> {
    let opt = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    Document::parse_with_options(src, opt).map_err(|e| FmtError::Parse(format!("xml: {e}")))
}

/// Type text for a `<type>` / `<baseType>` element.
pub fn type_text(t: Node) -> String {
    let Some(k) = t.children().find(|c| c.is_element()) else {
        return String::new();
    };
    let name = k.tag_name().name();
    match name {
        "derived" => k.attribute("name").unwrap_or("").to_string(),
        "string" | "wstring" => {
            let up = name.to_ascii_uppercase();
            match k.attribute("length") {
                Some(l) => format!("{up}[{l}]"),
                None => up,
            }
        }
        "array" => {
            let dims: Vec<String> = els(k, "dimension")
                .map(|d| {
                    format!(
                        "{}..{}",
                        d.attribute("lower").unwrap_or("0"),
                        d.attribute("upper").unwrap_or("0")
                    )
                })
                .collect();
            let base = el(k, "baseType").map(type_text).unwrap_or_default();
            format!("ARRAY[{}] OF {base}", dims.join(","))
        }
        "pointer" => format!(
            "REF_TO {}",
            el(k, "baseType").map(type_text).unwrap_or_default()
        ),
        "enum" => {
            let vals: Vec<&str> = el(k, "values")
                .into_iter()
                .flat_map(|v| els(v, "value"))
                .filter_map(|v| v.attribute("name"))
                .collect();
            format!("({})", vals.join(", "))
        }
        "struct" => "STRUCT".into(),
        "subrangeSigned" | "subrangeUnsigned" => {
            let r = el(k, "range");
            format!(
                "{}({}..{})",
                el(k, "baseType").map(type_text).unwrap_or_default(),
                r.and_then(|r| r.attribute("lower")).unwrap_or(""),
                r.and_then(|r| r.attribute("upper")).unwrap_or("")
            )
        }
        other => other.to_string(),
    }
}

/// Initial value text for an `<initialValue>` / `<value>` element.
pub fn value_text(v: Node) -> String {
    let Some(k) = v.children().find(|c| c.is_element()) else {
        return String::new();
    };
    match k.tag_name().name() {
        "simpleValue" => k.attribute("value").unwrap_or("").to_string(),
        "arrayValue" => {
            let items: Vec<String> = els(k, "value")
                .map(|x| {
                    let inner = value_text(x);
                    match x.attribute("repetitionValue") {
                        Some(r) => format!("{r}({inner})"),
                        None => inner,
                    }
                })
                .collect();
            format!("[{}]", items.join(", "))
        }
        "structValue" => {
            let items: Vec<String> = els(k, "value")
                .map(|x| {
                    format!(
                        "{} := {}",
                        x.attribute("member").unwrap_or(""),
                        value_text(x)
                    )
                })
                .collect();
            format!("({})", items.join(", "))
        }
        _ => text_of(k),
    }
}

fn var_of(v: Node, section: &str, constant: bool, retain: bool) -> Var {
    Var {
        name: v.attribute("name").unwrap_or("").to_string(),
        section: section.into(),
        type_name: el(v, "type").map(type_text).unwrap_or_default(),
        init: el(v, "initialValue").map(value_text),
        address: v.attribute("address").map(str::to_string),
        constant,
        retain,
        doc: el(v, "documentation")
            .map(text_of)
            .filter(|s| !s.is_empty()),
        line: None,
        init_span: None,
    }
}

fn var_list(list: Node, section: &str) -> Vec<Var> {
    let constant = list.attribute("constant") == Some("true");
    let retain =
        list.attribute("retain") == Some("true") || list.attribute("persistent") == Some("true");
    els(list, "variable")
        .map(|v| var_of(v, section, constant, retain))
        .collect()
}

const SECTIONS: [(&str, &str); 7] = [
    ("inputVars", "input"),
    ("outputVars", "output"),
    ("inOutVars", "in_out"),
    ("localVars", "local"),
    ("tempVars", "temp"),
    ("externalVars", "external"),
    ("globalVars", "global"),
];

fn line_of(doc: &Document, n: Node) -> usize {
    doc.text_pos_at(n.range().start).row as usize
}

/// Body content: (lang, text, network). `body` is the `<body>` element.
fn body_of(b: Node) -> (String, Option<String>, Option<net::Network>) {
    let Some(k) = b
        .children()
        .find(|c| c.is_element() && c.tag_name().name() != "documentation")
    else {
        return ("none".into(), None, None);
    };
    let lang = k.tag_name().name().to_string();
    match lang.as_str() {
        "ST" | "IL" => (lang, Some(text_of(k)), None),
        "FBD" | "LD" | "SFC" => (lang, None, Some(net::parse(k))),
        _ => (lang, None, None),
    }
}

/// Reads/writes/calls of an IL body (operator + operand per line).
fn analyze_il(pou: &mut Pou, text: &str, ctx: &str) {
    for (k, raw) in text.lines().enumerate() {
        let line = raw.split("(*").next().unwrap_or("").trim();
        let line = line
            .rsplit_once(':')
            .filter(|(l, _)| !l.contains(' ') && !l.contains('('))
            .map(|(_, r)| r.trim())
            .unwrap_or(line);
        let mut it = line.split_whitespace();
        let Some(op) = it.next() else { continue };
        let operand = it.collect::<Vec<_>>().join(" ");
        let opu = op.to_ascii_uppercase();
        let ident = operand
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .next()
            .unwrap_or("")
            .to_string();
        let is_var = ident
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
            && !ident.contains('#')
            && !operand.starts_with('%');
        let root = ident.split('.').next().unwrap_or("").to_string();
        let lineno = Some(k + 1);
        match opu.as_str() {
            "JMP" | "JMPC" | "JMPCN" | "RET" | "RETC" | "RETCN" | ")" => {}
            "CAL" | "CALC" | "CALCN" => {
                if is_var {
                    pou.calls.push(Call {
                        callee: root.clone(),
                        instance: None,
                        context: ctx.into(),
                        line: lineno,
                    });
                    pou.refs.push(Xref {
                        var: root,
                        path: ident,
                        access: Access::Call,
                        context: ctx.into(),
                        line: lineno,
                    });
                }
            }
            "ST" | "STN" | "S" | "R" => {
                if is_var {
                    pou.refs.push(Xref {
                        var: root,
                        path: ident,
                        access: Access::Write,
                        context: ctx.into(),
                        line: lineno,
                    });
                }
            }
            _ => {
                let known = [
                    "LD", "LDN", "AND", "ANDN", "OR", "ORN", "XOR", "XORN", "NOT", "ADD", "SUB",
                    "MUL", "DIV", "MOD", "GT", "GE", "EQ", "NE", "LE", "LT", "AND(", "OR(",
                ];
                if !known.contains(&opu.as_str()) && !opu.ends_with('(') {
                    // Function call as operator: `MAX 5`.
                    pou.calls.push(Call {
                        callee: op.to_string(),
                        instance: None,
                        context: ctx.into(),
                        line: lineno,
                    });
                }
                if is_var && !["TRUE", "FALSE"].contains(&ident.to_ascii_uppercase().as_str()) {
                    pou.refs.push(Xref {
                        var: root,
                        path: ident,
                        access: Access::Read,
                        context: ctx.into(),
                        line: lineno,
                    });
                }
            }
        }
    }
}

/// Reads/writes/calls of a graphical network.
fn analyze_net(pou: &mut Pou, n: &net::Network, ctx: &str, diags: &mut Vec<String>) {
    let push = |pou: &mut Pou, text: &str, acc: Access| {
        let t = text.trim();
        if t.is_empty()
            || t.starts_with('%')
            || t.chars()
                .next()
                .is_some_and(|c| !(c.is_alphabetic() || c == '_'))
            || t.contains('#')
        {
            return;
        }
        let root = t.split(['.', '[']).next().unwrap_or("").trim().to_string();
        if ["TRUE", "FALSE"].contains(&root.to_ascii_uppercase().as_str()) {
            return;
        }
        pou.refs.push(Xref {
            var: root,
            path: t.to_string(),
            access: acc,
            context: ctx.into(),
            line: None,
        });
    };
    for e in &n.nodes {
        match e.kind.as_str() {
            "block" => {
                pou.calls.push(Call {
                    callee: e.label.clone(),
                    instance: e.sub.clone(),
                    context: ctx.into(),
                    line: None,
                });
                if let Some(i) = &e.sub {
                    push(pou, i, Access::Call);
                }
            }
            "inVariable" | "contact" => push(pou, &e.label, Access::Read),
            "outVariable" | "coil" => push(pou, &e.label, Access::Write),
            "inOutVariable" => {
                push(pou, &e.label, Access::Read);
                push(pou, &e.label, Access::Write);
            }
            "transition" => {
                if let Some(c) = &e.sub {
                    match stparse::parse_expr(c) {
                        Some(x) => stparse::analyze_expr(pou, &x, &format!("{ctx}:transition")),
                        None => diags.push(format!(
                            "{}: transition {} condition `{c}` not parsed",
                            pou.name, e.id
                        )),
                    }
                }
            }
            "actionBlock" => {
                for (_, t) in &e.rows {
                    if t.contains(';') || t.contains(":=") {
                        let (st, d) = stparse::parse_body(t);
                        diags.extend(
                            d.into_iter()
                                .map(|d| format!("{} action block: {d}", pou.name)),
                        );
                        stparse::analyze(pou, &st, &format!("{ctx}:action"));
                    }
                }
            }
            _ => {}
        }
    }
}

fn analyze_body(
    pou: &mut Pou,
    lang: &str,
    text: Option<&str>,
    network: Option<&net::Network>,
    ctx: &str,
    diags: &mut Vec<String>,
) {
    match (lang, text, network) {
        ("ST", Some(t), _) => {
            let (st, d) = stparse::parse_body(t);
            diags.extend(d.into_iter().map(|d| format!("{} {ctx}: {d}", pou.name)));
            stparse::analyze(pou, &st, ctx);
        }
        ("IL", Some(t), _) => analyze_il(pou, t, ctx),
        (_, _, Some(n)) => analyze_net(pou, n, ctx, diags),
        _ => {}
    }
}

pub fn parse_project(src: &str, name: &str) -> Result<Project, FmtError> {
    let doc = parse_doc(src)?;
    let root = doc.root_element();
    if root.tag_name().name() != "project" {
        return Err(FmtError::Parse(format!(
            "root element is <{}>, not a PLCopen <project>",
            root.tag_name().name()
        )));
    }
    let mut proj = Project {
        name: name.to_string(),
        format: "plcopen",
        ..Default::default()
    };
    if let Some(ns) = root.tag_name().namespace() {
        proj.header.insert("namespace".into(), ns.to_string());
    }
    for h in ["fileHeader", "contentHeader"] {
        if let Some(n) = el(root, h) {
            for a in n.attributes() {
                proj.header
                    .insert(a.name().to_string(), a.value().to_string());
            }
        }
    }
    if let Some(n) = el(root, "contentHeader").and_then(|c| c.attribute("name")) {
        proj.name = n.to_string();
    }
    let mut diags = Vec::new();
    let types = el(root, "types");
    if let Some(dts) = types.and_then(|t| el(t, "dataTypes")) {
        for d in els(dts, "dataType") {
            let mut dt = DataType {
                name: d.attribute("name").unwrap_or("").to_string(),
                ..Default::default()
            };
            let base = el(d, "baseType");
            let kind = base
                .and_then(|b| b.children().find(|c| c.is_element()))
                .map(|k| k.tag_name().name().to_string())
                .unwrap_or_default();
            dt.kind = match kind.as_str() {
                "struct" => "struct",
                "enum" => "enum",
                "array" => "array",
                "pointer" => "pointer",
                "subrangeSigned" | "subrangeUnsigned" => "subrange",
                "string" | "wstring" => "string",
                _ => "alias",
            }
            .into();
            if let Some(b) = base {
                dt.base = type_text(b);
                if let Some(k) = b.children().find(|c| c.is_element()) {
                    if kind == "struct" {
                        dt.members = els(k, "variable")
                            .map(|v| var_of(v, "member", false, false))
                            .collect();
                        dt.base = String::new();
                    } else if kind == "enum" {
                        dt.values = el(k, "values")
                            .into_iter()
                            .flat_map(|v| els(v, "value"))
                            .filter_map(|v| v.attribute("name"))
                            .map(str::to_string)
                            .collect();
                        dt.base = el(k, "baseType").map(type_text).unwrap_or_default();
                    }
                }
            }
            dt.init = el(d, "initialValue").map(value_text);
            proj.data_types.push(dt);
        }
    }
    if let Some(pous) = types.and_then(|t| el(t, "pous")) {
        for p in els(pous, "pou") {
            let mut pou = Pou {
                name: p.attribute("name").unwrap_or("").to_string(),
                kind: match p.attribute("pouType").unwrap_or("") {
                    "functionBlock" => "function_block".into(),
                    other => other.to_string(),
                },
                line: Some(line_of(&doc, p)),
                ..Default::default()
            };
            if let Some(i) = el(p, "interface") {
                pou.return_type = el(i, "returnType").map(type_text);
                for k in i.children().filter(|c| c.is_element()) {
                    if let Some((_, sec)) = SECTIONS.iter().find(|(t, _)| *t == k.tag_name().name())
                    {
                        pou.vars.extend(var_list(k, sec));
                    }
                }
            }
            let (lang, text, network) =
                el(p, "body")
                    .map(body_of)
                    .unwrap_or(("none".into(), None, None));
            pou.lang = lang.clone();
            pou.body = text;
            pou.network = network;
            let (body_text, body_net) = (pou.body.clone(), pou.network.clone());
            analyze_body(
                &mut pou,
                &lang,
                body_text.as_deref(),
                body_net.as_ref(),
                "body",
                &mut diags,
            );
            for (list, item, is_action) in [
                ("actions", "action", true),
                ("transitions", "transition", false),
            ] {
                for a in el(p, list).into_iter().flat_map(|l| els(l, item)) {
                    let (alang, atext, anet) =
                        el(a, "body")
                            .map(body_of)
                            .unwrap_or(("none".into(), None, None));
                    let aname = a.attribute("name").unwrap_or("").to_string();
                    analyze_body(
                        &mut pou,
                        &alang,
                        atext.as_deref(),
                        anet.as_ref(),
                        &aname,
                        &mut diags,
                    );
                    let b = Body {
                        name: aname,
                        lang: alang,
                        body: atext,
                        network: anet,
                    };
                    if is_action {
                        pou.actions.push(b)
                    } else {
                        pou.transitions.push(b)
                    }
                }
            }
            proj.pous.push(pou);
        }
    }
    let instances = el(root, "instances").and_then(|i| el(i, "configurations"));
    for c in instances.into_iter().flat_map(|c| els(c, "configuration")) {
        let mut cfg = Configuration {
            name: c.attribute("name").unwrap_or("").to_string(),
            ..Default::default()
        };
        for g in els(c, "globalVars") {
            cfg.globals.extend(var_list(g, "global"));
        }
        for r in els(c, "resource") {
            let mut res = Resource {
                name: r.attribute("name").unwrap_or("").to_string(),
                ..Default::default()
            };
            for g in els(r, "globalVars") {
                res.globals.extend(var_list(g, "global"));
            }
            for t in els(r, "task") {
                let interval = t.attribute("interval").map(str::to_string);
                let tname = t.attribute("name").unwrap_or("").to_string();
                res.tasks.push(Task {
                    name: tname.clone(),
                    interval_ms: interval.as_deref().and_then(crate::model::duration_ms),
                    interval,
                    priority: t.attribute("priority").map(str::to_string),
                    single: t.attribute("single").map(str::to_string),
                    interval_span: None,
                });
                for pi in els(t, "pouInstance") {
                    res.instances.push(Instance {
                        name: pi.attribute("name").unwrap_or("").into(),
                        type_name: pi.attribute("typeName").unwrap_or("").into(),
                        task: Some(tname.clone()),
                    });
                }
            }
            for pi in els(r, "pouInstance") {
                res.instances.push(Instance {
                    name: pi.attribute("name").unwrap_or("").into(),
                    type_name: pi.attribute("typeName").unwrap_or("").into(),
                    task: None,
                });
            }
            cfg.resources.push(res);
        }
        proj.configurations.push(cfg);
    }
    stparse::resolve_calls(&mut proj);
    proj.diagnostics = diags;
    Ok(proj)
}

// ---------- edits ----------

/// A pending byte-range replacement.
pub struct Splice {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

pub fn apply(src: &str, mut edits: Vec<Splice>) -> String {
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut s = src.to_string();
    for e in edits {
        s.replace_range(e.start..e.end, &e.text);
    }
    s
}

pub fn xml_attr_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

fn xml_text_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Replace a text node's content (CDATA kept as CDATA).
fn replace_text(src: &str, t: Node, new: &str) -> Splice {
    let r = t.range();
    let raw = &src[r.clone()];
    if raw.starts_with("<![CDATA[") {
        let text = if new.contains("]]>") {
            xml_text_escape(new)
        } else {
            format!("<![CDATA[{new}]]>")
        };
        return Splice {
            start: r.start,
            end: r.end,
            text,
        };
    }
    if src[..r.start].ends_with("<![CDATA[") && !new.contains("]]>") {
        // Range covers only the CDATA content.
        return Splice {
            start: r.start,
            end: r.end,
            text: new.to_string(),
        };
    }
    Splice {
        start: r.start,
        end: r.end,
        text: xml_text_escape(new),
    }
}

fn find_pou<'a, 'i>(doc: &'a Document<'i>, name: &str) -> Option<Node<'a, 'i>> {
    doc.descendants().find(|n| {
        n.is_element()
            && n.tag_name().name() == "pou"
            && n.attribute("name")
                .is_some_and(|v| v.eq_ignore_ascii_case(name))
    })
}

/// Rename variable `from` → `to` in a POU (declaration, ST/IL bodies, actions, transitions, graphical
/// expressions and block instance names), or across every POU and global list when `pou` is None.
pub fn rename_var(
    src: &str,
    pou: Option<&str>,
    from: &str,
    to: &str,
) -> Result<(String, usize), FmtError> {
    let doc = parse_doc(src)?;
    let scopes: Vec<Node> = match pou {
        Some(p) => {
            vec![find_pou(&doc, p).ok_or_else(|| FmtError::Args(format!("no POU named `{p}`")))?]
        }
        None => {
            let mut v: Vec<Node> = doc
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "pou")
                .collect();
            v.extend(
                doc.descendants()
                    .filter(|n| n.is_element() && n.tag_name().name() == "configuration"),
            );
            v
        }
    };
    let mut edits = Vec::new();
    let mut declared = false;
    for scope in scopes {
        for n in scope.descendants().filter(|n| n.is_element()) {
            let tag = n.tag_name().name();
            let parent_tag = n
                .parent_element()
                .map(|p| p.tag_name().name())
                .unwrap_or("");
            // Declarations: interface / globalVars variables (not struct members or block pins).
            if tag == "variable"
                && (parent_tag.ends_with("Vars"))
                && n.attribute("name")
                    .is_some_and(|v| v.eq_ignore_ascii_case(from))
            {
                let a = n.attribute_node("name").expect("checked");
                let r = a.range_value();
                edits.push(Splice {
                    start: r.start,
                    end: r.end,
                    text: xml_attr_escape(to),
                });
                declared = true;
            }
            if tag == "block"
                && let Some(a) = n
                    .attribute_node("instanceName")
                    .filter(|a| a.value().eq_ignore_ascii_case(from))
            {
                let r = a.range_value();
                edits.push(Splice {
                    start: r.start,
                    end: r.end,
                    text: xml_attr_escape(to),
                });
            }
            let is_code = matches!(tag, "ST" | "IL")
                || (tag == "expression")
                || (tag == "variable" && matches!(parent_tag, "contact" | "coil"));
            if is_code {
                for t in n.descendants().filter(|d| d.is_text()) {
                    let old = t.text().unwrap_or("");
                    let (new, k) = crate::stlex::rename_ident(old, from, to);
                    if k > 0 {
                        edits.push(replace_text(src, t, &new));
                    }
                }
            }
        }
    }
    if !declared {
        return Err(FmtError::Args(format!(
            "variable `{from}` is not declared in {}",
            pou.unwrap_or("any POU or global list")
        )));
    }
    let n = edits.len();
    Ok((apply(src, edits), n))
}

/// Set the initial value of variable `var` in POU `pou` (or in configuration/resource globals when `pou` is None).
pub fn set_initial(
    src: &str,
    pou: Option<&str>,
    var: &str,
    value: &str,
) -> Result<String, FmtError> {
    let doc = parse_doc(src)?;
    let scope: Vec<Node> = match pou {
        Some(p) => {
            vec![find_pou(&doc, p).ok_or_else(|| FmtError::Args(format!("no POU named `{p}`")))?]
        }
        None => doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "configuration")
            .collect(),
    };
    let v = scope
        .iter()
        .flat_map(|s| s.descendants())
        .find(|n| {
            n.is_element()
                && n.tag_name().name() == "variable"
                && n.parent_element()
                    .is_some_and(|p| p.tag_name().name().ends_with("Vars"))
                && n.attribute("name")
                    .is_some_and(|x| x.eq_ignore_ascii_case(var))
        })
        .ok_or_else(|| {
            FmtError::Args(format!(
                "variable `{var}` not found in {}",
                pou.unwrap_or("configuration globals")
            ))
        })?;
    if let Some(sv) = el(v, "initialValue").and_then(|i| el(i, "simpleValue")) {
        let r = sv.attribute_node("value").map(|a| a.range_value());
        return Ok(match r {
            Some(r) => apply(
                src,
                vec![Splice {
                    start: r.start,
                    end: r.end,
                    text: xml_attr_escape(value),
                }],
            ),
            None => {
                let pos = sv.range().start + "<simpleValue".len();
                apply(
                    src,
                    vec![Splice {
                        start: pos,
                        end: pos,
                        text: format!(" value=\"{}\"", xml_attr_escape(value)),
                    }],
                )
            }
        });
    }
    if let Some(iv) = el(v, "initialValue") {
        let r = iv.range();
        let ns = qualified(src, iv);
        return Ok(apply(
            src,
            vec![Splice {
                start: r.start,
                end: r.end,
                text: format!(
                    "<{ns}initialValue><{ns}simpleValue value=\"{}\"/></{ns}initialValue>",
                    xml_attr_escape(value)
                ),
            }],
        ));
    }
    // Insert after <type>…</type>.
    let ty =
        el(v, "type").ok_or_else(|| FmtError::Parse(format!("variable `{var}` has no <type>")))?;
    let ns = qualified(src, ty);
    let indent = indent_before(src, ty.range().start);
    let pos = ty.range().end;
    Ok(apply(
        src,
        vec![Splice {
            start: pos,
            end: pos,
            text: format!(
                "\n{indent}<{ns}initialValue>\n{indent}  <{ns}simpleValue value=\"{}\"/>\n{indent}</{ns}initialValue>",
                xml_attr_escape(value)
            ),
        }],
    ))
}

/// The element's prefix as written (`ns1:` or empty).
fn qualified(src: &str, n: Node) -> String {
    let s = &src[n.range().start + 1..];
    let name: String = s
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '>' && *c != '/')
        .collect();
    match name.split_once(':') {
        Some((p, _)) => format!("{p}:"),
        None => String::new(),
    }
}

fn indent_before(src: &str, pos: usize) -> String {
    let line_start = src[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    src[line_start..pos]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect()
}

/// Set a task attribute (`interval`, `priority`) by task name.
pub fn set_task(src: &str, task: &str, attr: &str, value: &str) -> Result<String, FmtError> {
    let doc = parse_doc(src)?;
    let t = doc
        .descendants()
        .find(|n| {
            n.is_element()
                && n.tag_name().name() == "task"
                && n.attribute("name")
                    .is_some_and(|v| v.eq_ignore_ascii_case(task))
        })
        .ok_or_else(|| FmtError::Args(format!("no task named `{task}`")))?;
    Ok(match t.attribute_node(attr) {
        Some(a) => {
            let r = a.range_value();
            apply(
                src,
                vec![Splice {
                    start: r.start,
                    end: r.end,
                    text: xml_attr_escape(value),
                }],
            )
        }
        None => {
            let pos = t.range().start
                + 1
                + src[t.range().start + 1..]
                    .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                    .unwrap_or(4);
            apply(
                src,
                vec![Splice {
                    start: pos,
                    end: pos,
                    text: format!(" {attr}=\"{}\"", xml_attr_escape(value)),
                }],
            )
        }
    })
}
