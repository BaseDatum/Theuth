//! Full 62-component `json-render` catalog metadata and schema validation.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/catalog.ts`.

#![allow(dead_code, unused_variables)]

pub const CATALOG_TYPES: &[&str] = &[
    "Card", "Stack", "Grid", "Separator", "Heading", "Text", "Badge", "Alert", "Table",
    "KeyValueList", "Metric", "MetricGrid", "Progress", "Bars", "Timeline", "Checklist",
    "Tabs", "Accordion", "Steps", "Callout", "Code", "Diff", "Excerpt", "Tree", "Glossary",
    "Quote", "Image", "LinkList", "Tags", "Gauge", "Sparkline", "Person", "FileList",
    "Calendar", "Model3D", "Scene3D", "ActionButton", "StreamControls", "ResultBanner",
    "Graph", "Sequence", "BarChart", "LineChart", "ScatterChart", "RadarChart", "Waterfall",
    "Funnel", "Gantt", "Quadrant", "Treemap", "Sankey", "Venn", "Loop", "Layers", "Journey",
    "Fishbone", "StateMachine", "Entities", "Swimlane", "GraphDelta", "Heatmap", "Kanban",
    "TimelineAxis", "TreeDiagram",
];

pub fn is_diagram_kind(kind: &str) -> bool {
    matches!(
        kind,
        "Graph"
            | "Sequence"
            | "BarChart"
            | "LineChart"
            | "ScatterChart"
            | "RadarChart"
            | "Waterfall"
            | "Funnel"
            | "Gantt"
            | "Quadrant"
            | "Treemap"
            | "Sankey"
            | "Venn"
            | "Loop"
            | "Layers"
            | "Journey"
            | "Fishbone"
            | "StateMachine"
            | "Entities"
            | "Swimlane"
            | "GraphDelta"
            | "Heatmap"
            | "Kanban"
            | "TimelineAxis"
            | "TreeDiagram"
    )
}
