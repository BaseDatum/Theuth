//! OpenRPC discovery validation, schema-hash verification, and capability matching
//! (port of `rpc/discovery.ts`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rpc::sha256::sha256_hex;
use crate::rpc::topics::subscription_meta;

const REF_PREFIX: &str = "#/components/schemas/";
const REF_MAP_KEYS: &[&str] = &["properties", "patternProperties", "definitions", "$defs"];
const REF_CHILD_KEYS: &[&str] = &[
    "allOf",
    "anyOf",
    "oneOf",
    "items",
    "additionalProperties",
    "additionalItems",
    "not",
    "contains",
    "if",
    "then",
    "else",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredPlugin {
    pub name: String,
}

/// Reply of `rpc.capabilities`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub server_version: String,
    pub protocol_version: ProtocolVersion,
    pub schema_hash: String,
    pub plugins: Vec<DeclaredPlugin>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiscoveryPhase {
    #[default]
    Connecting,
    Discovering,
    Ready,
    Legacy,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveryInfo {
    pub title: String,
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MethodParam {
    pub name: String,
    pub required: bool,
    pub schema: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MethodResult {
    pub schema: Value,
    #[serde(rename = "x-theuth-receiverSchema")]
    pub receiver_schema: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MethodDescriptor {
    pub name: String,
    pub params: Vec<MethodParam>,
    pub result: MethodResult,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventDescriptor {
    pub topic: String,
    pub version: u32,
    pub schema: Value,
    #[serde(rename = "receiverSchema")]
    pub receiver_schema: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubscriptionDescriptor {
    pub subscribe: String,
    pub unsubscribe: String,
    pub notification: String,
    #[serde(rename = "itemSchema")]
    pub item_schema: Value,
    #[serde(rename = "receiverSchema")]
    pub receiver_schema: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheuthExtension {
    pub protocol_version: ProtocolVersion,
    pub plugins: Vec<String>,
    pub events: Vec<EventDescriptor>,
    pub subscriptions: Vec<SubscriptionDescriptor>,
}

#[derive(Clone, Debug)]
struct DiscoveryIndex {
    methods: HashMap<String, usize>,
    subscriptions: HashMap<String, usize>,
    topics: HashSet<String>,
}

/// Validated OpenRPC 1.3.2 discovery document with O(1) lookup indices.
#[derive(Clone, Debug)]
pub struct DiscoveryDocument {
    pub openrpc: String,
    pub info: DiscoveryInfo,
    pub methods: Vec<MethodDescriptor>,
    pub schemas: HashMap<String, Value>,
    pub x_theuth: TheuthExtension,
    index: DiscoveryIndex,
}

impl DiscoveryDocument {
    pub fn has_method(&self, name: &str) -> bool {
        self.index.methods.contains_key(name)
    }

    pub fn method(&self, name: &str) -> Option<&MethodDescriptor> {
        self.index.methods.get(name).map(|&i| &self.methods[i])
    }

    pub fn subscription(&self, subscribe: &str) -> Option<&SubscriptionDescriptor> {
        self.index
            .subscriptions
            .get(subscribe)
            .map(|&i| &self.x_theuth.subscriptions[i])
    }

    pub fn topics(&self) -> &HashSet<String> {
        &self.index.topics
    }
}

/// Current capability-discovery state of an RPC client.
#[derive(Clone, Debug)]
pub struct Discovery {
    pub phase: DiscoveryPhase,
    pub capabilities: Option<Capabilities>,
    pub document: Option<Arc<DiscoveryDocument>>,
    pub unavailable: HashSet<String>,
    pub error: Option<String>,
}

impl Default for Discovery {
    fn default() -> Self {
        disconnected()
    }
}

pub fn disconnected() -> Discovery {
    Discovery {
        phase: DiscoveryPhase::Connecting,
        capabilities: None,
        document: None,
        unavailable: HashSet::new(),
        error: None,
    }
}

pub fn ready(d: &Discovery) -> bool {
    matches!(d.phase, DiscoveryPhase::Ready | DiscoveryPhase::Legacy)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedCapability {
    pub capability: String,
}

impl UnsupportedCapability {
    pub fn new(capability: impl Into<String>) -> Self {
        Self {
            capability: capability.into(),
        }
    }
}

impl fmt::Display for UnsupportedCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "This engine does not support {}", self.capability)
    }
}

impl std::error::Error for UnsupportedCapability {}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue<'a> {
    Str(&'a str),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl FieldValue<'_> {
    fn matches_json(&self, v: &Value) -> bool {
        match self {
            FieldValue::Str(s) => v.as_str() == Some(*s),
            FieldValue::Int(i) => v.as_i64() == Some(*i),
            FieldValue::Float(f) => v.as_f64() == Some(*f),
            FieldValue::Bool(b) => v.as_bool() == Some(*b),
        }
    }
}

#[derive(Clone, Debug)]
pub struct FieldRequirement<'a> {
    pub method: &'a str,
    pub parameter: Option<&'a str>,
    pub path: &'a [&'a str],
    pub value: Option<FieldValue<'a>>,
}

/// Panel-owned requirements; discovery is support metadata, never authorization.
#[derive(Clone, Debug, Default)]
pub struct Requirements<'a> {
    pub methods: &'a [&'a str],
    pub topics: &'a [&'a str],
    pub fields: &'a [FieldRequirement<'a>],
}

fn supports_method_indexed(d: &Discovery, doc: &DiscoveryDocument, name: &str) -> bool {
    if d.unavailable.contains(name) || !doc.has_method(name) {
        return false;
    }
    let Some(expected) = subscription_meta(name) else {
        return true;
    };
    let Some(stream) = doc.subscription(name) else {
        return false;
    };
    stream.notification == expected.notification
        && stream.unsubscribe == expected.unsubscribe
        && !d.unavailable.contains(&stream.unsubscribe)
        && doc.has_method(&stream.unsubscribe)
}

pub fn supports_topic(d: &Discovery, key: &str) -> bool {
    if !ready(d) {
        return false;
    }
    let Some(doc) = d.document.as_deref() else {
        return false;
    };
    supports_method_indexed(d, doc, "subscribe_topics") && doc.index.topics.contains(key)
}

pub fn supports(d: &Discovery, required: &Requirements<'_>) -> bool {
    if d.phase == DiscoveryPhase::Legacy {
        if !required.fields.is_empty() {
            return false;
        }
        for &m in required.methods {
            if d.unavailable.contains(m) {
                return false;
            }
        }
        return true;
    }

    let usable = d.phase == DiscoveryPhase::Ready
        || (matches!(
            d.phase,
            DiscoveryPhase::Connecting | DiscoveryPhase::Discovering
        ) && d.document.is_some());
    if !usable {
        return false;
    }
    let Some(doc) = d.document.as_deref() else {
        return false;
    };

    for &m in required.methods {
        if !supports_method_indexed(d, doc, m) {
            return false;
        }
    }

    if !required.topics.is_empty() {
        if !supports_method_indexed(d, doc, "subscribe_topics") {
            return false;
        }
        for &topic in required.topics {
            if !doc.index.topics.contains(topic) {
                return false;
            }
        }
    }

    for field in required.fields {
        if !supports_method_indexed(d, doc, field.method) {
            return false;
        }
        let Some(endpoint) = doc.method(field.method) else {
            return false;
        };
        let root = match field.parameter {
            None => Some(&endpoint.result.schema),
            Some(param) => endpoint
                .params
                .iter()
                .find(|p| p.name == param)
                .map(|p| &p.schema),
        };
        let Some(root) = root else {
            return false;
        };
        if !has_field(doc, root, field.path, field.value.as_ref()) {
            return false;
        }
    }

    true
}

/// Field names (or `*` for array items), through `$ref` and `allOf`/`anyOf`/`oneOf` combiners.
fn has_field(
    doc: &DiscoveryDocument,
    root: &Value,
    path: &[&str],
    value: Option<&FieldValue<'_>>,
) -> bool {
    let mut seen = HashSet::new();
    has_field_at(doc, root, path, 0, value, &mut seen)
}

fn has_field_at(
    doc: &DiscoveryDocument,
    node: &Value,
    path: &[&str],
    index: usize,
    value: Option<&FieldValue<'_>>,
    seen: &mut HashSet<(String, usize)>,
) -> bool {
    if node == &Value::Bool(true) {
        return index == path.len() && value.is_none();
    }
    let Some(obj) = node.as_object() else {
        return false;
    };
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str)
        && let Some(target_name) = ref_str.strip_prefix(REF_PREFIX)
    {
        let key = (ref_str.to_owned(), index);
        if seen.insert(key.clone()) {
            let found = doc
                .schemas
                .get(target_name)
                .is_some_and(|target| has_field_at(doc, target, path, index, value, seen));
            seen.remove(&key);
            if found {
                return true;
            }
        }
    }

    if index == path.len() {
        match value {
            None => return true,
            Some(expected) => {
                if obj.get("const").is_some_and(|c| expected.matches_json(c)) {
                    return true;
                }
                if obj
                    .get("enum")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|item| expected.matches_json(item)))
                {
                    return true;
                }
            }
        }
    } else {
        let seg = path[index];
        if let Some(props) = obj.get("properties").and_then(Value::as_object)
            && let Some(prop) = props.get(seg)
            && has_field_at(doc, prop, path, index + 1, value, seen)
        {
            return true;
        }
        if seg == "*"
            && let Some(items) = obj.get("items")
        {
            let matched = match items {
                Value::Array(arr) => arr
                    .iter()
                    .any(|s| has_field_at(doc, s, path, index + 1, value, seen)),
                other => has_field_at(doc, other, path, index + 1, value, seen),
            };
            if matched {
                return true;
            }
        }
    }

    for combiner in ["allOf", "anyOf", "oneOf"] {
        if let Some(arr) = obj.get(combiner).and_then(Value::as_array)
            && arr
                .iter()
                .any(|s| has_field_at(doc, s, path, index, value, seen))
        {
            return true;
        }
    }
    false
}

