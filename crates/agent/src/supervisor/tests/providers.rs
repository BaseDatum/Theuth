use super::*;


    /// The picker lists Gemini once: a gateway on Google's Gemini API host
    /// hides the built-in `google` block, unless the gateway is `google` itself.
    #[test]
    fn google_gateway_hides_builtin_google_once() {
        let gw = |url: &str| crate::providers::Gateway {
            base_url: url.into(),
            ..Default::default()
        };
        let google = "https://generativelanguage.googleapis.com/v1beta/openai/";
        let set = |rows: &[(&str, &str)]| -> HashMap<_, _> {
            rows.iter().map(|(n, u)| (n.to_string(), gw(u))).collect()
        };
        assert!(google_shadowed(&set(&[
            ("gemini", google),
            ("rwx", "https://api.ai.rwx.dev/v1/")
        ])));
        assert!(!google_shadowed(&set(&[(
            "rwx",
            "https://api.ai.rwx.dev/v1/"
        )])));
        assert!(!google_shadowed(&set(&[("google", google)])));
        // Vertex is not the Gemini API's `google/*` catalog.
        assert!(!google_shadowed(&set(&[(
            "vx",
            "https://us-central1-aiplatform.googleapis.com/v1/"
        )])));
    }


    #[tokio::test]
    async fn bedrock_profile_changes_reach_existing_clients_without_vault_keys() {
        let auth = Auth {
            vault: Arc::new(RwLock::new(None)),
            oauth: oauth::Store::new(Path::new("/unused")),
            gateways: Arc::new(RwLock::new(HashMap::new())),
            instances: Arc::default(),
            aws_profile: Arc::new(parking_lot::RwLock::new(Some("work".into()))),
            openrouter: Arc::default(),
            pause_all: None,
        };
        let client = client(auth.clone()).unwrap();
        let catalog = Catalog::load(Path::new("/unused"));
        let model = catalog
            .resolve("amazon-bedrock/amazon.nova-pro-v1:0", &|_| true)
            .unwrap();
        let target = client
            .resolve_service_target(model.genai.as_str())
            .await
            .unwrap();
        assert_eq!(target.model.adapter_kind, AdapterKind::BedrockSigv4);
        assert_eq!(target.auth.single_key_value().unwrap(), "work");

        *auth.aws_profile.write() = Some("personal".into());
        let target = client
            .resolve_service_target(model.genai.as_str())
            .await
            .unwrap();
        assert_eq!(target.auth.single_key_value().unwrap(), "personal");
    }


    /// 85 §2: `opencode` is configured by its vault key; OpenRouter by either
    /// vault name, and the genai resolver hands the `openrouter` key to the
    /// `open_router` adapter. Env fallbacks are not exercised (process-global).
    #[tokio::test]
    async fn builtin_keys_configure_opencode_and_openrouter_by_either_name() {
        let scratch = crate::test_dir("builtin");
        let dir = scratch.path().to_path_buf();
        let vault = Arc::new(
            secrets::Vault::open(&dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let auth = Auth::stub(&dir);
        auth.set_vault(Some(vault.clone()));
        let is = configured(auth.clone());
        let env_zen = std::env::var_os("OPENCODE_API_KEY").is_some();
        let env_or = ["OPENROUTER_API_KEY", "OPEN_ROUTER_API_KEY"]
            .iter()
            .any(|k| std::env::var_os(k).is_some());
        assert_eq!(is("opencode"), env_zen);
        assert_eq!(is("open_router"), env_or);

        vault.set("opencode", "zk", None, "test").await.unwrap();
        assert!(is("opencode") && auth.opencode_key().as_deref() == Some("zk"));

        vault
            .set("open_router", "legacy", None, "test")
            .await
            .unwrap();
        assert!(is("open_router") && auth.openrouter_key().as_deref() == Some("legacy"));
        vault.set("openrouter", "ork", None, "test").await.unwrap();
        assert_eq!(auth.openrouter_key().as_deref(), Some("ork"));

        // OpenCode Go: its Settings name first, the genai-namespace name still read.
        let env_go = std::env::var_os("OPENCODE_GO_API_KEY").is_some();
        assert_eq!(is("opencode_go"), env_go);
        vault.set("opencode_go", "old", None, "test").await.unwrap();
        assert!(is("opencode_go") && auth.opencode_go_key().as_deref() == Some("old"));
        vault.set("opencode-go", "gk", None, "test").await.unwrap();
        assert_eq!(auth.opencode_go_key().as_deref(), Some("gk"));

        let client = client(auth).unwrap();
        let target = client
            .resolve_service_target("open_router::anthropic/claude-opus-5.5")
            .await
            .unwrap();
        assert_eq!(target.model.adapter_kind, AdapterKind::OpenRouter);
        assert_eq!(target.auth.single_key_value().unwrap(), "ork");
    }


    /// The built-in `google` row stores its key under `google`; the older
    /// `gemini` secret still counts. `configured("gemini")` (the bundled
    /// `google` block's namespace) and genai's Gemini resolver read both.
    #[tokio::test]
    async fn google_key_reads_the_google_secret_then_the_legacy_gemini_one() {
        let scratch = crate::test_dir("google-key");
        let dir = scratch.path().to_path_buf();
        let vault = Arc::new(
            secrets::Vault::open(&dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let auth = Auth::stub(&dir);
        auth.set_vault(Some(vault.clone()));
        let is = configured(auth.clone());
        assert_eq!(is("gemini"), google_env());

        vault.set("gemini", "legacy", None, "test").await.unwrap();
        assert!(is("gemini") && auth.google_key().as_deref() == Some("legacy"));
        vault.set("google", "gk", None, "test").await.unwrap();
        assert_eq!(auth.google_key().as_deref(), Some("gk"));

        let catalog = Catalog::load(&dir);
        let model = catalog
            .resolve("google/gemini-2.5-flash", &|_| true)
            .unwrap();
        let target = client(auth)
            .unwrap()
            .resolve_service_target(model.genai.as_str())
            .await
            .unwrap();
        assert_eq!(target.model.adapter_kind, AdapterKind::Gemini);
        assert_eq!(target.auth.single_key_value().unwrap(), "gk");
    }


    /// Settings › Models › Providers lists `google` as a built-in key provider
    /// on genai's Gemini base URL, configured by its secret; a hand-written
    /// providers.yaml `google` row takes its place once, as a custom row.
    #[tokio::test]
    async fn list_providers_has_a_builtin_google_row() {
        let (_scratch, mut a) = agents().await;
        let vault = Arc::new(
            secrets::Vault::open(&a.rt.data_dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        a.auth.set_vault(Some(vault.clone()));
        let names = |a: &Agents| {
            a.list_providers()
                .into_iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
        };
        let all = [
            "google",
            "opencode",
            "opencode-go",
            "openrouter",
            "openai",
            "anthropic",
            "cursor",
            "xai",
        ];
        assert_eq!(names(&a), all);
        let row = a.provider_info("google").unwrap();
        assert_eq!(row.base_url, GOOGLE_ENDPOINT);
        assert!(row.builtin && row.models > 0);
        assert_eq!((row.configured, row.has_key), (google_env(), google_env()));
        if !google_env() {
            assert_eq!(
                a.refresh_provider_models("google").await.unwrap_err(),
                "google has no key; set it first"
            );
        }

        vault.set("google", "gk", None, "test").await.unwrap();
        let row = a.provider_info("google").unwrap();
        assert!(row.configured && row.has_key && row.refreshable);

        a.auth.gateways.write().unwrap().insert(
            "google".into(),
            crate::providers::Gateway {
                base_url: "https://gw.example/v1/".into(),
                key: "k".into(),
                runtime: None,
                protocol: None,
            },
        );
        assert_eq!(names(&a), all);
        let row = a.provider_info("google").unwrap();
        assert!(!row.builtin && row.base_url == "https://gw.example/v1/");
    }


    /// Refresh on `google` keeps the bundled ids: genai's Gemini listing
    /// drops the API's `models/` prefix, so the merged block holds
    /// `google/gemini-2.5-flash`, never `google/models/gemini-2.5-flash`.
    #[tokio::test]
    async fn google_listing_ids_merge_as_bundled_ids() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let (_scratch, mut a) = agents().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1beta/models"))
            .and(header("x-goog-api-key", "gk"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    { "name": "models/gemini-2.5-flash" },
                    { "name": "models/gemini-9-test" }
                ]
            })))
            .mount(&server)
            .await;
        let ids = a
            .client
            .all_model_names(
                AdapterKind::Gemini,
                (
                    Endpoint::from_owned(format!("{}/v1beta/", server.uri())),
                    AuthData::Key("gk".into()),
                ),
            )
            .await
            .unwrap();
        assert_eq!(ids, ["gemini-2.5-flash", "gemini-9-test"]);
        let catalog = a.catalog.clone();
        let (added, removed) = crate::providers::write_models(
            &a.rt.data_dir,
            "google",
            &ids,
            crate::providers::Listing::Builtin(&catalog),
        )
        .unwrap();
        assert_eq!((added, removed), (vec!["gemini-9-test".to_owned()], vec![]));
        a.reload_catalog().await;
        assert!(a.catalog.get("google/gemini-2.5-flash").is_some());
        assert!(a.catalog.get("google/gemini-9-test").is_some());
        assert!(
            !a.catalog
                .providers()
                .flat_map(|p| p.models.keys())
                .any(|id| id.starts_with("models/"))
        );
    }


    /// A `models.json` block left by a removed custom provider (an old
    /// `gemini` gateway whose secret is still in the vault) is not listed;
    /// the same block with a live providers.yaml row is.
    #[tokio::test]
    async fn list_models_skips_an_orphaned_models_json_block() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let vault = Arc::new(
            secrets::Vault::open(&dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        vault.set("gemini", "legacy", None, "test").await.unwrap();
        a.auth.set_vault(Some(vault));
        a.configured = configured(a.auth.clone());
        let user = serde_json::json!({
            "gemini": {
                "id": "gemini", "name": "gemini",
                "models": { "gemini-2.5-flash": {
                    "id": "gemini-2.5-flash", "name": "gemini-2.5-flash",
                    "limit": { "context": 100_000, "output": 4_096 }
                } }
            }
        });
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        a.reload_catalog().await;
        assert!(!Catalog::is_bundled("gemini") && Catalog::is_bundled("google"));
        assert!(a.catalog.providers().any(|p| p.id == "gemini"));
        let ids = |a: &Agents| {
            a.listed_providers()
                .iter()
                .map(|p| p.id.clone())
                .collect::<Vec<_>>()
        };
        let listed = ids(&a);
        assert!(listed.contains(&"google".to_owned()), "{listed:?}");
        assert!(!listed.contains(&"gemini".to_owned()), "{listed:?}");

        a.auth.gateways.write().unwrap().insert(
            "gemini".into(),
            crate::providers::Gateway {
                base_url: "https://gw.example/v1/".into(),
                key: "legacy".into(),
                runtime: None,
                protocol: None,
            },
        );
        assert!(ids(&a).contains(&"gemini".to_owned()));
    }


    /// A keyless local provider (`omlx/...`) with no vault key and no env var
    /// is anonymous, as genai's adapter defines it — not a `FromEnv` that fails
    /// before any request leaves (the smoke's 42 s "stall" with zero hits).
    #[tokio::test]
    async fn keyless_local_adapter_falls_back_to_its_own_default_auth() {
        let client = client(Auth::stub(Path::new("/unused"))).unwrap();
        let target = client.resolve_service_target("omlx::inert").await.unwrap();
        assert_eq!(target.model.adapter_kind, AdapterKind::Omlx);
        // With OMLX_API_KEY set in the environment the adapter itself picks
        // it; the resolver must never invent that requirement.
        if std::env::var_os("OMLX_API_KEY").is_none() {
            assert!(
                matches!(target.auth, AuthData::None),
                "resolver forced a key"
            );
        }
    }


    /// 148 R4: `ResolveModel` refuses a provider without credentials with
    /// `SetSubagentModel`'s words, accepts a keyed one (canonical id), lets an
    /// unknown id under a keyed provider pass through, and moves nothing.
    #[tokio::test]
    async fn resolve_model_checks_credentials_without_side_effects() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        let default = a.default_model.clone();
        assert_eq!(
            a.resolve_keyed("nope/none").unwrap_err(),
            "provider `nope` has no credentials"
        );
        assert_eq!(
            a.resolve_keyed("othervis/eyes").unwrap_err(),
            "provider `othervis` has no credentials"
        );
        assert_eq!(a.resolve_keyed("testvis/eyes").unwrap().id, "testvis/eyes");
        assert_eq!(
            a.resolve_keyed("testvis/unlisted").unwrap().id,
            "testvis/unlisted"
        );
        assert_eq!(a.default_model, default);
        assert!(!dir.join("config.yaml").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }


    /// 127 §1: starring resolves through the catalog, keeps starring order,
    /// never duplicates, is a no-op in the requested state, persists one
    /// flow-sequence line that `AgentConfig` reads back, and announces the
    /// new list; an id the resolver rejects (like `set_model`: an ambiguous
    /// bare id — `provider/model` passes through) leaves the file alone.
    #[tokio::test]
    async fn favorites_persist_as_one_flow_sequence_line() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        let yaml = dir.join("config.yaml");
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        let star = |model: &str, favorite| SetModelFavorite {
            model: model.into(),
            favorite,
        };

        // A bare id canonicalises; order is starring order; twice is once.
        assert_eq!(
            a.set_model_favorite(star("eyes", true)).await.unwrap(),
            ["testvis/eyes"]
        );
        assert_eq!(
            a.set_model_favorite(star("testvis/blind", true))
                .await
                .unwrap(),
            ["testvis/eyes", "testvis/blind"]
        );
        assert_eq!(
            a.set_model_favorite(star("testvis/eyes", true))
                .await
                .unwrap(),
            ["testvis/eyes", "testvis/blind"]
        );
        let written = std::fs::read_to_string(&yaml).unwrap();
        assert!(
            written.contains("  favorite_models: [\"testvis/eyes\", \"testvis/blind\"]\n"),
            "{written}"
        );
        let cfg = agent_section(&written);
        assert_eq!(cfg.favorite_models, ["testvis/eyes", "testvis/blind"]);

        // Rejected like `set_model` (the resolver's only error: a bare id in
        // two configured providers); nothing written or announced.
        a.configured = Arc::new(|_: &str| true);
        let err = a.set_model_favorite(star("eyes", true)).await.unwrap_err();
        assert!(err.starts_with("ambiguous model `eyes`"), "{err}");
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        assert_eq!(std::fs::read_to_string(&yaml).unwrap(), written);

        // Unstar to empty: `[]`, and the config still reads back.
        assert_eq!(
            a.set_model_favorite(star("eyes", false)).await.unwrap(),
            ["testvis/blind"]
        );
        assert_eq!(
            a.set_model_favorite(star("blind", false)).await.unwrap(),
            Vec::<String>::new()
        );
        // Already unstarred: a no-op reply, no third write.
        assert_eq!(
            a.set_model_favorite(star("blind", false)).await.unwrap(),
            Vec::<String>::new()
        );
        let written = std::fs::read_to_string(&yaml).unwrap();
        assert!(written.contains("  favorite_models: []\n"), "{written}");
        assert!(agent_section(&written).favorite_models.is_empty());
        assert!(a.favorite_models.is_empty());

        // Every change was announced with the whole list; no-ops were not.
        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: SessionId::new(),
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        let lists: Vec<Vec<String>> = seen
            .lock()
            .iter()
            .filter_map(|e| match e {
                AgentEvent::FavoriteModelsChanged { models } => Some(models.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            lists,
            [
                vec!["testvis/eyes".to_owned()],
                vec!["testvis/eyes".to_owned(), "testvis/blind".to_owned()],
                vec!["testvis/blind".to_owned()],
                vec![],
            ]
        );
    }


    /// `ModelInfo.image` is effective input support (52 §3.2): a Cursor id
    /// with an image-capable catalog sibling reports `false`.
    #[test]
    fn model_info_image_is_effective_support() {
        let scratch = crate::test_dir("vision");
        let dir = scratch.path().to_path_buf();
        let catalog = vision_catalog(&dir);
        let (p, m) = catalog.get("testvis/eyes").unwrap();
        assert!(ModelInfo::new(&p.id, m).image);
        assert!(!ModelInfo::new("cursor", m).image);
        let mut r = catalog.resolve("testvis/eyes", &|_| true).unwrap();
        assert!(ModelInfo::from(&r).image);
        r.genai = "cursor::eyes".into();
        assert!(!ModelInfo::from(&r).image);
    }


    /// 162 D3/D5/D6: Refresh lists a custom provider with the key now in the
    /// vault (rotated after start, so not the cached copy), merges the ids, and
    /// reloads the catalog; a failed listing and the name errors change nothing.
    #[tokio::test]
    async fn refresh_provider_models_lists_with_the_live_key() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let vault = Arc::new(
            secrets::Vault::open(&dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        vault.set("rwx", "sk-new", None, "test").await.unwrap();
        a.auth.set_vault(Some(vault.clone()));
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", "Bearer sk-new"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "object": "list",
                "data": [{ "id": "m2", "object": "model" }, { "id": "m1", "object": "model" }]
            })))
            .mount(&server)
            .await;
        let base_url = format!("{}/v1/", server.uri());
        a.auth.gateways.write().unwrap().insert(
            "rwx".into(),
            crate::providers::Gateway {
                base_url: base_url.clone(),
                key: "sk-old".into(),
                runtime: None,
                protocol: None,
            },
        );

        let r = a.refresh_provider_models("rwx").await.unwrap();
        assert_eq!(r.added, ["m1", "m2"]);
        assert!(r.removed.is_empty());
        let p = &r.provider;
        assert_eq!(
            (p.name.as_str(), p.base_url.as_str(), p.models),
            ("rwx", base_url.as_str(), 2)
        );
        assert!(!p.builtin && p.configured && p.refreshable);
        assert!(a.catalog.get("rwx/m1").is_some(), "catalog reloaded");

        let r = a.refresh_provider_models("rwx").await.unwrap();
        assert!(r.added.is_empty() && r.removed.is_empty());
        assert_eq!(r.provider.models, 2);

        // The server refuses this key: an error, and models.json stays as it was.
        vault.set("rwx", "sk-bad", None, "test").await.unwrap();
        let before = std::fs::read(dir.join("models.json")).unwrap();
        let e = a.refresh_provider_models("rwx").await.unwrap_err();
        assert!(e.starts_with("listing rwx's models: "), "{e}");
        assert_eq!(std::fs::read(dir.join("models.json")).unwrap(), before);
        assert_eq!(
            a.catalog.get("rwx/m2").map(|(_, m)| m.id.as_str()),
            Some("m2")
        );

        assert_eq!(
            a.refresh_provider_models("deepseek").await.unwrap_err(),
            "deepseek's models come from the built-in catalog"
        );
        assert_eq!(
            a.refresh_provider_models("nope").await.unwrap_err(),
            "no provider nope"
        );
        // A cloud provider with no key (a local one may be keyless, 177 E4).
        a.auth.gateways.write().unwrap().insert(
            "bare".into(),
            crate::providers::Gateway {
                base_url: "https://bare.example/v1/".into(),
                ..Default::default()
            },
        );
        assert_eq!(
            a.refresh_provider_models("bare").await.unwrap_err(),
            "bare has no key; set it first"
        );
        vault
            .set("openrouter", "sk-or", None, "test")
            .await
            .unwrap();
        let or = a.provider_info("openrouter").unwrap();
        assert!(or.builtin && or.configured && or.refreshable);
    }


    /// Feature A/B & 256 D8: every login kind has a built-in row with login and refresh;
    /// an account instance's row follows its kind and carries its models; explicit reset
    /// drops listed extras back to the base catalog while a no-key refresh pulls from the
    /// live `models.dev` catalog without dropping user `models.json` entries; Cursor only
    /// reloads.
    #[tokio::test]
    async fn login_kinds_and_accounts_refresh_and_reset() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let vault = Arc::new(
            secrets::Vault::open(&dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        a.auth.set_vault(Some(vault.clone()));
        for kind in ["openai", "anthropic", "cursor", "xai"] {
            let row = a.provider_info(kind).unwrap();
            assert!(
                row.builtin && row.supports_login && row.refreshable && row.account_of.is_none(),
                "{kind}"
            );
        }
        a.auth
            .instances
            .write()
            .unwrap()
            .insert("anthropic-work".into(), &oauth::ANTHROPIC);
        a.reload_catalog().await;
        let names: Vec<String> = a.list_providers().into_iter().map(|p| p.name).collect();
        let at = |n: &str| names.iter().position(|x| x == n).unwrap();
        assert_eq!(at("anthropic-work"), at("anthropic") + 1, "{names:?}");
        let row = a.provider_info("anthropic-work").unwrap();
        assert_eq!(row.account_of.as_deref(), Some("anthropic"));
        assert!(!row.builtin && row.supports_login && row.refreshable && !row.configured);
        assert_eq!(row.models, a.provider_info("anthropic").unwrap().models);
        assert!(a.catalog.get("anthropic-work/claude-opus-5-5").is_some());
        vault
            .set("anthropic-work", "k", None, "test")
            .await
            .unwrap();
        assert!(a.provider_info("anthropic-work").unwrap().configured);
        vault.delete("anthropic-work").await.unwrap();

        // A listed extra goes on reset, on the kind and on its account alike.
        let listed = |a: &mut Agents, name: &str| {
            let catalog = a.catalog.clone();
            crate::providers::write_models(
                &dir,
                name,
                &["zz-listed".into()],
                crate::providers::Listing::Builtin(&catalog),
            )
            .unwrap();
        };
        listed(&mut a, "anthropic-work");
        a.reload_catalog().await;
        assert!(a.catalog.get("anthropic-work/zz-listed").is_some());
        let r = a
            .reset_provider_models(Some("anthropic-work"))
            .await
            .unwrap();
        assert_eq!(
            (r.len(), r[0].removed.as_slice()),
            (1, &["zz-listed".to_owned()][..])
        );
        assert!(a.catalog.get("anthropic-work/zz-listed").is_none());
        // No key (T-875 / 256 D8): a refresh pulls from the live `models.dev` catalog
        // without dropping user `models.json` entries.
        {
            use wiremock::matchers::method;
            use wiremock::{Mock, MockServer, ResponseTemplate};
            let server = MockServer::start().await;
            let mut body = serde_json::json!({
                "anthropic": {
                    "id": "anthropic",
                    "name": "Anthropic",
                    "npm": "@ai-sdk/anthropic",
                    "env": ["ANTHROPIC_API_KEY"],
                    "models": {
                        "claude-opus-5-5": {
                            "id": "claude-opus-5-5",
                            "name": "Claude Opus 5.5",
                            "limit": { "context": 1_000_000, "output": 128_000 },
                            "cost": { "input": 5.0, "output": 25.0 },
                            "reasoning": true,
                            "tool_call": true,
                            "modalities": { "input": ["text", "image"] }
                        },
                        "claude-opus-5-6": {
                            "id": "claude-opus-5-6",
                            "name": "Claude Opus 5.6",
                            "limit": { "context": 1_000_000, "output": 128_000 },
                            "cost": { "input": 5.0, "output": 25.0 },
                            "reasoning": true,
                            "tool_call": true,
                            "modalities": { "input": ["text", "image"] }
                        }
                    }
                }
            });
            for (pid, pname, npm, env) in [
                ("openai", "OpenAI", "@ai-sdk/openai", "OPENAI_API_KEY"),
                ("google", "Google", "@ai-sdk/google", "GEMINI_API_KEY"),
                ("xai", "xAI", "@ai-sdk/xai", "XAI_API_KEY"),
                ("deepseek", "DeepSeek", "@ai-sdk/deepseek", "DEEPSEEK_API_KEY"),
            ] {
                let mut filler = serde_json::Map::new();
                for i in 1..=5 {
                    let mid = format!("{pid}-filler-{i}");
                    filler.insert(
                        mid.clone(),
                        serde_json::json!({
                            "id": mid,
                            "name": format!("{pname} Filler {i}"),
                            "limit": { "context": 128_000, "output": 16_000 },
                            "cost": { "input": 1.0, "output": 5.0 },
                            "modalities": { "input": ["text"] }
                        }),
                    );
                }
                body[pid] = serde_json::json!({
                    "id": pid,
                    "name": pname,
                    "npm": npm,
                    "env": [env],
                    "models": filler
                });
            }
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
            a.set_test_catalog_url(Some(server.uri()));
            listed(&mut a, "anthropic-work");
            a.reload_catalog().await;
            let r = a.refresh_provider_models("anthropic-work").await.unwrap();
            assert!(
                a.catalog.get("anthropic-work/zz-listed").is_some(),
                "user models.json entry must not be dropped by subscription refresh"
            );
            assert!(
                a.catalog.get("anthropic-work/claude-opus-5-6").is_some(),
                "newly fetched models.dev model must appear on the account alias"
            );
            assert!(
                r.added.contains(&"claude-opus-5-6".to_owned()),
                "added={:?}",
                r.added
            );
            a.set_test_catalog_url(None);
        }
        // `None` resets every built-in and account row; a custom provider keeps its list.
        listed(&mut a, "anthropic-work");
        a.reload_catalog().await;
        let r = a.reset_provider_models(None).await.unwrap();
        assert!(r.iter().any(|r| r.provider.name == "cursor"));
        assert!(
            r.iter()
                .any(|r| r.provider.name == "anthropic-work" && !r.removed.is_empty())
        );
        assert!(a.reset_provider_models(Some("nope")).await.is_err());
        // Cursor lists live: a refresh only reloads.
        let r = a.refresh_provider_models("cursor").await.unwrap();
        assert!(r.added.is_empty() && r.removed.is_empty());
    }


    /// Cursor is not in models.dev: a signed-in account's Settings row counts and
    /// lists its last live listing, and a relisting reports the new count and what changed.
    #[tokio::test]
    async fn cursor_rows_count_their_last_listing() {
        let (_scratch, mut a) = agents().await;
        let model = |id: &str| cursor::Model {
            id: id.into(),
            name: id.into(),
            max_mode: false,
        };
        assert_eq!(a.provider_info("cursor").unwrap().models, 0);
        let (gpt, claude) = ("gpt-5.4-mini-low", "claude-4.6-sonnet-medium-thinking");
        let (added, removed) = keep_cursor_listing(
            &mut a.cursor_models,
            "cursor",
            vec![model(gpt), model(claude)],
        );
        assert_eq!(
            (added, removed),
            (vec![claude.to_owned(), gpt.to_owned()], vec![])
        );
        let row = a.list_providers().into_iter().find(|p| p.name == "cursor");
        assert_eq!(row.map(|r| r.models), Some(2));
        let rows = a.provider_models("cursor").unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [gpt, claude]
        );
        assert!(rows.iter().all(|r| r.context > 0), "{rows:?}");

        let (added, removed) = keep_cursor_listing(
            &mut a.cursor_models,
            "cursor",
            vec![model(gpt), model("composer-2"), model("auto")],
        );
        let r = a.refreshed("cursor", added, removed).unwrap();
        assert_eq!(r.provider.models, 3);
        assert_eq!(r.added, ["auto", "composer-2"]);
        assert_eq!(r.removed, [claude]);
    }


    /// OpenCode Go is a built-in Providers row: Go's base, the bundled models,
    /// configured by the `opencode-go` secret, refreshable without one (its
    /// listing is public), not removable, and not a name a gateway may take.
    #[tokio::test]
    async fn opencode_go_is_a_builtin_row_keyed_by_its_secret() {
        let (_scratch, a) = agents().await;
        let vault = Arc::new(
            secrets::Vault::open(&a.rt.data_dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        a.auth.set_vault(Some(vault.clone()));
        let env_go = std::env::var_os("OPENCODE_GO_API_KEY").is_some();
        let p = a.provider_info("opencode-go").unwrap();
        assert_eq!(
            (p.base_url.as_str(), p.builtin, p.configured, p.has_key),
            (crate::backend::GO_BASE, true, env_go, env_go)
        );
        assert!(p.refreshable && !p.local && p.runtime.is_none());
        // Free-tier `*-free` ids (403 outside OpenCode) are not counted.
        let bundled = a
            .catalog
            .providers()
            .find(|p| p.id == "opencode-go")
            .unwrap();
        let paid = bundled
            .models
            .keys()
            .filter(|id| !id.ends_with("-free"))
            .count();
        assert!(paid > 0 && paid < bundled.models.len());
        assert_eq!(p.models as usize, paid);
        vault.set("opencode-go", "gk", None, "test").await.unwrap();
        let p = a.provider_info("opencode-go").unwrap();
        assert!(p.configured && p.has_key && p.refreshable);
        assert!(crate::providers::validate_name("opencode-go", false).is_err());
    }


    /// 177 R2-7: a listing that never answers (a black-holed LAN host) gives
    /// up after `LISTING_TIMEOUT` instead of holding the Agents mailbox.
    #[tokio::test]
    async fn hanging_listing_times_out() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let (_scratch, a) = agents().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
            .mount(&server)
            .await;
        let g = crate::providers::Gateway {
            base_url: format!("{}/v1/", server.uri()),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let e = a.list_gateway("hang", &g).await.unwrap_err();
        assert!(e.contains("timed out after 10s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(30));
    }


    /// 177 E4–E7: a keyless local provider named after its runtime is listed
    /// with no `Authorization` header (listing) and the window its server reports
    /// (source `server`); an unknown window reads as the assumed 16k; a user
    /// value (`set_model_limits`) reaches the catalog and survives a refresh;
    /// clearing it makes the window unknown again.
    #[tokio::test]
    async fn keyless_local_provider_limits_from_server_then_user() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};
        struct Models(Arc<parking_lot::Mutex<Vec<bool>>>);
        impl Respond for Models {
            fn respond(&self, r: &Request) -> ResponseTemplate {
                self.0.lock().push(r.headers.contains_key("authorization"));
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": [
                    {"id": "big", "max_model_len": 32768}, {"id": "small"}]}))
            }
        }
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let server = MockServer::start().await;
        let auths = Arc::new(parking_lot::Mutex::new(Vec::new()));
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(Models(auths.clone()))
            .mount(&server)
            .await;
        a.auth.gateways.write().unwrap().insert(
            "omlx".into(),
            crate::providers::Gateway {
                base_url: format!("{}/v1/", server.uri()),
                ..Default::default()
            },
        );
        let r = a.refresh_provider_models("omlx").await.unwrap();
        assert_eq!(r.added, ["big", "small"]);
        let p = &r.provider;
        assert!(p.local && !p.has_key && p.configured && p.runtime.is_none());
        assert!(!auths.lock().is_empty() && auths.lock().iter().all(|a| !a));
        let row = |a: &Agents, i: usize| a.provider_models("omlx").unwrap()[i].clone();
        assert_eq!(
            row(&a, 0),
            ProviderModel {
                id: "big".into(),
                name: "big".into(),
                context: 32768,
                output: 0,
                source: models::LimitSource::Server,
                assumed_context: None,
            }
        );
        let small = row(&a, 1);
        assert_eq!(
            (small.context, small.source, small.assumed_context),
            (0, models::LimitSource::Unknown, Some(16_384))
        );
        let resolved = |a: &Agents| a.catalog.resolve("omlx/small", &|_| true).unwrap();
        // R1-1: unknown for turns, assumed for memory budgets only.
        assert_eq!(
            crate::tokens::window(&resolved(&a)),
            crate::tokens::UNKNOWN_WINDOW
        );
        assert_eq!(crate::tokens::memory_window(&resolved(&a)), 16_384);

        crate::providers::set_limits(&dir, &a.catalog, "omlx", "small", Some(8192), Some(1024))
            .unwrap();
        a.reload_catalog().await;
        assert_eq!(crate::tokens::window(&resolved(&a)), 8192);
        a.refresh_provider_models("omlx").await.unwrap();
        let small = row(&a, 1);
        assert_eq!(
            (small.context, small.output, small.source),
            (8192, 1024, models::LimitSource::User)
        );
        assert_eq!(row(&a, 0).source, models::LimitSource::Server);

        crate::providers::set_limits(&dir, &a.catalog, "omlx", "small", None, None).unwrap();
        a.reload_catalog().await;
        let small = row(&a, 1);
        assert_eq!(
            (small.context, small.source, small.assumed_context),
            (0, models::LimitSource::Unknown, Some(16_384))
        );
        assert!(
            crate::providers::set_limits(&dir, &a.catalog, "omlx", "nope", Some(1), None)
                .unwrap_err()
                .contains("no model omlx/nope")
        );
    }


    /// 162 D7: the one line every frontend prints after a refresh.
    #[test]
    fn refreshed_models_line() {
        let mut r = RefreshedModels {
            provider: ProviderInfo {
                name: "rwx".into(),
                base_url: "https://x/v1/".into(),
                models: 14,
                builtin: false,
                configured: true,
                refreshable: true,
                local: false,
                runtime: None,
                has_key: true,
                account_of: None,
                supports_login: false,
            },
            added: vec!["a".into(), "b".into()],
            removed: vec!["c".into()],
        };
        assert_eq!(r.line(), "rwx: 14 models (+2, -1)");
        r.added.clear();
        r.removed.clear();
        assert_eq!(r.line(), "rwx: 14 models, no change");
    }

    async fn save_chatgpt_grant(a: &Agents, provider: &str, plan: Option<&str>) {
        a.auth
            .oauth
            .save(
                provider,
                &oauth::Tokens {
                    access_token: format!("{provider}-tok"),
                    refresh_token: Some("refresh".into()),
                    expires_at: 4_102_444_800,
                    account_id: Some("acct-test".into()),
                    plan_type: plan.map(str::to_owned),
                },
            )
            .await
            .unwrap();
    }

    /// First provider = ChatGPT on a Plus plan: sets the session default to the
    /// Plus-usable model (both with a live `/codex/models` response and via offline
    /// plan-claim fallback), persists `agent.model` in `config.yaml`, publishes
    /// `DefaultModelChanged`, and never lands on `openai/gpt-5.4`.
    #[tokio::test]
    async fn first_provider_chatgpt_plus_picks_plan_safe_model() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    { "slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list", "priority": 2, "context_window": 500000 },
                    { "slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "visibility": "list", "priority": 8, "context_window": 272000 }
                ]
            })))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        std::fs::write(
            dir.join("config.yaml"),
            "agent:\n  model: anthropic/claude-sonnet-4-5\n",
        )
        .unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;

        // Only `openai` is configured (no anthropic / google / etc.).
        a.configured = Arc::new(|ns: &str| ns == "openai");
        a.codex_models_url = Some(server.uri());
        save_chatgpt_grant(&a, "openai", Some("plus")).await;

        a.list_codex("openai").await.unwrap();
        let picked = a.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-6.2-sol"));
        assert_eq!(a.default_model, "openai/gpt-6.2-sol");
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("model: openai/gpt-6.2-sol"), "{yaml}");
        tokio::task::yield_now().await;
        assert!(
            seen.lock()
                .iter()
                .any(|e| matches!(e, AgentEvent::DefaultModelChanged { model } if model == "openai/gpt-6.2-sol")),
            "DefaultModelChanged published"
        );

        // Offline fallback (no live `/codex/models`): Plus still picks a plan-safe model, never 5.4.
        let (_scratch2, mut offline) = agents().await;
        offline.configured = Arc::new(|ns: &str| ns == "openai");
        save_chatgpt_grant(&offline, "openai", Some("plus")).await;
        let picked = offline.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-6.2-sol"));
        assert_ne!(offline.default_model, "openai/gpt-5.4");
    }

    /// First provider = ChatGPT on a Free plan: picks a free-usable model (`gpt-6-luna`),
    /// both from the live list and via offline plan-claim fallback, and never picks `gpt-5.4`
    /// or Pro-only Astra models.
    #[tokio::test]
    async fn first_provider_chatgpt_free_picks_free_usable_model() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    { "slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "visibility": "list", "priority": 8, "context_window": 272000 }
                ]
            })))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents().await;
        a.configured = Arc::new(|ns: &str| ns == "openai");
        a.codex_models_url = Some(server.uri());
        save_chatgpt_grant(&a, "openai", Some("free")).await;
        a.list_codex("openai").await.unwrap();
        let picked = a.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-6-luna"));
        assert_eq!(a.default_model, "openai/gpt-6-luna");

        // Offline fallback for Free plan also picks the free-usable model.
        let (_scratch2, mut offline) = agents().await;
        offline.configured = Arc::new(|ns: &str| ns == "openai");
        save_chatgpt_grant(&offline, "openai", Some("free")).await;
        let picked = offline.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-6-luna"));
        assert_ne!(offline.default_model, "openai/gpt-5.4");
    }

    /// First provider = ChatGPT on a Pro plan: picks the best available frontier model
    /// (`gpt-6.3-astra` both from live `/codex/models` and offline from the bundled catalog).
    #[tokio::test]
    async fn first_provider_chatgpt_pro_picks_best_available_model() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    { "slug": "gpt-6.3-astra", "display_name": "GPT-6.3 Astra", "visibility": "list", "priority": 1, "context_window": 272000 },
                    { "slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list", "priority": 2, "context_window": 500000 },
                    { "slug": "gpt-6-luna", "display_name": "GPT-6 Luna", "visibility": "list", "priority": 8, "context_window": 272000 }
                ]
            })))
            .mount(&server)
            .await;

        let (_scratch, mut a) = agents().await;
        a.configured = Arc::new(|ns: &str| ns == "openai");
        a.codex_models_url = Some(server.uri());
        save_chatgpt_grant(&a, "openai", Some("pro")).await;
        a.list_codex("openai").await.unwrap();
        let picked = a.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-6.3-astra"));
        assert_eq!(a.default_model, "openai/gpt-6.3-astra");

        // Offline fallback for Pro picks the best available in the bundled catalog.
        let (_scratch2, mut offline) = agents().await;
        offline.configured = Arc::new(|ns: &str| ns == "openai");
        save_chatgpt_grant(&offline, "openai", Some("pro")).await;
        let picked = offline.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-6.3-astra"));
    }

    /// No `gpt-5.4` default unless the plan allows it: Plus and Free reject `gpt-5.4`
    /// even if present in a backend payload or already stuck in `config.yaml`, whereas
    /// another configured first provider (e.g. Anthropic) is never overwritten, and an
    /// OpenAI API-key default is left untouched.
    #[tokio::test]
    async fn chatgpt_never_defaults_to_5_4_unless_plan_allows_and_preserves_other_first_providers() {
        // 1. Existing stale `openai/gpt-5.4` default on Plus is repaired.
        let (_s1, mut plus) = agents().await;
        plus.configured = Arc::new(|ns: &str| ns == "openai");
        plus.default_model = "openai/gpt-5.4".into();
        save_chatgpt_grant(&plus, "openai", Some("plus")).await;
        let repaired = plus.reconcile_codex_default("openai").await;
        assert_eq!(repaired.as_deref(), Some("openai/gpt-6.2-sol"));
        assert_eq!(plus.default_model, "openai/gpt-6.2-sol");

        // 2. Existing stale `openai/gpt-5.4` default on Free is repaired to free-usable.
        let (_s2, mut free) = agents().await;
        free.configured = Arc::new(|ns: &str| ns == "openai");
        free.default_model = "openai/gpt-5.4".into();
        save_chatgpt_grant(&free, "openai", Some("free")).await;
        let repaired = free.reconcile_codex_default("openai").await;
        assert_eq!(repaired.as_deref(), Some("openai/gpt-6-luna"));
        assert_eq!(free.default_model, "openai/gpt-6-luna");

        // 3. Pro plan with live list explicitly allowing `gpt-5.4` keeps/picks it.
        let (_s3, mut pro) = agents().await;
        pro.configured = Arc::new(|ns: &str| ns == "openai");
        save_chatgpt_grant(&pro, "openai", Some("pro")).await;
        pro.codex_models.insert(
            "openai".into(),
            vec![crate::codex_models::CodexModel {
                slug: "gpt-5.4".into(),
                display_name: "GPT-5.4".into(),
                visibility: "list".into(),
                priority: 1,
                context_window: Some(1_050_000),
                supported_reasoning_levels: vec![],
                input_modalities: vec![],
            }],
        );
        let picked = pro.reconcile_codex_default("openai").await;
        assert_eq!(picked.as_deref(), Some("openai/gpt-5.4"));

        // 4. First provider is Anthropic (configured): adding ChatGPT does NOT change default.
        let (_s4, mut ant) = agents().await;
        ant.configured = Arc::new(|ns: &str| ns == "anthropic" || ns == "openai");
        ant.default_model = "anthropic/claude-sonnet-4-5".into();
        save_chatgpt_grant(&ant, "openai", Some("plus")).await;
        assert_eq!(ant.reconcile_codex_default("openai").await, None);
        assert_eq!(ant.default_model, "anthropic/claude-sonnet-4-5");

        // 5. OpenAI API key (no ChatGPT OAuth login): `openai/gpt-5.4` is untouched.
        let (_s5, mut api_key) = agents().await;
        api_key.configured = Arc::new(|ns: &str| ns == "openai");
        api_key.default_model = "openai/gpt-5.4".into();
        assert_eq!(api_key.reconcile_codex_default("openai").await, None);
        assert_eq!(api_key.default_model, "openai/gpt-5.4");
    }

    /// `ListModels` for a ChatGPT subscription filters out retired/unusable `gpt-5.4`
    /// and serves the live Codex models (or plan-filtered fallback) without affecting
    /// API-key OpenAI users.
    #[tokio::test]
    async fn list_models_filters_chatgpt_subscription_by_plan_and_live_catalog() {
        let (_scratch, mut a) = agents().await;
        a.configured = Arc::new(|ns: &str| ns == "openai");
        save_chatgpt_grant(&a, "openai", Some("free")).await;
        let actor = Agents::spawn(a);
        let models = actor.ask(ListModels).await.unwrap();
        assert!(
            models.iter().any(|m| m.id == "openai/gpt-6-luna"),
            "free plan lists gpt-6-luna: {models:?}"
        );
        assert!(
            !models.iter().any(|m| m.id == "openai/gpt-5.4"),
            "free plan must not list gpt-5.4"
        );
        assert!(
            !models.iter().any(|m| m.id == "openai/gpt-6.2-astra"),
            "free plan must not list Pro-only astra"
        );
        actor.kill();
    }
