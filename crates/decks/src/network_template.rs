//! Built-in `network` Deck template (design 251 §3.4, Part C FC5, lane `L5-network-deck`).
//!
//! Frozen contract: lane `L5-network-deck` owns this file and replaces every `todo!()` body while
//! keeping all public items and signatures unchanged.

use document::Principal;
use serde_json::Value;

use crate::mesh::DeckSourceEvent;
use crate::model::{DeckDetail, DeclaredAction};
use crate::owner::DeckSupervisor;

/// Template slug accepted by `deck_create(template="network")`.
pub const NETWORK_TEMPLATE_ID: &str = "network";

/// Mandatory DB-IP attribution string shown in the map and geo sections (251 A1.3).
pub const DBIP_ATTRIBUTION: &str = "IP geolocation by DB-IP.com";

/// Embedded Natural Earth 110m Admin-0 Countries TopoJSON (public domain, no CDN).
pub const WORLD_TOPOJSON: &str = include_str!("../../../assets/netmon/world-110m.topo.json");

/// Strict-CSP HTML world-map section template (`/*__WORLD_TOPOJSON__*/` is substituted at build/call time).
pub const WORLD_MAP_HTML_TEMPLATE: &str = include_str!("../../../assets/netmon/world-map.html");

/// Render the self-contained strict-CSP world-map HTML section with embedded Natural Earth 110m TopoJSON.
#[must_use]
pub fn network_world_map_html() -> String {
    todo!("lane L5-network-deck")
}

/// All 6 declared interactive actions for the `network` Deck template:
/// `start_capture`, `stop_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh`.
#[must_use]
pub fn network_declared_actions() -> Vec<DeclaredAction> {
    todo!("lane L5-network-deck")
}

/// Portable Monty script for the `network` Deck template (hybrid 5 s cadence, queries `net_*` tools
/// across local + configured mesh engines and merges registered mesh source snapshots).
#[must_use]
pub fn network_script(_deck_id: &str, _deck_title: &str) -> String {
    todo!("lane L5-network-deck")
}

/// Create a complete `network` Deck with the 7 §3.4 sections (Overview MetricGrid, Bandwidth AreaChart,
/// World Map strict-CSP HTML, Traffic Flows Sankey, Active Connections Table, DNS & Findings, Controls & Mesh Sources)
/// and a `pending_review` portable Monty script.
pub async fn create_network_deck(
    _sup: &mut DeckSupervisor,
    _title: Option<String>,
    _description: Option<String>,
    _by: Principal,
) -> Result<DeckDetail, String> {
    todo!("lane L5-network-deck")
}

/// Build a canonical [`DeckSourceEvent`] carrying one remote engine's network snapshot for ingest
/// into a multi-engine `network` Deck via `deck_source_ingest`.
#[must_use]
pub fn network_mesh_source_event(
    _deck_id: &str,
    _source_id: &str,
    _epoch: &str,
    _seq: u64,
    _engine_label: &str,
    _snapshot: Value,
) -> DeckSourceEvent {
    todo!("lane L5-network-deck")
}
