//! Bidirectional Yjs 7-map (`meta`, `cards`, `links`, `frames`, `ink`, `marks`, `aliases`) codec.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/model.ts` readers and
//! `crates/desktop/ui/src/components/whiteboard/canvas/binding.ts` spatial/frame helpers,
//! matching the backend Rust twin `crates/document/src/wb/model.rs` (`WB_SCHEMA = 1`) so
//! boards authored in Tauri/React open identically in Rune and vice versa.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map as JsonMap, Value};
use yrs::types::map::MapPrelim;
use yrs::{Any, Array, ArrayPrelim, ArrayRef, Doc, In, Map, MapRef, Out, ReadTxn, Transact, TransactionMut};

use super::geom::{
    anchor_card_of, card_box, contains, facing_ports, frame_box, intersects, scale_of,
};
use super::model::{
    is_hex_colour, now_ms, pack_simple_points, parse_fenced_diagram, stroke_bbox,
    unpack_simple_points, ArtifactRef, Board, BoardFocus, BoxRect, CanvasBg, Card, CardKind,
    CardSnap, CardState, DevicePreset, DeviceViewport, DiagramLang, Frame, FrameColour, InkColour,
    InkStroke, InkTool, Link, LinkArrow, LinkStyle, LinkSync, MarkRegion, MarkState, Port,
    RegionKind, WbBoard, WbCard, WbCardKind, WbCardState, WbFrame, WbLink, WbMark, WbMeta,
    WbSource, WbStroke, WbVersion, WB_SCHEMA,
};

// ============================================================================
// Constants from `canvas/binding.ts`
// ============================================================================

/// Frames sit well below every card so cards always render on top of their container frame.
pub const FRAME_Z: i32 = -10_000;
/// Padding around cards when creating a frame around a selection.
pub const FRAME_PAD: f64 = 32.0;
/// Top title-band height reserved on frames.
pub const FRAME_BAND: f64 = 32.0;

// ============================================================================
// Root Yjs maps helper (matching `crates/document/src/wb/model.rs::Maps`)
// ============================================================================

/// Handles to the 7 root `Y.Map`s of a whiteboard `yrs::Doc`.
///
/// MUST be constructed via [`WbMaps::of`] when no transaction is open on `doc`.
#[derive(Clone)]
pub struct WbMaps {
    pub meta: MapRef,
    pub cards: MapRef,
    pub links: MapRef,
    pub frames: MapRef,
    pub ink: MapRef,
    pub marks: MapRef,
    pub aliases: MapRef,
}

impl WbMaps {
    /// Get or insert all 7 root maps on `doc` (must be called outside an open transaction).
    pub fn of(doc: &Doc) -> Self {
        Self {
            meta: doc.get_or_insert_map("meta"),
            cards: doc.get_or_insert_map("cards"),
            links: doc.get_or_insert_map("links"),
            frames: doc.get_or_insert_map("frames"),
            ink: doc.get_or_insert_map("ink"),
            marks: doc.get_or_insert_map("marks"),
            aliases: doc.get_or_insert_map("aliases"),
        }
    }

    pub fn root(&self, name: &str) -> &MapRef {
        match name {
            "meta" => &self.meta,
            "cards" => &self.cards,
            "links" => &self.links,
            "frames" => &self.frames,
            "ink" => &self.ink,
            "marks" => &self.marks,
            _ => &self.aliases,
        }
    }

    /// Return the nested `Y.Map` of entry `id` inside `root`, if present and a `Y.Map`.
    pub fn entry<T: ReadTxn>(&self, txn: &T, root: &str, id: &str) -> Option<MapRef> {
        match self.root(root).get(txn, id)? {
            Out::YMap(m) => Some(m),
            _ => None,
        }
    }

    /// Set (or with `None`, remove) a single field on entry `id` in `root`, preserving all other
    /// fields (including unknown fields written by newer clients).
    pub fn set_field(
        &self,
        txn: &mut TransactionMut<'_>,
        root: &str,
        id: &str,
        key: &str,
        val: Option<Any>,
    ) -> bool {
        let Some(m) = self.entry(txn, root, id) else {
            return false;
        };
        match val {
            Some(v) => {
                m.insert(txn, key, v);
            }
            None => {
                m.remove(txn, key);
            }
        }
        true
    }

    /// Create or replace entry `id` in `root` with a nested `Y.Map`.
    pub fn put_map(
        &self,
        txn: &mut TransactionMut<'_>,
        root: &str,
        id: &str,
        fields: Vec<(&str, In)>,
    ) {
        let prelim: MapPrelim = fields.into_iter().collect();
        self.root(root).insert(txn, id, prelim);
    }

    /// Delete entry `id` from `root`.
    pub fn delete(&self, txn: &mut TransactionMut<'_>, root: &str, id: &str) {
        self.root(root).remove(txn, id);
    }

    /// Return the `versions` `Y.Array` of card `id`, if present.
    pub fn card_versions<T: ReadTxn>(&self, txn: &T, id: &str) -> Option<ArrayRef> {
        match self.entry(txn, "cards", id)?.get(txn, "versions")? {
            Out::YArray(a) => Some(a),
            _ => None,
        }
    }

    /// Set a key on `meta`.
    pub fn set_meta(&self, txn: &mut TransactionMut<'_>, key: &str, val: Any) {
        self.meta.insert(txn, key, val);
    }

    /// Remove a key from `meta`.
    pub fn remove_meta(&self, txn: &mut TransactionMut<'_>, key: &str) {
        self.meta.remove(txn, key);
    }

    /// Set an alias `id -> alias`.
    pub fn set_alias(&self, txn: &mut TransactionMut<'_>, id: &str, alias: &str) {
        self.aliases.insert(txn, id, Any::from(alias));
    }

    /// Insert a plain `Any` stroke object into `ink`.
    pub fn set_stroke(&self, txn: &mut TransactionMut<'_>, id: &str, val: Any) {
        self.ink.insert(txn, id, val);
    }
}

/// Seed `meta` (`v = 1`, `created`, `bg = "dots"`) if `meta.v` is not yet set.
pub fn seed_meta_if_empty(maps: &WbMaps, txn: &mut TransactionMut<'_>, now: i64) {
    if maps.meta.get(txn, "v").is_none() {
        maps.set_meta(txn, "v", Any::from(WB_SCHEMA as f64));
    }
    if maps.meta.get(txn, "created").is_none() {
        maps.set_meta(txn, "created", Any::from(now as f64));
    }
    if maps.meta.get(txn, "bg").is_none() {
        maps.set_meta(txn, "bg", Any::from("dots"));
    }
}

// ============================================================================
// Frozen entry point
// ============================================================================

/// Decode all 7 Yjs maps of `ydoc` into a Rune [`Board`].
pub fn decode_board(ydoc: &yrs::Doc) -> Board {
    decode_board_with_title(ydoc, "")
}

/// Decode all 7 Yjs maps of `ydoc` into a Rune [`Board`], using `fallback_title` when
/// `meta.title` is absent (whiteboard titles normally live in `DocSummary.title` / `DocMeta.title`).
pub fn decode_board_with_title(ydoc: &yrs::Doc, fallback_title: &str) -> Board {
    let wb = decode_wb_board(ydoc);
    board_from_wb(&wb, fallback_title)
}

// ============================================================================
// Yjs `Any` / `Out` <-> `serde_json::Value` helpers
// ============================================================================

pub fn plain<T: Serialize>(v: &T) -> Any {
    let j = serde_json::to_value(v).unwrap_or(Value::Null);
    json_to_any(&j)
}

