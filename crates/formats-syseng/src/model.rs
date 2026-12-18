//! The format-neutral systems model every reader builds: elements in a containment tree, typed relations between
//! them, and connection links (block + port ends) for interconnection diagrams. Inspect, query, convert, diff and
//! render all work on this.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Map, Value};

/// One model element.
#[derive(Debug, Clone, Default)]
pub struct Element {
    /// Stable identifier: ReqIF IDENTIFIER, SysML qualified name, Capella uuid.
    pub id: String,
    /// Kind ("part def", "spec-object", "LogicalComponent", …).
    pub kind: String,
    /// Display name.
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// Capella architecture layer (OA/SA/LA/PA/EPBS).
    pub layer: Option<String>,
    /// Attribute values (ReqIF attribute values, SysML values/multiplicity, Capella XML attributes).
    pub attrs: BTreeMap<String, String>,
    pub doc: Option<String>,
    /// A requirement (trace graph and traceability use this).
    pub requirement: bool,
    /// A structural block (part, component) that interconnection diagrams draw as a box.
    pub block: bool,
}

/// A directed relation `source --kind--> target`.
#[derive(Debug, Clone)]
pub struct Relation {
    pub kind: String,
    pub source: usize,
    pub target: usize,
    /// Identifier of the relation element when it has one.
    pub id: Option<String>,
    pub label: Option<String>,
    /// Part of requirement traceability (satisfy, verify, allocate, spec relations, …).
    pub trace: bool,
}

/// One end of a connection: the block it attaches to and the port path on that block.
#[derive(Debug, Clone)]
pub struct End {
    pub block: usize,
    pub port: Option<String>,
}

/// A connection between blocks (connection/interface/flow, component exchange, physical link).
#[derive(Debug, Clone)]
pub struct Link {
    pub kind: String,
    pub label: String,
    pub a: End,
    pub b: End,
}

/// A reference that did not resolve.
#[derive(Debug, Clone)]
pub struct Unresolved {
    pub from: String,
    pub role: String,
    pub reference: String,
}

#[derive(Debug, Default)]
pub struct Model {
    pub elements: Vec<Element>,
    pub index: HashMap<String, usize>,
    pub relations: Vec<Relation>,
    pub links: Vec<Link>,
    pub unresolved: Vec<Unresolved>,
    /// References into libraries/other files that are not part of this file (counted, not errors).
    pub external: BTreeMap<String, usize>,
    /// Format-specific header facts.
    pub meta: Map<String, Value>,
    /// Non-fatal parse notes.
    pub diagnostics: Vec<String>,
    /// Path separator for display paths.
    pub sep: &'static str,
}

impl Model {
    pub fn new(sep: &'static str) -> Self {
        Self {
            sep,
            ..Default::default()
        }
    }

    /// Add an element under `parent`; a duplicate id gets a `#n` suffix.
    pub fn add(&mut self, mut e: Element) -> usize {
        if self.index.contains_key(&e.id) {
            let base = e.id.clone();
            let mut n = 2;
            while self.index.contains_key(&format!("{base}#{n}")) {
                n += 1;
            }
            e.id = format!("{base}#{n}");
        }
        let i = self.elements.len();
        if let Some(p) = e.parent {
            self.elements[p].children.push(i);
        }
        self.index.insert(e.id.clone(), i);
        self.elements.push(e);
        i
    }

    pub fn relate(
        &mut self,
        kind: &str,
        source: usize,
        target: usize,
        trace: bool,
    ) -> &mut Relation {
        self.relations.push(Relation {
            kind: kind.into(),
            source,
            target,
            id: None,
            label: None,
            trace,
        });
        self.relations.last_mut().expect("just pushed")
    }

    pub fn roots(&self) -> Vec<usize> {
        (0..self.elements.len())
            .filter(|&i| self.elements[i].parent.is_none())
            .collect()
    }

    /// Display path: names from the root down.
    pub fn path(&self, i: usize) -> String {
        let mut parts = Vec::new();
        let mut cur = Some(i);
        while let Some(c) = cur {
            let e = &self.elements[c];
            parts.push(if e.name.is_empty() {
                e.id.as_str()
            } else {
                e.name.as_str()
            });
            cur = e.parent;
        }
        parts.reverse();
        parts.join(self.sep)
    }

    pub fn is_ancestor(&self, anc: usize, mut i: usize) -> bool {
        while let Some(p) = self.elements[i].parent {
            if p == anc {
                return true;
            }
            i = p;
        }
        false
    }

