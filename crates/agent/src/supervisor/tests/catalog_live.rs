//! Supervisor tests for live `models.dev` catalog refresh, live reload, and subscription logins.

use super::*;

fn anthropic_models_dev_payload(models: serde_json::Value) -> serde_json::Value {
    let mut root = serde_json::Map::new();
    root.insert(
        "anthropic".to_owned(),
        serde_json::json!({
            "id": "anthropic",
            "name": "Anthropic",
            "npm": "@ai-sdk/anthropic",
            "env": ["ANTHROPIC_API_KEY"],
            "models": models
        }),
    );
    for (pid, name, npm, env) in [
        ("openai", "OpenAI", "@ai-sdk/openai", "OPENAI_API_KEY"),
        ("google", "Google", "@ai-sdk/google", "GEMINI_API_KEY"),
        ("xai", "xAI", "@ai-sdk/xai", "XAI_API_KEY"),
        (
            "deepseek",
            "DeepSeek",
            "@ai-sdk/deepseek",
            "DEEPSEEK_API_KEY",
        ),
    ] {
        let mut filler = serde_json::Map::new();
        for i in 1..=5 {
            let mid = format!("{pid}-filler-{i}");
            filler.insert(
                mid.clone(),
                mock_model(
                    &mid,
                    &format!("{name} Filler {i}"),
                    128_000,
                    16_000,
                    1.0,
                    5.0,
                ),
            );
        }
        root.insert(
            pid.to_owned(),
            serde_json::json!({
                "id": pid,
                "name": name,
                "npm": npm,
                "env": [env],
                "models": filler
            }),
        );
    }
    serde_json::Value::Object(root)
}

fn mock_model(
    id: &str,
    name: &str,
    context: u32,
    output: u32,
    input_cost: f64,
    output_cost: f64,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "limit": { "context": context, "output": output },
        "cost": { "input": input_cost, "output": output_cost },
        "reasoning": true,
        "tool_call": true,
        "modalities": { "input": ["text", "image"] }
    })
}

