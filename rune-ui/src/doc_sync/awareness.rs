//! Remote awareness / presence cursors for `doc_awareness` frames.
//!
//! Ports the awareness logic from `crates/desktop/ui/src/lib/doc/provider.ts`
//! (`PinnedUserAwareness`, `AgentPresence`, `GuestUser`) and
//! `crates/desktop/ui/src/components/share/ParticipantStrip.tsx` (`Participant`, `participants`).
//!
//! Wire format: `doc_awareness` sends and receives standard base64 of a `y-protocols` binary
//! `AwarenessUpdate` (`yrs::sync::AwarenessUpdate` v1), matching `crates/document/src/actor.rs`.
//!
//! Owned by lane `doc-sync`.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use yrs::sync::{Awareness, AwarenessUpdate};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;

use crate::doc_sync::provider::DocOrigin;
use crate::doc_sync::queue;
use crate::wire;

/// Default display name for agent awareness when omitted by the engine (`provider.ts` line 246).
pub const DEFAULT_AGENT_NAME: &str = "theuth";
/// Default accent color for agent awareness when omitted by the engine (`provider.ts` line 246).
pub const DEFAULT_AGENT_COLOR: &str = "#7c3aed";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerPresence {
    pub client_id: String,
    pub name: String,
    pub color: Option<String>,
    pub cursor_block: Option<String>,
    pub cursor_xy: Option<(f32, f32)>,
    pub last_seen_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub struct RemoteAwareness {
    pub peers: BTreeMap<String, PeerPresence>,
}

/// The agent's awareness state while it edits (`59 §6.4, §8.5`; `provider.ts` `AgentPresence`):
/// `{ agent: { doc, blocks, at }, name?, color? }`.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentPresence {
    pub name: String,
    pub color: String,
    pub blocks: Vec<String>,
    pub at: f64,
}

/// One human awareness participant with a `user` object (`ParticipantStrip.tsx` `Participant`).
/// Agent states are excluded because they render via [`AgentPresence`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Participant {
    pub id: u64,
    pub name: String,
    pub color: String,
    pub role: Option<String>,
    pub me: bool,
}

/// A share-link member's identity as `doc_join` answered it (`59 §8.3, §8.5`; `provider.ts` `GuestUser`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestUser {
    pub name: String,
    pub color: String,
    pub role: wire::types::Role,
}

/// Derived presence snapshots computed from `yrs::sync::Awareness` after any local or remote update.
#[derive(Clone, Debug, Default)]
pub(crate) struct DerivedAwareness {
    pub remote: RemoteAwareness,
    pub agent: Option<AgentPresence>,
    pub participants: Vec<Participant>,
    pub peer_viewports: BTreeMap<String, [f64; 3]>,
}

/// Broadcast local awareness JSON payload via `methods::DocAwareness`.
///
/// If `payload` is a JSON object, its fields are merged into this client's local awareness state
/// (preserving pinned `user`/`role` for share-link guests, matching `PinnedUserAwareness`).
/// If `payload` is `Value::Null`, the local awareness state is cleared and a removal update is
/// broadcast.
pub fn broadcast_awareness(s: &mut crate::app::State, doc_id: &str, payload: serde_json::Value) {
    crate::doc_sync::provider::send_awareness(s, doc_id, payload);
}

/// Convenience helper: announce the local user's display name and cursor color.
pub fn set_local_user(s: &mut crate::app::State, doc_id: &str, name: &str, color: &str) {
    broadcast_awareness(
        s,
        doc_id,
        json!({ "user": { "name": name, "color": color } }),
    );
}

/// Convenience helper: announce the local cursor's active block id (notes / boards).
pub fn set_local_cursor_block(s: &mut crate::app::State, doc_id: &str, block_id: Option<&str>) {
    let cursor = match block_id {
        Some(block) => json!({ "block": block }),
        None => Value::Null,
    };
    broadcast_awareness(s, doc_id, json!({ "cursor": cursor }));
}

/// Convenience helper: announce the local 2D pointer position (whiteboard canvas).
pub fn set_local_cursor_xy(s: &mut crate::app::State, doc_id: &str, xy: Option<(f32, f32)>) {
    let cursor = match xy {
        Some((x, y)) => json!({ "x": x, "y": y }),
        None => Value::Null,
    };
    broadcast_awareness(s, doc_id, json!({ "cursor": cursor }));
}

/// Convenience helper: announce the local whiteboard viewport `[x, y, zoom]`.
pub fn set_local_viewport(s: &mut crate::app::State, doc_id: &str, viewport: [f64; 3]) {
    broadcast_awareness(s, doc_id, json!({ "viewport": viewport }));
}

#[inline]
pub(crate) fn role_str(role: wire::types::Role) -> &'static str {
    match role {
        wire::types::Role::Editor => "editor",
        wire::types::Role::Viewer => "viewer",
    }
}

