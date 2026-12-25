//! Live `models.dev` catalog (design 256): trim, three-layer merge, disk cache, metadata and diffs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use models::catalog_live::{
    CatalogMeta, CatalogSource, MIN_FETCHED_MODELS, MIN_FETCHED_PROVIDERS, ProviderCatalogDiff,
    active_source, diff_catalogs, diff_provider, fetched_path, load_fetched_overlay, meta_path,
    parse_fetched_file, read_meta, trim_models_dev, validate_fetched_catalog,
    write_fetched_catalog, write_meta,
};
use models::{Catalog, Limit, Model, Protocol, Provider};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "models-live-catalog-{}-{}-{n}",
            std::process::id(),
            label
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_model(id: &str, context: u32, output: u32) -> Model {
    Model {
        id: id.to_owned(),
        name: id.to_owned(),
        limit: Limit {
            context,
            output,
            ..Limit::default()
        },
        cost: None,
        reasoning: false,
        tool_call: false,
        image: false,
        reasoning_options: vec![],
        protocol: None,
        canonical: None,
    }
}

fn make_provider(id: &str, models: &[(&str, u32, u32)]) -> (String, Provider) {
    let models = models
        .iter()
        .map(|(mid, ctx, out)| ((*mid).to_owned(), make_model(mid, *ctx, *out)))
        .collect();
    (
        id.to_owned(),
        Provider {
            id: id.to_owned(),
            name: id.to_owned(),
            env: vec![],
            local: false,
            models,
        },
    )
}

#[test]
fn trim_models_dev_filters_routable_maps_fields_and_applies_zen_overrides() {
    let raw = r#"{
        "unknown-vendor": {
            "id": "unknown-vendor",
            "name": "Unknown Vendor",
            "npm": "@ai-sdk/openai-compatible",
            "models": {
                "mystery-1": {
                    "id": "mystery-1",
                    "name": "Mystery 1",
                    "limit": { "context": 64000, "output": 4096 }
                }
            }
        },
        "anthropic": {
            "name": "Anthropic",
            "env": ["ANTHROPIC_API_KEY"],
            "npm": "@ai-sdk/anthropic",
            "models": {
                "claude-opus-5-6": {
                    "id": "claude-opus-5-6",
                    "name": "Claude Opus 5.6",
                    "limit": { "context": 1000000, "output": 128000 },
                    "cost": {
                        "input": 5.0,
                        "output": 25.0,
                        "cache_read": 0.5,
                        "cache_write": 6.25
                    },
                    "reasoning": true,
                    "tool_call": true,
                    "modalities": {
                        "input": ["text", "image"],
                        "output": ["text"]
                    }
                },
                "claude-text-only": {
                    "id": "claude-text-only",
                    "name": "Claude Text Only",
                    "limit": { "context": 200000, "output": 8192 },
                    "modalities": {
                        "input": ["text"],
                        "output": ["text"]
                    }
                }
            }
        },
        "opencode": {
            "id": "opencode",
            "name": "OpenCode Zen",
            "env": ["OPENCODE_API_KEY"],
            "npm": "@ai-sdk/openai-compatible",
            "models": {
                "jev-1.13": {
                    "id": "jev-1.13",
                    "name": "Jev 1.13",
                    "limit": { "context": 128000, "output": 8192 },
                    "provider": { "npm": "@ai-sdk/openai" }
                },
                "qwen3.7-max": {
                    "id": "qwen3.7-max",
                    "name": "Qwen 3.7 Max",
                    "limit": { "context": 262144, "output": 65536 },
                    "provider": { "npm": "@ai-sdk/openai-compatible" },
                    "canonical_model_id": "alibaba/qwen3.7-max"
                },
                "gemini-3.5-flash": {
                    "id": "gemini-3.5-flash",
                    "name": "Gemini 3.5 Flash",
                    "limit": { "context": 1048576, "output": 65536 },
                    "provider": { "npm": "@ai-sdk/google" },
                    "canonical_model_id": "google/gemini-3.5-flash"
                }
            }
        }
    }"#;

    let trimmed = trim_models_dev(raw).expect("valid raw models.dev payload");
    assert!(!trimmed.contains_key("unknown-vendor"));
    assert_eq!(trimmed.len(), 2);

    let anthropic = &trimmed["anthropic"];
    assert_eq!(anthropic.id, "anthropic");
    let opus = &anthropic.models["claude-opus-5-6"];
    assert!(opus.image);
    assert_eq!(opus.protocol, Some(Protocol::Anthropic));
    let cost = opus.cost.expect("opus cost present");
    assert_eq!(cost.cache_write, Some(6.25));
    assert_eq!(cost.cache_write_1h, Some(10.0));

    let text_only = &anthropic.models["claude-text-only"];
    assert!(!text_only.image);
    assert_eq!(text_only.protocol, Some(Protocol::Anthropic));

    let opencode = &trimmed["opencode"];
    assert!(!opencode.models.contains_key("jev-1.13"));
    let qwen = &opencode.models["qwen3.7-max"];
    assert_eq!(qwen.protocol, Some(Protocol::Anthropic));
    assert_eq!(qwen.canonical.as_deref(), Some("alibaba/qwen3.7-max"));

    let gemini = &opencode.models["gemini-3.5-flash"];
    assert_eq!(gemini.protocol, Some(Protocol::Gemini));
    assert_eq!(gemini.canonical.as_deref(), Some("google/gemini-3.5-flash"));
}