#[tokio::test]
async fn live_catalog_refresh_reloads_catalog_costs_and_broadcasts_event() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("ETag", "\"rev1\"")
                .set_body_json(anthropic_models_dev_payload(serde_json::json!({
                    "claude-opus-5-6": mock_model("claude-opus-5-6", "Claude Opus 5.6", 1_000_000, 128_000, 5.0, 25.0)
                }))),
        )
        .mount(&server)
        .await;

    let (_scratch, mut a) = agents().await;
    let mut rx = tap(&a.rt).await;
    a.set_test_catalog_url(Some(server.uri()));

    let before = a.catalog.clone();
    let url = a.effective_catalog_url();
    let outcome = a.catalog_refresh.fetch_and_persist(&url).await.unwrap();
    let res = a.finish_live_catalog_refresh(before, outcome).await;

    assert_eq!(
        res.outcome,
        models::catalog_live::CatalogRefreshOutcome::Updated
    );
    let ant = res
        .diff
        .iter()
        .find(|d| d.provider == "anthropic")
        .expect("anthropic provider diff present");
    assert!(
        ant.added.contains(&"claude-opus-5-6".to_owned()),
        "diff={:?}",
        res.diff
    );

    let (_, model) = a
        .catalog
        .get("anthropic/claude-opus-5-6")
        .expect("new model loaded into live catalog");
    assert_eq!(model.limit.context, 1_000_000);
    let cost = model.cost.expect("model cost populated");
    assert!((cost.input - 5.0).abs() < f64::EPSILON);
    assert!((cost.output - 25.0).abs() < f64::EPSILON);

    assert_eq!(
        res.status.source,
        models::catalog_live::CatalogSource::Fetched
    );
    assert_eq!(res.status.etag.as_deref(), Some("\"rev1\""));
    assert!(res.status.fetched_at_ms.is_some());

    let ev = next_event(&mut rx, |e| {
        matches!(e, AgentEvent::ModelCatalogChanged { .. })
    })
    .await;
    match ev {
        AgentEvent::ModelCatalogChanged {
            generation,
            source,
            fetched_at_ms,
        } => {
            assert_eq!(generation, 1);
            assert_eq!(source, models::catalog_live::CatalogSource::Fetched);
            assert!(fetched_at_ms.is_some());
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn subscription_login_refresh_preserves_user_models_json_and_picks_up_new_models() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_scratch, mut a) = agents().await;
    let dir = a.rt.data_dir.clone();
    let user = serde_json::json!({
        "anthropic": {
            "models": {
                "hand-added": {
                    "id": "hand-added",
                    "name": "Hand Added",
                    "limit": { "context": 200_000, "output": 16_384 }
                }
            }
        }
    });
    std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
    a.reload_catalog().await;
    assert!(a.catalog.get("anthropic/hand-added").is_some());

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(anthropic_models_dev_payload(
                serde_json::json!({
                    "claude-opus-5-6": mock_model("claude-opus-5-6", "Claude Opus 5.6", 1_000_000, 128_000, 5.0, 25.0),
                    "claude-sonnet-5-6": mock_model("claude-sonnet-5-6", "Claude Sonnet 5.6", 1_000_000, 64_000, 3.0, 15.0)
                }),
            )),
        )
        .mount(&server)
        .await;
    a.set_test_catalog_url(Some(server.uri()));

    let r = if a.login_kind_key("anthropic").is_none() {
        a.refresh_provider_models("anthropic").await.unwrap()
    } else {
        a.refresh_login_provider_from_catalog("anthropic")
            .await
            .unwrap()
    };

    assert!(
        a.catalog.get("anthropic/hand-added").is_some(),
        "user models.json entry must survive subscription refresh"
    );
    assert!(a.catalog.get("anthropic/claude-opus-5-6").is_some());
    assert!(a.catalog.get("anthropic/claude-sonnet-5-6").is_some());
    assert!(
        r.added.contains(&"claude-opus-5-6".to_owned()),
        "added={:?}",
        r.added
    );
    assert!(
        r.added.contains(&"claude-sonnet-5-6".to_owned()),
        "added={:?}",
        r.added
    );
    assert!(
        !r.removed.contains(&"hand-added".to_owned()),
        "removed={:?}",
        r.removed
    );
}

#[tokio::test]
async fn several_login_rows_refresh_from_one_models_dev_fetch() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mut payload = anthropic_models_dev_payload(serde_json::json!({
        "claude-opus-5-6": mock_model("claude-opus-5-6", "Claude Opus 5.6", 1_000_000, 128_000, 5.0, 25.0)
    }));
    payload["xai"]["models"]["grok-9"] =
        mock_model("grok-9", "Grok 9", 2_000_000, 64_000, 2.0, 10.0);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(payload))
        .mount(&server)
        .await;

    let (_scratch, mut a) = agents().await;
    a.set_test_catalog_url(Some(server.uri()));
    let rows = a
        .refresh_login_providers_from_catalog(&["anthropic".to_owned(), "xai".to_owned()])
        .await;

    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "one fetch for both rows"
    );
    assert_eq!(rows.len(), 2);
    let ant = rows[0].as_ref().expect("anthropic refreshed");
    let xai = rows[1].as_ref().expect("xai refreshed");
    assert_eq!(ant.provider.name, "anthropic");
    assert_eq!(xai.provider.name, "xai");
    // Each row's diff is against the pre-fetch catalog, so the second row still sees its additions.
    assert!(
        ant.added.contains(&"claude-opus-5-6".to_owned()),
        "added={:?}",
        ant.added
    );
    assert!(
        xai.added.contains(&"grok-9".to_owned()),
        "added={:?}",
        xai.added
    );
}