    /// Find an element by id, display path, or (unique, case-insensitive) name.
    pub fn find(&self, key: &str) -> Result<usize, formats::FmtError> {
        let key = key.trim();
        if let Some(&i) = self.index.get(key) {
            return Ok(i);
        }
        let norm = |s: &str| s.replace("::", "/").replace('.', "/").replace('\'', "");
        let nk = norm(key);
        if let Some(i) = (0..self.elements.len()).find(|&i| norm(&self.path(i)) == nk) {
            return Ok(i);
        }
        let exact: Vec<usize> = (0..self.elements.len())
            .filter(|&i| self.elements[i].name == key)
            .collect();
        let cands = if exact.is_empty() {
            let lk = key.to_lowercase();
            (0..self.elements.len())
                .filter(|&i| self.elements[i].name.to_lowercase() == lk)
                .collect()
        } else {
            exact
        };
        match cands.len() {
            0 => {
                let lk = key.to_lowercase();
                let sugg: Vec<String> = (0..self.elements.len())
                    .filter(|&i| self.elements[i].name.to_lowercase().contains(&lk))
                    .take(8)
                    .map(|i| self.elements[i].id.clone())
                    .collect();
                Err(formats::FmtError::Args(format!(
                    "no element {key:?}; similar ids: {sugg:?}"
                )))
            }
            1 => Ok(cands[0]),
            _ => {
                // Prefer a block/definition over usages and relation elements of the same name.
                if let Some(&b) = cands.iter().find(|&&i| self.elements[i].block) {
                    return Ok(b);
                }
                Ok(cands[0])
            }
        }
    }

    pub fn kind_counts(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for e in &self.elements {
            *m.entry(e.kind.clone()).or_insert(0) += 1;
        }
        m
    }

    pub fn relation_counts(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for r in &self.relations {
            *m.entry(r.kind.clone()).or_insert(0) += 1;
        }
        m
    }

    /// Compact element JSON.
    pub fn element_json(&self, i: usize, max_text: usize) -> Value {
        let e = &self.elements[i];
        let mut o = Map::new();
        o.insert("id".into(), json!(e.id));
        o.insert("kind".into(), json!(e.kind));
        o.insert("name".into(), json!(e.name));
        o.insert("path".into(), json!(self.path(i)));
        if let Some(p) = e.parent {
            o.insert("parent".into(), json!(self.elements[p].id));
        }
        if let Some(l) = &e.layer {
            o.insert("layer".into(), json!(l));
        }
        if !e.attrs.is_empty() {
            let a: Map<String, Value> = e
                .attrs
                .iter()
                .map(|(k, v)| (k.clone(), json!(cap(v, max_text.min(2000)))))
                .collect();
            o.insert("attrs".into(), Value::Object(a));
        }
        if let Some(d) = &e.doc {
            o.insert("doc".into(), json!(cap(d, max_text.min(2000))));
        }
        if e.requirement {
            o.insert("requirement".into(), json!(true));
        }
        Value::Object(o)
    }

    pub fn relation_json(&self, r: &Relation) -> Value {
        let s = &self.elements[r.source];
        let t = &self.elements[r.target];
        let mut o = json!({
            "kind": r.kind,
            "source": s.id, "source_name": s.name, "source_kind": s.kind,
            "target": t.id, "target_name": t.name, "target_kind": t.kind,
        });
        if let Some(id) = &r.id {
            o["id"] = json!(id);
        }
        if let Some(l) = &r.label {
            o["label"] = json!(l);
        }
        o
    }

    /// Containment tree as nested JSON, limited by depth and node budget.
    pub fn tree_json(&self, roots: &[usize], max_depth: usize, budget: &mut usize) -> Value {
        let mut out = Vec::new();
        for &r in roots {
            if *budget == 0 {
                out.push(json!({"more": roots.len() - out.len()}));
                break;
            }
            *budget -= 1;
            let e = &self.elements[r];
            let mut o = json!({"id": e.id, "kind": e.kind, "name": e.name});
            if !e.children.is_empty() {
                if max_depth == 0 {
                    o["children_count"] = json!(e.children.len());
                } else {
                    o["children"] = self.tree_json(&e.children, max_depth - 1, budget);
                }
            }
            out.push(o);
        }
        Value::Array(out)
    }