#[test]
fn trim_models_dev_rejects_empty_and_malformed_json() {
    assert!(trim_models_dev("").is_err());
    assert!(trim_models_dev("{bad").is_err());
    assert_eq!(
        trim_models_dev("{}").unwrap_err(),
        "models.dev catalog is empty"
    );
    let nonroutable_only = r#"{
        "nonroutable": {
            "id": "nonroutable",
            "name": "Non-Routable",
            "models": {
                "m1": {
                    "id": "m1",
                    "name": "M1",
                    "limit": { "context": 32000, "output": 4096 }
                }
            }
        }
    }"#;
    assert_eq!(
        trim_models_dev(nonroutable_only).unwrap_err(),
        "models.dev catalog is empty"
    );

    let empty_models = r#"{
        "anthropic": {
            "id": "anthropic",
            "name": "Anthropic",
            "models": {}
        }
    }"#;
    assert_eq!(
        trim_models_dev(empty_models).unwrap_err(),
        "models.dev catalog is empty"
    );

    assert!(parse_fetched_file("").is_err());
    assert!(parse_fetched_file("{bad").is_err());
    assert_eq!(
        parse_fetched_file("{}").unwrap_err(),
        "models.dev catalog is empty"
    );
    assert_eq!(
        parse_fetched_file(nonroutable_only).unwrap_err(),
        "models.dev catalog is empty"
    );
}

#[test]
fn three_layer_merge_precedence_bundled_fetched_user() {
    let dir = TempDir::new("three-layer");
    let baseline_dir = TempDir::new("three-layer-baseline");
    let baseline = Catalog::load(baseline_dir.path());
    assert!(baseline.get("anthropic/claude-sonnet-4-5").is_some());
    assert!(baseline.get("anthropic/claude-haiku-4-5").is_some());
    assert!(baseline.get("openai/gpt-5").is_some());

    // Layer 2 (models.dev.json): adds claude-opus-5-6, keeps claude-sonnet-4-5,
    // drops claude-haiku-4-5, leaves openai absent so openai falls back to bundled.
    let mut fetched = BTreeMap::new();
    fetched.insert(
        "anthropic".to_owned(),
        Provider {
            id: String::new(),
            name: String::new(),
            env: vec![],
            local: false,
            models: BTreeMap::from([
                (
                    "claude-sonnet-4-5".to_owned(),
                    make_model("claude-sonnet-4-5", 200_000, 64_000),
                ),
                (
                    "claude-opus-5-6".to_owned(),
                    make_model("claude-opus-5-6", 1_000_000, 128_000),
                ),
            ]),
        },
    );
    write_fetched_catalog(dir.path(), &fetched).expect("write models.dev.json");

    // Layer 3 (models.json): overrides claude-opus-5-6 context to 999_999 and adds custom model.
    let user_json = r#"{
        "anthropic": {
            "models": {
                "claude-opus-5-6": {
                    "id": "claude-opus-5-6",
                    "name": "My Opus 5.6",
                    "limit": { "context": 999999, "output": 64000 }
                },
                "my-custom-claude": {
                    "id": "my-custom-claude",
                    "name": "My Custom Claude",
                    "limit": { "context": 123456, "output": 4096 }
                }
            }
        }
    }"#;
    std::fs::write(dir.path().join("models.json"), user_json).expect("write models.json");

    assert_eq!(active_source(dir.path()), CatalogSource::Fetched);
    let cat = Catalog::load(dir.path());

    let (anth, opus) = cat
        .get("anthropic/claude-opus-5-6")
        .expect("fetched model with user override");
    assert_eq!(opus.limit.context, 999_999);
    assert!(!anth.name.is_empty(), "bundled provider name preserved");
    assert!(!anth.env.is_empty(), "bundled provider env preserved");

    assert!(cat.get("anthropic/claude-sonnet-4-5").is_some());
    let custom = cat
        .get("anthropic/my-custom-claude")
        .expect("custom user model survives")
        .1;
    assert_eq!(custom.limit.context, 123_456);

    assert!(
        cat.get("anthropic/claude-haiku-4-5").is_none(),
        "bundled model removed by models.dev.json should be absent"
    );
    assert!(
        cat.get("openai/gpt-5").is_some(),
        "provider absent from models.dev.json falls back to bundled"
    );
}

