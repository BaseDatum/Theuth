//! Built-in `network` Deck template (design 251 §3.4, Part C FC5, lane `L5-network-deck`).
//!
//! Creates a live collaborative network monitoring Deck with:
//! - 7 sections per §3.4 & FC5:
//!   1. `Overview` (`json_render`, 12 cols, `data_key: "overview"`) — `MetricGrid` (6 metrics) + engines summary
//!   2. `Bandwidth` (`json_render`, 12 cols, height 320, `data_key: "bandwidth"`) — area `LineChart` stacked by top 5 processes
//!   3. `World Map` (`html`, 7 cols, height 420, `data_key: "geo"`) — strict-CSP offline Natural Earth 110m TopoJSON SVG map + arcs + DB-IP attribution
//!   4. `Traffic Flows` (`json_render`, 5 cols, height 420, `data_key: "flows"`) — `Sankey` (`app → host → country`) + DB-IP attribution
//!   5. `Active Connections` (`json_render`, 12 cols, `data_key: "connections"`) — `Table` + DB-IP attribution
//!   6. `DNS & Findings` (`json_render`, 12 cols, `data_key: "dns"`) — DNS log `Table` + findings `Timeline`
//!   7. `Controls & Mesh Sources` (`openui`, 12 cols, `data_key: "controls"`) — static-valid OpenUI Lang summary
//! - Review-gated portable Monty script (`pending_review`, `ScriptMode::Hybrid`, 5 s cadence) polling
//!   `net_status`, `net_usage`, `net_connections`, `net_dns`, and handling all 6 declared actions
//!   (`start_capture`, `stop_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh`),
//!   with multi-engine mesh querying (`engine=` arg) and ingested `DeckSourceEvent` snapshot merging.

use std::collections::BTreeMap;

use document::Principal;
use document::deck::{CreateDeck, DeckOp, DeckScriptRef, SectionKind};
use serde_json::{Value, json};

use crate::mesh::{
    DeckSourceEvent, MAX_SOURCE_METRIC_KEY_BYTES, MAX_SOURCE_METRICS, SourceEventKind,
};
use crate::model::{DeckDetail, DeclaredAction, ScriptMode};
use crate::owner::DeckSupervisor;

/// Template slug accepted by `deck_create(template="network")`.
pub const NETWORK_TEMPLATE_ID: &str = "network";

/// Mandatory DB-IP attribution string shown in the map and geo sections (251 A1.3).
pub const DBIP_ATTRIBUTION: &str = "IP geolocation by DB-IP.com";

/// Embedded Natural Earth 110m Admin-0 Countries TopoJSON (public domain, no CDN).
pub const WORLD_TOPOJSON: &str = include_str!("../../../assets/netmon/world-110m.topo.json");

/// Strict-CSP HTML world-map section template (`/*__WORLD_TOPOJSON__*/` is substituted at build/call time).
pub const WORLD_MAP_HTML_TEMPLATE: &str = include_str!("../../../assets/netmon/world-map.html");

/// Canonical schema identifier for `network_mesh_source_event` payloads.
pub const NETWORK_MESH_SNAPSHOT_SCHEMA: &str = "netmon.engine_snapshot.v1";

const DEFAULT_NETWORK_TITLE: &str = "Network monitor";
const DEFAULT_NETWORK_DESCRIPTION: &str =
    "Live network traffic, world map, DNS findings, and multi-engine mesh overview.";

/// Section 7: Controls & Mesh Sources (`openui`, 12 cols, bound to `controls`).
/// Uses only `deck_data` and `deck_status` so static OpenUI checks pass cleanly before approval.
const NETWORK_CONTROLS_OPENUI: &str = "\
live = Query(\"deck_data\", {}, {})
st = Query(\"deck_status\", {}, {})
root = Card([TextContent(\"Control live capture, window (1m–24h), grouping, pause, and mesh engines using the declared actions (start_capture, stop_capture, set_window, set_group_by, set_engines, pause_refresh) or register remote Deck mesh sources.\")])";

/// Render the self-contained strict-CSP world-map HTML section with embedded Natural Earth 110m TopoJSON.
#[must_use]
pub fn network_world_map_html() -> String {
    let topo = WORLD_TOPOJSON.trim();
    let replaced = WORLD_MAP_HTML_TEMPLATE.replace("/*__WORLD_TOPOJSON__*/null", topo);
    if replaced.contains("/*__WORLD_TOPOJSON__*/") {
        replaced.replace("/*__WORLD_TOPOJSON__*/", topo)
    } else {
        replaced
    }
}

/// Section 1 (`Overview`): `Card` with 6-item `MetricGrid` and engines summary `Text`.
fn overview_surface_json() -> String {
    serde_json::to_string_pretty(&json!({
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": { "title": "Overview" },
                "children": ["metrics", "engines"]
            },
            "metrics": {
                "type": "MetricGrid",
                "props": {
                    "items": [
                        { "label": "Down", "value": "0 B/s" },
                        { "label": "Up", "value": "0 B/s" },
                        { "label": "Connections", "value": "0" },
                        { "label": "Processes", "value": "0" },
                        { "label": "Findings today", "value": "0" },
                        { "label": "Capture", "value": "idle" }
                    ]
                }
            },
            "engines": {
                "type": "Text",
                "props": {
                    "text": "Engines: local · Window: 5m · Approve & start script for live telemetry.",
                    "variant": "muted"
                }
            }
        }
    }))
    .expect("valid network overview json-render spec")
}

/// Section 2 (`Bandwidth`): `Card` with area `LineChart` stacked by top 5 processes.
fn bandwidth_surface_json() -> String {
    serde_json::to_string_pretty(&json!({
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": { "title": "Bandwidth" },
                "children": ["chart"]
            },
            "chart": {
                "type": "LineChart",
                "props": {
                    "title": "Top 5 processes",
                    "unit": "B/s",
                    "variant": "area",
                    "labels": [],
                    "series": []
                }
            }
        }
    }))
    .expect("valid network bandwidth json-render spec")
}

