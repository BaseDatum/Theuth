//! The common plant model both readers (Proteus / DEXPI 1.x and DEXPI 2.0) map into.

use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::graphics::Graphics;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Equipment,
    Nozzle,
    Line,
    Segment,
    Component,
    Instrument,
    Loop,
    Signal,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Equipment => "equipment",
            Kind::Nozzle => "nozzle",
            Kind::Line => "line",
            Kind::Segment => "segment",
            Kind::Component => "component",
            Kind::Instrument => "instrument",
            Kind::Loop => "loop",
            Kind::Signal => "signal",
        }
    }
    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s.to_ascii_lowercase().trim_end_matches('s') {
            "equipment" => Kind::Equipment,
            "nozzle" => Kind::Nozzle,
            "line" | "piping_network_system" | "pipingnetworksystem" => Kind::Line,
            "segment" => Kind::Segment,
            "component" | "valve" | "piping_component" => Kind::Component,
            "instrument" => Kind::Instrument,
            "loop" => Kind::Loop,
            "signal" => Kind::Signal,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Attr {
    /// Attribute set (Proteus `GenericAttributes Set`, or "data" for DEXPI 2.0 properties).
    pub set: String,
    pub name: String,
    pub value: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub units: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    /// XML element name (Proteus) or DEXPI 2.0 type.
    pub element: String,
    /// ComponentClass (Proteus) or class name (DEXPI 2.0).
    pub class: String,
    pub tag: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Owning piping network system (line) for segments and in-line components.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos: Option<[f64; 2]>,
    pub attrs: Vec<Attr>,
}

impl Item {
    pub fn new(id: &str, kind: Kind, element: &str) -> Self {
        Item {
            id: id.to_string(),
            kind,
            element: element.to_string(),
            class: String::new(),
            tag: String::new(),
            name: String::new(),
            parent: None,
            line: None,
            segment: None,
            pos: None,
            attrs: Vec::new(),
        }
    }
    /// Stable identity used to match revisions: the tag when there is one, else the id.
    pub fn key(&self) -> String {
        if self.tag.is_empty() {
            format!("{}#{}", self.kind.as_str(), self.id)
        } else {
            format!("{}:{}", self.kind.as_str(), self.tag)
        }
    }
    pub fn label(&self) -> &str {
        if self.tag.is_empty() {
            &self.id
        } else {
            &self.tag
        }
    }
    /// First attribute whose name matches one of `names` exactly (case-insensitive) with a non-empty value.
    pub fn attr(&self, names: &[&str]) -> Option<&str> {
        for n in names {
            if let Some(a) = self
                .attrs
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(n) && !a.value.trim().is_empty())
            {
                return Some(a.value.as_str());
            }
        }
        None
    }
    pub fn is_valve(&self) -> bool {
        let c = self.class.to_ascii_lowercase();
        c.contains("valve") || c.contains("cock") || c.contains("damper")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Piping,
    Signal,
}

#[derive(Clone, Debug, Serialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    /// Segment (piping) or signal-line id carrying the connection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Drawing {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub kind: String,
    pub id: String,
    pub tag: String,
    pub detail: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Model {
    /// "proteus" (DEXPI 1.x) or "dexpi2".
    pub format: String,
    pub schema_version: String,
    pub originating_system: String,
    pub units: String,
    pub drawings: Vec<Drawing>,
    pub items: Vec<Item>,
    pub edges: Vec<Edge>,
    /// Segment/signal ends that are not connected to anything (id of the segment, which end).
    pub dangling: Vec<Issue>,
    #[serde(skip)]
    pub graphics: Graphics,
    #[serde(skip)]
    pub(crate) index: HashMap<String, usize>,
}

impl Model {
    pub fn finish(&mut self) {
        // Some exporters repeat an element with the same ID; keep the first.
        let mut ids = HashSet::new();
        self.items.retain(|i| ids.insert(i.id.clone()));
        self.index = self
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id.clone(), i))
            .collect();
        // Lines without a tag of their own take their line number (often carried by the segments).
        let untagged: Vec<(usize, String)> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.kind == Kind::Line && i.tag.is_empty())
            .map(|(n, l)| (n, self.line_info(l).line_number))
            .collect();
        for (n, t) in untagged {
            self.items[n].tag = t;
        }
        // Drop edges to ids we do not know and duplicates; unknown targets become dangling ends.
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        for e in std::mem::take(&mut self.edges) {
            let ok_from = self.index.contains_key(&e.from);
            let ok_to = self.index.contains_key(&e.to);
            if !(ok_from && ok_to) {
                let via = e.via.clone().unwrap_or_default();
                let bad = if ok_from { &e.to } else { &e.from };
                self.dangling.push(Issue {
                    kind: "unresolved_reference".into(),
                    id: via.clone(),
                    tag: self
                        .get(&via)
                        .map(|i| i.label().to_string())
                        .unwrap_or_default(),
                    detail: format!("connection references unknown id {bad}"),
                });
                continue;
            }
            if e.from == e.to || !seen.insert((e.from.clone(), e.to.clone(), e.kind)) {
                continue;
            }
            kept.push(e);
        }
        self.edges = kept;
    }

    pub fn get(&self, id: &str) -> Option<&Item> {
        self.index.get(id).map(|&i| &self.items[i])
    }

    pub fn of_kind(&self, k: Kind) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(move |i| i.kind == k)
    }

    /// Resolve a user reference (tag, id, or "EQUIP/NOZZLE") to item ids.
    pub fn resolve(&self, r: &str) -> Vec<String> {
        if self.index.contains_key(r) {
            return vec![r.to_string()];
        }
        let exact: Vec<String> = self
            .items
            .iter()
            .filter(|i| i.tag == r)
            .map(|i| i.id.clone())
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        let lower = r.to_ascii_lowercase();
        self.items
            .iter()
            .filter(|i| i.tag.to_ascii_lowercase() == lower)
            .map(|i| i.id.clone())
            .collect()
    }

    /// Top-level item owning `id` for connectivity purposes (nozzle → equipment, chamber → equipment).
    pub fn owner(&self, id: &str) -> String {
        let mut cur = id.to_string();
        for _ in 0..8 {
            let Some(it) = self.get(&cur) else { break };
            match (&it.parent, it.kind) {
                (Some(p), Kind::Nozzle | Kind::Equipment)
                    if self.get(p).is_some_and(|pi| pi.kind == Kind::Equipment) =>
                {
                    cur = p.clone()
                }
                _ => break,
            }
        }
        cur
    }

    /// Human label for an id: "P-101/N1" for nozzles.
    pub fn describe(&self, id: &str) -> String {
        match self.get(id) {
            Some(it) if it.kind == Kind::Nozzle => {
                let o = self.owner(id);
                match self.get(&o) {
                    Some(eq) if o != id => format!("{}/{}", eq.label(), it.label()),
                    _ => it.label().to_string(),
                }
            }
            Some(it) => it.label().to_string(),
            None => id.to_string(),
        }
    }

    fn adjacency(
        &self,
        kinds: &[EdgeKind],
        directed: bool,
    ) -> HashMap<String, Vec<(String, Option<String>)>> {
        let mut adj: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
        for e in self.edges.iter().filter(|e| kinds.contains(&e.kind)) {
            adj.entry(e.from.clone())
                .or_default()
                .push((e.to.clone(), e.via.clone()));
            if !directed {
                adj.entry(e.to.clone())
                    .or_default()
                    .push((e.from.clone(), e.via.clone()));
            }
        }
        // Nozzles and sub-equipment are part of their equipment: connect both ways.
        for it in &self.items {
            if let (Some(p), Kind::Nozzle | Kind::Equipment) = (&it.parent, it.kind) {
                if self.get(p).is_some_and(|pi| pi.kind == Kind::Equipment) {
                    adj.entry(it.id.clone())
                        .or_default()
                        .push((p.clone(), None));
                    adj.entry(p.clone())
                        .or_default()
                        .push((it.id.clone(), None));
                }
            }
        }
        adj
    }

    /// Ids of everything making up `id` (an equipment and its nozzles/chambers).
    pub fn family(&self, id: &str) -> HashSet<String> {
        let root = self.owner(id);
        let mut out: HashSet<String> = HashSet::from([root.clone()]);
        let mut changed = true;
        while changed {
            changed = false;
            for it in &self.items {
                if matches!(it.kind, Kind::Nozzle | Kind::Equipment)
                    && it.parent.as_ref().is_some_and(|p| out.contains(p))
                    && out.insert(it.id.clone())
                {
                    changed = true;
                }
            }
        }
        out
    }

    /// Items reachable from `start` walking piping (and optionally signal) edges until hitting a stop item
    /// (equipment, or instrument when walking signals). Returns (reached terminal ids, ids on the way, segments used).
    pub fn connected(
        &self,
        start: &str,
        include_signals: bool,
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        let kinds: &[EdgeKind] = if include_signals {
            &[EdgeKind::Piping, EdgeKind::Signal]
        } else {
            &[EdgeKind::Piping]
        };
        let adj = self.adjacency(kinds, false);
        let fam = self.family(start);
        let mut seen: HashSet<String> = fam.clone();
        let mut q: VecDeque<String> = fam.iter().cloned().collect();
        let (mut terminals, mut between, mut vias) = (Vec::new(), Vec::new(), Vec::<String>::new());
        while let Some(n) = q.pop_front() {
            for (m, via) in adj.get(&n).into_iter().flatten() {
                if let Some(v) = via {
                    if !vias.contains(v) {
                        vias.push(v.clone());
                    }
                }
                if !seen.insert(m.clone()) {
                    continue;
                }
                let own = self.owner(m);
                let terminal = self.get(&own).is_some_and(|i| i.kind == Kind::Equipment)
                    && !fam.contains(&own);
                if terminal {
                    if !terminals.contains(&own) {
                        terminals.push(own.clone());
                    }
                    for f in self.family(&own) {
                        seen.insert(f);
                    }
                } else {
                    between.push(m.clone());
                    q.push_back(m.clone());
                }
            }
        }
        (terminals, between, vias)
    }

    /// Shortest path between two items over piping and signal edges (undirected).
    pub fn trace(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let adj = self.adjacency(&[EdgeKind::Piping, EdgeKind::Signal], false);
        let targets = self.family(to);
        let mut prev: HashMap<String, String> = HashMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut q = VecDeque::new();
        for f in self.family(from) {
            seen.insert(f.clone());
            q.push_back(f);
        }
        while let Some(n) = q.pop_front() {
            if targets.contains(&n) {
                let mut path = vec![n.clone()];
                let mut cur = n;
                while let Some(p) = prev.get(&cur) {
                    path.push(p.clone());
                    cur = p.clone();
                }
                path.reverse();
                // Start and end at the equipment itself, not one of its nozzles.
                for (end, at_front) in [(self.owner(from), true), (self.owner(to), false)] {
                    let edge = if at_front { path.first() } else { path.last() };
                    if edge.is_some_and(|e| *e != end) {
                        if at_front {
                            path.insert(0, end)
                        } else {
                            path.push(end)
                        }
                    }
                }
                return Some(path);
            }
            for (m, _) in adj.get(&n).into_iter().flatten() {
                if seen.insert(m.clone()) {
                    prev.insert(m.clone(), n.clone());
                    q.push_back(m.clone());
                }
            }
        }
        None
    }

    /// Everything reachable following flow direction (from → to) from `start`; `upstream` walks against it.
    pub fn flow_reach(
        &self,
        start: &str,
        upstream: bool,
        max_depth: usize,
    ) -> Vec<(String, usize)> {
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        for e in self.edges.iter().filter(|e| e.kind == EdgeKind::Piping) {
            let (a, b) = if upstream {
                (&e.to, &e.from)
            } else {
                (&e.from, &e.to)
            };
            adj.entry(self.owner(a)).or_default().push(b.clone());
        }
        let root = self.owner(start);
        let mut seen = HashSet::from([root.clone()]);
        let mut q = VecDeque::from([(root, 0usize)]);
        let mut out = Vec::new();
        while let Some((n, d)) = q.pop_front() {
            if d >= max_depth {
                continue;
            }
            for m in adj.get(&n).into_iter().flatten() {
                let m = self.owner(m);
                if seen.insert(m.clone()) {
                    out.push((m.clone(), d + 1));
                    q.push_back((m, d + 1));
                }
            }
        }
        out
    }

    /// Line summary row: line number, size, spec, fluid, from, to.
    pub fn line_info(&self, line: &Item) -> LineInfo {
        let segs: Vec<&Item> = self
            .items
            .iter()
            .filter(|i| i.kind == Kind::Segment && i.line.as_deref() == Some(line.id.as_str()))
            .collect();
        let pick = |names: &[&str]| -> String {
            line.attr(names)
                .map(str::to_string)
                .or_else(|| segs.iter().find_map(|s| s.attr(names).map(str::to_string)))
                .unwrap_or_default()
        };
        let line_number = {
            let v = pick(&[
                "LineNumber",
                "LineNumberAssignmentClass",
                "PipingNetworkSystemLineNumberAssignmentClass",
                "Line number",
            ]);
            if v.is_empty() {
                line.tag.clone()
            } else {
                v
            }
        };
        let size = pick(&[
            "NominalDiameterRepresentation",
            "NominalDiameterNumericalValueRepresentation",
            "NominalDiameterNumericalValueRepresentationAssignmentClass",
            "NominalDiameterRepresentationAssignmentClass",
            "NominalDiameter",
            "Size",
        ]);
        let spec = pick(&[
            "PipingClassCode",
            "PipingClassCodeAssignmentClass",
            "PipingClassArtefact",
            "Spec",
            "PipingMaterialsClass",
            "PipingClass",
        ]);
        let fluid = pick(&[
            "FluidCode",
            "FluidCodeAssignmentClass",
            "Fluid code",
            "FluidSystem",
            "Medium",
        ]);
        // Endpoints: sources and sinks of the piping edges carried by this line's segments.
        let seg_ids: HashSet<&str> = segs.iter().map(|s| s.id.as_str()).collect();
        let mut deg: Vec<(&str, usize, usize)> = Vec::new();
        for e in self.edges.iter().filter(|e| {
            e.kind == EdgeKind::Piping && e.via.as_deref().is_some_and(|v| seg_ids.contains(v))
        }) {
            for (id, out) in [(e.from.as_str(), true), (e.to.as_str(), false)] {
                let slot = match deg.iter().position(|x| x.0 == id) {
                    Some(p) => p,
                    None => {
                        deg.push((id, 0, 0));
                        deg.len() - 1
                    }
                };
                if out {
                    deg[slot].2 += 1
                } else {
                    deg[slot].1 += 1
                }
            }
        }
        let mut from: Vec<String> = deg
            .iter()
            .filter(|x| x.1 == 0)
            .map(|x| self.describe(x.0))
            .collect();
        let mut to: Vec<String> = deg
            .iter()
            .filter(|x| x.2 == 0)
            .map(|x| self.describe(x.0))
            .collect();
        from.dedup();
        to.dedup();
        if from.is_empty() {
            if let Some(f) = line
                .attr(&["From"])
                .or_else(|| segs.iter().find_map(|s| s.attr(&["From"])))
            {
                from.push(f.to_string());
            }
        }
        if to.is_empty() {
            if let Some(t) = line
                .attr(&["To"])
                .or_else(|| segs.iter().find_map(|s| s.attr(&["To"])))
            {
                to.push(t.to_string());
            }
        }
        let components = self
            .items
            .iter()
            .filter(|i| i.kind == Kind::Component && i.line.as_deref() == Some(line.id.as_str()))
            .count();
        LineInfo {
            id: line.id.clone(),
            tag: line.tag.clone(),
            line_number,
            size,
            spec,
            fluid,
            from: from.join(", "),
            to: to.join(", "),
            segments: segs.len(),
            components,
        }
    }

    pub fn loop_of(&self, inst: &Item) -> Option<String> {
        let mut cur = inst.parent.clone();
        while let Some(p) = cur {
            let it = self.get(&p)?;
            if it.kind == Kind::Loop {
                return Some(it.label().to_string());
            }
            cur = it.parent.clone();
        }
        None
    }

    /// Nozzles that no piping edge touches.
    pub fn unconnected_nozzles(&self) -> Vec<&Item> {
        let touched: HashSet<&str> = self
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Piping)
            .flat_map(|e| [e.from.as_str(), e.to.as_str()])
            .collect();
        self.of_kind(Kind::Nozzle)
            .filter(|n| !touched.contains(n.id.as_str()))
            .collect()
    }

    pub fn counts_by_class(&self) -> BTreeMap<String, BTreeMap<String, usize>> {
        let mut m: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for it in &self.items {
            let c = if it.class.is_empty() {
                it.element.clone()
            } else {
                it.class.clone()
            };
            *m.entry(it.kind.as_str().to_string())
                .or_default()
                .entry(c)
                .or_default() += 1;
        }
        m
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LineInfo {
    pub id: String,
    pub tag: String,
    pub line_number: String,
    pub size: String,
    pub spec: String,
    pub fluid: String,
    pub from: String,
    pub to: String,
    pub segments: usize,
    pub components: usize,
}
