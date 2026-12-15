//! The engine's side of the OAuth tile path (`oauth::tile`): the host that decides from the
//! synced setting `oauth_in_tile` and the connected clients whether a harness-started sign-in
//! opens in theuth's browser tile, the events that tell the clients, and the client reports
//! (RPCs `oauth_cancel`, `oauth_tile_report`).
//!
//! The tile itself is `show_web`'s: opening a flow publishes [`WebViewOpened`] (the id is the
//! flow id, the call id `oauth:<flow>`), so a client that hosts web tiles needs nothing new to
//! show the page. [`OauthTile`] carries the flow's lifecycle (close the tile, "Signed in", the
//! fallback notice) and the flow id the client's reports name.

use std::sync::Arc;

use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::webview::WebViewOpened;

/// Where a flow is, as the client is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum OauthTilePhase {
    /// The authorize page opens in the tile (a [`WebViewOpened`] with the same `flow` as its id
    /// follows at once).
    Open,
    /// The IdP refused the embedded browser: close the tile; the same URL opened in the system
    /// browser and the sign-in goes on there. `notice` is the one line to show.
    Fallback,
    /// Signed in: close the tile or show "Signed in".
    SignedIn,
    /// The sign-in failed (`notice` says why): close the tile.
    Failed,
    /// Cancelled, or the tile was closed: close the tile.
    Cancelled,
}

/// Event: a harness-started OAuth flow (an MCP server login or a provider sign-in) moved.
/// Wire shape `{ "type": "OauthTile", "flow", "label", "url", "phase", "notice"? }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct OauthTile {
    /// The flow; also the id of its web view tile (`web:<flow>`) and the `flow` of the reports.
    pub flow: String,
    /// What signs in: a provider name or an MCP server name.
    pub label: String,
    /// The authorize URL.
    pub url: String,
    /// What happened.
    pub phase: OauthTilePhase,
    /// One line for the user (the fallback notice, or why it failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

impl wire::WireEvent for OauthTile {
    const TOPIC: &'static str = "artifact.oauth-tile";
    /// Carries the authorize URL (OAuth state + PKCE challenge): never for external plugins.
    const EXPOSURE: wire::Exposure = wire::Exposure::Private;
}

/// What a client reports about a flow's tile (the RPC `oauth_tile_report`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OauthTileReport {
    /// The user closed the tile: the sign-in is cancelled and its loopback port freed.
    Closed,
    /// The client saw the IdP refuse the embedded browser (`disallowed_useragent`, an error
    /// page): the engine opens the same URL in the system browser and keeps waiting.
    Refused {
        /// What the client saw, one line.
        reason: String,
    },
    /// Where the tile is now: the engine matches it against its refusal table
    /// (`oauth::tile::REFUSALS`) and treats a match as `Refused`.
    Page {
        /// The page's address.
        url: String,
        /// The page's title.
        title: String,
    },
}

/// Apply a client's report; `true` when it did something (the flow was waiting, and a `Page`
/// matched a refusal).
pub async fn report(flow: &str, report: OauthTileReport) -> bool {
    match report {
        OauthTileReport::Closed => oauth::tile::closed(flow).await,
        OauthTileReport::Refused { reason } => oauth::tile::refused(flow, &reason).await,
        OauthTileReport::Page { url, title } => oauth::tile::page(flow, &url, &title).await,
    }
}

/// Install the engine's host: flows of `oauth::begin` open in the tile when the owner asked.
pub fn install(rt: &Runtime) {
    oauth::set_host(Some(Arc::new(Host { rt: rt.clone() })));
}

struct Host {
    rt: Runtime,
}

#[async_trait::async_trait]
impl oauth::TileHost for Host {
    async fn wanted(&self) -> bool {
        let Ok(Some(agents)) = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        else {
            return false;
        };
        let Ok(store) = agents.ask(agent::DurableStore).await else {
            return false;
        };
        store.oauth_in_tile().await.unwrap_or(false)
    }

    async fn emit(
        &self,
        flow: &oauth::tile::FlowInfo,
        phase: oauth::Phase,
        note: Option<&str>,
    ) -> bool {
        let opening = phase == oauth::Phase::Open;
        // The same heuristic `show_web` uses: no connected renderer, no tile.
        if opening && !crate::preview::feed_live() {
            return false;
        }
        let phase = match phase {
            oauth::Phase::Open => OauthTilePhase::Open,
            oauth::Phase::Fallback => OauthTilePhase::Fallback,
            oauth::Phase::SignedIn => OauthTilePhase::SignedIn,
            oauth::Phase::Failed => OauthTilePhase::Failed,
            oauth::Phase::Cancelled => OauthTilePhase::Cancelled,
        };
        self.rt
            .publish(OauthTile {
                flow: flow.flow.clone(),
                label: flow.label.clone(),
                url: flow.url.clone(),
                phase,
                notice: note.map(str::to_owned),
            })
            .await;
        if opening {
            self.rt
                .publish(WebViewOpened {
                    session: SessionId(uuid::Uuid::nil()),
                    call_id: format!("oauth:{}", flow.flow),
                    id: flow.flow.clone(),
                    url: flow.url.clone(),
                    title: format!("Sign in to {}", flow.label),
                })
                .await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_lifecycle_event_has_the_documented_wire_shape() {
        let ev = OauthTile {
            flow: "oauth-0123456789ab".into(),
            label: "anthropic".into(),
            url: "https://id.example/authorize".into(),
            phase: OauthTilePhase::SignedIn,
            notice: None,
        };
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            json!({"type": "OauthTile", "flow": "oauth-0123456789ab", "label": "anthropic",
                   "url": "https://id.example/authorize", "phase": "signed_in"})
        );
        let fell_back = OauthTile {
            phase: OauthTilePhase::Fallback,
            notice: Some("one line".into()),
            ..ev
        };
        let v = serde_json::to_value(&fell_back).unwrap();
        assert_eq!(v["phase"], "fallback");
        assert_eq!(v["notice"], "one line");
    }

    #[test]
    fn the_client_reports_parse_by_kind() {
        let parse = |v: serde_json::Value| serde_json::from_value::<OauthTileReport>(v).unwrap();
        assert_eq!(parse(json!({"kind": "closed"})), OauthTileReport::Closed);
        assert_eq!(
            parse(json!({"kind": "refused", "reason": "nope"})),
            OauthTileReport::Refused {
                reason: "nope".into()
            }
        );
        assert_eq!(
            parse(json!({"kind": "page", "url": "u", "title": "t"})),
            OauthTileReport::Page {
                url: "u".into(),
                title: "t".into()
            }
        );
    }

    #[tokio::test]
    async fn a_report_for_a_flow_nobody_waits_on_does_nothing() {
        assert!(!report("oauth-none", OauthTileReport::Closed).await);
        assert!(
            !report(
                "oauth-none",
                OauthTileReport::Refused { reason: "x".into() }
            )
            .await
        );
        let page = OauthTileReport::Page {
            url: "https://accounts.google.com/signin/rejected".into(),
            title: String::new(),
        };
        assert!(!report("oauth-none", page).await);
    }
}