/// Section 4 (`Traffic Flows`): `Card` with `Sankey` (`app → host → country`) and DB-IP attribution.
fn flows_surface_json() -> String {
    serde_json::to_string_pretty(&json!({
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": { "title": "Traffic Flows" },
                "children": ["sankey", "attribution"]
            },
            "sankey": {
                "type": "Sankey",
                "props": {
                    "title": "app → host → country",
                    "unit": "B",
                    "nodes": [],
                    "flows": []
                }
            },
            "attribution": {
                "type": "Text",
                "props": {
                    "text": DBIP_ATTRIBUTION,
                    "variant": "muted"
                }
            }
        }
    }))
    .expect("valid network flows json-render spec")
}

/// Section 5 (`Active Connections`): `Card` with connections `Table` and DB-IP attribution.
fn connections_surface_json() -> String {
    serde_json::to_string_pretty(&json!({
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": { "title": "Active Connections" },
                "children": ["table", "attribution"]
            },
            "table": {
                "type": "Table",
                "props": {
                    "columns": [
                        "engine",
                        "process",
                        "remote",
                        "country",
                        "asn",
                        "service",
                        "state",
                        "threats"
                    ],
                    "rows": []
                }
            },
            "attribution": {
                "type": "Text",
                "props": {
                    "text": DBIP_ATTRIBUTION,
                    "variant": "muted"
                }
            }
        }
    }))
    .expect("valid network connections json-render spec")
}

/// Section 6 (`DNS & Findings`): `Card` with DNS query `Table` and `Timeline` of findings.
fn dns_surface_json() -> String {
    serde_json::to_string_pretty(&json!({
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": { "title": "DNS & Findings" },
                "children": ["table", "findings"]
            },
            "table": {
                "type": "Table",
                "props": {
                    "columns": [
                        "engine",
                        "time",
                        "process",
                        "query",
                        "type",
                        "rcode",
                        "transport"
                    ],
                    "rows": []
                }
            },
            "findings": {
                "type": "Timeline",
                "props": {
                    "title": "DNS Findings",
                    "items": []
                }
            }
        }
    }))
    .expect("valid network dns json-render spec")
}

/// All 6 declared interactive actions for the `network` Deck template:
/// `start_capture`, `stop_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh`.
#[must_use]
pub fn network_declared_actions() -> Vec<DeclaredAction> {
    vec![
        DeclaredAction {
            name: "start_capture".into(),
            title: "Start capture".into(),
            description:
                "Start a live packet capture on the local or named mesh engine via net_capture."
                    .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "iface": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "filter": { "type": "string", "maxLength": 512 },
                    "duration": { "type": "string", "minLength": 2, "maxLength": 32 },
                    "want_pid": { "type": "boolean" },
                    "engine": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "stop_capture".into(),
            title: "Stop capture".into(),
            description:
                "Stop an active packet capture on the local or named mesh engine via net_capture."
                    .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "capture_id": { "type": "integer", "minimum": 1 },
                    "engine": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_window".into(),
            title: "Set window".into(),
            description: "Set the rolling aggregation window for bandwidth and DNS queries.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "window": {
                        "type": "string",
                        "enum": ["1m", "5m", "15m", "1h", "6h", "24h"]
                    }
                },
                "required": ["window"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_group_by".into(),
            title: "Set grouping".into(),
            description: "Set the primary usage grouping dimension.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "group_by": {
                        "type": "string",
                        "enum": ["process", "host", "domain", "country", "asn", "service", "interface"]
                    }
                },
                "required": ["group_by"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_engines".into(),
            title: "Set mesh engines".into(),
            description:
                "Select 1 to 16 mesh engine names or IDs (e.g. [\"local\", \"p50\"]) to aggregate."
                    .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "engines": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 16,
                        "items": { "type": "string", "minLength": 1, "maxLength": 128 }
                    }
                },
                "required": ["engines"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "pause_refresh".into(),
            title: "Pause refresh".into(),
            description: "Pause or resume periodic 5 s network telemetry polling.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "paused": { "type": "boolean" }
                },
                "required": ["paused"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
    ]
}

const NETWORK_SCRIPT_BODY: &str = r#####"# Network monitor deck — Portable Monty Deck Script (design doc 251 §3.4 & Part C FC5)
# Polls net_status, net_usage, net_connections, net_dns across local + configured mesh engines
# and merges ingested mesh DeckSourceEvent snapshots (`netmon.engine_snapshot.v1`).

import datetime
import time

DBIP_ATTRIBUTION: str = "IP geolocation by DB-IP.com"
MESH_SNAPSHOT_SCHEMA: str = "netmon.engine_snapshot.v1"
VALID_WINDOWS = ("1m", "5m", "15m", "1h", "6h", "24h")
VALID_GROUP_BY = ("process", "host", "domain", "country", "asn", "service", "interface")
MAX_CHART_LABELS: int = 60
MAX_TOP_PROCESSES: int = 5
MAX_SANKEY_NODES: int = 24
MAX_SANKEY_FLOWS: int = 48
MAX_CONN_ROWS: int = 200
MAX_DNS_ROWS: int = 200

config: dict = {
    "window": "5m",
    "group_by": "process",
    "engines": ["local"],
    "paused": False,
    "interval_secs": 5.0,
    "active_captures": {},
}

bw_labels: list[str] = []
bw_series_map: dict = {}
mesh_snapshots: dict = {}
last_frame: dict = {}


