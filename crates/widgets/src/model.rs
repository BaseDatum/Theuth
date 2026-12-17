//! Shared contract types for agent-made declarative widgets (T-820).
//!
//! All three lanes (`widgets-engine`, `widgets-ios`, `widgets-relay`) code against
//! [`WidgetSpec`], [`Node`], and [`WidgetSnapshot`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default minimum refresh/push interval in seconds (15 minutes).
pub const DEFAULT_MIN_INTERVAL_SECS: u64 = 900;

/// Minimum allowed `refresh.min_interval_secs` (1 minute).
pub const MIN_ALLOWED_INTERVAL_SECS: u64 = 60;

/// Maximum allowed `refresh.min_interval_secs` (24 hours).
pub const MAX_ALLOWED_INTERVAL_SECS: u64 = 86_400;

/// Overall daily push budget per widget (Apple WidgetKit allows ~40–70/day).
pub const DAILY_PUSH_BUDGET: u32 = 60;

/// Supported iOS / iPadOS WidgetKit size families.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum WidgetFamily {
    Small,
    Medium,
    Large,
    ExtraLarge,
    AccessoryCircular,
    AccessoryRectangular,
    AccessoryInline,
}

impl WidgetFamily {
    /// Canonical lowercase/camelCase name as used on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
            Self::ExtraLarge => "extraLarge",
            Self::AccessoryCircular => "accessoryCircular",
            Self::AccessoryRectangular => "accessoryRectangular",
            Self::AccessoryInline => "accessoryInline",
        }
    }

    /// Reference logical pixel dimensions `(width, height)` for offscreen web previews.
    #[must_use]
    pub const fn preview_size(self) -> (u32, u32) {
        match self {
            Self::Small => (170, 170),
            Self::Medium => (364, 170),
            Self::Large => (364, 382),
            Self::ExtraLarge => (715, 382),
            Self::AccessoryCircular => (76, 76),
            Self::AccessoryRectangular => (172, 76),
            Self::AccessoryInline => (220, 28),
        }
    }
}

/// Stack layout direction (`"v"` vertical, `"h"` horizontal).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StackDir {
    V,
    H,
}

/// Cross-axis alignment inside a [`Node::Stack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StackAlign {
    Leading,
    Center,
    Trailing,
}

/// Typography style for [`Node::Text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TextStyle {
    Title,
    Headline,
    Body,
    Caption,
    Mono,
}

/// Semantic color tone shared by Text, Symbol, and List items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Tone {
    Default,
    Muted,
    Accent,
    Success,
    Warning,
    Danger,
}

/// Optional trend direction for [`Node::Metric`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Trend {
    Up,
    Down,
    Flat,
}

/// SwiftUI `Text(date, style:)` formatting mode for [`Node::Date`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DateStyle {
    Relative,
    Time,
    Date,
}

/// Numeric value in a [`Node::Gauge`] — either a literal number or a `"{{path}}"` binding
/// resolved to a concrete `Number` in [`WidgetSnapshot`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NumberOrBind {
    Number(f64),
    Bind(String),
}

/// Series of values in a [`Node::Sparkline`] — either literal numbers or a `"{{path}}"` binding
/// resolving to a JSON array of numbers in [`WidgetSnapshot`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ValuesOrBind {
    Values(Vec<f64>),
    Bind(String),
}

/// One row inside [`Node::List`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListItem {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<Tone>,
}

/// Items inside [`Node::List`] — either explicit rows or a `"{{path}}"` binding
/// resolving to an array of `{title, detail?, tone?}` items in [`WidgetSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ItemsOrBind {
    Items(Vec<ListItem>),
    Bind(String),
}

/// Interactive button intent inside [`Node::Button`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ButtonIntent {
    /// Open a `theuth://` or `https://` URL.
    OpenUrl { url: String },
    /// Trigger a declared action on a bound Deck via `deck_interact`.
    DeckAction {
        deck: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Value>,
    },
}

/// Closed declarative UI node vocabulary (App Store Guideline 2.5.2 safe: pure data, no code).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum Node {
    Stack {
        dir: StackDir,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<StackAlign>,
        #[serde(default)]
        children: Vec<Node>,
    },
    Text {
        text: String,
        style: TextStyle,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<u32>,
    },
    Metric {
        label: String,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delta: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trend: Option<Trend>,
    },
    Gauge {
        value: NumberOrBind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Sparkline {
        values: ValuesOrBind,
    },
    List {
        items: ItemsOrBind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u32>,
    },
    Symbol {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
    },
    Spacer {},
    Divider {},
    Button {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        symbol: Option<String>,
        intent: ButtonIntent,
    },
    /// Rendered natively with SwiftUI `Text(date, style:)` so countdowns/clocks tick without refresh.
    Date {
        date: String,
        style: DateStyle,
    },
}