#[tokio::test]
async fn external_models_json_edit_reloads_live_without_restart() {
    let (_scratch, mut a) = agents().await;
    let mut rx = tap(&a.rt).await;
    let dir = a.rt.data_dir.clone();
    let gen_before = a.catalog_generation;

    let user = serde_json::json!({
        "anthropic": {
            "models": {
                "live-edited": {
                    "id": "live-edited",
                    "name": "Live Edited",
                    "limit": { "context": 512_000, "output": 32_768 }
                }
            }
        }
    });
    std::fs::write(dir.join("models.json"), user.to_string()).unwrap();

    a.reload_catalog_from_disk().await;

    assert!(a.catalog.get("anthropic/live-edited").is_some());
    assert_eq!(a.catalog_generation, gen_before + 1);

    let ev = next_event(&mut rx, |e| {
        matches!(e, AgentEvent::ModelCatalogChanged { .. })
    })
    .await;
    match ev {
        AgentEvent::ModelCatalogChanged {
            generation,
            source,
            fetched_at_ms,
        } => {
            assert_eq!(generation, gen_before + 1);
            assert_eq!(source, models::catalog_live::CatalogSource::Bundled);
            assert_eq!(fetched_at_ms, None);
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn failed_refresh_keeps_last_good_catalog_and_surfaces_error_in_status() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_scratch, mut a) = agents().await;

    let ok_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(anthropic_models_dev_payload(
                serde_json::json!({
                    "claude-opus-5-6": mock_model("claude-opus-5-6", "Claude Opus 5.6", 1_000_000, 128_000, 5.0, 25.0)
                }),
            )),
        )
        .mount(&ok_server)
        .await;
    a.set_test_catalog_url(Some(ok_server.uri()));

    let first = if a.login_kind_key("anthropic").is_none() {
        a.refresh_provider_models("anthropic").await
    } else {
        a.refresh_login_provider_from_catalog("anthropic").await
    };
    first.unwrap();
    assert!(a.catalog.get("anthropic/claude-opus-5-6").is_some());

    let err_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&err_server)
        .await;
    a.set_test_catalog_url(Some(err_server.uri()));

    let err = if a.login_kind_key("anthropic").is_none() {
        a.refresh_provider_models("anthropic").await.unwrap_err()
    } else {
        a.refresh_login_provider_from_catalog("anthropic")
            .await
            .unwrap_err()
    };
    assert_eq!(err, "HTTP 403 Forbidden");
    assert!(
        a.catalog.get("anthropic/claude-opus-5-6").is_some(),
        "last good catalog must remain active after failed refresh"
    );

    let st = a.model_catalog_status();
    assert_eq!(st.source, models::catalog_live::CatalogSource::Fetched);
    assert_eq!(st.last_error.as_deref(), Some("HTTP 403 Forbidden"));
    assert!(st.last_error_at_ms.is_some());
}