def _default_config() -> dict:
    return {
        "window": "5m",
        "group_by": "process",
        "engines": ["local"],
        "paused": False,
        "interval_secs": 5.0,
        "active_captures": {},
    }


def _hydrate_config(last_state) -> None:
    global config
    base = _default_config()
    if not isinstance(last_state, dict):
        config = base
        return
    win = last_state.get("window")
    if isinstance(win, str) and win in VALID_WINDOWS:
        base["window"] = win
    gb = last_state.get("group_by")
    if isinstance(gb, str) and gb in VALID_GROUP_BY:
        base["group_by"] = gb
    raw_engines = last_state.get("engines")
    if isinstance(raw_engines, list):
        cleaned: list[str] = []
        for item in raw_engines:
            if isinstance(item, str):
                s = item.strip()
                if s and s not in cleaned and len(cleaned) < 16:
                    cleaned.append(s)
        if cleaned:
            base["engines"] = cleaned
    if isinstance(last_state.get("paused"), bool):
        base["paused"] = last_state["paused"]
    iv = last_state.get("interval_secs")
    if isinstance(iv, (int, float)) and not isinstance(iv, bool):
        f = float(iv)
        if 1.0 <= f <= 60.0:
            base["interval_secs"] = f
    caps = last_state.get("active_captures")
    if isinstance(caps, dict):
        base["active_captures"] = dict(caps)
    config = base


def _now_label() -> str:
    dt = datetime.datetime.fromtimestamp(float(time.time()), datetime.timezone.utc)
    return dt.strftime("%H:%M:%S")


def _fmt_ts_ms(ms) -> str:
    if isinstance(ms, bool) or not isinstance(ms, (int, float)):
        return ""
    try:
        dt = datetime.datetime.fromtimestamp(float(ms) / 1000.0, datetime.timezone.utc)
        return dt.strftime("%H:%M:%S")
    except Exception:
        return str(ms)


def _fmt_bytes(n: float) -> str:
    v = float(n)
    if v < 0.0:
        v = 0.0
    units = ("B", "KB", "MB", "GB", "TB")
    idx = 0
    while v >= 1024.0 and idx < len(units) - 1:
        v = v / 1024.0
        idx = idx + 1
    if idx == 0 or v >= 100.0:
        return f"{int(round(v))} {units[idx]}"
    return f"{v:.1f} {units[idx]}"


def _fmt_rate(bps: float) -> str:
    return _fmt_bytes(bps) + "/s"


def _safe_float(val, default: float = 0.0) -> float:
    if isinstance(val, bool):
        return default
    if isinstance(val, (int, float)):
        f = float(val)
        if f == f:
            return f
    return default


def _safe_int(val, default: int = 0) -> int:
    if isinstance(val, bool):
        return default
    if isinstance(val, int):
        return val
    if isinstance(val, float):
        return int(val)
    return default


def _truncate_label(text: str, limit: int = 64) -> str:
    s = str(text or "").strip()
    if len(s) <= limit:
        return s
    return s[: limit - 1] + "…"


def _extract_mesh_source_snapshots() -> None:
    """Ingest any `netmon.engine_snapshot.v1` snapshots carried in `deck_last_snapshot()`."""
    global mesh_snapshots
    try:
        snap = deck_last_snapshot()
    except Exception:
        return
    if not isinstance(snap, dict):
        return
    if snap.get("schema") == MESH_SNAPSHOT_SCHEMA and isinstance(snap.get("snapshot"), dict):
        eng = str(snap.get("engine") or "mesh-source").strip() or "mesh-source"
        mesh_snapshots[eng] = snap["snapshot"]
    sources_map = snap.get("sources")
    if isinstance(sources_map, dict):
        for src_id, src_val in sources_map.items():
            if not isinstance(src_val, dict):
                continue
            payload = src_val.get("payload") if isinstance(src_val.get("payload"), dict) else src_val
            if isinstance(payload, dict) and payload.get("schema") == MESH_SNAPSHOT_SCHEMA:
                eng = str(payload.get("engine") or src_id).strip() or str(src_id)
                if isinstance(payload.get("snapshot"), dict):
                    mesh_snapshots[eng] = payload["snapshot"]


async def _poll_engine(eng: str, win: str, gb: str) -> dict:
    """Poll net_status, net_usage, net_connections, and net_dns for one engine safely."""
    out: dict = {
        "engine": eng,
        "online": False,
        "error": None,
        "status": None,
        "usage": None,
        "connections": None,
        "dns": None,
    }
    any_ok = False
    errors: list[str] = []

    try:
        st = await net_status() if eng == "local" else await net_status(engine=eng)
        if isinstance(st, dict):
            if st.get("available") is False:
                errors.append(str(st.get("reason") or "net_status unavailable"))
            else:
                out["status"] = st
                any_ok = True
    except Exception as exc:
        errors.append(f"status: {exc}")

    try:
        us = (
            await net_usage(window=win, group_by=gb, top=10)
            if eng == "local"
            else await net_usage(window=win, group_by=gb, top=10, engine=eng)
        )
        if isinstance(us, dict):
            if us.get("available") is False:
                errors.append(str(us.get("reason") or "net_usage unavailable"))
            else:
                out["usage"] = us
                any_ok = True
    except Exception as exc:
        errors.append(f"usage: {exc}")

    try:
        cn = (
            await net_connections(remote_only=True, resolve=True, limit=200)
            if eng == "local"
            else await net_connections(remote_only=True, resolve=True, limit=200, engine=eng)
        )
        if isinstance(cn, dict):
            if cn.get("available") is False:
                errors.append(str(cn.get("reason") or "net_connections unavailable"))
            else:
                out["connections"] = cn
                any_ok = True
    except Exception as exc:
        errors.append(f"connections: {exc}")

    try:
        dn = (
            await net_dns(window=win, include_answers=True, limit=100)
            if eng == "local"
            else await net_dns(window=win, include_answers=True, limit=100, engine=eng)
        )
        if isinstance(dn, dict):
            if dn.get("available") is False:
                errors.append(str(dn.get("reason") or "net_dns unavailable"))
            else:
                out["dns"] = dn
                any_ok = True
    except Exception as exc:
        errors.append(f"dns: {exc}")

    out["online"] = any_ok
    if errors and not any_ok:
        out["error"] = "; ".join(errors[:3])
    elif errors:
        out["error"] = "; ".join(errors[:2])
    return out


