//! Inbound HTTP webhook request pipeline (design doc 231 §2).
//!
//! Order of checks (cheapest first; zero SQLite writes before signature verification):
//! 1. Method `POST` else `405`
//! 2. Endpoint id known, file approved (valid MAC'd grant for current file bytes) and enabled else `404`
//!    (or `503` when a stored grant row exists but the vault/grants key is unavailable)
//! 3. `allow_ips` CIDR check else `403`
//! 4. `Content-Length` pre-check over `max_body` → `413`
//! 5. Per-endpoint token bucket (`governor`, default 120/min, burst 60) → `429` (before reading body)
//! 6. Vault sealed or secret missing → `503` (before reading body; sender retries)
//! 7. Stream body bounded by `http_body_util::Limited` → `413`
//! 8. Signature / timestamp verification (previous secret version accepted within `grace`; JSON parsed only after sig passes) → `401`
//! 9. Slack `url_verification` → `200 {"challenge": …}` without persist or dispatch
//! 10. Duplicate delivery id within 24 h → `200 {"duplicate": true}`
//! 11. Persist to SQLite + spawn async dispatch via [`crate::wire::Host`] → `202 {"id": "<event id>"}`

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::Arc;

use bytes::Bytes;
use http::header::{self, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body::Body;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};

use crate::service::{EndpointLookup, WebhookService};
use crate::store::{InsertOutcome, NewEvent, generate_event_id};
use crate::verify;
use crate::wire::Inbound;

/// Response body type matching contract Lane A (`BoxBody<Bytes, std::io::Error>`).
pub type RespBody = BoxBody<Bytes, std::io::Error>;

/// Per-endpoint token bucket parameters (design 231 §2 defaults: 120/min, burst 60).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimitConfig {
    /// Sustained requests per minute.
    pub per_minute: NonZeroU32,
    /// Burst capacity.
    pub burst: NonZeroU32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            per_minute: NonZeroU32::new(120).expect("120 > 0"),
            burst: NonZeroU32::new(60).expect("60 > 0"),
        }
    }
}

/// HTTP webhook receiver handler backed by [`WebhookService`].
#[derive(Clone)]
pub struct WebhookHandler {
    service: Arc<WebhookService>,
}

impl WebhookHandler {
    /// Create a handler around `service`.
    pub fn new(service: Arc<WebhookService>) -> Self {
        Self { service }
    }

    /// Underlying service handle.
    pub fn service(&self) -> &Arc<WebhookService> {
        &self.service
    }

