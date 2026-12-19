//! Port of `crates/desktop/ui/src/lib/model-search.ts`, `BUILTIN_LABEL` from
//! `crates/desktop/ui/src/components/settings/providers.ts`, and
//! `crates/desktop/ui/src/lib/harness-options.ts`.

use std::collections::BTreeMap;

use crate::wire::types::{ConfigOption, ModelInfo};

/// Display names of the built-in providers (85 §0.9); the engine sends the ids.
pub fn builtin_provider_label(id: &str) -> &str {
    match id {
        "google" => "Google",
        "opencode" => "OpenCode Zen",
        "opencode-go" => "OpenCode Go",
        "openrouter" => "OpenRouter",
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "xai" => "xAI",
        "cursor" => "Cursor",
        other => other,
    }
}

/// `query` lowercased and split on whitespace; empty -> browse mode, no scoring.
pub fn search_terms(query: &str) -> Vec<String> {
    query
        .trim()
        .to_lowercase()
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Byte index of `t` in `s` where it starts a word (index 0 or preceded by a non-`[a-z0-9]`),
/// else `None`.
fn boundary_index(s: &str, t: &str) -> Option<usize> {
    if t.is_empty() {
        return None;
    }
    let mut start = 0;
    while let Some(rel) = s[start..].find(t) {
        let idx = start + rel;
        let at_boundary = if idx == 0 {
            true
        } else {
            s[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        };
        if at_boundary {
            return Some(idx);
        }
        let step = s[idx..].chars().next().map_or(1, char::len_utf8);
        start = idx + step;
    }
    None
}

/// §2.2 per-term tier of `m` for the lowercase term `t`: 100/90/80/70/65/60/40/30, 0 when nothing
/// matches.
pub fn term_tier(m: &ModelInfo, t: &str) -> i32 {
    let name = m.name.to_lowercase();
    let id = m.id.to_lowercase();
    let provider = m.provider.to_lowercase();
    let tail = match id.find('/') {
        Some(slash) => &id[slash + 1..],
        None => id.as_str(),
    };
    if name == t || tail == t {
        return 100;
    }
    if name.starts_with(t) {
        return 90;
    }
    if boundary_index(&name, t).is_some_and(|i| i > 0) {
        return 80;
    }
    if provider == t {
        return 70;
    }
    if provider.starts_with(t) {
        return 65;
    }
    if boundary_index(tail, t).is_some() {
        return 60;
    }
    if name.contains(t) {
        return 40;
    }
    if id.contains(t) {
        return 30;
    }
    0
}

/// §2.2: models matching every term of `query`, score descending, ties in catalog order (`models`'
/// order). Per term, tiers 40/30 count only when no model reaches >= 60 for it. No terms ->
/// `models` unchanged.
pub fn rank_models(models: &[ModelInfo], query: &str) -> Vec<ModelInfo> {
    let terms = search_terms(query);
    if terms.is_empty() {
        return models.to_vec();
    }
    let mut scores = vec![0i32; models.len()];
    for t in &terms {
        let tiers: Vec<i32> = models.iter().map(|m| term_tier(m, t)).collect();
        let gated = tiers.iter().any(|&x| x >= 60);
        for (i, &x) in tiers.iter().enumerate() {
            if scores[i] < 0 {
                continue;
            }
            let tier = if gated && x < 60 { 0 } else { x };
            scores[i] = if tier == 0 { -1 } else { scores[i] + tier };
        }
    }
    let mut ranked: Vec<(usize, i32)> = scores
        .into_iter()
        .enumerate()
        .filter(|&(_, score)| score > 0)
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().map(|(i, _)| models[i].clone()).collect()
}

/// Distinct providers of `models` with their model counts, A->Z by id.
pub fn providers_of(models: &[ModelInfo]) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for m in models {
        *counts.entry(m.provider.clone()).or_insert(0) += 1;
    }
    counts.into_iter().collect()
}

/// The models of `provider`, sorted by name (case-insensitive), then id.
pub fn models_of_provider(models: &[ModelInfo], provider: &str) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = models
        .iter()
        .filter(|m| m.provider == provider)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        let an = a.name.to_lowercase();
        let bn = b.name.to_lowercase();
        an.cmp(&bn).then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// The two options the harness picker addresses: the `model` select and the `thought_level` select.
pub fn harness_groups<'a>(
    options: &'a [ConfigOption],
) -> (Option<&'a ConfigOption>, Option<&'a ConfigOption>) {
    let model = options
        .iter()
        .find(|o| o.category.as_deref() == Some("model"))
        .or_else(|| {
            options.iter().find(|o| {
                o.id.to_ascii_lowercase().contains("model")
                    || o.name.to_ascii_lowercase().contains("model")
            })
        });
    let effort = options
        .iter()
        .find(|o| o.category.as_deref() == Some("thought_level"));
    (model, effort)
}

/// The label of `option`'s current value (its name, else the raw value); `pending` overrides it as
/// `→ value (after this turn)`.
pub fn harness_current(option: Option<&ConfigOption>, pending: Option<&str>) -> Option<String> {
    let option = option?;
    if let Some(p) = pending {
        return Some(format!("→ {p} (after this turn)"));
    }
    let found = option
        .options
        .iter()
        .find(|v| v.value == option.current)
        .map(|v| v.name.clone());
    Some(found.unwrap_or_else(|| option.current.clone()))
}

/// Whether `agent` names an external ACP harness (a non-empty string).
pub fn is_harness_session(agent: Option<&str>) -> bool {
    agent.is_some_and(|a| !a.trim().is_empty())
}

/// Standard tooltip / refusal copy for a native-only control on an external harness session.
pub fn not_available_reason(agent: &str) -> String {
    format!("not available for {} sessions", agent.trim())
}