#[tokio::test]
async fn file_watcher_reloads_external_models_dev_replace_right_after_self_write() {
    let (_scratch, mut a) = agents().await;
    a.configured = Arc::new(|ns: &str| ns == "anthropic");
    let dir = a.rt.data_dir.clone();
    let coord = a.catalog_refresh.clone();
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Seed an initial cached catalog without claude-opus-5-6, then spawn watcher.
    let initial = anthropic_models_dev_payload(serde_json::json!({
        "claude-sonnet-4-5": mock_model("claude-sonnet-4-5", "Claude Sonnet 4.5", 200_000, 16_000, 3.0, 15.0)
    }));
    let initial_trimmed = models::catalog_live::trim_models_dev(&initial.to_string()).unwrap();
    models::catalog_live::write_fetched_catalog(&dir, &initial_trimmed).unwrap();
    a.reload_catalog().await;

    let mut rx = tap(&a.rt).await;
    let actor = Agents::spawn(a);
    crate::catalog_refresh::CatalogRefreshCoordinator::spawn_file_watcher(
        actor.clone(),
        coord.clone(),
        dir.clone(),
        shutdown.clone(),
    );

    // Simulate the engine finishing a self-write, then an external replacement right after.
    coord.mark_self_write();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let replaced = anthropic_models_dev_payload(serde_json::json!({
        "claude-sonnet-4-5": mock_model("claude-sonnet-4-5", "Claude Sonnet 4.5", 200_000, 16_000, 3.0, 15.0),
        "claude-opus-5-6": mock_model("claude-opus-5-6", "Claude Opus 5.6", 1_000_000, 128_000, 5.0, 25.0)
    }));
    let replaced_trimmed = models::catalog_live::trim_models_dev(&replaced.to_string()).unwrap();
    models::catalog_live::write_fetched_catalog(&dir, &replaced_trimmed).unwrap();

    // Watcher must detect the external replacement even right after a self-write.
    let ev = tokio::time::timeout(
        Duration::from_secs(5),
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::ModelCatalogChanged { .. })
        }),
    )
    .await
    .expect("watcher must emit ModelCatalogChanged for external models.dev.json replacement");
    assert!(matches!(
        ev,
        AgentEvent::ModelCatalogChanged {
            source: models::catalog_live::CatalogSource::Fetched,
            ..
        }
    ));

    let listed = actor.ask(ListModels).await.unwrap();
    assert!(
        listed.iter().any(|m| m.id == "anthropic/claude-opus-5-6"),
        "list_models must reflect replaced models.dev.json live; got {:?}",
        listed.iter().map(|m| &m.id).collect::<Vec<_>>()
    );

    // Also verify external user models.json edit is picked up live by the watcher.
    let user_edit = serde_json::json!({
        "anthropic": {
            "models": {
                "claude-user-live": {
                    "id": "claude-user-live",
                    "name": "Claude User Live",
                    "limit": { "context": 300_000, "output": 32_000 }
                }
            }
        }
    });
    std::fs::write(dir.join("models.json"), user_edit.to_string()).unwrap();
    let _ev2 = tokio::time::timeout(
        Duration::from_secs(5),
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::ModelCatalogChanged { .. })
        }),
    )
    .await
    .expect("watcher must emit ModelCatalogChanged for external models.json edit");

    let listed2 = actor.ask(ListModels).await.unwrap();
    assert!(
        listed2.iter().any(|m| m.id == "anthropic/claude-user-live"),
        "list_models must reflect edited models.json live"
    );

    shutdown.cancel();
}

#[tokio::test]
async fn live_catalog_reload_updates_costs_price_table_and_list_models() {
    let (_scratch, mut a) = agents().await;
    a.configured = Arc::new(|ns: &str| ns == "anthropic");
    let dir = a.rt.data_dir.clone();

    let first = a.costs.step().await.unwrap();
    assert!(first.is_some(), "initial cost cube build");
    let cube_before = a.costs.cube(None);

    // Replace models.dev.json with a new model and distinct pricing.
    let updated = anthropic_models_dev_payload(serde_json::json!({
        "claude-opus-5-6": mock_model("claude-opus-5-6", "Claude Opus 5.6", 1_000_000, 128_000, 12.5, 62.5)
    }));
    let updated_trimmed = models::catalog_live::trim_models_dev(&updated.to_string()).unwrap();
    models::catalog_live::write_fetched_catalog(&dir, &updated_trimmed).unwrap();
    a.reload_catalog_from_disk().await;

    let rebuilt = a.costs.step().await.unwrap();
    assert!(
        rebuilt.is_some(),
        "reloading catalog with new prices must rebuild CostService cube"
    );
    let cube_after = a.costs.cube(None);
    assert_ne!(
        cube_before.meta.price_table, cube_after.meta.price_table,
        "CostService price_table hash must change when catalog prices update"
    );

    let actor = Agents::spawn(a);
    let listed = actor.ask(ListModels).await.unwrap();
    assert!(
        listed.iter().any(|m| m.id == "anthropic/claude-opus-5-6"),
        "list_models must include newly loaded model"
    );
}