def _build_sankey(triples: dict) -> dict:
    """Build a bounded acyclic 3-stage Sankey (app -> host -> country)."""
    pairs: list = []
    for k, val in triples.items():
        if val > 0.0:
            pairs.append((val, k))
    pairs.sort(key=lambda item: item[0], reverse=True)

    app_ids: dict = {}
    host_ids: dict = {}
    cc_ids: dict = {}
    nodes: list[dict] = []
    edge_ah: dict = {}
    edge_hc: dict = {}

    for val, key in pairs:
        app_name, host_name, cc_name = key
        need = 0
        if app_name not in app_ids:
            need = need + 1
        if host_name not in host_ids:
            need = need + 1
        if cc_name not in cc_ids:
            need = need + 1
        if len(nodes) + need > MAX_SANKEY_NODES:
            continue
        if app_name not in app_ids:
            aid = f"a{len(app_ids)}"
            app_ids[app_name] = aid
            nodes.append({"id": aid, "label": _truncate_label(app_name, 48), "stage": 0})
        if host_name not in host_ids:
            hid = f"h{len(host_ids)}"
            host_ids[host_name] = hid
            nodes.append({"id": hid, "label": _truncate_label(host_name, 48), "stage": 1})
        if cc_name not in cc_ids:
            cid = f"c{len(cc_ids)}"
            cc_ids[cc_name] = cid
            nodes.append({"id": cid, "label": _truncate_label(cc_name, 16), "stage": 2})

        aid = app_ids[app_name]
        hid = host_ids[host_name]
        cid = cc_ids[cc_name]
        edge_ah[(aid, hid)] = edge_ah.get((aid, hid), 0.0) + val
        edge_hc[(hid, cid)] = edge_hc.get((hid, cid), 0.0) + val

    flows: list[dict] = []
    ah_items = [(v, k) for k, v in edge_ah.items() if v > 0.0]
    ah_items.sort(key=lambda item: item[0], reverse=True)
    hc_items = [(v, k) for k, v in edge_hc.items() if v > 0.0]
    hc_items.sort(key=lambda item: item[0], reverse=True)

    half = MAX_SANKEY_FLOWS // 2
    for v, (src, dst) in ah_items[:half]:
        if src != dst:
            flows.append({"from": src, "to": dst, "value": round(v, 2)})
    rem = MAX_SANKEY_FLOWS - len(flows)
    for v, (src, dst) in hc_items[:rem]:
        if src != dst:
            flows.append({"from": src, "to": dst, "value": round(v, 2)})

    return {
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": {"title": "Traffic Flows"},
                "children": ["sankey", "attribution"],
            },
            "sankey": {
                "type": "Sankey",
                "props": {
                    "title": "app → host → country",
                    "unit": "B",
                    "nodes": nodes,
                    "flows": flows,
                },
            },
            "attribution": {
                "type": "Text",
                "props": {"text": DBIP_ATTRIBUTION, "variant": "muted"},
            },
        },
    }


def _update_bandwidth_series(label: str, proc_rates: dict) -> dict:
    global bw_labels, bw_series_map
    bw_labels.append(label)
    if len(bw_labels) > MAX_CHART_LABELS:
        bw_labels = bw_labels[-MAX_CHART_LABELS:]

    ranked = [(v, k) for k, v in proc_rates.items() if v >= 0.0]
    ranked.sort(key=lambda item: item[0], reverse=True)
    top_names = [k for _, k in ranked[:MAX_TOP_PROCESSES]]

    active_names = set(top_names)
    for name in list(bw_series_map.keys()):
        if name not in active_names and len(bw_series_map) > MAX_TOP_PROCESSES * 2:
            bw_series_map.pop(name, None)

    target_len = len(bw_labels)
    for name in top_names:
        arr = bw_series_map.get(name)
        if arr is None:
            arr = [0.0] * (target_len - 1)
        arr.append(round(proc_rates.get(name, 0.0), 2))
        if len(arr) > MAX_CHART_LABELS:
            arr = arr[-MAX_CHART_LABELS:]
        while len(arr) < target_len:
            arr.insert(0, 0.0)
        bw_series_map[name] = arr

    for name, arr in bw_series_map.items():
        if name not in active_names:
            arr.append(0.0)
            if len(arr) > MAX_CHART_LABELS:
                arr = arr[-MAX_CHART_LABELS:]
            while len(arr) < target_len:
                arr.insert(0, 0.0)
            bw_series_map[name] = arr

    series_list: list[dict] = []
    for name in top_names:
        vals = bw_series_map.get(name, [0.0] * target_len)
        series_list.append({
            "name": _truncate_label(name, 32),
            "values": vals[-target_len:],
        })

    return {
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": {"title": "Bandwidth"},
                "children": ["chart"],
            },
            "chart": {
                "type": "LineChart",
                "props": {
                    "title": f"Top {MAX_TOP_PROCESSES} processes ({config['window']})",
                    "unit": "B/s",
                    "variant": "area",
                    "labels": list(bw_labels),
                    "series": series_list,
                },
            },
        },
    }