    /// Requirements with what satisfies/verifies/allocates/traces them.
    pub fn trace_rows(&self) -> Vec<Vec<String>> {
        let mut rows = Vec::new();
        for r in self.relations.iter().filter(|r| r.trace) {
            let s = &self.elements[r.source];
            let t = &self.elements[r.target];
            rows.push(vec![
                r.kind.clone(),
                s.id.clone(),
                s.name.clone(),
                s.kind.clone(),
                t.id.clone(),
                t.name.clone(),
                t.kind.clone(),
                r.id.clone().unwrap_or_default(),
            ]);
        }
        rows
    }
}

pub const TRACE_HEADERS: [&str; 8] = [
    "relation",
    "source_id",
    "source_name",
    "source_kind",
    "target_id",
    "target_name",
    "target_kind",
    "relation_id",
];

pub fn cap(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Collapse whitespace runs to single spaces.
pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One-line inspect overview shared by every format.
pub fn overview(m: &Model, args: &Value, max_rows: usize) -> (Value, bool) {
    let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(4) as usize;
    let mut budget = args.get("max_nodes").and_then(Value::as_u64).unwrap_or(200) as usize;
    let roots = m.roots();
    let tree = m.tree_json(&roots, depth, &mut budget);
    let tree_truncated = budget == 0;
    let mut unresolved: Vec<Value> = m
        .unresolved
        .iter()
        .take(max_rows.min(100))
        .map(|u| json!({"from": u.from, "role": u.role, "reference": u.reference}))
        .collect();
    let un_trunc = m.unresolved.len() > unresolved.len();
    if un_trunc {
        unresolved.push(json!({"more": m.unresolved.len() - unresolved.len()}));
    }
    let mut ext: Vec<(&String, &usize)> = m.external.iter().collect();
    ext.sort_by(|a, b| b.1.cmp(a.1));
    let ext: Map<String, Value> = ext
        .into_iter()
        .take(40)
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let reqs = m.elements.iter().filter(|e| e.requirement).count();
    let mut s = json!({
        "elements": m.elements.len(),
        "relations": m.relations.len(),
        "requirements": reqs,
        "trace_relations": m.relations.iter().filter(|r| r.trace).count(),
        "connections": m.links.len(),
        "kinds": m.kind_counts(),
        "relation_kinds": m.relation_counts(),
        "tree": tree,
        "unresolved_count": m.unresolved.len(),
        "unresolved": unresolved,
        "external_references": ext,
    });
    if !m.meta.is_empty() {
        s["meta"] = Value::Object(m.meta.clone());
    }
    if !m.diagnostics.is_empty() {
        s["diagnostics"] = json!(m.diagnostics.iter().take(50).collect::<Vec<_>>());
        s["diagnostics_count"] = json!(m.diagnostics.len());
    }
    (s, tree_truncated || un_trunc)
}

/// Elements matching the query filters.
pub fn filter_elements(m: &Model, args: &Value) -> Result<Vec<usize>, formats::FmtError> {
    let lc = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::to_lowercase)
            .filter(|s| !s.is_empty())
    };
    let kind = lc("kind");
    let name = lc("name");
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace("::", "/"));
    let layer = lc("layer");
    let text = lc("text");
    let req_only = args
        .get("requirements_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let within = match args.get("within").and_then(Value::as_str) {
        Some(w) if !w.is_empty() => Some(m.find(w)?),
        _ => None,
    };
    let attr = args.get("attribute").and_then(Value::as_object);
    let attr_name = attr
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let attr_val = attr
        .and_then(|a| a.get("contains"))
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let mut out = Vec::new();
    for (i, e) in m.elements.iter().enumerate() {
        if let Some(k) = &kind {
            let ek = e.kind.to_lowercase();
            // "part" matches "part" and "part def" only when asked exactly; a trailing '*' widens to a substring.
            let ok = match k.strip_suffix('*') {
                Some(p) => ek.contains(p),
                None => ek == *k || ek.rsplit(':').next() == Some(k.as_str()),
            };
            if !ok {
                continue;
            }
        }
        if let Some(n) = &name {
            if !e.name.to_lowercase().contains(n.as_str()) {
                continue;
            }
        }
        if let Some(p) = &path {
            let ep = m.path(i).replace("::", "/");
            if !ep.starts_with(p.as_str()) {
                continue;
            }
        }
        if let Some(l) = &layer {
            if e.layer.as_deref().map(str::to_lowercase).as_deref() != Some(l.as_str()) {
                continue;
            }
        }
        if req_only && !e.requirement {
            continue;
        }
        if let Some(w) = within {
            if !m.is_ancestor(w, i) {
                continue;
            }
        }
        if let Some(t) = &text {
            let hay = format!(
                "{} {} {}",
                e.name,
                e.doc.as_deref().unwrap_or(""),
                e.attrs.values().cloned().collect::<Vec<_>>().join(" ")
            )
            .to_lowercase();
            if !hay.contains(t.as_str()) {
                continue;
            }
        }
        if attr_name.is_some() || attr_val.is_some() {
            let hit = e.attrs.iter().any(|(k, v)| {
                attr_name.as_ref().is_none_or(|n| k.to_lowercase() == *n)
                    && attr_val
                        .as_ref()
                        .is_none_or(|t| v.to_lowercase().contains(t.as_str()))
            });
            if !hit {
                continue;
            }
        }
        out.push(i);
    }
    Ok(out)
}