pub fn json_to_any(v: &Value) -> Any {
    match v {
        Value::Null => Any::Null,
        Value::Bool(b) => Any::Bool(*b),
        Value::Number(n) => Any::from(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => Any::from(s.as_str()),
        Value::Array(arr) => Any::Array(arr.iter().map(json_to_any).collect::<Vec<_>>().into()),
        Value::Object(obj) => {
            let mut map = HashMap::with_capacity(obj.len());
            for (k, val) in obj {
                map.insert(k.clone(), json_to_any(val));
            }
            Any::Map(Arc::new(map))
        }
    }
}

fn num_json(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

pub fn any_to_json(a: &Any) -> Value {
    match a {
        Any::Null | Any::Undefined => Value::Null,
        Any::Bool(b) => Value::Bool(*b),
        Any::Number(n) => num_json(
            n.as_f64()
                .or_else(|| n.as_i64().map(|i| i as f64))
                .unwrap_or(0.0),
        ),
        Any::String(s) => Value::String(s.to_string()),
        Any::Buffer(b) => Value::Array(b.iter().map(|&byte| Value::from(byte)).collect()),
        Any::Array(arr) => Value::Array(arr.iter().map(any_to_json).collect()),
        Any::Map(m) => {
            let mut obj = JsonMap::with_capacity(m.len());
            for (k, v) in m.iter() {
                obj.insert(k.clone(), any_to_json(v));
            }
            Value::Object(obj)
        }
    }
}

pub fn out_to_json<T: ReadTxn>(txn: &T, o: &Out) -> Value {
    match o {
        Out::Any(a) => any_to_json(a),
        Out::YMap(m) => {
            let mut obj = JsonMap::new();
            for (k, v) in m.iter(txn) {
                obj.insert(k.to_owned(), out_to_json(txn, &v));
            }
            Value::Object(obj)
        }
        Out::YArray(a) => Value::Array(a.iter(txn).map(|v| out_to_json(txn, &v)).collect()),
        _ => Value::Null,
    }
}

// ============================================================================
// Primitive field extractors (tolerant, matching `model.ts`)
// ============================================================================

fn out_str(o: Option<Out>) -> Option<String> {
    match o? {
        Out::Any(Any::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn out_f64(o: Option<Out>) -> Option<f64> {
    match o? {
        Out::Any(Any::Number(n)) => n
            .as_f64()
            .or_else(|| n.as_i64().map(|i| i as f64))
            .filter(|f| f.is_finite()),
        _ => None,
    }
}

fn out_i64(o: Option<Out>) -> Option<i64> {
    match o? {
        Out::Any(Any::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        _ => None,
    }
}

fn out_bool(o: Option<Out>) -> Option<bool> {
    match o? {
        Out::Any(Any::Bool(b)) => Some(b),
        _ => None,
    }
}

fn any_str(a: Option<&Any>) -> Option<String> {
    match a? {
        Any::String(s) => Some(s.to_string()),
        _ => None,
    }
}

fn any_f64(a: Option<&Any>) -> Option<f64> {
    match a? {
        Any::Number(n) => n
            .as_f64()
            .or_else(|| n.as_i64().map(|i| i as f64))
            .filter(|f| f.is_finite()),
        _ => None,
    }
}

fn any_i64(a: Option<&Any>) -> Option<i64> {
    match a? {
        Any::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        _ => None,
    }
}

fn any_box(a: Option<&Any>) -> Option<BoxRect> {
    let Any::Array(arr) = a? else { return None };
    if arr.len() < 4 {
        return None;
    }
    Some([
        any_f64(arr.get(0))?,
        any_f64(arr.get(1))?,
        any_f64(arr.get(2))?,
        any_f64(arr.get(3))?,
    ])
}

fn any_pair(a: Option<&Any>) -> Option<[f64; 2]> {
    let Any::Array(arr) = a? else { return None };
    if arr.len() < 2 {
        return None;
    }
    Some([any_f64(arr.get(0))?, any_f64(arr.get(1))?])
}

fn any_bytes(a: Option<&Any>) -> Option<Vec<u8>> {
    match a? {
        Any::Buffer(buf) => Some(buf.to_vec()),
        Any::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr.iter() {
                let b = any_i64(Some(item))?;
                out.push(b.clamp(0, 255) as u8);
            }
            Some(out)
        }
        _ => None,
    }
}

fn val_f64(v: Option<&Value>) -> Option<f64> {
    v?.as_f64().filter(|n| n.is_finite())
}

fn val_i64(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    v.as_i64().or_else(|| v.as_f64().filter(|n| n.is_finite()).map(|n| n as i64))
}

fn val_str<'a>(v: Option<&'a Value>) -> Option<&'a str> {
    v?.as_str()
}

fn val_box(v: Option<&Value>) -> Option<BoxRect> {
    let arr = v?.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    Some([
        val_f64(arr.get(0))?,
        val_f64(arr.get(1))?,
        val_f64(arr.get(2))?,
        val_f64(arr.get(3))?,
    ])
}

// ============================================================================
// Full-fidelity `WB_SCHEMA = 1` Yjs decoder (`model.ts` `readBoard`)
// ============================================================================

/// Read all 7 Yjs maps of `ydoc` into a full-fidelity [`WbBoard`].
pub fn decode_wb_board(ydoc: &Doc) -> WbBoard {
    let txn = ydoc.transact();
    decode_wb_board_txn(&txn)
}

/// Read all 7 Yjs maps inside an existing read transaction.
pub fn decode_wb_board_txn<T: ReadTxn>(txn: &T) -> WbBoard {
    let meta = read_meta(txn);

    let mut cards = BTreeMap::new();
    if let Some(m) = txn.get_map("cards") {
        for (id, out) in m.iter(txn) {
            if let Some(c) = read_card(txn, id, &out) {
                cards.insert(id.to_owned(), c);
            }
        }
    }

    let mut links = BTreeMap::new();
    if let Some(m) = txn.get_map("links") {
        for (id, out) in m.iter(txn) {
            if let Some(l) = read_link(txn, id, &out) {
                links.insert(id.to_owned(), l);
            }
        }
    }

    let mut frames = BTreeMap::new();
    if let Some(m) = txn.get_map("frames") {
        for (id, out) in m.iter(txn) {
            if let Some(f) = read_frame(txn, id, &out) {
                frames.insert(id.to_owned(), f);
            }
        }
    }

    let mut ink = BTreeMap::new();
    if let Some(m) = txn.get_map("ink") {
        for (id, out) in m.iter(txn) {
            if let Some(s) = read_stroke(txn, id, &out) {
                ink.insert(id.to_owned(), s);
            }
        }
    }

    let mut marks = BTreeMap::new();
    if let Some(m) = txn.get_map("marks") {
        for (id, out) in m.iter(txn) {
            if let Some(mk) = read_mark(txn, id, &out) {
                marks.insert(id.to_owned(), mk);
            }
        }
    }

    let mut aliases = BTreeMap::new();
    if let Some(m) = txn.get_map("aliases") {
        for (id, out) in m.iter(txn) {
            if let Some(alias) = out_str(Some(out)) {
                if !alias.is_empty() {
                    aliases.insert(id.to_owned(), alias);
                }
            }
        }
    }

    let mark_of = WbBoard::index_marks(&marks);
    WbBoard {
        meta,
        cards,
        links,
        frames,
        ink,
        marks,
        aliases,
        mark_of,
    }
}

fn read_meta<T: ReadTxn>(txn: &T) -> WbMeta {
    let mut meta = WbMeta::default();
    let Some(m) = txn.get_map("meta") else {
        return meta;
    };
    if let Some(v) = out_i64(m.get(txn, "v")) {
        if v >= 0 {
            meta.v = v as u32;
        }
    }
    if let Some(created) = out_i64(m.get(txn, "created")) {
        meta.created = created;
    }
    if let Some(bg_s) = out_str(m.get(txn, "bg")) {
        if let Some(bg) = CanvasBg::from_str(&bg_s) {
            meta.bg = bg;
        }
    }
    if let Some(title) = out_str(m.get(txn, "title")) {
        if !title.is_empty() {
            meta.title = Some(title);
        }
    }
    if let Some(focus_out) = m.get(txn, "focus") {
        let j = out_to_json(txn, &focus_out);
        if let Some(obj) = j.as_object() {
            if let Some(target) = val_str(obj.get("target")) {
                if !target.is_empty() {
                    meta.focus = Some(BoardFocus {
                        target: target.to_owned(),
                        spotlight: obj.get("spotlight").and_then(Value::as_bool).unwrap_or(false),
                        at: val_i64(obj.get("at")).unwrap_or(0),
                        by: val_str(obj.get("by")).unwrap_or("").to_owned(),
                    });
                }
            }
        }
    }
    meta
}

fn read_card<T: ReadTxn>(txn: &T, id: &str, out: &Out) -> Option<WbCard> {
    let val = out_to_json(txn, out);
    let obj = val.as_object()?;

    let kind_s = val_str(obj.get("kind"))?;
    let kind = WbCardKind::from_str(kind_s)?;
    let x = val_f64(obj.get("x"))?;
    let y = val_f64(obj.get("y"))?;
    let w = val_f64(obj.get("w"))?;
    let h = val_f64(obj.get("h"))?;
    let z = val_i64(obj.get("z")).unwrap_or(0);
    let title = val_str(obj.get("title")).unwrap_or("").to_owned();

    let mut versions = Vec::new();
    if let Some(arr) = obj.get("versions").and_then(Value::as_array) {
        for item in arr {
            if let Some(v) = parse_version(item) {
                versions.push(v);
            }
        }
    }

    let viewport = obj.get("viewport").and_then(parse_device_viewport);
    let state = val_str(obj.get("state"))
        .and_then(WbCardState::from_str)
        .unwrap_or(WbCardState::Live);
    let tag = val_str(obj.get("tag")).map(str::to_owned);
    let frame = val_str(obj.get("frame")).map(str::to_owned);
    let placeholder = val_str(obj.get("placeholder")).map(str::to_owned);
    let snap = obj.get("snap").and_then(parse_card_snap);
    let pin = obj.get("pin").and_then(Value::as_bool).unwrap_or(false);
    let by = val_str(obj.get("by")).unwrap_or("").to_owned();
    let fit = obj.get("fit").and_then(Value::as_bool).unwrap_or(false);
    let sized = obj.get("sized").and_then(Value::as_bool).unwrap_or(false);
    let scale = val_f64(obj.get("scale")).filter(|&s| s > 0.0);
    let colour = val_str(obj.get("colour")).and_then(FrameColour::from_yjs_str);
    let rune_kind = val_str(obj.get("rune_kind")).map(str::to_owned);

    Some(WbCard {
        id: id.to_owned(),
        kind,
        x,
        y,
        w,
        h,
        z,
        title,
        versions,
        viewport,
        state,
        tag,
        frame,
        placeholder,
        snap,
        pin,
        by,
        fit,
        sized,
        scale,
        colour,
        rune_kind,
    })
}

fn parse_version(v: &Value) -> Option<WbVersion> {
    let obj = v.as_object()?;
    let source_val = obj.get("source")?;
    let source = parse_source(source_val)?;
    let at = val_i64(obj.get("at")).unwrap_or(0);
    let by = val_str(obj.get("by")).unwrap_or("").to_owned();
    let note = val_str(obj.get("note")).map(str::to_owned);
    Some(WbVersion {
        source,
        at,
        by,
        note,
    })
}

fn parse_source(v: &Value) -> Option<WbSource> {
    // Try serde direct parse first; fallback to lenient manual parse for older/mixed numeric fields.
    if let Ok(src) = serde_json::from_value::<WbSource>(v.clone()) {
        return Some(src);
    }
    let obj = v.as_object()?;
    let tag = val_str(obj.get("t"))?;
    match tag {
        "page" => Some(WbSource::Page {
            session: val_str(obj.get("session")).map(str::to_owned),
            call_id: val_str(obj.get("call_id"))?.to_owned(),
        }),
        "diagram" => Some(WbSource::Diagram {
            lang: val_str(obj.get("lang"))
                .and_then(DiagramLang::from_str)
                .unwrap_or(DiagramLang::Mermaid),
            code: val_str(obj.get("code")).unwrap_or("").to_owned(),
        }),
        "note" => Some(WbSource::Note {
            doc: val_str(obj.get("doc"))?.to_owned(),
        }),
        "excerpt" => Some(WbSource::Excerpt {
            path: val_str(obj.get("path")).unwrap_or("").to_owned(),
            start: val_i64(obj.get("start")).unwrap_or(1).max(0) as u32,
            end: val_i64(obj.get("end")).unwrap_or(1).max(0) as u32,
            text: val_str(obj.get("text")).unwrap_or("").to_owned(),
            lang: val_str(obj.get("lang")).map(str::to_owned),
        }),
        "diff" => Some(WbSource::Diff {
            session: val_str(obj.get("session")).map(str::to_owned),
            spec: obj.get("spec").cloned().unwrap_or(Value::Null),
            frozen: obj.get("frozen").and_then(|f| {
                let fo = f.as_object()?;
                Some(ArtifactRef {
                    session: val_str(fo.get("session")).unwrap_or("").to_owned(),
                    call_id: val_str(fo.get("call_id"))?.to_owned(),
                })
            }),
            as_of: val_i64(obj.get("as_of")),
        }),
        "terminal" => Some(WbSource::Terminal {
            session: val_str(obj.get("session")).map(str::to_owned),
            job: val_str(obj.get("job"))?.to_owned(),
        }),
        "web" => Some(WbSource::Web {
            url: val_str(obj.get("url"))?.to_owned(),
        }),
        "image" => Some(WbSource::Image {
            session: val_str(obj.get("session")).map(str::to_owned),
            call_id: val_str(obj.get("call_id")).map(str::to_owned),
            path: val_str(obj.get("path")).map(str::to_owned),
            blob: val_str(obj.get("blob")).map(str::to_owned),
        }),
        "sticky" => Some(WbSource::Sticky {
            text: val_str(obj.get("text")).unwrap_or("").to_owned(),
        }),
        "session" => Some(WbSource::Session {
            session: val_str(obj.get("session"))?.to_owned(),
        }),
        "view" => Some(WbSource::View {
            path: val_str(obj.get("path"))?.to_owned(),
        }),
        "task" => Some(WbSource::Task {
            task: val_str(obj.get("task"))?.to_owned(),
        }),
        "deck" => Some(WbSource::Deck {
            deck: val_str(obj.get("deck"))?.to_owned(),
            section: val_str(obj.get("section")).map(str::to_owned),
            snapshot_id: val_str(obj.get("snapshot_id")).map(str::to_owned),
        }),
        "model" => Some(WbSource::Model {
            artifact: val_str(obj.get("artifact"))?.to_owned(),
            view: val_str(obj.get("view")).map(str::to_owned),
            height: val_i64(obj.get("height")).filter(|&h| h > 0).map(|h| h as u32),
        }),
        _ => None,
    }
}

fn parse_device_viewport(v: &Value) -> Option<DeviceViewport> {
    let obj = v.as_object()?;
    let preset = val_str(obj.get("preset")).and_then(DevicePreset::from_str)?;
    let w = val_f64(obj.get("w"))?;
    let h = val_f64(obj.get("h"))?;
    Some(DeviceViewport { preset, w, h })
}

fn parse_card_snap(v: &Value) -> Option<CardSnap> {
    let obj = v.as_object()?;
    let ver = val_i64(obj.get("v"))?;
    let at = val_i64(obj.get("at")).unwrap_or(0);
    let theme = val_str(obj.get("theme")).unwrap_or("dark").to_owned();
    Some(CardSnap {
        v: ver.max(0) as u32,
        at,
        theme,
    })
}

fn read_link<T: ReadTxn>(txn: &T, id: &str, out: &Out) -> Option<WbLink> {
    let val = out_to_json(txn, out);
    let obj = val.as_object()?;
    let from = val_str(obj.get("from"))?.to_owned();
    let to = val_str(obj.get("to"))?.to_owned();
    let from_port = val_str(obj.get("from_port")).and_then(Port::from_yjs_str);
    let to_port = val_str(obj.get("to_port")).and_then(Port::from_yjs_str);
    let label = val_str(obj.get("label")).map(str::to_owned);
    let style = val_str(obj.get("style"))
        .and_then(LinkStyle::from_str)
        .unwrap_or(LinkStyle::Solid);
    let arrow = val_str(obj.get("arrow"))
        .and_then(LinkArrow::from_str)
        .unwrap_or(LinkArrow::End);
    let by = val_str(obj.get("by")).unwrap_or("").to_owned();
    let sync = val_str(obj.get("sync")).and_then(LinkSync::from_str);
    Some(WbLink {
        id: id.to_owned(),
        from,
        to,
        from_port,
        to_port,
        label,
        style,
        arrow,
        by,
        sync,
    })
}

fn read_frame<T: ReadTxn>(txn: &T, id: &str, out: &Out) -> Option<WbFrame> {
    let val = out_to_json(txn, out);
    let obj = val.as_object()?;
    let x = val_f64(obj.get("x"))?;
    let y = val_f64(obj.get("y"))?;
    let w = val_f64(obj.get("w"))?;
    let h = val_f64(obj.get("h"))?;
    let title = val_str(obj.get("title")).unwrap_or("").to_owned();
    let colour = val_str(obj.get("colour"))
        .and_then(FrameColour::from_yjs_str)
        .unwrap_or(FrameColour::Neutral);
    let preset = val_str(obj.get("preset")).and_then(DevicePreset::from_str);
    let by = val_str(obj.get("by")).unwrap_or("").to_owned();
    Some(WbFrame {
        id: id.to_owned(),
        title,
        x,
        y,
        w,
        h,
        colour,
        preset,
        by,
    })
}

fn read_stroke<T: ReadTxn>(txn: &T, id: &str, out: &Out) -> Option<WbStroke> {
    // Strokes are written as plain `Any::Map` with `pts: Any::Buffer(Uint8Array)`.
    // Handle both plain `Any::Map` and nested `Y.Map` defensively.
    match out {
        Out::Any(Any::Map(m)) => read_stroke_from_any_map(id, m),
        Out::YMap(m) => {
            let mut map = HashMap::new();
            for (k, v) in m.iter(txn) {
                if let Out::Any(a) = v {
                    map.insert(k.to_owned(), a);
                }
            }
            read_stroke_from_any_map(id, &map)
        }
        _ => None,
    }
}

fn read_stroke_from_any_map(id: &str, m: &HashMap<String, Any>) -> Option<WbStroke> {
    let pts = any_bytes(m.get("pts"))?;
    let n = any_i64(m.get("n")).unwrap_or((pts.len() / 6) as i64).max(0) as u32;
    let o = any_pair(m.get("o")).unwrap_or([0.0, 0.0]);
    let bb = any_box(m.get("bb"))?;
    let tool = any_str(m.get("tool")).unwrap_or_else(|| "pen".to_owned());
    let colour = any_str(m.get("colour"))
        .filter(|c| InkColour::from_yjs_str(c).is_some() || is_hex_colour(c))
        .unwrap_or_else(|| "ink".to_owned());
    let width = any_f64(m.get("width")).filter(|&w| w > 0.0).unwrap_or(2.0);
    let p = if any_i64(m.get("p")).unwrap_or(0) != 0 { 1 } else { 0 };
    let card = any_str(m.get("card"));
    let ver = any_i64(m.get("ver")).filter(|&v| v > 0).map(|v| v as u32);
    let cs = any_pair(m.get("cs"));
    let at = any_i64(m.get("at")).unwrap_or(0);
    let by = any_str(m.get("by")).unwrap_or_default();

    Some(WbStroke {
        id: id.to_owned(),
        pts,
        n,
        o,
        bb,
        tool,
        colour,
        width,
        p,
        card,
        ver,
        cs,
        at,
        by,
    })
}

fn read_mark<T: ReadTxn>(txn: &T, id: &str, out: &Out) -> Option<WbMark> {
    let val = out_to_json(txn, out);
    let obj = val.as_object()?;
    let bb = val_box(obj.get("bb"))?;
    let state = val_str(obj.get("state")).and_then(MarkState::from_str)?;
    let strokes = obj
        .get("strokes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let card = val_str(obj.get("card")).map(str::to_owned);
    let ver = val_i64(obj.get("ver")).filter(|&v| v > 0).map(|v| v as u32);
    let region = obj.get("region").and_then(parse_mark_region);
    let hw = val_str(obj.get("hw")).map(str::to_owned);
    let sent_at = val_i64(obj.get("sent_at")).unwrap_or(0);
    let to = obj.get("to").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    let blob = obj.get("blob").and_then(Value::as_bool).unwrap_or(false);
    let baked = obj.get("baked").and_then(Value::as_bool).unwrap_or(false);
    let by = val_str(obj.get("by")).unwrap_or("").to_owned();

    Some(WbMark {
        id: id.to_owned(),
        strokes,
        card,
        ver,
        bb,
        state,
        region,
        hw,
        sent_at,
        to,
        blob,
        baked,
        by,
    })
}

fn parse_mark_region(v: &Value) -> Option<MarkRegion> {
    let obj = v.as_object()?;
    let kind = val_str(obj.get("kind")).and_then(RegionKind::from_str)?;
    let label = val_str(obj.get("label")).unwrap_or("").to_owned();
    let selector = val_str(obj.get("selector")).map(str::to_owned);
    let role = val_str(obj.get("role")).map(str::to_owned);
    let rect = val_box(obj.get("rect"));
    let lines = obj.get("lines").and_then(Value::as_array).and_then(|arr| {
        if arr.len() < 2 {
            return None;
        }
        let a = val_i64(arr.get(0))?.max(0) as u32;
        let b = val_i64(arr.get(1))?.max(0) as u32;
        Some([a, b])
    });
    Some(MarkRegion {
        kind,
        label,
        selector,
        role,
        rect,
        lines,
    })
}

// ============================================================================
// Projection `WbBoard` -> frozen `Board`
// ============================================================================

/// Project a full-fidelity `WbBoard` into the frozen Rune [`Board`] consumed by all UI lanes.
pub fn board_from_wb(wb: &WbBoard, fallback_title: &str) -> Board {
    let mut cards = BTreeMap::new();
    for (id, wc) in &wb.cards {
        // Archived cards stay in Yjs (so undo/restore works) but are hidden from the canvas.
        if wc.state == WbCardState::Archived {
            continue;
        }
        cards.insert(id.clone(), project_card(wc));
    }

    let mut frames = BTreeMap::new();
    for (id, wf) in &wb.frames {
        frames.insert(
            id.clone(),
            Frame {
                id: wf.id.clone(),
                title: wf.title.clone(),
                x: wf.x,
                y: wf.y,
                w: wf.w,
                h: wf.h,
                z: FRAME_Z,
                colour: wf.colour,
            },
        );
    }

    let mut links = BTreeMap::new();
    for (id, wl) in &wb.links {
        let (auto_from, auto_to) = match (cards.get(&wl.from), cards.get(&wl.to)) {
            (Some(a), Some(b)) => facing_ports(a, b),
            _ => (Port::East, Port::West),
        };
        links.insert(
            id.clone(),
            Link {
                id: wl.id.clone(),
                from_id: wl.from.clone(),
                from_port: wl.from_port.unwrap_or(auto_from),
                to_id: wl.to.clone(),
                to_port: wl.to_port.unwrap_or(auto_to),
                label: wl.label.clone(),
            },
        );
    }

    let mut ink = BTreeMap::new();
    for (id, ws) in &wb.ink {
        let mut pts = unpack_simple_points(ws.o, &ws.pts);
        // Transform card-anchored stroke points into world coordinates for rendering.
        if let Some(card_id) = &ws.card {
            if let Some(card) = cards.get(card_id) {
                let (sx, sy) = scale_of(ws.cs, card.w, card.h);
                for p in &mut pts {
                    p[0] = card.x + p[0] * sx;
                    p[1] = card.y + p[1] * sy;
                }
            } else {
                // Anchored card is archived or missing — omit from visible board.
                continue;
            }
        }
        ink.insert(
            id.clone(),
            InkStroke {
                id: ws.id.clone(),
                tool: InkTool::from_yjs_str(&ws.tool).unwrap_or(InkTool::Pen),
                colour: InkColour::from_yjs_str(&ws.colour).unwrap_or(InkColour::Ink),
                width: ws.width,
                points: pts,
            },
        );
    }

    let mut marks = BTreeMap::new();
    for (id, wm) in &wb.marks {
        if let Ok(v) = serde_json::to_value(wm) {
            marks.insert(id.clone(), v);
        }
    }

    let title = wb
        .meta
        .title
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());

    Board {
        schema: wb.meta.v,
        title,
        cards,
        frames,
        links,
        ink,
        marks,
        aliases: wb.aliases.clone(),
    }
}

fn project_card(wc: &WbCard) -> Card {
    let latest = wc.version_of(None);
    let (kind, body) = match latest.map(|v| &v.source) {
        Some(WbSource::Sticky { text }) => (CardKind::Sticky, text.clone()),
        Some(WbSource::Diagram { lang, code }) => (
            CardKind::Diagram {
                lang: lang.as_str().to_owned(),
            },
            code.clone(),
        ),
        Some(WbSource::Excerpt {
            path,
            start,
            end,
            text,
            lang,
        }) => (
            CardKind::Excerpt {
                path: path.clone(),
                start: *start,
                end: *end,
                lang: lang.clone(),
            },
            text.clone(),
        ),
        Some(WbSource::Note { doc }) => (
            CardKind::Note {
                doc_id: doc.clone(),
            },
            String::new(),
        ),
        Some(WbSource::Page { session, call_id }) => {
            let doc_id = match session {
                Some(s) if !s.is_empty() => format!("{s}:{call_id}"),
                _ => call_id.clone(),
            };
            (CardKind::Page { doc_id }, String::new())
        }
        Some(WbSource::Image {
            session,
            call_id,
            path,
            blob,
        }) => {
            let url = path.clone().or_else(|| {
                call_id.as_ref().map(|cid| match session {
                    Some(s) if !s.is_empty() => format!("artifact://{s}/{cid}"),
                    _ => format!("artifact://{cid}"),
                })
            });
            let caption = latest.and_then(|v| v.note.clone()).unwrap_or_default();
            (
                CardKind::Image {
                    blob_id: blob.clone(),
                    url,
                    caption,
                },
                String::new(),
            )
        }
        Some(WbSource::Task { task }) => (
            CardKind::Task {
                task_id: task.clone(),
            },
            String::new(),
        ),
        Some(WbSource::Web { url }) => (
            CardKind::Web {
                url: url.clone(),
                live: false,
            },
            String::new(),
        ),
        Some(WbSource::View { path }) => (
            CardKind::View {
                path: path.clone(),
                tile_kind: None,
            },
            String::new(),
        ),
        Some(WbSource::Deck { deck, section, .. }) => (
            CardKind::Deck {
                doc_id: deck.clone(),
                section: section.clone(),
            },
            String::new(),
        ),
        Some(WbSource::Session { session }) => (
            CardKind::Session {
                session_id: session.clone(),
            },
            String::new(),
        ),
        Some(WbSource::Terminal { job, .. }) => (
            CardKind::Terminal {
                pty_id: job.clone(),
            },
            String::new(),
        ),
        Some(WbSource::Diff { spec, .. }) => {
            let path = spec
                .get("path")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let base = spec
                .get("base")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let head = spec
                .get("head")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            (
                CardKind::Diff { path, base, head },
                serde_json::to_string(spec).unwrap_or_default(),
            )
        }
        Some(WbSource::Model { artifact, .. }) => (
            CardKind::Model {
                path: None,
                artifact_id: Some(artifact.clone()),
            },
            String::new(),
        ),
        None => fallback_kind_for_empty_versions(wc),
    };

    let state = if wc.placeholder.is_some() {
        CardState::AgentUpdating
    } else {
        CardState::Idle
    };

    Card {
        id: wc.id.clone(),
        kind,
        x: wc.x,
        y: wc.y,
        w: wc.w,
        h: wc.h,
        z: wc.z.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        title: wc.title.clone(),
        body,
        colour: wc.colour,
        frame_id: wc.frame.clone(),
        state,
    }
}

fn fallback_kind_for_empty_versions(wc: &WbCard) -> (CardKind, String) {
    let body = wc.placeholder.clone().unwrap_or_default();
    let kind = match wc.kind {
        WbCardKind::Sticky => CardKind::Sticky,
        WbCardKind::Diagram => CardKind::Diagram {
            lang: "mermaid".to_owned(),
        },
        WbCardKind::Excerpt => CardKind::Excerpt {
            path: String::new(),
            start: 1,
            end: 1,
            lang: None,
        },
        WbCardKind::Diff => CardKind::Diff {
            path: None,
            base: None,
            head: None,
        },
        WbCardKind::Note => CardKind::Note {
            doc_id: String::new(),
        },
        WbCardKind::Page => CardKind::Page {
            doc_id: String::new(),
        },
        WbCardKind::Terminal => CardKind::Terminal {
            pty_id: String::new(),
        },
        WbCardKind::Web => CardKind::Web {
            url: String::new(),
            live: false,
        },
        WbCardKind::Image => CardKind::Image {
            blob_id: None,
            url: None,
            caption: String::new(),
        },
        WbCardKind::Session => CardKind::Session {
            session_id: String::new(),
        },
        WbCardKind::View => CardKind::View {
            path: String::new(),
            tile_kind: None,
        },
        WbCardKind::Task => CardKind::Task {
            task_id: String::new(),
        },
        WbCardKind::Deck => CardKind::Deck {
            doc_id: String::new(),
            section: None,
        },
        WbCardKind::Model => CardKind::Model {
            path: None,
            artifact_id: None,
        },
    };
    (kind, body)
}

// ============================================================================
// Exact `WB_SCHEMA = 1` Yjs writers
// ============================================================================

/// Convert a Rune [`Card`] into a canonical `WB_SCHEMA = 1` [`WbSource`] and [`WbCardKind`].
pub fn card_to_wb_source(card: &Card) -> (WbCardKind, WbSource, Option<String>) {
    match &card.kind {
        CardKind::Sticky => (
            WbCardKind::Sticky,
            WbSource::Sticky {
                text: card.body.clone(),
            },
            None,
        ),
        CardKind::Diagram { lang } => (
            WbCardKind::Diagram,
            WbSource::Diagram {
                lang: super::model::DiagramLang::from_str(lang)
                    .unwrap_or(super::model::DiagramLang::Mermaid),
                code: card.body.clone(),
            },
            None,
        ),
        CardKind::Excerpt {
            path,
            start,
            end,
            lang,
        } => (
            WbCardKind::Excerpt,
            WbSource::Excerpt {
                path: path.clone(),
                start: *start,
                end: *end,
                text: card.body.clone(),
                lang: lang.clone(),
            },
            None,
        ),
        CardKind::Diff { path, base, head } => {
            let spec = serde_json::from_str::<serde_json::Value>(&card.body).unwrap_or_else(|_| {
                let mut m = serde_json::Map::new();
                if let Some(p) = path {
                    m.insert("path".to_owned(), serde_json::Value::String(p.clone()));
                }
                if let Some(b) = base {
                    m.insert("base".to_owned(), serde_json::Value::String(b.clone()));
                }
                if let Some(h) = head {
                    m.insert("head".to_owned(), serde_json::Value::String(h.clone()));
                }
                serde_json::Value::Object(m)
            });
            (
                WbCardKind::Diff,
                WbSource::Diff {
                    session: None,
                    spec,
                    frozen: None,
                    as_of: None,
                },
                None,
            )
        }
        CardKind::Note { doc_id } => (
            WbCardKind::Note,
            WbSource::Note {
                doc: doc_id.clone(),
            },
            None,
        ),
        CardKind::Page { doc_id } => {
            if let Some((session, call_id)) = doc_id.split_once(':') {
                (
                    WbCardKind::Page,
                    WbSource::Page {
                        session: if session.is_empty() {
                            None
                        } else {
                            Some(session.to_owned())
                        },
                        call_id: call_id.to_owned(),
                    },
                    None,
                )
            } else {
                (
                    WbCardKind::Page,
                    WbSource::Page {
                        session: None,
                        call_id: doc_id.clone(),
                    },
                    None,
                )
            }
        }
        CardKind::Terminal { pty_id } => (
            WbCardKind::Terminal,
            WbSource::Terminal {
                session: None,
                job: pty_id.clone(),
            },
            None,
        ),
        CardKind::Web { url, .. } => (
            WbCardKind::Web,
            WbSource::Web { url: url.clone() },
            None,
        ),
        CardKind::Image {
            blob_id,
            url,
            caption: _,
        } => {
            let (session, call_id, path) = match url {
                Some(u) if u.starts_with("artifact://") => {
                    let rest = &u["artifact://".len()..];
                    if let Some((s, cid)) = rest.split_once('/') {
                        (Some(s.to_owned()), Some(cid.to_owned()), None)
                    } else {
                        (None, Some(rest.to_owned()), None)
                    }
                }
                other => (None, None, other.clone()),
            };
            (
                WbCardKind::Image,
                WbSource::Image {
                    session,
                    call_id,
                    path,
                    blob: blob_id.clone(),
                },
                None,
            )
        }
        CardKind::Session { session_id } => (
            WbCardKind::Session,
            WbSource::Session {
                session: session_id.clone(),
            },
            None,
        ),
        CardKind::View { path, .. } => (
            WbCardKind::View,
            WbSource::View { path: path.clone() },
            None,
        ),
        CardKind::Task { task_id } => (
            WbCardKind::Task,
            WbSource::Task {
                task: task_id.clone(),
            },
            None,
        ),
        CardKind::Deck { doc_id, section } => (
            WbCardKind::Deck,
            WbSource::Deck {
                deck: doc_id.clone(),
                section: section.clone(),
                snapshot_id: None,
            },
            None,
        ),
        CardKind::Model { path, artifact_id } => (
            WbCardKind::Model,
            WbSource::Model {
                artifact: artifact_id
                    .clone()
                    .or_else(|| path.clone())
                    .unwrap_or_default(),
                view: None,
                height: None,
            },
            None,
        ),
    }
}

/// Build a `WbCard` from a Rune [`Card`] for writing a brand-new card entry to Yjs.
pub fn card_to_wb_card(card: &Card, by: &str, at: i64) -> WbCard {
    let (kind, source, rune_kind) = card_to_wb_source(card);
    let note = match &card.kind {
        CardKind::Image { caption, .. } if !caption.is_empty() => Some(caption.clone()),
        _ => None,
    };
    let versions = vec![WbVersion {
        source,
        at,
        by: by.to_owned(),
        note,
    }];
    WbCard {
        id: card.id.clone(),
        kind,
        x: card.x,
        y: card.y,
        w: card.w,
        h: card.h,
        z: card.z as i64,
        title: card.title.clone(),
        versions,
        viewport: None,
        state: WbCardState::Live,
        tag: None,
        frame: card.frame_id.clone(),
        placeholder: if card.state == CardState::AgentUpdating {
            Some(if card.body.is_empty() {
                "building…".to_owned()
            } else {
                card.body.clone()
            })
        } else {
            None
        },
        snap: None,
        pin: false,
        by: by.to_owned(),
        fit: kind.fits_content(),
        sized: false,
        scale: None,
        colour: card.colour,
        rune_kind,
    }
}

/// Build the `Y.Map` fields for a `WbCard` entry (matching `crates/document/src/wb/model.rs::card_fields`).
pub fn wb_card_fields(c: &WbCard) -> Vec<(&'static str, In)> {
    let mut f: Vec<(&'static str, In)> = vec![
        ("kind", In::Any(Any::from(c.kind.as_str()))),
        ("x", In::Any(Any::from(c.x))),
        ("y", In::Any(Any::from(c.y))),
        ("w", In::Any(Any::from(c.w))),
        ("h", In::Any(Any::from(c.h))),
        ("z", In::Any(Any::from(c.z as f64))),
        ("title", In::Any(Any::from(c.title.as_str()))),
        (
            "versions",
            In::Array(ArrayPrelim::from(
                c.versions
                    .iter()
                    .map(|v| In::Any(plain(v)))
                    .collect::<Vec<_>>(),
            )),
        ),
        ("state", In::Any(Any::from(c.state.as_str()))),
        ("by", In::Any(Any::from(c.by.as_str()))),
    ];
    if let Some(vp) = &c.viewport {
        f.push(("viewport", In::Any(plain(vp))));
    }
    if let Some(tag) = &c.tag {
        f.push(("tag", In::Any(Any::from(tag.as_str()))));
    }
    if let Some(frame) = &c.frame {
        f.push(("frame", In::Any(Any::from(frame.as_str()))));
    }
    if let Some(ph) = &c.placeholder {
        f.push(("placeholder", In::Any(Any::from(ph.as_str()))));
    }
    if let Some(snap) = &c.snap {
        f.push(("snap", In::Any(plain(snap))));
    }
    if c.pin {
        f.push(("pin", In::Any(Any::Bool(true))));
    }
    if c.fit {
        f.push(("fit", In::Any(Any::Bool(true))));
    }
    if c.sized {
        f.push(("sized", In::Any(Any::Bool(true))));
    }
    if let Some(scale) = c.scale {
        f.push(("scale", In::Any(Any::from(scale))));
    }
    if let Some(colour) = c.colour {
        f.push(("colour", In::Any(Any::from(colour.to_yjs_str()))));
    }
    if let Some(rk) = &c.rune_kind {
        f.push(("rune_kind", In::Any(Any::from(rk.as_str()))));
    }
    f
}

/// Write a brand-new `WbCard` into the `cards` root map.
pub fn write_wb_card(maps: &WbMaps, txn: &mut TransactionMut<'_>, c: &WbCard) {
    maps.put_map(txn, "cards", &c.id, wb_card_fields(c));
}

/// Append a [`WbVersion`] onto an existing card's `versions` `Y.Array`.
pub fn push_wb_version(
    maps: &WbMaps,
    txn: &mut TransactionMut<'_>,
    card_id: &str,
    version: &WbVersion,
) -> bool {
    if let Some(arr) = maps.card_versions(txn, card_id) {
        arr.push_back(txn, plain(version));
        return true;
    }
    let Some(m) = maps.entry(txn, "cards", card_id) else {
        return false;
    };
    let arr = ArrayPrelim::from(vec![In::Any(plain(version))]);
    m.insert(txn, "versions", arr);
    true
}

/// Build the `Y.Map` fields for a `WbFrame` entry.
pub fn wb_frame_fields(fr: &WbFrame) -> Vec<(&'static str, In)> {
    let mut f: Vec<(&'static str, In)> = vec![
        ("title", In::Any(Any::from(fr.title.as_str()))),
        ("x", In::Any(Any::from(fr.x))),
        ("y", In::Any(Any::from(fr.y))),
        ("w", In::Any(Any::from(fr.w))),
        ("h", In::Any(Any::from(fr.h))),
        ("colour", In::Any(Any::from(fr.colour.to_yjs_str()))),
        ("by", In::Any(Any::from(fr.by.as_str()))),
    ];
    if let Some(preset) = fr.preset {
        f.push(("preset", In::Any(Any::from(preset.as_str()))));
    }
    f
}

/// Write a `WbFrame` into the `frames` root map.
pub fn write_wb_frame(maps: &WbMaps, txn: &mut TransactionMut<'_>, fr: &WbFrame) {
    maps.put_map(txn, "frames", &fr.id, wb_frame_fields(fr));
}

/// Convert a Rune [`Frame`] into a `WbFrame`.
pub fn frame_to_wb_frame(fr: &Frame, by: &str) -> WbFrame {
    WbFrame {
        id: fr.id.clone(),
        title: fr.title.clone(),
        x: fr.x,
        y: fr.y,
        w: fr.w,
        h: fr.h,
        colour: fr.colour,
        preset: None,
        by: by.to_owned(),
    }
}

/// Build the `Y.Map` fields for a `WbLink` entry.
pub fn wb_link_fields(l: &WbLink) -> Vec<(&'static str, In)> {
    let mut f: Vec<(&'static str, In)> = vec![
        ("from", In::Any(Any::from(l.from.as_str()))),
        ("to", In::Any(Any::from(l.to.as_str()))),
        ("style", In::Any(Any::from(l.style.as_str()))),
        ("arrow", In::Any(Any::from(l.arrow.as_str()))),
        ("by", In::Any(Any::from(l.by.as_str()))),
    ];
    if let Some(p) = l.from_port {
        f.push(("from_port", In::Any(Any::from(p.to_yjs_str()))));
    }
    if let Some(p) = l.to_port {
        f.push(("to_port", In::Any(Any::from(p.to_yjs_str()))));
    }
    if let Some(label) = &l.label {
        if !label.is_empty() {
            f.push(("label", In::Any(Any::from(label.as_str()))));
        }
    }
    if let Some(sync) = l.sync {
        f.push(("sync", In::Any(Any::from(sync.as_str()))));
    }
    f
}

/// Write a `WbLink` into the `links` root map.
pub fn write_wb_link(maps: &WbMaps, txn: &mut TransactionMut<'_>, l: &WbLink) {
    maps.put_map(txn, "links", &l.id, wb_link_fields(l));
}

/// Convert a Rune [`Link`] into a `WbLink`.
pub fn link_to_wb_link(l: &Link, by: &str) -> WbLink {
    WbLink {
        id: l.id.clone(),
        from: l.from_id.clone(),
        to: l.to_id.clone(),
        from_port: Some(l.from_port),
        to_port: Some(l.to_port),
        label: l.label.clone().filter(|s| !s.is_empty()),
        style: LinkStyle::Solid,
        arrow: LinkArrow::End,
        by: by.to_owned(),
        sync: None,
    }
}

/// Convert a Rune world-space [`InkStroke`] into a packed `WB_SCHEMA = 1` [`WbStroke`],
/// automatically anchoring to the topmost card containing ≥ 60% of its length (`ink/anchor.ts`).
pub fn ink_stroke_to_wb_stroke(
    stroke: &InkStroke,
    board: &Board,
    wb: Option<&WbBoard>,
    by: &str,
    at: i64,
) -> WbStroke {
    let anchor = anchor_card_of(&stroke.points, board.cards.values());
    let (pts_in_frame, card_id, ver, cs) = if let Some(card) = anchor {
        let local: Vec<[f64; 3]> = stroke
            .points
            .iter()
            .map(|&[x, y, p]| [x - card.x, y - card.y, p])
            .collect();
        let ver = wb
            .and_then(|b| b.cards.get(&card.id))
            .map(|wc| wc.versions.len().max(1) as u32)
            .or(Some(1));
        (
            local,
            Some(card.id.clone()),
            ver,
            Some([card.w, card.h]),
        )
    } else {
        (stroke.points.clone(), None, None, None)
    };

    let origin = pts_in_frame
        .first()
        .map(|p| [p[0], p[1]])
        .unwrap_or([0.0, 0.0]);
    let packed = pack_simple_points(origin, &pts_in_frame);
    let bb = stroke_bbox(&pts_in_frame, stroke.width * 0.5);
    let has_pressure = pts_in_frame
        .iter()
        .any(|p| (p[2] - 0.5).abs() > 0.01);

    WbStroke {
        id: stroke.id.clone(),
        pts: packed,
        n: pts_in_frame.len() as u32,
        o: origin,
        bb,
        tool: stroke.tool.to_yjs_str().to_owned(),
        colour: stroke.colour.to_yjs_str().to_owned(),
        width: stroke.width,
        p: if has_pressure { 1 } else { 0 },
        card: card_id,
        ver,
        cs,
        at,
        by: by.to_owned(),
    }
}

/// Convert a [`WbStroke`] into the plain `Any::Map` stored under `ink[id]` (`ink/stroke.ts` `strokeValue`).
pub fn wb_stroke_to_any(s: &WbStroke) -> Any {
    let mut m: HashMap<String, Any> = HashMap::with_capacity(14);
    m.insert("pts".to_owned(), Any::Buffer(s.pts.clone().into()));
    m.insert("n".to_owned(), Any::from(s.n as f64));
    m.insert("o".to_owned(), plain(&s.o));
    m.insert("bb".to_owned(), plain(&s.bb));
    m.insert("tool".to_owned(), Any::from(s.tool.as_str()));
    m.insert("colour".to_owned(), Any::from(s.colour.as_str()));
    m.insert("width".to_owned(), Any::from(s.width));
    m.insert("p".to_owned(), Any::from(s.p as f64));
    m.insert("at".to_owned(), Any::from(s.at as f64));
    m.insert("by".to_owned(), Any::from(s.by.as_str()));
    if let Some(card) = &s.card {
        m.insert("card".to_owned(), Any::from(card.as_str()));
    }
    if let Some(ver) = s.ver {
        m.insert("ver".to_owned(), Any::from(ver as f64));
    }
    if let Some(cs) = s.cs {
        m.insert("cs".to_owned(), plain(&cs));
    }
    Any::Map(Arc::new(m))
}

/// Write a `WbStroke` into the `ink` root map.
pub fn write_wb_stroke(maps: &WbMaps, txn: &mut TransactionMut<'_>, s: &WbStroke) {
    maps.set_stroke(txn, &s.id, wb_stroke_to_any(s));
}

/// Build the `Y.Map` fields for a `WbMark` entry.
pub fn wb_mark_fields(m: &WbMark) -> Vec<(&'static str, In)> {
    let mut f: Vec<(&'static str, In)> = vec![
        ("strokes", In::Any(plain(&m.strokes))),
        ("bb", In::Any(plain(&m.bb))),
        ("state", In::Any(Any::from(m.state.as_str()))),
        ("sent_at", In::Any(Any::from(m.sent_at as f64))),
        ("by", In::Any(Any::from(m.by.as_str()))),
    ];
    if let Some(card) = &m.card {
        f.push(("card", In::Any(Any::from(card.as_str()))));
    }
    if let Some(ver) = m.ver {
        f.push(("ver", In::Any(Any::from(ver as f64))));
    }
    if let Some(region) = &m.region {
        f.push(("region", In::Any(plain(region))));
    }
    if let Some(hw) = &m.hw {
        f.push(("hw", In::Any(Any::from(hw.as_str()))));
    }
    if let Some(to) = &m.to {
        f.push(("to", In::Any(plain(to))));
    }
    if m.blob {
        f.push(("blob", In::Any(Any::Bool(true))));
    }
    if m.baked {
        f.push(("baked", In::Any(Any::Bool(true))));
    }
    f
}

/// Write a `WbMark` into the `marks` root map.
pub fn write_wb_mark(maps: &WbMaps, txn: &mut TransactionMut<'_>, m: &WbMark) {
    maps.put_map(txn, "marks", &m.id, wb_mark_fields(m));
}

// ============================================================================
// Spatial & Frame-Membership Helpers (`canvas/binding.ts`)
// ============================================================================

/// Facing ports between two cards (`canvas/binding.ts` `facing`).
pub fn facing(a: &Card, b: &Card) -> (Port, Port) {
    facing_ports(a, b)
}

/// Convert a child-relative position inside `parent_id` back to absolute canvas coordinates.
pub fn to_absolute(
    frames: &BTreeMap<String, Frame>,
    parent_id: Option<&str>,
    x: f64,
    y: f64,
) -> (f64, f64) {
    let Some(pid) = parent_id else {
        return (x, y);
    };
    let Some(f) = frames.get(pid) else {
        return (x, y);
    };
    (x + f.x, y + f.y)
}

/// Convert an absolute canvas position to coordinates relative to `parent_id`.
pub fn to_parent_relative(
    frames: &BTreeMap<String, Frame>,
    parent_id: Option<&str>,
    x: f64,
    y: f64,
) -> (f64, f64) {
    let Some(pid) = parent_id else {
        return (x, y);
    };
    let Some(f) = frames.get(pid) else {
        return (x, y);
    };
    (x - f.x, y - f.y)
}

/// Frame containing point `(x, y)` (smallest area wins when frames overlap), matching `binding.ts` `frameAt`.
pub fn frame_at<'a>(
    frames: impl IntoIterator<Item = &'a Frame>,
    x: f64,
    y: f64,
) -> Option<&'a Frame> {
    let mut best: Option<&'a Frame> = None;
    let mut best_area = f64::INFINITY;
    for f in frames {
        if x >= f.x && x <= f.x + f.w && y >= f.y && y <= f.y + f.h {
            let area = f.w * f.h;
            if area < best_area {
                best_area = area;
                best = Some(f);
            }
        }
    }
    best
}

/// Compute the bounding box for a new frame wrapping `cards` with `FRAME_PAD` and top `FRAME_BAND`.
pub fn frame_around(cards: &[&Card]) -> Option<BoxRect> {
    if cards.is_empty() {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for c in cards {
        min_x = min_x.min(c.x);
        min_y = min_y.min(c.y);
        max_x = max_x.max(c.x + c.w);
        max_y = max_y.max(c.y + c.h);
    }
    Some([
        min_x - FRAME_PAD,
        min_y - FRAME_PAD - FRAME_BAND,
        (max_x - min_x) + FRAME_PAD * 2.0,
        (max_y - min_y) + FRAME_PAD * 2.0 + FRAME_BAND,
    ])
}

/// Membership changes when a frame is resized (`canvas/binding.ts` `resizeMembership`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResizeMembership {
    /// Cards newly enclosed by the resized frame (`frame` set to this frame's id).
    pub adopted: Vec<String>,
    /// Cards formerly in this frame whose center/rect is no longer inside (`frame` cleared).
    pub released: Vec<String>,
}

/// Compute which cards enter or leave `frame_id` when its rect changes to `new_rect`.
///
/// Matches `canvas/binding.ts` `resizeMembership`:
/// - Loose cards (`frame_id == None`) whose center falls inside `new_rect` are adopted.
/// - Cards currently belonging to `frame_id` that no longer intersect `new_rect` (center outside)
///   are released.
pub fn resize_membership(
    board: &Board,
    frame_id: &str,
    new_rect: BoxRect,
) -> ResizeMembership {
    let mut res = ResizeMembership::default();
    for card in board.cards.values() {
        let (cx, cy) = card.center();
        let center_in = cx >= new_rect[0]
            && cx <= new_rect[0] + new_rect[2]
            && cy >= new_rect[1]
            && cy <= new_rect[1] + new_rect[3];
        if card.frame_id.as_deref() == Some(frame_id) {
            if !center_in && !contains(new_rect, card_box(card)) {
                res.released.push(card.id.clone());
            }
        } else if card.frame_id.is_none() && center_in {
            res.adopted.push(card.id.clone());
        }
    }
    res
}

/// A committed card move at drag-end (`canvas/binding.ts` `DragWrites`).
#[derive(Clone, Debug, PartialEq)]
pub struct CardMove {
    pub id: String,
    pub x: f64,
    pub y: f64,
    /// `Some(new_frame)` if frame membership changed; `None` if unchanged.
    pub frame: Option<Option<String>>,
}

/// A committed frame move at drag-end.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameMove {
    pub id: String,
    pub x: f64,
    pub y: f64,
}