def _assemble_frame(polled: list[dict]) -> dict:
    total_down_bps = 0.0
    total_up_bps = 0.0
    total_conns = 0
    proc_set: set = set()
    total_findings = 0
    capture_states: list[str] = []

    proc_rates: dict = {}
    geo_dests: dict = {}
    sankey_triples: dict = {}
    conn_rows: list[list[str]] = []
    dns_rows: list[list[str]] = []
    finding_items: list[dict] = []
    engine_states: list[dict] = []
    online_engines: list[str] = []
    polled_names: set = set()

    for res in polled:
        eng = res["engine"]
        polled_names.add(eng)
        st = res.get("status")
        us = res.get("usage")
        cn = res.get("connections")
        dn = res.get("dns")

        if res.get("online"):
            online_engines.append(eng)

        helper_state = "unknown"
        if isinstance(st, dict):
            h = st.get("helper")
            if isinstance(h, str) and h:
                helper_state = h
        if eng in config.get("active_captures", {}):
            capture_states.append(f"{eng}:capturing")
        elif helper_state in ("running", "enabled"):
            capture_states.append(f"{eng}:ready")
        else:
            capture_states.append(f"{eng}:{helper_state}")

        engine_states.append({
            "engine": eng,
            "state": "online" if res.get("online") else "offline",
            "helper": helper_state,
            "error": res.get("error"),
        })

        # Usage & rates
        if isinstance(us, dict):
            cov = max(1.0, _safe_float(us.get("covered_secs"), _safe_float(us.get("window_secs"), 300.0)))
            tin = _safe_float(us.get("total_in"), 0.0)
            tout = _safe_float(us.get("total_out"), 0.0)
            total_down_bps = total_down_bps + (tin / cov)
            total_up_bps = total_up_bps + (tout / cov)
            urows = us.get("rows")
            if isinstance(urows, list):
                for urow in urows:
                    if not isinstance(urow, dict):
                        continue
                    key = str(urow.get("key") or "unknown")
                    rbps = _safe_float(urow.get("rate_bps"), 0.0)
                    if rbps <= 0.0:
                        rbps = (_safe_float(urow.get("bytes_in"), 0.0) + _safe_float(urow.get("bytes_out"), 0.0)) / cov
                    proc_rates[key] = proc_rates.get(key, 0.0) + rbps

        # Connections -> table, geo destinations, sankey triples
        if isinstance(cn, dict):
            rows = cn.get("rows")
            if isinstance(rows, list):
                total_conns = total_conns + _safe_int(cn.get("total"), len(rows))
                for row in rows:
                    if not isinstance(row, dict):
                        continue
                    proc = str(row.get("app") or row.get("process") or "unknown")
                    if proc and proc != "unknown":
                        proc_set.add(f"{eng}:{proc}")
                    remote = str(row.get("remote_host") or row.get("domain") or row.get("remote") or "unknown")
                    cc = str(row.get("country") or "").strip().upper()
                    asn_val = row.get("asn")
                    as_name = str(row.get("as_name") or "").strip()
                    asn_str = f"AS{asn_val} {as_name}".strip() if asn_val is not None else ""
                    svc = str(row.get("service") or "")
                    state = str(row.get("state") or row.get("proto") or "")
                    hits = row.get("threat_hits")
                    threat_flag = isinstance(hits, list) and len(hits) > 0
                    threat_str = ", ".join([str(h.get("list") or "hit") for h in hits if isinstance(h, dict)]) if threat_flag else ""

                    if len(conn_rows) < MAX_CONN_ROWS:
                        conn_rows.append([
                            eng,
                            proc,
                            remote,
                            cc or "—",
                            asn_str or "—",
                            svc or "—",
                            state or "—",
                            threat_str or "—",
                        ])

                    weight = _safe_float(row.get("bytes_in"), 0.0) + _safe_float(row.get("bytes_out"), 0.0)
                    flow_weight = weight if weight > 0.0 else 1024.0
                    if cc:
                        gkey = (eng, cc)
                        cur = geo_dests.get(gkey)
                        if cur is None:
                            geo_dests[gkey] = {
                                "country": cc,
                                "bytes": flow_weight,
                                "flows": 1,
                                "threat": threat_flag,
                                "engine": eng,
                            }
                        else:
                            cur["bytes"] = cur["bytes"] + flow_weight
                            cur["flows"] = cur["flows"] + 1
                            if threat_flag:
                                cur["threat"] = True

                    skey = (proc, remote, cc or "ZZ")
                    sankey_triples[skey] = sankey_triples.get(skey, 0.0) + flow_weight

        # DNS queries & findings
        if isinstance(dn, dict):
            queries = dn.get("queries")
            if isinstance(queries, list):
                for q in queries:
                    if not isinstance(q, dict):
                        continue
                    if len(dns_rows) >= MAX_DNS_ROWS:
                        break
                    pobj = q.get("process")
                    pname = str(pobj.get("name") or "") if isinstance(pobj, dict) else str(pobj or "")
                    qname = str(q.get("name") or "")
                    if not qname and q.get("name_hash"):
                        qname = "#" + str(q.get("name_hash"))
                    dns_rows.append([
                        eng,
                        _fmt_ts_ms(q.get("ts")),
                        pname or "—",
                        qname or "—",
                        str(q.get("qtype") or "—"),
                        str(q.get("rcode") or "—"),
                        str(q.get("transport") or "unknown"),
                    ])

            f_list = dn.get("findings")
            if isinstance(f_list, list):
                total_findings = total_findings + len(f_list)
                for f in f_list:
                    if not isinstance(f, dict):
                        continue
                    if len(finding_items) >= 40:
                        break
                    sev = str(f.get("severity") or "info")
                    kind = str(f.get("kind") or "finding")
                    reason = str(f.get("reason") or "")
                    finding_items.append({
                        "when": _fmt_ts_ms(f.get("last_seen") or f.get("first_seen")),
                        "title": f"[{eng}] {sev} · {kind}",
                        "detail": _truncate_label(reason, 160),
                        "state": "active" if sev in ("high", "medium") else "done",
                    })

    # Merge any ingested DeckSourceEvent mesh snapshots not already directly polled
    merged_mesh_sources: list[str] = []
    for m_eng, m_snap in mesh_snapshots.items():
        if m_eng in polled_names or not isinstance(m_snap, dict):
            continue
        merged_mesh_sources.append(m_eng)
        online_engines.append(m_eng)
        rates = m_snap.get("rates")
        if isinstance(rates, dict):
            total_down_bps = total_down_bps + _safe_float(rates.get("in_bps"), 0.0)
            total_up_bps = total_up_bps + _safe_float(rates.get("out_bps"), 0.0)
        total_findings = total_findings + _safe_int(m_snap.get("findings_count"), 0)
        total_conns = total_conns + _safe_int(m_snap.get("connections_count"), 0)
        top_procs = m_snap.get("top_processes")
        if isinstance(top_procs, list):
            for tp in top_procs:
                if isinstance(tp, dict) and tp.get("name"):
                    pname = str(tp["name"])
                    proc_set.add(f"{m_eng}:{pname}")
                    proc_rates[pname] = proc_rates.get(pname, 0.0) + _safe_float(tp.get("bps"), 0.0)
        countries = m_snap.get("countries")
        if isinstance(countries, list):
            for citem in countries:
                if not isinstance(citem, dict):
                    continue
                cc = str(citem.get("country") or "").strip().upper()
                if not cc:
                    continue
                gkey = (m_eng, cc)
                geo_dests[gkey] = {
                    "country": cc,
                    "bytes": _safe_float(citem.get("bytes"), 0.0),
                    "flows": _safe_int(citem.get("flows"), 1),
                    "threat": bool(citem.get("threat", False)),
                    "engine": m_eng,
                }
        cap_st = str(m_snap.get("capture_state") or "mesh")
        capture_states.append(f"{m_eng}:{cap_st}")
        engine_states.append({
            "engine": m_eng,
            "state": "mesh_source",
            "helper": cap_st,
            "error": None,
        })

    cap_summary = "capturing" if len(config.get("active_captures", {})) > 0 else (capture_states[0] if capture_states else "idle")
    eng_summary_parts = [f"{e['engine']} ({e['state']})" for e in engine_states]
    pause_tag = " · PAUSED" if config.get("paused") else ""
    overview_spec = {
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": {"title": "Overview"},
                "children": ["metrics", "engines"],
            },
            "metrics": {
                "type": "MetricGrid",
                "props": {
                    "items": [
                        {"label": "Down", "value": _fmt_rate(total_down_bps)},
                        {"label": "Up", "value": _fmt_rate(total_up_bps)},
                        {"label": "Connections", "value": str(total_conns)},
                        {"label": "Processes", "value": str(len(proc_set))},
                        {"label": "Findings today", "value": str(total_findings)},
                        {"label": "Capture", "value": cap_summary},
                    ]
                },
            },
            "engines": {
                "type": "Text",
                "props": {
                    "text": f"Engines: {', '.join(eng_summary_parts) or 'local'} · Window: {config['window']} · Group: {config['group_by']}{pause_tag}",
                    "variant": "muted",
                },
            },
        },
    }

    now_lbl = _now_label()
    bandwidth_spec = _update_bandwidth_series(now_lbl, proc_rates)
    flows_spec = _build_sankey(sankey_triples)

    connections_spec = {
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": {"title": "Active Connections"},
                "children": ["table", "attribution"],
            },
            "table": {
                "type": "Table",
                "props": {
                    "columns": ["engine", "process", "remote", "country", "asn", "service", "state", "threats"],
                    "rows": conn_rows,
                },
            },
            "attribution": {
                "type": "Text",
                "props": {"text": DBIP_ATTRIBUTION, "variant": "muted"},
            },
        },
    }

    dns_spec = {
        "root": "card",
        "elements": {
            "card": {
                "type": "Card",
                "props": {"title": "DNS & Findings"},
                "children": ["table", "findings"],
            },
            "table": {
                "type": "Table",
                "props": {
                    "columns": ["engine", "time", "process", "query", "type", "rcode", "transport"],
                    "rows": dns_rows,
                },
            },
            "findings": {
                "type": "Timeline",
                "props": {
                    "title": "DNS Findings",
                    "items": finding_items,
                },
            },
        },
    }

    geo_slice = {
        "origin": {
            "country": "US",
            "lon": -98.5,
            "lat": 39.8,
            "label": "This machine",
        },
        "destinations": list(geo_dests.values()),
        "engines": online_engines if online_engines else list(config["engines"]),
        "attribution": DBIP_ATTRIBUTION,
    }

    controls_slice = {
        "window": config["window"],
        "group_by": config["group_by"],
        "paused": config["paused"],
        "interval_secs": config["interval_secs"],
        "engines": list(config["engines"]),
        "engine_states": engine_states,
        "mesh_sources": merged_mesh_sources,
        "active_captures": dict(config.get("active_captures", {})),
        "updated_at": now_lbl,
    }

    deck_metric("net_down_bps", round(total_down_bps, 2))
    deck_metric("net_up_bps", round(total_up_bps, 2))
    deck_metric("net_connections", total_conns)
    deck_metric("net_findings", total_findings)

    return {
        "overview": overview_spec,
        "bandwidth": bandwidth_spec,
        "geo": geo_slice,
        "flows": flows_spec,
        "connections": connections_spec,
        "dns": dns_spec,
        "controls": controls_slice,
    }