/// The element table (one row per element) for CSV.
pub fn element_table(m: &Model, which: &[usize]) -> (Vec<String>, Vec<Vec<String>>) {
    let mut attr_cols: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for &i in which {
        for k in m.elements[i].attrs.keys() {
            if seen.insert(k.clone()) {
                attr_cols.push(k.clone());
            }
        }
    }
    // Wide attribute sets (Capella XML) would explode the table: keep the 40 most common.
    if attr_cols.len() > 40 {
        let mut freq: HashMap<&str, usize> = HashMap::new();
        for &i in which {
            for k in m.elements[i].attrs.keys() {
                *freq.entry(k).or_default() += 1;
            }
        }
        attr_cols.sort_by(|a, b| freq[b.as_str()].cmp(&freq[a.as_str()]).then(a.cmp(b)));
        attr_cols.truncate(40);
    }
    let mut headers: Vec<String> = ["id", "kind", "name", "path", "parent_id", "layer", "doc"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    headers.extend(attr_cols.iter().cloned());
    let rows = which
        .iter()
        .map(|&i| {
            let e = &m.elements[i];
            let mut r = vec![
                e.id.clone(),
                e.kind.clone(),
                e.name.clone(),
                m.path(i),
                e.parent
                    .map(|p| m.elements[p].id.clone())
                    .unwrap_or_default(),
                e.layer.clone().unwrap_or_default(),
                e.doc.clone().unwrap_or_default(),
            ];
            for c in &attr_cols {
                r.push(e.attrs.get(c).cloned().unwrap_or_default());
            }
            r
        })
        .collect();
    (headers, rows)
}

pub fn relation_table(m: &Model, rels: &[&Relation]) -> (Vec<String>, Vec<Vec<String>>) {
    let headers = [
        "kind",
        "source_id",
        "source_name",
        "source_kind",
        "target_id",
        "target_name",
        "target_kind",
        "id",
        "label",
        "trace",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let rows = rels
        .iter()
        .map(|r| {
            let s = &m.elements[r.source];
            let t = &m.elements[r.target];
            vec![
                r.kind.clone(),
                s.id.clone(),
                s.name.clone(),
                s.kind.clone(),
                t.id.clone(),
                t.name.clone(),
                t.kind.clone(),
                r.id.clone().unwrap_or_default(),
                r.label.clone().unwrap_or_default(),
                r.trace.to_string(),
            ]
        })
        .collect();
    (headers, rows)
}

/// The whole model as JSON.
pub fn model_json(m: &Model) -> Value {
    let elements: Vec<Value> = (0..m.elements.len())
        .map(|i| m.element_json(i, usize::MAX))
        .collect();
    let relations: Vec<Value> = m.relations.iter().map(|r| m.relation_json(r)).collect();
    let links: Vec<Value> = m
        .links
        .iter()
        .map(|l| {
            json!({"kind": l.kind, "label": l.label,
                   "a": {"block": m.elements[l.a.block].id, "port": l.a.port},
                   "b": {"block": m.elements[l.b.block].id, "port": l.b.port}})
        })
        .collect();
    let unresolved: Vec<Value> = m
        .unresolved
        .iter()
        .map(|u| json!({"from": u.from, "role": u.role, "reference": u.reference}))
        .collect();
    json!({
        "meta": m.meta,
        "elements": elements,
        "relations": relations,
        "connections": links,
        "unresolved": unresolved,
        "external_references": m.external,
    })
}

/// Key for matching relations across two versions.
fn rel_key(m: &Model, r: &Relation) -> String {
    match &r.id {
        Some(id) => format!("{}|{id}", r.kind),
        None => format!(
            "{}|{}|{}",
            r.kind, m.elements[r.source].id, m.elements[r.target].id
        ),
    }
}

/// Element-level diff of two models, matched by identifier.
pub struct ModelDiff {
    pub added: Vec<usize>,
    pub removed: Vec<usize>,
    /// (index in a, index in b, field changes)
    pub changed: Vec<(usize, usize, Vec<Value>)>,
    pub rel_added: Vec<usize>,
    pub rel_removed: Vec<usize>,
}

pub fn diff_models(a: &Model, b: &Model) -> ModelDiff {
    let mut d = ModelDiff {
        added: vec![],
        removed: vec![],
        changed: vec![],
        rel_added: vec![],
        rel_removed: vec![],
    };
    for (i, e) in a.elements.iter().enumerate() {
        match b.index.get(&e.id) {
            None => d.removed.push(i),
            Some(&j) => {
                let f = &b.elements[j];
                let mut ch = Vec::new();
                if e.name != f.name {
                    ch.push(json!({"field": "name", "before": e.name, "after": f.name}));
                }
                if e.kind != f.kind {
                    ch.push(json!({"field": "kind", "before": e.kind, "after": f.kind}));
                }
                let pa = e.parent.map(|p| a.elements[p].id.as_str());
                let pb = f.parent.map(|p| b.elements[p].id.as_str());
                if pa != pb {
                    ch.push(json!({"field": "parent", "before": pa, "after": pb}));
                }
                if e.doc != f.doc {
                    ch.push(json!({"field": "doc", "before": e.doc.as_deref().map(|s| cap(s, 300)), "after": f.doc.as_deref().map(|s| cap(s, 300))}));
                }
                let keys: std::collections::BTreeSet<&String> =
                    e.attrs.keys().chain(f.attrs.keys()).collect();
                for k in keys {
                    let (x, y) = (e.attrs.get(k), f.attrs.get(k));
                    if x != y {
                        ch.push(json!({"field": format!("attr:{k}"), "before": x.map(|s| cap(s, 300)), "after": y.map(|s| cap(s, 300))}));
                    }
                }
                if !ch.is_empty() {
                    d.changed.push((i, j, ch));
                }
            }
        }
    }
    for (j, f) in b.elements.iter().enumerate() {
        if !a.index.contains_key(&f.id) {
            d.added.push(j);
        }
    }
    let ka: HashSet<String> = a.relations.iter().map(|r| rel_key(a, r)).collect();
    let kb: HashSet<String> = b.relations.iter().map(|r| rel_key(b, r)).collect();
    d.rel_removed = (0..a.relations.len())
        .filter(|&i| !kb.contains(&rel_key(a, &a.relations[i])))
        .collect();
    d.rel_added = (0..b.relations.len())
        .filter(|&i| !ka.contains(&rel_key(b, &b.relations[i])))
        .collect();
    d
}

pub fn diff_summary(a: &Model, b: &Model, d: &ModelDiff, max_rows: usize) -> (Value, bool) {
    let mut truncated = false;
    let mut take = |v: Vec<Value>| {
        if v.len() > max_rows {
            truncated = true;
        }
        v.into_iter().take(max_rows).collect::<Vec<_>>()
    };
    let el = |m: &Model, i: usize| {
        let e = &m.elements[i];
        json!({"id": e.id, "kind": e.kind, "name": e.name, "path": m.path(i)})
    };
    let added = take(d.added.iter().map(|&i| el(b, i)).collect());
    let removed = take(d.removed.iter().map(|&i| el(a, i)).collect());
    let changed = take(
        d.changed
            .iter()
            .map(|(_, j, ch)| {
                let mut v = el(b, *j);
                v["changes"] = json!(ch);
                v
            })
            .collect(),
    );
    let ra = take(
        d.rel_added
            .iter()
            .map(|&i| b.relation_json(&b.relations[i]))
            .collect(),
    );
    let rr = take(
        d.rel_removed
            .iter()
            .map(|&i| a.relation_json(&a.relations[i]))
            .collect(),
    );
    let s = json!({
        "counts": {
            "elements_added": d.added.len(), "elements_removed": d.removed.len(), "elements_changed": d.changed.len(),
            "relations_added": d.rel_added.len(), "relations_removed": d.rel_removed.len(),
            "elements_before": a.elements.len(), "elements_after": b.elements.len(),
        },
        "identical": d.added.is_empty() && d.removed.is_empty() && d.changed.is_empty() && d.rel_added.is_empty() && d.rel_removed.is_empty(),
        "added": added, "removed": removed, "changed": changed,
        "relations_added": ra, "relations_removed": rr,
    });
    (s, truncated)
}