/// Batch of card + frame updates produced by a drag interaction (`canvas/binding.ts` `dragEnd`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DragWrites {
    pub cards: Vec<CardMove>,
    pub frames: Vec<FrameMove>,
}

/// Compute the final Yjs writes for a drag of `moved_cards` and `moved_frames` by `(dx, dy)`.
///
/// Matches `canvas/binding.ts` `dragEnd`:
/// - Moving a frame also translates all of its member cards by `(dx, dy)` (without double-moving
///   cards that were also individually selected).
/// - Each dragged card's frame membership is re-evaluated against final frame rects using the
///   card's center (`frame_at`), unless its owning frame was dragged along with it.
pub fn drag_end(
    board: &Board,
    moved_card_ids: &BTreeSet<String>,
    moved_frame_ids: &BTreeSet<String>,
    dx: f64,
    dy: f64,
) -> DragWrites {
    let mut writes = DragWrites::default();
    if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
        return writes;
    }

    // Build final frame positions first so membership tests use post-drag frame rects.
    let mut final_frames: BTreeMap<String, Frame> = board.frames.clone();
    for fid in moved_frame_ids {
        if let Some(f) = final_frames.get_mut(fid) {
            f.x += dx;
            f.y += dy;
            writes.frames.push(FrameMove {
                id: fid.clone(),
                x: f.x,
                y: f.y,
            });
        }
    }

    // Collect every card moving either directly or as a child of a moving frame.
    let mut affected_cards: BTreeSet<String> = moved_card_ids.clone();
    for card in board.cards.values() {
        if let Some(fid) = &card.frame_id {
            if moved_frame_ids.contains(fid) {
                affected_cards.insert(card.id.clone());
            }
        }
    }

    for cid in affected_cards {
        let Some(card) = board.cards.get(&cid) else {
            continue;
        };
        let nx = card.x + dx;
        let ny = card.y + dy;

        // If the card's current frame moved with it, keep its membership unchanged.
        let moved_with_parent = card
            .frame_id
            .as_deref()
            .is_some_and(|fid| moved_frame_ids.contains(fid));

        let frame_change = if moved_with_parent {
            None
        } else {
            let cx = nx + card.w * 0.5;
            let cy = ny + card.h * 0.5;
            let target_frame = frame_at(final_frames.values(), cx, cy).map(|f| f.id.clone());
            if target_frame != card.frame_id {
                Some(target_frame)
            } else {
                None
            }
        };

        writes.cards.push(CardMove {
            id: cid,
            x: nx,
            y: ny,
            frame: frame_change,
        });
    }

    writes
}