/// Seed a guest's pinned `user` and `role` fields on a freshly created `Awareness` instance
/// (`PinnedUserAwareness` constructor in `provider.ts`).
pub(crate) fn init_guest_awareness(awareness: &mut Awareness, guest: &GuestUser) {
    let mut obj = Map::new();
    obj.insert(
        "user".to_owned(),
        json!({ "name": guest.name, "color": guest.color }),
    );
    obj.insert("role".to_owned(), Value::String(role_str(guest.role).to_owned()));
    let _ = awareness.set_local_state(Value::Object(obj));
}

/// Update local awareness state with `payload`, enforce pinned guest fields if present, and
/// return the base64-encoded `y-protocols` `AwarenessUpdate` for this client.
pub(crate) fn apply_local_payload(
    awareness: &mut Awareness,
    pinned: Option<&GuestUser>,
    payload: Value,
) -> Option<String> {
    if payload.is_null() {
        return clear_local_and_encode(awareness);
    }

    let mut state_map = awareness
        .local_state_raw()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();

    match payload {
        Value::Object(incoming) => {
            for (k, v) in incoming {
                if v.is_null() {
                    state_map.remove(&k);
                } else {
                    state_map.insert(k, v);
                }
            }
        }
        other => {
            state_map.insert("value".to_owned(), other);
        }
    }

    // Match `PinnedUserAwareness`: a share-link guest's `user` and `role` are server-assigned
    // (`Joined`) and cannot be overwritten by local editor defaults.
    if let Some(guest) = pinned {
        state_map.insert(
            "user".to_owned(),
            json!({ "name": guest.name, "color": guest.color }),
        );
        state_map.insert(
            "role".to_owned(),
            Value::String(role_str(guest.role).to_owned()),
        );
    }

    if let Err(err) = awareness.set_local_state(Value::Object(state_map)) {
        eprintln!("[doc_sync] failed to serialize local awareness state: {err}");
        return None;
    }

    encode_local_client_update(awareness)
}

/// Clear this client's local awareness entry and return the base64 removal update to send on
/// close/release (`provider.ts` `destroy()` -> `removeAwarenessStates`).
pub(crate) fn clear_local_and_encode(awareness: &mut Awareness) -> Option<String> {
    awareness.clean_local_state();
    encode_local_client_update(awareness)
}

/// Encode the current client's awareness entry (present or removed) as base64 v1 y-protocols bytes.
pub(crate) fn encode_local_client_update(awareness: &Awareness) -> Option<String> {
    let client_id = awareness.client_id();
    let update = awareness.update_with_clients([client_id]).ok()?;
    let bytes = update.encode_v1();
    if bytes.is_empty() {
        return None;
    }
    Some(queue::encode_update_b64(&bytes))
}

/// Decode and apply a base64 `y-protocols` awareness frame from `doc_open` or `DocEvent::Awareness`.
/// Never panics on malformed base64 or truncated binary frames.
pub(crate) fn apply_remote_b64(
    awareness: &mut Awareness,
    doc_id: &str,
    b64_payload: &str,
    now_ms: f64,
) -> Result<DerivedAwareness, String> {
    let trimmed = b64_payload.trim();
    if trimmed.is_empty() {
        return Ok(derive_awareness(awareness, doc_id, now_ms));
    }

    let raw = queue::decode_update_b64(trimmed)?;
    let update = AwarenessUpdate::decode_v1(&raw)
        .map_err(|e| format!("invalid awareness v1 frame: {e}"))?;
    awareness
        .apply_update_with(update, DocOrigin::Engine.as_bytes())
        .map_err(|e| format!("failed to apply awareness update: {e}"))?;

    Ok(derive_awareness(awareness, doc_id, now_ms))
}