#[test]
fn raw_api_json_dropped_in_models_dev_json_loads_cleanly() {
    let dir = TempDir::new("raw-drop");
    let raw_api = r#"{
        "non-routable-vendor": {
            "id": "non-routable-vendor",
            "name": "Non Routable",
            "npm": "@ai-sdk/openai-compatible",
            "models": {
                "ignored-1": {
                    "id": "ignored-1",
                    "name": "Ignored 1",
                    "limit": { "context": 32000, "output": 4096 }
                }
            }
        },
        "anthropic": {
            "id": "anthropic",
            "name": "Anthropic",
            "env": ["ANTHROPIC_API_KEY"],
            "npm": "@ai-sdk/anthropic",
            "models": {
                "claude-opus-5-6": {
                    "id": "claude-opus-5-6",
                    "name": "Claude Opus 5.6",
                    "limit": { "context": 1000000, "output": 128000 },
                    "cost": {
                        "input": 4.0,
                        "output": 20.0,
                        "cache_write": 5.0
                    },
                    "modalities": {
                        "input": ["text", "image"],
                        "output": ["text"]
                    }
                }
            }
        }
    }"#;
    std::fs::write(fetched_path(dir.path()), raw_api).expect("write raw models.dev.json");

    assert_eq!(active_source(dir.path()), CatalogSource::Fetched);
    let cat = Catalog::load(dir.path());
    assert!(
        cat.providers().all(|p| p.id != "non-routable-vendor"),
        "non-routable providers are skipped"
    );
    let (_, model) = cat
        .get("anthropic/claude-opus-5-6")
        .expect("raw api.json anthropic model loads");
    assert!(model.image);
    assert_eq!(model.protocol, Some(Protocol::Anthropic));
    assert_eq!(model.cost.expect("cost present").cache_write_1h, Some(8.0));
}