/// Validate `rpc.capabilities` payload against `capabilitiesSchema` in `discovery.ts`.
pub fn validate_capabilities(value: &Value) -> Result<Capabilities, String> {
    let caps: Capabilities =
        serde_json::from_value(value.clone()).map_err(|e| format!("Invalid capabilities: {e}"))?;
    if caps.schema_hash.len() != 64
        || !caps
            .schema_hash
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("Invalid capabilities schemaHash".into());
    }
    Ok(caps)
}

fn is_schema_value(v: &Value) -> bool {
    v.is_boolean() || v.is_object()
}

/// Validate a parsed `rpc.discover` OpenRPC 1.3.2 document (matching `validateDocument` in `discovery.ts`).
pub fn validate_document(value: Value) -> Result<Arc<DiscoveryDocument>, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "Invalid discovery document".to_owned())?;
    if obj.get("openrpc").and_then(Value::as_str) != Some("1.3.2") {
        return Err("Invalid discovery document".into());
    }

    let info_val = obj
        .get("info")
        .ok_or_else(|| "Invalid discovery info".to_owned())?;
    let info: DiscoveryInfo =
        serde_json::from_value(info_val.clone()).map_err(|_| "Invalid discovery info".to_owned())?;

    let methods_val = obj
        .get("methods")
        .and_then(Value::as_array)
        .ok_or_else(|| "Invalid discovery methods".to_owned())?;

    let schemas_map = obj
        .get("components")
        .and_then(Value::as_object)
        .and_then(|c| c.get("schemas"))
        .and_then(Value::as_object)
        .ok_or_else(|| "Invalid discovery components".to_owned())?;

    let mut schemas = HashMap::with_capacity(schemas_map.len());
    for (k, v) in schemas_map {
        if !is_schema_value(v) {
            return Err("Invalid discovery schema".into());
        }
        schemas.insert(k.clone(), v.clone());
    }

    let ext_obj = obj
        .get("x-theuth")
        .and_then(Value::as_object)
        .ok_or_else(|| "Invalid discovery x-theuth".to_owned())?;

    let pv_val = ext_obj
        .get("protocolVersion")
        .ok_or_else(|| "Invalid discovery protocolVersion".to_owned())?;
    let protocol_version: ProtocolVersion = serde_json::from_value(pv_val.clone())
        .map_err(|_| "Invalid discovery protocolVersion".to_owned())?;

    let plugins_arr = ext_obj
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or_else(|| "Invalid discovery plugins".to_owned())?;
    let mut plugins = Vec::with_capacity(plugins_arr.len());
    let mut plugin_set = HashSet::with_capacity(plugins_arr.len());
    for p in plugins_arr {
        let name = p
            .as_str()
            .ok_or_else(|| "Invalid discovery plugin".to_owned())?;
        if !plugin_set.insert(name) {
            return Err("Duplicate discovery identity".into());
        }
        plugins.push(name.to_owned());
    }

    let events_arr = ext_obj
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| "Invalid discovery events".to_owned())?;
    let mut events = Vec::with_capacity(events_arr.len());
    let mut topics = HashSet::with_capacity(events_arr.len());
    for e in events_arr {
        let ev: EventDescriptor = serde_json::from_value(e.clone())
            .map_err(|_| "Invalid discovery event".to_owned())?;
        if ev.version == 0 || !is_schema_value(&ev.schema) || !is_schema_value(&ev.receiver_schema)
        {
            return Err("Invalid discovery event".into());
        }
        let id = format!("{}@{}", ev.topic, ev.version);
        if !topics.insert(id) {
            return Err("Duplicate discovery identity".into());
        }
        events.push(ev);
    }

    let subs_arr = ext_obj
        .get("subscriptions")
        .and_then(Value::as_array)
        .ok_or_else(|| "Invalid discovery subscriptions".to_owned())?;
    let mut subscriptions = Vec::with_capacity(subs_arr.len());
    let mut sub_index = HashMap::with_capacity(subs_arr.len());
    for (idx, s) in subs_arr.iter().enumerate() {
        let sub: SubscriptionDescriptor = serde_json::from_value(s.clone())
            .map_err(|_| "Invalid discovery subscription".to_owned())?;
        if !is_schema_value(&sub.item_schema) || !is_schema_value(&sub.receiver_schema) {
            return Err("Invalid discovery subscription".into());
        }
        if sub_index.insert(sub.subscribe.clone(), idx).is_some() {
            return Err("Duplicate discovery identity".into());
        }
        subscriptions.push(sub);
    }

    let mut methods = Vec::with_capacity(methods_val.len());
    let mut method_index = HashMap::with_capacity(methods_val.len());
    for (idx, m) in methods_val.iter().enumerate() {
        let desc: MethodDescriptor = serde_json::from_value(m.clone())
            .map_err(|_| "Invalid discovery method".to_owned())?;
        if !is_schema_value(&desc.result.schema)
            || !is_schema_value(&desc.result.receiver_schema)
        {
            return Err("Invalid discovery method result".into());
        }
        if method_index.insert(desc.name.clone(), idx).is_some() {
            return Err("Duplicate discovery identity".into());
        }
        let mut param_set = HashSet::with_capacity(desc.params.len());
        for p in &desc.params {
            if !is_schema_value(&p.schema) {
                return Err("Invalid discovery param".into());
            }
            if !param_set.insert(p.name.as_str()) {
                return Err("Duplicate discovery identity".into());
            }
        }
        methods.push(desc);
    }

    for schema_val in schemas.values() {
        validate_refs(schema_val, &schemas)?;
    }
    for m in &methods {
        for p in &m.params {
            validate_refs(&p.schema, &schemas)?;
        }
        validate_refs(&m.result.schema, &schemas)?;
        validate_refs(&m.result.receiver_schema, &schemas)?;
    }
    for e in &events {
        validate_refs(&e.schema, &schemas)?;
        validate_refs(&e.receiver_schema, &schemas)?;
    }
    for s in &subscriptions {
        validate_refs(&s.item_schema, &schemas)?;
        validate_refs(&s.receiver_schema, &schemas)?;
    }

    Ok(Arc::new(DiscoveryDocument {
        openrpc: "1.3.2".to_owned(),
        info,
        methods,
        schemas,
        x_theuth: TheuthExtension {
            protocol_version,
            plugins,
            events,
            subscriptions,
        },
        index: DiscoveryIndex {
            methods: method_index,
            subscriptions: sub_index,
            topics,
        },
    }))
}

