//! Agent tools for authoring, managing, and previewing declarative iOS/Home Screen widgets:
//! `widget_create`, `widget_update`, `widget_list`, `widget_delete`, and `widget_preview`.

use std::fmt::Write as _;
use std::sync::Arc;

use kameo::actor::ActorRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tools::{RegisterPrompt, RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::actor::{
    CreateWidgetMsg, DeleteWidgetMsg, ListWidgetsMsg, PreviewWidgetMsg, UpdateWidgetMsg,
    WidgetsActor,
};
use crate::model::{WidgetDataSource, WidgetFamily, WidgetRefresh, WidgetTap};
use crate::render::Appearance;

const PROMPT_REMINDER: &str = "\
Widgets are declarative iOS/iPadOS Home Screen & Lock Screen widgets synced across the user's mesh \
and rendered natively with SwiftUI (no downloaded code). Use `widget_create`, `widget_update`, \
`widget_list`, `widget_delete`, and `widget_preview`. \
Closed Node set (tagged with `\"type\"`): `Stack` (`dir`: `\"v\"|\"h\"`, `gap?`, `align?`, `children`), \
`Text` (`text`, `style`: `\"title\"|\"headline\"|\"body\"|\"caption\"|\"mono\"`, `tone?`, `lines?`), \
`Metric` (`label`, `value`, `delta?`, `trend?`), `Gauge` (`value`, `min?`, `max?`, `label?`), \
`Sparkline` (`values`), `List` (`items`: `[{title, detail?, tone?}]`, `max?`), `Symbol` (`name` SF Symbol, `tone?`), \
`Spacer`, `Divider`, `Button` (`label`, `symbol?`, `intent`: `open_url` or `deck_action`), \
`Date` (`date` RFC3339, `style`: `\"relative\"|\"time\"|\"date\"` — ticks live without refresh). \
Any string field may use `{{path}}` or `{{path|default}}` bound to `data` (`{\"deck\": \"<id>\", \"key?\": \"<dot path>\"}` \
for live Deck frames, or `{\"static\": {...}}`). Call `widget_preview` after creating or updating a widget to visually verify it.";

#[derive(Clone)]
struct WidgetsTools {
    actor: ActorRef<WidgetsActor>,
}

/// Register all widget agent tools and system prompt reminder on `ToolRegistry`.
pub async fn register(reg: &ActorRef<ToolRegistry>, actor: ActorRef<WidgetsActor>) {
    let t = WidgetsTools { actor };
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "widgets",
            text: PROMPT_REMINDER.into(),
        })
        .await;
    let tools: Vec<tools::DynTool> = vec![
        Arc::new(WidgetCreateTool(t.clone())),
        Arc::new(WidgetUpdateTool(t.clone())),
        Arc::new(WidgetListTool(t.clone())),
        Arc::new(WidgetDeleteTool(t.clone())),
        Arc::new(WidgetPreviewTool(t)),
    ];
    for tool in tools {
        let _ = reg.ask(RegisterTool(tool)).await;
    }
}

fn structured<T: Serialize>(text: String, data: &T) -> ToolOutput {
    ToolOutput {
        structured: serde_json::to_value(data).ok(),
        ..ToolOutput::ok(text)
    }
}

// ---------------------------------------------------------------------------
// widget_create
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WidgetCreateArgs {
    /// Display name shown in the iOS Edit Widget picker and desktop Settings › Widgets (e.g. `"Next meeting"`).
    pub name: String,
    /// Supported WidgetKit size families (`"small"`, `"medium"`, `"large"`, `"extraLarge"`,
    /// `"accessoryCircular"`, `"accessoryRectangular"`, `"accessoryInline"`).
    pub families: Vec<WidgetFamily>,
    /// Root declarative `Node` JSON object (closed set tagged by `"type"`: `Stack`, `Text`,
    /// `Metric`, `Gauge`, `Sparkline`, `List`, `Symbol`, `Spacer`, `Divider`, `Button`, `Date`).
    /// Any string field may contain `"{{path}}"` templates resolved against `data`.
    pub layout: Value,
    /// Data source: `{"deck": "<deck id>", "key": "<optional dot path>"}` for live Deck frame
    /// updates, `{"static": {...}}` for static JSON data, or `null`.
    #[serde(default)]
    pub data: Option<WidgetDataSource>,
    /// Refresh cadence (`{"min_interval_secs": 900}`, min 60s, max 86400s). Defaults to 900s (15 min).
    #[serde(default)]
    pub refresh: Option<WidgetRefresh>,
    /// Optional deep link opened on widget tap (`{"open": "theuth://decks/<id>"}` or `"theuth://c/<session>"`).
    #[serde(default)]
    pub tap: Option<WidgetTap>,
}

struct WidgetCreateTool(WidgetsTools);

#[async_trait::async_trait]
impl Tool for WidgetCreateTool {
    const NAME: &'static str = "widget_create";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "widget";
    type Args = WidgetCreateArgs;

