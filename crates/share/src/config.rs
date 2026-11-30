//! `share:` config section (210 §8.1) and the edge choice (§5.5). The master switch and the edge
//! are never config keys (D11): they live in the plugin's own `settings` table ([`crate::store`]).

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use share_proto::ShareEdgeTicket;

/// A share's lifetime, counted from going live (§7.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum Expiry {
    /// One hour.
    #[serde(rename = "1h")]
    H1,
    /// Eight hours (the default, D11).
    #[default]
    #[serde(rename = "8h")]
    H8,
    /// One day.
    #[serde(rename = "24h")]
    H24,
    /// One week.
    #[serde(rename = "7d")]
    D7,
}

impl Expiry {
    /// The lifetime.
    pub fn duration(self) -> Duration {
        Duration::from_secs(match self {
            Expiry::H1 => 3600,
            Expiry::H8 => 8 * 3600,
            Expiry::H24 => 24 * 3600,
            Expiry::D7 => 7 * 24 * 3600,
        })
    }

    /// "8 hours" for cards.
    pub fn label(self) -> &'static str {
        match self {
            Expiry::H1 => "1 hour",
            Expiry::H8 => "8 hours",
            Expiry::H24 => "24 hours",
            Expiry::D7 => "7 days",
        }
    }
}

/// `share:` in `config.yaml`: defaults only (§8.1). A `share.enabled` or `share.edge` key is
/// ignored with a warning ([`ShareConfig::warn_ignored`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareConfig {
    /// Default expiry of a publish.
    pub default_expiry: Expiry,
    /// Live shares per engine.
    pub max_live: u32,
    /// Interstitial on for new shares.
    pub interstitial: bool,
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self {
            default_expiry: Expiry::H8,
            max_live: 5,
            interstitial: true,
        }
    }
}

impl ShareConfig {
    /// Keys of the raw `share:` section that §8.1 forbids in config or env.
    pub const IGNORED: &[&str] = &["enabled", "edge"];

    /// Warn once per forbidden key present in the raw section.
    pub fn warn_ignored(raw: &serde_json::Value) {
        for key in Self::IGNORED {
            if raw.get(key).is_some() {
                tracing::warn!(
                    "share.{key} in config.yaml or THEUTH_ env is ignored: set it in Settings › Sharing"
                );
            }
        }
    }
}

/// The shipped default edge (D15): live key first, cold standby second. The live key is tun.zip's
/// edge (`theuth-share-edge ticket` on rwx-dev: endpoint 72f4d775…, home relay iroh.relay.theuth.io);
/// a placeholder never parses, so it drops out of [`default_edges`]. The standby key (8dc34c54…) is offline:
/// its secret lives only in the owner's vault (`tunzip.edge.standby.key.b64`); the edge config carries `standby_public`.
pub const DEFAULT_EDGE_TICKETS: [&str; 2] = [
    "theuthedgeabzpjv3v4geij2u6gslbt42qbetwihld3nt3fofa5yests3j3dqdqaiadvuhi5dqom5c6l3jojxwqltsmvwgc6joorugk5lunaxgs3zpaa",
    "theuthedgeacg4gtcusxihsfl3al7ydxn5i7pgrnqo7h2xt2dlxdk7wrwgocqhkaiadvuhi5dqom5c6l3jojxwqltsmvwgc6joorugk5lunaxgs3zpaa",
];

/// The parsed default tickets; placeholders drop out.
pub fn default_edges() -> Vec<ShareEdgeTicket> {
    DEFAULT_EDGE_TICKETS
        .iter()
        .filter_map(|t| t.parse().ok())
        .collect()
}

/// The machine's edge choice (§5.5), the `edge` key of the local `settings` table.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum EdgeChoice {
    /// The shipped default.
    #[default]
    Default,
    /// A pasted ticket.
    Ticket(Box<ShareEdgeTicket>),
    /// Sharing has no edge.
    None,
}

/// The text of "none" in `settings`.
pub const NO_SHARING_EDGE: &str = "No sharing edge configured";

/// Parsed summary of the configured edge ticket, for Settings › Sharing even while disconnected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EdgeSummary {
    /// First 8 hex characters of the edge's pinned endpoint id (e.g. `72f4d775`).
    pub endpoint_id: String,
    /// Hostname of the ticket's relay URL, if present (e.g. `iroh.relay.theuth.io`).
    #[serde(default)]
    pub relay_host: Option<String>,
    /// Whether the ticket embeds an invite secret (`admission: invite`).
    pub has_invite: bool,
}