async def collect():
    global last_frame
    _extract_mesh_source_snapshots()
    win = str(config.get("window") or "5m")
    gb = str(config.get("group_by") or "process")
    engines = list(config.get("engines") or ["local"])
    polled: list[dict] = []
    for eng in engines:
        polled.append(await _poll_engine(eng, win, gb))
    frame = _assemble_frame(polled)
    last_frame = frame
    deck_emit(frame, durable=True)
    return frame


async def on_start(last_state):
    _hydrate_config(last_state)
    deck_checkpoint(config)
    await collect()


async def on_step():
    if not config.get("paused", False):
        await collect()
    deck_sleep(float(config.get("interval_secs", 5.0)))


async def on_action(action, args, ctx):
    global config
    a = args if isinstance(args, dict) else {}

    if action == "start_capture":
        eng = str(a.get("engine") or "local").strip() or "local"
        iface = a.get("iface")
        bpf_filter = a.get("filter")
        duration = a.get("duration")
        want_pid = a.get("want_pid")
        if eng == "local":
            res = await net_capture(
                action="start",
                iface=iface,
                filter=bpf_filter,
                duration=duration,
                want_pid=want_pid,
            )
        else:
            res = await net_capture(
                action="start",
                iface=iface,
                filter=bpf_filter,
                duration=duration,
                want_pid=want_pid,
                engine=eng,
            )
        if isinstance(res, dict) and res.get("capture_id") is not None:
            caps = dict(config.get("active_captures", {}))
            caps[eng] = res.get("capture_id")
            config["active_captures"] = caps
            deck_checkpoint(config)
        await collect()
        return {"ok": True, "engine": eng, "result": res}

    if action == "stop_capture":
        eng = str(a.get("engine") or "local").strip() or "local"
        cap_id = a.get("capture_id")
        if cap_id is None and eng in config.get("active_captures", {}):
            cap_id = config["active_captures"].get(eng)
        if eng == "local":
            res = await net_capture(action="stop", capture_id=cap_id)
        else:
            res = await net_capture(action="stop", capture_id=cap_id, engine=eng)
        caps = dict(config.get("active_captures", {}))
        if eng in caps:
            caps.pop(eng, None)
        config["active_captures"] = caps
        deck_checkpoint(config)
        await collect()
        return {"ok": True, "engine": eng, "result": res}

    if action == "set_window":
        win = str(a.get("window") or "").strip()
        if win not in VALID_WINDOWS:
            raise ValueError(f"Invalid window: {win}")
        config["window"] = win
        deck_checkpoint(config)
        await collect()
        return {"ok": True, "window": win}

    if action == "set_group_by":
        gb = str(a.get("group_by") or "").strip()
        if gb not in VALID_GROUP_BY:
            raise ValueError(f"Invalid group_by: {gb}")
        config["group_by"] = gb
        deck_checkpoint(config)
        await collect()
        return {"ok": True, "group_by": gb}

    if action == "set_engines":
        raw = a.get("engines")
        if not isinstance(raw, list) or len(raw) == 0 or len(raw) > 16:
            raise ValueError("engines must be a list of 1..=16 engine names")
        cleaned: list[str] = []
        for item in raw:
            if isinstance(item, str):
                s = item.strip()
                if s and s not in cleaned:
                    cleaned.append(s)
        if not cleaned:
            raise ValueError("engines must contain at least one non-empty engine name")
        config["engines"] = cleaned[:16]
        deck_checkpoint(config)
        await collect()
        return {"ok": True, "engines": config["engines"]}

    if action == "pause_refresh":
        paused = bool(a.get("paused", False))
        config["paused"] = paused
        deck_checkpoint(config)
        if last_frame and isinstance(last_frame.get("controls"), dict):
            frame_copy = dict(last_frame)
            ctrl = dict(frame_copy["controls"])
            ctrl["paused"] = paused
            frame_copy["controls"] = ctrl
            deck_emit(frame_copy, durable=True)
        else:
            await collect()
        return {"ok": True, "paused": paused}

    raise ValueError(f"Unsupported action: {action}")
