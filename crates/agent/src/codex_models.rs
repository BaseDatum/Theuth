//! Live Codex model discovery (`GET https://chatgpt.com/backend-api/codex/models`)
//! and plan-aware default selection for ChatGPT subscription logins.
//!
//! When a user signs in with ChatGPT (`openai` OAuth), inference routes to the
//! Codex backend (`https://chatgpt.com/backend-api/codex/responses`) rather than
//! the OpenAI developer API. The bundled models.dev `openai` block includes API-only
//! and retired slugs (such as `gpt-5.4` and `gpt-5.4-pro`) that Plus and Free
//! ChatGPT accounts cannot run on Codex. We therefore query the Codex backend's
//! per-account `/models` endpoint (matching `openai/codex` `codex-api/src/endpoint/models.rs`)
//! and fall back to plan-tier rules keyed off the OAuth token's `chatgpt_plan_type`
//! claim when the live endpoint is unavailable.

use std::time::Duration;

use models::Catalog;
use serde::Deserialize;

use crate::ModelInfo;

/// Client version sent to `GET /backend-api/codex/models?client_version=...`.
/// Matches `openai/codex` `rust-v0.178.0`, so `minimal_client_version` gates
/// do not hide current GPT-6 Codex models.
pub(crate) const CODEX_CLIENT_VERSION: &str = "0.178.0";

/// Bound on a single `/backend-api/codex/models` fetch so sign-in and refresh
/// never block indefinitely on a black-holed network.
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);

/// Response envelope of `GET /backend-api/codex/models`.
#[derive(Debug, Deserialize)]
struct CodexModelsResponse {
    #[serde(default)]
    models: Vec<CodexModel>,
}

/// One reasoning effort option advertised by a Codex model entry.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct CodexReasoningLevel {
    pub effort: String,
}

/// One model entry returned by `GET /backend-api/codex/models`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct CodexModel {
    pub slug: String,
    #[serde(default)]
    pub display_name: String,
    /// `"list"` (picker-visible), `"hide"`, or `"none"`.
    #[serde(default)]
    pub visibility: String,
    /// Ascending display/default priority; lower values sort first.
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub supported_reasoning_levels: Vec<CodexReasoningLevel>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
}

fn default_priority() -> i32 {
    i32::MAX
}

impl CodexModel {
    /// Picker-visible entry (`visibility == "list"` or omitted; excludes `"hide"` / `"none"`).
    pub(crate) fn visible(&self) -> bool {
        self.visibility.is_empty() || self.visibility.eq_ignore_ascii_case("list")
    }

    /// Convert to a wire [`ModelInfo`] for `provider` (`openai` or `openai-<suffix>`),
    /// enriching with bundled catalog metadata when present and falling back to the
    /// live payload for newer models not yet in `models.json`.
    pub(crate) fn to_model_info(&self, catalog: &Catalog, provider: &str) -> ModelInfo {
        let full_id = format!("{provider}/{}", self.slug);
        if let Some((_, m)) = catalog.get(&full_id) {
            let mut info = ModelInfo::new(provider, m);
            if !self.display_name.is_empty() && info.name == info.id {
                info.name = self.display_name.clone();
            }
            return info;
        }
        let near = catalog.closest(&full_id);
        let name = if self.display_name.is_empty() {
            self.slug.clone()
        } else {
            self.display_name.clone()
        };
        let context = self
            .context_window
            .or_else(|| near.map(|m| m.limit.context))
            .unwrap_or(0);
        let efforts: Vec<String> = if !self.supported_reasoning_levels.is_empty() {
            let mut out = vec!["off".to_owned()];
            for lvl in &self.supported_reasoning_levels {
                if !lvl.effort.is_empty()
                    && lvl.effort != "off"
                    && !out.iter().any(|e| e == &lvl.effort)
                {
                    out.push(lvl.effort.clone());
                }
            }
            out
        } else {
            near.map(|m| m.efforts()).unwrap_or_default()
        };
        let reasoning = !efforts.is_empty() || near.is_some_and(|m| m.reasoning);
        let image = if !self.input_modalities.is_empty() {
            self.input_modalities
                .iter()
                .any(|m| m.eq_ignore_ascii_case("image"))
        } else {
            near.is_some_and(|m| m.image)
        };
        let budget = near.and_then(|m| m.budget());
        ModelInfo {
            id: full_id,
            name,
            provider: provider.to_owned(),
            context,
            reasoning,
            image,
            efforts,
            budget_min: budget.map(|b| b.0),
            budget_max: budget.and_then(|b| b.1),
            local: false,
        }
    }
}