#[test]
fn corrupt_or_empty_models_dev_json_falls_back_to_bundled() {
    let baseline_dir = TempDir::new("fallback-baseline");
    assert_eq!(active_source(baseline_dir.path()), CatalogSource::Bundled);
    let baseline = Catalog::load(baseline_dir.path());

    let truncated_dir = TempDir::new("fallback-truncated");
    std::fs::write(fetched_path(truncated_dir.path()), r#"{"anthropic":"#)
        .expect("write truncated json");
    assert_eq!(active_source(truncated_dir.path()), CatalogSource::Bundled);
    assert!(load_fetched_overlay(truncated_dir.path()).is_none());
    let truncated_cat = Catalog::load(truncated_dir.path());
    assert_eq!(truncated_cat.counts(), baseline.counts());
    assert!(truncated_cat.get("anthropic/claude-sonnet-4-5").is_some());

    let empty_dir = TempDir::new("fallback-empty");
    std::fs::write(fetched_path(empty_dir.path()), "{}").expect("write empty json");
    assert_eq!(active_source(empty_dir.path()), CatalogSource::Bundled);
    assert!(load_fetched_overlay(empty_dir.path()).is_none());
    let empty_cat = Catalog::load(empty_dir.path());
    assert_eq!(empty_cat.counts(), baseline.counts());
    assert!(empty_cat.get("anthropic/claude-sonnet-4-5").is_some());
}

#[test]
fn meta_round_trip_and_corrupt_default() {
    let dir = TempDir::new("meta");
    assert_eq!(read_meta(dir.path()), CatalogMeta::default());

    let nested = dir.path().join("nested-data");
    let meta = CatalogMeta {
        fetched_at_ms: Some(1_798_146_000_000),
        last_attempt_at_ms: Some(1_798_146_001_000),
        etag: Some("\"abc123\"".to_owned()),
        last_modified: Some("Fri, 25 Dec 2026 00:00:00 GMT".to_owned()),
        last_error: Some("HTTP 503 Service Unavailable".to_owned()),
        last_error_at_ms: Some(1_798_146_002_000),
        last_changed_at_ms: Some(1_798_146_000_000),
        last_diff: vec![ProviderCatalogDiff {
            provider: "anthropic".to_owned(),
            added: vec!["claude-opus-5-6".to_owned(), "claude-sonnet-5-6".to_owned()],
            removed: vec!["claude-haiku-4-5".to_owned()],
        }],
    };

    write_meta(&nested, &meta).expect("write_meta");
    assert_eq!(read_meta(&nested), meta);

    std::fs::write(meta_path(&nested), "{corrupt").expect("write corrupt meta");
    assert_eq!(read_meta(&nested), CatalogMeta::default());
}

#[test]
fn diff_catalogs_and_diff_provider_ignore_aliases_and_sort() {
    let before_dir = TempDir::new("diff-before");
    let after_dir = TempDir::new("diff-after");

    let before_fetched = BTreeMap::from([
        make_provider(
            "openai",
            &[("gpt-old", 128_000, 16_000), ("gpt-keep", 128_000, 16_000)],
        ),
        make_provider(
            "anthropic",
            &[
                ("claude-b", 200_000, 64_000),
                ("claude-a", 200_000, 64_000),
                ("claude-keep", 200_000, 64_000),
            ],
        ),
        make_provider("google", &[("gemini-same", 1_000_000, 65_536)]),
    ]);
    let after_fetched = BTreeMap::from([
        make_provider(
            "openai",
            &[
                ("gpt-keep", 128_000, 16_000),
                ("gpt-z", 128_000, 16_000),
                ("gpt-a", 128_000, 16_000),
            ],
        ),
        make_provider(
            "anthropic",
            &[
                ("claude-keep", 200_000, 64_000),
                ("claude-z", 200_000, 64_000),
                ("claude-c", 200_000, 64_000),
            ],
        ),
        make_provider("google", &[("gemini-same", 1_000_000, 65_536)]),
    ]);

    write_fetched_catalog(before_dir.path(), &before_fetched).expect("write before");
    write_fetched_catalog(after_dir.path(), &after_fetched).expect("write after");

    let accounts = [("anthropic-work".to_owned(), "anthropic".to_owned())];
    let before = Catalog::load_accounts(before_dir.path(), &|_| false, &accounts);
    let after = Catalog::load_accounts(after_dir.path(), &|_| false, &accounts);
    assert_eq!(before.alias_of("anthropic-work"), Some("anthropic"));
    assert_eq!(after.alias_of("anthropic-work"), Some("anthropic"));

    let diffs = diff_catalogs(&before, &after);
    assert_eq!(
        diffs,
        vec![
            ProviderCatalogDiff {
                provider: "anthropic".to_owned(),
                added: vec!["claude-c".to_owned(), "claude-z".to_owned()],
                removed: vec!["claude-a".to_owned(), "claude-b".to_owned()],
            },
            ProviderCatalogDiff {
                provider: "openai".to_owned(),
                added: vec!["gpt-a".to_owned(), "gpt-z".to_owned()],
                removed: vec!["gpt-old".to_owned()],
            },
        ]
    );

    assert_eq!(
        diff_provider(&before, &after, "anthropic"),
        (
            vec!["claude-c".to_owned(), "claude-z".to_owned()],
            vec!["claude-a".to_owned(), "claude-b".to_owned()],
        )
    );
    assert_eq!(
        diff_provider(&before, &after, "anthropic-work"),
        (
            vec!["claude-c".to_owned(), "claude-z".to_owned()],
            vec!["claude-a".to_owned(), "claude-b".to_owned()],
        )
    );
    assert_eq!(diff_provider(&before, &after, "google"), (vec![], vec![]));
    assert_eq!(
        diff_provider(&before, &after, "nonexistent"),
        (vec![], vec![])
    );
}

#[test]
fn validate_fetched_catalog_enforces_sane_minimums() {
    let empty: BTreeMap<String, Provider> = BTreeMap::new();
    assert_eq!(
        validate_fetched_catalog(&empty).unwrap_err(),
        "models.dev catalog is empty"
    );

    let too_few_providers = BTreeMap::from([make_provider(
        "anthropic",
        &[
            ("m1", 200_000, 16_000),
            ("m2", 200_000, 16_000),
            ("m3", 200_000, 16_000),
        ],
    )]);
    let err = validate_fetched_catalog(&too_few_providers).unwrap_err();
    assert!(err.contains("too small"), "err={err}");

    let mut too_few_models = BTreeMap::new();
    for i in 0..MIN_FETCHED_PROVIDERS {
        let pid = format!("p{i}");
        let (k, v) = make_provider(&pid, &[("m1", 200_000, 16_000)]);
        too_few_models.insert(k, v);
    }
    let err = validate_fetched_catalog(&too_few_models).unwrap_err();
    assert!(err.contains("too small"), "err={err}");

    let mut valid = BTreeMap::new();
    let per_provider = MIN_FETCHED_MODELS.div_ceil(MIN_FETCHED_PROVIDERS);
    for i in 0..MIN_FETCHED_PROVIDERS {
        let pid = format!("p{i}");
        let mut p = make_provider(&pid, &[]).1;
        for j in 0..per_provider {
            let mid = format!("m{j}");
            p.models
                .insert(mid.clone(), make_model(&mid, 200_000, 16_000));
        }
        valid.insert(pid, p);
    }
    assert!(validate_fetched_catalog(&valid).is_ok());
}