/// Data binding for a [`WidgetSpec`]: either a live Deck frame slice or static JSON data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum WidgetDataSource {
    Deck {
        /// Deck identifier (e.g. `"theuth-ci"` or `"dk_..."`).
        deck: String,
        /// Optional dot path inside the deck frame (empty/omitted = whole frame).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    Static {
        #[serde(rename = "static")]
        value: Value,
    },
}

impl WidgetDataSource {
    /// Returns the bound deck ID if this data source is deck-bound.
    #[must_use]
    pub fn deck_id(&self) -> Option<&str> {
        match self {
            Self::Deck { deck, .. } => Some(deck.as_str()),
            Self::Static { .. } => None,
        }
    }
}

/// Refresh cadence and push rate-limit configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetRefresh {
    #[serde(default = "default_min_interval_secs")]
    pub min_interval_secs: u64,
}

const fn default_min_interval_secs() -> u64 {
    DEFAULT_MIN_INTERVAL_SECS
}

impl Default for WidgetRefresh {
    fn default() -> Self {
        Self {
            min_interval_secs: DEFAULT_MIN_INTERVAL_SECS,
        }
    }
}

/// Whole-widget tap target (`widgetURL`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetTap {
    #[serde(default)]
    pub open: Option<String>,
}

/// Declarative widget specification stored by the engine and synced across the mesh.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetSpec {
    /// Stable identifier of the form `"w_<26-char Crockford Base32 ULID>"`.
    pub id: String,
    /// User-visible widget name shown in the iOS Edit Widget picker and desktop UI.
    pub name: String,
    /// Monotonic revision counter (1 on create, +1 on every update).
    pub rev: u64,
    /// Supported WidgetKit size families.
    pub families: Vec<WidgetFamily>,
    /// Root declarative layout tree.
    pub layout: Node,
    /// Live Deck binding, static JSON payload, or `None`.
    #[serde(default)]
    pub data: Option<WidgetDataSource>,
    /// Refresh cadence and push rate limiting.
    #[serde(default)]
    pub refresh: WidgetRefresh,
    /// Optional deep link opened when tapping the widget background.
    #[serde(default)]
    pub tap: Option<WidgetTap>,
    /// Session ID that authored this widget.
    #[serde(default)]
    pub created_by: String,
    /// Last modification timestamp (Unix epoch milliseconds).
    pub updated_ms: u64,
}

/// Materialized widget snapshot sent to the relay mailbox and rendered by the phone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetSnapshot {
    pub widget_id: String,
    pub rev: u64,
    pub generated_ms: u64,
    pub layout: Node,
    pub data: Value,
    /// Unix epoch milliseconds after which the widget should indicate staleness.
    pub stale_after_ms: u64,
}

/// Summary combining a [`WidgetSpec`] (flattened at top level for direct `WidgetSpec` wire
/// compatibility with `ios-widgets.ts`) with local push/snapshot telemetry for UI and RPC lists.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetSummary {
    #[serde(flatten)]
    pub spec: WidgetSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_push_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_snapshot_ms: Option<u64>,
    pub pushes_today: u32,
    pub daily_budget: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<WidgetSnapshot>,
}

/// Wire event emitted whenever a widget is created, updated, deleted, or pushed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct WidgetChanged {
    pub widget_id: String,
    /// `"created"` | `"updated"` | `"deleted"` | `"pushed"` | `"synced"`
    pub action: String,
    pub rev: u64,
}

impl wire::WireEvent for WidgetChanged {
    const TOPIC: &'static str = "widgets.changed";
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Crockford Base32 alphabet for ULID encoding.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Generate a widget identifier of the form `"w_<26-char Crockford Base32 ULID>"`.
#[must_use]
pub fn generate_widget_id(now_ms: u64) -> String {
    let rand_bytes: [u8; 10] = rand::random();
    let mut raw = [0u8; 16];
    let ts = now_ms & 0xFFFF_FFFF_FFFF;
    raw[0] = ((ts >> 40) & 0xFF) as u8;
    raw[1] = ((ts >> 32) & 0xFF) as u8;
    raw[2] = ((ts >> 24) & 0xFF) as u8;
    raw[3] = ((ts >> 16) & 0xFF) as u8;
    raw[4] = ((ts >> 8) & 0xFF) as u8;
    raw[5] = (ts & 0xFF) as u8;
    raw[6..16].copy_from_slice(&rand_bytes);

    let mut val = u128::from_be_bytes(raw);
    let mut chars = [0u8; 26];
    for i in (0..26).rev() {
        chars[i] = CROCKFORD[(val & 0x1F) as usize];
        val >>= 5;
    }
    let mut out = String::with_capacity(28);
    out.push_str("w_");
    out.push_str(std::str::from_utf8(&chars).expect("Crockford Base32 is ASCII"));
    out
}

/// Normalize a deck identifier from `theuth://decks/<id>`, `/decks/<id>`, or `deck:<id>`.
#[must_use]
pub fn clean_deck_id(raw: &str) -> String {
    decks::tools::clean_deck_id(raw)
}