/// Fetch the signed-in account's Codex model catalog from `{base_url}/models`.
pub(crate) async fn fetch_models(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    account_id: Option<&str>,
) -> Result<Vec<CodexModel>, String> {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/models?client_version={CODEX_CLIENT_VERSION}");
    let mut req = http
        .get(&url)
        .timeout(FETCH_TIMEOUT)
        .header("authorization", format!("Bearer {access_token}"))
        .header("originator", "codex_cli_rs")
        .header("accept", "application/json")
        .header("user-agent", format!("theuth/{}", platform::version::get()));
    if let Some(id) = account_id.filter(|s| !s.is_empty()) {
        req = req.header("chatgpt-account-id", id);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("codex models request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("codex models endpoint returned {status}"));
    }
    let body: CodexModelsResponse = resp
        .json()
        .await
        .map_err(|e| format!("codex models decode failed: {e}"))?;
    let mut models: Vec<CodexModel> = body
        .models
        .into_iter()
        .filter(|m| !m.slug.trim().is_empty())
        .collect();
    if models.is_empty() {
        return Err("codex models endpoint returned no models".into());
    }
    models.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.slug.cmp(&b.slug))
    });
    Ok(models)
}

/// Coarse subscription tier derived from OpenAI's `chatgpt_plan_type` JWT claim
/// (`openai/codex` `codex-rs/protocol/src/auth.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodexPlanTier {
    /// Free / Go: lightweight everyday models (`gpt-6-luna`, etc.).
    Free,
    /// Plus / Team / Business / Edu / Sci: balanced coding models (`gpt-6.2-sol`, etc.).
    Plus,
    /// Pro / ProLite / ProMax / Enterprise / EduPro: frontier models (`gpt-6.3-astra`, `gpt-6.2-astra`).
    Pro,
    /// Plan claim absent or unrecognized: choose a conservative, universally usable default.
    Unknown,
}

impl CodexPlanTier {
    /// Classify a raw `chatgpt_plan_type` value (case-insensitive).
    pub(crate) fn from_raw(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Unknown;
        };
        match raw.to_ascii_lowercase().as_str() {
            "free" | "go" => Self::Free,
            "plus"
            | "team"
            | "business"
            | "edu"
            | "education"
            | "edu_plus"
            | "sci"
            | "sci_plus"
            | "self_serve_business_prolite"
            | "self_serve_business_usage_based" => Self::Plus,
            "pro"
            | "prolite"
            | "promax"
            | "enterprise"
            | "hc"
            | "ent26"
            | "edu_pro"
            | "hc_consumption"
            | "law"
            | "finserv"
            | "enterprise_cbp_automation"
            | "enterprise_cbp_usage_based" => Self::Pro,
            _ => Self::Unknown,
        }
    }
}

/// `gpt-5.4` and `gpt-5.4-pro` (retired from Codex and rejected on Free/Plus ChatGPT logins).
/// Lightweight `gpt-5.4-mini` / `gpt-5.4-nano` are distinct slugs and not matched here.
pub(crate) fn is_gpt_54_flagship(slug: &str) -> bool {
    let s = slug.to_ascii_lowercase();
    s == "gpt-5.4"
        || s == "gpt-5.4-pro"
        || (s.starts_with("gpt-5.4-") && !s.contains("mini") && !s.contains("nano"))
}

/// Models usable on ChatGPT Free / Go subscriptions.
pub(crate) fn free_plan_allows(slug: &str) -> bool {
    let s = slug.to_ascii_lowercase();
    if s.contains("image")
        || s.contains("embed")
        || s.contains("healthcare")
        || s.starts_with("gpt-4")
        || s.starts_with("o3")
        || is_gpt_54_flagship(&s)
    {
        return false;
    }
    s.ends_with("-luna")
        || s.ends_with("-mini")
        || s.ends_with("-nano")
        || s.contains("-luna-")
        || s.contains("-mini-")
        || s.contains("-nano-")
}