fn validate_refs(s: &Value, schemas: &HashMap<String, Value>) -> Result<(), String> {
    if let Some(arr) = s.as_array() {
        for item in arr {
            validate_refs(item, schemas)?;
        }
        return Ok(());
    }
    let Some(obj) = s.as_object() else {
        return Ok(());
    };
    if let Some(ref_val) = obj.get("$ref") {
        let Some(ref_str) = ref_val.as_str() else {
            return Err("Invalid discovery reference".into());
        };
        let Some(target) = ref_str.strip_prefix(REF_PREFIX) else {
            return Err("Invalid discovery reference".into());
        };
        if !schemas.contains_key(target) {
            return Err("Invalid discovery reference".into());
        }
    }
    for &map_key in REF_MAP_KEYS {
        if let Some(map) = obj.get(map_key).and_then(Value::as_object) {
            for v in map.values() {
                validate_refs(v, schemas)?;
            }
        }
    }
    for &child_key in REF_CHILD_KEYS {
        if let Some(child) = obj.get(child_key) {
            validate_refs(child, schemas)?;
        }
    }
    Ok(())
}

/// Extract the raw `"result"` JSON slice from a JSON-RPC response frame without
/// parsing/re-serializing number tokens (preserving e.g. `0.0` for SHA-256 verification).
pub fn raw_result(text: &str) -> Result<String, String> {
    let bytes = text.as_bytes();
    let mut depth: usize = 0;
    let mut quoted = false;
    let mut escaped = false;
    let mut start: Option<usize> = None;
    let mut key_start: usize = 0;
    let mut expect_key = false;
    let mut key = String::new();

    for (i, &b) in bytes.iter().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
                if depth == 1 && start.is_none() && expect_key {
                    let slice = &text[key_start..=i];
                    key = serde_json::from_str::<String>(slice)
                        .map_err(|e| format!("Invalid JSON key in discovery frame: {e}"))?;
                    expect_key = false;
                }
            }
            continue;
        }

        if let Some(s) = start
            && depth == 1
            && (b == b',' || b == b'}')
        {
            return Ok(text[s..i].trim().to_owned());
        }

        match b {
            b'"' => {
                quoted = true;
                key_start = i;
            }
            b'{' => {
                depth += 1;
                if depth == 1 {
                    expect_key = true;
                }
            }
            b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            b',' if depth == 1 && start.is_none() => {
                expect_key = true;
            }
            b':' if depth == 1 && start.is_none() && key == "result" => {
                start = Some(i + 1);
            }
            _ => {}
        }
    }

    Err("Missing raw discovery result".into())
}

/// Verify SHA-256 of canonical raw `rpc.discover` result against `capabilities.schemaHash`.
pub fn verify_hash(raw: &str, expected: &str) -> Result<(), String> {
    let actual = sha256_hex(raw.as_bytes());
    if actual != expected {
        return Err("Discovery content hash mismatch".into());
    }
    Ok(())
}
