//! Board diagram addressable units, tour stop builders, and focus restoration helpers.
//!
//! Ports `crates/desktop/ui/src/components/board/units.ts`.
//!
//! Owned by lane `viewer-board`.

use std::collections::{BTreeMap, BTreeSet};

use rune::Tx;
use serde_json::Value;

use crate::viewers::board::anchors::{
    Anchor, ElementKind, TourStage, TourStop, contains, overlaps, parse_anchor,
};
use crate::viewers::board::blocks::{
    BlockKind, CodeKind, Diagram, DiagramKind, DocBlock, Inline, classify_code, code_anchor,
    excerpt_anchor, plain_text, plain_text_runs,
};

/// Frozen seam summary type for external callers inspecting board units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardUnit {
    pub id: String,
    pub title: String,
}

/// One addressable unit: a diagram node (`id` = node id) or a Sequence step (`id` = its index as a string).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub anchor: Option<Anchor>,
}

fn parse_ref(v: Option<&Value>) -> Option<Anchor> {
    let raw = v?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    parse_anchor(raw).ok()
}

fn str_prop(obj: &serde_json::Map<String, Value>, key: &str) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn opt_str_prop(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Every unit of `d` in authored order (ports `unitsOf` in `units.ts` across all 7 diagram kinds).
/// A `ref` that fails the anchor grammar counts as `None`.
pub fn units_of(d: &Diagram) -> Vec<Unit> {
    let Some(obj) = d.props.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match d.kind {
        DiagramKind::Graph => {
            if let Some(nodes) = obj.get("nodes").and_then(Value::as_array) {
                for n in nodes {
                    if let Some(m) = n.as_object() {
                        out.push(Unit {
                            id: str_prop(m, "id"),
                            label: str_prop(m, "label"),
                            detail: None,
                            anchor: parse_ref(m.get("ref")),
                        });
                    }
                }
            }
        }
        DiagramKind::StateMachine => {
            if let Some(states) = obj.get("states").and_then(Value::as_array) {
                for st in states {
                    if let Some(m) = st.as_object() {
                        out.push(Unit {
                            id: str_prop(m, "id"),
                            label: str_prop(m, "label"),
                            detail: opt_str_prop(m, "sub"),
                            anchor: parse_ref(m.get("ref")),
                        });
                    }
                }
            }
        }
        DiagramKind::Entities => {
            if let Some(entities) = obj.get("entities").and_then(Value::as_array) {
                for e in entities {
                    if let Some(m) = e.as_object() {
                        out.push(Unit {
                            id: str_prop(m, "id"),
                            label: str_prop(m, "label"),
                            detail: opt_str_prop(m, "kind"),
                            anchor: parse_ref(m.get("ref")),
                        });
                    }
                }
            }
        }
        DiagramKind::Swimlane => {
            let mut lanes = BTreeMap::new();
            if let Some(arr) = obj.get("lanes").and_then(Value::as_array) {
                for l in arr {
                    if let Some(m) = l.as_object() {
                        lanes.insert(str_prop(m, "id"), str_prop(m, "label"));
                    }
                }
            }
            if let Some(steps) = obj.get("steps").and_then(Value::as_array) {
                for st in steps {
                    if let Some(m) = st.as_object() {
                        let lane_id = str_prop(m, "lane");
                        let lane_label = lanes.get(&lane_id).cloned().unwrap_or(lane_id);
                        out.push(Unit {
                            id: str_prop(m, "id"),
                            label: str_prop(m, "label"),
                            detail: (!lane_label.is_empty()).then_some(lane_label),
                            anchor: parse_ref(m.get("ref")),
                        });
                    }
                }
            }
        }
        DiagramKind::GraphDelta => {
            let mut seen = BTreeSet::new();
            for side in ["after", "before"] {
                if let Some(nodes) = obj
                    .get(side)
                    .and_then(|v| v.get("nodes"))
                    .and_then(Value::as_array)
                {
                    for n in nodes {
                        if let Some(m) = n.as_object() {
                            let id = str_prop(m, "id");
                            if !seen.insert(id.clone()) {
                                continue;
                            }
                            out.push(Unit {
                                id,
                                label: str_prop(m, "label"),
                                detail: None,
                                anchor: parse_ref(m.get("ref")),
                            });
                        }
                    }
                }
            }
        }
        DiagramKind::Tree => {
            if let Some(items) = obj.get("items").and_then(Value::as_array) {
                for (i, it) in items.iter().enumerate() {
                    if let Some(m) = it.as_object() {
                        let id = opt_str_prop(m, "id").unwrap_or_else(|| format!("i:{i}"));
                        out.push(Unit {
                            id,
                            label: str_prop(m, "label"),
                            detail: opt_str_prop(m, "detail"),
                            anchor: parse_ref(m.get("ref")),
                        });
                    }
                }
            }
        }
        DiagramKind::Sequence => {
            let mut actors = BTreeMap::new();
            if let Some(arr) = obj.get("actors").and_then(Value::as_array) {
                for a in arr {
                    if let Some(m) = a.as_object() {
                        actors.insert(str_prop(m, "id"), str_prop(m, "label"));
                    }
                }
            }
            if let Some(steps) = obj.get("steps").and_then(Value::as_array) {
                for (i, st) in steps.iter().enumerate() {
                    if let Some(m) = st.as_object() {
                        let from = str_prop(m, "from");
                        let to = str_prop(m, "to");
                        let from_lbl = actors.get(&from).cloned().unwrap_or(from);
                        let to_lbl = actors.get(&to).cloned().unwrap_or(to);
                        out.push(Unit {
                            id: i.to_string(),
                            label: str_prop(m, "label"),
                            detail: Some(format!("{from_lbl} → {to_lbl}")),
                            anchor: parse_ref(m.get("ref")),
                        });
                    }
                }
            }
        }
    }
    out
}

/// Ids of the units whose anchor overlaps `active` — what the diagram highlight recolours (M4).
pub fn highlight_of(units: &[Unit], active: Option<&Anchor>) -> Vec<String> {
    let Some(active) = active else {
        return Vec::new();
    };
    units
        .iter()
        .filter(|u| u.anchor.as_ref().is_some_and(|a| overlaps(a, active)))
        .map(|u| u.id.clone())
        .collect()
}

/// M6: one stop per unit in authored order; a unit without a `ref` is an "explanation" stop.
pub fn diagram_stops(d: &Diagram, block_id: &str) -> Vec<TourStop> {
    units_of(d)
        .into_iter()
        .map(|u| TourStop {
            anchor: u.anchor,
            kind: ElementKind::Unit,
            label: u.label,
            detail: u.detail,
            stage: Some(TourStage {
                block_id: block_id.to_owned(),
                unit: Some(u.id),
            }),
        })
        .collect()
}

#[derive(Clone, Copy)]
enum StopAt {
    Span,
    Excerpt,
    Unit,
}

struct BoardStopSection {
    diagram: Option<String>,
    excerpts: Vec<(String, Anchor)>,
    stops: Vec<(StopAt, TourStop)>,
}

/// §2.6 "Tour this board": every anchored element in document order — prose spans, diagram units,
/// excerpts. The stage of a span or an excerpt is its section's first diagram if there is one,
/// else the excerpt that covers it (an excerpt stop stands on itself).
pub fn board_stops(blocks: &[DocBlock]) -> Vec<TourStop> {
    let mut sections = vec![BoardStopSection {
        diagram: None,
        excerpts: Vec::new(),
        stops: Vec::new(),
    }];

    fn collect_spans(content: &[Inline], claim: &str, into: &mut BoardStopSection) {
        for c in content {
            if let Inline::Link { href, content: runs } = c
                && let Some(anchor) = code_anchor(href)
            {
                into.stops.push((
                    StopAt::Span,
                    TourStop {
                        anchor: Some(anchor),
                        kind: ElementKind::Span,
                        label: plain_text_runs(runs),
                        detail: (!claim.is_empty()).then(|| claim.to_owned()),
                        stage: None,
                    },
                ));
            }
        }
    }

    fn walk(list: &[DocBlock], sections: &mut Vec<BoardStopSection>) {
        for b in list {
            if let BlockKind::Heading { level, .. } = &b.kind
                && *level <= 2
            {
                sections.push(BoardStopSection {
                    diagram: None,
                    excerpts: Vec::new(),
                    stops: Vec::new(),
                });
            }
            let s = sections.last_mut().expect("at least one section");
            match &b.kind {
                BlockKind::CodeBlock { language, content } => {
                    let text = plain_text(content);
                    match classify_code(language, &text) {
                        CodeKind::Diagram(diagram) => {
                            if s.diagram.is_none() {
                                s.diagram = Some(b.id.clone());
                            }
                            for st in diagram_stops(&diagram, &b.id) {
                                s.stops.push((StopAt::Unit, st));
                            }
                        }
                        CodeKind::Excerpt(props) => {
                            let anchor = excerpt_anchor(&props);
                            let (lo, hi) = match &anchor {
                                Anchor::Code {
                                    lines: Some(range), ..
                                } => *range,
                                _ => (props.start, props.start),
                            };
                            let label = props
                                .caption
                                .clone()
                                .unwrap_or_else(|| format!("{}:{lo}-{hi}", props.path));
                            s.excerpts.push((b.id.clone(), anchor.clone()));
                            s.stops.push((
                                StopAt::Excerpt,
                                TourStop {
                                    anchor: Some(anchor),
                                    kind: ElementKind::Excerpt,
                                    label,
                                    detail: None,
                                    stage: Some(TourStage {
                                        block_id: b.id.clone(),
                                        unit: None,
                                    }),
                                },
                            ));
                        }
                        _ => {}
                    }
                }
                BlockKind::Frontmatter { .. } | BlockKind::Divider => {}
                BlockKind::Table(table) => {
                    for row in &table.rows {
                        for cell in &row.cells {
                            let claim = plain_text(&cell.content);
                            collect_spans(&cell.content, &claim, s);
                        }
                    }
                }
                _ => {
                    let content = b.inline_content();
                    let claim = plain_text(content);
                    collect_spans(content, &claim, s);
                }
            }
            if !b.children.is_empty() {
                walk(&b.children, sections);
            }
        }
    }

    walk(blocks, &mut sections);

    let mut out = Vec::new();
    for s in sections {
        for (at, mut stop) in s.stops {
            match at {
                StopAt::Span => {
                    if let Some(diag_id) = &s.diagram {
                        stop.stage = Some(TourStage {
                            block_id: diag_id.clone(),
                            unit: None,
                        });
                    } else if let Some(anchor) = &stop.anchor
                        && let Some((ex_id, _)) =
                            s.excerpts.iter().find(|(_, ex_a)| contains(ex_a, anchor))
                    {
                        stop.stage = Some(TourStage {
                            block_id: ex_id.clone(),
                            unit: None,
                        });
                    }
                }
                StopAt::Excerpt => {
                    if let Some(diag_id) = &s.diagram {
                        stop.stage = Some(TourStage {
                            block_id: diag_id.clone(),
                            unit: None,
                        });
                    }
                }
                StopAt::Unit => {}
            }
            out.push(stop);
        }
    }
    out
}

/// Registry id (and `pinned.by` / `tour.by`) of a unit: `unit:<blockId>:<unitId>`.
pub fn unit_by(block_id: &str, unit_id: &str) -> String {
    format!("unit:{block_id}:{unit_id}")
}

/// Restore focus to the element `by` names when closing the SidePane or Tour (M5/M6).
pub fn focus_by(doc_id: &str, by: &str, tx: &mut Tx) {
    if by.is_empty() {
        return;
    }
    let key = if by.starts_with("board:") {
        by.to_owned()
    } else {
        format!("board:{doc_id}:anchor:{by}")
    };
    tx.focus(key, true);
}