/// Filter for the bundled static `openai` catalog when a ChatGPT login has no live
/// `/backend-api/codex/models` listing yet: drops API-only / retired slugs and matches
/// the account's plan tier.
pub(crate) fn fallback_codex_visible(tier: CodexPlanTier, slug: &str) -> bool {
    let s = slug.to_ascii_lowercase();
    if s.contains("embed")
        || s.contains("image")
        || s.contains("healthcare")
        || s.starts_with("gpt-4")
        || s.starts_with("o3")
        || s.starts_with("gpt-daybreak-")
        || s == "codex-auto-review"
        || s.ends_with("-pro")
        || is_gpt_54_flagship(&s)
    {
        return false;
    }
    if !s.starts_with("gpt-") {
        return false;
    }
    match tier {
        CodexPlanTier::Free => free_plan_allows(&s),
        CodexPlanTier::Plus | CodexPlanTier::Unknown => !s.contains("-astra"),
        CodexPlanTier::Pro => true,
    }
}

/// Ordered fallback slugs per plan tier when the live `/codex/models` list is unavailable.
fn plan_fallback_candidates(tier: CodexPlanTier) -> &'static [&'static str] {
    match tier {
        CodexPlanTier::Free => &["gpt-6-luna", "gpt-5.6-luna", "gpt-5.4-mini"],
        CodexPlanTier::Plus => &[
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
        ],
        CodexPlanTier::Pro => &[
            "gpt-6.3-astra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6-sol",
        ],
        CodexPlanTier::Unknown => &[
            "gpt-6-luna",
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-5.6-luna",
        ],
    }
}

/// Pick the best working session default (`{provider}/{slug}`) for a ChatGPT login.
///
/// Prefers the live `/backend-api/codex/models` response (sorted by Codex `priority`
/// ascending, filtered to picker-visible entries and guarded against plan-incompatible
/// defaults), falling back to the plan-safe candidates from the bundled catalog.
pub(crate) fn pick_default(
    provider: &str,
    live: Option<&[CodexModel]>,
    plan_raw: Option<&str>,
    catalog: &Catalog,
) -> String {
    let tier = CodexPlanTier::from_raw(plan_raw);
    if let Some(models) = live {
        let mut visible: Vec<&CodexModel> = models.iter().filter(|m| m.visible()).collect();
        visible.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.slug.cmp(&b.slug))
        });
        let picked = match tier {
            CodexPlanTier::Pro => visible.first().copied(),
            CodexPlanTier::Free => visible
                .iter()
                .copied()
                .find(|m| free_plan_allows(&m.slug))
                .or_else(|| {
                    visible
                        .iter()
                        .copied()
                        .find(|m| !is_gpt_54_flagship(&m.slug))
                }),
            CodexPlanTier::Plus | CodexPlanTier::Unknown => visible
                .iter()
                .copied()
                .find(|m| !is_gpt_54_flagship(&m.slug)),
        };
        if let Some(m) = picked {
            return format!("{provider}/{}", m.slug);
        }
    }

    let candidates = plan_fallback_candidates(tier);
    for slug in candidates {
        let full = format!("{provider}/{slug}");
        if catalog.get(&full).is_some() {
            return full;
        }
    }
    format!("{provider}/{}", candidates[0])
}

