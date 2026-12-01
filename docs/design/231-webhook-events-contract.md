# 231 — lane contract (frozen for the build)

Every lane codes against these exact names. Do not rename. If a lane must change one, it stops and says so in its report.

## Lane A — `crates/share` exports

```rust
// crates/share/src/model.rs
pub enum Source { Port(u16), Dir(String), Receiver }   // serde "receiver"; ts export updated

// crates/share/src/receiver.rs   (new, `pub mod receiver;` in lib.rs)
pub use http::{Request, Response};
pub type ReqBody = hyper::body::Incoming;
pub type RespBody = http_body_util::combinators::BoxBody<bytes::Bytes, std::io::Error>; // or the crate's existing Body alias — lane A states which

#[async_trait::async_trait]
pub trait ReceiverHandler: Send + Sync + 'static {
    /// `rest` is the path after the mount path `/e` (e.g. "/k7Qx2mPa9rTe4vWb"), query included as in the URI.
    async fn handle(&self, req: Request<ReqBody>, rest: &str, visitor: std::net::SocketAddr) -> Response<RespBody>;
}

/// Install the process-wide handler (first call wins; later calls return false).
pub fn install_handler(h: std::sync::Arc<dyn ReceiverHandler>) -> bool;

/// Proof of an owner human press, minted only by owner-RPC code. `via` is a short label ("settings").
pub struct OwnerPress { /* private */ }
impl OwnerPress { pub fn from_rpc(ext: &rpc_core::Extensions /* whatever the share RPC uses */, via: &str) -> Result<Self, String>; }

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ReceiverInfo {
    pub host: String,          // hooks.<name>.<domain>
    pub url_base: String,      // https://hooks.<name>.<domain>/e
    pub engine: String,        // hosting engine id/name
    pub state: String,         // "live" | "pending" | "offline" | "stopped" | "none"
    pub share_id: Option<String>,
}

/// Create (or return) the permanent receiver share on this engine. Idempotent.
pub async fn ensure(rt: &runtime::Runtime, press: OwnerPress, name: Option<String>) -> Result<ReceiverInfo, String>;
/// Current receiver status without changing anything.
pub async fn status(rt: &runtime::Runtime) -> ReceiverInfo;
```
Behaviour: Proxy dispatches `Source::Receiver` mounts to the installed handler before the gate; none installed → 503.

## Lane B — `crates/schedule` exports

```rust
// crates/schedule/src/lib.rs  (message on SCHEDULE_ACTOR, kameo ask)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InboundEvent {
    pub endpoint: String,        // endpoint name (file stem)
    pub event_type: String,      // "" when unknown
    pub event_id: String,        // "ev_<ulid>" from webhooks store
    pub delivery_id: String,
    pub received_ms: u64,
    pub body: serde_json::Value, // full parsed JSON body (Value::Null if not JSON)
}

/// ask → `Vec<EventMatch>`; with `dry_run: true` nothing fires; `only`: restrict to one routine name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DispatchEvent { pub event: InboundEvent, pub dry_run: bool, pub only: Option<String> }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventMatch {
    pub routine: String,
    pub outcome: String,   // "fired" | "debounced" | "throttled" | "skipped" | "would_fire" | "no_match"
    pub reason: Option<String>, // for no_match/skipped: first failing condition, e.g. "action: \"closed\" not in [opened, synchronize]"
    pub target: Option<TriggerTarget>,
}
```
`no_match` rows are returned only when `only` is set or `dry_run` is true (for "why not").

## Lane C — `crates/webhooks`

New crate `webhooks` (plugin `WebhooksPlugin`, data `<data_dir>/webhooks.sqlite`, dir `<data_dir>/events/`).
It owns: endpoint file parse + watch, grants, verify presets, store, handler (implements `share::receiver::ReceiverHandler`),
tools and owner RPC as named in 231 §4. All calls into lanes A/B live in ONE file `crates/webhooks/src/wire.rs`
behind a local trait so the crate compiles and tests stand-alone:

```rust
#[async_trait::async_trait]
pub trait Host: Send + Sync {
    async fn dispatch(&self, ev: Inbound, dry_run: bool, only: Option<String>) -> Result<Vec<Match>, String>;
    async fn receiver_status(&self) -> ReceiverStatus;
    async fn receiver_ensure(&self, via: &str, name: Option<String>) -> Result<ReceiverStatus, String>;
}
```
with local mirror types `Inbound`, `Match`, `ReceiverStatus` of the lane A/B types (same fields). Integration maps them.