/// Recompute `RemoteAwareness`, `AgentPresence`, `Participant` list, and peer viewports from
/// the authoritative `yrs::sync::Awareness` map.
pub(crate) fn derive_awareness(
    awareness: &Awareness,
    doc_id: &str,
    now_ms: f64,
) -> DerivedAwareness {
    let local_id = awareness.client_id();
    let mut remote = RemoteAwareness::default();
    let mut agent: Option<AgentPresence> = None;
    let mut participants: Vec<Participant> = Vec::new();
    let mut peer_viewports: BTreeMap<String, [f64; 3]> = BTreeMap::new();

    for (client_id, client_state) in awareness.iter() {
        let Some(raw_json) = client_state.data.as_deref() else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_json) else {
            continue;
        };

        let id_u64 = client_id.get();
        let id_str = id_u64.to_string();
        let is_me = client_id == local_id;

        if let Some(agent_presence) = parse_agent_state(&map, doc_id) {
            if !is_me {
                remote.peers.insert(
                    id_str.clone(),
                    PeerPresence {
                        client_id: id_str.clone(),
                        name: agent_presence.name.clone(),
                        color: Some(agent_presence.color.clone()),
                        cursor_block: agent_presence.blocks.first().cloned(),
                        cursor_xy: extract_cursor_xy(&map),
                        last_seen_ms: if agent_presence.at > 0.0 {
                            agent_presence.at
                        } else {
                            now_ms
                        },
                    },
                );
            }
            if agent.is_none() {
                agent = Some(agent_presence);
            }
            continue;
        }

        // Human participant extraction (`ParticipantStrip.tsx` excludes `'agent' in state`).
        let has_agent_key = map.contains_key("agent");
        let (user_name, user_color) = extract_user_fields(&map);
        let role = map
            .get("role")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        if !has_agent_key {
            if let (Some(name), Some(color)) = (&user_name, &user_color) {
                participants.push(Participant {
                    id: id_u64,
                    name: name.clone(),
                    color: color.clone(),
                    role,
                    me: is_me,
                });
            }
        }

        if is_me {
            continue;
        }

        let cursor_block = extract_cursor_block(&map);
        let cursor_xy = extract_cursor_xy(&map);
        if let Some(vp) = extract_viewport(&map) {
            peer_viewports.insert(id_str.clone(), vp);
        }

        if user_name.is_some()
            || user_color.is_some()
            || cursor_block.is_some()
            || cursor_xy.is_some()
        {
            remote.peers.insert(
                id_str.clone(),
                PeerPresence {
                    client_id: id_str,
                    name: user_name.unwrap_or_default(),
                    color: user_color,
                    cursor_block,
                    cursor_xy,
                    last_seen_ms: now_ms,
                },
            );
        }
    }

    // Sort local client first, then ascending client id (`ParticipantStrip.tsx` line 18).
    participants.sort_by(|a, b| b.me.cmp(&a.me).then_with(|| a.id.cmp(&b.id)));

    DerivedAwareness {
        remote,
        agent,
        participants,
        peer_viewports,
    }
}

/// Exact port of `isAgentState` + `agentPresence()` in `provider.ts` (lines 84-96, 242-249).
fn parse_agent_state(map: &Map<String, Value>, doc_id: &str) -> Option<AgentPresence> {
    let agent = map.get("agent")?.as_object()?;
    let target_doc = agent.get("doc")?.as_str()?;
    if target_doc != doc_id {
        return None;
    }
    let blocks_val = agent.get("blocks")?.as_array()?;
    let at = agent.get("at")?.as_f64()?;
    let blocks: Vec<String> = blocks_val
        .iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_AGENT_NAME)
        .to_owned();
    let color = map
        .get("color")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_AGENT_COLOR)
        .to_owned();
    Some(AgentPresence {
        name,
        color,
        blocks,
        at,
    })
}

fn extract_user_fields(map: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let Some(user) = map.get("user").and_then(Value::as_object) else {
        return (None, None);
    };
    let name = user
        .get("name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let color = user
        .get("color")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    (name, color)
}

fn extract_cursor_block(map: &Map<String, Value>) -> Option<String> {
    if let Some(cursor) = map.get("cursor").and_then(Value::as_object) {
        if let Some(block) = cursor
            .get("block")
            .or_else(|| cursor.get("blockId"))
            .or_else(|| cursor.get("block_id"))
            .and_then(Value::as_str)
        {
            return Some(block.to_owned());
        }
    }
    map.get("cursor_block")
        .or_else(|| map.get("block"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn extract_cursor_xy(map: &Map<String, Value>) -> Option<(f32, f32)> {
    if let Some(cursor) = map.get("cursor").and_then(Value::as_object) {
        if let (Some(x), Some(y)) = (
            cursor.get("x").and_then(Value::as_f64),
            cursor.get("y").and_then(Value::as_f64),
        ) {
            return Some((x as f32, y as f32));
        }
    }
    if let Some(arr) = map.get("cursor_xy").and_then(Value::as_array) {
        if arr.len() >= 2 {
            if let (Some(x), Some(y)) = (arr[0].as_f64(), arr[1].as_f64()) {
                return Some((x as f32, y as f32));
            }
        }
    }
    None
}

fn extract_viewport(map: &Map<String, Value>) -> Option<[f64; 3]> {
    if let Some(arr) = map.get("viewport").and_then(Value::as_array) {
        if arr.len() >= 3 {
            if let (Some(x), Some(y), Some(z)) =
                (arr[0].as_f64(), arr[1].as_f64(), arr[2].as_f64())
            {
                return Some([x, y, z]);
            }
        }
    }
    if let Some(obj) = map.get("viewport").and_then(Value::as_object) {
        if let (Some(x), Some(y), Some(z)) = (
            obj.get("x").and_then(Value::as_f64),
            obj.get("y").and_then(Value::as_f64),
            obj.get("zoom").or_else(|| obj.get("z")).and_then(Value::as_f64),
        ) {
            return Some([x, y, z]);
        }
    }
    None
}