/// Whether `current_model` is on ChatGPT provider `provider` AND cannot be used by
/// this account/plan, so it should be migrated to [`pick_default`] instead of failing
/// every new session.
///
/// Never returns `true` for models belonging to a different provider.
pub(crate) fn is_unusable_default(
    current_model: &str,
    provider: &str,
    live: Option<&[CodexModel]>,
    plan_raw: Option<&str>,
) -> bool {
    let Some(slug) = current_model
        .strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return false;
    };
    let tier = CodexPlanTier::from_raw(plan_raw);
    if let Some(models) = live
        && !models.is_empty()
    {
        if !models.iter().any(|m| m.slug == slug) {
            return true;
        }
        return tier != CodexPlanTier::Pro && is_gpt_54_flagship(slug);
    }
    if is_gpt_54_flagship(slug) && tier != CodexPlanTier::Pro {
        return true;
    }
    tier == CodexPlanTier::Free && !free_plan_allows(slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(slug: &str, priority: i32, visibility: &str) -> CodexModel {
        CodexModel {
            slug: slug.into(),
            display_name: slug.into(),
            visibility: visibility.into(),
            priority,
            context_window: Some(272_000),
            supported_reasoning_levels: vec![],
            input_modalities: vec!["text".into(), "image".into()],
        }
    }

    #[test]
    fn plan_tier_classification_matches_codex_plans() {
        assert_eq!(CodexPlanTier::from_raw(Some("free")), CodexPlanTier::Free);
        assert_eq!(CodexPlanTier::from_raw(Some("go")), CodexPlanTier::Free);
        assert_eq!(CodexPlanTier::from_raw(Some("plus")), CodexPlanTier::Plus);
        assert_eq!(CodexPlanTier::from_raw(Some("team")), CodexPlanTier::Plus);
        assert_eq!(
            CodexPlanTier::from_raw(Some("business")),
            CodexPlanTier::Plus
        );
        assert_eq!(CodexPlanTier::from_raw(Some("pro")), CodexPlanTier::Pro);
        assert_eq!(CodexPlanTier::from_raw(Some("promax")), CodexPlanTier::Pro);
        assert_eq!(
            CodexPlanTier::from_raw(Some("enterprise")),
            CodexPlanTier::Pro
        );
        assert_eq!(CodexPlanTier::from_raw(None), CodexPlanTier::Unknown);
        assert_eq!(
            CodexPlanTier::from_raw(Some("unknown")),
            CodexPlanTier::Unknown
        );
    }

    #[test]
    fn no_gpt_54_default_unless_plan_allows_it() {
        let cat = Catalog::load(std::path::Path::new("/nonexistent"));
        let with_54_top = vec![
            model("gpt-5.4", 1, "list"),
            model("gpt-6.2-sol", 2, "list"),
            model("gpt-6-luna", 8, "list"),
        ];
        // Plus, Free, and Unknown must skip gpt-5.4 even if listed at priority 1.
        assert_eq!(
            pick_default("openai", Some(&with_54_top), Some("plus"), &cat),
            "openai/gpt-6.2-sol"
        );
        assert_eq!(
            pick_default("openai", Some(&with_54_top), Some("free"), &cat),
            "openai/gpt-6-luna"
        );
        assert_eq!(
            pick_default("openai", Some(&with_54_top), None, &cat),
            "openai/gpt-6.2-sol"
        );
        // Pro plan allows what the live backend prioritizes (e.g. gpt-5.4 only when explicitly top).
        assert_eq!(
            pick_default("openai", Some(&with_54_top), Some("pro"), &cat),
            "openai/gpt-5.4"
        );
        // Offline (no live list): never gpt-5.4 for any plan.
        for plan in [None, Some("free"), Some("plus"), Some("pro")] {
            let picked = pick_default("openai", None, plan, &cat);
            assert!(!picked.contains("gpt-5.4"), "plan {plan:?} picked {picked}");
        }
    }

    #[test]
    fn hidden_models_are_never_picked_as_default() {
        let cat = Catalog::load(std::path::Path::new("/nonexistent"));
        let live = vec![
            model("codex-auto-review", 0, "hide"),
            model("gpt-daybreak-blue-latest", 1, "hide"),
            model("gpt-6.2-sol", 2, "list"),
        ];
        assert_eq!(
            pick_default("openai", Some(&live), Some("plus"), &cat),
            "openai/gpt-6.2-sol"
        );
        assert_eq!(
            pick_default("openai", Some(&live), Some("pro"), &cat),
            "openai/gpt-6.2-sol"
        );
    }

    #[tokio::test]
    async fn fetch_models_parses_and_sorts_by_priority() {
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(query_param("client_version", CODEX_CLIENT_VERSION))
            .and(header("authorization", "Bearer tok-123"))
            .and(header("chatgpt-account-id", "acct-42"))
            .and(header("originator", "codex_cli_rs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    { "slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "visibility": "list", "priority": 8 },
                    { "slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list", "priority": 2 },
                    { "slug": "codex-auto-review", "display_name": "Auto Review", "visibility": "hide", "priority": 1 }
                ]
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let got = fetch_models(&http, &server.uri(), "tok-123", Some("acct-42"))
            .await
            .unwrap();
        let slugs: Vec<&str> = got.iter().map(|m| m.slug.as_str()).collect();
        assert_eq!(
            slugs,
            vec!["codex-auto-review", "gpt-6.2-sol", "gpt-6-luna"]
        );
    }
}