    /// Handle one inbound webhook HTTP request.
    ///
    /// Generic over `B: http_body::Body` so tests can pass `Full<Bytes>` while production passes
    /// `share::receiver::ReqBody` via the `share::receiver::ReceiverHandler` impl in [`crate::wire`].
    /// `rest` is the path on the events host (e.g. `"/k7Qx2mPa9rTe4vWb"` or `"/k7Qx2mPa9rTe4vWb?foo=1"`).
    pub async fn handle_request<B>(
        &self,
        req: Request<B>,
        rest: &str,
        visitor: SocketAddr,
    ) -> Response<RespBody>
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: std::error::Error + Send + Sync + 'static,
    {
        let endpoint_id = parse_endpoint_id(rest);

        // 1. Method POST else 405.
        if req.method() != Method::POST {
            if let Some(id) = endpoint_id
                && let Some(name) = self.service.endpoint_name_by_id(id)
            {
                self.service.record_rejected(&name, "method_not_allowed");
                tracing::info!(endpoint = %name, method = %req.method(), "webhooks: rejected 405");
            }
            return json_response(
                StatusCode::METHOD_NOT_ALLOWED,
                serde_json::json!({ "error": "method not allowed" }),
            );
        }

        // 2. Endpoint id known, file approved, and enabled else 404 (or 503 if stored grant cannot be verified yet).
        let Some(id) = endpoint_id else {
            return json_response(
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": "not found" }),
            );
        };
        let endpoint = match self.service.lookup_active_by_id(id) {
            EndpointLookup::Active(ep) => ep,
            EndpointLookup::VaultUnavailable { name } => {
                self.service.record_rejected(&name, "vault_unavailable");
                tracing::warn!(endpoint = %name, "webhooks: rejected 503 (grants key unavailable)");
                return json_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "error": "vault unavailable" }),
                );
            }
            EndpointLookup::Inactive { name, reason } => {
                self.service.record_rejected(&name, reason);
                tracing::info!(endpoint = %name, reason, "webhooks: rejected 404");
                return json_response(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({ "error": "not found" }),
                );
            }
            EndpointLookup::NotFound => {
                return json_response(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({ "error": "not found" }),
                );
            }
        };

        // 3. allow_ips else 403.
        let visitor_ip = visitor.ip().to_canonical();
        if !endpoint.allows_ip(visitor_ip) {
            self.service.record_rejected(&endpoint.name, "ip_denied");
            tracing::info!(
                endpoint = %endpoint.name,
                visitor = %visitor_ip,
                "webhooks: rejected 403 (ip_denied)"
            );
            return json_response(
                StatusCode::FORBIDDEN,
                serde_json::json!({ "error": "forbidden" }),
            );
        }

        // 4. Content-Length pre-check → 413 (before rate limit or reading body).
        if let Some(cl) = req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            && cl > endpoint.max_body
        {
            self.service
                .record_rejected(&endpoint.name, "payload_too_large");
            tracing::info!(
                endpoint = %endpoint.name,
                content_length = cl,
                max_body = endpoint.max_body,
                "webhooks: rejected 413 (content-length)"
            );
            return json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                serde_json::json!({ "error": "payload too large" }),
            );
        }

        // 5. Per-endpoint token bucket → 429 (before reading body or verifying).
        if let Err(retry_after_s) = self.service.check_rate_limit(&endpoint.name) {
            self.service.record_rejected(&endpoint.name, "rate_limited");
            tracing::info!(
                endpoint = %endpoint.name,
                retry_after_s,
                "webhooks: rejected 429 (rate_limited)"
            );
            let mut resp = json_response(
                StatusCode::TOO_MANY_REQUESTS,
                serde_json::json!({ "error": "rate limited", "retry_after_s": retry_after_s }),
            );
            if let Ok(hv) = HeaderValue::from_str(&retry_after_s.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, hv);
            }
            return resp;
        }

        // 6. Vault sealed or secret missing → 503 (before reading body; sender retries).
        let Some(vault) = self.service.vault() else {
            self.service
                .record_rejected(&endpoint.name, "vault_unavailable");
            tracing::warn!(endpoint = %endpoint.name, "webhooks: rejected 503 (no vault)");
            return json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": "vault unavailable" }),
            );
        };
        if vault.is_sealed() {
            self.service.record_rejected(&endpoint.name, "vault_sealed");
            tracing::warn!(endpoint = %endpoint.name, "webhooks: rejected 503 (vault sealed)");
            return json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": "vault sealed" }),
            );
        }
        let Some(current_secret) = vault.get(&endpoint.secret, 0) else {
            self.service
                .record_rejected(&endpoint.name, "secret_missing");
            tracing::warn!(
                endpoint = %endpoint.name,
                secret = %endpoint.secret,
                "webhooks: rejected 503 (secret missing)"
            );
            return json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": "secret missing" }),
            );
        };

        // 7. Streamed body bounded by http_body_util::Limited → 413.
        let (parts, body) = req.into_parts();
        let limit = usize::try_from(endpoint.max_body).unwrap_or(usize::MAX);
        let limited = Limited::new(body, limit);
        let body_bytes = match limited.collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(err) => {
                if err.downcast_ref::<LengthLimitError>().is_some() {
                    self.service
                        .record_rejected(&endpoint.name, "payload_too_large");
                    tracing::info!(
                        endpoint = %endpoint.name,
                        max_body = endpoint.max_body,
                        "webhooks: rejected 413 (streamed)"
                    );
                    return json_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        serde_json::json!({ "error": "payload too large" }),
                    );
                }
                self.service
                    .record_rejected(&endpoint.name, "body_read_error");
                tracing::info!(
                    endpoint = %endpoint.name,
                    error = %err,
                    "webhooks: rejected 400 (body read error)"
                );
                return json_response(
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({ "error": "failed to read request body" }),
                );
            }
        };

        // 8. Signature and timestamp verification (read-only rotation lookup; JSON parsed only after sig passes).
        let now_ms = self.service.now_ms();
        let prev_secret = vault.get(&endpoint.secret, 1);
        let rotated_ms = if prev_secret.is_some() {
            self.service.resolve_rotated_ms(&vault, &endpoint).await
        } else {
            None
        };
        let prev_arg = prev_secret.as_deref().map(|s| (s.as_str(), rotated_ms));
        let verified = match verify::verify_with_secrets(
            &endpoint,
            &parts.headers,
            &body_bytes,
            &current_secret,
            prev_arg,
            now_ms,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.service.record_rejected(&endpoint.name, "unauthorized");
                tracing::info!(
                    endpoint = %endpoint.name,
                    error = %e,
                    "webhooks: rejected 401"
                );
                return json_response(
                    StatusCode::UNAUTHORIZED,
                    serde_json::json!({ "error": "unauthorized" }),
                );
            }
        };

        // Post-verification: observe secret version for rotation tracking.
        self.service
            .record_secret_version(&vault, &endpoint, now_ms)
            .await;

        // 8. Slack url_verification → 200 {"challenge": …} without persist or dispatch.
        if let Some(challenge) = verified.slack_challenge {
            return json_response(
                StatusCode::OK,
                serde_json::json!({ "challenge": challenge }),
            );
        }

        // 9. Dedupe within 24 h → 200 {"duplicate": true}; else persist + spawn async dispatch → 202.
        let event_id = generate_event_id(now_ms);
        let visitor_str = visitor_ip.to_string();
        let new_ev = NewEvent {
            id: &event_id,
            endpoint: &endpoint.name,
            delivery_id: &verified.delivery_id,
            event_type: &verified.event_type,
            received_ms: now_ms,
            visitor_ip: &visitor_str,
            body: &body_bytes,
        };
        match self.service.store().record_or_dedupe(&new_ev).await {
            Ok(InsertOutcome::Duplicate) => json_response(
                StatusCode::OK,
                serde_json::json!({ "duplicate": true }),
            ),
            Ok(InsertOutcome::Inserted) => {
                let _ = self
                    .service
                    .store()
                    .record_accepted(&endpoint.name, body_bytes.len() as u64, now_ms)
                    .await;

                let inbound = Inbound {
                    endpoint: endpoint.name.clone(),
                    event_type: verified.event_type,
                    event_id: event_id.clone(),
                    delivery_id: verified.delivery_id,
                    received_ms: now_ms,
                    body: verified.body_json,
                };
                let host = self.service.host();
                let store = self.service.store().clone();
                let id_for_task = event_id.clone();
                tokio::spawn(async move {
                    match host.dispatch(inbound, false, None).await {
                        Ok(matches) => {
                            let _ = store
                                .update_event_dispatch(&id_for_task, &matches, "dispatched")
                                .await;
                        }
                        Err(e) => {
                            tracing::warn!(
                                event_id = %id_for_task,
                                error = %e,
                                "webhooks: async dispatch failed"
                            );
                            let _ = store
                                .update_event_dispatch(&id_for_task, &[], "dispatch_error")
                                .await;
                        }
                    }
                });

                json_response(
                    StatusCode::ACCEPTED,
                    serde_json::json!({ "id": event_id }),
                )
            }
            Err(e) => {
                tracing::error!(endpoint = %endpoint.name, error = %e, "webhooks: store insert failed");
                json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": "internal error" }),
                )
            }
        }
    }
}

/// Extract `<endpoint-id>` from `rest` (e.g. `"/k7Qx2mPa9rTe4vWb?a=1"` → `Some("k7Qx2mPa9rTe4vWb")`).
pub(crate) fn parse_endpoint_id(rest: &str) -> Option<&str> {
    let path = rest.split('?').next().unwrap_or(rest);
    let stripped = path.strip_prefix('/').unwrap_or(path);
    if stripped.is_empty() || stripped.contains('/') {
        return None;
    }
    Some(stripped)
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response<RespBody> {
    let bytes = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    let body: RespBody = Full::new(Bytes::from(bytes))
        .map_err(|never| match never {})
        .boxed();
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}