    fn description(&self) -> String {
        "Create a declarative iOS/iPadOS Home Screen or Lock Screen widget synced across the mesh. \
Use this when the user asks to make a widget (e.g. 'make me a widget with my next meeting', \
'build a CI health widget from my deck', or 'show a countdown widget'). \
Bind live data to a Deck (`data: {\"deck\": \"<id>\", \"key\": \"summary\"}`) or pass `data: {\"static\": {...}}`. \
Layout must use the closed Node set (`Stack`, `Text`, `Metric`, `Gauge`, `Sparkline`, `List`, `Symbol`, `Spacer`, `Divider`, `Button`, `Date`). \
Use `Date` (`style: \"relative\"|\"time\"|\"date\"`) for live ticking countdowns/times and `Button` (`kind: \"open_url\"` or `\"deck_action\"`) for interactive actions. \
Follow up with `widget_preview` to inspect the rendered PNG.".into()
    }

    async fn call(&self, a: WidgetCreateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let summary = self
            .0
            .actor
            .ask(CreateWidgetMsg {
                name: a.name,
                families: a.families,
                layout: a.layout,
                data: a.data,
                refresh: a.refresh,
                tap: a.tap,
                created_by: cx.session.0.to_string(),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let families = summary
            .spec
            .families
            .iter()
            .map(|f| f.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let source_desc = match &summary.spec.data {
            Some(WidgetDataSource::Deck { deck, key }) => match key {
                Some(k) => format!("deck `{deck}` (key `{k}`)"),
                None => format!("deck `{deck}`"),
            },
            Some(WidgetDataSource::Static { .. }) => "static data".into(),
            None => "no data binding".into(),
        };
        let text = format!(
            "Created widget `{}` ({}) — rev {}, families [{}], {}. \
Call `widget_preview(id=\"{}\")` to inspect its rendered PNG. \
On iOS, add the theuth Widget to your Home Screen, tap Edit Widget, and pick \"{}\".",
            summary.spec.name,
            summary.spec.id,
            summary.spec.rev,
            families,
            source_desc,
            summary.spec.id,
            summary.spec.name
        );
        Ok(structured(text, &summary))
    }
}

// ---------------------------------------------------------------------------
// widget_update
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WidgetUpdateArgs {
    /// Widget identifier (`"w_<ulid>"`).
    pub id: String,
    /// New display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Replace supported size families.
    #[serde(default)]
    pub families: Option<Vec<WidgetFamily>>,
    /// Replace declarative `Node` layout tree (validated against the closed Node set).
    #[serde(default)]
    pub layout: Option<Value>,
    /// Replace data source (`{"deck": ..., "key": ...}` or `{"static": ...}`).
    #[serde(default)]
    pub data: Option<WidgetDataSource>,
    /// When true, clears the widget's data binding to `null`.
    #[serde(default)]
    pub clear_data: Option<bool>,
    /// Update refresh cadence (`{"min_interval_secs": ...}`).
    #[serde(default)]
    pub refresh: Option<WidgetRefresh>,
    /// Update tap target (`{"open": "..."}`).
    #[serde(default)]
    pub tap: Option<WidgetTap>,
    /// When true, clears the tap target to `null`.
    #[serde(default)]
    pub clear_tap: Option<bool>,
}

struct WidgetUpdateTool(WidgetsTools);

#[async_trait::async_trait]
impl Tool for WidgetUpdateTool {
    const NAME: &'static str = "widget_update";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "widget";
    type Args = WidgetUpdateArgs;

    fn description(&self) -> String {
        "Update an existing widget's name, families, declarative layout, data binding, refresh cadence, or tap target. \
Validates against the closed Node set, bumps `rev`, rebuilds the snapshot, and triggers a mesh sync + relay push.".into()
    }

    async fn call(&self, a: WidgetUpdateArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let data_patch = if a.clear_data == Some(true) {
            if a.data.is_some() {
                anyhow::bail!("cannot set both `data` and `clear_data=true`");
            }
            Some(None)
        } else {
            a.data.map(Some)
        };
        let tap_patch = if a.clear_tap == Some(true) {
            if a.tap.is_some() {
                anyhow::bail!("cannot set both `tap` and `clear_tap=true`");
            }
            Some(None)
        } else {
            a.tap.map(Some)
        };
        let summary = self
            .0
            .actor
            .ask(UpdateWidgetMsg {
                id: a.id,
                name: a.name,
                families: a.families,
                layout: a.layout,
                data: data_patch,
                refresh: a.refresh,
                tap: tap_patch,
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = format!(
            "Updated widget `{}` ({}) to rev {}. Call `widget_preview(id=\"{}\")` to verify the updated layout.",
            summary.spec.name, summary.spec.id, summary.spec.rev, summary.spec.id
        );
        Ok(structured(text, &summary))
    }
}

// ---------------------------------------------------------------------------
// widget_list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct WidgetListArgs {}

struct WidgetListTool(WidgetsTools);

#[async_trait::async_trait]
impl Tool for WidgetListTool {
    const NAME: &'static str = "widget_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    type Args = WidgetListArgs;

    fn description(&self) -> String {
        "List all agent-made widgets with their id, name, rev, families, bound deck/data source, last push time, and daily push budget usage.".into()
    }

    async fn call(&self, _a: WidgetListArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let items = self
            .0
            .actor
            .ask(ListWidgetsMsg)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = if items.is_empty() {
            "No widgets yet. Use `widget_create` to build a Home Screen or Lock Screen widget."
                .into()
        } else {
            let mut out = String::new();
            for item in &items {
                let fams = item
                    .spec
                    .families
                    .iter()
                    .map(|f| f.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                let binding = match &item.spec.data {
                    Some(WidgetDataSource::Deck { deck, key }) => match key {
                        Some(k) => format!("deck={deck}.{k}"),
                        None => format!("deck={deck}"),
                    },
                    Some(WidgetDataSource::Static { .. }) => "static".into(),
                    None => "none".into(),
                };
                let _ = writeln!(
                    out,
                    "- {} ({}) — rev {}, families=[{}], {}, pushes={}/{}",
                    item.spec.name,
                    item.spec.id,
                    item.spec.rev,
                    fams,
                    binding,
                    item.pushes_today,
                    item.daily_budget
                );
            }
            out.trim_end().to_owned()
        };
        Ok(structured(text, &items))
    }
}

// ---------------------------------------------------------------------------
// widget_delete
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WidgetDeleteArgs {
    /// Widget identifier (`"w_<ulid>"`) to delete.
    pub id: String,
}

struct WidgetDeleteTool(WidgetsTools);

#[async_trait::async_trait]
impl Tool for WidgetDeleteTool {
    const NAME: &'static str = "widget_delete";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "deleted";
    type Args = WidgetDeleteArgs;

    fn description(&self) -> String {
        "Delete an agent-made widget by id (propagates deletion across the mesh and stops deck frame watching).".into()
    }

    async fn call(&self, a: WidgetDeleteArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deleted = self
            .0
            .actor
            .ask(DeleteWidgetMsg { id: a.id.clone() })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = if deleted {
            format!("Deleted widget `{}`.", a.id)
        } else {
            format!("Widget `{}` was not found.", a.id)
        };
        Ok(structured(
            text,
            &serde_json::json!({ "id": a.id, "deleted": deleted }),
        ))
    }
}

// ---------------------------------------------------------------------------
// widget_preview
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WidgetPreviewArgs {
    /// Widget identifier (`"w_<ulid>"`) to render.
    pub id: String,
    /// Size family to preview (defaults to the first family listed in the widget's spec).
    #[serde(default)]
    pub family: Option<WidgetFamily>,
    /// Appearance override (`"dark"` or `"light"`); omitted uses the connected client's current theme.
    #[serde(default)]
    pub appearance: Option<Appearance>,
}

struct WidgetPreviewTool(WidgetsTools);

#[async_trait::async_trait]
impl Tool for WidgetPreviewTool {
    const NAME: &'static str = "widget_preview";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "preview";
    type Args = WidgetPreviewArgs;

    fn description(&self) -> String {
        "Render a widget's live resolved snapshot to a PNG image via the connected desktop/web renderer \
so you can inspect its typography, spacing, data bindings, and contrast before finishing. \
Returns the PNG attached as an image along with the materialized WidgetSnapshot JSON.".into()
    }

    async fn call(&self, a: WidgetPreviewArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let out = self
            .0
            .actor
            .ask(PreviewWidgetMsg {
                id: a.id,
                family: a.family,
                appearance: a.appearance,
                session: cx.session,
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        let mut content = if out.no_renderer {
            format!(
                "Widget `{}` ({}, rev {}, family `{}`) snapshot materialized, but no desktop/web renderer is connected to capture a PNG ({}).",
                out.result.name,
                out.result.widget_id,
                out.result.rev,
                out.result.family.as_str(),
                crate::render::NO_RENDERER_MSG
            )
        } else {
            format!(
                "Rendered widget `{}` ({}, rev {}, family `{}` at {}x{}px){}.",
                out.result.name,
                out.result.widget_id,
                out.result.rev,
                out.result.family.as_str(),
                out.result.width,
                out.result.height,
                if out.result.errors.is_empty() {
                    String::new()
                } else {
                    format!(" with {} warning(s)", out.result.errors.len())
                }
            )
        };
        for err in &out.result.errors {
            let _ = write!(content, "\n- {err}");
        }

        let files = out.image_path.into_iter().collect();
        Ok(ToolOutput {
            content,
            is_error: false,
            structured: serde_json::to_value(&out.result).ok(),
            files,
        })
    }
}
