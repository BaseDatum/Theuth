//! Local boundary to the `share` (lane A) and `schedule` (lane B) crates (contract "Lane C").
//!
//! All calls into share/schedule pass through [`Host`] using local mirror types so `webhooks`
//! compiles and tests stand-alone. The integrator implements [`Host`] once lanes A and B land.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Mirror of `schedule::InboundEvent` (contract Lane B).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Inbound {
    /// Endpoint name (file stem in `<data_dir>/events/`).
    pub endpoint: String,
    /// Extracted event type, or `""` when unknown.
    pub event_type: String,
    /// Event identifier (`"ev_<ulid>"`) assigned by the webhooks store.
    pub event_id: String,
    /// Sender delivery identifier (or body SHA-256 hex fallback).
    pub delivery_id: String,
    /// Receipt timestamp in Unix milliseconds.
    pub received_ms: u64,
    /// Parsed JSON payload, or [`serde_json::Value::Null`] when the body is not valid JSON.
    pub body: serde_json::Value,
}

/// Mirror of `schedule::TriggerTarget` (contract Lane B).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum MatchTarget {
    /// The routine's session received the event prompt.
    Session(runtime::SessionId),
    /// A task was created for the routine's assigned agent.
    Task(String),
}

/// Mirror of `schedule::EventMatch` (contract Lane B).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Match {
    /// Routine name (file stem).
    pub routine: String,
    /// `"fired"` | `"debounced"` | `"throttled"` | `"skipped"` | `"would_fire"` | `"no_match"`.
    pub outcome: String,
    /// For `no_match` / `skipped`: first failing condition or reason.
    pub reason: Option<String>,
    /// Target session or task when fired.
    pub target: Option<MatchTarget>,
}

/// Mirror of `share::receiver::ReceiverInfo` (contract Lane A).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ReceiverStatus {
    /// Public host (`hooks.<name>.<domain>`).
    pub host: String,
    /// Base URL (`https://hooks.<name>.<domain>/e`).
    pub url_base: String,
    /// Hosting engine id or name.
    pub engine: String,
    /// `"live"` | `"pending"` | `"offline"` | `"stopped"` | `"none"`.
    pub state: String,
    /// Share identifier when a receiver share exists.
    pub share_id: Option<String>,
}

/// Bridge into the `schedule` and `share` crates (contract Lane C).
#[async_trait::async_trait]
pub trait Host: Send + Sync {
    /// Dispatch an inbound event to matching `on: event` routines.
    ///
    /// With `dry_run: true`, nothing fires; `only` restricts evaluation to a single routine name.
    async fn dispatch(
        &self,
        ev: Inbound,
        dry_run: bool,
        only: Option<String>,
    ) -> Result<Vec<Match>, String>;

    /// Current receiver share status without modifying state.
    async fn receiver_status(&self) -> ReceiverStatus;

    /// Ensure the permanent receiver share exists on this engine (idempotent).
    ///
    /// `via` labels the human press source (e.g. `"desktop"`, `"settings"`).
    async fn receiver_ensure(
        &self,
        via: &str,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String>;
}

/// Stand-alone default [`Host`] used when share/schedule integration is not wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopHost;

#[async_trait::async_trait]
impl Host for NoopHost {
    async fn dispatch(
        &self,
        _ev: Inbound,
        _dry_run: bool,
        _only: Option<String>,
    ) -> Result<Vec<Match>, String> {
        Ok(Vec::new())
    }

    async fn receiver_status(&self) -> ReceiverStatus {
        ReceiverStatus {
            host: String::new(),
            url_base: String::new(),
            engine: platform::process::hostname().to_owned(),
            state: "none".to_owned(),
            share_id: None,
        }
    }

    async fn receiver_ensure(
        &self,
        _via: &str,
        _name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        Err("receiver host not wired".to_owned())
    }
}