impl EdgeSummary {
    /// Summarize a parsed [`ShareEdgeTicket`] without exposing any invite secret.
    pub fn from_ticket(ticket: &ShareEdgeTicket) -> Self {
        let full = ticket.addr.id.to_string();
        let endpoint_id = full.chars().take(8).collect();
        let relay_host = ticket
            .addr
            .relay_urls()
            .next()
            .and_then(|u| u.host_str())
            .map(str::to_owned);
        Self {
            endpoint_id,
            relay_host,
            has_invite: ticket.invite.is_some(),
        }
    }
}

impl EdgeChoice {
    /// Stored form: `default`, `none`, or the ticket string.
    pub fn to_setting(&self) -> String {
        match self {
            EdgeChoice::Default => "default".into(),
            EdgeChoice::None => "none".into(),
            EdgeChoice::Ticket(t) => t.to_string(),
        }
    }

    /// Parse the stored form or a pasted value.
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        match s.trim() {
            "default" | "" => Ok(EdgeChoice::Default),
            "none" => Ok(EdgeChoice::None),
            t => Ok(EdgeChoice::Ticket(Box::new(t.parse().map_err(|e| {
                anyhow::anyhow!("not a share edge ticket: {e}")
            })?))),
        }
    }

    /// Tickets to dial, preferred first.
    pub fn tickets(&self) -> Vec<ShareEdgeTicket> {
        match self {
            EdgeChoice::Default => default_edges(),
            EdgeChoice::Ticket(t) => vec![(**t).clone()],
            EdgeChoice::None => Vec::new(),
        }
    }

    /// Summary of the primary ticket (`None` for `none` or when no default ticket parses).
    pub fn summary(&self) -> Option<EdgeSummary> {
        let t = self.tickets().into_iter().next()?;
        Some(EdgeSummary::from_ticket(&t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_never_parse_and_choice_roundtrips() {
        let edges = default_edges();
        assert_eq!(edges.len(), 2, "the live and the standby ticket both parse");
        assert_eq!(
            edges[0].addr.id.to_string(),
            "72f4d775e18884ea9e349619f3500927641d63db67b2b8a0ee0929cb69d8e038"
        );
        assert_eq!(
            edges[1].addr.id.to_string(),
            "8dc34c5495d079157b02ff81ddbd47de68b60ef9f579e86bb8d5fb46c670a075"
        );
        assert_eq!(EdgeChoice::parse("none").unwrap(), EdgeChoice::None);
        assert_eq!(
            EdgeChoice::parse("default").unwrap().to_setting(),
            "default"
        );
        assert!(EdgeChoice::parse("theuthedgeNOPE").is_err());
        let e: Expiry = serde_json::from_str("\"24h\"").unwrap();
        assert_eq!(e.duration().as_secs(), 86_400);
    }

    #[test]
    fn edge_summary_parses_default_none_and_custom_tickets() {
        assert_eq!(
            EdgeChoice::Default.summary(),
            Some(EdgeSummary {
                endpoint_id: "72f4d775".into(),
                relay_host: Some("iroh.relay.theuth.io".into()),
                has_invite: false,
            })
        );
        assert_eq!(EdgeChoice::None.summary(), None);

        let key = share_proto::SecretKey::from_bytes(&[0x42; 32]).public();
        let expected_prefix: String = key.to_string().chars().take(8).collect();
        let with_invite = ShareEdgeTicket {
            addr: share_proto::EndpointAddr::new(key)
                .with_relay_url("https://relay.selfhosted.example".parse().unwrap()),
            invite: Some(share_proto::Invite([0xab; 16])),
        };
        let parsed = EdgeChoice::parse(&format!("  {with_invite}\n")).unwrap();
        assert_eq!(
            parsed.summary(),
            Some(EdgeSummary {
                endpoint_id: expected_prefix.clone(),
                relay_host: Some("relay.selfhosted.example".into()),
                has_invite: true,
            })
        );

        let direct_only = ShareEdgeTicket {
            addr: share_proto::EndpointAddr::new(key)
                .with_ip_addr("203.0.113.10:7850".parse().unwrap()),
            invite: None,
        };
        assert_eq!(
            EdgeChoice::Ticket(Box::new(direct_only)).summary(),
            Some(EdgeSummary {
                endpoint_id: expected_prefix,
                relay_host: None,
                has_invite: false,
            })
        );

        assert!(EdgeChoice::parse("https://edge.example.com").is_err());
    }
}