"#####;

/// Portable Monty script for the `network` Deck template (hybrid 5 s cadence, queries `net_*` tools
/// across local + configured mesh engines and merges registered mesh source snapshots).
#[must_use]
pub fn network_script(deck_id: &str, deck_title: &str) -> String {
    let deck_id_lit = serde_json::to_string(deck_id).expect("valid json string");
    let title_lit = serde_json::to_string(deck_title).expect("valid json string");
    format!("DECK_ID: str = {deck_id_lit}\nDECK_TITLE: str = {title_lit}\n\n{NETWORK_SCRIPT_BODY}")
}

/// Create a complete `network` Deck with the 7 §3.4 sections (Overview MetricGrid, Bandwidth AreaChart,
/// World Map strict-CSP HTML, Traffic Flows Sankey, Active Connections Table, DNS & Findings, Controls & Mesh Sources)
/// and a `pending_review` portable Monty script.
pub async fn create_network_deck(
    sup: &mut DeckSupervisor,
    title: Option<String>,
    description: Option<String>,
    by: Principal,
) -> Result<DeckDetail, String> {
    let resolved_title = title
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_NETWORK_TITLE.into());
    let resolved_desc = description
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_NETWORK_DESCRIPTION.into());

    let created = sup
        .shared()
        .document
        .ask(CreateDeck {
            title: Some(resolved_title.clone()),
            description: Some(resolved_desc),
            by: by.clone(),
        })
        .send()
        .await
        .map_err(|e| format!("{e}"))?;

    let deck_id = created.doc.as_str().to_owned();
    let rec = sup
        .shared()
        .store
        .ensure_deck(&deck_id)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let local = sup.shared().local_engine_id();
    let _ = sup.shared().store.set_home_if_unset(&deck_id, &local).await;
    sup.shared().register_session(&deck_id, rec.session_id);

    // 1. Overview (json_render, 12 cols, data_key: "overview")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::JsonRender,
            title: "Overview".into(),
            content: overview_surface_json(),
            col_span: Some(12),
            height: None,
            data_key: Some("overview".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // 2. Bandwidth (json_render, 12 cols, height: 320, data_key: "bandwidth")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::JsonRender,
            title: "Bandwidth".into(),
            content: bandwidth_surface_json(),
            col_span: Some(12),
            height: Some(320),
            data_key: Some("bandwidth".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // 3. World Map (html, 7 cols, height: 420, data_key: "geo")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::Html,
            title: "World Map".into(),
            content: network_world_map_html(),
            col_span: Some(7),
            height: Some(420),
            data_key: Some("geo".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // 4. Traffic Flows (json_render, 5 cols, height: 420, data_key: "flows")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::JsonRender,
            title: "Traffic Flows".into(),
            content: flows_surface_json(),
            col_span: Some(5),
            height: Some(420),
            data_key: Some("flows".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // 5. Active Connections (json_render, 12 cols, data_key: "connections")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::JsonRender,
            title: "Active Connections".into(),
            content: connections_surface_json(),
            col_span: Some(12),
            height: None,
            data_key: Some("connections".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // 6. DNS & Findings (json_render, 12 cols, data_key: "dns")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::JsonRender,
            title: "DNS & Findings".into(),
            content: dns_surface_json(),
            col_span: Some(12),
            height: None,
            data_key: Some("dns".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // 7. Controls & Mesh Sources (openui, 12 cols, data_key: "controls")
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::Openui,
            title: "Controls & Mesh Sources".into(),
            content: NETWORK_CONTROLS_OPENUI.to_owned(),
            col_span: Some(12),
            height: None,
            data_key: Some("controls".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // Propose review-gated Monty script (ScriptMode::Hybrid, 5 s cadence, 6 declared actions).
    let script_code = network_script(&deck_id, &resolved_title);
    let _ = sup
        .shared()
        .store
        .propose_script_with_limits(
            &deck_id,
            script_code,
            network_declared_actions(),
            Vec::new(),
            None,
            ScriptMode::Hybrid,
            Some(5),
            None,
            "network_template".into(),
            "Network monitor template: polls net_status, net_usage, net_connections, and net_dns at 5 s hybrid cadence across local and configured mesh engines, merges DeckSourceEvent mesh snapshots, and exposes capture/window/grouping/engine/pause actions."
                .into(),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;

    // Mirror read-only script pointer into Y.Doc script_refs.
    let _ = sup
        .doc_op(
            &deck_id,
            Principal::Helper,
            DeckOp::UpdateScriptRef {
                script_ref: DeckScriptRef {
                    active_rev: None,
                    pending_rev: Some(1),
                    mode: Some("hybrid".into()),
                    schedule: Some("every 5s".into()),
                    updated_at: chrono::Utc::now().timestamp_millis(),
                },
            },
        )
        .await;

    sup.shared()
        .runtime
        .publish(crate::model::DeckChanged {
            deck_id: deck_id.clone(),
            title: created.title,
            updated_ms: chrono::Utc::now().timestamp_millis(),
            deleted: false,
        })
        .await;

    sup.build_detail(&deck_id, by).await
}

/// Convert a caller-supplied epoch string into a valid `source_epoch >= 1`.
fn parse_source_epoch(epoch: &str) -> u64 {
    let trimmed = epoch.trim();
    if let Ok(n) = trimmed.parse::<u64>()
        && n >= 1
    {
        return n;
    }
    if trimmed.is_empty() {
        return 1;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in trimmed.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash.max(1)
}

fn insert_finite_metric(out: &mut BTreeMap<String, f64>, key: &str, value: &Value) {
    if out.len() >= MAX_SOURCE_METRICS {
        return;
    }
    if key.is_empty()
        || key.len() > MAX_SOURCE_METRIC_KEY_BYTES
        || key.chars().any(char::is_control)
    {
        return;
    }
    if let Some(n) = value.as_f64()
        && n.is_finite()
    {
        out.insert(key.to_owned(), n);
    }
}

fn extract_snapshot_metrics(snapshot: &Value) -> Option<BTreeMap<String, f64>> {
    let obj = snapshot.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        insert_finite_metric(&mut out, k, v);
    }
    if let Some(rates) = obj.get("rates").and_then(Value::as_object) {
        if let Some(v) = rates.get("in_bps") {
            insert_finite_metric(&mut out, "rates_in_bps", v);
        }
        if let Some(v) = rates.get("out_bps") {
            insert_finite_metric(&mut out, "rates_out_bps", v);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Build a canonical [`DeckSourceEvent`] carrying one remote engine's network snapshot for ingest
/// into a multi-engine `network` Deck via `deck_source_ingest`.
#[must_use]
pub fn network_mesh_source_event(
    deck_id: &str,
    source_id: &str,
    epoch: &str,
    seq: u64,
    engine_label: &str,
    snapshot: Value,
) -> DeckSourceEvent {
    let metrics = extract_snapshot_metrics(&snapshot);
    DeckSourceEvent {
        deck_id: deck_id.to_owned(),
        source_id: source_id.to_owned(),
        source_epoch: parse_source_epoch(epoch),
        seq: seq.max(1),
        observed_at: chrono::Utc::now().to_rfc3339(),
        replay: false,
        kind: SourceEventKind::Snapshot,
        section: None,
        payload: json!({
            "schema": NETWORK_MESH_SNAPSHOT_SCHEMA,
            "engine": engine_label,
            "epoch": epoch,
            "snapshot": snapshot,
        }),
        metrics,
        metric_samples: None,
    }
}
