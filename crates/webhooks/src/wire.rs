//! Boundary to the `share` (lane A) and `schedule` (lane B) crates (contract "Lane C").
//!
//! All calls into `share` and `schedule` live in this module behind [`Host`] and the
//! [`share::receiver::ReceiverHandler`] adapter for [`crate::handler::WebhookHandler`].

use std::net::SocketAddr;

use http_body_util::BodyExt as _;
use kameo::actor::ActorRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::handler::WebhookHandler;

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
    /// Public host (`events.<name>.<domain>`).
    pub host: String,
    /// Base URL (`https://events.<name>.<domain>`).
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

    /// Ensure the permanent receiver share exists on this engine when not turned off (idempotent).
    ///
    /// Requires a [`share::receiver::OwnerPress`] minted from the calling owner-RPC extensions.
    /// Respects any persistent "receiver off" intent recorded by [`Self::receiver_disable`].
    async fn receiver_ensure(
        &self,
        press: share::receiver::OwnerPress,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String>;

    /// Explicitly enable the permanent receiver share on this engine (owner press; clears any
    /// persistent "receiver off" intent). Idempotent.
    async fn receiver_enable(
        &self,
        press: share::receiver::OwnerPress,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String>;

    /// Stop the mesh's receiver share(s) and record a persistent "receiver off" intent until
    /// [`Self::receiver_enable`] is called. Idempotent.
    async fn receiver_disable(&self) -> Result<ReceiverStatus, String>;
}

/// Live engine [`Host`] backed by `schedule::SCHEDULE_ACTOR` and `share::receiver`.
#[derive(Clone)]
pub struct EngineHost {
    rt: runtime::Runtime,
}

impl EngineHost {
    /// Create a host wired to the running engine's `share` and `schedule` plugins.
    pub fn new(rt: runtime::Runtime) -> Self {
        Self { rt }
    }
}

#[async_trait::async_trait]
impl Host for EngineHost {
    async fn dispatch(
        &self,
        ev: Inbound,
        dry_run: bool,
        only: Option<String>,
    ) -> Result<Vec<Match>, String> {
        let Some(sched) = ActorRef::<schedule::Schedule>::lookup(schedule::SCHEDULE_ACTOR)
            .ok()
            .flatten()
        else {
            return Err("schedule actor is not running".to_owned());
        };
        let msg = schedule::DispatchEvent {
            event: inbound_to_schedule(ev),
            dry_run,
            only,
        };
        let matches = sched
            .ask(msg)
            .send()
            .await
            .map_err(|e| format!("schedule dispatch failed: {e}"))?;
        Ok(matches.into_iter().map(match_from_schedule).collect())
    }

    async fn receiver_status(&self) -> ReceiverStatus {
        receiver_status_from_share(share::receiver::status(&self.rt).await)
    }

    async fn receiver_ensure(
        &self,
        press: share::receiver::OwnerPress,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        let info = share::receiver::ensure(&self.rt, press, name).await?;
        Ok(receiver_status_from_share(info))
    }

    async fn receiver_enable(
        &self,
        press: share::receiver::OwnerPress,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        let info = share::receiver::enable(&self.rt, press, name).await?;
        Ok(receiver_status_from_share(info))
    }

    async fn receiver_disable(&self) -> Result<ReceiverStatus, String> {
        let info = share::receiver::disable(&self.rt).await?;
        Ok(receiver_status_from_share(info))
    }
}

pub(crate) fn inbound_to_schedule(ev: Inbound) -> schedule::InboundEvent {
    schedule::InboundEvent {
        endpoint: ev.endpoint,
        event_type: ev.event_type,
        event_id: ev.event_id,
        delivery_id: ev.delivery_id,
        received_ms: ev.received_ms,
        body: ev.body,
    }
}

pub(crate) fn match_from_schedule(m: schedule::EventMatch) -> Match {
    Match {
        routine: m.routine,
        outcome: m.outcome,
        reason: m.reason,
        target: m.target.map(|t| match t {
            schedule::TriggerTarget::Session(id) => MatchTarget::Session(id),
            schedule::TriggerTarget::Task(id) => MatchTarget::Task(id),
        }),
    }
}

pub(crate) fn receiver_status_from_share(info: share::receiver::ReceiverInfo) -> ReceiverStatus {
    ReceiverStatus {
        host: info.host,
        url_base: info.url_base,
        engine: info.engine,
        state: info.state,
        share_id: info.share_id,
    }
}

struct BoxedBodyAdapter(share::receiver::ReqBody);

impl http_body::Body for BoxedBodyAdapter {
    type Data = bytes::Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        match std::pin::Pin::new(&mut self.0).poll_frame(cx) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Ready(Some(Ok(frame))) => std::task::Poll::Ready(Some(Ok(frame))),
            std::task::Poll::Ready(Some(Err(err))) => {
                std::task::Poll::Ready(Some(Err(std::io::Error::other(err))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.0.size_hint()
    }
}

/// Adapt [`WebhookHandler`] onto `share::receiver::ReceiverHandler` for `Source::Receiver` mounts.
#[async_trait::async_trait]
impl share::receiver::ReceiverHandler for WebhookHandler {
    async fn handle(
        &self,
        req: share::receiver::Request<share::receiver::ReqBody>,
        rest: &str,
        visitor: SocketAddr,
    ) -> share::receiver::Response<share::receiver::RespBody> {
        let req = req.map(BoxedBodyAdapter);
        let resp = self.handle_request(req, rest, visitor).await;
        let (parts, body) = resp.into_parts();
        let body: share::receiver::RespBody = body
            .map_err(|e| Box::new(e) as share::proxy::BoxError)
            .boxed_unsync();
        share::receiver::Response::from_parts(parts, body)
    }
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
        _press: share::receiver::OwnerPress,
        _name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        Err("receiver host not wired".to_owned())
    }

    async fn receiver_enable(
        &self,
        _press: share::receiver::OwnerPress,
        _name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        Err("receiver host not wired".to_owned())
    }

    async fn receiver_disable(&self) -> Result<ReceiverStatus, String> {
        Err("receiver host not wired".to_owned())
    }
}
