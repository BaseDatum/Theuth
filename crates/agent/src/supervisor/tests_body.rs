    use super::*;
    use crate::CreateSessionOptions;
    use crate::ObservedState;
    use crate::context::ContextAttachment;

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

    /// Whether a Google key env var is set (process-global, not exercised).
    fn google_env() -> bool {
        [
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_GENERATIVE_AI_API_KEY",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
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

    /// A session loaded mid-round: the call with a response is complete, the
    /// one still running is rendered with `result: None` (not dropped), so the
    /// TUI card survives a switch away and back and `ToolCallFinished` lands on it.
    #[test]
    fn render_keeps_in_flight_tool_calls() {
        use genai::chat::{ToolCall, ToolResponse};
        let call = |id: &str| ToolCall {
            thought_signatures: None,
            call_id: id.into(),
            fn_name: "shell".into(),
            fn_arguments: serde_json::json!({ "cmd": id }),
        };
        let messages = vec![
            (0, ChatMessage::user("go")),
            (1, ChatMessage::from(vec![call("c1"), call("c2")])),
            (2, ChatMessage::from(vec![ToolResponse::new("c1", "ok")])),
        ];
        let got = render(&messages, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(got.len(), 3);
        assert!(matches!(
            &got[1],
            (2, HistoryEntry::Tool { call_id, result: Some((out, false)), .. })
                if call_id == "c1" && out == "ok"
        ));
        assert!(matches!(
            &got[2],
            (1, HistoryEntry::Tool { call_id, name, result: None, .. })
                if call_id == "c2" && name == "shell"
        ));
    }

    /// 52 §6: a typed vision note appended after an assistant reply (manual
    /// harvest) is no turn handle, and the real user message after it still
    /// opens one; a plain user message saying the same words is a turn.
    #[test]
    fn render_skips_vision_notes_as_turn_openers() {
        let messages = vec![
            (0, ChatMessage::user("look")),
            (1, ChatMessage::assistant("done")),
            (2, ChatMessage::user("Vision observation: a cat")),
            (3, ChatMessage::user("next")),
        ];
        let mut entries = BTreeMap::new();
        entries.insert(
            2,
            ContextEntry {
                target: ContextTarget::Message { seq: 2 },
                active: true,
                removed: false,
                remove_with: Vec::new(),
                attachments: Vec::new(),
                vision: Some(crate::vision::VisionNote {
                    version: 1,
                    question_model: "x/text".into(),
                    vision_model: "x/eyes".into(),
                    observations: Vec::new(),
                }),
                at: None,
                fences: Vec::new(),
                sources: Vec::new(),
            },
        );
        let turns: Vec<Option<i64>> = render(&messages, &entries, &BTreeMap::new())
            .into_iter()
            .filter_map(|(_, e)| match e {
                HistoryEntry::User { turn, .. } => Some(turn),
                _ => None,
            })
            .collect();
        assert_eq!(turns, [Some(0), None, Some(3)]);
        // Untyped: only prose, so the quoted note text is an ordinary turn.
        let turns: Vec<Option<i64>> = render(&messages, &BTreeMap::new(), &BTreeMap::new())
            .into_iter()
            .filter_map(|(_, e)| match e {
                HistoryEntry::User { turn, .. } => Some(turn),
                _ => None,
            })
            .collect();
        assert_eq!(turns, [Some(0), Some(2), None]);
    }

    /// A tool response's binary parts carry the produced files' paths in `name`
    /// (`loop_::round`); the history entry lists them so a reloaded transcript
    /// shows the same thumbnails the live `ToolCallFinished` did.
    #[test]
    fn render_replays_tool_files() {
        use genai::chat::{Binary, BinarySource, ToolCall, ToolResponse};
        let call = ToolCall {
            thought_signatures: None,
            call_id: "c1".into(),
            fn_name: "browser_screenshot".into(),
            fn_arguments: serde_json::json!({}),
        };
        let shot = Binary {
            content_type: "image/png".into(),
            source: BinarySource::Base64("".into()),
            name: Some("/data/browser/s/shot-1.png".into()),
        };
        let messages = vec![
            (0, ChatMessage::from(vec![call])),
            (
                1,
                ChatMessage::from(vec![
                    ToolResponse::new("c1", "saved").with_images(vec![shot]),
                ]),
            ),
        ];
        let got = render(&messages, &BTreeMap::new(), &BTreeMap::new());
        assert!(matches!(
            &got[0],
            (1, HistoryEntry::Tool { result: Some((out, false)), files, .. })
                if out == "saved\n[image: shot-1.png]" && files == &[PathBuf::from("/data/browser/s/shot-1.png")]
        ));
    }

    /// 197 §5.1: each show/app/page_preview card carries its own call's
    /// source piece, whether the call sits in a calls-only row or beside text;
    /// the reply keeps its fences and no sources; a pending card has no context.
    #[test]
    fn render_puts_each_call_source_on_its_card() {
        use genai::chat::{ContentPart, MessageContent, ToolCall, ToolResponse};
        let call = |id: &str, name: &str, args: serde_json::Value| {
            ContentPart::ToolCall(ToolCall {
                thought_signatures: None,
                call_id: id.into(),
                fn_name: name.into(),
                fn_arguments: args,
            })
        };
        let assistant = |parts| ChatMessage::assistant(MessageContent::from_parts(parts));
        let messages = vec![
            (0, ChatMessage::user("go")),
            (
                1,
                assistant(vec![call(
                    "s1",
                    "show",
                    serde_json::json!({"name": "mock.html", "content": "<p>x</p>"}),
                )]),
            ),
            (2, ChatMessage::from(vec![ToolResponse::new("s1", "shown")])),
            (
                3,
                assistant(vec![
                    ContentPart::Text("Here:\n```mermaid\ngraph TD\n```\n".into()),
                    call(
                        "a1",
                        "app",
                        serde_json::json!({"name": "counter", "source": "root = Stack([])"}),
                    ),
                    call("x1", "shell", serde_json::json!({"command": "ls"})),
                ]),
            ),
            (
                4,
                ChatMessage::from(vec![
                    ToolResponse::new("a1", "ok"),
                    ToolResponse::new("x1", "ok"),
                ]),
            ),
            (
                5,
                assistant(vec![call(
                    "s9",
                    "show",
                    serde_json::json!({"name": "b.md", "content": "b"}),
                )]),
            ),
        ];
        let entries: BTreeMap<i64, ContextEntry> = messages
            .iter()
            .map(|(seq, m)| {
                let owner = ContextOwner::Message { seq: *seq };
                (
                    *seq,
                    crate::context::entry(
                        owner,
                        m,
                        &crate::context::Mask::default(),
                        true,
                        Vec::new(),
                    ),
                )
            })
            .collect();
        let got = render(&messages, &entries, &BTreeMap::new());
        let card = |id: &str| {
            got.iter()
                .find_map(|(_, e)| match e {
                    HistoryEntry::Tool {
                        call_id, context, ..
                    } if call_id == id => Some(context.clone()),
                    _ => None,
                })
                .unwrap()
        };
        let source = |seq, part| ContextTarget::Source {
            owner: ContextOwner::Message { seq },
            part,
        };
        let targets = |c: Option<ContextEntry>| -> Vec<ContextTarget> {
            c.unwrap().sources.iter().map(|p| p.target).collect()
        };
        assert_eq!(targets(card("s1")), [source(1, 0)], "calls-only row");
        assert_eq!(targets(card("a1")), [source(3, 1)], "text-plus-calls row");
        assert!(targets(card("x1")).is_empty(), "a shell card has no source");
        assert!(card("s9").is_none(), "a pending card keeps no context");
        let reply = got
            .iter()
            .find_map(|(_, e)| match e {
                HistoryEntry::Assistant { context, .. } => context.clone(),
                _ => None,
            })
            .unwrap();
        assert!(reply.sources.is_empty() && reply.fences.len() == 1);
    }

    /// Two responses in one stored Tool row become two cards that share the
    /// row's target (48 §3.3) but each lists only its own response's images,
    /// addressed by original part/image index; a call still running has none.
    #[test]
    fn render_narrows_tool_attachments_to_their_response() {
        use genai::chat::{Binary, BinarySource, ToolCall, ToolResponse};
        let call = |id: &str| ToolCall {
            thought_signatures: None,
            call_id: id.into(),
            fn_name: "shot".into(),
            fn_arguments: serde_json::json!({}),
        };
        let png = |n: &str| Binary {
            content_type: "image/png".into(),
            source: BinarySource::Base64("".into()),
            name: Some(n.into()),
        };
        let messages = vec![
            (
                0,
                ChatMessage::from(vec![call("c1"), call("c2"), call("c3")]),
            ),
            (
                1,
                ChatMessage::from(vec![
                    ToolResponse::new("c1", "a").with_images(vec![png("a.png")]),
                    ToolResponse::new("c2", "b").with_images(vec![png("b.png")]),
                ]),
            ),
        ];
        let binary = |part, image| ContextTarget::Binary {
            owner: ContextOwner::Message { seq: 1 },
            part,
            image: Some(image),
        };
        let attachment = |part, name: &str| ContextAttachment {
            target: binary(part, 0),
            name: name.into(),
            mime: "image/png".into(),
            path: None,
            removed: false,
        };
        let mut entries = BTreeMap::new();
        // 197: the calls-only row renders no entry; c2's source piece rides on its card.
        let piece = ContextPiece {
            target: ContextTarget::Source {
                owner: ContextOwner::Message { seq: 0 },
                part: 1,
            },
            label: "mock.html".into(),
            removed: true,
        };
        entries.insert(
            0,
            ContextEntry {
                target: ContextTarget::Message { seq: 0 },
                active: true,
                removed: false,
                remove_with: vec![ContextTarget::Message { seq: 1 }],
                attachments: Vec::new(),
                vision: None,
                at: None,
                fences: Vec::new(),
                sources: vec![piece.clone()],
            },
        );
        entries.insert(
            1,
            ContextEntry {
                target: ContextTarget::Message { seq: 1 },
                active: true,
                removed: false,
                remove_with: vec![ContextTarget::Message { seq: 0 }],
                attachments: vec![attachment(0, "a.png"), attachment(1, "b.png")],
                vision: None,
                at: None,
                fences: Vec::new(),
                sources: Vec::new(),
            },
        );
        let got = render(&messages, &entries, &BTreeMap::new());
        let ctx = |i: usize| match &got[i].1 {
            HistoryEntry::Tool { context, .. } => context.as_ref(),
            _ => unreachable!(),
        };
        for (i, name) in [(0, "a.png"), (1, "b.png")] {
            let c = ctx(i).unwrap();
            assert_eq!(c.target, ContextTarget::Message { seq: 1 });
            assert_eq!(c.remove_with, [ContextTarget::Message { seq: 0 }]);
            assert_eq!(c.attachments.len(), 1);
            assert_eq!(c.attachments[0].name, name);
            assert_eq!(c.attachments[0].target, binary(i as u32, 0));
            assert_eq!(c.sources, if i == 1 { vec![piece.clone()] } else { vec![] });
        }
        assert!(
            matches!(&got[2].1, HistoryEntry::Tool { call_id, result: None, .. } if call_id == "c3")
        );
        assert!(ctx(2).is_none());
    }

    /// Page-time previews follow the original coordinates into the stored
    /// arrays (a direct part, a nested tool image, a head part); URL sources
    /// and unknown MIMEs stay path-less.
    #[test]
    fn materialize_writes_previews_by_original_coordinates() {
        use genai::chat::{Binary, BinarySource, ContentPart, MessageContent, ToolResponse};
        let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s);
        let png = |body: &str| Binary {
            content_type: "image/png".into(),
            source: BinarySource::Base64(b64(body).into()),
            name: None,
        };
        let messages = vec![
            (
                0,
                ChatMessage::user(MessageContent::from_parts(vec![
                    ContentPart::Text("hi".into()),
                    ContentPart::Binary(png("direct")),
                    ContentPart::Binary(Binary {
                        content_type: "image/png".into(),
                        source: BinarySource::Url("https://x/y.png".into()),
                        name: None,
                    }),
                ])),
            ),
            (
                1,
                ChatMessage::from(vec![
                    ToolResponse::new("c1", "t")
                        .with_images(vec![png("nested-0"), png("nested-1")]),
                ]),
            ),
        ];
        let epochs = vec![Epoch {
            n: 1,
            at_seq: 1,
            tail_from: 2,
            head: ChatMessage::user(MessageContent::from_parts(vec![
                ContentPart::Text("summary".into()),
                ContentPart::Binary(png("head")),
            ])),
        }];
        let msg = |seq| ContextOwner::Message { seq };
        let att = |owner, part, image| ContextAttachment {
            target: ContextTarget::Binary { owner, part, image },
            name: "x".into(),
            mime: "image/png".into(),
            path: None,
            removed: false,
        };
        let entry = |target, attachments| {
            Some(ContextEntry {
                target,
                active: true,
                removed: false,
                remove_with: Vec::new(),
                attachments,
                vision: None,
                at: None,
                fences: Vec::new(),
                sources: Vec::new(),
            })
        };
        let mut history = vec![
            HistoryEntry::User {
                channel: None,
                text: String::new(),
                turn: Some(0),
                context: entry(
                    ContextTarget::Message { seq: 0 },
                    vec![att(msg(0), 1, None), att(msg(0), 2, None)],
                ),
                peer: None,
                vision: None,
            },
            HistoryEntry::Tool {
                call_id: "c1".into(),
                name: "t".into(),
                args: serde_json::Value::Null,
                result: None,
                files: Vec::new(),
                context: entry(
                    ContextTarget::Message { seq: 1 },
                    vec![att(msg(1), 0, Some(1))],
                ),
            },
            HistoryEntry::Compacted {
                epoch: 1,
                summary: String::new(),
                style: CompactStyle::default(),
                context: entry(
                    ContextTarget::Head { epoch: 1 },
                    vec![att(ContextOwner::Head { epoch: 1 }, 1, None)],
                ),
            },
        ];
        let scratch = crate::test_dir("preview");
        let dir = scratch.path().to_path_buf();
        materialize(&mut history, &messages, &epochs, &dir);
        let paths: Vec<Option<String>> = history
            .iter()
            .flat_map(|h| h.context().unwrap().attachments.iter())
            .map(|a| a.path.as_ref().map(|p| std::fs::read_to_string(p).unwrap()))
            .collect();
        assert_eq!(
            paths,
            [
                Some("direct".into()),
                None,
                Some("nested-1".into()),
                Some("head".into())
            ]
        );
        // Coordinates are metadata about the stored rows, not the preview file.
        assert_eq!(
            history[1].context().unwrap().attachments[0].target,
            ContextTarget::Binary {
                owner: msg(1),
                part: 0,
                image: Some(1)
            }
        );
    }

    /// Paging walks back from the tail: the newest `limit`, then everything
    /// older than the page's `first_seq`; a call still running is never
    /// repeated on an older page.
    #[test]
    fn page_walks_back_by_seq() {
        let user = |s: &str| HistoryEntry::User {
            channel: None,
            text: s.into(),
            turn: None,
            context: None,
            peer: None,
            vision: None,
        };
        let tool = |id: &str, result| HistoryEntry::Tool {
            call_id: id.into(),
            name: "shell".into(),
            args: serde_json::Value::Null,
            result,
            files: Vec::new(),
            context: None,
        };
        let all = || {
            vec![
                (0, user("a")),
                (1, user("b")),
                (2, user("c")),
                (4, tool("c1", Some(("ok".into(), false)))),
                (3, tool("c2", None)),
            ]
        };
        let (h, first, more) = page(all(), None, Some(2));
        assert_eq!(h.len(), 2);
        assert!(more);
        assert_eq!(first, Some(4));
        assert!(matches!(&h[1], HistoryEntry::Tool { result: None, .. }));

        let (h, first, more) = page(all(), first, Some(100));
        assert_eq!(first, Some(0));
        assert!(!more);
        assert!(matches!(
            &h[..],
            [
                HistoryEntry::User { .. },
                HistoryEntry::User { .. },
                HistoryEntry::User { .. }
            ]
        ));

        let (h, first, more) = page(all(), None, None);
        assert_eq!((h.len(), first, more), (5, Some(0), false));
        let (h, first, more) = page(Vec::new(), None, Some(3));
        assert_eq!((h.len(), first, more), (0, None, false));
    }

    /// 08 as-built: a `python` card is followed by its stored inner calls in
    /// `n` order, whatever page it lands on; a row the cell never awaited is a
    /// live card only while the turn runs, else the `NOT_RUN` error; rows of a
    /// parent not on the page stay out.
    #[test]
    fn attach_inner_glues_children_to_their_python_card() {
        let user = |s: &str| HistoryEntry::User {
            channel: None,
            text: s.into(),
            turn: None,
            context: None,
            peer: None,
            vision: None,
        };
        let python = |id: &str, result| HistoryEntry::Tool {
            call_id: id.into(),
            name: repl::NAME.into(),
            args: serde_json::json!({"code": "x"}),
            result,
            files: Vec::new(),
            context: None,
        };
        let child = |n: u32, name: &str, result: Option<(String, bool)>| store::InnerCall {
            n,
            name: name.into(),
            args: serde_json::json!({"n": n}),
            result,
            files: Vec::new(),
        };
        let inner = || {
            HashMap::from([
                (
                    "p1".to_owned(),
                    vec![
                        child(1, "shell", Some(("ok".into(), false))),
                        child(2, "read", Some(("ERROR: boom".into(), true))),
                    ],
                ),
                ("p2".to_owned(), vec![child(1, "grep", None)]),
            ])
        };
        let ids = |h: &[HistoryEntry]| -> Vec<String> {
            h.iter()
                .map(|e| match e {
                    HistoryEntry::Tool { call_id, .. } => call_id.clone(),
                    HistoryEntry::User { text, .. } => text.clone(),
                    _ => unreachable!(),
                })
                .collect()
        };
        let all = || {
            vec![
                (0, user("a")),
                (2, python("p1", Some(("done".into(), false)))),
                (3, user("b")),
                (4, python("p2", None)),
            ]
        };
        // Whole transcript, turn running: p2's unawaited call is a live card.
        let (mut h, _, _) = page(all(), None, None);
        attach_inner(&mut h, &mut inner(), true);
        assert_eq!(ids(&h), ["a", "p1", "p1.1", "p1.2", "b", "p2", "p2.1"]);
        assert!(matches!(
            &h[2],
            HistoryEntry::Tool { name, args, result: Some((out, false)), .. }
                if name == "shell" && args == &serde_json::json!({"n": 1}) && out == "ok"
        ));
        assert!(matches!(
            &h[3],
            HistoryEntry::Tool { name, result: Some((out, true)), .. }
                if name == "read" && out == "ERROR: boom"
        ));
        assert!(matches!(&h[6], HistoryEntry::Tool { result: None, .. }));
        // Turn over (crash, or loaded later): the same row is the not-run error.
        let (mut h, _, _) = page(all(), None, None);
        attach_inner(&mut h, &mut inner(), false);
        assert!(matches!(
            &h[6],
            HistoryEntry::Tool { result: Some((out, true)), .. } if out == NOT_RUN
        ));
        // A one-entry page holding p1 carries both children; p2's rows stay out.
        let (mut h, first, more) = page(all(), Some(3), Some(1));
        let mut left = inner();
        attach_inner(&mut h, &mut left, true);
        assert_eq!((first, more), (Some(2), true));
        assert_eq!(ids(&h), ["p1", "p1.1", "p1.2"]);
        assert!(left.contains_key("p2") && !left.contains_key("p1"));
        // The page before it has no python card and gains nothing.
        let (mut h, _, _) = page(all(), first, None);
        attach_inner(&mut h, &mut inner(), true);
        assert_eq!(ids(&h), ["a"]);
    }

    /// A limit that would land inside a group of entries sharing one seq
    /// (sibling tool cards of one response row, a divider on its message)
    /// widens the page to the whole group, so `before = first_seq` on the
    /// next page skips nothing (48 §5).
    #[test]
    fn page_never_splits_a_seq_group() {
        let user = |s: &str| HistoryEntry::User {
            channel: None,
            text: s.into(),
            turn: None,
            context: None,
            peer: None,
            vision: None,
        };
        let tool = |id: &str| HistoryEntry::Tool {
            call_id: id.into(),
            name: "shell".into(),
            args: serde_json::Value::Null,
            result: Some(("ok".into(), false)),
            files: Vec::new(),
            context: None,
        };
        let all = || {
            vec![
                (0, user("a")),
                (2, tool("c1")),
                (2, tool("c2")),
                (2, tool("c3")),
                (3, user("b")),
            ]
        };
        let (h, first, more) = page(all(), None, Some(2));
        assert_eq!((h.len(), first, more), (4, Some(2), true));
        let (h, first, more) = page(all(), first, Some(2));
        assert_eq!((h.len(), first, more), (1, Some(0), false));
        assert!(matches!(&h[0], HistoryEntry::User { text, .. } if text == "a"));
        // A limit of zero stays empty rather than indexing past the end.
        let (h, first, more) = page(all(), None, Some(0));
        assert_eq!((h.len(), first, more), (0, None, true));
    }

    /// A fixed local wall clock for wrapper `at` attributes.
    fn at() -> chrono::DateTime<chrono::Local> {
        use chrono::TimeZone as _;
        chrono::Local
            .with_ymd_and_hms(2026, 9, 28, 14, 3, 0)
            .unwrap()
    }

    #[test]
    fn job_result_wrapper_escapes_and_names_exit() {
        let id = JobId("j3".into());
        let w = job_result(
            &id,
            "echo \"a\" <b>",
            &JobExit::Exited(0),
            7,
            "out",
            JobKind::Shell,
            at(),
        );
        assert_eq!(
            w,
            "<job_result id=\"j3\" command=\"echo &quot;a&quot; &lt;b&gt;\" exit=\"0\" secs=\"7\" at=\"14:03\">\nout\n</job_result>"
        );
        assert!(!w.contains("pty"));
        let w = job_result(
            &id,
            "python3 -q",
            &JobExit::Exited(0),
            41,
            ">>> ",
            JobKind::Pty,
            at(),
        );
        assert_eq!(
            w,
            "<job_result id=\"j3\" command=\"python3 -q\" exit=\"0\" secs=\"41\" pty=\"true\" at=\"14:03\">\n>>> \n</job_result>"
        );
        let w = job_result(
            &id,
            "sleep 9",
            &JobExit::Timeout,
            1800,
            "",
            JobKind::Shell,
            at(),
        );
        assert!(w.contains(" exit=\"timeout\" "));
        let w = job_result(&id, "x", &JobExit::Killed, 1, "", JobKind::Shell, at());
        assert!(w.contains(" exit=\"killed\" "));
        let long = "a".repeat(200);
        let w = job_result(&id, &long, &JobExit::Exited(1), 0, "", JobKind::Shell, at());
        assert!(w.contains(&format!(" command=\"{}\" ", "a".repeat(120))));
        assert!(!w.contains(&"a".repeat(121)));
        // 145 T1: a promoted call names its tool, never a command.
        let w = job_result(
            &id,
            "search_web",
            &JobExit::Exited(0),
            12,
            "hits",
            JobKind::Promoted,
            at(),
        );
        assert_eq!(
            w,
            "<job_result id=\"j3\" tool=\"search_web\" exit=\"0\" secs=\"12\" at=\"14:03\">\nhits\n</job_result>"
        );
        assert!(!w.contains("command="));
    }

    #[test]
    fn reminder_wrapper_escapes_attributes_and_names_late() {
        let w = reminder(
            "r3",
            600,
            "2026-09-23T10:00:00+02:00",
            false,
            "check \"a\" <b>",
            at(),
        );
        assert_eq!(
            w,
            "<reminder id=\"r3\" after=\"600\" set_at=\"2026-09-23T10:00:00+02:00\" late=\"false\" at=\"14:03\">\ncheck \"a\" <b>\n</reminder>"
        );
        let w = reminder("r<1>", 5, "\"t\"", true, "", at());
        assert_eq!(
            w,
            "<reminder id=\"r&lt;1&gt;\" after=\"5\" set_at=\"&quot;t&quot;\" late=\"true\" at=\"14:03\">\n\n</reminder>"
        );
    }

    #[test]
    fn job_idle_wrapper_escapes_and_names_optionals() {
        let id = JobId("j4".into());
        let w = job_idle(
            &id,
            "echo \"a\" <b>",
            None,
            63,
            912,
            1,
            None,
            "",
            ">>> \ncursor: row 1 col 5",
            at(),
        );
        assert_eq!(
            w,
            "<job_idle id=\"j4\" command=\"echo &quot;a&quot; &lt;b&gt;\" quiet=\"63\" secs=\"912\" nudge=\"1\" at=\"14:03\">\n>>> \ncursor: row 1 col 5\n</job_idle>"
        );
        let w = job_idle(
            &id,
            "omp",
            Some("omp<1>"),
            120,
            30,
            2,
            Some(12),
            "no \"reaction\" to input",
            "",
            at(),
        );
        assert_eq!(
            w,
            "<job_idle id=\"j4\" command=\"omp\" name=\"omp&lt;1&gt;\" quiet=\"120\" secs=\"30\" nudge=\"2\" why=\"no &quot;reaction&quot; to input\" user_typed=\"12\" at=\"14:03\">\n\n</job_idle>"
        );
        let long = "a".repeat(200);
        let w = job_idle(&id, &long, None, 0, 0, 1, None, "", "", at());
        assert!(w.contains(&format!(" command=\"{}\" ", "a".repeat(120))));
        assert!(!w.contains(&"a".repeat(121)));
    }

    /// 155 §4.1: every attribute, `last` escaped and omitted when empty;
    /// `<peer_state>` likewise.
    #[test]
    fn child_stalled_and_peer_state_wrappers() {
        let child: SessionId = "01999999-0000-7000-8000-000000000001".parse().unwrap();
        let w = child_stalled(
            "w<2>",
            child,
            crate::activity::StallPhase::Silent,
            184,
            "shell: echo \"a\" <b>",
            "w2 has sent no session update for 184 s.",
            at(),
        );
        assert_eq!(
            w,
            format!(
                "<child_stalled child=\"w&lt;2&gt;\" session=\"{child}\" phase=\"silent\" quiet_secs=\"184\" last=\"shell: echo &quot;a&quot; &lt;b&gt;\" at=\"14:03\">\nw2 has sent no session update for 184 s.\n</child_stalled>"
            )
        );
        let w = child_stalled(
            "w1",
            child,
            crate::activity::StallPhase::NoFirstUpdate,
            60,
            "",
            "body",
            at(),
        );
        assert!(w.starts_with(&format!(
            "<child_stalled child=\"w1\" session=\"{child}\" phase=\"no_first_update\" quiet_secs=\"60\" at=\"14:03\">\n"
        )));
        assert!(!w.contains("last="));
        let w = peer_state(
            "w1",
            child,
            crate::activity::PeerStateWord::NotRunning,
            3,
            "w1 is gone.",
            at(),
        );
        assert_eq!(
            w,
            format!(
                "<peer_state child=\"w1\" session=\"{child}\" state=\"not_running\" since_secs=\"3\" at=\"14:03\">\nw1 is gone.\n</peer_state>"
            )
        );
    }

    #[test]
    fn first_line_skips_blanks_and_cuts_by_char() {
        assert_eq!(first_line("\n  \n  hello world  \nmore"), "hello world");
        assert_eq!(first_line(""), "");
        let long = "é".repeat(100);
        let cut = first_line(&long);
        assert_eq!(cut.chars().count(), 80);
        assert!(cut.ends_with('…'));
        assert_eq!(first_line(&"x".repeat(80)), "x".repeat(80));
    }

    #[tokio::test]
    async fn check_files_rejects_only_what_is_not_a_file() {
        let scratch = crate::test_dir("attach");
        let dir = scratch.path().to_path_buf();
        let png = dir.join("shot.png");
        std::fs::write(&png, b"\x89PNG").unwrap();
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, b"hi").unwrap();
        let zip = dir.join("bundle.zip");
        std::fs::write(&zip, b"PK\x03\x04").unwrap();
        let makefile = dir.join("Makefile");
        std::fs::write(&makefile, b"all:\n\techo ok\n").unwrap();
        let pdf = dir.join("scan.pdf");
        std::fs::write(&pdf, b"%PDF-1.7").unwrap();
        // Past every size the old per-kind caps named (5, 16 and 32 MiB): sparse files.
        let sparse = |name: &str| {
            let p = dir.join(name);
            std::fs::File::create(&p).unwrap().set_len(40 << 20).unwrap();
            p
        };
        let big = [
            sparse("big.jpg"),
            sparse("big.mp3"),
            sparse("big.pdf"),
            sparse("huge.zip"),
        ];

        assert_eq!(check_files(&[]).await, Ok(()));
        assert_eq!(check_files(std::slice::from_ref(&png)).await, Ok(()));
        assert_eq!(check_files(std::slice::from_ref(&pdf)).await, Ok(()));
        assert_eq!(check_files(&[png, txt, zip, makefile]).await, Ok(()));
        assert_eq!(check_files(&big).await, Ok(()));
        assert_eq!(
            check_files(&[dir.join("gone.png")]).await.unwrap_err(),
            "attachment gone.png: not found"
        );
        assert_eq!(
            check_files(std::slice::from_ref(&dir)).await.unwrap_err(),
            format!(
                "attachment {}: not a regular file",
                dir.file_name().unwrap().to_string_lossy()
            )
        );
    }

    #[test]
    fn history_reload_renders_text_and_pointer_attachments_as_chips_not_bubble_body() {
        use genai::chat::{ContentPart, MessageContent};

        let scratch = crate::test_dir("reload-chips");
        let dir = scratch.path().to_path_buf();
        let msg = ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Text("take a look".into()),
            ContentPart::Text("the user attached: /work/readme.md\n\n```md\n# Title\n```".into()),
            ContentPart::Text("the user attached: /work/icon.svg\n\n```svg\n<svg/>\n```".into()),
            ContentPart::Text("the user attached: /work/archive.zip".into()),
        ]));
        let owner = ContextOwner::Message { seq: 0 };
        let ctx =
            crate::context::entry(owner, &msg, &crate::context::Mask::default(), true, vec![]);
        let messages = vec![(0, msg)];
        let entries = BTreeMap::from([(0, ctx)]);
        let mut history: Vec<HistoryEntry> = render_with(
            &messages,
            &entries,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .into_iter()
        .map(|(_, e)| e)
        .collect();
        materialize(&mut history, &messages, &[], &dir);

        let HistoryEntry::User { text, context, .. } = &history[0] else {
            panic!("expected user history entry");
        };
        assert_eq!(text, "take a look");
        let atts = &context.as_ref().expect("context").attachments;
        assert_eq!(atts.len(), 3);
        assert_eq!(atts[0].name, "readme.md");
        assert_eq!(atts[0].mime, "text/markdown");
        assert_eq!(atts[0].path, Some(PathBuf::from("/work/readme.md")));
        assert_eq!(atts[1].name, "icon.svg");
        assert_eq!(atts[1].mime, "image/svg+xml");
        assert_eq!(atts[1].path, Some(PathBuf::from("/work/icon.svg")));
        assert_eq!(atts[2].name, "archive.zip");
        assert_eq!(atts[2].mime, "application/zip");
        assert_eq!(atts[2].path, Some(PathBuf::from("/work/archive.zip")));
    }

    /// An `Agents` value (no actor, no tool registry) over a temp store: the
    /// supervisor's own sequencing runs inline and its ledger is readable.
    /// Session actors it spawns are real; with no registry their turns end
    /// as `error` before any model is called.
    async fn agents() -> (crate::TestDir, Agents) {
        agents_with(false).await
    }

    /// [`agents`] with `agent.communication` preset. Shared with the network
    /// module's tests, which drive the same value through its hooks.
    pub(crate) async fn agents_with(communication: bool) -> (crate::TestDir, Agents) {
        let scratch = crate::test_dir("agents");
        let a = agents_on(scratch.path().to_path_buf(), None, communication).await;
        (scratch, a)
    }

    /// [`agents_with`] over `dir`'s store opened as mesh engine `engine`
    /// (69 P: two of these, each holding the other's rows, are two engines).
    /// [`agents_on`] whose providers named `ns` hold credentials (a fake gateway's).
    pub(crate) async fn agents_with_keys(dir: PathBuf, ns: &'static str) -> Agents {
        let mut a = agents_on(dir, None, false).await;
        a.configured = Arc::new(move |n: &str| n == ns);
        a
    }

    pub(crate) async fn agents_on(
        dir: PathBuf,
        engine: Option<&str>,
        communication: bool,
    ) -> Agents {
        std::fs::create_dir_all(&dir).unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir);
        bare_agents(rt, engine, communication).await
    }

    /// 0065: a contact's message consumed on A and replicated to B. B holds no
    /// exchange record, yet its `load_session` and `session_read` mark the row
    /// with A's typed provenance (contact_mode full).
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn a_replica_marks_a_consumed_contact_row_with_the_owner_provenance() {
        use crate::communication::ShareMode;
        use crate::store::communication::AcceptExchange;
        use std::ffi::{c_int, c_void};
        unsafe extern "C" fn replace(
            _: *mut c_void,
            _: c_int,
            _: *mut libsqlite3_sys::sqlite3_changeset_iter,
        ) -> c_int {
            libsqlite3_sys::SQLITE_CHANGESET_REPLACE
        }
        let scratch = crate::test_dir("0065");
        let a = Store::open(
            &scratch.path().join("a.sqlite"),
            Some(mesh::EngineId("A".into())),
        )
        .await
        .unwrap();
        let chat = SessionId::new();
        a.create_session(chat, "m", None, None, None).await.unwrap();
        let to = format!("session:{chat}");
        let receipt = a
            .accept_exchange(&AcceptExchange {
                sender: "peer:sky/ops",
                recipient: &to,
                sender_session: None,
                recipient_session: Some(chat),
                request_id: Some("r1"),
                reply_to: None,
                request_scope: None,
                generation: 1,
                body: "**hello**",
            })
            .await
            .unwrap();
        a.set_exchange_contact(receipt.id, ShareMode::Full, None)
            .await
            .unwrap();
        a.consume_exchange(receipt.id, chat, 1, ChatMessage::user("**hello**"))
            .await
            .unwrap()
            .unwrap();
        let want = a
            .peer_record(chat, receipt.id)
            .await
            .unwrap()
            .unwrap()
            .origin();
        assert_eq!(want.contact_mode, Some(ShareMode::Full));

        let b = agents_on(scratch.path().join("b"), Some("B"), false).await;
        for row in a.log_after(0).await.unwrap() {
            let mut tx = b.store.begin_apply().await.unwrap();
            let rc = tx
                .with_raw(|db| unsafe {
                    libsqlite3_sys::sqlite3changeset_apply(
                        db.as_ptr(),
                        c_int::try_from(row.changeset.len()).unwrap(),
                        row.changeset.as_ptr().cast::<c_void>().cast_mut(),
                        None,
                        Some(replace),
                        std::ptr::null_mut(),
                    )
                })
                .await
                .unwrap();
            assert_eq!(rc, libsqlite3_sys::SQLITE_OK, "apply of seq {}", row.seq);
            tx.commit().await.unwrap();
        }
        assert!(b.store.consumed_exchanges(chat).await.unwrap().is_empty());
        let agents = Agents::spawn(b);
        let peers = |h: &[HistoryEntry]| -> Vec<PeerOrigin> {
            h.iter()
                .filter_map(|e| match e {
                    HistoryEntry::User { peer, .. } => peer.clone(),
                    _ => None,
                })
                .collect()
        };
        let loaded = agents
            .ask(LoadSession {
                session: chat,
                before: None,
                limit: None,
                settled_only: false,
            })
            .await
            .unwrap();
        assert_eq!(peers(&loaded.history), std::slice::from_ref(&want));
        let read = agents
            .ask(ReadSession {
                session: chat,
                caller: chat,
            })
            .await
            .unwrap();
        assert_eq!(peers(&read.history), [want]);
        a.close().await;
    }

    /// A catalog with an image-capable `testvis/eyes`, a text-only
    /// `testvis/blind`, and a second provider also offering `eyes`.
    fn vision_catalog(dir: &Path) -> Catalog {
        let model = |id: &str, image: bool| {
            serde_json::json!({
                "id": id, "name": id,
                "limit": { "context": 100_000, "output": 4_096 },
                "image": image
            })
        };
        let user = serde_json::json!({
            "testvis": {
                "id": "testvis", "name": "Test Vision",
                "models": { "eyes": model("eyes", true), "blind": model("blind", false) }
            },
            "othervis": {
                "id": "othervis", "name": "Other",
                "models": { "eyes": model("eyes", true) }
            }
        });
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        Catalog::load(dir)
    }

    /// 183 Z3-R2 (M4): a native child gets the stricter of its requested cap and the
    /// spawner's ceiling as its own. Z3-R3: an owner desk with a `read_only` ceiling still
    /// spawns an external worker with the cap it asked for (a contact session spawns nothing:
    /// `a_contact_session_spawns_nothing`).
    #[test]
    fn a_native_child_takes_the_spawners_ceiling_an_external_one_its_request() {
        use Risk::{Destructive, Mutating, ReadOnly};
        assert_eq!(child_cap(None, Some(ReadOnly), false), Some(ReadOnly));
        assert_eq!(
            child_cap(Some(Destructive), Some(ReadOnly), false),
            Some(ReadOnly)
        );
        assert_eq!(
            child_cap(Some(ReadOnly), Some(Mutating), false),
            Some(ReadOnly)
        );
        assert_eq!(child_cap(None, Some(ReadOnly), true), None);
        assert_eq!(
            child_cap(Some(Mutating), Some(ReadOnly), true),
            Some(Mutating)
        );
        assert_eq!(child_cap(None, None, true), None);
    }

    /// 52 §3.1: the fallback must be an exact, image-capable catalog entry —
    /// fuzzy siblings, pass-through ids, text-only entries, and ambiguous
    /// bare ids are rejected; a unique bare id canonicalises.
    #[test]
    fn vision_candidate_requires_exact_image_capable_entry() {
        let scratch = crate::test_dir("vision");
        let dir = scratch.path().to_path_buf();
        let catalog = vision_catalog(&dir);
        let only_test = |ns: &str| ns == "testvis";
        let both = |ns: &str| ns == "testvis" || ns == "othervis";

        assert_eq!(
            vision_candidate(&catalog, &only_test, "testvis/eyes")
                .unwrap()
                .id,
            "testvis/eyes"
        );
        assert_eq!(
            vision_candidate(&catalog, &only_test, "eyes").unwrap().id,
            "testvis/eyes"
        );
        // A provider that is not configured still passes the id/capability rule
        // (startup keeps such a selection); the setter adds the provider check.
        assert!(vision_candidate(&catalog, &|_| false, "testvis/eyes").is_ok());
        assert_eq!(
            vision_candidate(&catalog, &only_test, "testvis/blind").unwrap_err(),
            "`testvis/blind` cannot receive images"
        );
        // Fuzzy sibling (`closest` would find `eyes`) and pass-through ids are not exact.
        for id in ["testvis/eyes-fast", "nowhere/eyes", "no-such-model"] {
            let e = vision_candidate(&catalog, &only_test, id).unwrap_err();
            assert!(e.contains("not an exact catalog entry"), "{id}: {e}");
        }
        assert!(
            vision_candidate(&catalog, &both, "eyes")
                .unwrap_err()
                .starts_with("ambiguous model `eyes`")
        );
    }

    /// 52 §3.1: the setter validates, writes `config.yaml`, then swaps the live
    /// value; an unconfigured provider or a failed write changes nothing, and
    /// `None` clears both. A startup diagnostic is cleared by a successful set.
    #[tokio::test]
    async fn set_vision_model_persists_before_swapping() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.vision_error = Some("stale".into());
        let live = |a: &Agents| {
            a.vision_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.clone())
        };

        // Valid entry, provider not configured: rejected, nothing written.
        let e = a.set_vision_model(Some("testvis/eyes")).unwrap_err();
        assert!(e.contains("`testvis` is not configured"), "{e}");
        assert_eq!(live(&a), None);
        assert!(!dir.join("config.yaml").exists());
        assert_eq!(a.vision_error.as_deref(), Some("stale"));

        a.configured = Arc::new(|ns: &str| ns == "testvis");
        let info = a.set_vision_model(Some("eyes")).unwrap().unwrap();
        assert_eq!(info.id, "testvis/eyes");
        assert!(info.image);
        assert_eq!(live(&a).as_deref(), Some("testvis/eyes"));
        assert_eq!(a.vision_error, None);
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("  vision_model: testvis/eyes\n"), "{yaml}");

        // A write failure leaves the live value as it was.
        std::fs::remove_file(dir.join("config.yaml")).unwrap();
        std::fs::create_dir(dir.join("config.yaml")).unwrap();
        let e = a.set_vision_model(None).unwrap_err();
        assert!(e.starts_with("config.yaml: "), "{e}");
        assert_eq!(live(&a).as_deref(), Some("testvis/eyes"));
        std::fs::remove_dir(dir.join("config.yaml")).unwrap();

        assert!(a.set_vision_model(None).unwrap().is_none());
        assert_eq!(live(&a), None);
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("  vision_model: \n"), "{yaml}");
    }

    /// 57 §0.9: the setter refuses an id that is not a catalog entry (or is
    /// ambiguous) and changes nothing; a unique bare id canonicalises and is
    /// written before the live value swaps; the getter reports the effective
    /// model — the escalation model, else the title model, else `None` (the
    /// session's model) — and `None` clears the slot.
    #[tokio::test]
    async fn set_escalate_model_validates_and_reports_effective() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis" || ns == "othervis");

        let e = a.set_escalate_model(Some("testvis/nothing")).unwrap_err();
        assert!(e.contains("not a catalog entry"), "{e}");
        let e = a.set_escalate_model(Some("eyes")).unwrap_err();
        assert!(e.contains("ambiguous"), "{e}");
        assert!(a.escalate_model().model.is_none());
        assert!(!dir.join("config.yaml").exists());

        // Unset: inherits the title model when there is one.
        assert!(a.escalate_model().effective.is_none());
        *a.title_model.write().unwrap() =
            Some(a.catalog.resolve("testvis/eyes", &|_| true).unwrap());
        let g = a.escalate_model();
        assert!(g.model.is_none());
        assert_eq!(g.effective.map(|m| m.id).as_deref(), Some("testvis/eyes"));

        // Text-only is enough; the bare unique id canonicalises.
        let info = a.set_escalate_model(Some("blind")).unwrap().unwrap();
        assert_eq!(info.id, "testvis/blind");
        assert!(!info.image);
        let g = a.escalate_model();
        assert_eq!(g.model.map(|m| m.id).as_deref(), Some("testvis/blind"));
        assert_eq!(g.effective.map(|m| m.id).as_deref(), Some("testvis/blind"));
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("  escalate_model: testvis/blind\n"), "{yaml}");

        // A failed write leaves the live value as it was.
        std::fs::remove_file(dir.join("config.yaml")).unwrap();
        std::fs::create_dir(dir.join("config.yaml")).unwrap();
        assert!(
            a.set_escalate_model(None)
                .unwrap_err()
                .starts_with("config.yaml: ")
        );
        assert_eq!(
            a.escalate_model().model.map(|m| m.id).as_deref(),
            Some("testvis/blind")
        );
        std::fs::remove_dir(dir.join("config.yaml")).unwrap();

        assert!(a.set_escalate_model(None).unwrap().is_none());
        let g = a.escalate_model();
        assert!(g.model.is_none());
        assert_eq!(g.effective.map(|m| m.id).as_deref(), Some("testvis/eyes"));
    }

    /// `agent.escalate_model` reads and writes like its siblings; absent = unset.
    #[test]
    fn escalate_model_config_round_trip() {
        let cfg: AgentConfig =
            serde_yaml::from_str("escalate_model: cheap/e\ntitle_model: cheap/t\n").unwrap();
        assert_eq!(cfg.escalate_model.as_deref(), Some("cheap/e"));
        assert_eq!(cfg.title_model.as_deref(), Some("cheap/t"));
        let back: AgentConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back.escalate_model, cfg.escalate_model);
        let cfg: AgentConfig = serde_yaml::from_str("model: x/y\n").unwrap();
        assert_eq!(cfg.escalate_model, None);
    }

    /// 239: `set_approval_model` mirrors `set_escalate_model` — catalog validation,
    /// canonical bare id, config write before live swap, effective fallback to title model,
    /// and `None` clears the slot.
    #[tokio::test]
    async fn set_approval_model_validates_and_reports_effective() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis" || ns == "othervis");

        let e = a.set_approval_model(Some("testvis/nothing")).unwrap_err();
        assert!(e.contains("not a catalog entry"), "{e}");
        let e = a.set_approval_model(Some("eyes")).unwrap_err();
        assert!(e.contains("ambiguous"), "{e}");
        assert!(a.approval_model().model.is_none());
        assert!(!dir.join("config.yaml").exists());

        // Unset: inherits the title model when there is one.
        assert!(a.approval_model().effective.is_none());
        *a.title_model.write().unwrap() =
            Some(a.catalog.resolve("testvis/eyes", &|_| true).unwrap());
        let g = a.approval_model();
        assert!(g.model.is_none());
        assert_eq!(g.effective.map(|m| m.id).as_deref(), Some("testvis/eyes"));

        // Text-only is enough; bare unique id canonicalises.
        let info = a.set_approval_model(Some("blind")).unwrap().unwrap();
        assert_eq!(info.id, "testvis/blind");
        let g = a.approval_model();
        assert_eq!(g.model.map(|m| m.id).as_deref(), Some("testvis/blind"));
        assert_eq!(g.effective.map(|m| m.id).as_deref(), Some("testvis/blind"));
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("  approval_model: testvis/blind\n"), "{yaml}");

        assert!(a.set_approval_model(None).unwrap().is_none());
        let g = a.approval_model();
        assert!(g.model.is_none());
        assert_eq!(g.effective.map(|m| m.id).as_deref(), Some("testvis/eyes"));
    }

    /// 239: `agent.approval_model` defaults unset and `agent.approval_effort` defaults to `"low"`;
    /// explicit `~`/`null` clears `approval_effort` to `None`.
    #[test]
    fn approval_model_config_defaults_and_round_trip() {
        let cfg: AgentConfig = serde_yaml::from_str("model: x/y\n").unwrap();
        assert_eq!(cfg.approval_model, None);
        assert_eq!(cfg.approval_effort.as_deref(), Some("low"));

        let cfg: AgentConfig =
            serde_yaml::from_str("approval_model: cheap/a\napproval_effort: high\n").unwrap();
        assert_eq!(cfg.approval_model.as_deref(), Some("cheap/a"));
        assert_eq!(cfg.approval_effort.as_deref(), Some("high"));

        let cleared: AgentConfig = serde_yaml::from_str("approval_effort: ~\n").unwrap();
        assert_eq!(cleared.approval_effort, None);
    }

    /// `agent.peer_chain_limit` defaults to 256, accepts 0 (unlimited) and >=16,
    /// clamps 1..15 to 16 on read, and round-trips through YAML.
    #[test]
    fn peer_chain_limit_config_defaults_clamping_and_round_trip() {
        let cfg: AgentConfig = serde_yaml::from_str("model: x/y\n").unwrap();
        assert_eq!(cfg.peer_chain_limit, 256);

        let zero: AgentConfig = serde_yaml::from_str("peer_chain_limit: 0\n").unwrap();
        assert_eq!(zero.peer_chain_limit, 0);

        let clamped: AgentConfig = serde_yaml::from_str("peer_chain_limit: 5\n").unwrap();
        assert_eq!(clamped.peer_chain_limit, 16);

        let custom: AgentConfig = serde_yaml::from_str("peer_chain_limit: 20\n").unwrap();
        assert_eq!(custom.peer_chain_limit, 20);
        let back: AgentConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&custom).unwrap()).unwrap();
        assert_eq!(back.peer_chain_limit, 20);

        let nulled: AgentConfig = serde_yaml::from_str("peer_chain_limit: ~\n").unwrap();
        assert_eq!(nulled.peer_chain_limit, 256);
    }

    /// `set_peer_chain_limit` / `peer_chain_limit` RPC path: returns default 256 when unset,
    /// rejects 1..15 without writing config.yaml, accepts 0, 16, and 256 with persistence,
    /// and exposes forwardable RPC descriptors.
    #[tokio::test]
    async fn set_peer_chain_limit_validates_persists_and_defaults() {
        let (_scratch, a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);

        // Default when unset is 256.
        assert_eq!(agents.ask(GetPeerChainLimit).await.unwrap(), 256);

        // 5 (and bounds 1, 15) are rejected; nothing written to config.yaml.
        for bad in [1, 5, 15] {
            let err = agents
                .ask(SetPeerChainLimit { limit: bad })
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("at least 16"),
                "limit {bad}: {err:?}"
            );
        }
        assert!(!dir.join("config.yaml").exists());
        assert_eq!(agents.ask(GetPeerChainLimit).await.unwrap(), 256);

        // 0, 16, and 256 are accepted and persisted.
        for good in [0, 16, 256] {
            let stored = agents.ask(SetPeerChainLimit { limit: good }).await.unwrap();
            assert_eq!(stored, good);
            assert_eq!(agents.ask(GetPeerChainLimit).await.unwrap(), good);
            let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
            assert!(
                yaml.contains(&format!("  peer_chain_limit: {good}\n")),
                "{yaml}"
            );
        }

        // Additive RPC descriptors include both methods owned by `agent`.
        let descs = crate::rpc_settings::rpc_descriptors();
        for name in ["peer_chain_limit", "set_peer_chain_limit"] {
            assert!(
                descs
                    .methods
                    .iter()
                    .any(|m| m.name == name && m.owner == "agent"),
                "missing descriptor {name}"
            );
        }
    }

    /// With `peer_chain_limit = 20`, the 20th peer-triggered continuation passes,
    /// the 21st is refused with a message naming `agent.peer_chain_limit`, an external
    /// input resets the count so the next one passes, and `0` allows 1000 continuations.
    #[tokio::test]
    async fn peer_chain_limit_20_refuses_21st_resets_on_external_and_zero_allows_1000() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        // Hold peer inputs in parking so no real model turn races our deterministic consumption.
        a.parking.insert(child, Vec::new());
        let turn = TurnId::new();

        assert_eq!(a.set_peer_chain_limit(20).unwrap(), 20);

        for n in 1..=20 {
            let d = a
                .deliver(
                    deliver(root, child, &format!("step {n}"), false, None),
                    None,
                )
                .await
                .unwrap_or_else(|e| panic!("continuation {n} should pass: {e}"));
            assert_eq!(d.receipt.state, PeerMessageState::Accepted);
            let held = a.parking.get_mut(&child).unwrap().pop().unwrap();
            let Held::Peer(input) = held else {
                panic!("expected Held::Peer");
            };
            a.store
                .consume_exchange_direct(d.receipt.id, child, input.generation.revision() as i64)
                .await
                .unwrap();
            a.ledger.consumed(InputConsumed {
                session: child,
                id: input.ticket.id,
                turn,
            });
        }
        assert_eq!(a.ledger.chain(child), 20);

        // 21st continuation is refused with the settings pointer.
        let err = a
            .deliver(deliver(root, child, "step 21", false, None), None)
            .await
            .unwrap_err();
        assert!(
            err.contains("chain limit: 20 peer-triggered continuations"),
            "{err}"
        );
        assert!(err.contains("agent.peer_chain_limit"), "{err}");

        // External input on the recipient resets the chain so the next continuation passes.
        let ext = a.ledger.admit(child, InputOrigin::External, None);
        a.ledger.consumed(InputConsumed {
            session: child,
            id: ext.id,
            turn,
        });
        assert_eq!(a.ledger.chain(child), 0);
        let after_reset = a
            .deliver(deliver(root, child, "after reset", false, None), None)
            .await
            .unwrap();
        assert_eq!(after_reset.receipt.state, PeerMessageState::Accepted);
        let Held::Peer(input) = a.parking.get_mut(&child).unwrap().pop().unwrap() else {
            panic!("expected Held::Peer");
        };
        a.store
            .consume_exchange_direct(
                after_reset.receipt.id,
                child,
                input.generation.revision() as i64,
            )
            .await
            .unwrap();
        a.ledger.consumed(InputConsumed {
            session: child,
            id: input.ticket.id,
            turn,
        });

        // With 0 (no limit), 1000 peer-triggered continuations pass.
        assert_eq!(a.set_peer_chain_limit(0).unwrap(), 0);
        for n in 1..=1000 {
            let d = a
                .deliver(
                    deliver(root, child, &format!("unlimited {n}"), false, None),
                    None,
                )
                .await
                .unwrap_or_else(|e| panic!("unlimited continuation {n} should pass: {e}"));
            assert_eq!(d.receipt.state, PeerMessageState::Accepted);
            let Held::Peer(input) = a.parking.get_mut(&child).unwrap().pop().unwrap() else {
                panic!("expected Held::Peer");
            };
            a.store
                .consume_exchange_direct(d.receipt.id, child, input.generation.revision() as i64)
                .await
                .unwrap();
            a.ledger.consumed(InputConsumed {
                session: child,
                id: input.ticket.id,
                turn,
            });
        }
    }

    /// Changing `agent.peer_chain_limit` at runtime through `SetPeerChainLimit` (the RPC path
    /// the Settings UI uses, with no restart) takes effect on the very next peer check.
    #[tokio::test]
    async fn peer_chain_limit_live_change_takes_effect_without_restart() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        a.parking.insert(child, Vec::new());
        a.ledger.request_for_test(child, Some((0, 20)));
        let agents = Agents::spawn(a);

        // Lower live limit to 20 -> next delivery is refused immediately.
        assert_eq!(
            agents.ask(SetPeerChainLimit { limit: 20 }).await.unwrap(),
            20
        );
        let err = agents
            .ask(deliver(root, child, "at limit 20", false, None))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("agent.peer_chain_limit"),
            "{err:?}"
        );

        // Raise live limit to 64 (no restart) -> very next delivery succeeds.
        assert_eq!(
            agents.ask(SetPeerChainLimit { limit: 64 }).await.unwrap(),
            64
        );
        let ok = agents
            .ask(deliver(root, child, "raised to 64", false, None))
            .await
            .unwrap();
        assert_eq!(ok.receipt.state, PeerMessageState::Accepted);

        // Lower back to 20 -> refused again on the next check.
        assert_eq!(
            agents.ask(SetPeerChainLimit { limit: 20 }).await.unwrap(),
            20
        );
        let err = agents
            .ask(deliver(root, child, "back to 20", false, None))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("agent.peer_chain_limit"),
            "{err:?}"
        );

        // Set to 0 (unlimited) -> immediately accepted.
        assert_eq!(agents.ask(SetPeerChainLimit { limit: 0 }).await.unwrap(), 0);
        let ok = agents
            .ask(deliver(root, child, "unlimited now", false, None))
            .await
            .unwrap();
        assert_eq!(ok.receipt.state, PeerMessageState::Accepted);
    }

    /// 153 §9.2: `set_polish_model` validates against the catalog, writes
    /// `voice.polish_model` to config.yaml and swaps the live slot; `None` clears both.
    #[tokio::test]
    async fn set_polish_model_persists() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis" || ns == "othervis");
        let agents = Agents::spawn(a);

        // Validated like `title_model`: an ambiguous bare id is refused and nothing is written.
        let e = agents
            .ask(SetPolishModel {
                model: Some("eyes".into()),
            })
            .await
            .unwrap_err();
        assert!(e.to_string().contains("ambiguous"), "{e:?}");
        assert!(!dir.join("config.yaml").exists());
        assert!(agents.ask(GetPolishModel).await.unwrap().is_none());

        let info = agents
            .ask(SetPolishModel {
                model: Some("blind".into()),
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.id, "testvis/blind");
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("voice:\n"), "{yaml}");
        assert!(yaml.contains("  polish_model: testvis/blind\n"), "{yaml}");
        assert_eq!(
            agents
                .ask(GetPolishModel)
                .await
                .unwrap()
                .map(|m| m.id)
                .as_deref(),
            Some("testvis/blind")
        );
        // Re-read as the `voice.` section the boot path deserialises.
        #[cfg(not(target_os = "ios"))]
        {
            let all: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
            let v: voice::VoiceConfig = serde_yaml::from_value(all["voice"].clone()).unwrap();
            assert_eq!(v.polish_model.as_deref(), Some("testvis/blind"));
        }

        assert!(
            agents
                .ask(SetPolishModel { model: None })
                .await
                .unwrap()
                .is_none()
        );
        assert!(agents.ask(GetPolishModel).await.unwrap().is_none());
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(!yaml.contains("testvis/blind"), "{yaml}");
    }

    /// 194: `testfx/think` (takes off|low|high) and `testfx/plain` (no
    /// effort) as `a`'s catalog, `testfx` configured.
    fn role_effort_models(a: &mut Agents) {
        let dir = a.rt.data_dir.clone();
        let model = |id: &str, efforts: Option<&[&str]>| {
            let mut m = serde_json::json!({
                "id": id, "name": id, "image": true,
                "limit": { "context": 100_000, "output": 4_096 }
            });
            if let Some(v) = efforts {
                m["reasoning"] = true.into();
                m["reasoning_options"] = serde_json::json!([{"type": "effort", "values": v}]);
            }
            m
        };
        let user = serde_json::json!({ "testfx": { "id": "testfx", "name": "FX", "models": {
            "think": model("think", Some(&["low", "high"])),
            "plain": model("plain", None),
        }}});
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        a.catalog = Arc::new(Catalog::load(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testfx");
    }

    /// 194 rows 7–10, per setting: the effort persists beside its model key
    /// (D4g) and swaps the slot every session reads per call (D4f); a value the
    /// setting's model does not take is refused with `validate_effort`'s message
    /// (D4b), an unknown word when no model resolves; a model change that does
    /// not take the stored effort drops it (D4c); the `none` row clears it (D4d).
    #[tokio::test]
    async fn role_efforts_follow_their_models() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        role_effort_models(&mut a);
        let live = a.role_efforts.clone();
        let agents = Agents::spawn(a);
        let stored = |section: &str, key: &str| {
            let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
            let all: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
            all[section][key].as_str().map(str::to_owned)
        };
        macro_rules! role {
            ($set_model:ident, $set:ident, $get:ident, $section:literal, $key:literal, $field:ident) => {{
                let set_model = |m: Option<&str>| $set_model {
                    model: m.map(str::to_owned),
                };
                let set = |e: Option<&str>| crate::$set {
                    effort: e.map(str::to_owned),
                };
                // No model resolves: only a known word is taken.
                let e = agents
                    .ask(set(Some("bogus")))
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(e.contains("unknown effort bogus"), "{}: {e}", $key);
                agents.ask(set_model(Some("testfx/think"))).await.unwrap();
                let e = agents.ask(set(Some("max"))).await.unwrap_err().to_string();
                assert!(e.contains("think accepts off|low|high"), "{}: {e}", $key);
                let got = agents.ask(set(Some("high"))).await.unwrap();
                assert_eq!(got.as_deref(), Some("high"), "{}", $key);
                assert_eq!(
                    agents.ask(crate::$get).await.unwrap().as_deref(),
                    Some("high")
                );
                assert_eq!(stored($section, $key).as_deref(), Some("high"), "{}", $key);
                assert_eq!(live.read().$field.as_deref(), Some("high"), "{}", $key);
                // A model that takes no effort drops it, persisted.
                agents.ask(set_model(Some("testfx/plain"))).await.unwrap();
                assert_eq!(agents.ask(crate::$get).await.unwrap(), None, "{}", $key);
                assert_eq!(stored($section, $key), None, "{}", $key);
                // The none row clears it too.
                agents.ask(set_model(Some("testfx/think"))).await.unwrap();
                agents.ask(set(Some("low"))).await.unwrap();
                agents.ask(set_model(None)).await.unwrap();
                assert_eq!(agents.ask(crate::$get).await.unwrap(), None, "{}", $key);
                assert_eq!(live.read().$field, None, "{}", $key);
                assert_eq!(stored($section, $key), None, "{}", $key);
            }};
        }
        role!(
            SetTitleModel,
            SetTitleEffort,
            GetTitleEffort,
            "agent",
            "title_effort",
            title
        );
        role!(
            SetVisionModel,
            SetVisionEffort,
            GetVisionEffort,
            "agent",
            "vision_effort",
            vision
        );
        role!(
            SetEscalateModel,
            SetEscalateEffort,
            GetEscalateEffort,
            "agent",
            "escalate_effort",
            escalate
        );
        role!(
            SetPolishModel,
            SetPolishEffort,
            GetPolishEffort,
            "voice",
            "polish_effort",
            polish
        );
        use crate::SetKnowledgeHarvesterModel;
        role!(
            SetKnowledgeHarvesterModel,
            SetKnowledgeHarvesterEffort,
            GetKnowledgeHarvesterEffort,
            "agent",
            "knowledge_harvester_effort",
            knowledge_harvester
        );
    }

    /// The knowledge harvester default: `agent.knowledge_harvester_model`
    /// persists and swaps the slot every session reads; a session's own pick
    /// is validated (catalog id, its effort), stored in the session store, read
    /// back, and reset to the default (dropping its effort) with `None`.
    #[tokio::test]
    async fn knowledge_harvester_default_and_session_pick() {
        use crate::{
            GetKnowledgeHarvesterModel, SessionKnowledgeHarvester, SessionKnowledgeHarvesterOf,
            SetKnowledgeHarvesterModel, SetSessionKnowledgeHarvester,
        };
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        role_effort_models(&mut a);
        let slot = a.knowledge_harvester_model.clone();
        let store = a.store.clone();
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        let agents = Agents::spawn(a);

        // The default: unset, then set (bare id canonicalises), persisted and live.
        assert!(
            agents
                .ask(GetKnowledgeHarvesterModel)
                .await
                .unwrap()
                .is_none()
        );
        let info = agents
            .ask(SetKnowledgeHarvesterModel {
                model: Some("plain".into()),
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.id, "testfx/plain");
        assert_eq!(
            slot.read().unwrap().as_ref().map(|r| r.id.as_str()),
            Some("testfx/plain")
        );
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(
            yaml.contains("  knowledge_harvester_model: testfx/plain\n"),
            "{yaml}"
        );

        // The session follows the default until it picks its own.
        let of = || SessionKnowledgeHarvesterOf { session: id };
        assert_eq!(
            agents.ask(of()).await.unwrap(),
            SessionKnowledgeHarvester::default()
        );
        let set = |m: Option<&str>, e: Option<&str>| SetSessionKnowledgeHarvester {
            session: id,
            model: m.map(str::to_owned),
            effort: e.map(str::to_owned),
        };
        let e = agents
            .ask(set(Some("testfx/think"), Some("max")))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("think accepts off|low|high"), "{e}");
        assert_eq!(
            agents.ask(of()).await.unwrap(),
            SessionKnowledgeHarvester::default()
        );

        let own = SessionKnowledgeHarvester {
            model: Some("testfx/think".into()),
            effort: Some("low".into()),
        };
        assert_eq!(
            agents.ask(set(Some("think"), Some("low"))).await.unwrap(),
            own
        );
        assert_eq!(agents.ask(of()).await.unwrap(), own);
        assert_eq!(store.session_knowledge_harvester(id).await.unwrap(), own);
        // The default changing leaves the session's own pick alone.
        agents
            .ask(SetKnowledgeHarvesterModel { model: None })
            .await
            .unwrap();
        assert_eq!(agents.ask(of()).await.unwrap(), own);

        // Reset: back to the default; the effort goes with the model.
        let reset = agents.ask(set(None, Some("low"))).await.unwrap();
        assert_eq!(reset, SessionKnowledgeHarvester::default());
        assert_eq!(
            store.session_knowledge_harvester(id).await.unwrap(),
            SessionKnowledgeHarvester::default()
        );
        // Each stored pick went out on the bus, in order; the refused one did not.
        // The bus is a `tell`; a round trip through the sink orders us after it.
        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: id,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        let changes: Vec<_> = seen
            .lock()
            .iter()
            .filter_map(|e| match e {
                AgentEvent::KnowledgeHarvesterChanged { session, harvester } if *session == id => {
                    Some(harvester.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(changes, [own.clone(), SessionKnowledgeHarvester::default()]);

        let e = agents
            .ask(SessionKnowledgeHarvesterOf {
                session: SessionId::new(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown session"), "{e}");
    }

    /// 194 R1: a role's model change persists every key before it publishes.
    /// With config.yaml unwritable, an incompatible model and the none row
    /// both reply `Err` and leave the live model, the live effort and the
    /// file as they were.
    #[tokio::test]
    async fn role_model_change_persists_before_it_publishes() {
        let (_scratch, mut a) = agents().await;
        let config = a.rt.data_dir.join("config.yaml");
        role_effort_models(&mut a);
        let live = a.role_efforts.clone();
        let slots = [
            a.title_model.clone(),
            a.vision_model.clone(),
            a.escalate_model.clone(),
            a.polish_model.clone(),
        ];
        let agents = Agents::spawn(a);
        let read_only = |on: bool| {
            let mut p = std::fs::metadata(&config).unwrap().permissions();
            p.set_readonly(on);
            std::fs::set_permissions(&config, p).unwrap();
        };
        macro_rules! role {
            ($set_model:ident, $set:ident, $slot:expr, $field:ident) => {{
                let set_model = |m: Option<&str>| $set_model {
                    model: m.map(str::to_owned),
                };
                agents.ask(set_model(Some("testfx/think"))).await.unwrap();
                agents
                    .ask(crate::$set {
                        effort: Some("high".into()),
                    })
                    .await
                    .unwrap();
                let before = std::fs::read_to_string(&config).unwrap();
                read_only(true);
                for to in [Some("testfx/plain"), None] {
                    let e = agents.ask(set_model(to)).await.unwrap_err().to_string();
                    assert!(e.contains("config.yaml: "), "{to:?}: {e}");
                    assert_eq!(live.read().$field.as_deref(), Some("high"), "{to:?}");
                    let model = $slot.read().unwrap().as_ref().map(|r| r.id.clone());
                    assert_eq!(model.as_deref(), Some("testfx/think"), "{to:?}");
                    assert_eq!(std::fs::read_to_string(&config).unwrap(), before, "{to:?}");
                }
                read_only(false);
            }};
        }
        role!(SetTitleModel, SetTitleEffort, slots[0], title);
        role!(SetVisionModel, SetVisionEffort, slots[1], vision);
        role!(SetEscalateModel, SetEscalateEffort, slots[2], escalate);
        role!(SetPolishModel, SetPolishEffort, slots[3], polish);
    }

    /// 194 D4e/D4f through the production handoff: an effort set after a
    /// session exists rides that session's next `SideCall` — supervisor →
    /// session actor → its `SideCall` handler → the wire — with no restart.
    #[tokio::test]
    async fn a_set_role_effort_reaches_an_existing_sessions_next_side_call() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let (_scratch, mut a) = agents().await;
        role_effort_models(&mut a);
        let server = MockServer::start().await;
        let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n\
                   data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                   data: [DONE]\n\n";
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
            .mount(&server)
            .await;
        a.auth.gateways.write().unwrap().insert(
            "testfx".into(),
            crate::providers::Gateway {
                base_url: format!("{}/v1/", server.uri()),
                ..Default::default()
            },
        );
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);
        agents
            .ask(SetTitleModel {
                model: Some("testfx/think".into()),
            })
            .await
            .unwrap();
        let call = || SideCall {
            session: root,
            role: crate::ModelRole::Title,
            system: "s".into(),
            user: "q".into(),
            budget: Duration::from_secs(5),
            kind: crate::cost::CallKind::Title,
        };
        agents.ask(call()).await.unwrap();
        agents
            .ask(crate::SetTitleEffort {
                effort: Some("high".into()),
            })
            .await
            .unwrap();
        agents.ask(call()).await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        let body = |i: usize| -> serde_json::Value { reqs[i].body_json().unwrap() };
        assert_eq!(reqs.len(), 2);
        assert!(body(0).get("reasoning_effort").is_none(), "{}", body(0));
        assert_eq!(body(1)["reasoning_effort"], "high", "{}", body(1));
    }

    /// 194 R1: a Cursor row offers its sibling's efforts only where the wire
    /// takes a `reasoning` parameter (the OpenAI family); a Claude row — its
    /// thinking in the id — offers none, so the picker shows no chips for it.
    #[test]
    fn cursor_rows_offer_only_efforts_the_wire_takes() {
        let cat = Catalog::load(Path::new("/nonexistent"));
        let row = |id: &str| {
            cursor_model_info(
                &cat,
                cursor::Model {
                    id: id.into(),
                    name: id.into(),
                    max_mode: false,
                },
                "cursor",
            )
        };
        let sibling = |id: &str| cat.closest(&format!("cursor/{id}")).unwrap().efforts();
        let gpt = row("gpt-5.4-mini-low");
        assert!(!gpt.efforts.is_empty(), "{gpt:?}");
        assert_eq!(gpt.efforts, sibling("gpt-5.4-mini-low"));
        let claude = row("claude-4.6-sonnet-medium-thinking");
        assert!(!sibling("claude-4.6-sonnet-medium-thinking").is_empty());
        assert!(claude.reasoning && claude.context > 0, "{claude:?}");
        assert!(
            claude.efforts.is_empty() && claude.budget_min.is_none(),
            "{claude:?}"
        );
    }

    /// 194: configs written before the role efforts load with them unset; the
    /// keys read back beside their models.
    #[test]
    fn role_effort_keys_load_old_and_new_configs() {
        let old: AgentConfig =
            serde_yaml::from_str("title_model: a/t\nvision_model: a/v\n").unwrap();
        assert_eq!(
            (old.title_effort, old.vision_effort, old.escalate_effort),
            (None, None, None)
        );
        let new: AgentConfig = serde_yaml::from_str(
            "title_effort: low\nvision_effort: \"8000\"\nescalate_effort: high\n",
        )
        .unwrap();
        assert_eq!(new.title_effort.as_deref(), Some("low"));
        assert_eq!(new.vision_effort.as_deref(), Some("8000"));
        assert_eq!(new.escalate_effort.as_deref(), Some("high"));
        #[cfg(not(target_os = "ios"))]
        {
            let v: voice::VoiceConfig = serde_yaml::from_str("polish_model: a/p\n").unwrap();
            assert_eq!(v.polish_effort, None);
            let v: voice::VoiceConfig = serde_yaml::from_str("polish_effort: low\n").unwrap();
            assert_eq!(v.polish_effort.as_deref(), Some("low"));
        }
    }

    /// 153 §9.1: an agent prompt is never polished — no model call, no session
    /// lookup, `refused: "agent prompt"`; a human destination with no session
    /// and no desk fails closed with `refused: "no session"`.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn polish_refuses_agent_prompt() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let r = agents
            .ask(Polish {
                text: "hello there".into(),
                destination: voice::Destination::AgentPrompt,
                session: None,
            })
            .await
            .unwrap();
        assert_eq!(
            r,
            PolishReply {
                refused: Some("agent prompt".into()),
                ..PolishReply::default()
            }
        );
        let r = agents
            .ask(Polish {
                text: "hello there".into(),
                destination: voice::Destination::Document,
                session: None,
            })
            .await
            .unwrap();
        assert_eq!(r.refused.as_deref(), Some("no session"));
        assert!(r.text.is_none());
    }

    /// 204: with `voice.polish_enabled: false` a human destination is refused `polish off`
    /// before any target lookup or model call (no `model`, `ms` 0); the switch persists to
    /// config.yaml and turning it back on restores the chain. Old configs default to on.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn polish_switch_off_never_calls_a_model() {
        let v: voice::VoiceConfig = serde_yaml::from_str("polish_model: a/p\n").unwrap();
        assert!(v.polish_enabled);
        assert!(voice::VoiceConfig::default().polish_enabled);
        let (_scratch, a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);
        assert!(agents.ask(crate::GetPolishEnabled).await.unwrap());
        agents
            .ask(crate::SetPolishEnabled { enabled: false })
            .await
            .unwrap();
        assert!(!agents.ask(crate::GetPolishEnabled).await.unwrap());
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        let back: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(
            back["voice"]["polish_enabled"],
            serde_yaml::Value::Bool(false)
        );
        let polish = || Polish {
            text: "hello there".into(),
            destination: voice::Destination::Document,
            session: None,
        };
        let r = agents.ask(polish()).await.unwrap();
        assert_eq!(
            r,
            PolishReply {
                refused: Some("polish off".into()),
                ..PolishReply::default()
            }
        );
        agents
            .ask(crate::SetPolishEnabled { enabled: true })
            .await
            .unwrap();
        let r = agents.ask(polish()).await.unwrap();
        assert_eq!(r.refused.as_deref(), Some("no session"));
    }

    /// 137F R1-17: a session's model pick and `SetTitleModel` reach the
    /// endless compactor of an attached session, no re-attach.
    #[tokio::test]
    async fn model_and_title_picks_reach_the_compactor() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.set_model(SetModel {
            session: Some(root),
            model: "testvis/eyes".into(),
            manual: true,
        })
        .await
        .unwrap();
        assert_eq!(a.endless.memory(root).await.unwrap().model, "testvis/eyes");
        let agents = Agents::spawn(a);
        agents
            .ask(SetTitleModel {
                model: Some("testvis/blind".into()),
            })
            .await
            .unwrap();
        let m = agents
            .ask(SessionMemoryQuery { session: root })
            .await
            .unwrap();
        assert_eq!(
            m.model, "testvis/blind",
            "the title model outranks the session's"
        );
        agents.ask(SetTitleModel { model: None }).await.unwrap();
        let m = agents
            .ask(SessionMemoryQuery { session: root })
            .await
            .unwrap();
        assert_eq!(m.model, "testvis/eyes");
    }

    /// 148 R1: a pick with a session switches that session alone, manual or
    /// not — `default_model`, `agent.model` in config.yaml and
    /// `DefaultModelChanged` stay put. Only a manual pick with no session (the
    /// Settings path) sets the default; a programmatic one with no session
    /// resolves and nothing else. A new session without a model of its own
    /// starts on the default; one opened with `CreateSessionOptions.model`
    /// (a meeting, a draft pick) leaves it alone.
    #[tokio::test]
    async fn only_a_settings_pick_becomes_the_default() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        let yaml = dir.join("config.yaml");
        let at_start = a.default_model.clone();
        let programmatic = |session, model: &str| SetModel {
            session,
            model: model.into(),
            manual: false,
        };

        // No session, not manual: resolves and nothing else.
        let info = a.set_model(programmatic(None, "blind")).await.unwrap();
        assert_eq!(info.id, "testvis/blind");
        assert_eq!(a.default_model, at_start);
        assert!(!yaml.exists());

        // A schedule's `model:` on its own session.
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.set_model(programmatic(Some(root), "testvis/blind"))
            .await
            .unwrap();
        let row = a.store.session(root).await.unwrap().unwrap();
        assert_eq!(row.model, "testvis/blind");
        assert_eq!(a.default_model, at_start);
        assert!(!yaml.exists());

        // (a) The in-chat picker: the session moves, the default does not.
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        a.set_model(SetModel {
            session: Some(root),
            model: "testvis/eyes".into(),
            manual: true,
        })
        .await
        .unwrap();
        let row = a.store.session(root).await.unwrap().unwrap();
        assert_eq!(row.model, "testvis/eyes");
        assert_eq!(a.default_model, at_start);
        assert!(!yaml.exists());
        // The bus is a `tell`; a round trip through the sink orders us after it.
        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: root,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        assert!(
            !seen
                .lock()
                .iter()
                .any(|e| matches!(e, AgentEvent::DefaultModelChanged { .. })),
            "{:?}",
            seen.lock()
        );

        // (b) Settings: no session, manual — the default, config.yaml, the event.
        a.set_model(SetModel {
            session: None,
            model: "testvis/eyes".into(),
            manual: true,
        })
        .await
        .unwrap();
        assert_eq!(a.default_model, "testvis/eyes");
        let written = std::fs::read_to_string(&yaml).unwrap();
        assert!(written.contains("  model: testvis/eyes\n"), "{written}");
        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: root,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        assert!(
            seen.lock().iter().any(|e| matches!(
                e,
                AgentEvent::DefaultModelChanged { model } if model == "testvis/eyes"
            )),
            "{:?}",
            seen.lock()
        );

        // New sessions: the default, unless the create names a model (a meeting);
        // that one never writes the default back.
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let plain = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        let row = store.session(plain.session).await.unwrap().unwrap();
        assert_eq!(row.model, "testvis/eyes");
        let meeting = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    model: Some("testvis/blind".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let row = store.session(meeting.session).await.unwrap().unwrap();
        assert_eq!(row.model, "testvis/blind");
        assert_eq!(agents.ask(GetDefaultModel).await.unwrap(), "testvis/eyes");
        let written = std::fs::read_to_string(&yaml).unwrap();
        assert!(written.contains("  model: testvis/eyes\n"), "{written}");
    }

    /// 148 R1: an effort pick with a session changes that session's row
    /// alone, manual or not; only a manual change with no session (Settings)
    /// sets `default_effort`, `agent.effort` in config.yaml and announces
    /// `DefaultEffortChanged`. A new session starts on the default.
    #[tokio::test]
    async fn only_a_settings_effort_becomes_the_default() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        let yaml = dir.join("config.yaml");
        assert_eq!(a.default_effort, None);
        let programmatic = |session, effort: &str| SetEffort {
            session,
            effort: Some(effort.into()),
            manual: false,
        };

        // No session, not manual: validates and nothing else.
        a.set_effort(programmatic(None, "low")).await.unwrap();
        assert_eq!(a.default_effort, None);
        assert!(!yaml.exists());

        // A bot's or schedule's effort on its own session.
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        a.set_effort(programmatic(Some(root), "low")).await.unwrap();
        let row = a.store.session(root).await.unwrap().unwrap();
        assert_eq!(row.effort.as_deref(), Some("low"));
        assert_eq!(a.default_effort, None);
        assert!(!yaml.exists());

        // (a) The in-chat picker: the session moves, the default does not.
        a.set_effort(SetEffort {
            session: Some(root),
            effort: Some("medium".into()),
            manual: true,
        })
        .await
        .unwrap();
        let row = a.store.session(root).await.unwrap().unwrap();
        assert_eq!(row.effort.as_deref(), Some("medium"));
        assert_eq!(a.default_effort, None);
        assert!(!yaml.exists());

        // (b) Settings: no session, manual — the default, config.yaml, the event.
        a.set_effort(SetEffort {
            session: None,
            effort: Some("high".into()),
            manual: true,
        })
        .await
        .unwrap();
        let row = a.store.session(root).await.unwrap().unwrap();
        assert_eq!(row.effort.as_deref(), Some("medium"));
        assert_eq!(a.default_effort.as_deref(), Some("high"));
        let written = std::fs::read_to_string(&yaml).unwrap();
        assert!(written.contains("  effort: \"high\"\n"), "{written}");
        // The bus is a `tell`; a round trip through the sink orders us after it.
        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: root,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        let defaults: Vec<_> = seen
            .lock()
            .iter()
            .filter_map(|e| match e {
                AgentEvent::DefaultEffortChanged { effort } => Some(effort.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(defaults, vec![Some("high".to_owned())], "{:?}", seen.lock());

        // New sessions start on the default.
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let plain = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        let row = store.session(plain.session).await.unwrap().unwrap();
        assert_eq!(row.effort.as_deref(), Some("high"));
        assert_eq!(
            agents.ask(GetDefaultEffort).await.unwrap(),
            Some("high".to_owned())
        );
    }

    /// 148 E2: a native child of a desk starts on the desk agent's configured
    /// model ([`SetDeskModel`]) unless the spawn names one; a desk without a
    /// model, and any non-desk parent, fall through to `agent.subagents.model`
    /// and then the default.
    #[tokio::test]
    async fn a_desk_child_starts_on_the_desk_agents_model() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        let default = a.default_model.clone();
        async fn child_of(a: &mut Agents, parent: SessionId, pick: Option<&str>) -> String {
            let child = SessionId::new();
            a.session(Some(child), Some((parent, "kid")), None, (pick, None))
                .await
                .unwrap();
            a.store.session(child).await.unwrap().unwrap().model
        }

        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.desk_models.insert(desk, Some("testvis/eyes".into()));
        assert_eq!(child_of(&mut a, desk, None).await, "testvis/eyes");
        // An explicit pick wins.
        assert_eq!(
            child_of(&mut a, desk, Some("testvis/blind")).await,
            "testvis/blind"
        );

        // A desk without a model: the subagent default, then the default.
        let (bare, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.desk_models.insert(bare, None);
        assert_eq!(child_of(&mut a, bare, None).await, default);
        let blind = a.catalog.resolve("testvis/blind", &*a.configured).unwrap();
        *a.subagent_model.write().unwrap_or_else(|p| p.into_inner()) = Some(blind);
        assert_eq!(child_of(&mut a, bare, None).await, "testvis/blind");
        // A non-desk parent never sees a desk model.
        let (plain, _) = a.session(None, None, None, (None, None)).await.unwrap();
        assert_eq!(child_of(&mut a, plain, None).await, "testvis/blind");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 194: `testvis/think` takes `off|low|high`, `testvis/blind` no effort.
    fn effort_catalog(dir: &Path) -> Catalog {
        let model = |id: &str, efforts: bool| {
            let mut m = serde_json::json!({
                "id": id, "name": id,
                "limit": { "context": 100_000, "output": 4_096 }
            });
            if efforts {
                m["reasoning_options"] =
                    serde_json::json!([{ "type": "effort", "values": ["low", "high"] }]);
            }
            m
        };
        let user = serde_json::json!({
            "testvis": {
                "id": "testvis", "name": "Test",
                "models": { "think": model("think", true), "blind": model("blind", false) }
            }
        });
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        Catalog::load(dir)
    }

    /// `ask` → the effort stored on a new native child of the parent (test-only spawn
    /// through the live actor, as `spawn_subagent` without `model`/`effort`).
    #[derive(Clone, Copy, Debug)]
    struct SpawnKid(SessionId);

    impl Message<SpawnKid> for Agents {
        type Reply = Option<String>;

        async fn handle(
            &mut self,
            m: SpawnKid,
            _: &mut Context<Self, Self::Reply>,
        ) -> Option<String> {
            let kid = SessionId::new();
            self.session(Some(kid), Some((m.0, "kid")), None, (None, None))
                .await
                .unwrap();
            self.store.session(kid).await.unwrap().unwrap().effort
        }
    }

    /// The effort stored on `id`'s row.
    async fn row_effort_of(store: &Store, id: SessionId) -> Option<String> {
        store.session(id).await.unwrap().unwrap().effort
    }

    /// A new root through the live actor.
    async fn new_root(agents: &ActorRef<Agents>) -> SessionId {
        agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session
    }

    /// 194 row 3: `SetSubagentEffort` is checked against the effective subagent model
    /// (D4b), persisted to `agent.subagents.effort` (D4g), and live for the next spawn
    /// and the system prompt (D4e/f/h); a subagent model that does not take it drops it
    /// (D4c) and "Same as new sessions" clears it (D4d).
    #[tokio::test]
    async fn subagent_effort_is_live_validated_and_persisted() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(effort_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        a.default_model = "testvis/think".into();
        let store = a.store.clone();
        let yaml = dir.join("config.yaml");
        let agents = Agents::spawn(a);
        let set = |e: &str| SetSubagentEffort {
            effort: Some(e.into()),
        };
        let written = || {
            agent_section(&std::fs::read_to_string(&yaml).unwrap())
                .subagents
                .effort
        };
        let model = |m: Option<&str>| SetSubagentModel {
            model: m.map(Into::into),
        };

        // D4b: no subagent model, so the default for new sessions decides.
        let err = agents.ask(set("bogus")).await.unwrap_err().to_string();
        assert_eq!(err, "think accepts off|low|high");
        assert!(agents.ask(set("max")).await.is_err());
        assert!(!yaml.exists(), "a refused effort writes nothing");
        assert_eq!(
            agents.ask(set("low")).await.unwrap().as_deref(),
            Some("low")
        );
        assert_eq!(
            agents.ask(GetSubagentEffort).await.unwrap().as_deref(),
            Some("low")
        );
        assert_eq!(written().as_deref(), Some("low"));

        // D4e/f: the next spawn without an effort starts on the live value.
        let root = new_root(&agents).await;
        assert_eq!(
            row_effort_of(&store, root).await,
            None,
            "a root keeps agent.effort"
        );
        assert_eq!(
            agents.ask(SpawnKid(root)).await.unwrap().as_deref(),
            Some("low")
        );
        agents.ask(set("high")).await.unwrap();
        assert_eq!(
            agents.ask(SpawnKid(root)).await.unwrap().as_deref(),
            Some("high")
        );
        // D4h: the system prompt names it.
        let prompt = agents.ask(ShowPrompt { session: None }).await.unwrap();
        assert!(
            prompt.contains("\nSubagent default effort: high ("),
            "{prompt}"
        );

        // D4c: a subagent model without efforts drops it, then decides D4b.
        agents.ask(model(Some("testvis/blind"))).await.unwrap();
        assert_eq!(agents.ask(GetSubagentEffort).await.unwrap(), None);
        assert_eq!(written(), None);
        let err = agents.ask(set("low")).await.unwrap_err().to_string();
        assert!(err.contains("no reasoning effort"), "{err}");

        // A model that takes it keeps it; D4d: "Same as new sessions" clears it.
        agents.ask(model(Some("testvis/think"))).await.unwrap();
        agents.ask(set("high")).await.unwrap();
        agents.ask(model(Some("testvis/think"))).await.unwrap();
        assert_eq!(
            agents.ask(GetSubagentEffort).await.unwrap().as_deref(),
            Some("high")
        );
        let prompt = agents.ask(ShowPrompt { session: None }).await.unwrap();
        assert!(
            prompt.contains("\nSubagent default model: testvis/think, effort high ("),
            "{prompt}"
        );
        agents.ask(model(None)).await.unwrap();
        assert_eq!(agents.ask(GetSubagentEffort).await.unwrap(), None);
        assert_eq!(written(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 194 rows 4–5: `SetDeskModel`'s effort puts the desk row on it and is the first
    /// fallback of the desk's native children (before the subagent effort); one the
    /// desk's model does not take is dropped; clearing it puts the desk back on
    /// `agent.effort`; a desk whose agent never set one keeps its own `/effort`.
    #[tokio::test]
    async fn a_desk_and_its_children_start_on_the_agents_effort() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(effort_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        a.default_model = "testvis/think".into();
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        agents
            .ask(SetSubagentEffort {
                effort: Some("low".into()),
            })
            .await
            .unwrap();
        let desk = new_root(&agents).await;
        let set = |model: Option<&str>, effort: Option<&str>| SetDeskModel {
            session: desk,
            model: model.map(Into::into),
            effort: effort.map(Into::into),
        };

        // An agent without an effort leaves the desk's own pick alone.
        agents
            .ask(SetEffort {
                session: Some(desk),
                effort: Some("low".into()),
                manual: true,
            })
            .await
            .unwrap();
        agents.ask(set(None, None)).await.unwrap();
        assert_eq!(row_effort_of(&store, desk).await.as_deref(), Some("low"));

        // The agent's effort: on the desk now, and its children's before the subagent one.
        agents.ask(set(None, Some("high"))).await.unwrap();
        assert_eq!(row_effort_of(&store, desk).await.as_deref(), Some("high"));
        assert_eq!(
            agents.ask(SpawnKid(desk)).await.unwrap().as_deref(),
            Some("high")
        );

        // Cleared: the desk is back on agent.effort (unset), children on the subagent one.
        agents.ask(set(None, None)).await.unwrap();
        assert_eq!(row_effort_of(&store, desk).await, None);
        assert_eq!(
            agents.ask(SpawnKid(desk)).await.unwrap().as_deref(),
            Some("low")
        );

        // A desk model without efforts drops a configured one (and F6 the children's).
        agents.ask(set(None, Some("high"))).await.unwrap();
        agents
            .ask(set(Some("testvis/blind"), Some("high")))
            .await
            .unwrap();
        assert_eq!(row_effort_of(&store, desk).await, None);
        assert_eq!(agents.ask(SpawnKid(desk)).await.unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 194 row 6: `SetAdvisorDefaults.model` resolves and persists `advisor.model`,
    /// updates the live defaults `Info.advisor` carries, and owns its effort: D4b
    /// against it (the word alone with no model), D4c drop, D4d clear. R1: under
    /// the registry lock, as the setter tells the global `Advisors` (an advisor rig's).
    #[test]
    fn the_advisor_default_model_is_persisted_live_and_owns_its_effort() {
        crate::with_test_registry(async {
            use crate::{GetAdvisorDefaults, SetAdvisorDefaults};
            let (_scratch, mut a) = agents().await;
            let dir = a.rt.data_dir.clone();
            a.catalog = Arc::new(effort_catalog(&dir));
            a.configured = Arc::new(|ns: &str| ns == "testvis");
            let yaml = dir.join("config.yaml");
            let agents = Agents::spawn(a);
            let model = |m: Option<&str>| SetAdvisorDefaults {
                model: Some(m.map(Into::into)),
                ..SetAdvisorDefaults::default()
            };
            let effort = |e: &str| SetAdvisorDefaults {
                effort: Some(Some(e.into())),
                ..SetAdvisorDefaults::default()
            };
            let written = |key: &str| {
                let v: serde_yaml::Value =
                    serde_yaml::from_str(&std::fs::read_to_string(&yaml).unwrap()).unwrap();
                v["advisor"][key].clone()
            };

            // No model: only the word is checked.
            assert!(agents.ask(effort("bogus")).await.is_err());
            agents.ask(effort("high")).await.unwrap();
            // Resolved (a bare id canonicalises), persisted and live; `think` takes `high`.
            let d = agents.ask(model(Some("think"))).await.unwrap();
            assert_eq!(
                (d.model.as_deref(), d.effort.as_deref()),
                (Some("testvis/think"), Some("high"))
            );
            assert_eq!(agents.ask(GetAdvisorDefaults).await.unwrap(), d);
            assert_eq!(written("model").as_str(), Some("testvis/think"));
            assert!(
                agents.ask(model(Some("nope/none"))).await.is_err(),
                "un-keyed"
            );
            // D4b against the model.
            let err = agents.ask(effort("max")).await.unwrap_err().to_string();
            assert_eq!(err, "think accepts off|low|high");
            // D4c: a model without efforts drops it.
            let d = agents.ask(model(Some("testvis/blind"))).await.unwrap();
            assert_eq!(
                (d.model.as_deref(), d.effort),
                (Some("testvis/blind"), None)
            );
            assert!(written("effort").is_null());
            // D4d: `None` clears both.
            agents.ask(model(Some("testvis/think"))).await.unwrap();
            agents.ask(effort("low")).await.unwrap();
            let d = agents.ask(model(None)).await.unwrap();
            assert_eq!((d.model, d.effort), (None, None));
            assert!(written("model").is_null() && written("effort").is_null());
            assert_eq!(agents.ask(GetAdvisorDefaults).await.unwrap().model, None);
            std::fs::remove_dir_all(&dir).unwrap();
        });
    }

    /// 194 R1, persist before publish: with config.yaml unwritable, the subagent
    /// effort setter, a subagent model change that would drop it, and the advisor
    /// default model (dropping its effort) and effort each return `Err` and leave
    /// both the live and the on-disk value as they were. Under the registry lock
    /// (the advisor setter tells the global `Advisors`).
    #[test]
    fn a_failed_config_write_changes_no_effort_setting() {
        crate::with_test_registry(async {
            use crate::{GetAdvisorDefaults, SetAdvisorDefaults};
            use std::os::unix::fs::PermissionsExt;
            let (_scratch, mut a) = agents().await;
            let dir = a.rt.data_dir.clone();
            a.catalog = Arc::new(effort_catalog(&dir));
            a.configured = Arc::new(|ns: &str| ns == "testvis");
            a.default_model = "testvis/think".into();
            let yaml = dir.join("config.yaml");
            let agents = Agents::spawn(a);
            let advisor = |model: Option<&str>, effort: Option<&str>| SetAdvisorDefaults {
                model: model.map(|m| Some(m.into())),
                effort: effort.map(|e| Some(e.into())),
                ..SetAdvisorDefaults::default()
            };
            let effort = |e: &str| SetSubagentEffort {
                effort: Some(e.into()),
            };
            agents.ask(effort("low")).await.unwrap();
            agents
                .ask(advisor(Some("testvis/think"), None))
                .await
                .unwrap();
            agents.ask(advisor(None, Some("low"))).await.unwrap();
            let before = std::fs::read_to_string(&yaml).unwrap();
            let mode =
                |m| std::fs::set_permissions(&yaml, std::fs::Permissions::from_mode(m)).unwrap();
            mode(0o444);

            let err = agents.ask(effort("high")).await.unwrap_err().to_string();
            assert!(err.contains("config.yaml"), "{err}");
            // `blind` takes no effort: the drop is refused before the model moves.
            let blind = SetSubagentModel {
                model: Some("testvis/blind".into()),
            };
            assert!(agents.ask(blind).await.is_err());
            assert!(agents.ask(SetSubagentModel { model: None }).await.is_err());
            assert!(
                agents
                    .ask(advisor(Some("testvis/blind"), None))
                    .await
                    .is_err()
            );
            assert!(agents.ask(advisor(None, Some("high"))).await.is_err());
            mode(0o644);

            assert_eq!(
                agents.ask(GetSubagentEffort).await.unwrap().as_deref(),
                Some("low")
            );
            assert!(agents.ask(GetSubagentModel).await.unwrap().is_none());
            let d = agents.ask(GetAdvisorDefaults).await.unwrap();
            assert_eq!(
                (d.model.as_deref(), d.effort.as_deref()),
                (Some("testvis/think"), Some("low"))
            );
            assert_eq!(std::fs::read_to_string(&yaml).unwrap(), before);
            std::fs::remove_dir_all(&dir).unwrap();
        });
    }

    /// `ask` → the desk sessions with a model entry (test-only inspection).
    #[derive(Clone, Copy, Debug)]
    struct DeskModelKeys;

    impl Message<DeskModelKeys> for Agents {
        type Reply = Vec<SessionId>;

        async fn handle(
            &mut self,
            _: DeskModelKeys,
            _: &mut Context<Self, Self::Reply>,
        ) -> Vec<SessionId> {
            self.desk_models.keys().copied().collect()
        }
    }

    /// 148 R1 F5: a desk's model entry leaves with the desk — on a put-away
    /// (`MarkDesk { agent: None }`) and on `DeleteSession`.
    #[tokio::test]
    async fn desk_models_leave_with_the_desk() {
        let (_scratch, a) = agents().await;
        let dir = a.rt.data_dir.clone();
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(dir.join("agents/ops.md"), "Ops.").unwrap();
        let agents = Agents::spawn(a);
        let open = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                let s = agents
                    .ask(CreateSession {
                        options: CreateSessionOptions::default(),
                        peer: None,
                    })
                    .await
                    .unwrap()
                    .session;
                agents
                    .ask(MarkDesk {
                        session: s,
                        agent: Some("ops".into()),
                    })
                    .await
                    .unwrap();
                agents
                    .ask(SetDeskModel {
                        session: s,
                        model: Some("x/y".into()),
                        effort: None,
                    })
                    .await
                    .unwrap();
                s
            }
        };
        let put_away = open(&agents).await;
        agents
            .ask(MarkDesk {
                session: put_away,
                agent: None,
            })
            .await
            .unwrap();
        let deleted = open(&agents).await;
        agents
            .ask(DeleteSession { session: deleted })
            .await
            .unwrap();
        let kept = open(&agents).await;
        assert_eq!(agents.ask(DeskModelKeys).await.unwrap(), vec![kept]);
        std::fs::remove_dir_all(&dir).unwrap();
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

    /// 148 R1 F6: a new session with its own model inherits the default
    /// effort only when that model takes it; a model without reasoning
    /// options drops it (its own default applies), an unknown pass-through
    /// id keeps it, and an explicit effort pick is never second-guessed here.
    #[tokio::test]
    async fn an_inherited_default_effort_the_model_rejects_is_dropped() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(vision_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        a.default_effort = Some("high".into());
        async fn row_effort(a: &Agents, id: SessionId) -> Option<String> {
            a.store.session(id).await.unwrap().unwrap().effort
        }
        // `blind` takes no effort: the inherited default is dropped.
        let (blind, _) = a
            .session(None, None, None, (Some("testvis/blind"), None))
            .await
            .unwrap();
        assert_eq!(row_effort(&a, blind).await, None);
        // A pass-through id cannot be checked: the default is kept.
        let (raw, _) = a
            .session(None, None, None, (Some("nowhere/model"), None))
            .await
            .unwrap();
        assert_eq!(row_effort(&a, raw).await.as_deref(), Some("high"));
        // An explicit pick is the caller's (validated upstream).
        let (picked, _) = a
            .session(None, None, None, (Some("testvis/blind"), Some("low")))
            .await
            .unwrap();
        assert_eq!(row_effort(&a, picked).await.as_deref(), Some("low"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The `agent:` section of a written config.yaml, as the engine would load it.
    fn agent_section(yaml: &str) -> AgentConfig {
        let file: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        serde_yaml::from_value(file["agent"].clone()).unwrap()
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

    /// 52 §3.1: a wrongly typed `agent.vision_model` is a startup error that
    /// names the section, never a silent reset of `agent.model` and friends
    /// to defaults; an absent section still means defaults.
    #[tokio::test]
    async fn malformed_agent_section_is_reported_not_defaulted() {
        use figment::providers::{Format, Yaml};
        let dir = std::env::temp_dir();
        let rt = |yaml: &str| {
            Runtime::new(
                figment::Figment::new().merge(Yaml::string(yaml)),
                dir.clone(),
            )
        };
        let cfg = agent_config(&rt("agent:\n  model: x/y\n  vision_model: x/eyes\n")).unwrap();
        assert_eq!(cfg.model, "x/y");
        assert_eq!(cfg.vision_model.as_deref(), Some("x/eyes"));
        let e = agent_config(&rt("agent:\n  model: x/y\n  vision_model: [1, 2]\n"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("[agent] config section"), "{e}");
        assert!(
            agent_config(&rt("rpc:\n  listen: 127.0.0.1:1\n"))
                .unwrap()
                .vision_model
                .is_none()
        );
    }

    /// 50 §2.1: a session created here is mirrored into the policy with its
    /// persisted root/parent links, and a restart's `load_topology` rebuilds
    /// the same view root-first, so a lazily resumed child inherits its
    /// ancestor's opt-out instead of routing as an unknown root.
    #[tokio::test]
    async fn topology_is_mirrored_and_reloaded_root_first() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        assert_eq!(a.communication.0.read().root_of(child).unwrap(), root);
        assert!(a.communication.0.write().route(root, child).is_ok());

        // A fresh policy over the same store: what `start` would build.
        let fresh = SharedPolicy::new(Policy::new(true, "config"));
        load_topology(&a.store, &fresh).await;
        assert_eq!(fresh.0.read().root_of(child).unwrap(), root);
        fresh.0.write().set_session(root, false).unwrap();
        assert!(matches!(
            fresh.0.write().route(child, root),
            Err(PolicyError::Disabled { .. })
        ));
    }

    /// 50 §2.3, §5.1: another root's session is not addressable from an
    /// isolated tree and the refusal does not disclose that it exists; a
    /// guessed UUID with no row fails the same way and creates nothing.
    #[tokio::test]
    async fn cross_root_and_unknown_addresses_are_one_answer() {
        let (_scratch, mut a) = agents_with(true).await;
        let (me, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (other, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let rev = a.store.context_revision(other).await.unwrap();
        assert!(
            a.store
                .set_title_at_revision(
                    other,
                    "Merge design 62",
                    &["rust".into(), "merge".into()],
                    &rev
                )
                .await
                .unwrap()
        );
        let e = a.communication.0.write().route(me, other).unwrap_err();
        assert_eq!(
            a.route_error(me, other, e),
            format!("unknown peer `session:{other}`")
        );
        let ghost = SessionId::new();
        assert_eq!(
            a.resolve(me, &format!("session:{ghost}"))
                .await
                .err()
                .unwrap(),
            format!("unknown peer `session:{ghost}`")
        );
        assert!(a.store.session(ghost).await.unwrap().is_none());
        // Both roots `owner`: the route opens and the directory shows it as `Root`.
        a.store.set_project(other, Some("theuth")).await.unwrap();
        let other_child = SessionId::new();
        a.store
            .create_session(other_child, "m", Some(other), Some("builder"), None)
            .await
            .unwrap();
        a.store
            .set_acp(other_child, "claude", None, &[])
            .await
            .unwrap();
        a.store
            .set_title(other_child, "Build subagent brief")
            .await
            .unwrap();
        for r in [me, other] {
            a.store
                .set_root_scope(r, PeerScope::Owner, None)
                .await
                .unwrap();
            a.communication
                .0
                .write()
                .set_scope(r, PeerScope::Owner, None)
                .unwrap();
        }
        let rows = a.directory(me).await.unwrap();
        assert_eq!(rows.len(), 2);
        let root_row = rows
            .iter()
            .find(|r| r.address == format!("session:{other}"))
            .expect("other root");
        assert_eq!(root_row.relationship, PeerRelationship::Root);
        assert_eq!(root_row.state, PeerState::Idle);
        // R1 & R2: cross-tree root carries its title and project, plus tags and activity.
        assert_eq!(root_row.title.as_deref(), Some("Merge design 62"));
        assert_eq!(root_row.project.as_deref(), Some("theuth"));
        assert_eq!(root_row.parent, None);
        assert_eq!(root_row.root, None);
        assert_eq!(root_row.tags, ["rust", "merge"]);
        let act = root_row.activity.as_ref().expect("activity");
        assert_eq!(act.state, PeerLiveState::Idle);
        assert_eq!(
            (act.jobs, act.ptys, act.children, act.working_children),
            (0, 0, 0, 0)
        );

        // R4: cross-tree child carries parent, root, title, and its real name (not short id).
        let child_row = rows
            .iter()
            .find(|r| r.address == format!("session:{other_child}"))
            .expect("other child");
        assert_eq!(child_row.relationship, PeerRelationship::Root);
        assert_eq!(child_row.name, "builder");
        assert_eq!(child_row.title.as_deref(), Some("Build subagent brief"));
        assert_eq!(
            child_row.parent.as_deref(),
            Some(format!("session:{other}").as_str())
        );
        assert_eq!(
            child_row.root.as_deref(),
            Some(format!("session:{other}").as_str())
        );
    }

    /// 62 §0.8: a fan-out resolves every address first; each answer is the
    /// canonical address a receipt carries (a child by name, `parent`, a
    /// remote alias) or the same refusal a single send would get, in order.
    #[tokio::test]
    async fn resolve_all_is_canonical_and_ordered() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        let ghost = SessionId::new();
        let to = [
            "kid".to_owned(),
            format!("session:{ghost}"),
            "peer:lab".to_owned(),
        ];
        assert_eq!(
            a.resolve_all(root, &to).await,
            vec![
                Ok(format!("session:{child}")),
                Err(format!("unknown peer `session:{ghost}`")),
                Ok("peer:lab".to_owned()),
            ]
        );
        assert_eq!(
            a.resolve_all(child, &["parent".to_owned()]).await,
            vec![Ok(format!("session:{root}"))]
        );
    }

    /// 62 §0.7: within the caller's own tree a row carries the session title
    /// and its activity; a cold child reads `stored`.
    #[tokio::test]
    async fn same_tree_rows_carry_title_and_activity() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_title(root, "deploy checklist").await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        let rows = a.directory(child).await.unwrap();
        let parent = rows
            .iter()
            .find(|r| r.relationship == PeerRelationship::Parent)
            .unwrap();
        assert_eq!(parent.title.as_deref(), Some("deploy checklist"));
        assert_eq!(parent.activity.as_ref().unwrap().state, PeerLiveState::Idle);

        // A stored-only sibling: no actor, so `stored` regardless of last stop.
        let cold = SessionId::new();
        a.store
            .create_session(cold, "m", Some(root), Some("cold"), None)
            .await
            .unwrap();
        let rows = a.directory(child).await.unwrap();
        let cold_row = rows
            .iter()
            .find(|r| r.address == format!("session:{cold}"))
            .unwrap();
        assert_eq!(cold_row.relationship, PeerRelationship::Sibling);
        assert_eq!(cold_row.state, PeerState::Stored);
        assert_eq!(
            cold_row.activity.as_ref().unwrap().state,
            PeerLiveState::Stored
        );
    }

    /// 62 §3.4: `active_only` drops an idle jobless row and keeps one with a
    /// running PTY; the default order is working first, then `last_active`
    /// desc, remotes (no activity) last.
    #[test]
    fn arrange_orders_working_first_and_filters_active_only() {
        let row = |address: &str, activity: Option<PeerActivity>| PeerInfo {
            address: address.into(),
            name: address.into(),
            kind: PeerKind::Native,
            relationship: PeerRelationship::Root,
            state: PeerState::Idle,
            send: true,
            reply: true,
            stream: false,
            activity,
            title: None,
            tags: Vec::new(),
            engine: None,
            reachable: None,
            project: None,
            parent: None,
            root: None,
        };
        let act = |state: PeerLiveState, ptys: u16, secs_ago: i64| PeerActivity {
            state,
            last_active: Some(Utc::now() - chrono::Duration::seconds(secs_ago)),
            turn_secs: None,
            jobs: 0,
            ptys,
            children: 0,
            working_children: 0,
            stalled_secs: None,
            activity: crate::SessionActivityState::default(),
            waiting_on: Vec::new(),
        };
        let mut rows = vec![
            row("peer:lab", None),
            row("idle-old", Some(act(PeerLiveState::Idle, 0, 600))),
            row("pty", Some(act(PeerLiveState::Idle, 1, 300))),
            row("idle-new", Some(act(PeerLiveState::Idle, 0, 10))),
            row("running", Some(act(PeerLiveState::Running, 0, 900))),
            row(
                "orchestrator-working-child",
                Some(PeerActivity {
                    children: 1,
                    working_children: 1,
                    ..act(PeerLiveState::Idle, 0, 500)
                }),
            ),
            row(
                "orchestrator-idle-child",
                Some(PeerActivity {
                    children: 1,
                    working_children: 0,
                    ..act(PeerLiveState::Idle, 0, 5)
                }),
            ),
        ];
        arrange(&mut rows, false, false);
        let order: Vec<&str> = rows.iter().map(|r| r.address.as_str()).collect();
        assert_eq!(
            order,
            [
                "pty",
                "orchestrator-working-child",
                "running",
                "orchestrator-idle-child",
                "idle-new",
                "idle-old",
                "peer:lab"
            ]
        );
        arrange(&mut rows, true, false);
        let order: Vec<&str> = rows.iter().map(|r| r.address.as_str()).collect();
        assert_eq!(order, ["pty", "orchestrator-working-child", "running"]);

        // 183 F6 (review 1): the own tree first, then contacts with at most 8 export rows
        // each (the contact's row names the call that lists the rest), then the rest;
        // active_only keeps contacts; `kind: contact` lists every row.
        let contact = |address: &str| PeerInfo {
            kind: PeerKind::A2a,
            relationship: PeerRelationship::Remote,
            tags: vec!["contact".into()],
            name: address.trim_start_matches("peer:").into(),
            ..row(address, None)
        };
        let child = PeerInfo {
            relationship: PeerRelationship::Child,
            ..row("kid", Some(act(PeerLiveState::Idle, 0, 5000)))
        };
        let mut all = vec![
            row("stored", Some(act(PeerLiveState::Idle, 0, 1))),
            contact("peer:sky"),
        ];
        all.extend((0..10).map(|i| contact(&format!("peer:sky/e{i}"))));
        all.push(child);
        let mut rows = all.clone();
        arrange(&mut rows, false, false);
        let order: Vec<&str> = rows.iter().map(|r| r.address.as_str()).collect();
        let mut want = vec!["kid", "peer:sky"];
        let shared: Vec<String> = (0..8).map(|i| format!("peer:sky/e{i}")).collect();
        want.extend(shared.iter().map(String::as_str));
        want.push("stored");
        assert_eq!(order, want);
        assert_eq!(
            rows[1].title.as_deref(),
            Some("+2 more: discover_peers(kind=\"contact\", query=\"sky\")")
        );
        let mut rows = all.clone();
        arrange(&mut rows, true, false);
        assert_eq!(
            rows.len(),
            9,
            "active_only keeps the contact and its 8 rows"
        );
        let mut rows = all;
        arrange(&mut rows, false, true);
        assert_eq!(
            rows.iter()
                .filter(|r| r.address.starts_with("peer:sky/"))
                .count(),
            10
        );
    }

    /// 200 (D5): the kind matrix row by row through `full_access_eligibility`, and an
    /// opted-out grandparent hiding its grandchild on both halves.
    #[tokio::test]
    async fn full_access_eligibility_follows_the_kind_matrix() {
        use crate::communication::PeerScope;
        use crate::communication::network::access::{Eligibility, row_eligibility};
        let (_scratch, mut a) = agents_with(true).await;
        async fn row(a: &Agents, parent: Option<SessionId>, kind: SessionKind) -> SessionId {
            let id = SessionId::new();
            a.store
                .create_session_kind(id, "m", parent, None, None, kind)
                .await
                .unwrap();
            id
        }
        let owner = |a: &Agents, id: SessionId| {
            let store = a.store.clone();
            async move {
                store
                    .set_root_scope(id, PeerScope::Owner, None)
                    .await
                    .unwrap()
            }
        };
        let root = row(&a, None, SessionKind::Chat).await;
        owner(&a, root).await;
        let child = row(&a, Some(root), SessionKind::Chat).await;
        let ask = row(&a, None, SessionKind::Ask).await;
        owner(&a, ask).await;
        let advisor = row(&a, Some(root), SessionKind::Advisor).await;
        let observed = row(&a, Some(root), SessionKind::Observed).await;
        let acp = row(&a, Some(root), SessionKind::Chat).await;
        a.store.set_acp(acp, "claude", None, &[]).await.unwrap();
        let isolated = row(&a, None, SessionKind::Chat).await;
        let isolated_child = row(&a, Some(isolated), SessionKind::Chat).await;
        let inbox = row(&a, None, SessionKind::Chat).await;
        owner(&a, inbox).await;
        a.store
            .set_contact_inbox(inbox, "peer:x|export-1")
            .await
            .unwrap();
        let in_inbox = row(&a, Some(inbox), SessionKind::Chat).await;
        let yes = Eligibility {
            visible: true,
            sendable: true,
        };
        let listed = Eligibility {
            visible: true,
            sendable: false,
        };
        let no = Eligibility::default();
        for (s, want, what) in [
            (
                SessionId::new(),
                no,
                "no durable row (a private chat, a random id)",
            ),
            (root, yes, "an Owner root"),
            (child, yes, "its native child"),
            (ask, yes, "an ask root"),
            (advisor, no, "an advisor"),
            (observed, listed, "an observed child"),
            (acp, yes, "an ACP session: unscoped intake takes it"),
            (isolated, no, "an Isolated root"),
            (isolated_child, no, "its tree"),
            (inbox, no, "another contact's inbox"),
            (in_inbox, no, "a session under it"),
        ] {
            assert_eq!(a.full_access_eligibility(s).await, want, "{what}");
        }
        // A paused tree: listed, takes nothing; resumed, as before.
        a.paused.insert(root, Vec::new());
        assert_eq!(a.full_access_eligibility(child).await, listed, "paused");
        a.paused.remove(&root);
        // The global ceiling.
        a.communication.0.write().set_global(false, "test");
        assert_eq!(a.full_access_eligibility(child).await, no, "ceiling off");
        a.communication.0.write().set_global(true, "test");
        // Another machine's row.
        a.store.owned_elsewhere(child, "another-engine").await;
        assert_eq!(
            a.full_access_eligibility(child).await,
            no,
            "owned elsewhere"
        );

        // An opted-out grandparent: the row half reads it from the replicated rows, the live
        // half from the policy; each alone hides the grandchild.
        let top = row(&a, None, SessionKind::Chat).await;
        owner(&a, top).await;
        let mid = row(&a, Some(top), SessionKind::Chat).await;
        let leaf = row(&a, Some(mid), SessionKind::Chat).await;
        assert_eq!(a.full_access_eligibility(leaf).await, yes);
        a.store
            .set_session_communication(top, Some(false))
            .await
            .unwrap();
        assert!(!row_eligibility(&a.store, leaf).await, "row half");
        a.store.set_session_communication(top, None).await.unwrap();
        assert!(row_eligibility(&a.store, leaf).await);
        a.communication.0.write().set_session(top, false).unwrap();
        let r = a.store.session(leaf).await.unwrap().unwrap();
        assert_eq!(a.full_access_live(&r), no, "live half");
    }

    /// A contact of three machines for [`PeerPlan::finish`]: each answers its own ids (as
    /// sort keys) below `after`, up to `limit`; a machine in `down` answers nothing.
    struct Members {
        rows: Vec<(&'static str, Vec<u128>)>,
        down: parking_lot::Mutex<Vec<&'static str>>,
    }

    #[async_trait::async_trait]
    impl crate::communication::network::PeerSender for Members {
        async fn send(
            &self,
            _: crate::communication::network::OutboundPeerMessage,
        ) -> Result<
            crate::communication::network::RemoteReply,
            crate::communication::network::RemoteSendError,
        > {
            Err(crate::communication::network::RemoteSendError::Refused(
                "no".into(),
            ))
        }

        async fn list_sessions(
            &self,
            req: crate::communication::network::access::ListRequest,
        ) -> Result<crate::communication::network::access::ContactListing, String> {
            use crate::communication::network::access::{
                ContactListing, ListedRow, ListedSession, member_page,
            };
            let down = self.down.lock().clone();
            let limit = usize::from(req.limit);
            let (mut rows, mut partial, mut full) = (Vec::new(), Vec::new(), false);
            for (m, ids) in &self.rows {
                if down.contains(m) {
                    partial.push((*m).to_owned());
                    continue;
                }
                let mine = ids
                    .iter()
                    .map(|n| ListedSession {
                        session: SessionId(Uuid::from_u128(*n)),
                        title: Some(format!("s{n}")),
                        kind: PeerKind::Native,
                        state: PeerState::Idle,
                        send: true,
                        reply: true,
                        activity: None,
                    })
                    .collect();
                let page = member_page(mine, req.after, req.limit);
                full |= page.len() >= limit;
                rows.extend(page.into_iter().map(|s| ListedRow {
                    machine: (*m).to_owned(),
                    session: s,
                }));
            }
            rows.sort_by_key(|r| std::cmp::Reverse(r.session.session.0));
            rows.dedup_by_key(|r| r.session.session);
            let trimmed = rows.len() > limit;
            rows.truncate(limit);
            let cursor = (full || trimmed)
                .then(|| rows.last().map(|r| r.session.session))
                .flatten();
            Ok(ContactListing {
                rows,
                partial,
                cursor,
            })
        }
    }

    /// 200 (Contract): `discover_peers` for a contact that gives us full access. The walk
    /// pages by the global cursor, a machine that timed out on a later page is in `partial`
    /// and answers on the repeat; the default preview is 8 rows under the contact's row
    /// with the walk's call, no cursor; page 1's prefix (64 export rows) never trims the
    /// session page; a `full:` cursor no granting contact names (an inbox has none) is
    /// unknown.
    #[tokio::test]
    async fn the_full_access_walk_and_preview() {
        use crate::communication::DirectoryKind;
        use crate::communication::network::PeerSender;
        use crate::communication::network::access::full_cursor;
        let contact_row = |address: String, title: Option<String>| PeerInfo {
            name: address.trim_start_matches("peer:").into(),
            address,
            kind: PeerKind::A2a,
            relationship: PeerRelationship::Remote,
            state: PeerState::Idle,
            send: true,
            reply: true,
            stream: false,
            activity: None,
            title,
            tags: vec!["contact".into()],
            engine: None,
            reachable: None,
            project: None,
            parent: None,
            root: None,
        };
        let members = Arc::new(Members {
            rows: vec![("A", vec![100, 80]), ("B", vec![90, 70])],
            down: parking_lot::Mutex::new(Vec::new()),
        });
        let plan = |cursor: Option<String>, query: &str, limit: u16, exports: usize| PeerPlan {
            m: ListPeers {
                session: SessionId::new(),
                query: Some(query.into()),
                cursor,
                limit: Some(limit),
                active_only: false,
                kind: Some(DirectoryKind::Contact),
            },
            rows: std::iter::once(contact_row("peer:maya".into(), None))
                .chain((0..exports).map(|i| contact_row(format!("peer:maya/e{i}"), None)))
                .collect(),
            granting: vec![("maya".into(), members.clone() as Arc<dyn PeerSender>)],
        };
        let id = |n: u128| SessionId(Uuid::from_u128(n));
        let sessions = |p: &PeerPage| -> Vec<String> {
            p.peers
                .iter()
                .filter(|r| r.address.contains("/session:"))
                .map(|r| r.address.clone())
                .collect()
        };
        let at = |n: u128| format!("peer:maya/session:{}", id(n));
        let p1 = plan(None, "maya", 2, 0).finish().await.unwrap();
        assert_eq!(sessions(&p1), [at(100), at(90)]);
        assert_eq!(p1.peers[0].title.as_deref(), Some("full access"));
        assert_eq!(p1.cursor, Some(full_cursor("maya", id(90))));
        assert!(p1.partial.is_empty());
        members.down.lock().push("B");
        let p2 = plan(p1.cursor.clone(), "maya", 2, 0)
            .finish()
            .await
            .unwrap();
        assert_eq!(sessions(&p2), [at(80)], "no prefix on a later page");
        assert_eq!(p2.peers.len(), 1);
        assert_eq!(p2.cursor, None);
        assert_eq!(p2.partial, ["maya/B"]);
        members.down.lock().clear();
        let again = plan(p1.cursor.clone(), "peer:maya", 2, 0)
            .finish()
            .await
            .unwrap();
        assert_eq!(sessions(&again), [at(80), at(70)]);
        assert_eq!(again.cursor, None);
        assert!(again.partial.is_empty());
        // Page 1's prefix is bounded apart from the session page.
        let wide = plan(None, "maya", 3, 64).finish().await.unwrap();
        assert_eq!(wide.peers.len(), 1 + 64 + 3);
        assert_eq!(sessions(&wide).len(), 3);
        // A cursor the query does not name, and one no granting contact has.
        for (cursor, query) in [
            (full_cursor("maya", id(90)), "sky"),
            (full_cursor("sky", id(90)), "maya"),
        ] {
            let mut p = plan(Some(cursor), query, 2, 0);
            p.granting.retain(|(n, _)| n == "maya");
            assert_eq!(p.finish().await.unwrap_err(), "unknown cursor");
        }
        let mut inbox = plan(Some(full_cursor("maya", id(90))), "maya", 2, 0);
        inbox.granting.clear();
        assert_eq!(inbox.finish().await.unwrap_err(), "unknown cursor");

        // The default listing: the preview of 8 under the contact's row, the walk named.
        let many = Arc::new(Members {
            rows: vec![("A", (1..=12).collect())],
            down: parking_lot::Mutex::new(Vec::new()),
        });
        let mut p = plan(None, "", 25, 0);
        p.m.query = None;
        p.m.kind = None;
        p.granting = vec![("maya".into(), many as Arc<dyn PeerSender>)];
        let page = p.finish().await.unwrap();
        assert_eq!(page.peers[0].address, "peer:maya");
        assert_eq!(
            page.peers[0].title.as_deref(),
            Some("full access · more: discover_peers(kind=\"contact\", query=\"maya\")")
        );
        assert_eq!(sessions(&page).len(), 8);
        assert_eq!(sessions(&page)[0], at(12), "newest first");
        assert_eq!(page.cursor, None, "no cursor for a preview");
    }

    /// 200 (D4 (3)): a live private chat answers a full-access contact exactly as an unknown
    /// id (no durable row: the row half finds nothing), with the same error.
    #[tokio::test]
    async fn a_private_chat_answers_like_an_unknown_id() {
        use crate::communication::network::access::FullAccessRow;
        let (_scratch, a) = agents_with(true).await;
        let agents = Agents::spawn(a);
        let private = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    retention: tools::Retention::Private,
                    view: Some("v1".into()),
                    ..Default::default()
                },
                peer: Some((7, CancellationToken::new())),
            })
            .await
            .unwrap()
            .session;
        let refused = |r: Result<(), SendError<FullAccessRow, a2a_types::A2AError>>| match r {
            Err(SendError::HandlerError(e)) => (e.code, e.message),
            other => panic!("expected a refusal, got {other:?}"),
        };
        let unknown = refused(agents.ask(FullAccessRow(SessionId::new())).await);
        assert_eq!(unknown.1, crate::communication::network::NOT_OWNER_TEXT);
        assert_eq!(refused(agents.ask(FullAccessRow(private)).await), unknown);
    }

    /// 200 (Interplay with 199): a file notice from a contact we gave full access passes D17's
    /// re-check for a visible chat it was never shared; while the tree is paused it is
    /// `accepted` and held (no turn, no row: status unknown), and a resend stays one
    /// pending notice; `ResumeTree` consumes it: one turn, one committed row, and a later
    /// resend adds nothing. Without full access the same notice is an ended share.
    #[tokio::test]
    async fn a_full_access_notice_for_a_paused_tree_waits_for_the_resume() {
        use crate::communication::PeerScope;
        use crate::communication::files::NoticeAdmission;
        use crate::communication::files::notices::{AdmitNotice, claim};
        use crate::store::contacts::{Cell, RecordTable, RecordWrite};
        let d = crate::test_dir("notice-full");
        let mut a = agents_on(d.path().to_path_buf(), Some("A"), true).await;
        let root = SessionId::new();
        a.store
            .create_session(root, "m", None, None, None)
            .await
            .unwrap();
        a.store
            .set_root_scope(root, PeerScope::Owner, None)
            .await
            .unwrap();
        let binding = Uuid::now_v7();
        a.store
            .write_contact_records(&[RecordWrite::new(
                RecordTable::Contacts,
                "rec",
                vec![("binding", Cell::Text(format!("peer:{binding}")))],
            )])
            .await
            .unwrap();
        const TEXT: &str = "<message_file from=\"peer:maya\" message=\"m\" name=\"a.pdf\" type=\"application/pdf\" state=\"failed\" reason=\"r\" holder=\"h\" file=\"f\"/>\nFile notice from theuth, not from peer:maya: no reply to the contact is needed.";
        let notice = |id| AdmitNotice {
            session: root,
            id,
            contact: "rec".into(),
            text: TEXT.into(),
        };
        // No full access: the share ended.
        let ended = Uuid::new_v4();
        assert_eq!(
            a.admit_notice(notice(ended)).await,
            Ok(NoticeAdmission::Accepted)
        );
        assert_eq!(a.store.errors(root).await.unwrap().len(), 1, "ended");
        // Full access (the route and the record, as a staged grant has both), the tree
        // paused: held for the resume.
        a.network.insert_full_access_for_test(binding, "maya");
        a.store
            .write_contact_records(&[RecordWrite::new(
                RecordTable::Contacts,
                "rec",
                vec![("full_access", Cell::Int(1))],
            )])
            .await
            .unwrap();
        a.paused.insert(root, Vec::new());
        let id = Uuid::new_v4();
        for _ in 0..2 {
            assert_eq!(
                a.admit_notice(notice(id)).await,
                Ok(NoticeAdmission::Accepted)
            );
        }
        assert_eq!(a.paused[&root].len(), 1, "held once, for the resume");
        assert!(claim(root, TEXT).is_some_and(|p| p.id == id), "pending");
        assert!(!a.store.notice_committed(root, id).await.unwrap(), "no row");
        assert_eq!(a.store.errors(root).await.unwrap().len(), 1, "no new row");
        assert!(a.live(root).is_none(), "no actor, no turn");

        // `ResumeTree`: the held notice is consumed like any automatic input, then committed
        // once: one turn on its text, one row; a resend after that adds nothing.
        let store = a.store.clone();
        let mut rx = tap(&a.rt).await;
        let rt = a.rt.clone();
        let agents = Agents::spawn(a);
        notice_authority(&rt, &agents);
        let report = agents.ask(ResumeTree { desk: root }).await.unwrap();
        assert_eq!(report.replayed, 1, "the one held notice");
        let mut seen = Vec::new();
        let started = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match rx.recv().await.expect("bus open") {
                    AgentEvent::TurnStarted {
                        session: s, text, ..
                    } if s == root => return text,
                    e => seen.push(format!("{e:?}").chars().take(300).collect::<String>()),
                }
            }
        })
        .await;
        assert_eq!(started.as_deref(), Ok(TEXT), "events: {seen:#?}");
        let committed = tokio::time::timeout(Duration::from_secs(60), async {
            while !store.notice_committed(root, id).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(committed.is_ok(), "committed after the resume");
        assert_eq!(
            agents.ask(notice(id)).await.unwrap(),
            NoticeAdmission::Accepted,
            "a resend after the commit"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        while let Ok(e) = rx.try_recv() {
            assert!(
                !matches!(&e, AgentEvent::TurnStarted { session, .. } if *session == root),
                "one turn only: {e:?}"
            );
        }
        crate::communication::files::notices::clear(id);
    }

    /// SEC-200-1 (design-200 security review of `fb124d15f`): 199 D17's one predicate, at
    /// admission and at consumption (paused and resumed included). The inbound
    /// `session:<uuid>` thread a full-access send leaves never authorises on its own: a
    /// notice first arriving after Off, or after the chat became ineligible, is the ended
    /// row; one held for a paused tree across Off and the resume is given to no agent. An
    /// export share and a conversation this chat opened still authorise, the latter only
    /// while its return rule holds (the settled cards).
    #[tokio::test]
    async fn a_full_access_notice_needs_the_grant_and_visibility_now() {
        use crate::communication::PeerScope;
        use crate::communication::files::NoticeAdmission;
        use crate::communication::files::notices::{AdmitNotice, claim, clear};
        use crate::communication::network::SettledCards;
        use crate::store::contacts::{Cell, RecordTable, RecordWrite};
        let d = crate::test_dir("notice-sec2001");
        let mut a = agents_on(d.path().to_path_buf(), Some("A"), true).await;
        let root = SessionId::new();
        a.store
            .create_session(root, "m", None, None, None)
            .await
            .unwrap();
        a.store
            .set_root_scope(root, PeerScope::Owner, None)
            .await
            .unwrap();
        let binding = Uuid::now_v7();
        let record =
            |cols: Vec<(&'static str, Cell)>| RecordWrite::new(RecordTable::Contacts, "rec", cols);
        a.store
            .write_contact_records(&[record(vec![
                ("binding", Cell::Text(format!("peer:{binding}"))),
                ("alias", Cell::Text("maya".into())),
                ("full_access", Cell::Int(1)),
            ])])
            .await
            .unwrap();
        a.network.insert_full_access_for_test(binding, "maya");
        // B's full-access message into the chat left its inbound conversation.
        a.store
            .open_contact_thread(binding, "in", root, &format!("session:{root}"), false)
            .await
            .unwrap();
        const TEXT: &str = "<message_file from=\"peer:maya\" message=\"m\" name=\"a.pdf\" type=\"application/pdf\" state=\"received\" holder=\"h\" file=\"f\"/>\nFile notice from theuth, not from peer:maya: no reply to the contact is needed.";
        let notice = |id| AdmitNotice {
            session: root,
            id,
            contact: "rec".into(),
            text: TEXT.into(),
        };
        let ended = |errors: &[(i64, String)]| {
            errors
                .iter()
                .filter(|(_, t)| t.ends_with("has ended, so this was not given to the agent."))
                .count()
        };
        let off = |a: &mut Agents| {
            a.network.insert_route_for_test(binding, "maya", false);
        };
        assert_eq!(a.notice_live(root, "rec", Uuid::new_v4()).await, Ok(true));

        // Off before the notice first arrives: the inbound thread does not carry it.
        off(&mut a);
        a.store
            .write_contact_records(&[record(vec![("full_access", Cell::Int(0))])])
            .await
            .unwrap();
        let after_off = Uuid::new_v4();
        assert_eq!(
            a.admit_notice(notice(after_off)).await,
            Ok(NoticeAdmission::Accepted)
        );
        assert!(claim(root, TEXT).is_none(), "nothing pending");
        assert_eq!(ended(&a.store.errors(root).await.unwrap()), 1);
        // The route says on while the records say off (a reconcile in flight): still off.
        a.network.insert_full_access_for_test(binding, "maya");
        assert_eq!(a.notice_live(root, "rec", Uuid::new_v4()).await, Ok(false));

        // On again, the chat made ineligible (its root `Isolated`): ended too.
        a.store
            .write_contact_records(&[record(vec![("full_access", Cell::Int(1))])])
            .await
            .unwrap();
        a.store
            .set_root_scope(root, PeerScope::Isolated, None)
            .await
            .unwrap();
        let ineligible = Uuid::new_v4();
        assert_eq!(
            a.admit_notice(notice(ineligible)).await,
            Ok(NoticeAdmission::Accepted)
        );
        assert!(claim(root, TEXT).is_none(), "nothing pending");
        assert_eq!(ended(&a.store.errors(root).await.unwrap()), 2);
        a.store
            .set_root_scope(root, PeerScope::Owner, None)
            .await
            .unwrap();

        // An export share, and a conversation this chat opened, authorise without full
        // access; the conversation only while the settled cards keep it open.
        off(&mut a);
        a.store
            .write_contact_records(&[
                RecordWrite::new(
                    RecordTable::Exports,
                    "x1",
                    vec![
                        ("name", Cell::Text("ops".into())),
                        ("session", Cell::Text(root.to_string())),
                    ],
                ),
                RecordWrite::new(
                    RecordTable::Grants,
                    "rec|x1",
                    vec![
                        ("contact", Cell::Text("rec".into())),
                        ("export", Cell::Text("x1".into())),
                        ("granted", Cell::Int(1)),
                    ],
                ),
            ])
            .await
            .unwrap();
        assert_eq!(a.notice_live(root, "rec", Uuid::new_v4()).await, Ok(true));
        a.store
            .write_contact_records(&[RecordWrite::new(
                RecordTable::Grants,
                "rec|x1",
                vec![("granted", Cell::Int(0))],
            )])
            .await
            .unwrap();
        assert_eq!(a.notice_live(root, "rec", Uuid::new_v4()).await, Ok(false));
        let theirs = SessionId::new();
        for (context, export) in [
            ("out", "lab".to_owned()),
            ("fa", format!("session:{theirs}")),
        ] {
            a.store
                .open_contact_thread(binding, context, root, &export, true)
                .await
                .unwrap();
        }
        assert_eq!(
            a.notice_live(root, "rec", Uuid::new_v4()).await,
            Ok(true),
            "my own conversation, cards not settled"
        );
        let settle = |a: &mut Agents, full: &[&str], full_access| {
            a.network.settle_for_test(
                "maya",
                SettledCards {
                    full: full.iter().map(|e| (*e).to_owned()).collect(),
                    full_access,
                },
            );
        };
        settle(&mut a, &["lab"], false);
        assert_eq!(
            a.notice_live(root, "rec", Uuid::new_v4()).await,
            Ok(true),
            "the export conversation still open"
        );
        settle(&mut a, &[], true);
        assert_eq!(
            a.notice_live(root, "rec", Uuid::new_v4()).await,
            Ok(true),
            "the session conversation open while they grant us"
        );
        settle(&mut a, &[], false);
        assert_eq!(
            a.notice_live(root, "rec", Uuid::new_v4()).await,
            Ok(false),
            "both closed by the settled cards"
        );
        a.store
            .exec_for_test("DELETE FROM contact_threads WHERE outbound = 1")
            .await;

        // Held for a paused tree while on, then Off, then the resume: its turn takes it and
        // the predicate (asked again) ends it: no row of it, nothing given to the agent.
        a.network.insert_full_access_for_test(binding, "maya");
        a.store
            .write_contact_records(&[record(vec![("full_access", Cell::Int(1))])])
            .await
            .unwrap();
        a.paused.insert(root, Vec::new());
        let held = Uuid::new_v4();
        assert_eq!(
            a.admit_notice(notice(held)).await,
            Ok(NoticeAdmission::Accepted)
        );
        assert_eq!(a.paused[&root].len(), 1, "held for the resume");
        off(&mut a);
        a.store
            .write_contact_records(&[record(vec![("full_access", Cell::Int(0))])])
            .await
            .unwrap();
        let store = a.store.clone();
        let rt = a.rt.clone();
        let agents = Agents::spawn(a);
        notice_authority(&rt, &agents);
        let report = agents.ask(ResumeTree { desk: root }).await.unwrap();
        assert_eq!(report.replayed, 1, "the one held notice");
        let recorded = tokio::time::timeout(Duration::from_secs(60), async {
            while ended(&store.errors(root).await.unwrap()) < 3 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(recorded.is_ok(), "the ended row after the resume");
        assert!(claim(root, TEXT).is_none(), "settled");
        assert!(
            store
                .messages(root)
                .await
                .unwrap()
                .iter()
                .all(|(_, m)| !crate::loop_::text_of(&m.content).contains("<message_file")),
            "nothing given to the agent"
        );
        for id in [after_off, ineligible, held] {
            clear(id);
        }
    }

    /// 183 §4.5 (D4): the row's messaging opt-out is applied when the actor
    /// spawns (restart, resume, take); an unset row changes nothing.
    #[tokio::test]
    async fn actor_spawn_loads_the_rows_communication_opt_out() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let opted_out = |a: &Agents| {
            a.communication
                .0
                .read()
                .state(Some(root))
                .unwrap()
                .opted_out
        };
        a.inherit_approvals(root, None).await;
        assert!(!opted_out(&a));
        a.store
            .set_session_communication(root, Some(false))
            .await
            .unwrap();
        a.inherit_approvals(root, None).await;
        assert!(opted_out(&a));
    }

    /// 219 §3.2 (M1): a subagent spawned before its ancestors (resume order)
    /// inherits their stored always-ask entries from the stored parent chain,
    /// not only from ancestors already spawned here.
    #[test]
    fn a_subagent_resumed_before_its_parents_inherits_their_always_ask() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(false).await;
            tools::registry::start(&a.rt).await.unwrap();
            let (root, parent, child) = (SessionId::new(), SessionId::new(), SessionId::new());
            let store = &a.store;
            store
                .create_session(root, "m", None, None, None)
                .await
                .unwrap();
            store
                .create_session(parent, "m", Some(root), Some("p"), None)
                .await
                .unwrap();
            store
                .create_session(child, "m", Some(parent), Some("c"), None)
                .await
                .unwrap();
            store
                .set_session_always_ask(root, &["shell".to_owned()])
                .await
                .unwrap();
            store
                .set_session_always_ask(parent, &["write_file".to_owned()])
                .await
                .unwrap();
            a.inherit_approvals(child, Some(parent)).await;
            let reg = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
                .unwrap()
                .unwrap();
            let state = reg
                .ask(tools::GetAlwaysAsk {
                    session: Some(child),
                })
                .await
                .unwrap();
            assert_eq!(state.inherited, ["shell", "write_file"]);
        });
    }

    /// 50 §5.3, §8: a wait resolves only by its exact id; a disable expires
    /// it with `communication_disabled` (never a fake reply), suppresses the
    /// accepted row durably, and the same wait cannot be resolved again.
    #[tokio::test]
    async fn waits_are_exact_and_expire_on_disable() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        let generation = a.communication.0.write().route(root, child).unwrap();
        let receipt = a
            .store
            .accept_exchange(&AcceptExchange {
                sender: &format!("session:{root}"),
                recipient: &format!("session:{child}"),
                sender_session: Some(root),
                recipient_session: Some(child),
                request_id: None,
                reply_to: None,
                request_scope: None,
                generation: generation.revision() as i64,
                body: "question",
            })
            .await
            .unwrap();
        let rx = a
            .wait(root, format!("session:{child}"), receipt.id, generation)
            .unwrap();
        // A different id settles nothing.
        let stray = PeerReceipt {
            id: Uuid::now_v7(),
            ..receipt.clone()
        };
        assert!(!a.settle_wait(&stray));
        assert!(a.waits.contains_key(&receipt.id));

        a.communication.0.write().set_session(root, false).unwrap();
        a.revoke(Some(root)).await;
        let expired = rx.await.unwrap();
        assert_eq!(expired.state, PeerMessageState::Failed);
        assert_eq!(
            expired.error.as_deref(),
            Some(tools::communication::DISABLED)
        );
        assert!(a.waits.is_empty());
        let row = a.store.exchange_receipt(receipt.id).await.unwrap().unwrap();
        assert_eq!(row.state, PeerMessageState::Suppressed);
        assert!(!a.settle_wait(&receipt), "an expired wait is gone for good");
    }

    /// 50 §7: a child's result is one durable exchange keyed by
    /// `(session:<child>, "result:<turn>")`: a repeated finish for the same
    /// turn adds no second row and wakes nobody; a result already answered
    /// through its waiter is recorded consumed without a turn; a finish
    /// without this turn's own text is an error, never another turn's text;
    /// and a result whose child→parent route is off wakes nobody (the child
    /// is still released in the ledger).
    #[tokio::test]
    async fn child_results_are_durably_deduplicated_and_respect_off() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;
        let child = SessionId::new();
        a.session(Some(child), Some((p, "kid")), None, (None, None))
            .await
            .unwrap();
        let finish = |a: &mut Agents, ct: TurnId| {
            a.ledger.entered(TurnEntered {
                session: child,
                turn: Some(ct),
            });
            a.ledger.returned(TurnReturned {
                session: child,
                turn: Some(ct),
            });
        };
        // Answered explicitly during the bound turn: durable row, consumed, no turn.
        let ct = TurnId::new();
        finish(&mut a, ct);
        a.delivered.insert((child, ct), p);
        a.turn_text.insert((child, ct), "final".into());
        a.child_finished(child, ct, "end_turn").await;
        assert_eq!(a.ledger.activity(p), None, "nothing pending on the parent");
        let rows = a.store.pending_exchanges(p, 10).await.unwrap();
        assert!(rows.is_empty(), "consumed without intake: {rows:?}");
        // The same turn finishing again: the dedup key returns the existing
        // row and the parent is not woken.
        a.turn_text.insert((child, ct), "final again".into());
        a.child_finished(child, ct, "end_turn").await;
        assert_eq!(a.ledger.activity(p), None);
        assert!(a.store.pending_exchanges(p, 10).await.unwrap().is_empty());

        // No PeerTurnFinished text for this turn: an error, nothing injected.
        let ct2 = TurnId::new();
        finish(&mut a, ct2);
        a.child_finished(child, ct2, "end_turn").await;
        assert_eq!(a.ledger.activity(p), None);
        assert!(a.store.pending_exchanges(p, 10).await.unwrap().is_empty());

        // Off for the parent: the next result is inspectable but silent.
        a.communication.0.write().set_session(p, false).unwrap();
        let ct3 = TurnId::new();
        finish(&mut a, ct3);
        a.turn_text.insert((child, ct3), "done".into());
        a.child_finished(child, ct3, "end_turn").await;
        assert_eq!(a.ledger.activity(p), None);
        assert!(a.turn_text.is_empty());
    }

    /// A subagent of `p` named `name`, registered as a session.
    async fn kid(a: &mut Agents, p: SessionId, name: &str) -> SessionId {
        let id = SessionId::new();
        a.session(Some(id), Some((p, name)), None, (None, None))
            .await
            .unwrap();
        id
    }

    /// `child`'s turn `ct` entered and returned in the ledger.
    fn child_turn(a: &mut Agents, child: SessionId, ct: TurnId, returned: bool) {
        a.ledger.entered(TurnEntered {
            session: child,
            turn: Some(ct),
        });
        if returned {
            a.ledger.returned(TurnReturned {
                session: child,
                turn: Some(ct),
            });
        }
    }

    /// An accepted request `from → to` with a live waiter on it.
    async fn awaited(
        a: &mut Agents,
        from: SessionId,
        to: SessionId,
    ) -> (Uuid, oneshot::Receiver<PeerReceipt>) {
        let generation = a.communication.0.write().route(from, to).unwrap();
        let receipt = a
            .store
            .accept_exchange(&AcceptExchange {
                sender: &format!("session:{from}"),
                recipient: &format!("session:{to}"),
                sender_session: Some(from),
                recipient_session: Some(to),
                request_id: None,
                reply_to: None,
                request_scope: None,
                generation: generation.revision() as i64,
                body: "question",
            })
            .await
            .unwrap();
        let rx = a
            .wait(from, format!("session:{to}"), receipt.id, generation)
            .unwrap();
        (receipt.id, rx)
    }

    /// 50 §6.3, §8: cancelling a request scope reaches the children it
    /// spawned — a running one is marked and its wait expires, and when its
    /// turn later ends the result is recorded `failed` instead of waking
    /// the parent — while a sibling the scope does not own keeps its wait
    /// and still delivers. A child still queued behind the cap never
    /// starts: its ticket is released, nothing is routed.
    #[tokio::test]
    async fn scope_cancel_stops_owned_children_and_drops_their_results() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;
        let scope = Uuid::now_v7();
        let owned = kid(&mut a, p, "owned").await;
        // Spawned by a private turn: nobody's scope owns it.
        let other = kid(&mut a, p, "other").await;
        a.owned_children.insert(
            owned,
            OwnedChild {
                scope,
                cancelled: false,
            },
        );
        let ct = TurnId::new();
        child_turn(&mut a, owned, ct, false);
        let (_, owned_rx) = awaited(&mut a, owned, other).await;
        let (_, other_rx) = awaited(&mut a, other, owned).await;

        a.cancel_peer_scope(p, scope).await.unwrap();
        assert!(a.owned_children[&owned].cancelled);
        assert!(
            !a.owned_children.contains_key(&other),
            "unrelated child untouched"
        );
        let expired = owned_rx.await.unwrap();
        assert_eq!(expired.state, PeerMessageState::Failed);
        assert_eq!(expired.error.as_deref(), Some("cancelled"));
        assert_eq!(a.waits.len(), 1, "the sibling's wait stands");
        drop(other_rx);

        // The cancelled child's turn ends: nothing reaches the parent.
        a.ledger.returned(TurnReturned {
            session: owned,
            turn: Some(ct),
        });
        a.turn_text.insert((owned, ct), "late result".into());
        a.child_finished(owned, ct, "cancelled").await;
        assert!(!a.owned_children.contains_key(&owned));
        assert_eq!(a.ledger.activity(p), None, "no continuation on the parent");
        assert!(a.store.pending_exchanges(p, 10).await.unwrap().is_empty());
        assert!(a.enqueued.is_empty());
        // The same finish again is a durable no-op.
        a.turn_text.insert((owned, ct), "late result".into());
        a.child_finished(owned, ct, "cancelled").await;
        assert_eq!(a.ledger.activity(p), None);

        // The unrelated child still delivers to the parent as before.
        let ot = TurnId::new();
        child_turn(&mut a, other, ot, true);
        a.turn_text.insert((other, ot), "done".into());
        a.child_finished(other, ot, "end_turn").await;
        assert!(
            a.ledger
                .activity(p)
                .is_some_and(|w| w.ends_with(&format!("pending on {p}"))),
            "{:?}",
            a.ledger.activity(p)
        );

        // Queued behind the cap when the scope is cancelled: never starts.
        let queued = kid(&mut a, p, "queued").await;
        a.owned_children.insert(
            queued,
            OwnedChild {
                scope,
                cancelled: false,
            },
        );
        let ticket = a.ledger.admit(queued, InputOrigin::External, None);
        assert!(a.ledger.activity(queued).is_some());
        a.cancel_peer_scope(p, scope).await.unwrap();
        assert!(a.claim_child_turn(queued, ticket).await.is_err());
        assert_eq!(a.ledger.activity(queued), None, "ticket released");
        assert!(!a.owned_children.contains_key(&queued));
        // An unowned child claims a plain, unscoped first turn.
        let plain = kid(&mut a, p, "plain").await;
        let ticket = a.ledger.admit(plain, InputOrigin::External, None);
        assert_eq!(a.claim_child_turn(plain, ticket).await, Ok(None));
    }

    /// 50 §5.3, §7: a child's turn bound to a sibling's awaited request
    /// answers exactly that sibling — the reply row carries the reversed
    /// endpoints the store verifies, the waiter resolves with the text —
    /// and the parent still receives the result as its own uncorrelated
    /// input; only the parent's own answered request suppresses that.
    #[tokio::test]
    async fn bound_reply_goes_to_the_requester_and_the_parent_keeps_its_result() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;
        let child = kid(&mut a, p, "kid").await;
        let sibling = kid(&mut a, p, "sib").await;
        let (request, rx) = awaited(&mut a, sibling, child).await;
        let ct = TurnId::new();
        child_turn(&mut a, child, ct, true);
        a.bound.insert((child, ct), request);
        a.turn_text.insert((child, ct), "the answer".into());
        a.child_finished(child, ct, "end_turn").await;

        let reply = rx.await.unwrap();
        assert_eq!(reply.id, request);
        assert_eq!(reply.state, PeerMessageState::Replied);
        assert_eq!(reply.reply.as_deref(), Some("the answer"));
        assert_eq!(
            reply.answered_by.as_deref(),
            Some(format!("session:{child}").as_str())
        );
        assert!(a.waits.is_empty() && a.bound.is_empty());
        assert!(
            a.store
                .pending_exchanges(sibling, 10)
                .await
                .unwrap()
                .is_empty(),
            "the waiter took the reply; no second intake"
        );
        let why = a.ledger.activity(p).unwrap();
        assert!(why.ends_with(&format!("pending on {p}")), "{why}");

        // Parent as requester: one exchange answers it, nothing else is injected.
        let (request, rx) = awaited(&mut a, p, child).await;
        let ct2 = TurnId::new();
        child_turn(&mut a, child, ct2, true);
        a.bound.insert((child, ct2), request);
        a.turn_text.insert((child, ct2), "for you".into());
        let before = a.ledger.pending_count(p);
        a.child_finished(child, ct2, "end_turn").await;
        assert_eq!(rx.await.unwrap().reply.as_deref(), Some("for you"));
        assert_eq!(a.ledger.pending_count(p), before, "no uncorrelated copy");
    }

    /// 50 §8: the global switch persists before it moves, atomically, and a
    /// write into an unwritable location changes nothing.
    #[test]
    fn global_switch_write_is_atomic_and_line_preserving() {
        let scratch = crate::test_dir("cfg");
        let dir = scratch.path().to_path_buf();
        let path = dir.join("config.yaml");
        std::fs::write(&path, "agent:\n  model: x # keep\n  communication: false\n").unwrap();
        write_config_atomic(&path, "agent", "communication", "true").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "agent:\n  model: x # keep\n  communication: true\n"
        );
        assert!(
            std::fs::read_dir(&dir).unwrap().count() == 1,
            "no temp file left"
        );
        let bad = dir.join("missing").join("config.yaml");
        assert!(write_config_atomic(&bad, "agent", "communication", "true").is_err());
        assert!(!bad.exists());
    }

    /// Ticket id named by a `Ledger::activity` pending-input reason.
    fn pending_ticket(why: &str) -> u64 {
        let mut words = why.split(' ');
        assert_eq!(words.next(), Some("input"), "{why}");
        words.next().unwrap().parse().unwrap()
    }

    /// 190 (D5): the owner's input (interject, flush) cancels a turn that took a contact's
    /// message exactly like the owner's own turn: no refusal, whatever the journal says.
    #[tokio::test]
    async fn an_interject_cancels_a_contact_turn_like_any_turn() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, t) = in_turn(&mut a).await;
        let cancel = |reason| Cancel {
            session: p,
            keep: None,
            scope: CancelScope::Root,
            reason,
            hold_queue: false,
        };
        let before = a.ledger.epoch(p);
        a.cancel(cancel(crate::CancelReason::Input)).await;
        assert!(a.ledger.epoch(p) > before, "the owner's own turn");
        for source in ["peer", "contact_full", "contact", "contact_inbox"] {
            a.store
                .input_accepted(p, t, Some("contact"), source)
                .await
                .unwrap();
            let before = a.ledger.epoch(p);
            a.cancel(cancel(crate::CancelReason::Input)).await;
            assert!(a.ledger.epoch(p) > before, "{source}: cancelled");
        }
    }

    /// A certified root in turn `t` with its opener consumed.
    pub(crate) async fn in_turn(a: &mut Agents) -> (SessionId, TurnId) {
        a.ledger.certify();
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let t = TurnId::new();
        let opener = a.ledger.admit(p, InputOrigin::External, None);
        a.ledger.entered(TurnEntered {
            session: p,
            turn: Some(t),
        });
        a.ledger.consumed(InputConsumed {
            session: p,
            id: opener.id,
            turn: t,
        });
        assert_eq!(a.ledger.activity(p), None);
        (p, t)
    }

    /// 47 §3.2: a child's result and a detached job's result each become the
    /// parent's pending input *before* the source stops counting, so no
    /// decision between the two sees zero work; an inline job result is
    /// retired without a second delivery.
    #[tokio::test]
    async fn results_are_pending_input_before_their_source_is_released() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, t) = in_turn(&mut a).await;
        let child = SessionId::new();
        a.session(Some(child), Some((p, "kid")), None, (None, None))
            .await
            .unwrap();
        let ct = TurnId::new();
        a.ledger.entered(TurnEntered {
            session: child,
            turn: Some(ct),
        });
        a.ledger.returned(TurnReturned {
            session: child,
            turn: Some(ct),
        });
        assert!(a.ledger.activity(p).is_some_and(|w| w.contains("busy")));
        a.turn_text.insert((child, ct), "result".into());
        a.child_finished(child, ct, "end_turn").await;
        let why = a.ledger.activity(p).unwrap();
        assert!(why.ends_with(&format!("pending on {p}")), "{why}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why),
            turn: t,
        });
        assert_eq!(
            a.ledger.activity(p),
            None,
            "child released with the handoff"
        );

        let finished = |op: &tools::Operation, inline: bool| Settle::FinishedWithResult {
            op: op.id,
            result: JobEvent::Finished {
                session: p,
                id: JobId("j".into()),
                command: "echo".into(),
                exit: JobExit::Exited(0),
                secs: 1,
                output: "out".into(),
                inline,
                pty: false,
                kind: JobKind::Shell,
                files: Vec::new(),
                structured: None,
            },
        };
        let op = |owner: SessionId| tools::Operation {
            id: tools::Activity::untracked(owner, tools::Kind::Command("t")).id(),
            owner,
            kind: tools::Kind::Command("t"),
        };
        let inline = op(p);
        a.ledger.admit_op(&inline);
        a.settle(finished(&inline, true)).await;
        assert_eq!(
            a.ledger.activity(p),
            None,
            "inline: retired, nothing injected"
        );
        let detached = op(p);
        a.ledger.admit_op(&detached);
        a.settle(finished(&detached, false)).await;
        let why = a.ledger.activity(p).unwrap();
        assert!(why.ends_with(&format!("pending on {p}")), "{why}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why),
            turn: t,
        });
        assert_eq!(
            a.ledger.activity(p),
            None,
            "operation retired under the ticket"
        );
    }

    /// Every `AgentEvent` on a fixture's bus, in order.
    #[derive(kameo::Actor)]
    struct Sink(Arc<parking_lot::Mutex<Vec<AgentEvent>>>);

    impl Message<AgentEvent> for Sink {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, Self::Reply>) {
            self.0.lock().push(e);
        }
    }

    /// 61 §5.9: a quiet-job notice for a live op becomes the owner's pending
    /// input (announced as `job j4` with the screen) without retiring the op —
    /// the job keeps running; one for a retired op injects nothing.
    #[tokio::test]
    async fn idle_notice_injects_only_for_a_live_op() {
        let (_scratch, mut a) = agents_with(true).await;
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        let (p, t) = in_turn(&mut a).await;
        let op = tools::Operation {
            id: tools::Activity::untracked(p, tools::Kind::Pty(JobId("j4".into()))).id(),
            owner: p,
            kind: tools::Kind::Pty(JobId("j4".into())),
        };
        let notice = |op: &tools::Operation| Notice::JobIdle {
            op: op.id,
            event: JobEvent::Idle {
                session: p,
                id: JobId("j4".into()),
                command: "python3 -q".into(),
                name: None,
                quiet_secs: 61,
                secs: 90,
                nudge: 1,
                user_typed_secs: None,
                output: ">>>\ncursor: row 1 col 5".into(),
                why: String::new(),
            },
        };

        a.notice(notice(&op)).await;
        assert_eq!(a.ledger.activity(p), None, "retired op: nothing injected");

        a.ledger.admit_op(&op);
        a.notice(notice(&op)).await;
        let why = a.ledger.activity(p).unwrap();
        assert!(why.ends_with(&format!("pending on {p}")), "{why}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why),
            turn: t,
        });
        assert_eq!(
            a.ledger.op_owner(op.id),
            Some(p),
            "the job still runs: its op is not retired by a notice"
        );
        // The bus is a `tell`; a round trip through the sink orders us after it.
        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: p,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        let delivered: Vec<(String, String)> = seen
            .lock()
            .iter()
            .filter_map(|e| match e {
                AgentEvent::MessageDelivered {
                    session,
                    from,
                    text,
                    ..
                } if *session == p => Some((from.clone(), text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            delivered,
            [("job j4".to_owned(), ">>>\ncursor: row 1 col 5".to_owned())],
            "one delivery, for the live op only"
        );
    }

    /// Unified terminals: `Notice::TerminalIdle` and `Notice::TerminalResult`
    /// deliver `<job_idle>` and `<job_result>` to an attached session without
    /// requiring or leaving behind a blocking `Operation` guard in the ledger.
    #[tokio::test]
    async fn terminal_idle_and_result_notices_inject_without_blocking_op() {
        let (_scratch, mut a) = agents_with(true).await;
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        let (p, t) = in_turn(&mut a).await;

        assert_eq!(a.ledger.activity(p), None, "no blocking op before notices");

        a.notice(Notice::TerminalIdle {
            session: p,
            event: JobEvent::Idle {
                session: p,
                id: JobId("main".into()),
                command: "/bin/zsh".into(),
                name: Some("main".into()),
                quiet_secs: 60,
                secs: 120,
                nudge: 1,
                user_typed_secs: None,
                output: "$ \ncursor: row 1 col 3".into(),
                why: String::new(),
            },
        })
        .await;
        let why_idle = a.ledger.activity(p).unwrap();
        assert!(why_idle.ends_with(&format!("pending on {p}")), "{why_idle}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why_idle),
            turn: t,
        });
        assert_eq!(
            a.ledger.activity(p),
            None,
            "owner terminal idle leaves no blocking op guard"
        );

        a.notice(Notice::TerminalResult {
            session: p,
            event: JobEvent::Finished {
                session: p,
                id: JobId("main".into()),
                command: "/bin/zsh".into(),
                exit: JobExit::Exited(7),
                secs: 125,
                output: "bye\n".into(),
                inline: false,
                pty: true,
                kind: JobKind::Pty,
                files: Vec::new(),
                structured: None,
            },
        })
        .await;
        let why_done = a.ledger.activity(p).unwrap();
        assert!(why_done.ends_with(&format!("pending on {p}")), "{why_done}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why_done),
            turn: t,
        });
        assert_eq!(
            a.ledger.activity(p),
            None,
            "owner terminal exit leaves no blocking op guard"
        );

        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: p,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        let delivered: Vec<(String, String)> = seen
            .lock()
            .iter()
            .filter_map(|e| match e {
                AgentEvent::MessageDelivered {
                    session,
                    from,
                    text,
                    ..
                } if *session == p => Some((from.clone(), text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            delivered,
            [
                ("job main".to_owned(), "$ \ncursor: row 1 col 3".to_owned()),
                ("job main".to_owned(), "bye\n".to_owned()),
            ],
            "both idle and exit wake-ups delivered to the attached session"
        );
    }

    /// Regression (review #3): a deleted or unknown session must never be
    /// resurrected as a brand-new chat when a terminal idle/result wake arrives.
    #[tokio::test]
    async fn deleted_session_not_resurrected_by_terminal_wake() {
        let (_scratch, mut a) = agents_with(true).await;
        let deleted = SessionId::new();
        a.store
            .create_session(deleted, "openai/textonly", None, None, None)
            .await
            .unwrap();
        assert!(a.store.session(deleted).await.unwrap().is_some());
        a.store.delete_session(deleted).await.unwrap();
        assert!(a.store.session(deleted).await.unwrap().is_none());

        a.notice(Notice::TerminalIdle {
            session: deleted,
            event: JobEvent::Idle {
                session: deleted,
                id: JobId("main".into()),
                command: "/bin/zsh".into(),
                name: Some("main".into()),
                quiet_secs: 60,
                secs: 120,
                nudge: 1,
                user_typed_secs: None,
                output: "$ \n".into(),
                why: String::new(),
            },
        })
        .await;
        a.notice(Notice::TerminalResult {
            session: deleted,
            event: JobEvent::Finished {
                session: deleted,
                id: JobId("main".into()),
                command: "/bin/zsh".into(),
                exit: JobExit::Exited(0),
                secs: 125,
                output: "done\n".into(),
                inline: false,
                pty: true,
                kind: JobKind::Pty,
                files: Vec::new(),
                structured: None,
            },
        })
        .await;

        assert!(
            !a.sessions.contains_key(&deleted),
            "deleted session must not be spawned in memory"
        );
        assert!(
            a.store.session(deleted).await.unwrap().is_none(),
            "deleted session must not be resurrected in SQLite"
        );
        assert_eq!(a.ledger.activity(deleted), None);
    }

    /// Regression (review #5): incoming remote terminal wake-ups (`TerminalIdle`
    /// and `TerminalResult`) are redacted against the local vault before
    /// spilling, wrapping, or injecting into the watching session.
    #[tokio::test]
    async fn remote_terminal_wake_is_redacted_against_local_vault() {
        let (_scratch, mut a) = agents_with(true).await;
        let vault = Arc::new(
            secrets::Vault::open(&a.rt.data_dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let secret_val = "sk-local-vault-secret-9876543210";
        vault
            .set("local_api_key", secret_val, None, "test")
            .await
            .unwrap();
        a.auth.set_vault(Some(vault));

        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = Sink::spawn_with_mailbox(Sink(Arc::clone(&seen)), runtime::subscriber_mailbox());
        a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
        let (p, t) = in_turn(&mut a).await;

        a.notice(Notice::TerminalIdle {
            session: p,
            event: JobEvent::Idle {
                session: p,
                id: JobId("peer-1:main".into()),
                command: format!("export TOKEN={secret_val} && bash"),
                name: Some("main".into()),
                quiet_secs: 60,
                secs: 120,
                nudge: 1,
                user_typed_secs: None,
                output: format!("leaked={secret_val}\ncursor: row 2 col 1"),
                why: String::new(),
            },
        })
        .await;
        let why_idle = a.ledger.activity(p).unwrap();
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why_idle),
            turn: t,
        });

        a.notice(Notice::TerminalResult {
            session: p,
            event: JobEvent::Finished {
                session: p,
                id: JobId("peer-1:main".into()),
                command: format!("curl -H 'Authorization: {secret_val}'"),
                exit: JobExit::Exited(0),
                secs: 125,
                output: format!("response had {secret_val}"),
                inline: false,
                pty: true,
                kind: JobKind::Pty,
                files: Vec::new(),
                structured: None,
            },
        })
        .await;
        let why_done = a.ledger.activity(p).unwrap();
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why_done),
            turn: t,
        });

        let _ = sink
            .ask(AgentEvent::TitleChanged {
                session: p,
                title: String::new(),
                tags: Vec::new(),
            })
            .await;
        let delivered: Vec<String> = seen
            .lock()
            .iter()
            .filter_map(|e| match e {
                AgentEvent::MessageDelivered { session, text, .. } if *session == p => {
                    Some(text.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(delivered.len(), 2, "{delivered:?}");
        for text in &delivered {
            assert!(
                !text.contains(secret_val),
                "local vault secret leaked in terminal wake: {text}"
            );
            assert!(
                text.contains("local_api_key") || text.contains("[REDACTED"),
                "expected redacted marker in wake text: {text}"
            );
        }
    }

    /// An input no runner ever held (rejected attachment) leaves nothing pending.
    #[tokio::test]
    async fn routing_failure_releases_the_ticket() {
        let (_scratch, mut a) = agents().await;
        let (p, _) = in_turn(&mut a).await;
        let r = a
            .input(
                p,
                None,
                "x".into(),
                vec![PathBuf::from("/nonexistent/theuth.png")],
                None,
                InputOrigin::External,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert!(r.is_err(), "the caller learns the drop too (62 §3.3)");
        assert_eq!(a.ledger.activity(p), None);
    }

    /// A retried `SendInput` id routes once and answers with the same session;
    /// a fresh id routes again.
    #[tokio::test]
    async fn retried_input_id_routes_once() {
        let (_scratch, mut a) = agents().await;
        let (p, _) = in_turn(&mut a).await;
        let id = InputId::new();
        let sid = a
            .human_input(
                Some(p),
                Some(id),
                "x".into(),
                vec![],
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert_eq!(sid.unwrap(), p);
        a.last_input.clear();
        let sid = a
            .human_input(
                Some(p),
                Some(id),
                "x".into(),
                vec![],
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert_eq!(sid.unwrap(), p);
        assert!(a.last_input.is_empty(), "the retry routed nothing");
        let fresh = Some(InputId::new());
        a.human_input(
            Some(p),
            fresh,
            "x".into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        assert!(a.last_input.contains_key(&p), "a fresh id routes");
    }

    /// Server-side safeguard: attaching a terminal to a session injects its
    /// `[attached terminal …]` marker once into the next owner user message
    /// (unless that message already carries it), never duplicates across
    /// repeated `terminal_watch` calls, announces newly attached terminals
    /// separately, preserves pending announcements across failed sends, and
    /// ignores channel inputs.
    #[tokio::test]
    async fn attached_terminal_announces_once_and_dedupes_on_human_input() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;

        let delivered_texts = |a: &Agents| -> Vec<String> {
            a.parking
                .get(&p)
                .map(|held| {
                    held.iter()
                        .filter_map(|h| match h {
                            Held::Routed { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };

        // 0) Failed send (rejected file attachment) must NOT mark the attached terminal announced.
        a.record_attached_terminal(
            p,
            crate::attach::AttachedTerminal {
                id: "xeus:main".into(),
                title: "Build shell".into(),
                node: Some("Xeus".into()),
            },
        );
        let err = a
            .human_input(
                Some(p),
                Some(InputId::new()),
                "broken send".into(),
                vec![PathBuf::from("/nonexistent/theuth-attach-test.png")],
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert!(err.is_err(), "bad file must fail before marking announced");

        // Park routed inputs on `p` so every delivered `Held::Routed.text` is captured deterministically.
        a.parking.insert(p, Vec::new());

        // 1) First successful owner message (e.g. from regular chat pane) gets `[attached terminal …]`.
        a.human_input(
            Some(p),
            Some(InputId::new()),
            "what's going on here?".into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        let texts = delivered_texts(&a);
        assert_eq!(texts.len(), 1);
        let parsed = crate::attach::parse(&texts[0]);
        assert_eq!(parsed.refs.len(), 1);
        assert_eq!(parsed.refs[0].kind, crate::attach::Kind::Terminal);
        assert_eq!(parsed.refs[0].id, "xeus:main");
        assert_eq!(parsed.refs[0].title, "Build shell");
        assert!(
            parsed.refs[0].meta.contains("screen()"),
            "{:?}",
            parsed.refs[0]
        );
        assert_eq!(parsed.body, "what's going on here?");

        // 2) Re-attaching the same terminal (e.g. UI remount) and sending another plain message
        //    must NOT re-announce T1.
        a.record_attached_terminal(
            p,
            crate::attach::AttachedTerminal {
                id: "xeus:main".into(),
                title: "Build shell".into(),
                node: Some("Xeus".into()),
            },
        );
        a.human_input(
            Some(p),
            Some(InputId::new()),
            "run tests next".into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        let texts = delivered_texts(&a);
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[1], "run tests next");

        // 3) Attaching a second terminal T2 while the UI ALSO sends T2's marker must NOT duplicate
        //    T2, AND marks T2 announced so the following plain message does not re-inject it.
        a.record_attached_terminal(
            p,
            crate::attach::AttachedTerminal {
                id: "xeus:term-2".into(),
                title: "Logs".into(),
                node: Some("Xeus".into()),
            },
        );
        let ui_msg = "[attached terminal xeus:term-2 \"Logs\" · Xeus · sent from this terminal; read with screen() for context]\ncheck stderr";
        a.human_input(
            Some(p),
            Some(InputId::new()),
            ui_msg.into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        a.human_input(
            Some(p),
            Some(InputId::new()),
            "plain follow up".into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        let texts = delivered_texts(&a);
        assert_eq!(texts.len(), 4);
        assert_eq!(texts[2], ui_msg, "no duplicate when UI already attached T2");
        assert_eq!(
            texts[3], "plain follow up",
            "T2 already announced via UI message"
        );

        // 4) Closing/forgetting T1 and attaching it again announces T1 on the next owner message,
        //    and a channel input does NOT consume that announcement.
        a.forget_attached_terminal("xeus:main");
        a.record_attached_terminal(
            p,
            crate::attach::AttachedTerminal {
                id: "xeus:main".into(),
                title: "Fresh shell".into(),
                node: Some("Xeus".into()),
            },
        );
        a.human_input(
            Some(p),
            Some(InputId::new()),
            "from slack".into(),
            vec![],
            Some(ChannelOrigin {
                via: crate::communication::ChannelVia::Slack,
                chat: crate::communication::ChannelChat::Dm,
                from: None,
                title: None,
            }),
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        a.human_input(
            Some(p),
            Some(InputId::new()),
            "owner message".into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        let texts = delivered_texts(&a);
        assert_eq!(texts.len(), 6);
        assert_eq!(texts[4], "from slack", "channel inputs stay untouched");
        assert_eq!(crate::attach::terminal_ids(&texts[5]), vec!["xeus:main"]);
        assert_eq!(crate::attach::parse(&texts[5]).body, "owner message");
    }

    /// Parity check: an attached terminal's `<job_idle>` and `<job_result>`
    /// notices produce the exact same wrapped XML payload delivered to the
    /// session as a self-started PTY job's `Notice::JobIdle` /
    /// `Settle::FinishedWithResult`, and `JobCounts` feeds `SessionActivity.ptys`.
    #[tokio::test]
    async fn attached_terminal_wakeup_format_matches_own_pty_job() {
        let (_scratch, mut a) = agents_with(true).await;
        let (own_s, _) = in_turn(&mut a).await;
        let (att_s, _) = in_turn(&mut a).await;
        a.parking.insert(own_s, Vec::new());
        a.parking.insert(att_s, Vec::new());

        let op = tools::Operation {
            id: tools::Activity::untracked(own_s, tools::Kind::Command("pty")).id(),
            owner: own_s,
            kind: tools::Kind::Command("pty"),
        };
        a.ledger.admit_op(&op);

        // 1) `<job_idle>` parity: Notice::JobIdle vs Notice::TerminalIdle.
        let idle_ev = |session| JobEvent::Idle {
            session,
            id: JobId("t1".into()),
            command: "/bin/zsh -l".into(),
            name: Some("build".into()),
            quiet_secs: 60,
            secs: 120,
            nudge: 1,
            user_typed_secs: None,
            output: "$ \ncursor: row 1 col 3".into(),
            why: "foreground shell idle".into(),
        };
        a.notice(Notice::JobIdle {
            op: op.id,
            event: idle_ev(own_s),
        })
        .await;
        a.notice(Notice::TerminalIdle {
            session: att_s,
            event: idle_ev(att_s),
        })
        .await;

        // 2) `<job_result>` parity: Settle::FinishedWithResult vs Notice::TerminalResult.
        let fin_ev = |session| JobEvent::Finished {
            session,
            id: JobId("t1".into()),
            command: "/bin/zsh -l".into(),
            exit: JobExit::Exited(0),
            secs: 125,
            output: "done\n".into(),
            inline: false,
            pty: true,
            kind: JobKind::Pty,
            files: Vec::new(),
            structured: None,
        };
        a.settle(Settle::FinishedWithResult {
            op: op.id,
            result: fin_ev(own_s),
        })
        .await;
        a.notice(Notice::TerminalResult {
            session: att_s,
            event: fin_ev(att_s),
        })
        .await;

        let routed = |a: &Agents, s: SessionId| -> Vec<String> {
            a.parking
                .get(&s)
                .unwrap()
                .iter()
                .filter_map(|h| match h {
                    Held::Routed { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        };
        let own_texts = routed(&a, own_s);
        let att_texts = routed(&a, att_s);
        assert_eq!(own_texts.len(), 2);
        assert_eq!(att_texts.len(), 2);
        assert_eq!(
            own_texts[0], att_texts[0],
            "attached <job_idle> must match self-started <job_idle>"
        );
        assert_eq!(
            own_texts[1], att_texts[1],
            "attached <job_result> must match self-started <job_result>"
        );
        assert!(att_texts[0].contains("<job_idle "), "{}", att_texts[0]);
        assert!(att_texts[1].contains("<job_result "), "{}", att_texts[1]);
    }

    /// Promoted MCP tool calls carry `files` and `structured` through
    /// `Settle::FinishedWithResult` into the routed `<job_result>` input.
    #[tokio::test]
    async fn promoted_job_result_delivers_files_and_structured() {
        let (_scratch, mut a) = agents_with(true).await;
        let (s, _) = in_turn(&mut a).await;
        a.parking.insert(s, Vec::new());

        let op = tools::Operation {
            id: tools::Activity::untracked(s, tools::Kind::Command("genmedia")).id(),
            owner: s,
            kind: tools::Kind::Command("genmedia"),
        };
        a.ledger.admit_op(&op);

        let img = PathBuf::from("/tmp/mcp/images/frame.png");
        let structured = serde_json::json!({
            "media": [{"kind": "video", "path": "/tmp/mcp/media/clip.mp4"}]
        });
        a.settle(Settle::FinishedWithResult {
            op: op.id,
            result: JobEvent::Finished {
                session: s,
                id: JobId("j1".into()),
                command: "genmedia_video".into(),
                exit: JobExit::Exited(0),
                secs: 12,
                output: "generated".into(),
                inline: false,
                pty: false,
                kind: JobKind::Promoted,
                files: vec![img.clone()],
                structured: Some(structured.clone()),
            },
        })
        .await;

        let held = a.parking.get(&s).unwrap();
        assert_eq!(held.len(), 1);
        match &held[0] {
            Held::Routed { text, files, .. } => {
                assert!(text.contains("<job_result "), "{text}");
                assert!(text.contains("tool=\"genmedia_video\""), "{text}");
                assert!(text.contains("generated"), "{text}");
                assert!(text.contains(&structured.to_string()), "{text}");
                assert_eq!(files, &vec![img]);
            }
            _ => panic!("expected Held::Routed"),
        }
    }

    /// 62 §3.2: a root whose model is idle but that owns a running PTY is
    /// `Idle, ptys: 1, live: true` — the job, not the model, marks it as
    /// working. (`JobCounts` is fed as a synthetic reply: no `Jobs` actor is
    /// registered in this harness.)
    #[tokio::test]
    async fn activity_counts_a_pty_on_an_idle_root() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let counts = HashMap::from([(root, (0u16, 1u16))]);
        let act = a.view().assemble_activity(&[root], &counts).await;
        let act = &act[&root];
        assert_eq!(act.state, AgentState::Idle);
        assert_eq!((act.jobs, act.ptys, act.children), (0, 1, 0));
        assert!(act.live);
        assert!(
            act.last_active.is_some(),
            "a cold row falls back to `updated_at`"
        );
        assert!(act.turn_started_at.is_none());
    }

    /// 130 E2: `waiting_since_ms` is the approval's arrival while the state is
    /// `approval`, gone once it resolves, and on the wire as a plain number.
    #[tokio::test]
    async fn activity_waiting_since_follows_the_pending_approval() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.approvals.insert(
            root,
            (ApprovalId(uuid::Uuid::now_v7()), "bash".into(), 4_200),
        );
        let act = a.view().assemble_activity(&[root], &HashMap::new()).await;
        assert_eq!(
            act[&root].state,
            AgentState::Approval {
                tool: "bash".into()
            }
        );
        assert_eq!(act[&root].waiting_since_ms, Some(4_200));
        let v = serde_json::to_value(&act[&root]).unwrap();
        assert_eq!(v["waiting_since_ms"], 4_200);
        a.approvals.clear();
        let act = a.view().assemble_activity(&[root], &HashMap::new()).await;
        assert_eq!(
            act[&root].waiting_since_ms, None,
            "cleared when the state leaves"
        );
        let pre130: SessionActivity =
            serde_json::from_value(serde_json::json!({ "state": { "state": "idle" }, "last_active": null, "turn_started_at": null, "jobs": 0, "ptys": 0, "children": 0, "asks": null, "live": false })).unwrap();
        assert_eq!(
            pre130.waiting_since_ms, None,
            "an older engine's row still parses"
        );
    }

    /// WAKE-LIVE-CHILD D4: `ActivityOf` answers exactly the asked ids — a cold
    /// child included (its `last_active` from the store) — and nothing else.
    #[tokio::test]
    async fn activity_of_returns_rows_for_the_asked_ids() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        a.sessions.remove(&child);
        a.running.insert(root);
        let rows = a.view().activity_for(&[root, child]).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[&root].state, AgentState::Running);
        assert!(rows[&root].live && !rows[&child].live);
        assert!(
            rows[&child].last_active.is_some(),
            "cold: the store's updated_at"
        );
        assert!(a.view().activity_for(&[]).await.is_empty());
    }

    /// 62 §3.2: `ListActivity` lists every root, cold or not, and a child only
    /// while it has an actor or a job; a live child counts toward its root.
    #[tokio::test]
    async fn list_activity_keeps_cold_roots_and_drops_cold_children() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (cold_root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let cold_child = SessionId::new();
        let live_child = SessionId::new();
        for (id, name) in [(cold_child, "cold"), (live_child, "live")] {
            a.session(Some(id), Some((root, name)), None, (None, None))
                .await
                .unwrap();
        }
        // Going cold: the actor is gone, the row stays.
        a.sessions.remove(&cold_root);
        a.sessions.remove(&cold_child);

        let rows = a.view().activity_rows().await;
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        assert!(ids.contains(&root) && ids.contains(&cold_root));
        assert!(ids.contains(&live_child) && !ids.contains(&cold_child));
        let by_id: HashMap<SessionId, &AgentInfo> = rows.iter().map(|r| (r.id, r)).collect();
        assert_eq!((by_id[&root].depth, by_id[&root].parent), (0, root));
        assert_eq!(
            (by_id[&live_child].depth, by_id[&live_child].parent),
            (1, root)
        );
        assert!(by_id[&root].activity.live && !by_id[&cold_root].activity.live);
        assert_eq!(by_id[&root].activity.children, 1);
        // Pre-order: a child right after its root.
        let at = |id| ids.iter().position(|x| *x == id).unwrap();
        assert_eq!(at(live_child), at(root) + 1);
    }

    /// `ListSessions` stamps each row with the live `running` set: a running
    /// child is `running` while its idle root is not.
    #[tokio::test]
    async fn list_sessions_stamps_running() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        a.running.insert(child);
        let rows = Agents::spawn(a).ask(ListSessions).await.unwrap();
        let running = |id| rows.iter().find(|r| r.id == id).unwrap().running;
        assert!(running(child) && !running(root));
    }

    /// 176 E5: a read never holds the mailbox for its I/O. Every
    /// `session`/`list_sessions`/`descendants` read is stalled 1 s
    /// (`Store::set_read_delay`); while `ListActivity`, `ListAgents` or
    /// `LoadSession` is in flight, `GetCompactStyle` answers in < 100 ms and
    /// before it. Shown to fail without E1: with those three handlers made
    /// to await their reads inline again (the pre-176 shape), it failed at
    /// its first case — "ListActivity: GetCompactStyle took 953.556083ms".
    #[tokio::test]
    async fn trivial_ask_answers_while_a_read_is_in_flight() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.session(
            Some(SessionId::new()),
            Some((root, "kid")),
            None,
            (None, None),
        )
        .await
        .unwrap();
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        store.set_read_delay(Duration::from_secs(1));
        for which in ["ListActivity", "ListAgents", "LoadSession"] {
            let reader = {
                let agents = agents.clone();
                tokio::spawn(async move {
                    match which {
                        "ListActivity" => {
                            assert!(!agents.ask(ListActivity).await.unwrap().is_empty())
                        }
                        "ListAgents" => {
                            let rows = agents.ask(ListAgents { session: root }).await.unwrap();
                            assert_eq!(rows.len(), 1);
                        }
                        _ => {
                            let load = LoadSession {
                                session: root,
                                before: None,
                                limit: None,
                                settled_only: false,
                            };
                            agents.ask(load).await.unwrap();
                        }
                    }
                    Instant::now()
                })
            };
            // The read is in the mailbox (and, inline, would be mid-stall).
            tokio::time::sleep(Duration::from_millis(50)).await;
            let asked = Instant::now();
            agents.ask(GetCompactStyle).await.unwrap();
            let answered = Instant::now();
            let read_done = reader.await.unwrap();
            assert!(
                answered - asked < Duration::from_millis(100),
                "{which}: GetCompactStyle took {:?}",
                answered - asked
            );
            assert!(answered < read_done, "{which}: answered after the read");
            assert!(
                read_done - asked >= Duration::from_millis(900),
                "{which}: the read was not stalled"
            );
        }
    }

    /// 62 §0.2, §3.3: `Running` names roots only — a running child is never
    /// swept in, but makes its idle root count; a dry run fills `before` and
    /// routes nothing.
    #[tokio::test]
    async fn broadcast_running_selects_roots_and_dry_run_sends_nothing() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        // An idle root: live, but not `Running`.
        a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        // An idle root whose child runs: selected as a root, the child never.
        let (parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let busy_kid = SessionId::new();
        a.session(Some(busy_kid), Some((parent, "busy")), None, (None, None))
            .await
            .unwrap();
        a.running.insert(root);
        a.running.insert(child);
        a.running.insert(busy_kid);

        let receipt = a
            .broadcast(BroadcastRequest {
                targets: BroadcastTargets::Running,
                text: "stop touching Cargo.lock".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                dry_run: true,
            })
            .await
            .unwrap();
        let ids: HashSet<SessionId> = receipt.rows.iter().map(|r| r.session).collect();
        assert_eq!(
            ids,
            HashSet::from([root, parent]),
            "running children and the idle root excluded; an idle root with a running child included"
        );
        let row = receipt.rows.iter().find(|r| r.session == root).unwrap();
        let idle_parent = receipt.rows.iter().find(|r| r.session == parent).unwrap();
        assert_eq!(idle_parent.before.state, AgentState::Idle);
        assert_eq!(row.before.state, AgentState::Running);
        assert!(row.before.live && row.parent.is_none());
        assert_eq!(
            row.outcome,
            BroadcastOutcome::Skipped {
                reason: "dry run".into()
            }
        );
        assert!(a.last_input.is_empty(), "a dry run routes no input");
    }

    /// `Running` = the desktop "Running roots" chip: a root counts when it or
    /// any descendant subagent is active (turn, approval, reply wait, job or
    /// PTY); advisors don't count and a subagent is never itself selected.
    #[test]
    fn broadcast_running_follows_active_descendants() {
        let summary = |id: SessionId, parent: Option<SessionId>| {
            let mut r: SessionSummary = serde_json::from_value(serde_json::json!({
                "id": id,
                "created_at": Utc::now(),
                "updated_at": Utc::now(),
                "title": "t",
                "model": "m",
            }))
            .unwrap();
            r.parent = parent;
            r
        };
        let act = |state: AgentState, jobs: u16, ptys: u16| SessionActivity {
            state,
            jobs,
            ptys,
            live: true,
            ..SessionActivity::default()
        };
        let ids: Vec<SessionId> = (0..12).map(|_| SessionId::new()).collect();
        let [
            run_root,
            kid_root,
            kid,
            pty_root,
            mid,
            pty_grandchild,
            job_root,
            job_kid,
            quiet_root,
            quiet_a,
            quiet_b,
            adv_root,
        ] = ids[..]
        else {
            unreachable!()
        };
        let advisor = SessionId::new();
        let mut adv = summary(advisor, Some(adv_root));
        adv.kind = SessionKind::Advisor;
        let rows = vec![
            summary(run_root, None),
            summary(kid_root, None),
            summary(kid, Some(kid_root)),
            summary(pty_root, None),
            summary(mid, Some(pty_root)),
            summary(pty_grandchild, Some(mid)),
            summary(job_root, None),
            summary(job_kid, Some(job_root)),
            summary(quiet_root, None),
            summary(quiet_a, Some(quiet_root)),
            summary(quiet_b, Some(quiet_root)),
            summary(adv_root, None),
            adv,
        ];
        let activity: HashMap<SessionId, SessionActivity> = [
            (run_root, act(AgentState::Running, 0, 0)),
            (kid_root, act(AgentState::Idle, 0, 0)),
            (kid, act(AgentState::Running, 0, 0)),
            (pty_root, act(AgentState::Idle, 0, 0)),
            (mid, act(AgentState::Idle, 0, 0)),
            (pty_grandchild, act(AgentState::Idle, 0, 1)),
            (job_root, act(AgentState::Idle, 0, 0)),
            (job_kid, act(AgentState::Cancelled, 2, 0)),
            (quiet_root, act(AgentState::Idle, 0, 0)),
            (quiet_a, act(AgentState::Idle, 0, 0)),
            (quiet_b, act(AgentState::Cancelled, 0, 0)),
            (adv_root, act(AgentState::Idle, 0, 0)),
            (advisor, act(AgentState::Running, 0, 0)),
        ]
        .into_iter()
        .collect();
        let got = super::running_roots(&rows, &activity);
        assert_eq!(
            got,
            HashSet::from([run_root, kid_root, pty_root, job_root]),
            "running root, running child, PTY grandchild, job child; not the \
             quiet tree nor the root whose only active member is its advisor"
        );
        for sub in [kid, mid, pty_grandchild, job_kid, advisor] {
            assert!(!got.contains(&sub), "a subagent is never selected");
        }
    }

    /// 62 §3.3 step 4: a busy recipient queues (with the chosen delivery), an
    /// idle one starts, an unknown id is one failed row, and the loop never
    /// stops early. Above the cap nothing is sent at all.
    #[tokio::test]
    async fn broadcast_rows_queue_start_fail_and_cap() {
        let (_scratch, mut a) = agents().await;
        let (busy, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (idle, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let unknown = SessionId::new();
        a.running.insert(busy);

        let req = BroadcastRequest {
            targets: BroadcastTargets::Sessions {
                ids: vec![unknown, busy, idle, busy],
            },
            text: "hello all".into(),
            files: Vec::new(),
            delivery: Delivery::NextTurn,
            dry_run: false,
        };
        let receipt = a.broadcast(req.clone()).await.unwrap();
        assert_eq!(receipt.rows.len(), 3, "duplicates collapse, order kept");
        assert_eq!(
            receipt.rows[0].outcome,
            BroadcastOutcome::Failed {
                error: "unknown session".into()
            }
        );
        assert!(matches!(
            receipt.rows[1].outcome,
            BroadcastOutcome::Queued {
                delivery: Delivery::NextTurn,
                ..
            }
        ));
        assert_eq!(receipt.rows[2].outcome, BroadcastOutcome::Started);
        assert!(a.last_input.contains_key(&busy) && a.last_input.contains_key(&idle));

        let mut cfg = AgentConfig::default();
        cfg.broadcast.max_targets = 1;
        a.cfg = Arc::new(cfg);
        a.last_input.clear();
        let err = a.broadcast(req).await.unwrap_err();
        assert_eq!(err, "too many targets (2 > 1)");
        assert!(a.last_input.is_empty(), "refused before any send");
    }

    /// Broadcast delivers attached files to every target session — both idle
    /// sessions (persisted on the opened turn's user message via the normal
    /// `attachment_part` path) and busy sessions (if rejected by `check_files`,
    /// every row reports a failure without panicking).
    #[tokio::test]
    async fn broadcast_delivers_attachments_to_every_recipient() {
        let (scratch, mut a) = agents().await;
        let (s1, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (s2, _) = a.session(None, None, None, (None, None)).await.unwrap();

        let note = scratch.path().join("brief.txt");
        std::fs::write(&note, "shared broadcast attachment body\n").unwrap();
        let pdf = scratch.path().join("spec.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n1 0 obj<<>>endobj\n%%EOF\n").unwrap();

        let receipt = a
            .broadcast(BroadcastRequest {
                targets: BroadcastTargets::Sessions { ids: vec![s1, s2] },
                text: "please review".into(),
                files: vec![note.clone(), pdf.clone()],
                delivery: Delivery::Steer,
                dry_run: false,
            })
            .await
            .unwrap();
        assert_eq!(receipt.rows.len(), 2);
        for row in &receipt.rows {
            assert_eq!(row.outcome, BroadcastOutcome::Started);
        }

        // Wait for both session actors to persist their opener user message.
        for sid in [s1, s2] {
            let mut persisted = None;
            for _ in 0..200 {
                let msgs = a.store.messages(sid).await.unwrap();
                if let Some((_, msg)) = msgs
                    .into_iter()
                    .find(|(_, m)| m.role == genai::chat::ChatRole::User)
                {
                    persisted = Some(msg);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let msg = persisted.expect("recipient persisted broadcast user message");
            let parts = msg.content.parts();
            assert!(
                parts.iter().any(|p| matches!(p, genai::chat::ContentPart::Text(t) if t.contains("please review") && t.contains("[broadcast "))),
                "recipient {sid} missing broadcast text part"
            );
            assert!(
                parts.iter().any(|p| matches!(p, genai::chat::ContentPart::Text(t) if t.contains("shared broadcast attachment body"))),
                "recipient {sid} missing inlined text attachment"
            );
            assert!(
                parts.iter().any(|p| matches!(p, genai::chat::ContentPart::Binary(b) if b.content_type == "application/pdf")),
                "recipient {sid} missing binary PDF attachment"
            );
        }
    }

    /// A rename or delete that has replied is visible to the very next search:
    /// it may still be `indexing`, but never `ready` from the previous rows.
    /// The actor is not subscribed to its own events here, so only the bump
    /// taken before the reply can make this pass.
    #[tokio::test]
    async fn mutation_reply_precedes_search_staleness() {
        use ::search::PageState;
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        store.set_title(id, "deploy checklist").await.unwrap();

        let page = |q: &'static str| {
            agents.ask(SearchSessionPage {
                query: q.to_owned(),
                limit: None,
            })
        };
        let settled = |q: &'static str| async move {
            for _ in 0..200 {
                let p = page(q).await.unwrap();
                if p.state != PageState::Indexing {
                    return p;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("build never published");
        };
        assert_eq!(settled("deploy").await.hits.len(), 1, "warm index");

        agents
            .ask(RenameSession {
                session: id,
                title: "release notes".into(),
            })
            .await
            .unwrap();
        let next = page("deploy").await.unwrap();
        assert!(
            next.state == PageState::Indexing || next.hits.is_empty(),
            "stale title served after rename replied: {next:?}"
        );
        assert_eq!(settled("release").await.hits.len(), 1);
        assert_eq!(settled("deploy").await.hits.len(), 0);

        agents.ask(DeleteSession { session: id }).await.unwrap();
        let next = page("release").await.unwrap();
        assert!(
            next.state == PageState::Indexing || next.hits.is_empty(),
            "deleted session served after delete replied: {next:?}"
        );
        assert_eq!(settled("release").await.hits.len(), 0);
    }

    /// 212 §11: a harness rename (`RenameSession`) leaves the title guard alone; only a
    /// user's (`UserRenameSession`, the `rename_session` RPC) sets `user_titled`.
    #[tokio::test]
    async fn only_a_user_rename_guards_the_title() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        agents
            .ask(RenameSession {
                session: id,
                title: "Harness title".into(),
            })
            .await
            .unwrap();
        assert!(!store.title_guard(id).await.unwrap().user_titled);
        agents
            .ask(UserRenameSession {
                session: id,
                title: " Mine ".into(),
            })
            .await
            .unwrap();
        assert!(store.title_guard(id).await.unwrap().user_titled);
        assert_eq!(store.session(id).await.unwrap().unwrap().title, "Mine");
    }

    /// The handler's `Err(String)` of an `ask` (kameo lifts it into
    /// `SendError::HandlerError`); panics on `Ok` or a transport failure.
    fn refused<T: std::fmt::Debug, M>(r: Result<T, SendError<M, String>>) -> String {
        match r {
            Err(SendError::HandlerError(e)) => e,
            Ok(v) => panic!("expected a refusal, got {v:?}"),
            Err(e) => panic!("send failed: {e}"),
        }
    }

    /// `CreateSession` for a private root through a spawned supervisor. No
    /// tool registry runs in these tests, so the participant barrier is
    /// bypassed (`Agents::registry` → `Ok(None)` under `cfg(test)`); the
    /// barrier itself is covered by the tools crate.
    async fn open_private(
        agents: &ActorRef<Agents>,
        peer: u64,
        closed: CancellationToken,
    ) -> SessionOpen {
        agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    retention: Retention::Private,
                    project: Some("ops".into()),
                    view: Some("v1".into()),
                    ..Default::default()
                },
                peer: Some((peer, closed)),
            })
            .await
            .unwrap()
    }

    /// 137 §11.3: the Settings → Memory writer persists every key, updates the
    /// live config and refuses out-of-range values.
    #[tokio::test]
    async fn endless_settings_round_trip_and_validate() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);
        let before = agents.ask(GetEndlessSettings).await.unwrap();
        assert_eq!(before.view_bytes, EndlessConfig::default().view_bytes);
        let mut want = before.clone();
        want.default_chat = true;
        want.view_bytes = 96_000;
        want.slack = 0.25;
        let got = agents
            .ask(SetEndlessSettings {
                config: want.clone(),
            })
            .await
            .unwrap();
        assert!(got.default_chat && got.view_bytes == 96_000);
        let live = agents.ask(GetEndlessSettings).await.unwrap();
        assert!(live.default_chat && live.view_bytes == 96_000 && live.slack == 0.25);
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        for needle in [
            "endless:",
            "default_chat: true",
            "view_bytes: 96000",
            "slack: 0.25",
            "meeting_view_bytes:",
            "backfill_max_units:",
            "model: null",
        ] {
            assert!(yaml.contains(needle), "{needle} in {yaml}");
        }
        // A new chat now starts endless by default.
        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: open.session,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Endless
        );
        let mut bad = want.clone();
        bad.view_bytes = 1_000;
        let e = agents
            .ask(SetEndlessSettings { config: bad })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("view_bytes"), "{e}");
    }

    /// 235 §8: `SetLogSettings` validates ranges, persists all 10 `agent.log.*`
    /// keys to `config.yaml`, updates live state, and keeps default session
    /// creation on `epochs` (never `log`).
    #[tokio::test]
    async fn log_settings_round_trip_and_validate() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);
        let before = agents.ask(GetLogSettings).await.unwrap();
        assert_eq!(before, LogConfig::default());

        let mut want = before.clone();
        want.trigram = false;
        want.index_cap_chars = 32_768;
        want.marker_turns = 12;
        want.marker_bytes = 400;
        want.view_bytes = 24_000;
        want.prefetch_bytes = 1_000;
        want.query_ms = 3_000;
        want.query_rows = 100;
        want.query_bytes = 32_000;

        let got = agents
            .ask(SetLogSettings {
                config: want.clone(),
            })
            .await
            .unwrap();
        assert_eq!(got, want);
        let live = agents.ask(GetLogSettings).await.unwrap();
        assert_eq!(live, want);

        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        for needle in [
            "log:",
            "index: true",
            "trigram: false",
            "index_cap_chars: 32768",
            "marker_turns: 12",
            "marker_bytes: 400",
            "view_bytes: 24000",
            "prefetch_bytes: 1000",
            "query_ms: 3000",
            "query_rows: 100",
            "query_bytes: 32000",
        ] {
            assert!(yaml.contains(needle), "{needle} in {yaml}");
        }

        // Default resolution never becomes `log`.
        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: open.session,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Epochs
        );

        // Invalid ranges are refused and leave live settings unchanged.
        let mut bad = want.clone();
        bad.view_bytes = 1_000;
        let e = agents
            .ask(SetLogSettings { config: bad })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("view_bytes"), "{e}");
        assert_eq!(agents.ask(GetLogSettings).await.unwrap(), want);

        // Private sessions and external harnesses refuse `MemoryMode::Log` (235 B3).
        let priv_err = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    retention: Retention::Private,
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            priv_err.contains("log mode needs the on-disk index; private sessions cannot use it"),
            "{priv_err}"
        );

        let ext_err = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    harness: Some("claude".into()),
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(ext_err.contains("external harness"), "{ext_err}");

        // Status RPC returns valid status even when disabled in bare test agents.
        let status = agents.ask(GetLogIndexStatus).await.unwrap();
        assert_eq!(status.state, crate::log_index::LogIndexState::Off);
    }

    /// Per-kind `memory_defaults_get/set` round-trips, persists `agent.memory_default.*`,
    /// mirrors legacy `agent.endless.default_*` booleans both ways, and never clobbers
    /// a `Log` default when unrelated `endless_settings_set` keys are saved.
    #[tokio::test]
    async fn memory_defaults_round_trip_and_legacy_mirroring() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);

        // Initial defaults: chat=epochs, desk=log, meeting=epochs, subagent=None (unset).
        assert_eq!(
            agents.ask(GetMemoryDefaults).await.unwrap(),
            MemoryDefaults {
                chat: MemoryMode::Epochs,
                desk: MemoryMode::Log,
                meeting: MemoryMode::Epochs,
                subagent: None,
            }
        );

        // Save Log for chat & meeting, Epochs for desk & subagent.
        let want = MemoryDefaults {
            chat: MemoryMode::Log,
            desk: MemoryMode::Epochs,
            meeting: MemoryMode::Log,
            subagent: Some(MemoryMode::Epochs),
        };
        let got = agents
            .ask(SetMemoryDefaults { defaults: want })
            .await
            .unwrap();
        assert_eq!(got, want);
        assert_eq!(agents.ask(GetMemoryDefaults).await.unwrap(), want);

        // Legacy booleans mirrored: only Endless maps to true; Log & Epochs map to false.
        let endless = agents.ask(GetEndlessSettings).await.unwrap();
        assert!(!endless.default_chat);
        assert!(!endless.default_desk);
        assert!(!endless.default_meeting);

        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        for needle in [
            "memory_default:",
            "chat: log",
            "desk: epochs",
            "meeting: log",
            "subagent: epochs",
            "default_chat: false",
            "default_desk: false",
            "default_meeting: false",
        ] {
            assert!(yaml.contains(needle), "{needle} in {yaml}");
        }
        // Persisted YAML reloads to the exact same resolved defaults.
        let reloaded: AgentConfig = {
            use figment::providers::{Format as _, Yaml};
            figment::Figment::new()
                .merge(Yaml::file(dir.join("config.yaml")))
                .extract_inner("agent")
                .unwrap()
        };
        assert_eq!(reloaded.memory_default.resolve(&reloaded.endless), want);

        // Saving an unrelated endless setting (view_bytes) must NOT clobber the Log defaults.
        let mut updated_endless = endless.clone();
        updated_endless.view_bytes = 96_000;
        agents
            .ask(SetEndlessSettings {
                config: updated_endless.clone(),
            })
            .await
            .unwrap();
        assert_eq!(agents.ask(GetMemoryDefaults).await.unwrap(), want);

        // An older client changing `default_chat` false -> true updates `memory_default.chat`
        // to Endless (live + YAML) while leaving `meeting: Log` untouched.
        let mut old_client = updated_endless.clone();
        old_client.default_chat = true;
        agents
            .ask(SetEndlessSettings {
                config: old_client.clone(),
            })
            .await
            .unwrap();
        let after_old_on = MemoryDefaults {
            chat: MemoryMode::Endless,
            desk: MemoryMode::Epochs,
            meeting: MemoryMode::Log,
            subagent: Some(MemoryMode::Epochs),
        };
        assert_eq!(agents.ask(GetMemoryDefaults).await.unwrap(), after_old_on);
        let yaml_on = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml_on.contains("chat: endless"), "{yaml_on}");
        assert!(yaml_on.contains("meeting: log"), "{yaml_on}");

        // Toggling `default_chat` back true -> false moves `memory_default.chat` to Epochs.
        old_client.default_chat = false;
        agents
            .ask(SetEndlessSettings { config: old_client })
            .await
            .unwrap();
        assert_eq!(
            agents.ask(GetMemoryDefaults).await.unwrap(),
            MemoryDefaults {
                chat: MemoryMode::Epochs,
                desk: MemoryMode::Epochs,
                meeting: MemoryMode::Log,
                subagent: Some(MemoryMode::Epochs),
            }
        );
        let yaml_off = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml_off.contains("chat: epochs"), "{yaml_off}");
        assert!(yaml_off.contains("meeting: log"), "{yaml_off}");

        // Saving a Log default is allowed even when `agent.log.index` is false.
        let mut log_cfg = agents.ask(GetLogSettings).await.unwrap();
        log_cfg.index = false;
        agents
            .ask(SetLogSettings { config: log_cfg })
            .await
            .unwrap();
        let saved_while_off = MemoryDefaults {
            chat: MemoryMode::Log,
            desk: MemoryMode::Log,
            meeting: MemoryMode::Log,
            subagent: Some(MemoryMode::Log),
        };
        assert_eq!(
            agents
                .ask(SetMemoryDefaults {
                    defaults: saved_while_off,
                })
                .await
                .unwrap(),
            saved_while_off
        );
    }

    /// Per-kind default resolution in `CreateSession` and `NewRootSession`:
    /// - chat default `Log` creates a `Log` session;
    /// - `NewRootSession` applies `defaults.chat` (including fallbacks);
    /// - private + default `Log` falls back to `Epochs` (explicit private `Log` still errors);
    /// - `log.index = false` + default `Log` falls back to `Epochs` (explicit `Log` still errors);
    /// - external harness ignores defaults.
    #[tokio::test]
    async fn memory_defaults_session_resolution() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);

        // Set default chat mode to Log (with log.index = true by default).
        agents
            .ask(SetMemoryDefaults {
                defaults: MemoryDefaults {
                    chat: MemoryMode::Log,
                    desk: MemoryMode::Endless,
                    meeting: MemoryMode::Epochs,
                    subagent: None,
                },
            })
            .await
            .unwrap();

        // 1. Durable CreateSession without explicit memory -> Log.
        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: open.session,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Log
        );

        // 2. NewRootSession applies defaults.chat -> Log.
        let root_log = agents
            .ask(NewRootSession {
                cwd: None,
                scope: PeerScope::Owner,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery { session: root_log })
                .await
                .unwrap()
                .mode,
            MemoryMode::Log
        );

        // 3. Private session without explicit memory + default Log -> falls back to Epochs.
        let priv_open = open_private(&agents, 42, CancellationToken::new()).await;
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: priv_open.session,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Epochs
        );

        // 4. Explicit private Log still errors (B3).
        let priv_err = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    retention: Retention::Private,
                    view: Some("v1".into()),
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: Some((43, CancellationToken::new())),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            priv_err.contains("log mode needs the on-disk index; private sessions cannot use it"),
            "{priv_err}"
        );

        // 5. External harness ignores the Log default (only explicit Some(Log) is refused).
        #[cfg(not(target_os = "ios"))]
        {
            let _log_path = install_py_fake_harness(&dir);
            let ext_open = agents
                .ask(CreateSession {
                    options: crate::CreateSessionOptions {
                        harness: Some("pyfake".into()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap();
            assert_eq!(ext_open.retention, Retention::Durable);
        }

        // 6. Turning log.index off makes default Log fall back to Epochs for both
        //    CreateSession and NewRootSession, while explicit Some(Log) still errors.
        let mut log_cfg = agents.ask(GetLogSettings).await.unwrap();
        log_cfg.index = false;
        agents
            .ask(SetLogSettings { config: log_cfg })
            .await
            .unwrap();

        let fallback_open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: fallback_open.session,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Epochs
        );

        let fallback_root = agents
            .ask(NewRootSession {
                cwd: None,
                scope: PeerScope::Owner,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: fallback_root,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Epochs
        );

        let explicit_err = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(explicit_err.contains("log index is off"), "{explicit_err}");

        // 7. NewRootSession also picks up Endless default.
        agents
            .ask(SetMemoryDefaults {
                defaults: MemoryDefaults {
                    chat: MemoryMode::Endless,
                    desk: MemoryMode::Endless,
                    meeting: MemoryMode::Epochs,
                    subagent: None,
                },
            })
            .await
            .unwrap();
        let root_endless = agents
            .ask(NewRootSession {
                cwd: None,
                scope: PeerScope::Owner,
            })
            .await
            .unwrap();
        assert_eq!(
            agents
                .ask(SessionMemoryQuery {
                    session: root_endless,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Endless
        );
    }

    /// Native subagents (`SpawnChild`) default to classic `MemoryMode::Epochs`
    /// even when spawned from a `MemoryMode::Log` desk, and per-session
    /// `SetSessionMemory` still overrides them.
    #[tokio::test]
    async fn spawned_subagent_defaults_to_epochs_and_allows_memory_override() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);

        // Open a desk session (defaulting to Log) and mark it as a desk.
        let desk = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        store.set_desk(desk, Some("ops")).await.unwrap();
        assert_eq!(store.session_memory(desk).await.unwrap(), MemoryMode::Log);

        // Spawn a native theuth subagent under the Log desk: defaults to Epochs.
        let (_, child, _) = agents
            .ask(spawn(desk, "worker", "check something"))
            .await
            .unwrap();
        assert_eq!(
            store.session_memory(child).await.unwrap(),
            MemoryMode::Epochs
        );

        // Per-session `set_session_memory` override still wins on the subagent.
        store
            .set_session_memory(child, MemoryMode::Log)
            .await
            .unwrap();
        assert_eq!(store.session_memory(child).await.unwrap(), MemoryMode::Log);
    }

    /// Native subagents (`SpawnChild`) start in `agent.memory_default.subagent`
    /// (with `Log` → `Epochs` degradation when the log index is off), without
    /// inheriting their parent's context mode.
    #[tokio::test]
    async fn spawned_subagent_uses_configured_memory_default() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);

        // Parent in Epochs; configure `agent.memory_default.subagent: log` with log index on.
        let parent = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Epochs),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        assert_eq!(
            store.session_memory(parent).await.unwrap(),
            MemoryMode::Epochs
        );

        agents
            .ask(SetMemoryDefaults {
                defaults: MemoryDefaults {
                    chat: MemoryMode::Epochs,
                    desk: MemoryMode::Log,
                    meeting: MemoryMode::Epochs,
                    subagent: Some(MemoryMode::Log),
                },
            })
            .await
            .unwrap();

        let (_, child_log, _) = agents
            .ask(spawn(parent, "worker-log", "check something"))
            .await
            .unwrap();
        assert_eq!(
            store.session_memory(child_log).await.unwrap(),
            MemoryMode::Log
        );

        // When `agent.log.index` is off, `subagent: log` degrades to `Epochs`.
        let mut log_cfg = agents.ask(GetLogSettings).await.unwrap();
        log_cfg.index = false;
        agents
            .ask(SetLogSettings { config: log_cfg })
            .await
            .unwrap();
        let (_, child_degraded, _) = agents
            .ask(spawn(parent, "worker-degraded", "check again"))
            .await
            .unwrap();
        assert_eq!(
            store.session_memory(child_degraded).await.unwrap(),
            MemoryMode::Epochs
        );

        // `subagent: endless` starts the native child in Endless even under an Epochs parent.
        agents
            .ask(SetMemoryDefaults {
                defaults: MemoryDefaults {
                    chat: MemoryMode::Epochs,
                    desk: MemoryMode::Log,
                    meeting: MemoryMode::Epochs,
                    subagent: Some(MemoryMode::Endless),
                },
            })
            .await
            .unwrap();
        let (_, child_endless, _) = agents
            .ask(spawn(parent, "worker-endless", "check endless"))
            .await
            .unwrap();
        assert_eq!(
            store.session_memory(child_endless).await.unwrap(),
            MemoryMode::Endless
        );
    }

    /// `memory_defaults_set` merges optional fields: a payload that omits
    /// `subagent` (as sent by older three-field clients) leaves the stored
    /// `agent.memory_default.subagent` value unchanged in memory and on disk,
    /// while `memory_defaults_get` omits `subagent` from JSON when unset.
    #[tokio::test]
    async fn memory_defaults_set_without_subagent_preserves_stored_value() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);

        // When unset, `memory_defaults_get` returns `subagent: None` and omits it from JSON.
        let unset = agents.ask(GetMemoryDefaults).await.unwrap();
        assert_eq!(unset.subagent, None);
        assert!(
            serde_json::to_value(unset)
                .unwrap()
                .get("subagent")
                .is_none()
        );

        // Persist `subagent: log`.
        let initial = agents
            .ask(SetMemoryDefaults {
                defaults: MemoryDefaults {
                    chat: MemoryMode::Epochs,
                    desk: MemoryMode::Log,
                    meeting: MemoryMode::Epochs,
                    subagent: Some(MemoryMode::Log),
                },
            })
            .await
            .unwrap();
        assert_eq!(initial.subagent, Some(MemoryMode::Log));
        assert_eq!(
            serde_json::to_value(initial)
                .unwrap()
                .get("subagent")
                .and_then(|v| v.as_str()),
            Some("log")
        );

        // Simulate an older three-field client sending no `subagent` key.
        let legacy_payload: MemoryDefaults =
            serde_json::from_str(r#"{"chat":"log","desk":"endless","meeting":"log"}"#).unwrap();
        assert_eq!(legacy_payload.subagent, None);

        let merged = agents
            .ask(SetMemoryDefaults {
                defaults: legacy_payload,
            })
            .await
            .unwrap();
        assert_eq!(
            merged,
            MemoryDefaults {
                chat: MemoryMode::Log,
                desk: MemoryMode::Endless,
                meeting: MemoryMode::Log,
                subagent: Some(MemoryMode::Log),
            }
        );
        assert_eq!(agents.ask(GetMemoryDefaults).await.unwrap(), merged);

        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("subagent: log"), "{yaml}");

        // Explicitly sending `subagent: epochs` updates it.
        let reset = agents
            .ask(SetMemoryDefaults {
                defaults: MemoryDefaults {
                    chat: MemoryMode::Log,
                    desk: MemoryMode::Endless,
                    meeting: MemoryMode::Log,
                    subagent: Some(MemoryMode::Epochs),
                },
            })
            .await
            .unwrap();
        assert_eq!(reset.subagent, Some(MemoryMode::Epochs));
    }

    /// `epochs_settings_get/set` validates bounds, persists `agent.compact_at`
    /// and `agent.compaction.*` to `config.yaml`, and updates the live slot.
    #[tokio::test]
    async fn epochs_settings_round_trip_validate_and_live_apply() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let shared_slot = a.epochs_settings.clone();
        let agents = Agents::spawn(a);

        let before = agents.ask(GetEpochsSettings).await.unwrap();
        assert_eq!(before, EpochsSettings::default());
        assert_eq!(*shared_slot.read(), before);

        let want = EpochsSettings {
            compact_at: 0.72,
            tail_tokens: 24_000,
            image_tokens: 15_000,
            target_tokens: 90_000,
        };
        let got = agents
            .ask(SetEpochsSettings { settings: want })
            .await
            .unwrap();
        assert_eq!(got, want);
        assert_eq!(agents.ask(GetEpochsSettings).await.unwrap(), want);
        assert_eq!(*shared_slot.read(), want, "live slot updated in-process");

        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        for needle in [
            "compact_at: 0.72",
            "compaction:",
            "tail_tokens: 24000",
            "image_tokens: 15000",
            "target_tokens: 90000",
        ] {
            assert!(yaml.contains(needle), "{needle} in {yaml}");
        }
        let reloaded: AgentConfig = {
            use figment::providers::{Format as _, Yaml};
            figment::Figment::new()
                .merge(Yaml::file(dir.join("config.yaml")))
                .extract_inner("agent")
                .unwrap()
        };
        assert_eq!(EpochsSettings::from_config(&reloaded), want);

        // compact_at == 0 (including -0.0 normalized to +0.0) and image_tokens == 0 are valid.
        let off = EpochsSettings {
            compact_at: 0.0,
            tail_tokens: 2_000,
            image_tokens: 0,
            target_tokens: 20_000,
        };
        let got_off = agents
            .ask(SetEpochsSettings {
                settings: EpochsSettings {
                    compact_at: -0.0,
                    ..off
                },
            })
            .await
            .unwrap();
        assert_eq!(got_off, off);
        assert!(got_off.compact_at.is_sign_positive());
        assert_eq!(*shared_slot.read(), off);

        // Out-of-range values are rejected with key, value and range, leaving live settings unchanged.
        for (bad, key, val, range) in [
            (
                EpochsSettings {
                    compact_at: -0.1,
                    ..want
                },
                "compact_at",
                "-0.1",
                "0.3..=0.98",
            ),
            (
                EpochsSettings {
                    compact_at: 0.2,
                    ..want
                },
                "compact_at",
                "0.2",
                "0.3..=0.98",
            ),
            (
                EpochsSettings {
                    compact_at: 0.99,
                    ..want
                },
                "compact_at",
                "0.99",
                "0.3..=0.98",
            ),
            (
                EpochsSettings {
                    compact_at: f32::NAN,
                    ..want
                },
                "compact_at",
                "NaN",
                "0.3..=0.98",
            ),
            (
                EpochsSettings {
                    compact_at: f32::INFINITY,
                    ..want
                },
                "compact_at",
                "inf",
                "0.3..=0.98",
            ),
            (
                EpochsSettings {
                    tail_tokens: 1_999,
                    ..want
                },
                "tail_tokens",
                "1999",
                "2000..=200000",
            ),
            (
                EpochsSettings {
                    tail_tokens: 200_001,
                    ..want
                },
                "tail_tokens",
                "200001",
                "2000..=200000",
            ),
            (
                EpochsSettings {
                    image_tokens: 200_001,
                    ..want
                },
                "image_tokens",
                "200001",
                "0..=200000",
            ),
            (
                EpochsSettings {
                    target_tokens: 19_999,
                    ..want
                },
                "target_tokens",
                "19999",
                "20000..=1000000",
            ),
            (
                EpochsSettings {
                    target_tokens: 1_000_001,
                    ..want
                },
                "target_tokens",
                "1000001",
                "20000..=1000000",
            ),
        ] {
            let err = agents
                .ask(SetEpochsSettings { settings: bad })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(key) && err.contains(val) && err.contains(range),
                "expected ({key}, {val}, {range}) in {err}"
            );
        }
        assert_eq!(agents.ask(GetEpochsSettings).await.unwrap(), off);
    }

    /// 235 review #6: opening `LogIndex` once with `index = false` stays `Off`
    /// without creating `log.sqlite`; toggling `false -> true -> false -> true`
    /// via `SetLogSettings` reuses the same `LogIndex` and single `Store` sink
    /// without spawning a duplicate writer or orphaning wake notifications.
    #[tokio::test]
    async fn log_settings_live_toggle_keeps_single_index_and_sink() {
        let (_scratch, mut a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let store = a.store.clone();
        let off_cfg = LogConfig {
            index: false,
            ..LogConfig::default()
        };
        let log_index = LogIndex::open(
            dir.join("log.sqlite"),
            dir.join("sessions.sqlite"),
            off_cfg.clone(),
        )
        .await
        .unwrap();
        store.set_log_sink(log_index.sink());
        Arc::make_mut(&mut a.cfg).log = off_cfg.clone();
        a.log_index = log_index.clone();
        let agents = Agents::spawn(a);

        // Starts Off without creating log.sqlite.
        assert_eq!(
            agents.ask(GetLogIndexStatus).await.unwrap().state,
            crate::log_index::LogIndexState::Off
        );
        assert!(!dir.join("log.sqlite").exists());

        // Create a session to verify Store -> LogSink wakes on live toggle.
        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap();
        store
            .append(
                open.session,
                &genai::chat::ChatMessage::user("first toggle message"),
            )
            .await
            .unwrap();

        // Toggle false -> true: same LogIndex transitions to Ready and indexes.
        let on_cfg = LogConfig {
            index: true,
            ..off_cfg
        };
        agents
            .ask(SetLogSettings {
                config: on_cfg.clone(),
            })
            .await
            .unwrap();
        for _ in 0..80 {
            if log_index.status().state == crate::log_index::LogIndexState::Ready
                && log_index.status().rows >= 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            log_index.status().state,
            crate::log_index::LogIndexState::Ready
        );
        assert!(log_index.status().rows >= 1);

        // Toggle true -> false: transitions back to Off.
        agents
            .ask(SetLogSettings {
                config: LogConfig {
                    index: false,
                    ..on_cfg.clone()
                },
            })
            .await
            .unwrap();
        for _ in 0..80 {
            if log_index.status().state == crate::log_index::LogIndexState::Off {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            log_index.status().state,
            crate::log_index::LogIndexState::Off
        );

        // Toggle false -> true again: same LogIndex + same Store sink still indexes new writes!
        agents.ask(SetLogSettings { config: on_cfg }).await.unwrap();
        store
            .append(
                open.session,
                &genai::chat::ChatMessage::user("second toggle message after re-enable"),
            )
            .await
            .unwrap();
        for _ in 0..80 {
            if log_index.status().state == crate::log_index::LogIndexState::Ready
                && log_index.status().rows >= 2
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            log_index.status().state,
            crate::log_index::LogIndexState::Ready
        );
        assert!(
            log_index.status().rows >= 2,
            "single Store sink must still wake the original LogIndex after true -> false -> true: {:?}",
            log_index.status()
        );
    }

    /// 235 review #7: `SessionMemoryQuery` in log mode renders persisted markers
    /// into `view` (`level > 0` for coarsened markers) and reports `generation`,
    /// `tail_bytes`, and `view_bytes`.
    #[tokio::test]
    async fn log_mode_session_memory_query_renders_markers_and_counters() {
        let (_scratch, mut a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let store = a.store.clone();
        let cfg = LogConfig {
            marker_turns: 4,
            view_bytes: 12_000,
            ..LogConfig::default()
        };
        let log_index = LogIndex::open(
            dir.join("log.sqlite"),
            dir.join("sessions.sqlite"),
            cfg.clone(),
        )
        .await
        .unwrap();
        store.set_log_sink(log_index.sink());
        Arc::make_mut(&mut a.cfg).log = cfg;
        a.log_index = log_index.clone();
        let agents = Agents::spawn(a);

        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        // Append messages: seq 0..=2 (covered by markers) and seq 3 (still in tail).
        for text in ["m0", "m1", "m2", "tail message payload"] {
            store
                .append(open.session, &genai::chat::ChatMessage::user(text))
                .await
                .unwrap();
        }
        log_index
            .append_markers(
                open.session,
                vec![
                    crate::log_index::markers::Marker {
                        from_seq: 0,
                        to_seq: 1,
                        from_at: None,
                        to_at: None,
                        turns: 8, // > marker_turns (4) => coarsened (level > 0)
                        tools: vec![("read_file".into(), 2)],
                        files: vec!["a.rs".into()],
                        errors: 0,
                        error_tools: Vec::new(),
                        users: vec!["m0".into()],
                        ..Default::default()
                    },
                    crate::log_index::markers::Marker {
                        from_seq: 2,
                        to_seq: 2,
                        from_at: None,
                        to_at: None,
                        turns: 1,
                        tools: Vec::new(),
                        files: Vec::new(),
                        errors: 0,
                        error_tools: Vec::new(),
                        users: vec!["m2".into()],
                        ..Default::default()
                    },
                ],
            )
            .await
            .unwrap();

        let mem = agents
            .ask(SessionMemoryQuery {
                session: open.session,
            })
            .await
            .unwrap();
        assert_eq!(mem.mode, MemoryMode::Log);
        assert_eq!(mem.view.len(), 2);
        assert!(
            mem.view[0].text.contains("<log seq=\"0-1\""),
            "{:?}",
            mem.view
        );
        assert!(
            mem.view[0].level > 0,
            "coarsened marker must have level > 0"
        );
        assert!(
            mem.view[1].text.contains("<log seq=\"2-2\""),
            "{:?}",
            mem.view
        );
        assert_eq!(mem.view[1].level, 0);
        assert_eq!(mem.generation, 1);
        assert!(mem.tail_bytes > 0, "tail_bytes must reflect kept tail");
        assert_eq!(mem.view_bytes, 12_000);
        assert!(!mem.settling);
    }

    #[tokio::test]
    async fn fork_log_mode_session_copies_markers_within_cut() {
        let (_scratch, mut a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let store = a.store.clone();
        let cfg = LogConfig {
            marker_turns: 4,
            view_bytes: 12_000,
            ..LogConfig::default()
        };
        let log_index = LogIndex::open(
            dir.join("log.sqlite"),
            dir.join("sessions.sqlite"),
            cfg.clone(),
        )
        .await
        .unwrap();
        store.set_log_sink(log_index.sink());
        Arc::make_mut(&mut a.cfg).log = cfg;
        a.log_index = log_index.clone();
        let agents = Agents::spawn(a);

        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        for msg in [
            genai::chat::ChatMessage::user("u1"),
            genai::chat::ChatMessage::assistant("a1"),
            genai::chat::ChatMessage::user("u2"),
            genai::chat::ChatMessage::assistant("a2"),
        ] {
            store.append(open.session, &msg).await.unwrap();
        }
        log_index
            .set_previous_mode(open.session, "endless")
            .await
            .unwrap();
        let m1 = crate::log_index::markers::Marker {
            from_seq: 0,
            to_seq: 1,
            from_at: None,
            to_at: None,
            turns: 1,
            tools: vec![("read_file".into(), 1)],
            files: vec!["a.rs".into()],
            errors: 0,
            error_tools: Vec::new(),
            users: vec!["u1".into()],
            ..Default::default()
        };
        let m2 = crate::log_index::markers::Marker {
            from_seq: 2,
            to_seq: 3,
            from_at: None,
            to_at: None,
            turns: 1,
            tools: Vec::new(),
            files: Vec::new(),
            errors: 0,
            error_tools: Vec::new(),
            users: vec!["u2".into()],
            ..Default::default()
        };
        log_index
            .append_markers(open.session, vec![m1.clone(), m2.clone()])
            .await
            .unwrap();

        // Whole fork keeps log mode, both markers, and previous_mode.
        let whole = agents
            .ask(ForkSession {
                session: open.session,
                through: None,
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(store.session_memory(whole).await.unwrap(), MemoryMode::Log);
        assert_eq!(
            log_index.markers(whole).await.unwrap(),
            vec![m1.clone(), m2]
        );
        assert_eq!(
            log_index.previous_mode(whole).await.as_deref(),
            Some("endless")
        );
        let mem = agents
            .ask(SessionMemoryQuery { session: whole })
            .await
            .unwrap();
        assert_eq!(mem.mode, MemoryMode::Log);
        assert_eq!(mem.view.len(), 2);

        // Mid-history fork (through turn 1 at seq 0 => seq 0..=1) keeps m1 and drops m2.
        let cut = agents
            .ask(ForkSession {
                session: open.session,
                through: Some(0),
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(store.session_memory(cut).await.unwrap(), MemoryMode::Log);
        assert_eq!(log_index.markers(cut).await.unwrap(), vec![m1]);
        assert_eq!(
            log_index.previous_mode(cut).await.as_deref(),
            Some("endless")
        );
    }

    /// 194 row 11: `agent.endless.effort` is written beside `agent.endless.model`
    /// (quoted), refused when the model does not take it (D4b), dropped when a
    /// new model does not (D4c), cleared with the model (D4d), and in force at
    /// once (`Endless::config`, D4f); `ValidateEffort` is the same check.
    #[tokio::test]
    async fn endless_settings_effort_follows_its_model() {
        let (_scratch, mut a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let model = |id: &str, efforts: &[&str]| {
            serde_json::json!({
                "id": id, "name": id, "limit": { "context": 100_000, "output": 4_096 },
                "reasoning": !efforts.is_empty(),
                "reasoning_options": if efforts.is_empty() {
                    serde_json::json!([])
                } else {
                    serde_json::json!([{ "type": "effort", "values": efforts }])
                }
            })
        };
        let user = serde_json::json!({ "testfx": { "id": "testfx", "name": "FX", "models": {
            "think": model("think", &["low", "high"]),
            "flat": model("flat", &[]),
        }}});
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        a.catalog = Arc::new(Catalog::load(&dir));
        let endless = a.endless.clone();
        let agents = Agents::spawn(a);
        let base = agents.ask(GetEndlessSettings).await.unwrap();
        assert_eq!(base.effort, None);
        let set = |model: Option<&str>, effort: Option<&str>| SetEndlessSettings {
            config: EndlessConfig {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
                ..base.clone()
            },
        };
        let got = agents
            .ask(set(Some("testfx/think"), Some("high")))
            .await
            .unwrap();
        assert_eq!(got.effort.as_deref(), Some("high"));
        assert_eq!(endless.config().effort.as_deref(), Some("high"));
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("effort: \"high\""), "{yaml}");
        // D4b: the same model, a level it does not take.
        let e = agents
            .ask(set(Some("testfx/think"), Some("max")))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("effort: think accepts off|low|high"), "{e}");
        assert_eq!(endless.config().effort.as_deref(), Some("high"));
        // D4c: a new model that takes no effort drops it, persisted.
        let got = agents
            .ask(set(Some("testfx/flat"), Some("high")))
            .await
            .unwrap();
        assert_eq!(
            (got.model.as_deref(), got.effort),
            (Some("testfx/flat"), None)
        );
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("effort: null"), "{yaml}");
        // D4d: no model, no effort.
        let got = agents.ask(set(None, Some("low"))).await.unwrap();
        assert_eq!(got.effort, None);
        // The shared check, as meeting and dreaming ask it.
        assert!(
            agents
                .ask(ValidateEffort {
                    model: Some("testfx/think".into()),
                    effort: "low".into(),
                })
                .await
                .is_ok()
        );
        let e = agents
            .ask(ValidateEffort {
                model: None,
                effort: "loud".into(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown effort loud"), "{e}");
    }

    /// 183 §12.5 (Z live proof): a chat created in a folder that exists here
    /// works there — the tools' cwd and the prompt's "Working directory" —
    /// not in the engine's own cwd; a folder missing here keeps the default.
    #[tokio::test]
    async fn a_chat_created_in_a_folder_is_seated_there() {
        let (scratch, a) = agents_with(false).await;
        let agents = Agents::spawn(a);
        let create = |cwd: &Path| CreateSession {
            options: crate::CreateSessionOptions {
                cwd: Some(cwd.to_string_lossy().into_owned()),
                ..Default::default()
            },
            peer: None,
        };
        let here = scratch.path().join("proj");
        std::fs::create_dir_all(&here).unwrap();
        let s = agents.ask(create(&here)).await.unwrap().session;
        assert_eq!(tools::seat::cwd(s).unwrap(), here);
        let gone = agents
            .ask(create(&scratch.path().join("missing")))
            .await
            .unwrap()
            .session;
        assert_eq!(
            tools::seat::cwd(gone).unwrap(),
            std::env::current_dir().unwrap()
        );
    }

    /// The 1760 % desk: an endless session that never compacted priced its
    /// whole raw history as the frame. `load_session` and the breakdown now
    /// report the view the next turn opens with, not the transcript.
    #[tokio::test]
    async fn an_endless_session_reports_its_view_not_its_raw_history() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let endless = a.endless.clone();
        let agents = Agents::spawn(a);
        let session = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Endless),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        agents
            .ask(EndlessPause {
                session,
                paused: true,
            })
            .await
            .unwrap();
        let mut raw = 0u32;
        for k in 0..60 {
            let m = ChatMessage::user(format!("row {k}: {}", "word ".repeat(4_000)));
            raw += crate::compact::est(&m);
            store.append(session, &m).await.unwrap();
        }
        // Mechanical lines for every unit, as the service's fold makes them
        // (no model; 201 P5: `/compact` in a chat is a trim now).
        endless.fold(session).await.unwrap();
        let view = endless_view_tokens(&endless, session).await.unwrap();
        assert!(view > 0 && view < raw / 2, "view {view} vs raw {raw}");
        let loaded = agents
            .ask(LoadSession {
                session,
                before: None,
                limit: None,
                settled_only: false,
            })
            .await
            .unwrap();
        assert_eq!(loaded.context_estimate, Some(view));
        let b = agents
            .ask(SessionContextBreakdown { session })
            .await
            .unwrap();
        assert_eq!(b.total_estimate, view);
    }

    /// 137G G9 → 201 P5: `/compact` in an endless chat is "take a trim now";
    /// with no tail to cut it answers one plain line, the epoch stays, and
    /// no summariser or compactor runs (settling is paused).
    #[tokio::test]
    async fn compact_in_an_endless_session_trims_without_a_model_call() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let session = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Endless),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        let m = agents
            .ask(EndlessPause {
                session,
                paused: true,
            })
            .await
            .unwrap();
        assert_eq!(m.backlog.and_then(|b| b.paused_by).as_deref(), Some("user"));
        for k in 0..3 {
            store
                .append(
                    session,
                    // 201 P3: talk units (a long user message needs no model).
                    &ChatMessage::assistant(format!("long message {k}: {}", "x ".repeat(400))),
                )
                .await
                .unwrap();
        }
        let err = agents
            .ask(Compact {
                session,
                style: None,
                head: None,
            })
            .await
            .expect_err("nothing to cut")
            .to_string();
        assert!(err.contains("Nothing to cut"), "{err}");
        let (epoch, _, _) = store.frame(session).await.unwrap();
        assert_eq!(epoch, 0, "no epoch: nothing was summarised");
        let nodes = store.endless_nodes(session).await.unwrap();
        assert!(
            nodes.iter().all(|n| n.model.is_none()),
            "no model built a line"
        );
    }

    /// 137F: `endless_retry` answers like `session_memory` (refused for an
    /// unknown session, an epochs session unchanged); the liveness keys are
    /// range-checked and persisted.
    #[tokio::test]
    async fn endless_retry_and_liveness_settings() {
        let (_scratch, a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let agents = Agents::spawn(a);
        let e = agents
            .ask(EndlessRetry {
                session: SessionId::new(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown session"), "{e}");
        let open = |memory| {
            agents.ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory,
                    ..Default::default()
                },
                peer: None,
            })
        };
        let plain = open(None).await.unwrap().session;
        let m = agents.ask(EndlessRetry { session: plain }).await.unwrap();
        assert_eq!(m.mode, MemoryMode::Epochs);
        assert!(m.view.is_empty() && m.stalled.is_none());
        let endless = open(Some(MemoryMode::Endless)).await.unwrap().session;
        let m = agents.ask(EndlessRetry { session: endless }).await.unwrap();
        assert_eq!(m.mode, MemoryMode::Endless);
        assert!(m.stalled.is_none());

        let mut c = agents.ask(GetEndlessSettings).await.unwrap();
        assert_eq!(
            (
                c.attempt_secs,
                c.local_attempt_secs,
                c.local_ctx_bytes,
                c.local_jobs
            ),
            (120, 600, 24_000, 1)
        );
        c.local_attempt_secs = 900;
        c.local_jobs = 2;
        let got = agents
            .ask(SetEndlessSettings { config: c.clone() })
            .await
            .unwrap();
        assert_eq!((got.local_attempt_secs, got.local_jobs), (900, 2));
        let yaml = std::fs::read_to_string(dir.join("config.yaml")).unwrap();
        for needle in [
            "attempt_secs: 120",
            "local_attempt_secs: 900",
            "local_ctx_bytes: 24000",
            "local_jobs: 2",
        ] {
            assert!(yaml.contains(needle), "{needle} in {yaml}");
        }
        for (key, bad) in [
            (
                "attempt_secs",
                EndlessConfig {
                    attempt_secs: 5,
                    ..c.clone()
                },
            ),
            (
                "local_attempt_secs",
                EndlessConfig {
                    local_attempt_secs: 8_000,
                    ..c.clone()
                },
            ),
            (
                "local_ctx_bytes",
                EndlessConfig {
                    local_ctx_bytes: 100,
                    ..c.clone()
                },
            ),
            (
                "local_jobs",
                EndlessConfig {
                    local_jobs: 0,
                    ..c.clone()
                },
            ),
        ] {
            let e = agents
                .ask(SetEndlessSettings { config: bad })
                .await
                .unwrap_err()
                .to_string();
            assert!(e.contains(key), "{key}: {e}");
        }
    }

    /// 137 §11.2 / §14: `session_memory` of an epochs session is `mode:
    /// epochs` with an empty view; `create_session.options.memory` lands in
    /// the column; `/endless` flips an idle session both ways; `view_bytes`
    /// is range-checked. The tree itself is the service's (W1).
    #[tokio::test]
    async fn memory_mode_is_created_queried_and_switched() {
        let (_scratch, a) = agents_with(false).await;
        let agents = Agents::spawn(a);
        let open = |memory| {
            agents.ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory,
                    ..Default::default()
                },
                peer: None,
            })
        };
        let plain = open(None).await.unwrap().session;
        let m = agents
            .ask(SessionMemoryQuery { session: plain })
            .await
            .unwrap();
        assert_eq!(m.mode, MemoryMode::Epochs);
        assert!(m.view.is_empty() && m.backfill.is_none());
        assert_eq!(m.stats, crate::EndlessStats::default());

        let endless = open(Some(MemoryMode::Endless)).await.unwrap().session;
        let m = agents
            .ask(SessionMemoryQuery { session: endless })
            .await
            .unwrap();
        assert_eq!(m.mode, MemoryMode::Endless);
        // Idle: `off` then `on` again, each a store write the query reflects.
        let m = agents
            .ask(SetSessionMemory {
                session: endless,
                mode: MemoryMode::Epochs,
                filter: UnitFilter::All,
                restore_previous: false,
            })
            .await
            .unwrap();
        assert_eq!(m.memory.mode, MemoryMode::Epochs);
        // R1-D6: a meeting-filtered switch is the same store write.
        let m = agents
            .ask(SetSessionMemory {
                session: plain,
                mode: MemoryMode::Endless,
                filter: UnitFilter::Meeting,
                restore_previous: false,
            })
            .await
            .unwrap();
        assert_eq!(m.memory.mode, MemoryMode::Endless);
        // RenderMemoryView: lines within the budget (an empty tree renders none).
        assert!(
            agents
                .ask(RenderMemoryView {
                    session: plain,
                    bytes: 32_000,
                })
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            agents
                .ask(SessionMemoryQuery { session: plain })
                .await
                .unwrap()
                .mode,
            MemoryMode::Endless
        );
        // R1-D2b: the view budget is range-checked.
        let e = agents
            .ask(SetSessionViewBytes {
                session: plain,
                bytes: 1_000,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("out of range"), "{e}");
        assert_eq!(
            agents
                .ask(SetSessionViewBytes {
                    session: plain,
                    bytes: 128_000,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Endless
        );
        // An unknown session is refused, not created.
        assert!(
            agents
                .ask(SessionMemoryQuery {
                    session: SessionId::new(),
                })
                .await
                .is_err()
        );
    }

    /// 67 §8: a root opened for a remote parent carries its `tools` ceiling
    /// and effort like a local subagent; a plain create carries neither.
    #[tokio::test]
    async fn remote_root_gets_cap_and_effort() {
        let (_scratch, mut a) = agents_with(true).await;
        let remote = RemoteParent {
            session: "parent-1".into(),
            engine: Some("Ab3dEf9h".into()),
        };
        let capped = a
            .create_durable(
                None,
                None,
                None,
                Some("high"),
                Some(Risk::ReadOnly),
                Some(remote),
            )
            .await
            .unwrap();
        assert_eq!(a.caps.get(&capped), Some(&Risk::ReadOnly));
        let row = a.store.session(capped).await.unwrap().unwrap();
        assert_eq!(row.effort.as_deref(), Some("high"));
        assert!(row.parent.is_none(), "a remote child is a root here");
        // 67 §8 / 32 §13.1 amended: it is no longer a leaf — `parent` resolves
        // to the conn, and the directory lists that parent first.
        assert_eq!(
            a.resolve_all(capped, &["parent".to_owned()]).await,
            vec![Ok("parent".to_owned())]
        );
        let rows = a.directory(capped).await.unwrap();
        let p = &rows[0];
        assert_eq!(
            (p.address.as_str(), p.kind, p.reply),
            ("parent", PeerKind::Parent, true)
        );
        assert!(
            p.name.contains("parent-1") && p.name.contains("Ab3dEf9h"),
            "{}",
            p.name
        );
        assert!(a.peer_context(capped).contains("address it as `parent`"));
        // Its `send_message{to: "parent"}` is accepted as an uplink; a reply
        // cannot be awaited across the conn.
        let deliver = |await_reply| Deliver {
            from: capped,
            to: "parent".into(),
            text: "done".into(),
            await_reply,
            reply_to: None,
            request_id: None,
            admitted: CancellationToken::new(),
        };
        let d = a.uplink(&deliver(false), "done".into()).await.unwrap();
        assert_eq!(
            (d.receipt.to.as_str(), d.receipt.state),
            ("parent", PeerMessageState::Accepted)
        );
        assert!(d.reply.is_none());
        assert!(
            a.uplink(&deliver(true), "done".into())
                .await
                .unwrap_err()
                .contains("await_reply")
        );

        let plain = a
            .create_durable(None, None, None, None, None, None)
            .await
            .unwrap();
        assert!(!a.caps.contains_key(&plain));
        let row = a.store.session(plain).await.unwrap().unwrap();
        assert_eq!(row.effort, a.default_effort);
        assert!(a.resolve_all(plain, &["parent".to_owned()]).await[0].is_err());
        assert!(
            a.directory(plain)
                .await
                .unwrap()
                .iter()
                .all(|p| p.address != "parent")
        );
    }

    /// 0095: `create_durable` with a `RemoteParent` persists it on the root
    /// and a restarted supervisor reloads `remote_parent` from the store so
    /// peer listing (`remote_parent_row`), `parent` addressing, and
    /// `peer_context` work identically after restart.
    #[tokio::test]
    async fn remote_parent_survives_supervisor_restart() {
        let scratch = crate::test_dir("remote_parent_restart");
        let dir = scratch.path().to_path_buf();
        let mut a = agents_on(dir.clone(), Some("engine-b"), true).await;

        let remote_root = a
            .create_durable(
                None,
                None,
                None,
                None,
                None,
                Some(RemoteParent {
                    session: "parent-sid".into(),
                    engine: Some("engine-a".into()),
                }),
            )
            .await
            .unwrap();
        let local_root = a
            .create_durable(None, None, None, None, None, None)
            .await
            .unwrap();

        let row = a.store.session(remote_root).await.unwrap().unwrap();
        assert_eq!(row.remote_parent.as_deref(), Some("parent-sid"));
        assert_eq!(row.remote_parent_engine.as_deref(), Some("engine-a"));

        a.store.close().await;
        drop(a);

        let mut a2 = agents_on(dir, Some("engine-b"), true).await;
        let restored = a2
            .remote_parent
            .get(&remote_root)
            .expect("remote_parent restored at startup");
        assert_eq!(restored.session, "parent-sid");
        assert_eq!(restored.engine.as_deref(), Some("engine-a"));
        assert!(!a2.remote_parent.contains_key(&local_root));

        assert_eq!(
            a2.resolve_all(remote_root, &["parent".to_owned()]).await,
            vec![Ok("parent".to_owned())]
        );
        let dir_rows = a2.directory(remote_root).await.unwrap();
        assert_eq!(dir_rows[0].address, "parent");
        assert!(
            dir_rows[0].name.contains("parent-sid") && dir_rows[0].name.contains("engine-a"),
            "{}",
            dir_rows[0].name
        );
        assert!(a2.peer_context(remote_root).contains("parent-sid"));
        assert!(a2.peer_context(remote_root).contains("engine-a"));
        assert!(a2.resolve_all(local_root, &["parent".to_owned()]).await[0].is_err());
    }

    /// 51 §4.1–§4.2: a private root needs a view and an owning peer; once
    /// open it authorizes only that peer, is absent from the durable list
    /// and present in `PrivateTrees`, and its state reads through its own store.
    #[tokio::test]
    async fn private_root_is_owned_and_unlisted() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let private = |view: Option<&str>| CreateSessionOptions {
            retention: Retention::Private,
            project: None,
            view: view.map(str::to_owned),
            ..Default::default()
        };
        let no_peer = agents
            .ask(CreateSession {
                options: private(Some("v1")),
                peer: None,
            })
            .await;
        assert_eq!(refused(no_peer), "a private session needs an RPC peer");
        let no_view = agents
            .ask(CreateSession {
                options: private(None),
                peer: Some((7, CancellationToken::new())),
            })
            .await;
        assert_eq!(refused(no_view), "a private session needs a view");

        let open = open_private(&agents, 7, CancellationToken::new()).await;
        assert_eq!(open.retention, Retention::Private);
        assert_eq!(open.session, open.root);
        assert_eq!(open.lease_secret.as_deref().map(str::len), Some(64));

        let authorize = |session, peer| agents.ask(Authorize { session, peer });
        let auth = authorize(open.root, Some(7)).await.unwrap();
        assert_eq!(
            (auth.root, auth.retention, auth.owner_peer),
            (open.root, Retention::Private, Some(7))
        );
        assert!(auth.resources.is_private());
        assert_eq!(auth.generation, 1);
        for peer in [Some(8), None] {
            assert_eq!(refused(authorize(open.root, peer).await), "unauthorized");
        }
        assert_eq!(
            refused(authorize(SessionId::new(), Some(7)).await),
            "no such session"
        );
        // A durable root: any peer, the durable capability, listed with its project.
        let durable = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("ops".into()),
                    ..CreateSessionOptions::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert!(durable.lease_secret.is_none());
        let auth = authorize(durable.root, Some(99)).await.unwrap();
        assert_eq!(
            (auth.retention, auth.generation, auth.owner_peer),
            (Retention::Durable, 0, None)
        );

        let listed = agents.ask(ListSessions).await.unwrap();
        assert!(
            listed
                .iter()
                .any(|s| s.id == durable.root && s.project.as_deref() == Some("ops"))
        );
        assert!(
            !listed.iter().any(|s| s.id == open.root),
            "private root listed"
        );
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(open.root, open.root, 7)]
        );
        // Session-scoped reads route to the tree's store: the private row
        // answers from the in-memory store, and the subtree listing is empty.
        agents.ask(GetTodos { session: open.root }).await.unwrap();
        assert!(
            agents
                .ask(ListAgents { session: open.root })
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// 51 §4.4: only the holder may leave; a left tree is revoked at once,
    /// fails `Authorize` closed, and input to its id recreates nothing durable.
    #[tokio::test]
    async fn leave_revokes_and_never_recreates() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let open = open_private(&agents, 7, CancellationToken::new()).await;
        let root = open.root;
        let leave = |peer| {
            agents.ask(LeaveSession {
                session: root,
                lease_secret: None,
                peer,
            })
        };
        assert_eq!(refused(leave(8).await), "unauthorized");
        let left = leave(7).await.unwrap();
        assert!(left.revoked);
        assert_eq!(left.cleanup, CleanupStatus::Pending);

        let e = refused(
            agents
                .ask(Authorize {
                    session: root,
                    peer: Some(7),
                })
                .await,
        );
        assert!(e.starts_with("session clos"), "{e}");
        // Still listed while closing: a subscriber seeded now must filter its
        // closing/deleted events (RPC filter map is insert-only).
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(root, root, 7)]
        );
        assert_eq!(refused(leave(7).await), "session closed");
        // Input to the closed id is refused (the caller learns it), not turned
        // into a durable row.
        let e = refused(
            agents
                .ask(SendInput {
                    channel: None,
                    session: Some(root),
                    text: "hello".into(),
                    files: Vec::new(),
                    delivery: Delivery::default(),
                    id: None,
                    origin: Some(crate::InputOrigin::User),
                })
                .await,
        );
        assert!(e.contains("session closed"), "{e}");
        assert!(store.session(root).await.unwrap().is_none());
        assert!(
            !agents
                .ask(ListSessions)
                .await
                .unwrap()
                .iter()
                .any(|s| s.id == root)
        );
        // Teardown ran off-mailbox; the tree is gone for good.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(agents.ask(PrivateTrees).await.unwrap().is_empty());
    }

    /// 51 §4.3: `resume_private` needs the view and the current secret,
    /// rotates it and rebinds the owner. Rebinding cancels the old owner's
    /// watcher (its dead connection no longer closes the root); the new
    /// owner's does after the grace.
    #[tokio::test]
    async fn resume_rebinds_and_cancels_old_watcher() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let old_closed = CancellationToken::new();
        let open = open_private(&agents, 7, old_closed.clone()).await;
        let (root, secret) = (open.root, open.lease_secret.unwrap());
        let resume = |view: &str, secret: &str, peer: u64, closed: CancellationToken| {
            agents.ask(ResumePrivate {
                session: root,
                view: view.to_owned(),
                lease_secret: secret.to_owned(),
                peer: (peer, closed),
            })
        };
        let authorize = |peer| {
            agents.ask(Authorize {
                session: root,
                peer: Some(peer),
            })
        };
        assert_eq!(
            refused(resume("v1", "nope", 9, CancellationToken::new()).await),
            "unauthorized"
        );
        assert_eq!(
            refused(resume("v2", &secret, 9, CancellationToken::new()).await),
            "unauthorized"
        );
        let new_closed = CancellationToken::new();
        let rebound = resume("v1", &secret, 9, new_closed.clone()).await.unwrap();
        let rotated = rebound.lease_secret.unwrap();
        assert_ne!(rotated, secret);
        assert_eq!(
            refused(resume("v1", &secret, 9, CancellationToken::new()).await),
            "unauthorized",
            "old secret still accepted"
        );
        authorize(9).await.unwrap();
        assert_eq!(refused(authorize(7).await), "unauthorized");
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(root, root, 9)]
        );

        // The old connection dies well past the (200 ms) grace: the root stays.
        old_closed.cancel();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(root, root, 9)]
        );
        // The holder's connection dies: the root closes itself after the grace.
        new_closed.cancel();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(agents.ask(PrivateTrees).await.unwrap().is_empty());
        assert!(refused(authorize(9).await).starts_with("session clos"));
    }

    // ---- 69 P: peer messages follow the owner --------------------------------

    /// Two engines `a` and `b` over one loopback switch, each holding both
    /// rows: `a_root` owned by `a`, `b_root` owned by `b`, both `owner`
    /// scope (the rows are seeded through a store opened as the owning
    /// engine, then re-opened as this one — the shape a replica holds).
    struct TwoEngines {
        a: Agents,
        b: Agents,
        a_root: SessionId,
        b_root: SessionId,
        net: Vec<Arc<peer_mesh::loopback::Loop>>,
        _scratch: crate::TestDir,
    }

    async fn seed(dir: &Path, as_engine: &str, id: SessionId) {
        let s = Store::open(
            &dir.join("sessions.sqlite"),
            Some(mesh::EngineId(as_engine.into())),
        )
        .await
        .unwrap();
        s.create_session(id, "m", None, None, None).await.unwrap();
        s.set_root_scope(id, PeerScope::Owner, None).await.unwrap();
        s.close().await;
    }

    async fn two_engines() -> TwoEngines {
        two_engines_as("a", "b").await
    }

    /// [`two_engines`] under other engine ids (a test that sets the process-wide
    /// `mesh.messaging_off` must not touch the others' `a` and `b`).
    async fn two_engines_as(na: &str, nb: &str) -> TwoEngines {
        let scratch = crate::test_dir("69p");
        let (dir_a, dir_b) = (scratch.path().join("a"), scratch.path().join("b"));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let (a_root, b_root) = (SessionId::new(), SessionId::new());
        for dir in [&dir_a, &dir_b] {
            seed(dir, na, a_root).await;
            seed(dir, nb, b_root).await;
        }
        let net = peer_mesh::loopback::nodes(&[na, nb]);
        let mut a = agents_on(dir_a, Some(na), true).await;
        let mut b = agents_on(dir_b, Some(nb), true).await;
        a.transport = Some(net[0].clone());
        b.transport = Some(net[1].clone());
        for x in [&mut a, &mut b] {
            x.mirror(a_root).await;
            x.mirror(b_root).await;
        }
        TwoEngines {
            a,
            b,
            a_root,
            b_root,
            net,
            _scratch: scratch,
        }
    }

    /// The owner side of `theuth/rpc/1` for one engine, as `rpc::forward::serve`
    /// and `api::peer_deliver` do it: one request line per stream, dispatched
    /// into the supervisor's [`Agents::peer_deliver`], one response line.
    fn serve_peer_deliver(
        t: Arc<peer_mesh::loopback::Loop>,
        agents: Arc<tokio::sync::Mutex<Agents>>,
    ) {
        use replica::Transport;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        tokio::spawn(async move {
            while let Ok((_, stream)) = t.accept(replica::ALPN_RPC).await {
                let agents = agents.clone();
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(stream);
                    let mut line = String::new();
                    BufReader::new(read).read_line(&mut line).await.unwrap();
                    let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(req["method"], peer_mesh::METHOD);
                    let session: SessionId =
                        serde_json::from_value(req["params"][0].clone()).unwrap();
                    let envelope: PeerEnvelope =
                        serde_json::from_value(req["params"][1].clone()).unwrap();
                    let rp = match agents
                        .lock()
                        .await
                        .peer_deliver(PeerDeliver {
                            session,
                            envelope,
                            forwarder: None,
                        })
                        .await
                    {
                        Ok(r) => serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": r}),
                        Err(e) => {
                            serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": e.to_string()}})
                        }
                    };
                    write.write_all(format!("{rp}\n").as_bytes()).await.unwrap();
                    write.flush().await.unwrap();
                });
            }
        });
    }

    fn deliver(
        from: SessionId,
        to: SessionId,
        text: &str,
        await_reply: bool,
        reply_to: Option<Uuid>,
    ) -> Deliver {
        Deliver {
            from,
            to: format!("session:{to}"),
            text: text.into(),
            await_reply,
            reply_to,
            request_id: None,
            admitted: CancellationToken::new(),
        }
    }

    /// Gap 5b: a2a off, `peer:<desk>` for a local desk names the local address
    /// (`agent:<desk>`, and its session id) instead of "a2a.enabled is off".
    #[tokio::test]
    async fn peer_prefix_for_local_desk_explains_local_address_when_a2a_off() {
        let (_scratch, mut a) = agents_with(true).await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("eng-lead")).await.unwrap();
        let (agents, p) = rooted(a).await;
        let err = agents
            .ask(Deliver {
                from: p,
                to: "peer:eng-lead".into(),
                text: "hello".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            format!(
                "peer:eng-lead is for external A2A peers; use agent:eng-lead or session:{desk}"
            )
        );
        agents.kill();
    }

    /// Gap 5b: a2a off and `peer:<x>` is neither a contact nor a local desk.
    #[tokio::test]
    async fn peer_prefix_for_unknown_alias_says_unknown_remote_peer_when_a2a_off() {
        let (_scratch, a) = agents_with(true).await;
        let (agents, p) = rooted(a).await;
        let err = agents
            .ask(Deliver {
                from: p,
                to: "peer:ghost".into(),
                text: "hello".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "peer:ghost: unknown remote peer (a2a is also off; discover_peers() lists local sessions)"
        );
        agents.kill();
    }

    /// A `Deliver` to a row owned elsewhere is forwarded to the owner, whose
    /// intake records the exchange under the sender's id; the sender's own
    /// row stays `accepted` and nothing local is woken. The reply travels
    /// the other way through the second forwarder and settles the wait.
    #[tokio::test]
    async fn peer_messages_follow_the_owner_and_replies_round_trip() {
        let TwoEngines {
            _scratch,
            a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        let (a, b) = (
            Arc::new(tokio::sync::Mutex::new(a)),
            Arc::new(tokio::sync::Mutex::new(b)),
        );
        serve_peer_deliver(net[0].clone(), a.clone());
        serve_peer_deliver(net[1].clone(), b.clone());

        let d = a
            .lock()
            .await
            .deliver(deliver(a_root, b_root, "question", true, None), None)
            .await
            .unwrap();
        assert_eq!(d.receipt.state, PeerMessageState::Accepted);
        assert_eq!(d.receipt.to, format!("session:{b_root}"));
        let id = d.receipt.id;
        {
            let a = a.lock().await;
            assert!(
                !a.enqueued.contains(&id),
                "nothing here consumes a forwarded message"
            );
            assert!(
                !a.sessions.contains_key(&b_root),
                "the remote row was not woken here"
            );
            assert!(
                a.waits.contains_key(&id),
                "the wait is registered as for a local recipient"
            );
            assert_eq!(
                a.store.exchange_receipt(id).await.unwrap().unwrap().state,
                PeerMessageState::Accepted
            );
        }
        // The owner's intake: same id, reversed view, its own row.
        let theirs = b
            .lock()
            .await
            .store
            .peer_record(b_root, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(theirs.from, format!("session:{a_root}"));
        assert_eq!(theirs.text, "question");
        assert_ne!(theirs.receipt.state, PeerMessageState::Failed);

        // b answers: forwarded to a, whose intake settles the wait.
        let r = b
            .lock()
            .await
            .deliver(deliver(b_root, a_root, "42", false, Some(id)), None)
            .await
            .unwrap();
        assert_eq!(
            (r.receipt.state, r.receipt.reply_to),
            (PeerMessageState::Accepted, Some(id))
        );
        let fin = d.reply.unwrap().await.unwrap();
        assert_eq!((fin.id, fin.state), (id, PeerMessageState::Replied));
        assert_eq!(fin.reply.as_deref(), Some("42"));
        assert_eq!(
            fin.answered_by.as_deref(),
            Some(format!("session:{b_root}").as_str())
        );
        assert!(a.lock().await.waits.is_empty());
    }

    /// No owner on the wire: the receipt is `failed` with 68 F's error data
    /// shape (the words the desktop card shows), durably; no wait is kept.
    #[tokio::test]
    async fn an_unreachable_owner_is_a_failed_receipt_in_the_front_door_shape() {
        let TwoEngines {
            _scratch,
            mut a,
            a_root,
            b_root,
            ..
        } = two_engines().await;
        // A switch on which `b` is not connected.
        a.transport = Some(peer_mesh::loopback::nodes(&["a"]).remove(0));
        let d = a
            .deliver(deliver(a_root, b_root, "hello?", true, None), None)
            .await
            .unwrap();
        assert_eq!(d.receipt.state, PeerMessageState::Failed);
        assert_eq!(
            d.receipt.error.as_deref(),
            Some(r#"{"OwnerUnreachable":{"owner":"b","last_seen":null}}"#)
        );
        assert!(d.reply.is_none());
        assert!(a.waits.is_empty());
        assert_eq!(
            a.store
                .exchange_receipt(d.receipt.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            PeerMessageState::Failed
        );
        // The owner's intake refuses the row it does not own (never a take).
        let e = a
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: PeerEnvelope {
                    id: Uuid::now_v7(),
                    from: a_root,
                    text: "x".into(),
                    reply_to: None,
                    request_id: None,
                    chain: 0,
                },
                forwarder: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("owned by b"), "{e}");
    }

    /// `discover_peers`: a row owned elsewhere is `remote` with its owner's
    /// engine name and no activity; ours carry this engine's name.
    /// `active_only` drops remote rows (their activity is unknown here).
    #[tokio::test]
    async fn directory_marks_rows_owned_elsewhere_as_remote() {
        let TwoEngines {
            _scratch,
            mut a,
            mut b,
            a_root,
            b_root,
            ..
        } = two_engines().await;
        let mut rows = a.directory(a_root).await.unwrap();
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.address, format!("session:{b_root}"));
        assert_eq!(
            (r.state, r.relationship),
            (PeerState::Remote, PeerRelationship::Root)
        );
        assert_eq!(
            r.engine.as_deref(),
            Some("b"),
            "no mesh actor: the id itself (short)"
        );
        assert!(r.activity.is_none());
        assert_eq!(
            r.reachable,
            Some(false),
            "183 §6.6: a remote row says whether its owner is connected"
        );
        arrange(&mut rows, true, false);
        assert!(
            rows.is_empty(),
            "remote activity is unknown: active_only keeps none"
        );
        // Seen from b, a's root is the remote one.
        let rows = b.directory(b_root).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].address, format!("session:{a_root}"));
        assert_eq!(
            (rows[0].state, rows[0].engine.as_deref()),
            (PeerState::Remote, Some("a"))
        );
        assert_eq!(a.directory(a_root).await.unwrap()[0].reachable, Some(false));
    }

    /// 183 §6.6 + R2: `discover_peers(query)` matches title, project, tags, name,
    /// case-insensitive address, and engine, requiring every whitespace-separated term.
    #[test]
    fn a_discover_query_matches_tags_and_engine() {
        let row = PeerInfo {
            address: "session:0190AbCd".into(),
            name: "deadbeef".into(),
            kind: PeerKind::Native,
            relationship: PeerRelationship::Root,
            state: PeerState::Remote,
            send: true,
            reply: true,
            stream: false,
            activity: None,
            title: Some("Terminal history as artifacts".into()),
            tags: vec!["Release-Notes".into()],
            engine: Some("Xeus".into()),
            reachable: Some(true),
            project: Some("Theuth-Core".into()),
            parent: None,
            root: None,
        };
        for q in [
            "dead",
            "0190abcd",
            "0190ABCD",
            "release",
            "xeus",
            "terminal history",
            "theuth-core",
            "terminal theuth xeus",
            "artifacts release",
        ] {
            assert!(peer_matches(&row, q), "{q}");
        }
        assert!(!peer_matches(&row, "cloud"));
        assert!(!peer_matches(&row, "terminal cloud"));
    }

    /// R2/R3/R4 regression: a native root titled "Terminal history as artifacts" with
    /// an ACP child whose title is a brief about terminal history, plus an unrelated
    /// session. `discover_peers(query="terminal history")` returns the root FIRST, the
    /// child after it with `parent == Some(root)`, and omits the unrelated session.
    /// Also checks R3: idle parent with a working live child has `working_children == 1`
    /// and passes `active_only`, idle parent with only an idle child has `working_children == 0`
    /// and is dropped, and a running observed child reports `PeerLiveState::Running`.
    #[tokio::test]
    async fn a_discover_query_ranks_root_before_acp_child() {
        let (_scratch, mut a) = agents_with(true).await;
        let (caller, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (target_root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (unrelated, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (idle_parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
        for r in [caller, target_root, unrelated, idle_parent] {
            a.store
                .set_root_scope(r, PeerScope::Owner, None)
                .await
                .unwrap();
            a.communication
                .0
                .write()
                .set_scope(r, PeerScope::Owner, None)
                .unwrap();
        }
        a.store
            .set_title(target_root, "Terminal history as artifacts")
            .await
            .unwrap();
        a.store
            .set_title(unrelated, "Weekly grocery checklist")
            .await
            .unwrap();
        a.store
            .set_title(idle_parent, "Idle orchestrator")
            .await
            .unwrap();

        // ACP child under target_root, spawned after target_root and currently running.
        let acp_child = SessionId::new();
        a.session(
            Some(acp_child),
            Some((target_root, "worker")),
            None,
            (None, None),
        )
        .await
        .unwrap();
        a.store
            .set_acp(acp_child, "claude", None, &[])
            .await
            .unwrap();
        a.store
            .set_title(acp_child, "Investigate terminal history artifact storage")
            .await
            .unwrap();
        a.running.insert(acp_child);

        // Running observed child under acp_child.
        let mut up = crate::store::ObservedUpsert::new(
            acp_child,
            crate::ObservedSource::OmpTask,
            "obs-task",
        );
        up.state = Some(ObservedState::Running);
        let (observed_child, _) = a.store.upsert_observed(up).await.unwrap();

        // Idle live child under idle_parent.
        let idle_child = SessionId::new();
        a.session(
            Some(idle_child),
            Some((idle_parent, "helper")),
            None,
            (None, None),
        )
        .await
        .unwrap();

        let rows = a.directory(caller).await.unwrap();
        // Verify R3 on the live directory rows before filtering:
        let root_act = rows
            .iter()
            .find(|r| r.address == format!("session:{target_root}"))
            .unwrap()
            .activity
            .as_ref()
            .unwrap();
        assert_eq!(root_act.state, PeerLiveState::Idle);
        assert!(root_act.working_children >= 1, "{root_act:?}");
        assert!(
            root_act.active(),
            "idle orchestrator with working child is active"
        );

        let idle_parent_act = rows
            .iter()
            .find(|r| r.address == format!("session:{idle_parent}"))
            .unwrap()
            .activity
            .as_ref()
            .unwrap();
        assert_eq!(idle_parent_act.children, 1);
        assert_eq!(idle_parent_act.working_children, 0);
        assert!(
            !idle_parent_act.active(),
            "idle parent with only idle child is inactive"
        );

        let obs_act = rows
            .iter()
            .find(|r| r.address == format!("session:{observed_child}"))
            .unwrap()
            .activity
            .as_ref()
            .unwrap();
        assert_eq!(obs_act.state, PeerLiveState::Running);

        // Run full PeerPlan::finish for query="terminal history".
        let page = PeerPlan {
            m: ListPeers {
                session: caller,
                query: Some("terminal history".into()),
                cursor: None,
                limit: None,
                active_only: false,
                kind: None,
            },
            rows: rows.clone(),
            granting: Vec::new(),
        }
        .finish()
        .await
        .unwrap();

        let addrs: Vec<&str> = page.peers.iter().map(|p| p.address.as_str()).collect();
        let want_root = format!("session:{target_root}");
        let want_child = format!("session:{acp_child}");
        assert_eq!(addrs, [want_root.as_str(), want_child.as_str()]);
        assert_eq!(page.peers[0].parent, None);
        assert_eq!(page.peers[0].root, None);
        assert_eq!(page.peers[1].parent.as_deref(), Some(want_root.as_str()));
        assert_eq!(page.peers[1].root.as_deref(), Some(want_root.as_str()));
        assert_eq!(page.peers[1].name, "worker");

        // Run PeerPlan::finish with active_only=true: target_root is kept, idle_parent dropped.
        let active_page = PeerPlan {
            m: ListPeers {
                session: caller,
                query: None,
                cursor: None,
                limit: None,
                active_only: true,
                kind: None,
            },
            rows,
            granting: Vec::new(),
        }
        .finish()
        .await
        .unwrap();
        let active_addrs: Vec<&str> = active_page
            .peers
            .iter()
            .map(|p| p.address.as_str())
            .collect();
        assert!(
            active_addrs.contains(&want_root.as_str()),
            "{active_addrs:?}"
        );
        assert!(
            active_addrs.contains(&want_child.as_str()),
            "{active_addrs:?}"
        );
        assert!(
            !active_addrs.contains(&format!("session:{idle_parent}").as_str()),
            "{active_addrs:?}"
        );
    }

    fn envelope_from(from: SessionId) -> PeerEnvelope {
        PeerEnvelope {
            id: Uuid::now_v7(),
            from,
            text: "hi".into(),
            reply_to: None,
            request_id: None,
            chain: 0,
        }
    }

    /// 183 §6.1 (D3, D6): with `agent.communication` absent the ceiling is on while this
    /// engine has a paired machine (source `mesh`) and off without one; an explicit value is
    /// never moved by the paired set.
    #[tokio::test]
    async fn absent_communication_is_on_with_a_paired_machine_and_explicit_false_wins() {
        let scratch = crate::test_dir("183md");
        let mut a = agents_on(scratch.path().to_path_buf(), None, false).await;
        a.communication.0.write().set_global(false, "default");
        let state = |a: &Agents| {
            let s = a.communication.0.read().state(None).unwrap();
            (s.global, s.source)
        };
        a.mesh_default(None).await;
        assert_eq!(
            state(&a),
            (false, "default".into()),
            "no mesh yet: unchanged"
        );
        a.mesh_default(Some(1)).await;
        assert_eq!(state(&a), (true, "mesh".into()));
        a.mesh_default(Some(0)).await;
        assert_eq!(
            state(&a),
            (false, "default".into()),
            "the last peer went: off"
        );
        for source in ["config", "env", "command"] {
            a.communication.0.write().set_global(false, source);
            a.mesh_default(Some(2)).await;
            assert_eq!(state(&a), (false, source.into()), "explicit false wins");
        }
    }

    /// 183 Z3-R2: with `agent.communication` absent, a lone engine (no paired machine) with
    /// a contact has messaging on; it goes off with its last contact.
    #[tokio::test]
    async fn absent_communication_counts_contacts_on_a_lone_engine() {
        let scratch = crate::test_dir("183mdc");
        let mut a = agents_on(scratch.path().to_path_buf(), None, false).await;
        a.communication.0.write().set_global(false, "default");
        let on = |a: &Agents| a.communication.0.read().state(None).unwrap().global;
        a.mesh_default(Some(0)).await;
        assert!(!on(&a), "no machine, no contact: off");
        a.network.insert_contact_for_test("bob");
        a.mesh_default(None).await;
        assert!(on(&a), "a contact turns the default on");
        a.network.clear_peers_for_test();
        a.mesh_default(None).await;
        assert!(!on(&a), "the last contact went: off");
    }

    /// 183 §6.2 (W-14), §11.4: `mesh.messaging_off` refuses both ways, naming the machines:
    /// the sender before anything is forwarded, the receiver at its intake.
    #[tokio::test]
    async fn the_per_machine_switch_refuses_both_ways_and_names_the_machine() {
        let TwoEngines {
            _scratch,
            mut a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines_as("deny-a", "deny-b").await;
        let b = Arc::new(tokio::sync::Mutex::new(b));
        serve_peer_deliver(net[1].clone(), b.clone());
        // One process holds both "engines": a lists b, b lists a.
        mesh::set_messaging_off(vec!["deny-b".into(), "deny-a".into()]);
        // This engine's own name is the process-wide mesh name another test may set meanwhile.
        let disabled = tools::communication::DISABLED;
        let e = a
            .deliver(deliver(a_root, b_root, "hi", false, None), None)
            .await
            .unwrap_err();
        assert!(
            e.starts_with(&format!(
                "denied: send_message: {disabled}: agent messaging between "
            )) && e.contains(" and deny-b is off on "),
            "{e}"
        );
        let e = b
            .lock()
            .await
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: envelope_from(a_root),
                forwarder: Some("deny-a".into()),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with(&format!(
                "send_message: {disabled}: agent messaging between deny-a and "
            )) && e.contains(" is off on "),
            "{e}"
        );
        mesh::set_messaging_off(Vec::new());
    }

    /// 183 §6.5: a forwarded `peer_deliver` is taken only from the engine that owns its
    /// `from`; any other paired engine is refused, naming it.
    #[tokio::test]
    async fn a_forwarder_that_does_not_own_the_sender_is_refused() {
        let TwoEngines {
            _scratch,
            mut b,
            a_root,
            b_root,
            ..
        } = two_engines().await;
        let env = envelope_from(a_root);
        let e = b
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: env.clone(),
                forwarder: Some("c".into()),
            })
            .await
            .unwrap_err();
        // Typed, so the RPC layer answers `UNAUTHORIZED` without matching the text.
        assert_eq!(
            e,
            PeerDeliverError::NotOwner(MeshRefusal::NotOwner {
                engine: "c".into(),
                from: a_root,
            })
        );
        assert_eq!(
            e.to_string(),
            format!("peer_deliver: c does not own session:{a_root}")
        );
        let ok = b
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: env,
                forwarder: Some("a".into()),
            })
            .await
            .unwrap();
        assert_eq!(ok.state, PeerMessageState::Accepted);
    }

    /// 183 §6.5: the chain count crosses the forward: a sender at the bound is refused by the
    /// owner's intake, which used to count a remote sender as 0.
    #[tokio::test]
    async fn the_chain_is_inherited_across_a_forward() {
        let TwoEngines {
            _scratch,
            mut a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        serve_peer_deliver(net[1].clone(), Arc::new(tokio::sync::Mutex::new(b)));
        a.ledger.register(a_root, None, false);
        for _ in 0..crate::communication::DEFAULT_PEER_CHAIN_LIMIT {
            let t = a.ledger.admit(a_root, InputOrigin::Automatic, None);
            a.ledger.consumed(InputConsumed {
                session: a_root,
                id: t.id,
                turn: TurnId::new(),
            });
        }
        let d = a
            .deliver(deliver(a_root, b_root, "again", false, None), None)
            .await
            .unwrap();
        assert_eq!(d.receipt.state, PeerMessageState::Failed);
        assert!(
            d.receipt
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("chain limit")),
            "{:?}",
            d.receipt.error
        );
    }

    /// 183 §6.4 (W-15): an offline owner still fails at once; a retry with the same
    /// `request_id` once it is back forwards the same message again.
    #[tokio::test]
    async fn a_same_request_id_retry_re_forwards_an_unreachable_message() {
        let TwoEngines {
            _scratch,
            mut a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        let online = a.transport.take();
        a.transport = Some(peer_mesh::loopback::nodes(&["a"]).remove(0));
        let mut m = deliver(a_root, b_root, "are you there?", false, None);
        m.request_id = Some("r-183".into());
        let first = a.deliver(m.clone(), None).await.unwrap();
        assert_eq!(first.receipt.state, PeerMessageState::Failed);
        assert!(
            first
                .receipt
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with(peer_mesh::UNREACHABLE_PREFIX))
        );
        let b = Arc::new(tokio::sync::Mutex::new(b));
        serve_peer_deliver(net[1].clone(), b.clone());
        a.transport = online;
        let again = a.deliver(m, None).await.unwrap();
        assert_eq!(
            (again.receipt.id, again.receipt.state),
            (first.receipt.id, PeerMessageState::Accepted)
        );
        let theirs = b
            .lock()
            .await
            .store
            .peer_record(b_root, first.receipt.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(theirs.text, "are you there?");
    }

    /// Mesh: an incoming envelope carries the sender's chain count, and the receiver
    /// applies its own live `agent.peer_chain_limit` — count 30 is refused at limit 20
    /// and accepted once the receiver's limit is raised to 64.
    #[tokio::test]
    async fn mesh_peer_chain_limit_enforced_by_receiver() {
        let TwoEngines {
            _scratch,
            mut a,
            mut b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        // Receiver starts with limit 20; sender stays at default 256.
        assert_eq!(b.set_peer_chain_limit(20).unwrap(), 20);
        let b = Arc::new(tokio::sync::Mutex::new(b));
        serve_peer_deliver(net[1].clone(), b.clone());

        // Advance sender's chain count to 30.
        a.ledger.register(a_root, None, false);
        for _ in 0..30 {
            let t = a.ledger.admit(a_root, InputOrigin::Automatic, None);
            a.ledger.consumed(InputConsumed {
                session: a_root,
                id: t.id,
                turn: TurnId::new(),
            });
        }
        assert_eq!(a.ledger.chain(a_root), 30);

        // Envelope with count 30 is refused when receiver's limit is 20.
        let refused = a
            .deliver(deliver(a_root, b_root, "count 30 at 20", false, None), None)
            .await
            .unwrap();
        assert_eq!(refused.receipt.state, PeerMessageState::Failed);
        let err = refused.receipt.error.as_deref().unwrap_or_default();
        assert!(
            err.contains("chain limit: 20 peer-triggered continuations"),
            "{err}"
        );
        assert!(err.contains("agent.peer_chain_limit"), "{err}");

        // Raise receiver's live limit to 64 -> same count 30 is accepted.
        assert_eq!(b.lock().await.set_peer_chain_limit(64).unwrap(), 64);
        let accepted = a
            .deliver(deliver(a_root, b_root, "count 30 at 64", false, None), None)
            .await
            .unwrap();
        assert_eq!(
            accepted.receipt.state,
            PeerMessageState::Accepted,
            "{:?}",
            accepted.receipt.error
        );
    }

    /// The owner side of `theuth/rpc/1` through the supervisor actor's mailbox, as
    /// `api::peer_deliver` asks it.
    fn serve_through_mailbox(t: Arc<peer_mesh::loopback::Loop>, agents: ActorRef<Agents>) {
        use replica::Transport;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        tokio::spawn(async move {
            while let Ok((_, stream)) = t.accept(replica::ALPN_RPC).await {
                let agents = agents.clone();
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(stream);
                    let mut line = String::new();
                    BufReader::new(read).read_line(&mut line).await.unwrap();
                    let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let deliver = PeerDeliver {
                        session: serde_json::from_value(req["params"][0].clone()).unwrap(),
                        envelope: serde_json::from_value(req["params"][1].clone()).unwrap(),
                        forwarder: None,
                    };
                    let rp = match agents.ask(deliver).await {
                        Ok(r) => serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": r}),
                        Err(e) => {
                            serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": e.to_string()}})
                        }
                    };
                    write.write_all(format!("{rp}\n").as_bytes()).await.unwrap();
                    write.flush().await.unwrap();
                });
            }
        });
    }

    /// 183 §6.3, §13 row 25: two engines send to each other at once while B's owner side is
    /// blocked. A's forward to B waits on the network, not in A's mailbox: A's other work
    /// answers within 100 ms and B's message to A is taken in.
    #[tokio::test]
    async fn a_blocked_owner_does_not_stall_the_senders_mailbox() {
        let TwoEngines {
            _scratch,
            a,
            mut b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        // B never answers a forward: every stream to it is held open.
        let held = net[1].clone();
        tokio::spawn(async move {
            use replica::Transport;
            let mut keep = Vec::new();
            while let Ok((_, s)) = held.accept(replica::ALPN_RPC).await {
                keep.push(s);
            }
        });
        let a_ref = Agents::spawn(a);
        serve_through_mailbox(net[0].clone(), a_ref.clone());
        let to_b = {
            let a = a_ref.clone();
            tokio::spawn(async move { a.ask(deliver(a_root, b_root, "to b", true, None)).await })
        };
        // A's Deliver is in its mailbox first.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let start = Instant::now();
        a_ref.ask(GetCommunication { session: None }).await.unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "A's mailbox answered in {:?}",
            start.elapsed()
        );
        let back = tokio::time::timeout(
            Duration::from_secs(5),
            b.deliver(deliver(b_root, a_root, "to a", false, None), None),
        )
        .await
        .expect("B's send to A is not held behind A's forward")
        .unwrap();
        assert_eq!(back.receipt.state, PeerMessageState::Accepted);
        assert!(!to_b.is_finished(), "A's own forward still waits on B");
        to_b.abort();
    }

    /// 183 §6.3 (S5): a retry with the same `request_id` while the first network leg is in
    /// flight attaches to it — no second forward — and learns how that leg settled.
    #[tokio::test]
    async fn a_same_request_id_retry_during_the_forward_learns_its_outcome() {
        let TwoEngines {
            _scratch,
            a,
            a_root,
            b_root,
            net,
            ..
        } = two_engines().await;
        // B holds every stream open until released, then drops them: the leg fails.
        let release = Arc::new(tokio::sync::Notify::new());
        let (held, drop_them) = (net[1].clone(), release.clone());
        tokio::spawn(async move {
            use replica::Transport;
            let mut keep = Vec::new();
            loop {
                tokio::select! {
                    Ok((_, s)) = held.accept(replica::ALPN_RPC) => keep.push(s),
                    () = drop_them.notified() => break,
                }
            }
        });
        let a_ref = Agents::spawn(a);
        let mut m = deliver(a_root, b_root, "to b", false, None);
        m.request_id = Some("r-s5".into());
        let first = {
            let (a, m) = (a_ref.clone(), m.clone());
            tokio::spawn(async move { a.ask(m).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let retry = {
            let a = a_ref.clone();
            tokio::spawn(async move { a.ask(m).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !first.is_finished() && !retry.is_finished(),
            "both wait on the leg"
        );
        release.notify_one();
        let wait = Duration::from_secs(5);
        let first = tokio::time::timeout(wait, first)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let retry = tokio::time::timeout(wait, retry)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first.receipt.state, PeerMessageState::Failed);
        assert_eq!(
            (retry.receipt.id, retry.receipt.state),
            (first.receipt.id, PeerMessageState::Failed)
        );
    }

    /// 183 §6.6: a desk's `<agent>@<engine>` alias resolves from another engine, and a scope
    /// or alias the owner changed (a replicated row) reaches this engine's policy.
    #[tokio::test]
    async fn desk_aliases_resolve_and_replicated_scope_changes_reach_the_policy() {
        let TwoEngines {
            _scratch,
            mut a,
            a_root,
            b_root,
            ..
        } = two_engines().await;
        // Any member writes an alias: a newer root engine `c` minted as `ops@b` is not b's desk.
        // (Written and closed first: two open handles on one file keep separate log counters.)
        let as_c = Store::open(
            &_scratch.path().join("a").join("sessions.sqlite"),
            Some(mesh::EngineId("c".into())),
        )
        .await
        .unwrap();
        let c_root = SessionId::new();
        as_c.create_session(c_root, "m", None, None, None)
            .await
            .unwrap();
        as_c.set_root_scope(c_root, PeerScope::Owner, Some("ops@b"))
            .await
            .unwrap();
        as_c.close().await;
        // B named its desk; the row replicated here (written as `b`, which owns it).
        let as_b = Store::open(
            &_scratch.path().join("a").join("sessions.sqlite"),
            Some(mesh::EngineId("b".into())),
        )
        .await
        .unwrap();
        as_b.set_root_scope(b_root, PeerScope::Owner, Some("ops@b"))
            .await
            .unwrap();
        assert!(matches!(
            a.resolve(a_root, "ops@b").await,
            Ok(Target::Local(id)) if id == b_root
        ));
        assert_eq!(
            a.communication
                .0
                .read()
                .state(Some(b_root))
                .unwrap()
                .alias
                .as_deref(),
            Some("ops@b")
        );
        assert!(a.resolve(a_root, "nobody@b").await.is_err());
        // B flips its desk to isolated: once mirrored, routes from A are gone.
        as_b.set_root_scope(b_root, PeerScope::Isolated, Some("ops@b"))
            .await
            .unwrap();
        as_b.close().await;
        a.mirror(b_root).await;
        assert_eq!(
            a.communication.0.read().state(Some(b_root)).unwrap().scope,
            PeerScope::Isolated
        );
        assert!(a.communication.0.write().route(a_root, b_root).is_err());
        assert!(
            a.resolve(a_root, "ops@b").await.is_err(),
            "owner scope only"
        );
    }

    /// 136 R-22: a cap set through `SetBudget` is persisted, stamped `since`,
    /// and reloaded onto the actor a restart rebuilds from the store — so a
    /// durability-resumed turn is still metered before its first call.
    #[tokio::test]
    async fn budget_survives_a_rebuild_from_the_store() {
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);
        agents
            .ask(crate::SetBudget {
                session: root,
                nanos: Some(1_000_000_000),
                currency: "USD".into(),
            })
            .await
            .unwrap();
        let saved = store.budget(root).await.unwrap().expect("persisted");
        assert_eq!(
            (saved.nanos, saved.currency.as_str()),
            (1_000_000_000, "USD")
        );
        assert!(
            chrono::DateTime::parse_from_rfc3339(&saved.since).is_ok(),
            "since is stamped server-side: {}",
            saved.since
        );
        // The process "restarts": the live actor is gone, the row remains.
        assert!(agents.ask(UnloadSession { session: root }).await.unwrap());
        // Any route rebuilds the actor lazily; the cap rides along.
        agents
            .ask(PinTitle {
                session: root,
                pinned: false,
            })
            .await
            .unwrap();
        let actor = agents
            .ask(With(move |a: &mut Agents| {
                a.sessions[&root].actor.native().unwrap().clone()
            }))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(crate::loop_::BudgetOf).await.unwrap(),
            Some(saved),
            "the rebuilt actor is metered before its first call"
        );
    }

    /// A mesh of one: every row is ours, so `Deliver` takes today's local
    /// path — the exchange is enqueued here, no transport is consulted — and
    /// the directory carries this engine's name on every row.
    #[tokio::test]
    async fn a_lone_engine_delivers_locally_as_before() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = SessionId::new();
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        assert_eq!(a.remote_owner(child).await, None);
        let d = a
            .deliver(deliver(root, child, "hi", false, None), None)
            .await
            .unwrap();
        assert_eq!(d.receipt.state, PeerMessageState::Accepted);
        assert!(
            a.enqueued.contains(&d.receipt.id),
            "queued for the local recipient"
        );
        assert!(a.transport.is_none(), "no mesh was consulted");
        let rows = a.directory(root).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0].state, PeerState::Remote);
        assert_eq!(
            rows[0].engine.as_deref(),
            Some(platform::process::hostname())
        );
    }

    /// A dialer that never connects: the actor it backs stays alive with
    /// `dead` set, the shape of a child whose harness is gone.
    #[cfg(not(target_os = "ios"))]
    #[derive(Debug)]
    struct Offline;

    #[cfg(not(target_os = "ios"))]
    #[async_trait::async_trait]
    impl acp::Dialer for Offline {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            Err("offline".to_owned())
        }
    }

    /// 75 §10: `resume_child` is refused with a clear error for a native
    /// session, for an ACP row whose harness is not in `agents.yaml` (a
    /// node's session), for one with no stored harness session id, and (141
    /// §5.4) for a watch-only row with the watch-only text.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn resume_child_refuses_native_node_and_unstored() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let native = SessionId::new();
        store
            .create_session(native, "m", None, None, None)
            .await
            .unwrap();
        assert_eq!(
            refused(agents.ask(ResumeChild { session: native }).await),
            "not an external harness; only an ACP child can be resumed"
        );
        let remote = SessionId::new();
        store
            .create_session(remote, "omp@box", None, None, None)
            .await
            .unwrap();
        store.set_acp(remote, "omp@box", None, &[]).await.unwrap();
        assert!(
            refused(agents.ask(ResumeChild { session: remote }).await)
                .contains("cannot be resumed here")
        );
        let local = SessionId::new();
        store
            .create_session(local, "omp", None, None, None)
            .await
            .unwrap();
        store.set_acp(local, "omp", None, &[]).await.unwrap();
        assert!(
            refused(agents.ask(ResumeChild { session: local }).await)
                .contains("cannot be resumed here"),
            "no agents.yaml entry"
        );
        let mut up = crate::store::ObservedUpsert::new(local, crate::ObservedSource::OmpTask, "A");
        up.state = Some(ObservedState::Running);
        let (watched, _) = store.upsert_observed(up).await.unwrap();
        assert_eq!(
            refused(agents.ask(ResumeChild { session: watched }).await),
            OBSERVED
        );
    }

    /// 75 §10: a resumed child gets exactly one actor — the live one (a
    /// harness that stayed up after its cancel, 06 §8.3) is stopped before
    /// the respawn from the row, and a row without a stored ACP session id
    /// is refused before anything is stopped. A stored skill name that no
    /// longer exists does not block the resume (75 §4).
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn resume_child_replaces_the_live_actor() {
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let dir = a.rt.data_dir.clone();
        acp::save(
            &dir,
            &serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n").unwrap(),
        )
        .unwrap();
        let child = SessionId::new();
        store
            .create_session(child, "omp", None, None, None)
            .await
            .unwrap();
        store
            .set_acp(child, "omp", Some(&dir), &["nope".into()])
            .await
            .unwrap();
        let old = AcpChild::spawn(AcpChild::new(
            child,
            "omp".into(),
            acp::Transport::Dial(Arc::new(Offline)),
            dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            store.clone(),
            a.rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        a.sessions.insert(
            child,
            Live {
                actor: LiveActor::Acp(old.clone()),
                parent: None,
                kind: SessionKind::Chat,
                direct_owner_turn: None,
            },
        );
        let agents = Agents::spawn(a);

        assert_eq!(
            refused(agents.ask(ResumeChild { session: child }).await),
            "omp: no harness session id stored; nothing to resume"
        );
        assert!(old.is_alive(), "refused before the live actor is touched");

        store.set_acp_session(child, "s1").await.unwrap();
        // The stored skill `nope` is unknown here: dropped with a warning
        // and a note to the child; the respawn proceeds.
        agents.ask(ResumeChild { session: child }).await.unwrap();
        assert!(!old.is_alive(), "the previous actor is stopped");
        assert!(
            agents.ask(UnloadSession { session: child }).await.unwrap(),
            "exactly one new live entry for the session"
        );
    }

    /// 146 D8: `resume_child` on a child that died mid-prompt (last row a
    /// prompt / dangling `ToolCall`) takes the boot respawn's path — the new
    /// actor is told `Respawn`, so its first turn is the continue prompt (here
    /// the harness binary is missing, so that turn is the `fail` turn whose
    /// `TurnStarted` text is the respawn marker) — and answers `Prompted`; an
    /// idle child (last row assistant text) is only reconnected (`Idle`, no
    /// turn); a child whose last turn was cancelled is `Idle` too, whatever
    /// its last row.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn resume_child_prompts_a_midprompt_child() {
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let dir = a.rt.data_dir.clone();
        acp::save(
            &dir,
            &serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n").unwrap(),
        )
        .unwrap();
        let (mid, idle, cancelled) = (SessionId::new(), SessionId::new(), SessionId::new());
        for id in [mid, idle, cancelled] {
            store
                .create_session(id, "omp", None, None, None)
                .await
                .unwrap();
            store.set_acp(id, "omp", Some(&dir), &[]).await.unwrap();
            store.set_acp_session(id, "s1").await.unwrap();
            store
                .append(id, &genai::chat::ChatMessage::user("go"))
                .await
                .unwrap();
        }
        store
            .append(idle, &genai::chat::ChatMessage::assistant("done"))
            .await
            .unwrap();
        a.last_stop
            .insert(cancelled, ("cancelled".into(), chrono::Utc::now()));
        let mut events = tap(&a.rt).await;
        let agents = Agents::spawn(a);

        assert_eq!(
            agents.ask(ResumeChild { session: mid }).await.unwrap(),
            ChildResumed::Prompted
        );
        let started = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(AgentEvent::TurnStarted { session, text, .. }) = events.recv().await
                    && session == mid
                {
                    break text;
                }
            }
        })
        .await
        .expect("the respawn prompt opens a turn on the child");
        assert_eq!(started, "<runtime>respawn after a theuth restart</runtime>");

        assert_eq!(
            agents.ask(ResumeChild { session: idle }).await.unwrap(),
            ChildResumed::Idle
        );
        assert_eq!(
            agents
                .ask(ResumeChild { session: cancelled })
                .await
                .unwrap(),
            ChildResumed::Idle
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(e) = events.try_recv() {
            assert!(
                !matches!(e, AgentEvent::TurnStarted { session, .. } if session == idle || session == cancelled),
                "an idle or cancelled child is not prompted: {e:?}"
            );
        }
    }

    // ----- spawn permit queue (01 §2.6, spawnstall 2026-10-07) -----
    //
    // The `Agents` actor is deliberately NOT bus-subscribed in these tests:
    // a native child's turn ends as `error` at once (no registry), so the
    // test ends a spawn turn itself by telling `TurnFinished`, exactly as
    // the bus would. Real time, no sleeps: every wait is on a channel.

    /// `ask`: run `f` on the actor's state — test-only inspection.
    pub(super) struct With<F>(pub(super) F);

    impl<F, R> Message<With<F>> for Agents
    where
        F: FnOnce(&mut Agents) -> R + Send + 'static,
        R: kameo::reply::Reply + Send + 'static,
    {
        type Reply = R;

        async fn handle(&mut self, m: With<F>, _: &mut Context<Self, Self::Reply>) -> R {
            (m.0)(self)
        }
    }

    /// Every `AgentEvent` on the bus, as a stream.
    #[derive(kameo::Actor)]
    struct Tap(tokio::sync::mpsc::UnboundedSender<AgentEvent>);

    impl Message<AgentEvent> for Tap {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, Self::Reply>) {
            let _ = self.0.send(e);
        }
    }

    /// A bus tap on `rt`.
    pub(super) async fn tap(rt: &Runtime) -> tokio::sync::mpsc::UnboundedReceiver<AgentEvent> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let tap = Tap::spawn_with_mailbox(Tap(tx), runtime::subscriber_mailbox());
        rt.subscribe::<Tap, AgentEvent>(&tap).await;
        rx
    }

    /// The text of the next `TurnStarted` on `session`, within 60 s (the
    /// failing test model is not instant under load; a logic error still fails).
    async fn next_turn(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        session: SessionId,
    ) -> String {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match rx.recv().await.expect("bus open") {
                    AgentEvent::TurnStarted {
                        session: s, text, ..
                    } if s == session => {
                        return text;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("a turn starts")
    }

    /// The next event on `session` matching `pick`, within 60 s (see `next_turn`).
    async fn next_event(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        pick: impl Fn(&AgentEvent) -> bool,
    ) -> AgentEvent {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let e = rx.recv().await.expect("bus open");
                if pick(&e) {
                    return e;
                }
            }
        })
        .await
        .expect("the event arrives")
    }

    /// A spawn of a child of `parent` named `name`, briefed `task`.
    fn spawn(parent: SessionId, name: &str, task: &str) -> SpawnChild {
        SpawnChild {
            parent,
            name: Some(name.into()),
            task: task.into(),
            agent: None,
            cwd: None,
            model: None,
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: String::new(),
            progress: true,
        }
    }

    /// `session`'s turn ended, as the bus reports it.
    fn finished(session: SessionId) -> AgentEvent {
        AgentEvent::TurnFinished {
            session,
            turn: TurnId::new(),
            stop_reason: "end_turn".into(),
            usage: crate::Usage::default(),
            context: 0,
        }
    }

    /// `use_skill(s)` with attachments: the skill's input carries them exactly as a
    /// `send_input`'s do, the `<skill>` text first, then one `Binary` part per file, in
    /// the user row the turn opens with. Without files it stays a plain text input.
    #[tokio::test]
    async fn use_skill_files_ride_on_the_skill_input() {
        let (scratch, a) = agents_with(false).await;
        let dir = skills::dir(&a.rt.data_dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("review.md"), "Review carefully.\n").unwrap();
        let shot = scratch.path().join("shot.png");
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, 4, 4);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[200u8, 30, 30].repeat(16)).unwrap();
        drop(w);
        std::fs::write(&shot, bytes).unwrap();
        let mut rx = tap(&a.rt).await;
        let store = a.store.clone();
        let (agents, chat) = rooted(a).await;
        let user_rows = |history: Vec<(i64, ChatMessage)>| {
            history
                .into_iter()
                .filter(|(_, m)| m.role == genai::chat::ChatRole::User)
                .map(|(_, m)| m)
                .collect::<Vec<_>>()
        };

        agents
            .ask(UseSkill {
                session: Some(chat),
                names: vec!["review".into()],
                args: "look at this".into(),
                files: vec![shot.clone()],
            })
            .await
            .unwrap();
        let text = next_turn(&mut rx, chat).await;
        assert!(
            text.contains("<skill name=\"review\">") && text.contains("look at this"),
            "{text}"
        );
        let (_, _, history) = store.frame(chat).await.unwrap();
        let rows = user_rows(history);
        let opener = rows.last().expect("the skill's user row");
        let parts = opener.content.parts();
        assert!(
            matches!(parts.first(), Some(genai::chat::ContentPart::Text(t)) if t.contains("look at this")),
            "{parts:?}"
        );
        let binaries = parts
            .iter()
            .filter(|p| matches!(p, genai::chat::ContentPart::Binary(_)))
            .count();
        assert_eq!(binaries, 1, "one image part for the one file: {parts:?}");

        // No files: the same skill input as before the field existed.
        agents.tell(finished(chat)).await.unwrap();
        agents
            .ask(UseSkill {
                session: Some(chat),
                names: vec!["review".into()],
                args: "again".into(),
                files: Vec::new(),
            })
            .await
            .unwrap();
        next_turn(&mut rx, chat).await;
        let (_, _, history) = store.frame(chat).await.unwrap();
        let rows = user_rows(history);
        let plain = rows
            .iter()
            .rev()
            .find(|m| text_of(&m.content).contains("again"))
            .expect("second row");
        assert!(
            !plain
                .content
                .parts()
                .iter()
                .any(|p| matches!(p, genai::chat::ContentPart::Binary(_))),
            "{:?}",
            plain.content
        );
    }

    /// A root session and the actor over `a`.
    pub(super) async fn rooted(mut a: Agents) -> (ActorRef<Agents>, SessionId) {
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        (Agents::spawn(a), p)
    }

    /// A registry another test's runtime dropped stays registered under the process-wide name,
    /// dead: a new root of a later test must not ask it for the default hidden categories (that
    /// failed `session` with "actor not running" for every test after it).
    #[test]
    fn a_dead_registry_left_by_another_test_does_not_fail_a_new_root() {
        crate::with_test_registry(async {
            let scratch = crate::test_dir("dead-registry");
            tools::registry::start(&Runtime::new(
                figment::Figment::new(),
                scratch.path().to_path_buf(),
            ))
            .await
            .unwrap();
        });
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (_scratch, mut a) = agents_with(false).await;
                a.session(None, None, None, (None, None)).await.unwrap();
            });
    }

    /// Native permits free in `root`'s tree, and whether `child` is queued.
    async fn pool_state(
        agents: &ActorRef<Agents>,
        root: SessionId,
        child: SessionId,
    ) -> (usize, bool) {
        agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&root].native.available_permits(),
                    a.queued.contains_key(&child),
                )
            }))
            .await
            .unwrap()
    }

    /// T1: with one native slot, the first spawn starts and the second is
    /// queued — the parent's reply says so and names the running child —
    /// with nothing routed into the queued child and no permit left.
    #[tokio::test]
    async fn second_spawn_queues_and_tells_the_parent() {
        let (_scratch, a) = agents().await;
        let (agents, p) = rooted(a).await;
        let (_, x, queued) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert!(queued.is_none(), "a free slot: started");
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        let notice = queued.expect("no slot: queued");
        assert!(
            notice.starts_with(
                "Queued: all 1 native child slots of this orchestrator are busy (running: x since "
            ),
            "{notice}"
        );
        assert!(
            notice.ends_with("Messages you send it are delivered after its brief."),
            "{notice}"
        );
        let (routed_x, routed_y) = agents
            .ask(With(move |a: &mut Agents| {
                (a.last_input.contains_key(&x), a.last_input.contains_key(&y))
            }))
            .await
            .unwrap();
        assert!(routed_x && !routed_y, "the brief waits with the permit");
        assert_eq!(pool_state(&agents, p, y).await, (0, true));
    }

    /// T2: a peer message to a queued child is held, not routed; when the
    /// running child's turn ends the queued child's first input is its
    /// brief and the held message comes second, under exactly one permit,
    /// which the supervisor lets go of when its turn ends. The semaphore
    /// count is not read after that: the held message is a peer input, and
    /// when y's actor has already opened it as a bounded turn its 50 §8 gate
    /// takes the permit the instant it frees (a race the test must not pin).
    #[tokio::test]
    async fn held_message_follows_the_brief() {
        let (_scratch, a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "first");
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        assert!(queued.is_some());
        agents
            .ask(Deliver {
                from: p,
                to: format!("session:{y}"),
                text: "hello y".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();
        let (held, routed) = agents
            .ask(With(move |a: &mut Agents| {
                (a.queued[&y].held.len(), a.last_input.contains_key(&y))
            }))
            .await
            .unwrap();
        assert_eq!((held, routed), (1, false), "held, nothing routed");

        agents.tell(finished(x)).await.unwrap();
        assert_eq!(next_turn(&mut rx, y).await, "second", "the brief is first");
        let second = next_turn(&mut rx, y).await;
        assert!(
            second.contains("hello y"),
            "the held message follows: {second}"
        );
        assert_eq!(
            pool_state(&agents, p, y).await,
            (0, false),
            "y holds the one permit"
        );
        agents.tell(finished(y)).await.unwrap();
        let released = agents
            .ask(With(move |a: &mut Agents| {
                a.child_turns.get(&y).is_none_or(|ct| ct.permit.is_none())
            }))
            .await
            .unwrap();
        assert!(released, "the spawn permit goes when y's turn ends");
    }

    /// 183 F11: a contact's first message waiting for the owner never blocks the chat it
    /// asks for: the owner's own turn runs, another session's peer message is delivered, an
    /// allowed message into the same chat is admitted and started (on v2.19.0 it queued
    /// behind the held one), and Allow once then queues the held one as any admitted message.
    #[tokio::test]
    async fn a_waiting_first_message_leaves_the_chat_working() {
        use crate::communication::network::{A2aPrincipal, ContactsHeld, contact_endpoint};
        let (_scratch, mut a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        // Two owner roots: they may message each other (as two chats of the owner do).
        let owner = crate::communication::PeerScope::Owner;
        let chat = a.new_root(None, owner, None, None).await.unwrap();
        let other = a.new_root(None, owner, None, None).await.unwrap();
        let binding = a
            .store
            .bind_peer("bob", &contact_endpoint("bob-endpoint"))
            .await
            .unwrap();
        let principal = A2aPrincipal {
            binding: binding.id,
            export: "hi-there".into(),
            session: chat,
            route: CancellationToken::new(),
            contact: Some(crate::communication::ContactOrigin {
                contact: "bob".into(),
                machine: "b".into(),
                export: "hi-there".into(),
                mode: crate::communication::ShareMode::Cautious,
            }),
            ask_first: true,
        };
        let mut m = a2a_types::Message::new(
            a2a_types::Role::User,
            vec![a2a_types::Part::text("hello owner")],
        );
        m.message_id = "m-1".into();
        let req = a2a_types::SendMessageRequest {
            message: m,
            configuration: None,
            metadata: None,
            tenant: None,
        };
        let held = a.admit_send(&principal, &req).await.unwrap().task;
        assert_eq!(
            held.status,
            crate::store::communication::A2aTaskStatus::AuthRequired
        );
        let agents = Agents::spawn(a);
        agents
            .ask(SendInput {
                session: Some(chat),
                text: "the owner's own turn".into(),
                files: Vec::new(),
                delivery: Default::default(),
                id: None,
                channel: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        assert!(
            next_turn(&mut rx, chat)
                .await
                .contains("the owner's own turn")
        );
        agents.tell(finished(chat)).await.unwrap();
        agents
            .ask(Deliver {
                from: other,
                to: format!("session:{chat}"),
                text: "a peer's message".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();
        assert!(next_turn(&mut rx, chat).await.contains("a peer's message"));
        let waiting = agents.ask(ContactsHeld).await.unwrap();
        assert_eq!(
            waiting.len(),
            1,
            "the first message still waits for the owner"
        );
        assert_eq!(waiting[0].preview, "hello owner");
        agents.tell(finished(chat)).await.unwrap();

        let mut m = a2a_types::Message::new(
            a2a_types::Role::User,
            vec![a2a_types::Part::text("an allowed message")],
        );
        m.message_id = "m-2".into();
        let allowed = agents
            .ask(crate::communication::network::A2aSend {
                principal: A2aPrincipal {
                    ask_first: false,
                    ..principal
                },
                request: a2a_types::SendMessageRequest {
                    message: m,
                    configuration: Some(a2a_types::SendMessageConfiguration {
                        accepted_output_modes: Some(vec!["text/plain".into()]),
                        task_push_notification_config: None,
                        history_length: Some(0),
                        return_immediately: Some(true),
                    }),
                    metadata: None,
                    tenant: None,
                },
            })
            .await
            .unwrap();
        let a2a_types::SendMessageResponse::Task(allowed) = allowed else {
            panic!("a task")
        };
        assert_ne!(
            allowed.status.state,
            a2a_types::TaskState::Submitted,
            "admitted and started though one waits for the owner"
        );
        let released = agents
            .ask(crate::communication::network::ContactRelease {
                contact: "bob".into(),
                export: Some("hi-there".into()),
                allow: true,
            })
            .await
            .unwrap();
        assert_eq!(released, 1);
        assert!(agents.ask(ContactsHeld).await.unwrap().is_empty());
    }

    /// T3: a queued child stopped by the user never gets its brief: the
    /// wait is aborted, its ticket released, the error published; when the
    /// slot frees it stays free.
    #[tokio::test]
    async fn stopped_queued_child_never_starts() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        let (_, y, _) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        agents
            .ask(Cancel {
                session: y,
                keep: None,
                scope: CancelScope::Root,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::Error { session, .. } if *session == y),
        )
        .await;
        assert!(
            matches!(e, AgentEvent::Error { message, .. } if message == "spawn cancelled before it started")
        );
        let (queued, counted) = agents
            .ask(With(move |a: &mut Agents| {
                (a.queued.contains_key(&y), a.ledger.activity(y).is_some())
            }))
            .await
            .unwrap();
        assert!(!queued && !counted, "dropped and its ticket released");
        agents.tell(finished(x)).await.unwrap();
        // Anything y would have started is ordered before this round trip.
        let (free, routed_y) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&p].native.available_permits(),
                    a.last_input.contains_key(&y),
                )
            }))
            .await
            .unwrap();
        assert_eq!((free, routed_y), (1, false), "the stale brief never ran");
    }

    /// 133 §2: a `Root` cancel of the parent leaves its running child alone
    /// (ledger untouched, still running, actor alive); `Tree` stops both.
    #[tokio::test]
    async fn root_cancel_spares_running_children_tree_cancel_does_not() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "first");
        // No model here: the child's turn ends at once; wait for that, then mark it running by hand.
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == x),
        )
        .await;
        let (ep, ex) = agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(x);
                (a.ledger.epoch(p), a.ledger.epoch(x))
            }))
            .await
            .unwrap();
        agents
            .ask(Cancel {
                session: p,
                keep: None,
                scope: CancelScope::Root,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let (ep2, ex2, running, alive) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.ledger.epoch(p),
                    a.ledger.epoch(x),
                    a.running.contains(&x),
                    a.sessions[&x].actor.is_alive(),
                )
            }))
            .await
            .unwrap();
        assert!(ep2 > ep, "the parent is cancelled");
        assert_eq!(ex2, ex, "the child's ledger is untouched");
        assert!(running && alive, "the child keeps working");
        agents
            .ask(Cancel {
                session: p,
                keep: None,
                scope: CancelScope::Tree,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let (ep3, ex3) = agents
            .ask(With(move |a: &mut Agents| {
                (a.ledger.epoch(p), a.ledger.epoch(x))
            }))
            .await
            .unwrap();
        assert!(ep3 > ep2 && ex3 > ex2, "tree: both cancelled");
    }

    /// T5: a human input into a queued child promotes it: the brief runs at
    /// once, then the human text, with no permit taken and the running
    /// sibling untouched.
    #[tokio::test]
    async fn human_input_promotes_a_queued_child() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, _x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        assert!(queued.is_some());
        agents
            .ask(SendInput {
                channel: None,
                session: Some(y),
                text: "hurry".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        assert_eq!(next_turn(&mut rx, y).await, "second", "the brief first");
        assert_eq!(next_turn(&mut rx, y).await, "hurry", "then the human");
        let (free, queued, permit_free) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&p].native.available_permits(),
                    a.queued.contains_key(&y),
                    a.child_turns[&y].permit.is_none(),
                )
            }))
            .await
            .unwrap();
        assert_eq!(
            (free, queued, permit_free),
            (0, false, true),
            "promoted permit-free"
        );
    }

    /// 145: a finished job's result for `p` — the `Settle` path `inject`s as
    /// a `<job_result>` harness input (`Automatic`).
    async fn job_done(agents: &ActorRef<Agents>, p: SessionId, id: &str, out: &str) {
        let op = tools::Activity::untracked(p, tools::Kind::Command("t")).id();
        agents
            .ask(Settle::FinishedWithResult {
                op,
                result: JobEvent::Finished {
                    session: p,
                    id: JobId(id.into()),
                    command: "echo".into(),
                    exit: JobExit::Exited(0),
                    secs: 1,
                    output: out.into(),
                    inline: false,
                    pty: false,
                    kind: JobKind::Shell,
                    files: Vec::new(),
                    structured: None,
                },
            })
            .await
            .unwrap();
    }

    async fn set_talk(agents: &ActorRef<Agents>, p: SessionId, open: bool) {
        agents
            .ask(SetTalk {
                session: p,
                live: Some(TalkLive {
                    open,
                    promote_after_ms: None,
                }),
            })
            .await
            .unwrap();
    }

    /// `true` when no `TurnStarted` for `session` arrives within `ms`.
    async fn no_turn_within(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        session: SessionId,
        ms: u64,
    ) -> bool {
        tokio::time::timeout(Duration::from_millis(ms), async {
            loop {
                if let AgentEvent::TurnStarted { session: s, .. } = rx.recv().await.expect("bus")
                    && s == session
                {
                    return;
                }
            }
        })
        .await
        .is_err()
    }

    /// Parked count on `p`.
    async fn parked(agents: &ActorRef<Agents>, p: SessionId) -> usize {
        agents
            .ask(With(move |a: &mut Agents| {
                a.talk.get(&p).map_or(0, |t| t.parked.len())
            }))
            .await
            .unwrap()
    }

    /// 145 A1: a closed window parks harness inputs for an idle talk session
    /// (`InputsParked` counts them, nothing is routed); opening it starts one
    /// turn whose text holds both envelopes in arrival order.
    #[tokio::test]
    async fn closed_window_parks_and_opening_coalesces() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        job_done(&agents, p, "j2", "two").await;
        let mut seen = Vec::new();
        for _ in 0..2 {
            if let AgentEvent::InputsParked { count, .. } =
                next_event(&mut rx, |e| matches!(e, AgentEvent::InputsParked { .. })).await
            {
                seen.push(count);
            }
        }
        assert_eq!(seen, [1, 2]);
        assert_eq!(parked(&agents, p).await, 2);
        assert!(no_turn_within(&mut rx, p, 300).await, "nothing routed");
        set_talk(&agents, p, true).await;
        let text = next_turn(&mut rx, p).await;
        let (one, two) = (
            text.find("id=\"j1\"").unwrap(),
            text.find("id=\"j2\"").unwrap(),
        );
        assert!(one < two, "{text}");
        assert!(text.contains("</job_result>\n\n<job_result"), "{text}");
        assert_eq!(parked(&agents, p).await, 0);
    }

    /// 145 A2: on an open window two harness inputs 50 ms apart share one
    /// turn; 500 ms apart they get one each.
    #[tokio::test]
    async fn open_window_coalesces_within_the_window_only() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, true).await;
        job_done(&agents, p, "j1", "one").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        job_done(&agents, p, "j2", "two").await;
        let text = next_turn(&mut rx, p).await;
        assert!(
            text.contains("id=\"j1\"") && text.contains("id=\"j2\""),
            "{text}"
        );
        // The test model fails at once, but under load not instantly: the
        // second pair starts from an idle actor, so a queued pair cannot be
        // mistaken for a coalesced one.
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == p),
        )
        .await;
        job_done(&agents, p, "j3", "three").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        job_done(&agents, p, "j4", "four").await;
        let third = next_turn(&mut rx, p).await;
        assert!(
            third.contains("id=\"j3\"") && !third.contains("id=\"j4\""),
            "{third}"
        );
        let fourth = next_turn(&mut rx, p).await;
        assert!(fourth.contains("id=\"j4\""), "{fourth}");
    }

    /// 145 A3: the cap releases a parked input with the window still closed.
    #[tokio::test]
    async fn cap_releases_parked_input_while_closed() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        assert_eq!(parked(&agents, p).await, 1);
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(TALK_PARK_CAP_MS + 1)).await;
        tokio::time::resume();
        let text = next_turn(&mut rx, p).await;
        assert!(text.contains("id=\"j1\""), "{text}");
        assert_eq!(parked(&agents, p).await, 0);
    }

    /// 145 A4: a human input on a session with parked items starts its own
    /// turn first; the parked items follow it as steers (here: the next turn,
    /// since the test model fails at once).
    #[tokio::test]
    async fn human_input_releases_parked_items_as_steers() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(p),
                text: "hurry".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        assert_eq!(next_turn(&mut rx, p).await, "hurry", "the human first");
        assert_eq!(parked(&agents, p).await, 0);
        let text = next_turn(&mut rx, p).await;
        assert!(text.contains("id=\"j1\""), "{text}");
    }

    /// 145 A6: the talk ending releases parked items and forgets the session.
    #[tokio::test]
    async fn talk_ending_releases_parked_items() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        assert_eq!(parked(&agents, p).await, 1);
        agents
            .ask(SetTalk {
                session: p,
                live: None,
            })
            .await
            .unwrap();
        let text = next_turn(&mut rx, p).await;
        assert!(text.contains("id=\"j1\""), "{text}");
        let gone = agents
            .ask(With(move |a: &mut Agents| !a.talk.contains_key(&p)))
            .await
            .unwrap();
        assert!(gone);
        // Without a talk the next result routes at once, as before.
        job_done(&agents, p, "j2", "two").await;
        assert!(next_turn(&mut rx, p).await.contains("id=\"j2\""));
    }

    /// A `<cell_result>` for `p` as the cells actor delivers it (171 L3); `kind` may carry
    /// [`QUIET_KIND`] the way a 139 `harness_outbox` row does.
    async fn cell_done(agents: &ActorRef<Agents>, p: SessionId, kind: &str, run: &str, wake: bool) {
        agents
            .ask(HarnessDeliver {
                session: p,
                kind: format!("{kind}{run}"),
                text: run.into(),
                wrapped: format!("<cell_result run=\"{run}\" exit=\"0\">\nok\n</cell_result>"),
                wake,
            })
            .await
            .unwrap();
    }

    async fn human(agents: &ActorRef<Agents>, p: SessionId, text: &str) {
        agents
            .ask(SendInput {
                channel: None,
                session: Some(p),
                text: text.into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
    }

    /// 171 §9.3: a quiet result starts no turn; the next turn — the human's — carries it,
    /// ahead of the human's text. Parked items live in memory only (the cells actor
    /// re-parks undelivered runs at engine start).
    #[tokio::test]
    async fn parked_cell_result_joins_the_next_turn_and_starts_none() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_1", false).await;
        assert!(no_turn_within(&mut rx, p, 300).await, "parked, no turn");
        human(&agents, p, "what now?").await;
        let text = next_turn(&mut rx, p).await;
        let (cell, asked) = (
            text.find("run=\"r_1\"").unwrap(),
            text.find("what now?").unwrap(),
        );
        assert!(cell < asked, "{text}");
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }

    /// 171 §9.3: a waking result on an idle session starts exactly one turn.
    #[tokio::test]
    async fn waking_cell_result_starts_one_turn() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_1", true).await;
        assert!(next_turn(&mut rx, p).await.contains("run=\"r_1\""));
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }

    /// 171 §9.3: two parked results (one through the 139 outbox marker) and a waking one
    /// share the turn the waking one opens, in arrival order.
    #[tokio::test]
    async fn parked_and_waking_results_keep_arrival_order() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_1", false).await;
        cell_done(&agents, p, &format!("{QUIET_KIND}cell "), "r_2", true).await;
        assert!(no_turn_within(&mut rx, p, 300).await, "both parked");
        cell_done(&agents, p, "cell ", "r_3", true).await;
        let text = next_turn(&mut rx, p).await;
        let at = |run: &str| text.find(&format!("run=\"{run}\"")).unwrap();
        assert!(at("r_1") < at("r_2") && at("r_2") < at("r_3"), "{text}");
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }

    /// 171F B22: Ask theuth on a parked run (the same run again, with a wake) opens one turn
    /// that carries the run once.
    #[tokio::test]
    async fn asking_about_a_parked_run_delivers_it_once() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_x", false).await;
        assert!(no_turn_within(&mut rx, p, 300).await, "parked");
        cell_done(&agents, p, "cell ", "r_x", true).await;
        let text = next_turn(&mut rx, p).await;
        assert_eq!(
            text.matches("<cell_result run=\"r_x\"").count(),
            1,
            "{text}"
        );
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }

    /// 171F4 T2-5: five parked runs of one cell, then one of another, reach the next turn as
    /// two results — the first is the cell's newest with `runs="5"` and the earlier exits that
    /// differ from its own.
    #[tokio::test]
    async fn a_cells_repeats_fold_into_its_newest_result() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let runs = [("r_1", "1", "1"), ("r_2", "1", "0"), ("r_3", "1", "1")];
        let more = [("r_4", "1", "0"), ("r_5", "1", "0"), ("r_o", "2", "0")];
        for (run, cell, exit) in runs.into_iter().chain(more) {
            agents
                .ask(HarnessDeliver {
                    session: p,
                    kind: format!("cell {cell}"),
                    text: run.into(),
                    wrapped: format!(
                        "<cell_result run=\"{run}\" cell=\"{cell}\" message=\"4\" exit=\"{exit}\">\nok\n</cell_result>"
                    ),
                    wake: false,
                })
                .await
                .unwrap();
        }
        assert!(no_turn_within(&mut rx, p, 300).await, "all parked");
        human(&agents, p, "what now?").await;
        let text = next_turn(&mut rx, p).await;
        assert_eq!(text.matches("<cell_result ").count(), 2, "{text}");
        assert!(
            text.contains("<cell_result run=\"r_5\" cell=\"1\" message=\"4\" exit=\"0\" runs=\"5\" earlier=\"2 failed\">"),
            "{text}"
        );
        assert!(text.find("run=\"r_5\"").unwrap() < text.find("run=\"r_o\"").unwrap());
        assert!(
            text.contains("run=\"r_o\" cell=\"2\" message=\"4\" exit=\"0\">"),
            "{text}"
        );
    }

    /// 171 HANDOFF-Z-1: work admitted under an owner with no `sessions` row (a note cell
    /// kernel's session id) blocks only that owner, never an unrelated session.
    #[tokio::test]
    async fn rowless_owner_blocks_no_other_session() {
        let (_scratch, mut a) = agents().await;
        a.ledger.certify();
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);
        let ghost = SessionId::new();
        let kind = tools::Kind::Pty(JobId("k1".into()));
        let op = tools::Operation {
            id: tools::Activity::untracked(ghost, kind.clone()).id(),
            owner: ghost,
            kind,
        };
        agents.ask(Admit(op)).await.unwrap();
        let (other, own) = agents
            .ask(With(move |a: &mut Agents| {
                (a.ledger.activity(p), a.ledger.activity(ghost))
            }))
            .await
            .unwrap();
        assert_eq!(other, None, "an unrelated session is not blocked");
        assert!(own.is_some(), "the owner's own work still counts");
    }

    /// L1 (171 inv. 3): a job announced with a `cell:` name, or idling under one, becomes
    /// neither `<job_result>` nor `<job_idle>`; an agent job beside it still does.
    #[tokio::test]
    async fn cell_jobs_are_never_job_result_or_job_idle() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _t) = in_turn(&mut a).await;
        let op = |id: &str| tools::Operation {
            id: tools::Activity::untracked(p, tools::Kind::Pty(JobId(id.into()))).id(),
            owner: p,
            kind: tools::Kind::Pty(JobId(id.into())),
        };
        let idle = |op: &tools::Operation, id: &str, name: Option<&str>| Notice::JobIdle {
            op: op.id,
            event: JobEvent::Idle {
                session: p,
                id: JobId(id.into()),
                command: "bash".into(),
                name: name.map(str::to_owned),
                quiet_secs: 61,
                secs: 90,
                nudge: 1,
                user_typed_secs: None,
                output: "$ ".into(),
                why: String::new(),
            },
        };
        let finished = |op: &tools::Operation, id: &str| Settle::FinishedWithResult {
            op: op.id,
            result: JobEvent::Finished {
                session: p,
                id: JobId(id.into()),
                command: "bash".into(),
                exit: JobExit::Exited(0),
                secs: 1,
                output: "bye".into(),
                inline: false,
                pty: true,
                kind: JobKind::Pty,
                files: Vec::new(),
                structured: None,
            },
        };
        a.cell_jobs.observe(&JobEvent::Started {
            session: p,
            id: JobId("k1".into()),
            command: "bash".into(),
            call_id: String::new(),
            log: PathBuf::new(),
            name: Some("cell:bash 5.2 (Homebrew)".into()),
            pty: true,
            kind: JobKind::Pty,
        });
        let (k1, k2, j1) = (op("k1"), op("k2"), op("j1"));
        for o in [&k1, &k2, &j1] {
            a.ledger.admit_op(o);
        }
        a.notice(idle(&k1, "k1", None)).await;
        a.notice(idle(&k2, "k2", Some("cell:zsh"))).await;
        a.settle(finished(&k1, "k1")).await;
        assert_eq!(a.ledger.pending_count(p), 0, "no input for cell jobs");
        assert!(
            !a.cell_jobs.is_cell(p, &JobId("k1".into())),
            "forgotten once finished"
        );
        a.notice(idle(&j1, "j1", None)).await;
        a.settle(finished(&j1, "j1")).await;
        assert_eq!(a.ledger.pending_count(p), 2, "an agent job still reports");
    }

    /// A fake node `box` on `a`: the harness side of its one connection.
    #[cfg(not(target_os = "ios"))]
    fn node(a: &Agents, name: &str) -> crate::acp_child::tests::Fake {
        let (fake, dialer) = crate::acp_child::tests::Fake::new();
        a.nodes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(name.into(), ("fake".into(), dialer));
        fake
    }

    /// A spawn of a child of `parent` on node `node`.
    #[cfg(not(target_os = "ios"))]
    fn spawn_on(parent: SessionId, node: &str, name: &str, task: &str) -> SpawnChild {
        SpawnChild {
            agent: Some(node.into()),
            ..spawn(parent, name, task)
        }
    }

    /// T4: the pools are separate — with the one native slot taken, a node
    /// child starts at once from the external pool; with the one external
    /// slot taken, a second node child queues while a native spawn still
    /// starts.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn native_and_external_pools_are_separate() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let (agents, p) = rooted(a).await;
        let (_, _x, _) = agents.ask(spawn(p, "x", "native")).await.unwrap();
        let (_, _, queued) = agents
            .ask(spawn_on(p, "box", "e1", "remote one"))
            .await
            .unwrap();
        assert!(queued.is_none(), "the native pool being full is irrelevant");
        fake.handshake(Vec::new(), None).await;
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "remote one", "the brief reached the harness");
        let (_, e2, queued) = agents
            .ask(spawn_on(p, "box", "e2", "remote two"))
            .await
            .unwrap();
        let notice = queued.expect("the one external slot is held");
        assert!(notice.starts_with("Queued: all 1 external child slots of this orchestrator are busy (running: e1 since "), "{notice}");
        let (ext_free, nat_free, e2_queued) = agents
            .ask(With(move |a: &mut Agents| {
                let pools = &a.pools[&p];
                (
                    pools.external.available_permits(),
                    pools.native.available_permits(),
                    a.queued.contains_key(&e2),
                )
            }))
            .await
            .unwrap();
        assert_eq!((ext_free, nat_free, e2_queued), (0, 0, true));
        // The native pool frees: a native spawn starts although external is full.
        agents.tell(finished(_x)).await.unwrap();
        let (_, _, queued) = agents.ask(spawn(p, "z", "native two")).await.unwrap();
        assert!(
            queued.is_none(),
            "native spawns never wait on the external pool"
        );
    }

    /// T6 (D6): a node harness that drops mid-prompt ends the spawn turn as
    /// `error`, and the supervisor — bus-subscribed here, as in production —
    /// releases the external permit with the turn.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn harness_exit_releases_the_external_permit() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        // Subscribed first: the bus tells subscribers in registration order,
        // so the supervisor has handled an event before the tap sees it.
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, queued) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        assert!(queued.is_none());
        fake.handshake(Vec::new(), None).await;
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "go");
        let held = agents
            .ask(With(move |a: &mut Agents| {
                a.pools[&p].external.available_permits()
            }))
            .await
            .unwrap();
        assert_eq!(held, 0, "the spawn turn holds the external permit");
        // The harness goes away with the prompt in flight.
        drop(fake);
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        assert!(
            matches!(e, AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "error")
        );
        // The bus delivered the same event to the supervisor before this ask.
        let (free, turn) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&p].external.available_permits(),
                    a.child_turns.contains_key(&e1),
                )
            }))
            .await
            .unwrap();
        assert_eq!((free, turn), (1, false), "permit released with the turn");
    }

    /// A node child's `agent` and `model` columns hold the node's name (the harness convention), and a native
    /// node reports no model select — so without the spawn's own `model` recorded as the child's `harness_model`
    /// nothing names the model it runs, and every surface falls back to the node name. The spawn's model lands
    /// in the row and as `HarnessModelChanged`; the node name stays in `agent` only.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn node_child_without_a_reported_model_records_the_requested_one() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (agents, p) = rooted(a).await;
        let mut rx = tap(&rt).await;
        let mut m = spawn_on(p, "box", "e1", "go");
        m.model = Some("anthropic/claude-opus-5-5".into());
        let (_, e1, _) = agents.ask(m).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::HarnessModelChanged { session, .. } if *session == e1),
        )
        .await;
        assert!(
            matches!(&e, AgentEvent::HarnessModelChanged { model, .. } if model == "anthropic/claude-opus-5-5"),
            "{e:?}"
        );
        let row = store.session(e1).await.unwrap().unwrap();
        assert_eq!(
            row.harness_model.as_deref(),
            Some("anthropic/claude-opus-5-5")
        );
        assert_eq!(row.agent.as_deref(), Some("box"));
    }

    /// A node's native session advertises its model as a `model` select; picking another model on the
    /// child is a `session/set_config_option` to the node (it owns the session), not a refusal here. The
    /// node's answer is what the row records (`harness_model`, `HarnessModelChanged`), and the reply names
    /// the new model even when only the node's catalog knows it.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn set_model_on_a_node_child_is_sent_to_the_node_and_recorded() {
        fn model_select(
            current: &str,
        ) -> Vec<agent_client_protocol::v1::schema::SessionConfigOption> {
            serde_json::from_value(serde_json::json!([{
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": current,
                "options": [
                    {"value": "anthropic/claude-opus-5-5", "name": "Opus 5.5"},
                    {"value": "anthropic/claude-sonnet-5-5", "name": "Sonnet 5.5"},
                    {"value": "node-only/model-x", "name": "Model X"},
                ],
            }]))
            .unwrap()
        }
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (agents, p) = rooted(a).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(model_select("anthropic/claude-opus-5-5"), None)
            .await;
        // The brief's turn ends first: a switch mid-turn would only be queued.
        let (turn, _) = fake.prompt().await;
        fake.end_turn(&turn);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        assert_eq!(
            store
                .session(e1)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("anthropic/claude-opus-5-5"),
            "the node's own model select is the child's model"
        );

        for new in ["anthropic/claude-sonnet-5-5", "node-only/model-x"] {
            let ask = tokio::spawn({
                let agents = agents.clone();
                async move {
                    agents
                        .ask(SetModel {
                            session: Some(e1),
                            model: new.into(),
                            manual: true,
                        })
                        .await
                }
            });
            let (id, key, value) = fake.set_option().await;
            assert_eq!(
                (key.as_str(), value.as_str()),
                ("model", new),
                "what the node received"
            );
            fake.respond(
                &id,
                agent_client_protocol::v1::schema::SetSessionConfigOptionResponse::new(
                    model_select(new),
                ),
            );
            let info = ask.await.unwrap().expect("the node accepted it");
            assert_eq!(info.id, new);
            let e = next_event(
                &mut rx,
                |e| matches!(e, AgentEvent::HarnessModelChanged { session, .. } if *session == e1),
            )
            .await;
            assert!(
                matches!(&e, AgentEvent::HarnessModelChanged { model, .. } if model == new),
                "{e:?}"
            );
            let row = store.session(e1).await.unwrap().unwrap();
            assert_eq!(row.harness_model.as_deref(), Some(new));
            assert_eq!(
                row.agent.as_deref(),
                Some("box"),
                "the node name stays in `agent`"
            );
        }

        // A node that refuses is not pretended to have switched.
        let ask = tokio::spawn({
            let agents = agents.clone();
            async move {
                agents
                    .ask(SetModel {
                        session: Some(e1),
                        model: "anthropic/claude-opus-5-5".into(),
                        manual: true,
                    })
                    .await
            }
        });
        let (id, _, _) = fake.set_option().await;
        fake.send(serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "no key for anthropic on box"}}));
        let err = ask.await.unwrap().expect_err("the refusal comes back");
        assert!(
            format!("{err:?}").contains("no key for anthropic on box"),
            "{err:?}"
        );
        assert_eq!(
            store
                .session(e1)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("node-only/model-x"),
            "a refused switch leaves the row as it was"
        );
    }

    /// 141 §5.4: a watch-only row is never driven — `session()` (the one
    /// choke point behind send_input/steer/undo/compact/resume) refuses it
    /// with [`OBSERVED`]; it is not a peer (`resolve`, `enqueue_peer`); the
    /// directory lists it `send: false`; the roster state follows the
    /// harness's state; a repeat announce is the same row.
    #[tokio::test]
    async fn observed_rows_are_refused_as_targets_and_listed_watch_only() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let acp = SessionId::new();
        a.store
            .create_session(acp, "omp", Some(root), Some("omp"), None)
            .await
            .unwrap();
        let mut up =
            crate::store::ObservedUpsert::new(acp, crate::ObservedSource::OmpTask, "ReadA");
        up.name = Some("ReadA");
        up.state = Some(ObservedState::Running);
        let (child, created) = a.store.upsert_observed(up).await.unwrap();
        assert!(created);
        let err = match a.session(Some(child), None, None, (None, None)).await {
            Err(e) => e.to_string(),
            Ok(_) => panic!("watch-only rows are never driven"),
        };
        assert_eq!(err, OBSERVED);
        assert!(!a.sessions.contains_key(&child), "no actor was spawned");
        let err = match a.resolve(root, &format!("session:{child}")).await {
            Err(e) => e,
            Ok(_) => panic!("not a peer"),
        };
        assert!(err.ends_with(OBSERVED_PEER), "{err}");
        let rows = a.directory(root).await.unwrap();
        let row = rows
            .iter()
            .find(|r| r.address == format!("session:{child}"))
            .expect("listed");
        assert!(!row.send && !row.reply, "{row:?}");
        let infos = a.view().agents(root).await;
        let info = infos.iter().find(|i| i.id == child).expect("in the tree");
        assert_eq!(info.state, AgentState::Running, "{info:?}");
        assert_eq!(info.kind, SessionKind::Observed);
        assert_eq!(
            info.observed.as_ref().map(|o| o.external.as_str()),
            Some("ReadA")
        );
        assert_eq!(info.parent, acp);
        // Engine restart with the harness gone: lost contact, published.
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        a.mark_observed_lost().await;
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::ObservedChildChanged { child: c, .. } if *c == child),
        )
        .await;
        let AgentEvent::ObservedChildChanged { observed, .. } = e else {
            unreachable!()
        };
        assert_eq!(observed.state, ObservedState::Unknown);
        assert_eq!(observed.stop.as_deref(), Some("lost contact"));
        let infos = a.view().agents(root).await;
        let info = infos.iter().find(|i| i.id == child).unwrap();
        assert_eq!(
            info.state,
            AgentState::Idle,
            "unknown shows idle, labelled by the UI"
        );
    }

    /// 141 §7.7: `Cancel` on a watch-only child (no actor of its own) is
    /// forwarded to the harness actor that runs it; with
    /// `capabilities.cancel` that is a `session/cancel` on the child's own
    /// id. The parent's turn is untouched.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn cancel_of_an_observed_child_is_forwarded_to_its_harness() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        let actor = agents
            .ask(With(move |a: &mut Agents| match &a.sessions[&e1].actor {
                LiveActor::Acp(a) => a.clone(),
                LiveActor::Native(_) => unreachable!(),
            }))
            .await
            .unwrap();
        let mut ann = acp::ChildAnnounce::new(acp::ChildSource::Rfd, "sess_child_1");
        ann.title = Some("Reader".into());
        ann.can_cancel = Some(true);
        ann.state = Some(acp::ChildState::Running);
        actor.tell(acp::Update::Subagent(ann)).await.unwrap();
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::ObservedChildChanged { parent, .. } if *parent == e1),
        )
        .await;
        let AgentEvent::ObservedChildChanged { child, .. } = e else {
            unreachable!()
        };
        agents
            .tell(Cancel {
                session: child,
                scope: CancelScope::Root,
                keep: None,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let m = fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        assert_eq!(m["params"]["sessionId"], "sess_child_1", "{m}");
        // `Tree` on the harness session reaches the cancellable child too.
        agents
            .tell(Cancel {
                session: e1,
                scope: CancelScope::Tree,
                keep: None,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let m = fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        assert_eq!(m["params"]["sessionId"], "sess_child_1", "{m}");
    }

    /// T7: pools are per orchestrator tree — a queued child in tree A does
    /// not delay a spawn in tree B, and a session in tree B draws its
    /// bounded turns' permits from B's native pool, never A's.
    #[tokio::test]
    async fn pools_are_per_orchestrator_tree() {
        let (_scratch, mut a) = agents().await;
        let (p1, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (p2, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);
        let (_, _a1, _) = agents.ask(spawn(p1, "a1", "one")).await.unwrap();
        let (_, a2, queued) = agents.ask(spawn(p1, "a2", "two")).await.unwrap();
        assert!(queued.is_some(), "tree A is full");
        let (_, b1, queued) = agents.ask(spawn(p2, "b1", "three")).await.unwrap();
        assert!(queued.is_none(), "tree B has its own slot");
        let (a_free, a2_queued, b_free, b1_permits) = agents
            .ask(With(move |a: &mut Agents| {
                let b1_actor = a.sessions[&b1].actor.native().unwrap().clone();
                (
                    a.pools[&p1].native.available_permits(),
                    a.queued.contains_key(&a2),
                    a.pools[&p2].native.available_permits(),
                    (
                        Arc::as_ptr(&a.pools[&p1].native) as usize,
                        Arc::as_ptr(&a.pools[&p2].native) as usize,
                        b1_actor,
                    ),
                )
            }))
            .await
            .unwrap();
        assert_eq!((a_free, a2_queued, b_free), (0, true, 0));
        let (pool_a, pool_b, b1_actor) = b1_permits;
        let draws_from = b1_actor.ask(crate::loop_::PermitsOf).await.unwrap();
        assert_eq!(draws_from, pool_b, "b1's bounded turns take B's permit");
        assert_ne!(draws_from, pool_a, "never A's");
    }

    // ----- R2: ACP robustness -----

    /// R2.4: a follow-up turn on an ACP child (a human message after its
    /// spawn turn ended) holds no permit but is timed like the spawn turn,
    /// so a prompt that never returns cannot keep the child running forever.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn follow_up_acp_turns_get_the_runtime_timer() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(e1),
                text: "more".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "more");
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == e1),
        )
        .await;
        let (timed, permit_free) = agents
            .ask(With(move |a: &mut Agents| {
                let ct = &a.child_turns[&e1];
                (ct.timer.is_some(), ct.permit.is_none())
            }))
            .await
            .unwrap();
        assert!(timed && permit_free, "timed, permit-free follow-up turn");
    }

    /// 193 B1: an ACP child's seat cwd is its own spawn cwd, its write_root the parent's.
    /// (A relative path resolving in that cwd: tools'
    /// `text::tests::an_acp_childs_relative_path_resolves_in_its_own_cwd`.)
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_child_seat_is_its_spawn_cwd_with_the_parents_write_root() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let (da, db) = (crate::test_dir("seat-a"), crate::test_dir("seat-b"));
        let (agents, p) = rooted(a).await;
        tools::seat::set_cwd(p, Some(da.path().to_path_buf()));
        tools::seat::set_write_root(p, Some(da.path().to_path_buf()));
        let (_, c, _) = agents
            .ask(SpawnChild {
                cwd: Some(db.path().to_path_buf()),
                ..spawn_on(p, "box", "seated", "go")
            })
            .await
            .unwrap();
        fake.handshake(Vec::new(), None).await;
        // `ask` returned: `acp_session` (which seats the child) ran before the spawn answered.
        let seat = tools::seat::seat_of(c);
        assert_eq!(seat.cwd, Some(db.path().to_path_buf()));
        assert_eq!(seat.write_root, Some(da.path().to_path_buf()));
    }

    /// 109 LIVE: a child whose open turn is resumed after a restart
    /// publishes `TurnResumed`, never `TurnStarted`; the roster still shows it
    /// `Running` (with a start time) until its `TurnFinished`.
    #[tokio::test]
    async fn resumed_child_turn_counts_as_running() {
        let (_scratch, mut a) = agents().await;
        let rt = a.rt.clone();
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let state = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                let rows = agents.ask(ListAgents { session: root }).await.unwrap();
                let row = rows.into_iter().find(|r| r.id == child).unwrap();
                (row.state, row.started_at.is_some())
            }
        };
        assert_eq!(state(&agents).await, (AgentState::Idle, false));

        let now = Utc::now();
        rt.publish(AgentEvent::TurnResumed {
            session: child,
            turn: TurnId::new(),
            kind: crate::durability::ResumeKind::Interrupted,
            interrupted_at: now,
            resumed_at: now,
            partial_dropped: false,
            cause: crate::durability::ResumeCause::Crash,
            from: None,
        })
        .await;
        next_event(&mut rx, |e| matches!(e, AgentEvent::TurnResumed { .. })).await;
        assert_eq!(state(&agents).await, (AgentState::Running, true));

        rt.publish(finished(child)).await;
        next_event(&mut rx, |e| matches!(e, AgentEvent::TurnFinished { .. })).await;
        assert_eq!(state(&agents).await, (AgentState::Idle, false));
    }

    // ----- 178: every child turn is capped; failed children say so -----

    use crate::store::Scope;
    use tools::WaitRow;

    /// `child`'s `ChildTurn`: (present, timer armed, permit held, age in s).
    async fn child_turn_of(agents: &ActorRef<Agents>, child: SessionId) -> (bool, bool, bool, i64) {
        agents
            .ask(With(move |a: &mut Agents| {
                match a.child_turns.get(&child) {
                    Some(ct) => (
                        true,
                        ct.timer.is_some(),
                        ct.permit.is_some(),
                        (Utc::now() - ct.started_at).num_seconds(),
                    ),
                    None => (false, false, false, 0),
                }
            }))
            .await
            .unwrap()
    }

    fn started(session: SessionId, turn: TurnId) -> AgentEvent {
        AgentEvent::TurnStarted {
            session,
            turn,
            text: "go".into(),
            model: "m".into(),
            turn_seq: 1,
            channel: None,
        }
    }

    fn resumed(session: SessionId, turn: TurnId, interrupted_at: DateTime<Utc>) -> AgentEvent {
        AgentEvent::TurnResumed {
            session,
            turn,
            kind: crate::durability::ResumeKind::Interrupted,
            interrupted_at,
            resumed_at: Utc::now(),
            partial_dropped: false,
            cause: crate::durability::ResumeCause::Crash,
            from: None,
        }
    }

    /// A journaled turn `turn` of `session`: two steps, at `first` and `last`.
    async fn journal_turn(
        store: &Store,
        session: SessionId,
        turn: TurnId,
        first: DateTime<Utc>,
        last: DateTime<Utc>,
    ) {
        use crate::durability::StepKind;
        let p = serde_json::json!({"source": "user"});
        store
            .step(session, turn, StepKind::InputAccepted, None, &p)
            .await
            .unwrap();
        store
            .step(
                session,
                turn,
                StepKind::ModelCall,
                Some("c1"),
                &serde_json::json!({}),
            )
            .await
            .unwrap();
        store.set_step_at(session, turn, 1, first).await.unwrap();
        store.set_step_at(session, turn, 2, last).await.unwrap();
    }

    /// 178 W1: a native child turn is capped by the supervisor's timer; at
    /// the cap the turn is cancelled, its result reaches the parent with the
    /// `[timed out …]` prefix and the parent's `child_result` row is cleared.
    #[tokio::test]
    async fn native_spawn_turn_is_capped_and_timeout_is_prefixed() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 1;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (p, _) = in_turn(&mut a).await;
        let child = kid(&mut a, p, "x").await;
        child_waits::child_spawned(&mut a, p, child, "call-x", None).await;
        assert_eq!(store.child_waits(Scope::Here).await.unwrap().len(), 1);
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let ct = TurnId::new();
        agents.tell(started(child, ct)).await.unwrap();
        let (_, timed, permit, _) = child_turn_of(&agents, child).await;
        assert!(timed && !permit, "timer armed");
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let hit = agents
            .ask(With(move |a: &mut Agents| a.timed_out.contains(&child)))
            .await
            .unwrap();
        assert!(hit, "the cap fired");
        // The cancel lands: the turn ends `cancelled` with what it had.
        agents
            .ask(With(move |a: &mut Agents| {
                child_turn(a, child, ct, true);
                a.turn_text.insert((child, ct), "partial".into());
            }))
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        assert!(!child_turn_of(&agents, child).await.0);
        let got = store.peer_records(p, None, 1).await.unwrap().remove(0).text;
        assert_eq!(got, "[timed out after 1s, stop=cancelled]\npartial");
        assert!(store.child_waits(Scope::Here).await.unwrap().is_empty());
    }

    /// 178 W1: a native child's follow-up turn (no permit) is timed too, and
    /// each new turn gets a fresh timer.
    #[tokio::test]
    async fn native_follow_up_turn_gets_runtime_timer() {
        let (_scratch, mut a) = agents().await;
        let rt = a.rt.clone();
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let (present, timed, permit, _) = child_turn_of(&agents, child).await;
        assert!(present && timed && !permit, "timed, permit-free");
        agents.tell(finished(child)).await.unwrap();
        assert!(!child_turn_of(&agents, child).await.0, "gone with the turn");
        agents.tell(started(child, TurnId::new())).await.unwrap();
        assert!(
            child_turn_of(&agents, child).await.1,
            "the next turn is timed"
        );
        // A depth-0 session's turn is never a child turn.
        agents.tell(started(root, TurnId::new())).await.unwrap();
        assert!(!child_turn_of(&agents, root).await.0);
    }

    /// 178 W1: a native child turn resumed after a restart is capped with
    /// what is left of its cap — here none (it ran 3 s of a 1 s cap), so the
    /// floor applies (`RESUME_GRACE`, never above the cap) and it fires; its
    /// age counts the pre-restart run. A resumed depth-0 turn gets no timer.
    #[tokio::test]
    async fn resumed_native_child_gets_a_timer_with_remaining_time() {
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 1;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        journal_turn(&store, child, t, now - chrono::Duration::seconds(3), now).await;
        agents.tell(resumed(child, t, now)).await.unwrap();
        let (present, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(present && timed);
        assert!((3..=5).contains(&age), "age {age}");
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let hit = agents
            .ask(With(move |a: &mut Agents| a.timed_out.contains(&child)))
            .await
            .unwrap();
        assert!(hit, "over its cap: cancelled after the floor");
        let rt0 = TurnId::new();
        journal_turn(&store, root, rt0, now - chrono::Duration::seconds(3), now).await;
        agents.tell(resumed(root, rt0, now)).await.unwrap();
        assert!(
            !child_turn_of(&agents, root).await.0,
            "depth 0 is unbounded"
        );
        assert_eq!(
            crate::durability::remaining_run(
                Duration::from_secs(90),
                chrono::Duration::seconds(40)
            ),
            crate::durability::RESUME_GRACE,
            "50 s left of 90 → the 60 s floor"
        );
        assert_eq!(
            crate::durability::remaining_run(
                Duration::from_secs(28_800),
                chrono::Duration::seconds(800)
            ),
            Duration::from_secs(28_000)
        );
    }

    /// 178 W1: the pre-restart run is the journal's first step to the
    /// interruption — the downtime after it (a laptop asleep) never counts.
    #[tokio::test]
    async fn timer_does_not_count_downtime() {
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        let stopped = now - chrono::Duration::seconds(990);
        journal_turn(
            &store,
            child,
            t,
            now - chrono::Duration::seconds(1000),
            stopped,
        )
        .await;
        agents.tell(resumed(child, t, stopped)).await.unwrap();
        let (_, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(timed);
        assert!((10..=12).contains(&age), "10 s ran, not 1000: {age}");
    }

    /// 178 W1/F1 (146): an ACP child whose journal turn stayed open across
    /// two restarts — opened 50 min ago, drained at 15 s of run time, resumed,
    /// drained again at 40 s — is timed on its next `TurnStarted` from the
    /// drains' cumulative `ran_ms` (40 s), never its wall-clock age.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn twice_resumed_acp_child_counts_run_time_once() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let mut fake = node(&a, "box");
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        for _ in 0..800 {
            if store.open_turn(e1).await.unwrap().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // The prompt's journal turn, opened again as a restart leaves it (or
        // still open when the close lags under load: one `input_accepted` either way).
        let payload = serde_json::json!({"source": "input", "text": "go"});
        let jt = match store.acp_turn_open(e1, &payload).await.unwrap() {
            Some(t) => t,
            None => store.open_turn(e1).await.unwrap().expect("open").0,
        };
        for ms in [15_000, 40_000] {
            store
                .step(
                    e1,
                    jt,
                    StepKind::Suspended,
                    None,
                    &serde_json::json!({"reason": "shutdown", "ran_ms": ms}),
                )
                .await
                .unwrap();
        }
        let now = Utc::now();
        for (n, ago) in [(1, 3000), (2, 2985), (3, 10)] {
            store
                .set_step_at(e1, jt, n, now - chrono::Duration::seconds(ago))
                .await
                .unwrap();
        }
        agents
            .ask(SendInput {
                channel: None,
                session: Some(e1),
                text: "more".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "more");
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == e1),
        )
        .await;
        let (_, timed, _, age) = child_turn_of(&agents, e1).await;
        assert!(timed);
        assert!(
            (40..=42).contains(&age),
            "40 s ran before the restart: {age}"
        );
    }

    /// 178 F1: a native child turn drained at 30 s of run time, resumed,
    /// run 20 s more and drained again (`ran_ms` 50 s), then resumed after
    /// hours down: its age and budget count 50 s — each downtime never, the
    /// first run once.
    #[tokio::test]
    async fn twice_resumed_turn_counts_run_time_once() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        let at = |secs| now - chrono::Duration::seconds(secs);
        let rows: [(StepKind, serde_json::Value, i64); 5] = [
            (
                StepKind::InputAccepted,
                serde_json::json!({"source": "user"}),
                9000,
            ),
            (StepKind::ModelCall, serde_json::json!({}), 8999),
            (
                StepKind::Suspended,
                serde_json::json!({"reason": "shutdown", "ran_ms": 30_000}),
                8970,
            ),
            (StepKind::ModelCall, serde_json::json!({}), 5000),
            (
                StepKind::Suspended,
                serde_json::json!({"reason": "shutdown", "ran_ms": 50_000}),
                4980,
            ),
        ];
        for (n, (kind, payload, ago)) in rows.into_iter().enumerate() {
            store.step(child, t, kind, None, &payload).await.unwrap();
            store
                .set_step_at(child, t, n as i64 + 1, at(ago))
                .await
                .unwrap();
        }
        agents.tell(resumed(child, t, at(4980))).await.unwrap();
        let (_, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(timed);
        assert!((50..=52).contains(&age), "50 s ran, not 9000: {age}");
        let plan = store.resume_plan(child, t).await.unwrap();
        assert_eq!(plan.ran_ms, 50_000, "the plan's bound counts the same");
    }

    /// 178: a child turn whose `suspended` row carries a corrupt `ran_ms`
    /// (`u64::MAX`: only a damaged row) resumes timed on its journal span
    /// (20 s) and the actor lives on; past the store's guard the duration
    /// falls back to zero, never a panic.
    #[tokio::test]
    async fn resume_with_corrupt_ran_ms_does_not_panic() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        let at = |secs| now - chrono::Duration::seconds(secs);
        journal_turn(&store, child, t, at(1000), at(990)).await;
        let p = serde_json::json!({"reason": "shutdown", "ran_ms": u64::MAX});
        store
            .step(child, t, StepKind::Suspended, None, &p)
            .await
            .unwrap();
        store.set_step_at(child, t, 3, at(980)).await.unwrap();
        agents.tell(resumed(child, t, at(980))).await.unwrap();
        let (_, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(timed);
        assert!((20..=22).contains(&age), "the 20 s span: {age}");
        assert_eq!(store.resume_plan(child, t).await.unwrap().ran_ms, 20_000);
        assert!(crate::durability::ran_delta(u64::MAX).is_zero());
        assert!(crate::durability::ran_delta(i64::MAX as u64).is_zero());
    }

    /// 178 F2: a timer that fired for an earlier arm (its turn ended as it
    /// fired) never cancels the child's next turn; the current arm's does.
    #[tokio::test]
    async fn stale_runtime_fire_does_not_cancel_the_next_turn() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        let arm = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| a.child_turns[&child].arm))
                    .await
                    .unwrap()
            }
        };
        let hit = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| a.timed_out.contains(&child)))
                    .await
                    .unwrap()
            }
        };
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let first = arm(&agents).await;
        agents.tell(finished(child)).await.unwrap();
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let second = arm(&agents).await;
        assert_ne!(first, second);
        agents.tell(ChildTimedOut(child, first)).await.unwrap();
        assert!(!hit(&agents).await, "a stale fire is ignored");
        agents.tell(ChildTimedOut(child, second)).await.unwrap();
        assert!(hit(&agents).await, "the current arm's fire cancels");
    }

    /// 178 F5: unloading a child (a release, a transfer) drops its turn's
    /// timer entry with the actor, so the child's next turn — after it is
    /// loaded again — is armed instead of finding a stale entry.
    #[tokio::test]
    async fn next_turn_after_unloaded_child_is_capped() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        // Its turn was timed when the session was unloaded (a release).
        a.child_turns.insert(
            child,
            ChildTurn {
                permit: None,
                timer: None,
                arm: 1,
                started_at: Utc::now(),
            },
        );
        assert!(a.unload_session(child).await);
        assert!(!a.child_turns.contains_key(&child), "gone with the actor");
        // Loaded again (the lazy path a later input takes), its next turn is timed.
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        let agents = Agents::spawn(a);
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let (present, timed, _, _) = child_turn_of(&agents, child).await;
        assert!(present && timed, "the next turn is capped");
    }

    /// 179 D1: a pause suspends the desk's turn and its child's as a
    /// graceful quit does — `suspended{paused, ran_ms}` first, the actors
    /// stopped — and holds the tree for the un-pause.
    #[tokio::test]
    async fn pause_suspends_the_desk_tree() {
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).durability.drain_secs = 1;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        let now = Utc::now();
        let turns = [(desk, TurnId::new(), 4_000), (child, TurnId::new(), 9_000)];
        for (s, t, ran) in turns {
            // Started a minute ago (a `ran_ms` beyond the journal's span reads as corrupt, 178).
            let ago = now - chrono::Duration::seconds(60);
            journal_turn(&store, s, t, ago, ago).await;
            crate::durability::run_clock::start(s, t, ran);
        }
        let agents = Agents::spawn(a);
        let report = agents.ask(PauseTree { desk }).await.unwrap();
        assert_eq!(
            report.suspended,
            turns.iter().map(|(s, t, _)| (*s, *t)).collect::<Vec<_>>(),
            "desk first"
        );
        for (s, t, ran) in turns {
            let rows = store.suspended_rows(s, t).await.unwrap();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].0, pause::PAUSED);
            assert!(rows[0].1.is_some_and(|ms| ms >= ran), "ran_ms: {rows:?}");
            let plan = store.resume_plan(s, t).await.unwrap();
            assert_eq!(plan.kind, crate::durability::ResumeKind::Suspended);
            assert!(plan.ran_ms >= ran, "the resume continues the run clock");
        }
        let (live, held) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.live(desk).is_some() || a.live(child).is_some(),
                    a.paused.contains_key(&desk),
                )
            }))
            .await
            .unwrap();
        assert!(!live, "no actor left running");
        assert!(held, "the tree is held");
    }

    /// 179 D8: at boot the open turns of a tree whose agent file says
    /// `paused: true` are held — held from the file at construction, not
    /// resumed by the scan, not by a Resume press, not offered as a Resume
    /// item — while another agent's resume.
    #[tokio::test]
    async fn resume_scan_skips_a_paused_agents_sessions() {
        let scratch = crate::test_dir("179-scan");
        let dir = scratch.path().to_path_buf();
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("nap.md"),
            "---\npaused: true\n---\nNap.\n",
        )
        .unwrap();
        std::fs::write(dir.join("agents").join("ops.md"), "Ops.\n").unwrap();
        let seed = agents_on(dir.clone(), None, false).await;
        let store = seed.store.clone();
        let mut open = Vec::new();
        for agent in ["nap", "ops"] {
            let (desk, child) = (SessionId::new(), SessionId::new());
            store
                .create_session(desk, "m", None, None, None)
                .await
                .unwrap();
            store.set_desk(desk, Some(agent)).await.unwrap();
            store
                .create_session(child, "m", Some(desk), Some("kid"), None)
                .await
                .unwrap();
            for s in [desk, child] {
                let t = TurnId::new();
                journal_turn(&store, s, t, Utc::now(), Utc::now()).await;
                open.push((agent, s, t));
            }
        }
        drop(seed);
        store.close().await;
        // The next boot over the same data dir.
        let mut a = agents_on(dir, None, false).await;
        Arc::make_mut(&mut a.cfg).durability.resume = crate::durability::ResumeMode::Auto;
        let rows = a.open_here().await;
        let (_, native) = a.unpaused_turns(Vec::new(), rows).await;
        a.resume_scan(&native).await;
        for (agent, s, _) in &open {
            assert_eq!(a.sessions.contains_key(s), *agent == "ops", "{agent} {s}");
        }
        let (_, nap, t) = open[0];
        a.resume_turn(nap, t, None, None, None).await;
        assert!(!a.sessions.contains_key(&nap), "a Resume press waits too");
        let agents = Agents::spawn(a);
        let items = agents.ask(OpenTurns(Scope::Here)).await.unwrap();
        assert!(
            items
                .iter()
                .all(|(s, _, _)| open.iter().any(|(ag, o, _)| o == s && *ag == "ops")),
            "no Resume item for a paused agent: {items:?}"
        );
    }

    /// 182 M2a: with paired mesh peers a desk tree's open turn is held at
    /// boot — not resumed by the scan — until the roster lifts the hold after
    /// the first sync; without peers it resumes as before.
    #[tokio::test]
    async fn boot_resume_waits_for_first_sync() {
        for peers in [true, false] {
            let scratch = crate::test_dir("182-sync-hold");
            let dir = scratch.path().to_path_buf();
            std::fs::create_dir_all(dir.join("agents")).unwrap();
            std::fs::write(dir.join("agents").join("ops.md"), "Ops.\n").unwrap();
            if peers {
                let pool = sqlx::sqlite::SqlitePoolOptions::new()
                    .connect_with(
                        sqlx::sqlite::SqliteConnectOptions::new()
                            .filename(dir.join(mesh::DB))
                            .create_if_missing(true),
                    )
                    .await
                    .unwrap();
                sqlx::query("CREATE TABLE peers (id TEXT PRIMARY KEY)")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO peers (id) VALUES ('peer-b')")
                    .execute(&pool)
                    .await
                    .unwrap();
                pool.close().await;
            }
            let seed = agents_on(dir.clone(), None, false).await;
            let store = seed.store.clone();
            let desk = SessionId::new();
            store
                .create_session(desk, "m", None, None, None)
                .await
                .unwrap();
            store.set_desk(desk, Some("ops")).await.unwrap();
            let t = TurnId::new();
            journal_turn(&store, desk, t, Utc::now(), Utc::now()).await;
            drop(seed);
            store.close().await;
            let mut a = agents_on(dir, None, false).await;
            Arc::make_mut(&mut a.cfg).durability.resume = crate::durability::ResumeMode::Auto;
            assert_eq!(
                a.paused.contains_key(&desk),
                peers,
                "held at boot iff the mesh has peers"
            );
            let rows = a.open_here().await;
            let (_, native) = a.unpaused_turns(Vec::new(), rows).await;
            a.resume_scan(&native).await;
            assert_eq!(
                a.sessions.contains_key(&desk),
                !peers,
                "peers={peers}: resumed by the scan"
            );
            if peers {
                let agents = Agents::spawn(a);
                let report = agents.ask(ResumeTree { desk }).await.unwrap();
                assert_eq!(
                    report.resumed,
                    vec![(desk, t)],
                    "the roster's lift after the first sync resumes it"
                );
            }
        }
    }

    /// 179 D2: un-pausing resumes every open turn of the tree, desk first,
    /// through the normal resume path; each plan carries the run time the
    /// pause measured (178: a child's cap continues, it does not restart).
    #[tokio::test]
    async fn unpause_resumes_the_tree_with_remaining_caps() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        let now = Utc::now();
        let turns = [(desk, TurnId::new()), (child, TurnId::new())];
        for (s, t) in turns {
            journal_turn(
                &store,
                s,
                t,
                now - chrono::Duration::seconds(3600),
                now - chrono::Duration::seconds(3570),
            )
            .await;
            let p = serde_json::json!({"reason": "paused", "ran_ms": 30_000});
            store
                .step(s, t, StepKind::Suspended, None, &p)
                .await
                .unwrap();
            store
                .set_step_at(s, t, 3, now - chrono::Duration::seconds(3540))
                .await
                .unwrap();
            // The plan the resume runs on: the pause's run time, never the hour paused.
            assert_eq!(store.resume_plan(s, t).await.unwrap().ran_ms, 30_000);
        }
        // As the pause left it: no actors, the tree held.
        a.unload_session(desk).await;
        a.unload_session(child).await;
        a.paused.insert(desk, Vec::new());
        let mut rx = tap(&a.rt).await;
        let agents = Agents::spawn(a);
        let report = agents.ask(ResumeTree { desk }).await.unwrap();
        assert_eq!(report.resumed, turns.to_vec(), "desk first");
        // Both turns run again from their journal (in whatever order they publish).
        let mut seen = std::collections::HashSet::new();
        while seen.len() < turns.len() {
            if let AgentEvent::TurnResumed { session, turn, .. } = next_event(&mut rx, |e| {
                matches!(e, AgentEvent::TurnResumed { session, turn, .. } if turns.contains(&(*session, *turn)))
            })
            .await
            {
                seen.insert((session, turn));
            }
        }
        let (loaded, held) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.sessions.contains_key(&desk) && a.sessions.contains_key(&child),
                    a.paused.contains_key(&desk),
                )
            }))
            .await
            .unwrap();
        assert!(loaded && !held, "resumed, hold lifted");
    }

    /// 179 D6: a harness input to a paused tree (a child's result, a
    /// reminder, a notice) starts no turn and gets no actor; it is held in
    /// order and routed once the tree resumes.
    #[tokio::test]
    async fn input_to_a_suspended_session_is_held_until_resume() {
        let (_scratch, mut a) = agents().await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        a.unload_session(desk).await;
        a.unload_session(child).await;
        a.paused.insert(desk, Vec::new());
        for (to, text) in [(desk, "notice"), (child, "result")] {
            a.inject(
                to,
                "session:x",
                text.into(),
                format!("<message from=\"session:x\">{text}</message>"),
                None,
            )
            .await;
        }
        assert!(
            !a.sessions.contains_key(&desk) && !a.sessions.contains_key(&child),
            "no actor, no turn"
        );
        let held: Vec<SessionId> = a.paused[&desk].iter().map(|(s, _)| *s).collect();
        assert_eq!(held, [desk, child], "arrival order");
        let agents = Agents::spawn(a);
        let report = agents.ask(ResumeTree { desk }).await.unwrap();
        assert_eq!(report.replayed, 2);
        let loaded = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.sessions.contains_key(&desk),
                    a.sessions.contains_key(&child),
                    a.paused.is_empty(),
                )
            }))
            .await
            .unwrap();
        assert_eq!(loaded, (true, true, true), "routed after the resume");
    }

    /// 179 D6: a person's text to a paused agent's session is refused with
    /// words the UI shows — never held where a restart would lose it.
    #[tokio::test]
    async fn human_input_to_a_paused_agent_is_refused() {
        let (_scratch, mut a) = agents().await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("nap")).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        a.unload_session(desk).await;
        a.unload_session(child).await;
        a.paused.insert(desk, Vec::new());
        for s in [desk, child] {
            let e = a
                .human_input(
                    Some(s),
                    None,
                    "hello".into(),
                    Vec::new(),
                    None,
                    Delivery::Steer,
                    Some(crate::InputOrigin::User),
                )
                .await
                .unwrap_err();
            assert_eq!(e, "nap is paused — un-pause it to send");
        }
        assert!(a.paused[&desk].is_empty(), "nothing held");
        assert!(!a.sessions.contains_key(&desk), "no actor");
        a.paused.remove(&desk);
        assert!(
            a.human_input(
                Some(desk),
                None,
                "hello".into(),
                Vec::new(),
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await
            .is_ok(),
            "un-paused: accepted"
        );
    }

    /// An accepted exchange `from` → `to` (`request_id`), as the intake writes it.
    async fn accepted(a: &Agents, from: SessionId, to: SessionId, request_id: &str) -> Uuid {
        let generation = a.communication.0.write().route(from, to).unwrap();
        a.store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &format!("session:{from}"),
                recipient: &format!("session:{to}"),
                sender_session: Some(from),
                recipient_session: Some(to),
                request_id: Some(request_id),
                reply_to: None,
                request_scope: None,
                generation: generation.revision() as i64,
                body: "hello desk",
            })
            .await
            .unwrap()
            .id
    }

    /// A desk `nap` (paused on disk) with a child, over `dir`'s store.
    async fn paused_desk(dir: &Path) -> (Agents, SessionId, SessionId) {
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("nap.md"),
            "---\npaused: true\n---\nNap.\n",
        )
        .unwrap();
        let mut a = agents_on(dir.to_path_buf(), None, true).await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("nap")).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        (a, desk, child)
    }

    /// 179 D6/D8: a peer's message to a paused tree is not failed by the
    /// restart accounting; after the restart it is delivered at the un-pause.
    #[tokio::test]
    async fn peer_message_to_a_paused_tree_survives_a_restart() {
        let scratch = crate::test_dir("179-peer");
        let dir = scratch.path().to_path_buf();
        let (a, desk, child) = paused_desk(&dir).await;
        // The admission counter moves (any policy change); a restart resets it.
        a.communication.0.write().set_global(true, "command");
        let id = accepted(&a, child, desk, "msg-1").await;
        let store = a.store.clone();
        drop(a);
        // Boot: the accounting `start` runs, then the supervisor.
        let held = pause::boot_accounting(&store, &dir).await;
        assert_eq!(held, vec![("nap".to_owned(), desk)]);
        let pending = store.pending_exchanges(desk, 10).await.unwrap();
        assert_eq!(pending.len(), 1, "spared: {pending:?}");
        store.close().await;
        let b = agents_on(dir, None, true).await;
        assert!(b.paused.contains_key(&desk), "held from the file");
        let bstore = b.store.clone();
        let agents = Agents::spawn(b);
        let report = agents.ask(ResumeTree { desk }).await.unwrap();
        assert_eq!(report.replayed, 1);
        let (handed, live) = agents
            .ask(With(move |a: &mut Agents| {
                (a.enqueued.contains(&id), a.sessions.contains_key(&desk))
            }))
            .await
            .unwrap();
        assert!(handed && live, "delivered to the resumed desk");
        // Admitted again under the policy as it is now — never suppressed
        // as revoked by the generation from before the restart.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let state = bstore.exchange_receipt(id).await.unwrap().unwrap().state;
        assert_ne!(state, PeerMessageState::Suppressed);
    }

    /// Every `ReminderEvent` published on the runtime.
    #[derive(kameo::Actor)]
    struct ReminderTap(tokio::sync::mpsc::UnboundedSender<tools::ReminderEvent>);

    impl Message<tools::ReminderEvent> for ReminderTap {
        type Reply = ();
        async fn handle(&mut self, e: tools::ReminderEvent, _: &mut Context<Self, ()>) {
            let _ = self.0.send(e);
        }
    }

    /// A jobs actor on `rt` (evicting a dead one a previous body left registered).
    fn jobs_on(rt: &Runtime) -> ActorRef<Jobs> {
        if ActorRef::<Jobs>::lookup(JOBS_ACTOR)
            .ok()
            .flatten()
            .is_some_and(|j| !j.is_alive())
        {
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(JOBS_ACTOR);
        }
        tools::jobs::start(rt, Duration::ZERO, Duration::from_secs(30)).unwrap()
    }

    /// `session`'s armed reminder ids.
    async fn armed_of(jobs: &ActorRef<Jobs>, session: SessionId) -> Vec<String> {
        jobs.ask(tools::jobs::LiveCounts)
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.session == session)
            .flat_map(|r| r.reminders)
            .collect()
    }

    /// 179 MUST-FIX 2: a pause stops the tree's reminder timers (the rows
    /// stay) and the un-pause arms them again.
    #[test]
    fn unpause_rearms_the_trees_reminders() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents().await;
            let jobs = jobs_on(&a.rt);
            let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
            let far = Utc::now().timestamp() + 600;
            a.store
                .insert_reminder(&crate::store::ReminderRow {
                    id: "r1".into(),
                    session: desk,
                    message: "x".into(),
                    set_at: far - 600,
                    fires_at: far,
                    seconds: 600,
                })
                .await
                .unwrap();
            a.rearm_reminders_for(Some(desk)).await;
            let wait_for = |want: usize| {
                let jobs = jobs.clone();
                async move {
                    for _ in 0..100 {
                        if armed_of(&jobs, desk).await.len() == want {
                            return true;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    false
                }
            };
            assert!(wait_for(1).await, "armed before the pause");
            let agents = Agents::spawn(a);
            agents.ask(PauseTree { desk }).await.unwrap();
            assert!(wait_for(0).await, "the pause stops the timer");
            agents.ask(ResumeTree { desk }).await.unwrap();
            assert!(wait_for(1).await, "the un-pause arms it again");
            assert_eq!(armed_of(&jobs, desk).await, ["r1"]);
        });
    }

    /// 179 MUST-FIX 3: a paused desk with no open turn, an overdue reminder
    /// and a spared child result runs nothing at boot — the hold comes from
    /// the agent file before the reminders re-arm and the results go — and
    /// at the un-pause both run once.
    #[test]
    fn boot_holds_a_paused_desk_without_an_open_turn() {
        crate::with_test_registry(async {
            let scratch = crate::test_dir("179-boot");
            let dir = scratch.path().to_path_buf();
            let (a, desk, child) = paused_desk(&dir).await;
            let past = Utc::now().timestamp() - 60;
            a.store
                .insert_reminder(&crate::store::ReminderRow {
                    id: "r1".into(),
                    session: desk,
                    message: "standup".into(),
                    set_at: past - 600,
                    fires_at: past,
                    seconds: 600,
                })
                .await
                .unwrap();
            let result = accepted(&a, child, desk, &format!("result:{}", TurnId::new())).await;
            let store = a.store.clone();
            drop(a);
            pause::boot_accounting(&store, &dir).await;
            store.close().await;

            let mut b = agents_on(dir, None, true).await;
            let jobs = jobs_on(&b.rt);
            let (tx, mut fired) = tokio::sync::mpsc::unbounded_channel();
            let tap = ReminderTap::spawn(ReminderTap(tx));
            b.rt.subscribe::<ReminderTap, tools::ReminderEvent>(&tap)
                .await;
            // The boot pass's steps that used to wake it.
            b.rearm_reminders_for(None).await;
            let open = b.open_here().await;
            b.deliver_spared_results(&open).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(armed_of(&jobs, desk).await.is_empty(), "no reminder armed");
            assert!(fired.try_recv().is_err(), "no reminder fired");
            assert!(!b.sessions.contains_key(&desk), "no actor, no turn");
            assert!(!b.enqueued.contains(&result), "the result waits");
            assert_eq!(b.store.pending_exchanges(desk, 10).await.unwrap().len(), 1);

            let agents = Agents::spawn(b);
            let report = agents.ask(ResumeTree { desk }).await.unwrap();
            assert_eq!(report.replayed, 1, "the result, once");
            let e = tokio::time::timeout(Duration::from_secs(5), fired.recv())
                .await
                .expect("the overdue reminder fires")
                .unwrap();
            assert!(
                matches!(&e, tools::ReminderEvent::Fired { session, id } if *session == desk && id == "r1"),
                "{e:?}"
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(fired.try_recv().is_err(), "once");
            let handed = agents
                .ask(With(move |a: &mut Agents| a.enqueued.contains(&result)))
                .await
                .unwrap();
            assert!(handed, "the result is handed to the desk");
            tap.kill();
        });
    }

    /// 179 SHOULD-FIX 8: a child's brief held by a pause starts no cap; the
    /// cap runs from the turn's real start after the un-pause.
    #[tokio::test]
    async fn held_child_cap_excludes_paused_time() {
        let (_scratch, mut a) = agents().await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        a.paused.insert(desk, Vec::new());
        let ticket = a.ledger.admit(child, InputOrigin::Automatic, None);
        a.start_child_turn(child, None, "brief".into(), ticket, None)
            .await;
        assert_eq!(a.paused[&desk].len(), 1, "the brief is held");
        assert!(
            a.child_turns.get(&child).is_none_or(|c| c.timer.is_none()),
            "no cap while held"
        );
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let agents = Agents::spawn(a);
        // The brief's turn starts after the un-pause.
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let (present, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(present && timed, "capped from its real start");
        assert!(age < 2, "the paused time is not counted: {age}");
    }

    /// A local ACP harness whose first `$HANG` prompts never answer on their
    /// own (a turn mid-way when the pause lands); a later prompt answers
    /// `pong`. A cancel after the first prompt ends the pending one
    /// `cancelled`; the first prompt's (the pause's) is never answered.
    #[cfg(not(target_os = "ios"))]
    const HANGING_ACP: &str = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[^,}]*' | head -n1 | cut -d: -f2-)
  method=$(printf '%s' "$line" | grep -o '"method":"[^"]*"' | head -n1 | cut -d'"' -f4)
  [ -n "$method" ] && echo "$method" >> "$DIR/methods"
  prompts=$(grep -c '^session/prompt$' "$DIR/methods")
  case "$method" in
    initialize) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}' ;;
    session/new) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"fake-1"}}' ;;
    session/load) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{}}' ;;
    session/prompt)
      if [ "$prompts" -gt $HANG ]; then
        echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"pong"}}}}'
        echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn"}}'
      else
        echo "$id" > "$DIR/pending"
      fi ;;
    session/cancel)
      if [ "$prompts" -gt 1 ]; then
        echo '{"jsonrpc":"2.0","id":'"$(cat "$DIR/pending")"',"result":{"stopReason":"cancelled"}}'
      fi ;;
  esac
done
"#;

    /// A root `p` with an ACP child `c` mid-turn on [`HANGING_ACP`] with
    /// `hang` hanging prompts; the pause drains for 2 s.
    #[cfg(not(target_os = "ios"))]
    async fn acp_mid_turn(
        hang: usize,
    ) -> (
        crate::TestDir,
        ActorRef<Agents>,
        Store,
        SessionId,
        SessionId,
        tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    ) {
        let (scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).durability.drain_secs = 2;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("hang-acp.sh");
        std::fs::write(
            &script,
            HANGING_ACP
                .replace("$DIR", &dir.display().to_string())
                .replace("$HANG", &hang.to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        // Results reach the parent (a cancelled one says so).
        a.communication.0.write().set_global(true, "command");
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, c, _) = agents
            .ask(SpawnChild {
                agent: Some("fake".into()),
                cwd: Some(dir.clone()),
                ..spawn(p, "c", "ping")
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == c),
        )
        .await;
        let methods = dir.join("methods");
        for _ in 0..200 {
            if std::fs::read_to_string(&methods).is_ok_and(|m| m.contains("session/prompt")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        (scratch, agents, store, p, c, rx)
    }

    /// How many prompts the harness of [`acp_mid_turn`] has read.
    #[cfg(not(target_os = "ios"))]
    fn prompts(scratch: &crate::TestDir) -> usize {
        std::fs::read_to_string(scratch.path().join("methods"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == "session/prompt")
            .count()
    }

    /// The roster rows of `p` as `(name, agent, model)`, by name.
    async fn model_rows(a: &Agents, p: SessionId) -> Vec<(String, Option<String>, String)> {
        let mut rows: Vec<_> = a
            .view()
            .agents(p)
            .await
            .into_iter()
            .map(|r| (r.name, r.agent, r.model))
            .collect();
        rows.sort();
        rows
    }

    /// Subagents card (2026-11-17): a roster row's `model` is the child's
    /// effective model, never the harness name its `model` column holds. An
    /// ACP child has none, then the model its spawn asked for, then
    /// `harness_model`; a native child has its session model; a reopened
    /// store (a restart: the ask is forgotten) still shows `harness_model`.
    #[tokio::test]
    async fn roster_rows_carry_the_effective_model() {
        let (scratch, mut a) = agents_with(false).await;
        let p = a
            .create_durable(None, None, None, None, None, None)
            .await
            .unwrap();
        let (acp, native) = (SessionId::new(), SessionId::new());
        a.store
            .create_session(acp, "omp", Some(p), Some("worker"), None)
            .await
            .unwrap();
        a.store.set_acp(acp, "omp", None, &[]).await.unwrap();
        a.store
            .create_session(
                native,
                "anthropic/claude-native",
                Some(p),
                Some("scout"),
                None,
            )
            .await
            .unwrap();
        let scout = (
            "scout".to_owned(),
            None,
            "anthropic/claude-native".to_owned(),
        );
        let rows = |m: &str| {
            vec![
                scout.clone(),
                ("worker".to_owned(), Some("omp".to_owned()), m.to_owned()),
            ]
        };
        assert_eq!(model_rows(&a, p).await, rows(""));
        a.requested_models.insert(acp, "openai/gpt-asked".into());
        assert_eq!(model_rows(&a, p).await, rows("openai/gpt-asked"));
        a.store
            .set_harness_model(acp, "openai/gpt-6.1-sol")
            .await
            .unwrap();
        assert_eq!(model_rows(&a, p).await, rows("openai/gpt-6.1-sol"));
        drop(a);
        let a = agents_on(scratch.path().to_path_buf(), None, false).await;
        assert!(a.requested_models.is_empty());
        assert_eq!(model_rows(&a, p).await, rows("openai/gpt-6.1-sol"));
    }

    /// Subagents card (2026-11-17): `SubagentSpawned` carries the harness and
    /// the roster's model, so the parent's row needs no reload; the model
    /// the harness reports reaches the parent's subtree as
    /// `HarnessModelChanged` on the child, and the roster shows it. A
    /// native spawn carries its session model.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn spawned_children_announce_their_model() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("model-acp.sh");
        let options = r#""configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"fake/m1","options":[{"value":"fake/m1","name":"M1"}]}]"#;
        std::fs::write(
            &script,
            HANGING_ACP
                .replace("$DIR", &dir.display().to_string())
                .replace("$HANG", "0")
                .replace(
                    r#""sessionId":"fake-1"}}"#,
                    &format!(r#""sessionId":"fake-1",{options}}}}}"#),
                ),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, c, _) = agents
            .ask(SpawnChild {
                agent: Some("fake".into()),
                cwd: Some(dir.clone()),
                ..spawn(p, "c", "ping")
            })
            .await
            .unwrap();
        // The connect may report before or after the spawn is announced.
        let (mut spawned, mut reported) = (None, false);
        tokio::time::timeout(Duration::from_secs(60), async {
            while spawned.is_none() || !reported {
                match rx.recv().await.expect("bus open") {
                    AgentEvent::SubagentSpawned {
                        child,
                        agent,
                        model,
                        ..
                    } if child == c => spawned = Some((agent, model)),
                    AgentEvent::HarnessModelChanged { session, model } if session == c => {
                        assert_eq!(model, "fake/m1");
                        reported = true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("spawn and harness model announced");
        let (agent, model) = spawned.unwrap();
        assert_eq!(agent.as_deref(), Some("fake"));
        assert!(
            matches!(model.as_deref(), None | Some("fake/m1")),
            "never the harness name: {model:?}"
        );
        let row = agents
            .ask(ListAgents { session: p })
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.id == c)
            .unwrap();
        assert_eq!(
            (row.agent.as_deref(), row.model.as_str()),
            (Some("fake"), "fake/m1")
        );

        let (_, n, _) = agents.ask(spawn(p, "n", "ping")).await.unwrap();
        let AgentEvent::SubagentSpawned { agent, model, .. } = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::SubagentSpawned { child, .. } if *child == n),
        )
        .await
        else {
            unreachable!()
        };
        let native = store.session(n).await.unwrap().unwrap().model;
        assert!(!native.is_empty());
        assert_eq!((agent, model), (None, Some(native)));
    }

    /// 179 SHOULD-FIX 7: an ACP child cut by the pause keeps its journal
    /// turn open (its cancel hands the paused parent nothing) and is
    /// re-prompted on the un-pause.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn paused_acp_child_resumes_on_unpause() {
        let (scratch, agents, store, p, c, mut rx) = acp_mid_turn(1).await;
        let report = agents.ask(PauseTree { desk: p }).await.unwrap();
        assert!(report.suspended.iter().any(|(s, _)| *s == c), "{report:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            store.open_turn(c).await.unwrap().is_some(),
            "journal left open"
        );
        assert!(
            store.peer_records(p, None, 10).await.unwrap().is_empty(),
            "no `[child turn cancelled]` for the paused parent"
        );
        let report = agents.ask(ResumeTree { desk: p }).await.unwrap();
        assert!(report.resumed.iter().any(|(s, _)| *s == c), "{report:?}");
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                if *session == c && stop_reason == "end_turn")
        })
        .await;
        assert_eq!(prompts(&scratch), 2, "re-prompted once");
    }

    /// 179 MUST-FIX 1: an un-pause sent while the pause still drains waits
    /// for the stop, then resumes the suspended turn — never skipping the
    /// draining actor as live and leaving the turn unheld.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn unpause_during_the_pause_drain_resumes_after_the_stop() {
        let _flag = drain::DRAIN_FLAG.lock().await;
        drain::reset_draining();
        let (scratch, agents, store, p, c, mut rx) = acp_mid_turn(1).await;
        let t0 = Instant::now();
        agents.tell(PauseTree { desk: p }).await.unwrap();
        let report = agents.ask(ResumeTree { desk: p }).await.unwrap();
        assert!(
            t0.elapsed() >= Duration::from_millis(1500),
            "answered after the drain: {:?}",
            t0.elapsed()
        );
        assert!(report.resumed.iter().any(|(s, _)| *s == c), "{report:?}");
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                if *session == c && stop_reason == "end_turn")
        })
        .await;
        assert_eq!(prompts(&scratch), 2);
        // The supervisor closes the ACP journal turn off the same event.
        assert!(journal_closes(&store, c).await, "the turn ended");
        let (live, held) = agents
            .ask(With(move |a: &mut Agents| {
                (a.live(c).is_some(), a.paused.contains_key(&p))
            }))
            .await
            .unwrap();
        assert!(live && !held, "the resumed actor is kept, the hold lifted");
    }

    /// Whether `session`'s open journal turn closes within 5 s.
    #[cfg(not(target_os = "ios"))]
    async fn journal_closes(store: &Store, session: SessionId) -> bool {
        for _ in 0..200 {
            if store.open_turn(session).await.unwrap().is_none() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }

    /// 179 PAUSE3: the cut marker of a child the pause stopped (whose own
    /// `cancelled` end never came) goes with its re-prompt; the next real
    /// cancel is a turn end — journal closed, parent told, cap released.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_cancel_after_unpause_is_not_swallowed() {
        let _flag = drain::DRAIN_FLAG.lock().await;
        drain::reset_draining();
        let (scratch, agents, store, p, c, mut rx) = acp_mid_turn(2).await;
        agents.ask(PauseTree { desk: p }).await.unwrap();
        let report = agents.ask(ResumeTree { desk: p }).await.unwrap();
        assert!(report.resumed.iter().any(|(s, _)| *s == c), "{report:?}");
        let AgentEvent::TurnStarted { turn, .. } = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == c),
        )
        .await
        else {
            unreachable!()
        };
        // The child's `PeerTurnFinished` goes to the registered supervisor
        // (none in a unit test); its text is seeded as the native tests do.
        agents
            .ask(With(move |a: &mut Agents| {
                a.turn_text.insert((c, turn), "partial".into());
            }))
            .await
            .unwrap();
        for _ in 0..200 {
            if prompts(&scratch) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(prompts(&scratch), 2, "re-prompted, hanging");
        agents
            .ask(Cancel {
                session: c,
                keep: None,
                scope: CancelScope::Root,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                if *session == c && stop_reason == "cancelled")
        })
        .await;
        assert!(journal_closes(&store, c).await, "the journal turn closed");
        // Recorded for the parent as a cancelled result (an idle parent with
        // no tool registry never consumes it).
        let mut told = Vec::new();
        for _ in 0..200 {
            told = store.peer_records(p, None, 10).await.unwrap();
            if !told.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            told.iter()
                .any(|r| r.from == format!("session:{c}")
                    && r.text.contains("[child turn cancelled]")),
            "the parent is told: {told:?}"
        );
        let (present, timed, permit, _) = child_turn_of(&agents, c).await;
        assert!(
            !present && !timed && !permit,
            "cap timer and permit released"
        );
    }

    /// 178 W6: a child turn that ended in an error, a cancel or with nothing
    /// said reaches its parent with a line saying so; a good one does not.
    #[tokio::test]
    async fn hand_off_prefixes_error_cancelled_and_empty_results() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;
        let child = kid(&mut a, p, "kid").await;
        let cases = [
            (
                "error",
                Some("provider said 503\nretry later"),
                "half",
                "[child turn ended: error — provider said 503]\nhalf",
            ),
            (
                "error",
                None,
                "",
                "[child turn ended: error — unknown error]\n",
            ),
            ("cancelled", None, "part", "[child turn cancelled]\npart"),
            (
                "end_turn",
                None,
                "  ",
                "[child turn ended with no reply]\n  ",
            ),
            ("end_turn", None, "fine", "fine"),
        ];
        for (stop, error, text, want) in cases {
            let ct = TurnId::new();
            child_turn(&mut a, child, ct, true);
            a.turn_text.insert((child, ct), text.into());
            if let Some(e) = error {
                a.child_errors.insert((child, ct), e.into());
            }
            a.child_finished(child, ct, stop).await;
            let got = a
                .store
                .peer_records(p, None, 1)
                .await
                .unwrap()
                .remove(0)
                .text;
            assert_eq!(got, want, "{stop}");
        }
        assert!(a.child_errors.is_empty(), "consumed with the result");
    }

    /// 178 W8: a queued child archived before its permit came never returns
    /// a result — the parent's `child_result` row on it goes, and the parent
    /// is told once.
    #[tokio::test]
    async fn drop_queued_clears_the_child_result_wait() {
        let (_scratch, a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let mut rx = tap(&rt).await;
        let (agents, p) = rooted(a).await;
        let (_, _x, _) = agents
            .ask(SpawnChild {
                call_id: "c-x".into(),
                ..spawn(p, "x", "first")
            })
            .await
            .unwrap();
        let (_, y, queued) = agents
            .ask(SpawnChild {
                call_id: "c-y".into(),
                ..spawn(p, "y", "second")
            })
            .await
            .unwrap();
        assert!(queued.is_some(), "y waits for x's slot");
        let on_y = |rows: Vec<WaitRow>| rows.iter().any(|w| w.target == y.to_string());
        assert!(on_y(store.child_waits(Scope::Here).await.unwrap()));
        agents
            .ask(ArchiveSession {
                session: y,
                archived: true,
            })
            .await
            .unwrap();
        assert!(!on_y(store.child_waits(Scope::Here).await.unwrap()));
        let e = next_event(&mut rx, |e| {
            matches!(e, AgentEvent::MessageDelivered { session, from, .. }
                if *session == p && *from == format!("session:{y}"))
        })
        .await;
        let AgentEvent::MessageDelivered { text, .. } = e else {
            unreachable!()
        };
        assert!(
            text.contains("before it started; no result will come"),
            "{text}"
        );
    }

    /// 178 W8: deleting a child clears its parent's `child_result` row and
    /// tells the parent once.
    #[tokio::test]
    async fn deleted_child_clears_the_parent_wait() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, p, "gone").await;
        child_waits::child_spawned(&mut a, p, child, "call-g", None).await;
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        agents.ask(DeleteSession { session: child }).await.unwrap();
        assert!(store.child_waits(Scope::Here).await.unwrap().is_empty());
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::MessageDelivered { session, .. } if *session == p),
        )
        .await;
        let AgentEvent::MessageDelivered { text, .. } = e else {
            unreachable!()
        };
        assert!(text.starts_with("`gone` (session:"), "{text}");
        assert!(text.contains("was deleted; no result will come"), "{text}");
    }

    /// 109 LIVE: a respawned ACP child counts as running from the moment its
    /// handoff prompt is on the wire. `Respawn` goes through the ordinary
    /// `start` → `open` path, whose `TurnStarted` the supervisor already
    /// reads — so the child is `Running`, timed like a follow-up turn, and
    /// `Idle` again when the prompt returns. (The boot trigger's own gate is
    /// `acp_resume::tests::respawn_decision_table`; it only accepts a local
    /// harness, which no test can dial, so the actor is told directly here.)
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn respawned_acp_child_counts_as_running() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        let state = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                let rows = agents.ask(ListAgents { session: p }).await.unwrap();
                let row = rows.into_iter().find(|r| r.id == e1).unwrap();
                (row.state, row.started_at.is_some())
            }
        };
        assert_eq!(state(&agents).await, (AgentState::Idle, false));

        let actor = agents
            .ask(With(move |a: &mut Agents| match &a.sessions[&e1].actor {
                LiveActor::Acp(a) => a.clone(),
                LiveActor::Native(_) => unreachable!(),
            }))
            .await
            .unwrap();
        actor.tell(crate::acp_child::Respawn(4000)).await.unwrap();
        let (id, text) = fake.prompt().await;
        assert!(text.starts_with("<resume_handoff>\n"), "{text}");
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == e1),
        )
        .await;
        assert_eq!(state(&agents).await, (AgentState::Running, true));
        let timed = agents
            .ask(With(move |a: &mut Agents| {
                a.child_turns[&e1].timer.is_some()
            }))
            .await
            .unwrap();
        assert!(timed, "timed like any follow-up ACP turn");

        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        assert_eq!(state(&agents).await, (AgentState::Idle, false));
    }

    /// 176: a local harness — the `Fake` dials and runs no process — as a
    /// shell loop: one session, every prompt answered `pong`; each process
    /// appends its pid to `pids` and every method it reads to `methods`.
    #[cfg(not(target_os = "ios"))]
    const FAKE_ACP: &str = r#"echo $$ >> "$DIR/pids"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[^,}]*' | head -n1 | cut -d: -f2-)
  method=$(printf '%s' "$line" | grep -o '"method":"[^"]*"' | head -n1 | cut -d'"' -f4)
  [ -n "$method" ] && echo "$method" >> "$DIR/methods"
  case "$method" in
    initialize) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}' ;;
    session/new) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"fake-1"}}' ;;
    session/load) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{}}' ;;
    session/prompt)
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"pong"}}}}'
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn"}}' ;;
  esac
done
"#;

    /// 176 A1/A2: an idle local harness child past the threshold is parked
    /// — its process gone, the parent still sees it idle — and the next
    /// input resumes it with `session/load` and is answered.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn idle_acp_child_parks_and_resumes() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("fake-acp.sh");
        std::fs::write(
            &script,
            FAKE_ACP.replace("$DIR", &dir.display().to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let answered = |c: SessionId| {
            move |e: &AgentEvent| {
                matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                    if *session == c && stop_reason == "end_turn")
            }
        };
        let (_, c, _) = agents
            .ask(SpawnChild {
                agent: Some("fake".into()),
                cwd: Some(dir.clone()),
                ..spawn(p, "c", "ping")
            })
            .await
            .unwrap();
        next_event(&mut rx, answered(c)).await;
        let pids = || {
            std::fs::read_to_string(dir.join("pids"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let first = pids();
        assert_eq!(first.len(), 1, "{first:?}");

        // Swept until parked: a probe may time out under a loaded suite (the
        // live sweep simply retries a minute later).
        let parked = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| {
                        (a.live(c).is_some(), a.parked.contains_key(&c))
                    }))
                    .await
                    .unwrap()
            }
        };
        let t0 = Instant::now();
        loop {
            agents.ask(ParkIdle(Duration::ZERO)).await.unwrap();
            if parked(&agents).await == (false, true) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "never parked");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let alive = |pid: &str| {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let t0 = Instant::now();
        while alive(&first[0]) {
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "harness still running"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rows = agents.ask(ListAgents { session: p }).await.unwrap();
        let row = rows.into_iter().find(|r| r.id == c).unwrap();
        assert_eq!(row.state, AgentState::Idle, "parked reads idle, not failed");

        agents
            .ask(SendInput {
                channel: None,
                session: Some(c),
                text: "again".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(&mut rx, answered(c)).await;
        assert_eq!(pids().len(), 2, "a second harness process");
        let methods = std::fs::read_to_string(dir.join("methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "initialize",
                "session/load",
                "session/prompt"
            ]
        );
        let parked = agents
            .ask(With(move |a: &mut Agents| a.parked.contains_key(&c)))
            .await
            .unwrap();
        assert!(!parked, "the resume took the park");

        // 176 R1: an input that arrives while a park round is in flight is
        // held and replayed — into the live child, or into the resume when
        // the child parked — never told into a stopping mailbox.
        agents.tell(ParkIdle(Duration::ZERO)).await.unwrap();
        agents
            .ask(SendInput {
                channel: None,
                session: Some(c),
                text: "during the round".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(&mut rx, answered(c)).await;
    }

    /// 176 R1: a park round never holds this mailbox. With the child's
    /// mailbox stuck on a `set_config_option` its harness has not answered,
    /// the round waits on the probe while `GetCompactStyle` answers at once.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn park_round_runs_off_the_mailbox() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        let options = crate::acp_child::tests::omp_options;
        fake.handshake(options("anthropic/claude-opus-4-8"), None)
            .await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        let actor = agents
            .ask(With(move |a: &mut Agents| match &a.sessions[&e1].actor {
                LiveActor::Acp(a) => a.clone(),
                LiveActor::Native(_) => unreachable!(),
            }))
            .await
            .unwrap();
        let set = tokio::spawn(async move {
            actor
                .ask(crate::acp_child::SetOption {
                    config_id: "model".into(),
                    value: "openai/gpt-5.4".into(),
                })
                .await
                .is_ok()
        });
        let (option, ..) = fake.set_option().await;
        agents.tell(ParkIdle(Duration::ZERO)).await.unwrap();
        let in_flight = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| a.parking.contains_key(&e1)))
                    .await
                    .unwrap()
            }
        };
        // The child stays stuck for over a second; the supervisor answers
        // throughout.
        for _ in 0..3 {
            let t0 = Instant::now();
            agents.ask(GetCompactStyle).await.unwrap();
            let took = t0.elapsed();
            assert!(took < Duration::from_millis(100), "{took:?}");
            assert!(in_flight(&agents).await, "the round waits on the probe");
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        fake.respond(
            &option,
            agent_client_protocol::v1::schema::SetSessionConfigOptionResponse::new(options(
                "openai/gpt-5.4",
            )),
        );
        assert!(set.await.unwrap());
        let t0 = Instant::now();
        while in_flight(&agents).await {
            assert!(t0.elapsed() < Duration::from_secs(10), "round never ended");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let live = agents
            .ask(With(move |a: &mut Agents| a.live(e1).is_some()))
            .await
            .unwrap();
        assert!(live, "a dialled node child is never parked");
    }

    /// Fake local ACP harness with `model` and `thinking` (`thought_level`)
    /// config options that logs every JSON-RPC method (and `configId=value`
    /// for `session/set_config_option`) to `$DIR/methods`.
    #[cfg(not(target_os = "ios"))]
    const FAKE_ACP_OPTIONS: &str = r#"echo $$ >> "$DIR/pids"
cur_model="model-a"
cur_effort="medium"
opts() {
  printf '[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"%s","options":[{"value":"model-a","name":"Model A"},{"value":"model-b","name":"Model B"}]},{"id":"thinking","name":"Thinking","category":"thought_level","type":"select","currentValue":"%s","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"}]}]' "$cur_model" "$cur_effort"
}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[^,}]*' | head -n1 | cut -d: -f2-)
  method=$(printf '%s' "$line" | grep -o '"method":"[^"]*"' | head -n1 | cut -d'"' -f4)
  case "$method" in
    initialize)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}' ;;
    session/new)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"fake-opt-1","configOptions":'"$(opts)"'}}' ;;
    session/load)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"configOptions":'"$(opts)"'}}' ;;
    session/set_config_option)
      cfg=$(printf '%s' "$line" | grep -o '"configId":"[^"]*"' | head -n1 | cut -d'"' -f4)
      val=$(printf '%s' "$line" | grep -o '"value":"[^"]*"' | head -n1 | cut -d'"' -f4)
      echo "session/set_config_option:${cfg}=${val}" >> "$DIR/methods"
      [ "$cfg" = "model" ] && cur_model="$val"
      [ "$cfg" = "thinking" ] && cur_effort="$val"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"configOptions":'"$(opts)"'}}' ;;
    session/prompt)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-opt-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"pong"}}}}'
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn"}}' ;;
  esac
done
"#;

    /// After a turn ends and an external-harness root session is parked idle,
    /// `HarnessOptions` returns the cached options (including `model`) and
    /// `SetHarnessOption` records the pick cleanly instead of failing with
    /// `harness process not running`. A never-connected external-harness
    /// session returns an empty option list rather than an error.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn parked_harness_options_read_and_set_succeed() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("fake-acp-opts.sh");
        std::fs::write(
            &script,
            FAKE_ACP_OPTIONS.replace("$DIR", &dir.display().to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let rt = a.rt.clone();
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        // A never-connected external-harness session row returns an empty list, not an error.
        let cold = SessionId::new();
        store
            .create_session(cold, "fake", None, None, None)
            .await
            .unwrap();
        store.set_acp(cold, "fake", Some(&dir), &[]).await.unwrap();
        let cold_opts = agents
            .ask(HarnessOptions { session: cold })
            .await
            .expect("never-connected harness_options must not error");
        assert!(cold_opts.is_empty(), "{cold_opts:?}");

        // Open a root external-harness session, complete one turn, then park it.
        let open = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("fake".into()),
                    cwd: Some(dir.display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let s = open.session;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(s),
                text: "ping".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == s && stop_reason == "end_turn"),
        )
        .await;

        let t0 = Instant::now();
        loop {
            agents.ask(ParkIdle(Duration::ZERO)).await.unwrap();
            let state = agents
                .ask(With(move |a: &mut Agents| {
                    (a.live(s).is_some(), a.parked.contains_key(&s))
                }))
                .await
                .unwrap();
            if state == (false, true) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "never parked");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Reading options on the parked session succeeds and includes `model`.
        let opts = agents
            .ask(HarnessOptions { session: s })
            .await
            .expect("harness_options on parked session must succeed");
        let model_opt = opts
            .iter()
            .find(|o| o.id == "model" || o.category.as_deref() == Some("model"))
            .expect("cached options must include model");
        assert_eq!(model_opt.current, "model-a");
        assert_eq!(
            model_opt
                .options
                .iter()
                .map(|v| v.value.as_str())
                .collect::<Vec<_>>(),
            ["model-a", "model-b"]
        );

        // Unlisted values are still refused with the cached list.
        assert!(
            agents
                .ask(SetHarnessOption {
                    session: s,
                    config_id: "model".into(),
                    value: "nope".into(),
                })
                .await
                .is_err()
        );

        // Setting model to `model-b` while parked succeeds, persists, and updates cached view.
        let res = agents
            .ask(SetHarnessOption {
                session: s,
                config_id: "model".into(),
                value: "model-b".into(),
            })
            .await
            .expect("set_harness_option on parked session must succeed");
        assert!(!res.pending);
        let updated_model = res
            .options
            .iter()
            .find(|o| o.id == "model")
            .expect("returned options include model");
        assert_eq!(updated_model.current, "model-b");
        assert_eq!(
            store
                .session(s)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("model-b")
        );

        let after = agents
            .ask(HarnessOptions { session: s })
            .await
            .expect("harness_options after parked set must succeed");
        assert_eq!(
            after.iter().find(|o| o.id == "model").unwrap().current,
            "model-b"
        );
    }

    /// A model/effort option recorded while a root external-harness session is
    /// parked is applied via `session/set_config_option` on the resumed
    /// harness BEFORE the next `session/prompt` runs.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn parked_harness_option_applied_before_next_prompt_on_resume() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("fake-acp-opts.sh");
        std::fs::write(
            &script,
            FAKE_ACP_OPTIONS.replace("$DIR", &dir.display().to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let rt = a.rt.clone();
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        let open = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("fake".into()),
                    cwd: Some(dir.display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let s = open.session;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(s),
                text: "first".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == s && stop_reason == "end_turn"),
        )
        .await;

        let t0 = Instant::now();
        loop {
            agents.ask(ParkIdle(Duration::ZERO)).await.unwrap();
            let state = agents
                .ask(With(move |a: &mut Agents| {
                    (a.live(s).is_some(), a.parked.contains_key(&s))
                }))
                .await
                .unwrap();
            if state == (false, true) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "never parked");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Record effort first, then model, while parked; model must still be
        // applied before effort and both before the next prompt.
        agents
            .ask(SetHarnessOption {
                session: s,
                config_id: "effort".into(),
                value: "high".into(),
            })
            .await
            .expect("parked effort set must succeed");
        agents
            .ask(SetHarnessOption {
                session: s,
                config_id: "model".into(),
                value: "model-b".into(),
            })
            .await
            .expect("parked model set must succeed");

        // Next turn resumes the parked harness via `session/load`.
        agents
            .ask(SendInput {
                channel: None,
                session: Some(s),
                text: "second".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == s && stop_reason == "end_turn"),
        )
        .await;

        let methods = std::fs::read_to_string(dir.join("methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "initialize",
                "session/load",
                "session/set_config_option:model=model-b",
                "session/set_config_option:thinking=high",
                "session/prompt",
            ]
        );
        let live_opts = agents
            .ask(HarnessOptions { session: s })
            .await
            .expect("live harness_options after resume");
        assert_eq!(
            live_opts.iter().find(|o| o.id == "model").unwrap().current,
            "model-b"
        );
        assert_eq!(
            live_opts
                .iter()
                .find(|o| o.id == "thinking")
                .unwrap()
                .current,
            "high"
        );
    }

    /// R2.7: a child result the parent's intake refuses (its pending quota
    /// is full) is an error on the parent naming the child and the reason,
    /// and is offered once more when the parent's next turn ends —
    /// delivered then, once the quota has room.
    #[tokio::test]
    async fn refused_child_result_is_visible_and_retried_once() {
        let (_scratch, mut a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        let (p, _) = in_turn(&mut a).await;
        let child = kid(&mut a, p, "worker").await;
        // Fill the parent's pending quota.
        let generation = a.communication.0.write().route(child, p).unwrap();
        let (from, to) = (format!("session:{child}"), format!("session:{p}"));
        let mut filler = Vec::new();
        for i in 0..crate::communication::PENDING_PER_RECIPIENT {
            let r = a
                .store
                .accept_exchange(&AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(child),
                    recipient_session: Some(p),
                    request_id: Some(&format!("fill-{i}")),
                    reply_to: None,
                    request_scope: None,
                    generation: generation.revision() as i64,
                    body: "x",
                })
                .await
                .unwrap();
            filler.push(r.id);
        }
        let ct = TurnId::new();
        a.ledger.entered(TurnEntered {
            session: child,
            turn: Some(ct),
        });
        a.ledger.returned(TurnReturned {
            session: child,
            turn: Some(ct),
        });
        a.turn_text.insert((child, ct), "done".into());
        a.child_finished(child, ct, "end_turn").await;
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::Error { session, .. } if *session == p),
        )
        .await;
        let AgentEvent::Error { message, .. } = e else {
            unreachable!()
        };
        assert!(
            message.starts_with(&format!(
                "result of worker (session:{child}) not delivered: "
            )) && message.contains("read it with session_read; offered once more"),
            "{message}"
        );
        assert_eq!(a.undelivered[&p].len(), 1);
        assert_eq!(a.ledger.activity(p), None, "nothing reached the parent");
        // Room again before the parent's turn ends: the retry delivers.
        for id in filler {
            a.store.fail_exchange(id, "drained").await.unwrap();
        }
        a.turn_finished(p, TurnId::new(), "end_turn").await;
        assert!(a.undelivered.is_empty(), "offered exactly once more");
        assert!(
            a.ledger.activity(p).is_some(),
            "the result is pending input on the parent now"
        );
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

    /// Feature A/B: every login kind has a built-in row with login and refresh; an
    /// account instance's row follows its kind and carries its models; without a key
    /// a refresh (and a reset) drops listed extras back to the bundled list; Cursor
    /// only reloads.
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
        // No key: a refresh is that reset.
        listed(&mut a, "anthropic-work");
        a.reload_catalog().await;
        let r = a.refresh_provider_models("anthropic-work").await.unwrap();
        assert_eq!(r.removed, ["zz-listed"]);
        assert!(a.catalog.get("anthropic-work/zz-listed").is_none());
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

    /// Ownership and private-tree resolution for `stop_subagent`:
    /// rejects unknown IDs, siblings, parents, and unrelated roots with an
    /// opaque error; accepts direct children by name or `session:<uuid>`,
    /// including children inside a private tree (`store_for`).
    #[tokio::test]
    async fn stop_subagent_ownership_and_private_tree() {
        let (_scratch, a) = agents_with(true).await;
        let agents = Agents::spawn(a);
        let root_a = new_root(&agents).await;
        let root_b = new_root(&agents).await;

        let (_, c1, _) = agents.ask(spawn(root_a, "worker1", "t1")).await.unwrap();
        let (_, c2, _) = agents.ask(spawn(root_a, "worker2", "t2")).await.unwrap();
        let (_, other, _) = agents.ask(spawn(root_b, "other", "t3")).await.unwrap();

        let stop = |caller, to: String| {
            agents.ask(StopChild {
                caller,
                to,
                force: false,
                kill_jobs: false,
            })
        };

        // Fail closed on unknown, sibling, parent, and unrelated root/child.
        assert_eq!(
            refused(stop(root_a, "nobody".into()).await),
            "nobody is not one of your children"
        );
        assert_eq!(
            refused(stop(c1, "worker2".into()).await),
            "worker2 is not one of your children"
        );
        assert_eq!(
            refused(stop(c1, format!("session:{root_a}")).await),
            format!("session:{root_a} is not one of your children")
        );
        assert_eq!(
            refused(stop(root_a, format!("session:{other}")).await),
            format!("session:{other} is not one of your children")
        );
        assert_eq!(
            refused(stop(root_a, format!("session:{root_b}")).await),
            format!("session:{root_b} is not one of your children")
        );

        // Direct child resolves by name and by canonical session:<uuid>.
        let r1 = stop(root_a, "worker1".into()).await.unwrap();
        assert_eq!(r1.child, format!("session:{c1}"));
        assert_eq!(r1.name.as_deref(), Some("worker1"));
        let r2 = stop(root_a, format!("session:{c2}")).await.unwrap();
        assert_eq!(r2.child, format!("session:{c2}"));
        assert_eq!(r2.name.as_deref(), Some("worker2"));

        // Private tree: resolved through `store_for(caller)`, not durable store.
        let priv_open = open_private(&agents, 42, CancellationToken::new()).await;
        let priv_child = SessionId::new();
        let priv_store = agents
            .ask(With(move |a: &mut Agents| {
                a.store_for(priv_open.root).clone()
            }))
            .await
            .unwrap();
        priv_store
            .create_session(
                priv_child,
                "m",
                Some(priv_open.root),
                Some("priv-kid"),
                None,
            )
            .await
            .unwrap();
        let rp = stop(priv_open.root, "priv-kid".into()).await.unwrap();
        assert_eq!(rp.child, format!("session:{priv_child}"));
        assert_eq!(rp.name.as_deref(), Some("priv-kid"));
        assert_eq!(rp.status, StopChildStatus::AlreadyIdle);
        let rp_id = stop(priv_open.root, format!("session:{priv_child}"))
            .await
            .unwrap();
        assert_eq!(rp_id.child, format!("session:{priv_child}"));
    }

    /// Stopping a queued spawn drops it cleanly (`queued_dropped`) without
    /// injecting a redundant wake into the parent; stopping an already-idle
    /// child is idempotent (`already_idle`) and never leaks `stopped_by_parent`.
    #[tokio::test]
    async fn stop_subagent_queued_dropped_and_already_idle() {
        let (_scratch, a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;

        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "first");
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        assert!(queued.is_some(), "y should wait behind x's single permit");

        let r_queued = agents
            .ask(StopChild {
                caller: p,
                to: "y".into(),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(r_queued.status, StopChildStatus::QueuedDropped);
        assert_eq!(r_queued.child, format!("session:{y}"));
        assert_eq!(r_queued.name.as_deref(), Some("y"));
        assert_eq!(r_queued.descendants_stopped, 0);
        assert!(r_queued.jobs_killed);

        let (still_queued, leaked) = agents
            .ask(With(move |a: &mut Agents| {
                (a.queued.contains_key(&y), a.stopped_by_parent.contains(&y))
            }))
            .await
            .unwrap();
        assert!(!still_queued);
        assert!(
            !leaked,
            "dropped queued spawn must not linger in stopped_by_parent"
        );

        // Let x finish normally so it becomes idle, then stop it.
        agents.tell(finished(x)).await.unwrap();
        // Wait for x's underlying Session actor to finish winding down its
        // async turn so `stop_child` deterministically observes it as idle.
        let mut x_idle = false;
        for _ in 0..200 {
            let (tracked, actor) = agents
                .ask(With(move |a: &mut Agents| {
                    (
                        a.running.contains(&x) || a.child_turns.contains_key(&x),
                        a.live(x).cloned(),
                    )
                }))
                .await
                .unwrap();
            let actor_running = match actor {
                Some(actor) => actor.is_running().await,
                None => false,
            };
            if !tracked && !actor_running {
                x_idle = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(x_idle, "x did not become idle within 2s");
        let r_idle = agents
            .ask(StopChild {
                caller: p,
                to: "x".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_idle.status, StopChildStatus::AlreadyIdle);
        assert!(!r_idle.jobs_killed);

        let leaked_x = agents
            .ask(With(move |a: &mut Agents| a.stopped_by_parent.contains(&x)))
            .await
            .unwrap();
        assert!(
            !leaked_x,
            "already-idle child must not be left in stopped_by_parent"
        );
    }

    /// Stopping a running native child cancels it, cascades to its grandchild,
    /// drains queued follow-up input, suppresses the redundant
    /// `<subagent_result stop="cancelled">` echo back to the parent, and clears
    /// any registered `wait_peer`.
    #[tokio::test]
    async fn stop_subagent_running_native_suppresses_echo_drains_queue_and_cascades() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 2;
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (agents, p) = rooted(a).await;
        let mut rx = tap(&rt).await;

        let (_, x, _) = agents.ask(spawn(p, "x", "work")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "work");

        // Spawn a queued grandchild under x and queue a follow-up input onto x.
        let (_, g, g_queued) = agents.ask(spawn(x, "g", "grandwork")).await.unwrap();
        assert!(
            g_queued.is_some(),
            "grandchild waits on tree's single permit"
        );

        agents
            .ask(Deliver {
                from: p,
                to: "x".into(),
                text: "follow-up that must be drained".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();

        // Register a wait_peer from p on x (while x is running).
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(x);
            }))
            .await
            .unwrap();
        agents
            .ask(crate::activity::WaitPeer {
                session: p,
                call_id: "wp-1".into(),
                to: "x".into(),
                until: vec![crate::activity::PeerStateWord::Idle],
                timeout_secs: None,
            })
            .await
            .unwrap();

        let receipt = agents
            .ask(StopChild {
                caller: p,
                to: "x".into(),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(receipt.status, StopChildStatus::Stopped);
        assert_eq!(receipt.descendants_stopped, 1);
        assert!(receipt.jobs_killed);

        // Grandchild queued spawn dropped, wait_peer cleared, x tracked in stopped_by_parent.
        let (g_queued_now, has_wait, x_marked) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.queued.contains_key(&g),
                    a.activity.waits.contains_key(&(p, x)),
                    a.stopped_by_parent.contains(&x),
                )
            }))
            .await
            .unwrap();
        assert!(!g_queued_now, "grandchild should have been dropped");
        assert!(
            !has_wait,
            "parent's wait_peer on stopped child should be cleared"
        );
        assert!(x_marked, "active child must be marked in stopped_by_parent");

        // Queued follow-up on x is drained (0 queued inputs on x's actor).
        let x_queued = agents.ask(ListQueued { session: x }).await.unwrap();
        assert!(
            x_queued.is_empty(),
            "queued follow-up input on x must be drained: {x_queued:?}"
        );

        // Simulate x's cancelled TurnFinished reaching hand_off: no result
        // exchange is created for the parent, and stopped_by_parent is cleared.
        let turn_id = TurnId::new();
        let before_pending = store.pending_exchanges(p, 10).await.unwrap().len();
        let before_consumed = store.consumed_exchanges(p).await.unwrap().len();
        agents
            .ask(With(move |a: &mut Agents| {
                a.turn_text
                    .insert((x, turn_id), "partial cancelled output".into());
            }))
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: x,
                turn: turn_id,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        // Sync mailbox: wait until Agents processes TurnFinished.
        let still_marked = agents
            .ask(With(move |a: &mut Agents| a.stopped_by_parent.contains(&x)))
            .await
            .unwrap();
        assert!(
            !still_marked,
            "stopped_by_parent entry must be removed when TurnFinished arrives"
        );
        assert_eq!(
            store.pending_exchanges(p, 10).await.unwrap().len(),
            before_pending,
            "cancelled child stopped by parent must not queue <subagent_result>"
        );
        assert_eq!(
            store.consumed_exchanges(p).await.unwrap().len(),
            before_consumed,
            "cancelled child stopped by parent must not deliver <subagent_result>"
        );
    }

    /// `kill_jobs: false` preserves a child's reminders/jobs; `kill_jobs: true`
    /// cancels reminders and kills jobs for the stopped subtree.
    #[test]
    fn stop_subagent_kill_jobs_flag() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(true).await;
            let jobs = jobs_on(&a.rt);
            let parent = a
                .new_root(None, PeerScope::Owner, None, None)
                .await
                .unwrap();
            let child = SessionId::new();
            a.store
                .create_session(child, "m", Some(parent), Some("worker"), None)
                .await
                .unwrap();
            let far = Utc::now().timestamp() + 600;
            a.store
                .insert_reminder(&crate::store::ReminderRow {
                    id: "rem-stop".into(),
                    session: child,
                    message: "ping".into(),
                    set_at: far - 600,
                    fires_at: far,
                    seconds: 600,
                })
                .await
                .unwrap();
            a.rearm_reminders_for(Some(child)).await;
            for _ in 0..50 {
                if !armed_of(&jobs, child).await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(armed_of(&jobs, child).await.len(), 1);

            let agents = Agents::spawn(a);
            let r_keep = agents
                .ask(StopChild {
                    caller: parent,
                    to: "worker".into(),
                    force: false,
                    kill_jobs: false,
                })
                .await
                .unwrap();
            assert!(!r_keep.jobs_killed);
            assert_eq!(
                armed_of(&jobs, child).await.len(),
                1,
                "kill_jobs: false must preserve child reminders"
            );

            let r_kill = agents
                .ask(StopChild {
                    caller: parent,
                    to: "worker".into(),
                    force: false,
                    kill_jobs: true,
                })
                .await
                .unwrap();
            assert!(r_kill.jobs_killed);
            for _ in 0..50 {
                if armed_of(&jobs, child).await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                armed_of(&jobs, child).await.is_empty(),
                "kill_jobs: true must cancel child reminders"
            );
        });
    }

    /// `force: true` immediately shuts down a local `AcpChild` (even when idle/warm);
    /// a running remote `AcpChild` returns `stop_requested_remote`; a watch-only
    /// observed child with `can_cancel == false` returns `observed_unsupported`.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn stop_subagent_force_acp_remote_and_observed_unsupported() {
        let (_scratch, a) = agents_with(true).await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let store = a.store.clone();
        let dir = a.rt.data_dir.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        // 1. Local AcpChild (warm/idle): `force: true` sends Shutdown immediately.
        let local_id = SessionId::new();
        store
            .create_session(local_id, "omp", Some(p), Some("local-acp"), None)
            .await
            .unwrap();
        let entries: std::collections::BTreeMap<String, acp::Entry> =
            serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n").unwrap();
        let local_actor = AcpChild::spawn(AcpChild::new(
            local_id,
            "omp".into(),
            acp::Transport::Process(entries["omp"].config()),
            dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            store.clone(),
            rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        let local_ref = local_actor.clone();
        agents
            .ask(With(move |a: &mut Agents| {
                a.sessions.insert(
                    local_id,
                    Live {
                        actor: LiveActor::Acp(local_ref),
                        parent: Some((p, "local-acp".into())),
                        kind: SessionKind::Chat,
                        direct_owner_turn: None,
                    },
                );
            }))
            .await
            .unwrap();
        let r_force = agents
            .ask(StopChild {
                caller: p,
                to: "local-acp".into(),
                force: true,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_force.status, StopChildStatus::Stopped);
        assert!(r_force.force);
        tokio::time::timeout(Duration::from_secs(5), local_actor.wait_for_shutdown())
            .await
            .expect("force: true should shut down local AcpChild immediately");

        // 2. Remote AcpChild (running): returns `stop_requested_remote` and sends session/cancel.
        let (_, remote_id, _) = agents.ask(spawn_on(p, "box", "rem", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (_prompt_id, _) = fake.prompt().await;
        let r_remote = agents
            .ask(StopChild {
                caller: p,
                to: "rem".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_remote.status, StopChildStatus::StopRequestedRemote);
        let cancel_msg = fake.next().await;
        assert_eq!(cancel_msg["method"], "session/cancel", "{cancel_msg}");

        // 3. Watch-only observed child with `can_cancel == false`: `observed_unsupported`.
        let remote_actor = agents
            .ask(With(move |a: &mut Agents| {
                match &a.sessions[&remote_id].actor {
                    LiveActor::Acp(a) => a.clone(),
                    LiveActor::Native(_) => unreachable!(),
                }
            }))
            .await
            .unwrap();
        let mut ann = acp::ChildAnnounce::new(acp::ChildSource::Rfd, "sess_obs_nocancel");
        ann.title = Some("Watcher".into());
        ann.can_cancel = Some(false);
        ann.state = Some(acp::ChildState::Running);
        remote_actor.tell(acp::Update::Subagent(ann)).await.unwrap();
        let ev = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::ObservedChildChanged { parent, .. } if *parent == remote_id),
        )
        .await;
        let AgentEvent::ObservedChildChanged { child: obs_id, .. } = ev else {
            unreachable!()
        };
        let r_obs = agents
            .ask(StopChild {
                caller: remote_id,
                to: format!("session:{obs_id}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_obs.status, StopChildStatus::ObservedUnsupported);
        assert!(!r_obs.jobs_killed);
    }

    /// Write a tiny stdio Python3 fake ACP harness and register it in
    /// `<data_dir>/acp/agents.yaml` as `pyfake`. Returns the JSONL log path
    /// where every received JSON-RPC frame is appended.
    #[cfg(not(target_os = "ios"))]
    pub(super) fn install_py_fake_harness(data_dir: &Path) -> PathBuf {
        let script = data_dir.join("pyfake_acp.py");
        let log = data_dir.join("pyfake_acp.jsonl");
        std::fs::write(
            &script,
            r#"import json, sys

log_path = sys.argv[1]
options = [
    {
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": "m1",
        "options": [
            {"value": "m1", "name": "m1"},
            {"value": "m2", "name": "m2"},
        ],
    },
    {
        "id": "effort",
        "name": "Effort",
        "category": "thought_level",
        "type": "select",
        "currentValue": "low",
        "options": [
            {"value": "low", "name": "Low"},
            {"value": "high", "name": "High"},
        ],
    },
]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as lf:
        lf.write(json.dumps(msg) + "\n")
        lf.flush()
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "promptCapabilities": {"image": True, "embeddedContext": True}
                },
            },
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "s-pyfake", "configOptions": options},
        })
    elif method == "session/set_config_option":
        cid = msg["params"]["configId"]
        val = msg["params"]["value"]
        for opt in options:
            if opt["id"] == cid:
                opt["currentValue"] = val
        send({"jsonrpc": "2.0", "id": mid, "result": {"configOptions": options}})
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-pyfake",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ack"},
                },
            },
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        )
        .unwrap();
        let yaml = format!(
            "pyfake:\n  command: python3\n  args:\n    - \"-u\"\n    - {:?}\n    - {:?}\n  mcp: false\n",
            script.display().to_string(),
            log.display().to_string(),
        );
        acp::save(data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        log
    }

    /// Lane P3b: `CreateSession` with `harness` rejects unsupported options
    /// (`memory=endless`, `advisor`, `private`) before creating a session,
    /// forwards `model`, `effort`, and `skills`, attaches `notebook`, and
    /// sets `PeerScope::Owner` like `create_durable`.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn create_session_acp_harness_forwards_options_attaches_notebook_sets_owner_scope_and_rejects_unsupported()
     {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let rt = a.rt.clone();
        let data_dir = rt.data_dir.clone();
        let log = install_py_fake_harness(&data_dir);

        // Stage one skill under `<data_dir>/skills/demo-skill/SKILL.md`.
        let skill_dir = data_dir.join("skills").join("demo-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: demo\n---\nDemo body\n",
        )
        .unwrap();
        let work_dir = crate::test_dir("acp-top-cwd");

        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        // 1. Unsupported options fail cleanly before creating any session row.
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    memory: Some(MemoryMode::Endless),
                    ..Default::default()
                },
                peer: None,
            })
            .await;
        assert!(
            refused(err).contains("endless memory"),
            "memory=endless must error clearly"
        );
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    advisor: Some(("m".into(), None)),
                    ..Default::default()
                },
                peer: None,
            })
            .await;
        assert!(
            refused(err).contains("advisor"),
            "advisor must error clearly"
        );
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    retention: Retention::Private,
                    ..Default::default()
                },
                peer: None,
            })
            .await;
        assert!(
            refused(err).contains("private"),
            "private retention must error clearly"
        );
        assert!(
            store.list_sessions().await.unwrap().is_empty(),
            "rejected creates must not leave rows behind"
        );

        // 2. Valid top-level ACP harness session forwards everything and sets Owner scope.
        let open = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    model: Some("m2".into()),
                    effort: Some("high".into()),
                    skills: vec!["demo-skill".into()],
                    notebook: Some("notes-1".into()),
                    project: Some("proj-a".into()),
                    cwd: Some(work_dir.path().display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(open.session, open.root);
        let id = open.session;

        let row = store.session(id).await.unwrap().unwrap();
        assert_eq!(row.parent, None);
        assert_eq!(row.agent.as_deref(), Some("pyfake"));
        assert_eq!(row.notebook.as_deref(), Some("notes-1"));
        assert_eq!(row.project.as_deref(), Some("proj-a"));
        assert_eq!(
            store.acp_skills(id).await.unwrap(),
            vec!["demo-skill".to_owned()]
        );
        assert_eq!(
            store.root_scope(id).await.unwrap(),
            Some((PeerScope::Owner, None))
        );
        let policy_is_owner = agents
            .ask(With(move |a: &mut Agents| {
                a.communication.0.read().state(Some(id)).unwrap().scope == PeerScope::Owner
            }))
            .await
            .unwrap();
        assert!(policy_is_owner);

        // Wait for the fake harness handshake (model + effort options applied).
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::HarnessModelChanged { session, model } if *session == id && model == "m2"),
        )
        .await;

        let logged: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let set_opts: Vec<(&str, &str)> = logged
            .iter()
            .filter(|m| m["method"] == "session/set_config_option")
            .map(|m| {
                (
                    m["params"]["configId"].as_str().unwrap(),
                    m["params"]["value"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(
            set_opts.contains(&("model", "m2")),
            "model forwarded: {set_opts:?}"
        );
        assert!(
            set_opts.contains(&("effort", "high")),
            "effort forwarded: {set_opts:?}"
        );
        assert!(
            work_dir
                .path()
                .join(".agents")
                .join("skills")
                .join("demo-skill")
                .join("SKILL.md")
                .exists(),
            "requested skill materialised into cwd"
        );
    }

    /// Lane P3b: a top-level ACP harness session created with `PeerScope::Owner`
    /// can be addressed by `send_message` (`Deliver`) from another Owner root.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_root_session_with_owner_scope_can_be_addressed_by_send_message() {
        let (_scratch, a) = agents_with(true).await;
        let rt = a.rt.clone();
        let log = install_py_fake_harness(&rt.data_dir);
        let work_dir = crate::test_dir("acp-peer-cwd");
        let (agents, isolated_root) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        let native_root = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        let acp_root = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    cwd: Some(work_dir.path().display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;

        // An Isolated root cannot reach the Owner ACP root, while an Owner root can.
        assert!(
            agents
                .ask(Deliver {
                    from: isolated_root,
                    to: format!("session:{acp_root}"),
                    text: "should be refused".into(),
                    await_reply: false,
                    reply_to: None,
                    request_id: None,
                    admitted: CancellationToken::new(),
                })
                .await
                .is_err(),
            "isolated root must not address owner ACP root"
        );

        agents
            .ask(Deliver {
                from: native_root,
                to: format!("session:{acp_root}"),
                text: "hello top-level acp root".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();

        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == acp_root && stop_reason == "end_turn"),
        )
        .await;

        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("hello top-level acp root"),
            "peer message reached top-level ACP harness: {logged}"
        );
    }

    /// Lane P3b: supervisor `ListQueued` and `Withdraw` work on live ACP
    /// sessions over the `AcpChild` queue and release the ledger entry.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_supervisor_withdraw_and_list_queued() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "first")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (p1, _) = fake.prompt().await;

        let qid = InputId::new();
        agents
            .ask(SendInput {
                channel: None,
                session: Some(e1),
                text: "never send this".into(),
                files: Vec::new(),
                delivery: Delivery::NextTurn,
                id: Some(qid),
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::InputQueued { session, id, .. } if *session == e1 && *id == qid),
        )
        .await;

        let listed = agents.ask(ListQueued { session: e1 }).await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].id, qid);
        assert_eq!(listed[0].text, "never send this");

        let withdrawn = agents
            .ask(Withdraw {
                session: e1,
                id: qid,
            })
            .await
            .unwrap();
        assert_eq!(withdrawn, "never send this");

        let after = agents.ask(ListQueued { session: e1 }).await.unwrap();
        assert!(after.is_empty(), "{after:?}");

        fake.end_turn(&p1);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        // No second prompt arrives for the withdrawn input.
        assert!(
            tokio::time::timeout(Duration::from_millis(150), fake.next())
                .await
                .is_err(),
            "withdrawn input must not be prompted"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fork_stream_registers_sibling_communication_and_skips_handoff() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 1;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        store
            .append(desk, &ChatMessage::user("desk opener"))
            .await
            .unwrap();
        let agents = Agents::spawn(a);

        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .expect("fork s1");
        let s2 = agents
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .expect("fork s2");

        // 1. Peer discovery (`discover_peers` / `ListPeers`) and routing between s0, s1, s2.
        let s1_peers = agents
            .ask(ListPeers {
                session: s1,
                query: None,
                kind: None,
                limit: Some(20),
                cursor: None,
                active_only: false,
            })
            .await
            .expect("list peers from s1");
        let p_desk = s1_peers
            .peers
            .iter()
            .find(|p| p.address == format!("session:{desk}"))
            .expect("s1 sees desk s0");
        assert_eq!(
            p_desk.relationship,
            crate::communication::PeerRelationship::Parent
        );
        assert!(p_desk.send && p_desk.reply);
        let p_s2 = s1_peers
            .peers
            .iter()
            .find(|p| p.address == format!("session:{s2}"))
            .expect("s1 sees sibling s2");
        assert_eq!(
            p_s2.relationship,
            crate::communication::PeerRelationship::Sibling
        );
        assert_eq!(p_s2.name, "s2");
        assert!(p_s2.send && p_s2.reply);

        let s0_peers = agents
            .ask(ListPeers {
                session: desk,
                query: None,
                kind: None,
                limit: Some(20),
                cursor: None,
                active_only: false,
            })
            .await
            .expect("list peers from s0");
        for (sid, label) in [(s1, "s1"), (s2, "s2")] {
            let p = s0_peers
                .peers
                .iter()
                .find(|p| p.address == format!("session:{sid}"))
                .expect("s0 sees stream child");
            assert_eq!(
                p.relationship,
                crate::communication::PeerRelationship::Child
            );
            assert_eq!(p.name, label);
            assert!(p.send && p.reply);
        }

        // `send_message` policy routing permits s1 <-> s2 and s1 -> s0.
        agents
            .ask(With(move |a: &mut Agents| {
                assert!(a.communication.0.write().route(s1, s2).is_ok());
                assert!(a.communication.0.write().route(s2, s1).is_ok());
                assert!(a.communication.0.write().route(s1, desk).is_ok());
                assert!(a.communication.0.write().route(desk, s1).is_ok());
            }))
            .await
            .unwrap();

        // 2. `child_finished` for a `SessionKind::Stream` clears turn_text + ledger without
        //    handing off a `<message from="session:s1">` to stream 0.
        let turn = TurnId::new();
        let before_msgs = store.frame(desk).await.unwrap().2.len();
        // Materialize s1's live actor via `DeliverNote` (idle park, no turn started).
        agents
            .ask(DeliverNote {
                session: s1,
                text: "<sibling s0> heads up".into(),
            })
            .await
            .unwrap();

        let (turn_text_left, exchanges_after) = agents
            .ask(With(move |a: &mut Agents| {
                assert_eq!(
                    a.sessions.get(&s1).map(|l| l.kind),
                    Some(SessionKind::Stream)
                );
                a.turn_text.insert((s1, turn), "stream result".into());
                let rt = tokio::runtime::Handle::current();
                tokio::task::block_in_place(|| {
                    rt.block_on(async {
                        a.child_finished(s1, turn, "end_turn").await;
                        let left = a.turn_text.contains_key(&(s1, turn));
                        let ex: i64 = sqlx::query_scalar(
                            "SELECT COUNT(*) FROM peer_exchanges WHERE recipient_session = ?",
                        )
                        .bind(desk.to_string())
                        .fetch_one(a.store.pool())
                        .await
                        .unwrap();
                        (left, ex)
                    })
                })
            }))
            .await
            .unwrap();
        assert!(
            !turn_text_left,
            "child_finished must clear stream turn_text"
        );
        assert_eq!(
            exchanges_after, 0,
            "stream must NOT hand off a peer message to s0"
        );
        assert_eq!(
            store.frame(desk).await.unwrap().2.len(),
            before_msgs,
            "s0 transcript untouched by stream finish"
        );

        // 3. `SpawnChild` from `s1` (raw depth 1, max_depth = 1) is exempt from parent-depth
        //    penalty, whereas an ordinary depth-1 child of `desk` IS refused at depth 1.
        let ordinary_child = SessionId::new();
        store
            .create_session(ordinary_child, "fake/m", Some(desk), Some("helper"), None)
            .await
            .unwrap();
        let refused_helper = agents
            .ask(SpawnChild {
                parent: ordinary_child,
                name: Some("grandchild".into()),
                task: "work".into(),
                agent: None,
                model: None,
                effort: None,
                cwd: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
            })
            .await;
        assert_eq!(
            refused(refused_helper),
            "subagents are not available at depth 1"
        );

        let stream_child = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("s1-helper".into()),
                task: "work".into(),
                agent: None,
                model: None,
                effort: None,
                cwd: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
            })
            .await;
        assert!(
            stream_child.is_ok(),
            "stream at raw depth 1 must be allowed to spawn a subagent when max_depth == 1: {stream_child:?}"
        );
    }

    #[tokio::test]
    async fn stream_forked_event_emitted() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        store
            .append(desk, &ChatMessage::user("desk opener"))
            .await
            .unwrap();
        let reply_seq = store
            .append(desk, &ChatMessage::assistant("desk reply"))
            .await
            .unwrap();
        let desk_row = store.session(desk).await.unwrap().unwrap();
        let expected_model = view::effective_model(&desk_row, None);

        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .expect("fork s1");

        let ev = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::StreamForked { stream, .. } if *stream == s1),
        )
        .await;
        let AgentEvent::StreamForked {
            desk: ev_desk,
            stream: ev_stream,
            label,
            fork_seq,
            model,
        } = ev
        else {
            unreachable!()
        };
        assert_eq!(ev_desk, desk);
        assert_eq!(ev_stream, s1);
        assert_eq!(label, "s1");
        assert_eq!(fork_seq, Some(reply_seq));
        assert_eq!(model, expected_model);

        // Also verify `list_agents` surfaces `AgentInfo.stream_fork_seq`.
        let list = agents.ask(ListAgents { session: desk }).await.unwrap();
        let info = list.iter().find(|r| r.id == s1).expect("s1 in list_agents");
        assert_eq!(info.kind, SessionKind::Stream);
        assert_eq!(info.stream_fork_seq, Some(reply_seq));
    }

    #[tokio::test]
    async fn archive_session_emits_metadata_changed() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        store.set_project(desk, Some("alpha")).await.unwrap();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .expect("fork s1");

        agents
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let ev = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::SessionMetadataChanged { session, .. } if *session == s1),
        )
        .await;
        let AgentEvent::SessionMetadataChanged { session, project } = ev else {
            unreachable!()
        };
        assert_eq!(session, s1);
        assert_eq!(project.as_deref(), Some("alpha"));
        assert!(store.session(s1).await.unwrap().unwrap().archived);
    }

    #[tokio::test]
    async fn b9_restore_session_environments_fails_closed_on_missing_overlay_or_errors() {
        struct FailChangedOverlay;
        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for FailChangedOverlay {
            async fn overlay(
                &self,
                _session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                Ok(None)
            }
            async fn session_changed(
                &self,
                _session: SessionId,
                _active: Vec<String>,
            ) -> anyhow::Result<()> {
                anyhow::bail!("guard init failed")
            }
        }

        struct FailOverlayFetch;
        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for FailOverlayFetch {
            async fn overlay(
                &self,
                _session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                anyhow::bail!("materialize unreadable")
            }
            async fn session_changed(
                &self,
                _session: SessionId,
                _active: Vec<String>,
            ) -> anyhow::Result<()> {
                Ok(())
            }
        }

        let store = Store::open_memory().await.unwrap();

        // 1. Missing EnvOverlay runtime pauses session instead of running unguarded.
        let s1 = SessionId::new();
        store
            .create_session(s1, "s1", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s1, &["acme-prod".to_owned()])
            .await
            .unwrap();
        restore_session_environments_with(&store, s1, None, None, None).await;
        let paused1 = tools::registry::session_env_paused(s1)
            .expect("missing overlay must pause session (fail closed)");
        assert!(
            paused1.contains("environment runtime unavailable"),
            "{paused1}"
        );
        tools::registry::set_session_env_paused(s1, None);

        // 2. session_changed error pauses session.
        let s2 = SessionId::new();
        store
            .create_session(s2, "s2", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s2, &["acme-prod".to_owned()])
            .await
            .unwrap();
        let fail_changed = FailChangedOverlay;
        restore_session_environments_with(&store, s2, None, None, Some(&fail_changed)).await;
        let paused2 = tools::registry::session_env_paused(s2)
            .expect("session_changed error must pause session (fail closed)");
        assert!(paused2.contains("guard init failed"), "{paused2}");
        tools::registry::set_session_env_paused(s2, None);

        // 3. overlay() fetch error pauses session.
        let s3 = SessionId::new();
        store
            .create_session(s3, "s3", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s3, &["acme-prod".to_owned()])
            .await
            .unwrap();
        let fail_fetch = FailOverlayFetch;
        restore_session_environments_with(&store, s3, None, None, Some(&fail_fetch)).await;
        let paused3 = tools::registry::session_env_paused(s3)
            .expect("overlay fetch error must pause session (fail closed)");
        assert!(paused3.contains("materialize unreadable"), "{paused3}");
        tools::registry::set_session_env_paused(s3, None);

        // 4. CreateSession initial env application fails closed when persistence fails (non-existent session).
        let ghost = SessionId::new();
        let err = apply_initial_session_environments(
            &store,
            ghost,
            Some(&["acme-prod".to_owned()]),
            None,
            None,
        )
        .await
        .expect_err("persist failure on CreateSession must fail closed");
        assert!(err.contains("persist session environments"), "{err}");
        assert!(
            tools::registry::session_env_paused(ghost).is_some(),
            "failed CreateSession env setup must also pause session"
        );
        tools::registry::set_session_env_paused(ghost, None);
    }

    #[tokio::test]
    async fn r6_paused_session_refuses_acp_spawn_even_when_overlay_is_none() {
        let store = Store::open_memory().await.unwrap();
        let s = SessionId::new();
        store
            .create_session(s, "acp-paused", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s, &["acme-prod".to_owned()])
            .await
            .unwrap();

        // Simulate failed restore (no EnvOverlay runtime): marks session paused while
        // fetch_session_overlay returns Ok(None).
        restore_session_environments_with(&store, s, None, None, None).await;
        assert!(tools::registry::session_env_paused(s).is_some());

        let err = refuse_if_session_env_paused(s)
            .expect_err("paused session must refuse ACP child spawn");
        assert!(
            err.to_string().contains("session environment is paused"),
            "{err}"
        );

        tools::registry::set_session_env_paused(s, None);
        assert!(refuse_if_session_env_paused(s).is_ok());
    }

    #[tokio::test]
    async fn stream_session_keeps_its_own_environments_not_clamped_to_desk() {
        struct RecordingOverlay {
            active: parking_lot::Mutex<std::collections::HashMap<SessionId, Vec<String>>>,
        }
        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for RecordingOverlay {
            async fn overlay(
                &self,
                session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                let names = self
                    .active
                    .lock()
                    .get(&session)
                    .cloned()
                    .unwrap_or_default();
                if names.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(tools::spawn_wrap::SessionOverlay {
                        env_names: names,
                        ..tools::spawn_wrap::SessionOverlay::default()
                    }))
                }
            }
            async fn session_changed(
                &self,
                session: SessionId,
                active: Vec<String>,
            ) -> anyhow::Result<()> {
                self.active.lock().insert(session, active);
                Ok(())
            }
        }
        let ov = Arc::new(RecordingOverlay {
            active: parking_lot::Mutex::new(std::collections::HashMap::new()),
        });
        tools::spawn_wrap::install_env_overlay(ov.clone());

        let (_scratch, mut a) = agents().await;
        let desk = SessionId::new();
        a.store
            .create_session(desk, "ops · desk", None, None, None)
            .await
            .unwrap();
        a.store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        // Desk s0 has only `env-a` active (e.g. user turned off `env-b` mid-session).
        a.store
            .set_session_environments(desk, &["env-a".to_owned()])
            .await
            .unwrap();

        // Fork parallel stream s1 and give it the agent's full `[env-a, env-b]`.
        let (stream_id, _) = a.store.fork_stream_before(desk, "s1", None).await.unwrap();
        a.store
            .set_session_environments(stream_id, &["env-a".to_owned(), "env-b".to_owned()])
            .await
            .unwrap();

        // Spawning s1's actor restores its environments — it must NOT be clamped to desk's `[env-a]`.
        a.session(Some(stream_id), None, None, (None, None))
            .await
            .unwrap();
        assert_eq!(
            a.store.session_environments(stream_id).await.unwrap(),
            vec!["env-a", "env-b"],
            "parallel desk stream must keep its own environments rather than clamping to stream 0"
        );
        assert_eq!(
            ov.active
                .lock()
                .get(&stream_id)
                .cloned()
                .unwrap_or_default(),
            vec!["env-a", "env-b"]
        );
    }

    /// 233 B2: `Agents::input` enforces the project archive guard so every turn
    /// entry point (`input`, `Broadcast`, `UseSkill`) refuses archived projects.
    #[tokio::test]
    async fn archived_project_blocks_input_use_skill_and_broadcast() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, mut a) = agents().await;
        let (sid, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_project(sid, Some("Frozen")).await.unwrap();
        tools::project_gate::set_archived_projects(["Frozen".to_owned()]);

        // Direct `Agents::input` rejects archived project.
        let err = a
            .input(
                sid,
                None,
                "hi".into(),
                Vec::new(),
                None,
                InputOrigin::External,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await
            .unwrap_err();
        assert!(
            err.starts_with(tools::project_gate::PROJECT_ARCHIVED),
            "{err}"
        );

        // `Broadcast` marks the row Failed with `project_archived`.
        let receipt = a
            .broadcast(BroadcastRequest {
                targets: BroadcastTargets::Sessions { ids: vec![sid] },
                text: "ping".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                dry_run: false,
            })
            .await
            .unwrap();
        assert_eq!(receipt.rows.len(), 1);
        assert!(
            matches!(
                &receipt.rows[0].outcome,
                BroadcastOutcome::Failed { error }
                    if error.starts_with(tools::project_gate::PROJECT_ARCHIVED)
            ),
            "{:?}",
            receipt.rows[0].outcome
        );

        // `UseSkill` rejects archived project directly.
        let agents = Agents::spawn(a);
        let err = agents
            .ask(UseSkill {
                session: Some(sid),
                names: vec!["anything".into()],
                args: String::new(),
                files: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains(tools::project_gate::PROJECT_ARCHIVED),
            "{err}"
        );

        tools::project_gate::set_archived_projects(Vec::<String>::new());
    }

    /// 233 M6: forking a session whose root project is archived clears the fork's
    /// project so the fork is immediately usable; active projects stay intact.
    #[tokio::test]
    async fn fork_session_clears_archived_project_but_keeps_active() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, mut a) = agents().await;
        let (archived_src, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (active_src, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store
            .set_project(archived_src, Some("Frozen"))
            .await
            .unwrap();
        a.store
            .set_project(active_src, Some("Active"))
            .await
            .unwrap();
        a.store
            .append(archived_src, &genai::chat::ChatMessage::user("hello"))
            .await
            .unwrap();
        a.store
            .append(active_src, &genai::chat::ChatMessage::user("hello"))
            .await
            .unwrap();
        let store = a.store.clone();
        let agents = Agents::spawn(a);

        tools::project_gate::set_archived_projects(["Frozen".to_owned()]);

        let archived_fork = agents
            .ask(ForkSession {
                session: archived_src,
                through: None,
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.session(archived_fork).await.unwrap().unwrap().project,
            None,
            "fork of archived project session must clear project"
        );
        assert_eq!(
            store
                .session(archived_src)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("Frozen"),
            "source session retains its archived project"
        );

        let active_fork = agents
            .ask(ForkSession {
                session: active_src,
                through: None,
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .session(active_fork)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("Active"),
            "fork of active project session keeps its project"
        );

        tools::project_gate::set_archived_projects(Vec::<String>::new());
    }

    /// Joint 232×233: `CreateSession` uses 233's single `new_item_defaults` /
    /// `resolve_environment_defaults` precedence (explicit > project default ∪ workspace default,
    /// `on` beats `available`, `available` unions), and `system: true` sessions (headless plugin
    /// sessions) are hidden from `list_sessions` / search and resolve environments by project only.
    #[tokio::test]
    async fn joint_create_session_precedence_and_hidden_system_session() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        store
            .create_project("Alpha", &crate::store::projects::ProjectPatch::default())
            .await
            .unwrap();
        store
            .create_workspace(
                "ws-joint",
                "Joint Space",
                &["Alpha".into()],
                None,
                None,
                None,
                100,
            )
            .await
            .unwrap();
        // Workspace defaults: ws-on=on, shared=available, ws-avail=available.
        store
            .set_workspace_environment("ws-joint", "ws-on", true, "on")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-joint", "shared", true, "available")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-joint", "ws-avail", true, "available")
            .await
            .unwrap();
        // Project defaults: proj-on=on, shared=on (beats workspace available), proj-avail=available.
        store
            .set_project_environment("Alpha", "proj-on", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Alpha", "shared", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Alpha", "proj-avail", true, Some("available"))
            .await
            .unwrap();

        // 1. Single resolver precedence: project on beats workspace available; available unions.
        let defaults = crate::workspaces::resolve_new_item_defaults(
            &store,
            Some("ws-joint"),
            Some("Alpha"),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(defaults.project.as_deref(), Some("Alpha"));
        assert_eq!(defaults.environments, vec!["proj-on", "shared", "ws-on"]);
        assert_eq!(defaults.available, vec!["proj-avail", "ws-avail"]);

        // Explicit beats both project and workspace defaults; available still unions remaining.
        let explicit_defaults = crate::workspaces::resolve_new_item_defaults(
            &store,
            Some("ws-joint"),
            Some("Alpha"),
            None,
            Some(&["explicit-only".into()]),
        )
        .await
        .unwrap();
        assert_eq!(explicit_defaults.environments, vec!["explicit-only"]);
        assert_eq!(explicit_defaults.available, vec!["proj-avail", "ws-avail"]);

        let agents = Agents::spawn(a);

        // 2. Regular CreateSession in workspace + project resolves project ∪ workspace defaults.
        let normal = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("Alpha".into()),
                    workspace: Some("ws-joint".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(normal.session).await.unwrap(),
            vec!["proj-on", "shared", "ws-on"]
        );

        // 3. Explicit session environments beat both project and workspace defaults.
        let explicit = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("Alpha".into()),
                    workspace: Some("ws-joint".into()),
                    environments: Some(vec!["explicit-only".into()]),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(explicit.session).await.unwrap(),
            vec!["explicit-only"]
        );

        // 4. Hidden system session (broker pattern) with project + workspace:
        //    - kind == System
        //    - hidden from list_sessions and search_titles
        //    - resolves environments by project ONLY (ignores workspace ws-on)
        let sys_proj = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("Alpha".into()),
                    workspace: Some("ws-joint".into()),
                    system: true,
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let row = store.session(sys_proj.session).await.unwrap().unwrap();
        assert_eq!(row.kind, SessionKind::System);
        assert_eq!(
            store.session_environments(sys_proj.session).await.unwrap(),
            vec!["proj-on", "shared"],
            "system session must resolve environments by project only, ignoring workspace defaults"
        );
        assert_eq!(
            crate::env_hooks::session_created_lens(sys_proj.session),
            None,
            "system session must not record workspace lens provenance"
        );

        // 5. Hidden system session with no project (plugin broker default) resolves to Machine ([]).
        let sys_bare = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: None,
                    workspace: Some("ws-joint".into()),
                    system: true,
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert!(
            store
                .session_environments(sys_bare.session)
                .await
                .unwrap()
                .is_empty()
        );

        // System sessions must be hidden from list_sessions and search_titles (all lenses + Main).
        let listed = agents.ask(ListSessions).await.unwrap();
        assert!(listed.iter().any(|s| s.id == normal.session));
        assert!(listed.iter().any(|s| s.id == explicit.session));
        assert!(
            !listed.iter().any(|s| s.id == sys_proj.session),
            "system session must be hidden from list_sessions"
        );
        assert!(
            !listed.iter().any(|s| s.id == sys_bare.session),
            "bare system session must be hidden from list_sessions"
        );
        let titles = store.search_titles().await.unwrap();
        assert!(!titles.iter().any(|t| t.0 == sys_proj.session));
        assert!(!titles.iter().any(|t| t.0 == sys_bare.session));
    }

    /// Regression (joint review #4): external-harness `CreateSession` must apply project and
    /// initial environments BEFORE spawning `AcpChild`, failing closed and cleaning up the DB row
    /// when environment activation pauses the session rather than leaking an unguarded child.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn external_harness_create_session_applies_envs_before_spawn_and_cleans_up_on_error() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        let (scratch, a) = agents().await;
        let store = a.store.clone();
        let acp_dir = scratch.path().join("acp");
        std::fs::create_dir_all(&acp_dir).unwrap();
        std::fs::write(
            acp_dir.join("agents.yaml"),
            "dummy-harness:\n  command: /usr/bin/true\n  plugin: false\n  mcp: false\n  skills: false\n",
        )
        .unwrap();

        let agents = Agents::spawn(a);
        // No `EnvOverlay` is installed in this unit test, so activating explicit environment
        // `"prod"` pauses the session during `inherit_approvals` -> `refuse_if_session_env_paused`
        // MUST reject before spawning `AcpChild` and clean up the created row.
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("dummy-harness".into()),
                    environments: Some(vec!["prod".into()]),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .expect_err("external-harness CreateSession must fail closed when env pauses session");
        assert!(
            err.to_string().contains("session environment is paused"),
            "unexpected error: {err}"
        );
        let listed = agents.ask(ListSessions).await.unwrap();
        assert!(
            listed.is_empty(),
            "failed external-harness CreateSession must not leak a DB row or live child: {listed:?}"
        );
        assert!(
            store.list_sessions().await.unwrap().is_empty(),
            "store must have no leaked session row after failed external-harness CreateSession"
        );
    }

    /// Regression (joint review #5): private sessions inherit project/workspace default
    /// environments, persist/update them via `StoreFor(session)` instead of `DurableStore`,
    /// and release env state via `notify_session_ended` on `close_private`.
    #[tokio::test]
    async fn private_session_initial_environments_store_for_and_cleanup() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, a) = agents().await;
        let durable = a.store.clone();
        durable
            .create_project("Alpha", &crate::store::projects::ProjectPatch::default())
            .await
            .unwrap();
        durable
            .set_project_environment("Alpha", "proj-on", true, Some("on"))
            .await
            .unwrap();
        durable
            .create_workspace(
                "ws-priv",
                "Private Space",
                &["Alpha".into()],
                None,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
        durable
            .set_workspace_environment("ws-priv", "ws-on", true, "on")
            .await
            .unwrap();

        let agents = Agents::spawn(a);
        let peer_closed = CancellationToken::new();
        let opened = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    retention: Retention::Private,
                    view: Some("view-1".into()),
                    project: Some("Alpha".into()),
                    workspace: Some("ws-priv".into()),
                    ..Default::default()
                },
                peer: Some((42, peer_closed.clone())),
            })
            .await
            .unwrap();
        assert_eq!(opened.retention, Retention::Private);

        // `StoreFor` returns the private session's store containing the resolved defaults,
        // while the durable store does not contain the private session row.
        let priv_store = agents.ask(crate::StoreFor(opened.session)).await.unwrap();
        assert_eq!(
            priv_store
                .session_environments(opened.session)
                .await
                .unwrap(),
            vec!["proj-on", "ws-on"]
        );
        assert!(
            durable.session(opened.session).await.unwrap().is_none(),
            "private session must not be written to durable store"
        );
        // Updating environments on the private store succeeds (no `session not found`).
        priv_store
            .set_session_environments(opened.session, &["proj-on".into()])
            .await
            .unwrap();
        assert_eq!(
            priv_store
                .session_environments(opened.session)
                .await
                .unwrap(),
            vec!["proj-on"]
        );
        assert_eq!(
            crate::env_hooks::session_created_lens(opened.session).as_deref(),
            Some("ws-priv")
        );

        // Leaving/closing the private tree triggers `notify_session_ended`, clearing lens & pause.
        let _ = agents
            .ask(LeaveSession {
                session: opened.session,
                lease_secret: opened.lease_secret,
                peer: 42,
            })
            .await
            .unwrap();
        assert_eq!(crate::env_hooks::session_created_lens(opened.session), None);
        assert_eq!(tools::registry::session_env_paused(opened.session), None);
    }

    mod quiet_children_tests {
        use super::*;
        use crate::peers::{Nodes, SpawnSubagentArgs, SpawnSubagentTool};
        use tools::Tool as _;

        fn dummy_op(owner: SessionId, kind: tools::Kind) -> tools::Operation {
            tools::Operation {
                id: tools::Activity::untracked(owner, kind.clone()).id(),
                owner,
                kind,
            }
        }

        async fn finish_turn(a: &mut Agents, child: SessionId, text: &str, stop_reason: &str) {
            let ct = TurnId::new();
            child_turn(a, child, ct, true);
            a.turn_text.insert((child, ct), text.to_owned());
            a.child_finished(child, ct, stop_reason).await;
        }

        async fn quiet_kid(a: &mut Agents, p: SessionId, name: &str) -> SessionId {
            let child = kid(a, p, name).await;
            a.child_delivery.entry(child).or_default().progress = false;
            child
        }

        async fn parent_inputs(a: &Agents, p: SessionId) -> Vec<PeerRecord> {
            let mut rows = a.store.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            rows.reverse();
            rows
        }

        /// 1. Three interim turn-ends of a quiet (`progress: false`) child produce
        ///    zero parent wakes/inputs.
        #[tokio::test]
        async fn interim_turn_ends_produce_zero_parent_wakes() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-1", None).await;

            // Interim 1: child has a running background job.
            let job = dummy_op(child, tools::Kind::Command("cargo test"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "started build…", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());
            assert!(a.ledger.pending_for_test(p).is_empty());
            assert!(a.ledger.is_idle(child), "child turn still handed off");

            // Interim 2: job done, child spawned a running grandchild.
            a.ledger.retire_op(job.id);
            let grand = kid(&mut a, child, "r2").await;
            let gt = TurnId::new();
            child_turn(&mut a, grand, gt, false);
            finish_turn(&mut a, child, "waiting for R2…", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());
            assert!(a.ledger.pending_for_test(p).is_empty());

            // Interim 3: grandchild done, child has a pending reminder + queued input.
            a.ledger.returned(TurnReturned {
                session: grand,
                turn: Some(gt),
            });
            a.ledger.handed_off(grand, gt);
            let reminder = dummy_op(child, tools::Kind::Reminder("r1".into()));
            a.ledger.admit_op(&reminder);
            let queued = a.ledger.admit(child, InputOrigin::Automatic, None);
            finish_turn(&mut a, child, "reminder armed, continuing soon", "end_turn").await;

            assert!(
                parent_inputs(&a, p).await.is_empty(),
                "three interim turn-ends must produce zero parent inputs"
            );
            assert!(
                a.ledger.pending_for_test(p).is_empty(),
                "three interim turn-ends must produce zero parent wakes"
            );
            let waits = a
                .store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap();
            assert_eq!(
                waits.len(),
                1,
                "child_result wait stays open until final delivery"
            );

            // Clean up pending handles.
            a.ledger.retire_op(reminder.id);
            a.ledger.release(child, queued);
        }

        /// 2. The final message produces exactly one parent input carrying the
        ///    suppressed-interim digest/count, and the digest stays <= 2 KB & UTF-8 safe.
        #[tokio::test]
        async fn final_turn_produces_one_parent_input_with_interim_digest() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-2", None).await;

            let job = dummy_op(child, tools::Kind::Command("cargo build"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "step 1: compiling", "end_turn").await;
            finish_turn(&mut a, child, "step 2: waiting for R2…", "end_turn").await;
            finish_turn(&mut a, child, "step 3: running final checks", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            // Pending work settles -> next turn end is final.
            a.ledger.retire_op(job.id);
            finish_turn(&mut a, child, "All checks green.", "end_turn").await;

            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 1, "expected exactly one parent input: {rows:?}");
            assert_eq!(a.ledger.pending_for_test(p).len(), 1);
            let body = &rows[0].text;
            assert!(body.starts_with("All checks green."), "{body}");
            assert!(body.contains("(3 interim updates suppressed)"), "{body}");
            assert!(body.contains("step 2: waiting for R2…"), "{body}");
            assert!(body.contains("step 3: running final checks"), "{body}");
            assert!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .is_empty(),
                "child_result wait cleared on final delivery"
            );

            // Multi-byte UTF-8 digest cap check (never panics or exceeds 2 KiB).
            let mut d = ChildDelivery::default();
            let huge = "𐍈日本語—…".repeat(300);
            assert!(huge.len() > INTERIM_DIGEST_MAX_BYTES);
            d.record_suppressed(&huge);
            let digest = d.format_digest();
            assert!(
                digest.len() <= INTERIM_DIGEST_MAX_BYTES,
                "len={}",
                digest.len()
            );
            assert!(digest.starts_with("(1 interim update suppressed)\n"));
            assert!(digest.ends_with('…'));
        }

        /// 3. An explicit reply-expected `send_message` from child to parent wakes the parent
        ///    even while the child still has pending work and `progress` is false.
        #[tokio::test]
        async fn reply_expected_send_message_from_child_wakes_parent() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;

            // Pending work active on child, quiet mode (`progress: false`).
            let job = dummy_op(child, tools::Kind::Command("long job"));
            a.ledger.admit_op(&job);

            let step = a
                .deliver_step(
                    Deliver {
                        from: child,
                        to: "parent".into(),
                        text: "Need a decision before continuing?".into(),
                        await_reply: true,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            let Step::Done(delivered) = step else {
                panic!("expected local delivery");
            };
            assert!(delivered.reply.is_some(), "reply waiter registered");

            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "reply-expected send_message must wake parent"
            );
            assert_eq!(rows[0].text, "Need a decision before continuing?");
            assert_eq!(a.ledger.pending_for_test(p).len(), 1);
        }

        /// 4. A child ending in error (or unexpected cancel) wakes the parent even
        ///    when pending work remains, and carries any suppressed-interim digest.
        #[tokio::test]
        async fn child_ending_in_error_wakes_parent() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;

            let job = dummy_op(child, tools::Kind::Command("long job"));
            a.ledger.admit_op(&job);

            // First turn is interim -> suppressed.
            finish_turn(&mut a, child, "compiling crate…", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            // Second turn ends in error while job is still running -> wakes parent.
            let err_turn = TurnId::new();
            child_turn(&mut a, child, err_turn, true);
            a.child_errors
                .insert((child, err_turn), "linker failed".into());
            a.turn_text
                .insert((child, err_turn), "partial output".into());
            a.child_finished(child, err_turn, "error").await;

            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 1, "error turn must wake parent");
            assert_eq!(a.ledger.pending_for_test(p).len(), 1);
            assert!(
                rows[0]
                    .text
                    .contains("[child turn ended: error — linker failed]")
            );
            assert!(rows[0].text.contains("(1 interim update suppressed)"));

            // Unexpected stop ("cancelled", not stopped_by_parent) also wakes parent.
            finish_turn(&mut a, child, "aborted", "cancelled").await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 2, "unexpected cancel must wake parent");
            assert!(rows[1].text.contains("[child turn cancelled]"));
        }

        /// 5. `progress: true` opts into delivering one parent input per child
        ///    turn end (default `false`: quiet mode), and `SpawnSubagentArgs` /
        ///    tool description document it.
        #[tokio::test]
        async fn progress_true_restores_per_turn_delivery() {
            // Schema & tool description checks.
            let schema = serde_json::to_value(schemars::schema_for!(SpawnSubagentArgs)).unwrap();
            let prop = &schema["properties"]["progress"];
            assert_eq!(prop["type"], "boolean", "{schema}");
            assert_eq!(prop["default"], false, "{schema}");
            let scratch_desc = crate::test_dir("quiet-desc");
            let desc = SpawnSubagentTool {
                data_dir: scratch_desc.path().to_path_buf(),
                nodes: Nodes::default(),
            }
            .description();
            assert!(desc.contains("progress: true"), "{desc}");
            assert!(desc.contains("interim turn ends"), "{desc}");

            // Opt-in `progress: true` delivers every turn end.
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = kid(&mut a, p, "verbose").await;
            a.child_delivery.entry(child).or_default().progress = true;

            let job = dummy_op(child, tools::Kind::Command("long job"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "step 1", "end_turn").await;
            finish_turn(&mut a, child, "step 2", "end_turn").await;
            finish_turn(&mut a, child, "step 3", "end_turn").await;
            a.ledger.retire_op(job.id);
            finish_turn(&mut a, child, "final", "end_turn").await;

            let rows = parent_inputs(&a, p).await;
            let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
            assert_eq!(texts, vec!["step 1", "step 2", "step 3", "final"]);
            assert_eq!(a.ledger.pending_for_test(p).len(), 4);

            // Also verify `SpawnChild { progress: true | false, .. }` wires the flag on the actor.
            let (_scratch2, a2) = agents_with(true).await;
            let (agents, p2) = rooted(a2).await;
            let (_, c_prog, _) = agents
                .ask(SpawnChild {
                    progress: true,
                    ..spawn(p2, "prog", "go")
                })
                .await
                .unwrap();
            let (_, c_quiet, _) = agents
                .ask(SpawnChild {
                    progress: false,
                    ..spawn(p2, "quiet", "go")
                })
                .await
                .unwrap();
            let (flag_prog, flag_quiet) = agents
                .ask(With(move |a: &mut Agents| {
                    (
                        a.child_delivery.get(&c_prog).is_some_and(|d| d.progress),
                        a.child_delivery.get(&c_quiet).is_some_and(|d| d.progress),
                    )
                }))
                .await
                .unwrap();
            assert!(flag_prog);
            assert!(!flag_quiet);
        }

        /// 6. A duplicate final text (byte-identical to the last text delivered to
        ///    that parent from that child) is delivered once and dropped on repeat.
        #[tokio::test]
        async fn duplicate_final_text_is_delivered_once() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = kid(&mut a, p, "worker").await;

            // First final delivery succeeds.
            finish_turn(&mut a, child, "All done.", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);
            assert_eq!(a.ledger.pending_for_test(p).len(), 1);

            // Second final turn with byte-identical text is dropped.
            finish_turn(&mut a, child, "All done.", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                1,
                "byte-identical final text must be delivered once"
            );
            assert_eq!(a.ledger.pending_for_test(p).len(), 1);

            // Distinct final text IS delivered.
            finish_turn(&mut a, child, "All done (v2).", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 2);

            // Explicit non-await_reply send_message followed by identical final turn-end
            // is also delivered once.
            let _ = a
                .deliver_step(
                    Deliver {
                        from: child,
                        to: "parent".into(),
                        text: "Final summary".into(),
                        await_reply: false,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            assert_eq!(parent_inputs(&a, p).await.len(), 3);
            finish_turn(&mut a, child, "Final summary", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                3,
                "final turn repeating the last send_message text must be dropped"
            );
        }

        /// B1(a): a running PTY job (`start()`), unknown session, unknown op, or
        /// op with an unknown owner must NOT suppress a child's turn end; a pipe
        /// `shell()` job (`Kind::Job`) still counts as pending and suppresses.
        #[tokio::test]
        async fn pty_and_unknown_do_not_suppress_child_turn_end() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-pty", None).await;

            // Long-lived interactive PTY (`start("npm run dev")`) does not block final delivery.
            let pty = dummy_op(child, tools::Kind::Pty(tools::JobId("j-pty".into())));
            a.ledger.admit_op(&pty);
            finish_turn(&mut a, child, "server up on :3000, done", "end_turn").await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "idle child with a running PTY must wake parent at turn end"
            );
            assert_eq!(rows[0].text, "server up on :3000, done");
            assert!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .is_empty(),
                "child_result wait cleared when PTY child finishes"
            );

            // Pipe `shell()` job (`Kind::Job`) STILL counts as pending -> suppressed.
            let pipe_job = dummy_op(child, tools::Kind::Job(tools::JobId("j-pipe".into())));
            a.ledger.admit_op(&pipe_job);
            finish_turn(&mut a, child, "running cargo test…", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                1,
                "pipe shell() job must still suppress interim turn end"
            );
            a.ledger.retire_op(pipe_job.id);
            a.child_delivery
                .entry(child)
                .or_default()
                .clear_suppressed();

            // Unknown session, unknown op, and op with an unregistered owner do NOT suppress.
            let unknown_op = dummy_op(child, tools::Kind::Command("lost"));
            a.ledger.unknown_op(unknown_op.id, child, "detached".into());
            let orphan_owner = SessionId::new();
            let orphan_op = dummy_op(orphan_owner, tools::Kind::Command("unrelated"));
            a.ledger.admit_op(&orphan_op);
            a.ledger.session_unknown(SessionUnknown {
                session: child,
                failure: "connection dropped".into(),
            });
            finish_turn(&mut a, child, "finished despite unknowns", "end_turn").await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                2,
                "unknown session/op/owner must not suppress child turn end"
            );
            assert_eq!(rows[1].text, "finished despite unknowns");
        }

        /// B1(b): when pending work settles with no further child turn, the
        /// supervisor delivers the suppressed tail plus digest as the final once.
        #[tokio::test]
        async fn pending_work_settle_flushes_suppressed_final_with_digest_once() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-settle", None).await;

            let job = dummy_op(child, tools::Kind::Command("cargo test"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "step 1: building", "end_turn").await;
            finish_turn(&mut a, child, "step 2: waiting on checks", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());
            assert_eq!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .len(),
                1
            );

            // Op settles with NO further child turn -> parent woken exactly once with digest.
            a.handle_settle(Settle::Finished { op: job.id }).await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "settling pending work must flush suppressed final once: {rows:?}"
            );
            assert_eq!(a.ledger.pending_for_test(p).len(), 1);
            assert!(
                rows[0].text.starts_with("step 2: waiting on checks"),
                "{}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("(2 interim updates suppressed)"),
                "{}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("step 1: building"),
                "{}",
                rows[0].text
            );
            assert!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .is_empty(),
                "child_result wait cleared on settle flush"
            );
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.pending_final.is_none()),
                "deliver_suppressed_candidate must consume pending_final on settle"
            );

            // Re-checking or duplicate settle never delivers a second time.
            a.handle_settle(Settle::Finished { op: job.id }).await;
            a.recheck_suppressed_for(child).await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);
        }

        /// B1(b): a descendant finishing without waking its parent, or being
        /// deleted/forgotten, flushes a suppressed ancestor once.
        #[tokio::test]
        async fn descendant_settle_and_forget_flush_suppressed_child() {
            // Case 1: grandchild finishes silently (stopped_by_parent + cancelled).
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "mid").await;
            let grand = kid(&mut a, child, "leaf").await;
            let gt = TurnId::new();
            child_turn(&mut a, grand, gt, true);

            finish_turn(&mut a, child, "waiting on leaf", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            a.stopped_by_parent.insert(grand);
            a.turn_text.insert((grand, gt), "cancelled".into());
            a.child_finished(grand, gt, "cancelled").await;

            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "descendant handoff clearing pending work must flush suppressed child"
            );
            assert!(rows[0].text.contains("waiting on leaf"), "{}", rows[0].text);
            assert!(
                rows[0].text.contains("(1 interim update suppressed)"),
                "{}",
                rows[0].text
            );

            // Case 2: descendant holding an op is deleted/forgotten via DeleteSession -> ancestor flushes.
            let (_scratch2, mut a2) = agents_with(true).await;
            let (p2, _) = in_turn(&mut a2).await;
            let mid2 = quiet_kid(&mut a2, p2, "mid2").await;
            let leaf2 = kid(&mut a2, mid2, "leaf2").await;
            let leaf_op = dummy_op(leaf2, tools::Kind::Command("leaf work"));
            a2.ledger.admit_op(&leaf_op);
            finish_turn(&mut a2, mid2, "waiting on leaf2", "end_turn").await;
            assert!(parent_inputs(&a2, p2).await.is_empty());

            let store2 = a2.store.clone();
            let agents2 = Agents::spawn(a2);
            agents2.ask(DeleteSession { session: leaf2 }).await.unwrap();

            let mut rows2 = store2.peer_records(p2, None, 20).await.unwrap();
            rows2.retain(|r| r.receipt.to == format!("session:{p2}"));
            assert_eq!(
                rows2.len(),
                1,
                "deleting/forgetting pending descendant must flush suppressed child: {rows2:?}"
            );
            assert!(
                rows2[0].text.contains("waiting on leaf2"),
                "{}",
                rows2[0].text
            );
            assert!(rows2[0].text.contains("(1 interim update suppressed)"));
        }

        /// B1(c): idle backstop flushes a suppressed turn end once after 10 minutes
        /// if no turn ran since (using explicit test time, no real sleeping).
        #[tokio::test]
        async fn idle_backstop_flushes_suppressed_turn_once() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-backstop", None).await;

            // Pending op stays stuck forever.
            let stuck = dummy_op(child, tools::Kind::Command("stuck job"));
            a.ledger.admit_op(&stuck);
            finish_turn(&mut a, child, "waiting on stuck job", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            let t0 = a
                .child_delivery
                .get(&child)
                .and_then(|d| d.pending_final.as_ref())
                .expect("suppressed candidate recorded")
                .suppressed_at;

            // Before 10 minutes: does not flush.
            a.flush_suppressed_idle_at(t0 + Duration::from_secs(599))
                .await;
            assert!(parent_inputs(&a, p).await.is_empty());

            // At 10 minutes: flushes once with digest and clears child_result wait.
            a.flush_suppressed_idle_at(t0 + SUPPRESSED_IDLE_FLUSH_AFTER)
                .await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "idle backstop must flush suppressed final at 10m"
            );
            assert!(
                rows[0].text.starts_with("waiting on stuck job"),
                "{}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("(1 interim update suppressed)"),
                "{}",
                rows[0].text
            );
            assert!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.pending_final.is_none()),
                "deliver_suppressed_candidate must consume pending_final on idle backstop"
            );

            // Later ticks do NOT flush a second time.
            a.flush_suppressed_idle_at(t0 + SUPPRESSED_IDLE_FLUSH_AFTER * 2)
                .await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);

            // While a new turn is running, the backstop must NOT flush the old
            // candidate; when the new turn completes and delivers, `pending_final`
            // is cleared.
            finish_turn(&mut a, child, "second waiting turn", "end_turn").await;
            let t1 = a
                .child_delivery
                .get(&child)
                .and_then(|d| d.pending_final.as_ref())
                .expect("second suppressed candidate recorded")
                .suppressed_at;
            let next_turn = TurnId::new();
            a.ledger.entered(TurnEntered {
                session: child,
                turn: Some(next_turn),
            });
            a.flush_suppressed_idle_at(t1 + SUPPRESSED_IDLE_FLUSH_AFTER)
                .await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                1,
                "backstop must not fire while a new turn is running"
            );
            a.ledger.retire_op(stuck.id);
            a.ledger.returned(TurnReturned {
                session: child,
                turn: Some(next_turn),
            });
            a.turn_text
                .insert((child, next_turn), "second turn delivered".into());
            a.child_finished(child, next_turn, "end_turn").await;
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.pending_final.is_none()),
                "delivering the next turn clears pending_final"
            );
            assert_eq!(parent_inputs(&a, p).await.len(), 2);
        }

        /// B2: a follow-up task sent to the same child (parent follow-up, owner
        /// message, or sibling peer message) resets dedup and digest so an
        /// identical final text ("Done.") is delivered; a grandchild result to
        /// the child does NOT clear the child's suppressed digest.
        #[tokio::test]
        async fn followup_task_with_identical_final_text_is_delivered() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            let sibling = kid(&mut a, p, "sibling").await;

            // Task 1 ends with "Done." -> delivered.
            finish_turn(&mut a, child, "Done.", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);

            // Parent sends a follow-up task via send_message -> resets dedup.
            let _ = a
                .deliver_step(
                    Deliver {
                        from: p,
                        to: format!("session:{child}"),
                        text: "Now fix the second file.".into(),
                        await_reply: false,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            // Simulate child consuming the parent follow-up before finishing Task 2.
            for (id, _) in a.ledger.pending_for_test(child) {
                a.ledger.consumed(InputConsumed {
                    session: child,
                    id,
                    turn: TurnId::new(),
                });
            }
            finish_turn(&mut a, child, "Done.", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                2,
                "follow-up task ending with identical 'Done.' must be delivered"
            );

            // Sibling peer message -> also resets dedup.
            let _ = a
                .deliver_step(
                    Deliver {
                        from: sibling,
                        to: format!("session:{child}"),
                        text: "Check lint too.".into(),
                        await_reply: false,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            for (id, _) in a.ledger.pending_for_test(child) {
                a.ledger.consumed(InputConsumed {
                    session: child,
                    id,
                    turn: TurnId::new(),
                });
            }
            finish_turn(&mut a, child, "Done.", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                3,
                "sibling peer follow-up ending with 'Done.' must be delivered"
            );

            // Owner message (InputOrigin::External) -> also resets dedup.
            a.input(
                child,
                None,
                "Run one more check.".into(),
                Vec::new(),
                None,
                InputOrigin::External,
                Delivery::Steer,
                None,
            )
            .await
            .unwrap();
            for (id, _) in a.ledger.pending_for_test(child) {
                a.ledger.consumed(InputConsumed {
                    session: child,
                    id,
                    turn: TurnId::new(),
                });
            }
            finish_turn(&mut a, child, "Done.", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                4,
                "owner message follow-up ending with 'Done.' must be delivered"
            );

            // Contrast: a grandchild's result arriving at `child` is work `child`
            // produced itself and must NOT wipe `child`'s suppressed digest.
            let grand = kid(&mut a, child, "leaf").await;
            let gt = TurnId::new();
            child_turn(&mut a, grand, gt, true);
            finish_turn(&mut a, child, "waiting on leaf", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 4);

            // Grandchild finishes and delivers its result to `child`.
            a.turn_text.insert((grand, gt), "leaf result".into());
            a.child_finished(grand, gt, "end_turn").await;
            for (id, _) in a.ledger.pending_for_test(child) {
                a.ledger.consumed(InputConsumed {
                    session: child,
                    id,
                    turn: TurnId::new(),
                });
            }
            finish_turn(&mut a, child, "Synthesized final.", "end_turn").await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 5);
            assert!(
                rows[4].text.contains("(1 interim update suppressed)"),
                "grandchild result must preserve child's interim digest: {}",
                rows[4].text
            );
        }

        /// N1: an idle ACP child whose last turn already ended (suppressed while
        /// keeping its `child_result` wait row open) is NOT treated as mid-turn
        /// on boot respawn; a genuinely mid-turn ACP child still is.
        #[cfg(not(target_os = "ios"))]
        #[tokio::test]
        async fn idle_suppressed_acp_child_not_respawned_on_boot() {
            let scratch = crate::test_dir("quiet-n1-boot");
            let dir = scratch.path().to_path_buf();
            let mut b = agents_on(dir.clone(), Some("b"), true).await;
            let store = b.store.clone();
            acp::save(
                &b.rt.data_dir,
                &serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n")
                    .unwrap(),
            )
            .unwrap();
            let parent = SessionId::new();
            store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();

            // Child 1: ACP child whose Turn 1 finished ("end_turn", journal closed,
            // `last_stop` set), but `child_result` wait row stayed open (suppressed).
            let suppressed_idle = SessionId::new();
            store
                .create_session(
                    suppressed_idle,
                    "omp",
                    Some(parent),
                    Some("suppressed-idle"),
                    None,
                )
                .await
                .unwrap();
            store
                .set_acp(suppressed_idle, "omp", Some(&dir), &[])
                .await
                .unwrap();
            store
                .acp_turn_open(suppressed_idle, &serde_json::json!({"source": "input"}))
                .await
                .unwrap();
            store
                .append(
                    suppressed_idle,
                    &genai::chat::ChatMessage::assistant("interim"),
                )
                .await
                .unwrap();
            assert!(
                store
                    .acp_turn_close(suppressed_idle, "end_turn")
                    .await
                    .unwrap()
            );
            child_waits::child_spawned(&mut b, parent, suppressed_idle, "call-sup", Some("omp"))
                .await;

            // Child 2: ACP child genuinely mid-turn (open journal turn + wait row).
            let mid_turn = SessionId::new();
            store
                .create_session(mid_turn, "omp", Some(parent), Some("mid-turn"), None)
                .await
                .unwrap();
            store
                .set_acp(mid_turn, "omp", Some(&dir), &[])
                .await
                .unwrap();
            store
                .acp_turn_open(mid_turn, &serde_json::json!({"source": "input"}))
                .await
                .unwrap();
            child_waits::child_spawned(&mut b, parent, mid_turn, "call-mid", Some("omp")).await;

            let open = b.open_here().await;
            let (acp_open, _) = b.split_acp_turns(&open).await;
            assert_eq!(acp_open, vec![(Some(parent), mid_turn)]);

            std::sync::Arc::make_mut(&mut b.cfg).durability.resume =
                crate::durability::ResumeMode::Auto;
            b.respawn_acp_children(0, acp_open).await;

            assert!(
                !b.sessions.contains_key(&suppressed_idle),
                "idle suppressed ACP child must not be respawned as mid-turn"
            );
            assert!(
                b.last_boot
                    .as_ref()
                    .is_some_and(|p| p.lost.iter().all(|(id, _)| *id != suppressed_idle)),
                "idle suppressed ACP child must not be marked child_lost"
            );
            assert!(
                b.sessions.contains_key(&mid_turn),
                "genuinely mid-turn ACP child must still be respawned"
            );
        }

        /// N2: `stop_subagent` clears per-child delivery state (suppressed
        /// count/tail, pending candidate, `last_delivered`), so reviving the
        /// child later neither appends a stale digest nor drops a fresh final.
        #[tokio::test]
        async fn stop_subagent_clears_child_delivery_state() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;

            // Deliver once ("Done."), then suppress an interim turn.
            finish_turn(&mut a, child, "Done.", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);
            let job = dummy_op(child, tools::Kind::Command("long job"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "stale interim line", "end_turn").await;
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.suppressed_count == 1
                        && d.pending_final.is_some()
                        && d.last_delivered.as_deref() == Some("Done."))
            );

            // Parent stops the child.
            a.stop_child(StopChild {
                caller: p,
                to: format!("session:{child}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
            assert!(
                !a.child_delivery.contains_key(&child),
                "stop_child must remove default quiet child's delivery entry"
            );

            // Reviving the child later with "Done." delivers cleanly with no stale digest.
            // `stop_child` unloads idle children; reload via `actor` (same path as `enqueue_peer`).
            assert!(!a.sessions.contains_key(&child));
            a.actor(child).await.unwrap();
            a.ledger.retire_op(job.id);
            finish_turn(&mut a, child, "Done.", "end_turn").await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].text, "Done.");

            // Stopping an opt-in (`progress: true`) child preserves its `progress`
            // opt-in while clearing per-task delivery state.
            let verbose = kid(&mut a, p, "verbose").await;
            a.child_delivery.entry(verbose).or_default().progress = true;
            finish_turn(&mut a, verbose, "Verbose done.", "end_turn").await;
            assert!(a.child_delivery.contains_key(&verbose));
            a.stop_child(StopChild {
                caller: p,
                to: format!("session:{verbose}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
            assert!(
                a.child_delivery.get(&verbose).is_some_and(|d| d.progress
                    && d.suppressed_count == 0
                    && d.suppressed_tail.is_empty()
                    && d.pending_final.is_none()
                    && d.last_delivered.is_none()
                    && d.new_task_tickets.is_empty()),
                "stop_child must clear verbose child's delivery state while preserving progress: true"
            );
        }

        /// Verify that stopping an idle or already-unloaded child via the real
        /// `OwnerStopSubagent` path unloads it, leaves no stale delivery state,
        /// prevents late phantom results from reaching the parent, and queues
        /// no wake/delivery to the stopped child.
        #[tokio::test]
        async fn owner_stop_of_idle_child_unloads_it_and_clears_delivery_state() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;

            // Case 1: quiet child (`progress: false`) delivers once, suppresses
            // an interim turn, goes idle, and is stopped via `owner_stop_subagent`
            // (which unloads the idle child via `unload_session_only`).
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-stop-1", None).await;

            finish_turn(&mut a, child, "Done.", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);
            let job = dummy_op(child, tools::Kind::Command("long job"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "stale interim line", "end_turn").await;
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.suppressed_count == 1
                        && d.pending_final.is_some()
                        && d.last_delivered.as_deref() == Some("Done."))
            );
            // Child is idle (no running turn) before stop.
            assert!(!a.running.contains(&child));
            assert!(!a.child_turns.contains_key(&child));

            // Stop through the real owner stop path (`OwnerStopSubagent`).
            let receipt = a
                .owner_stop_subagent(OwnerStopSubagent {
                    session: child,
                    force: false,
                    kill_jobs: true,
                })
                .await
                .unwrap();
            assert_eq!(receipt.status, StopChildStatus::AlreadyIdle);
            assert!(
                !a.sessions.contains_key(&child),
                "idle stopped child must be unloaded from live sessions"
            );

            // (c) No pending delivery / suppressed-final / child_result wait entry on parent.
            assert!(
                !a.child_delivery.contains_key(&child),
                "owner_stop_subagent must remove default quiet child's delivery entry"
            );
            assert!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .iter()
                    .all(|w| w.target != child.to_string()),
                "no child_result wait may remain for stopped child"
            );
            assert!(
                !a.undelivered
                    .get(&p)
                    .is_some_and(|v| v.iter().any(|u| u.child == child)),
                "no parent-side undelivered entry may exist for stopped child"
            );
            assert!(
                a.activity
                    .waits
                    .keys()
                    .all(|(caller, target)| *caller != child && *target != child),
                "no peer activity wait may remain for stopped child"
            );
            assert!(
                a.waits
                    .values()
                    .all(|w| w.session != child && w.to != format!("session:{child}")),
                "no reply wait may remain for stopped child"
            );

            // (a) Retiring the old op / running suppressed flush / receiving a
            // later finish_turn for the unloaded child id MUST NOT deliver to parent.
            a.ledger.retire_op(job.id);
            a.recheck_suppressed_for(child).await;
            a.flush_suppressed_idle_at(
                tokio::time::Instant::now() + SUPPRESSED_IDLE_FLUSH_AFTER * 2,
            )
            .await;
            finish_turn(&mut a, child, "late result after stop", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                1,
                "later finish/result for stopped unloaded child must NOT be delivered to parent"
            );
            assert!(
                a.turn_text.is_empty(),
                "turn_text for unloaded child must be drained"
            );

            // (b) No wake/delivery is queued to the stopped child's session.
            assert!(
                a.ledger.pending_for_test(child).is_empty(),
                "no ledger wake may be queued for stopped child"
            );
            assert!(
                !a.queued.contains_key(&child),
                "stopped child must not be in queued spawns"
            );
            let child_inbox: Vec<_> = a
                .store
                .peer_records(child, None, 20)
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.receipt.to == format!("session:{child}"))
                .collect();
            assert!(
                child_inbox.is_empty(),
                "no peer delivery may be queued to stopped child: {child_inbox:?}"
            );

            // Case 2: child goes idle and is ALREADY unloaded (`unload_session_only`)
            // before `owner_stop_subagent` runs (with suppressed interim state still held).
            let pre_unloaded = quiet_kid(&mut a, p, "worker-pre-unloaded").await;
            child_waits::child_spawned(&mut a, p, pre_unloaded, "call-stop-2", None).await;
            let job2 = dummy_op(pre_unloaded, tools::Kind::Command("long job 2"));
            a.ledger.admit_op(&job2);
            finish_turn(&mut a, pre_unloaded, "suppressed before unload", "end_turn").await;
            assert!(
                a.child_delivery
                    .get(&pre_unloaded)
                    .is_some_and(|d| d.pending_final.is_some())
            );
            assert!(a.unload_session_only(pre_unloaded).await);
            assert!(!a.sessions.contains_key(&pre_unloaded));

            let receipt2 = a
                .owner_stop_subagent(OwnerStopSubagent {
                    session: pre_unloaded,
                    force: false,
                    kill_jobs: true,
                })
                .await
                .unwrap();
            assert_eq!(receipt2.status, StopChildStatus::AlreadyIdle);
            assert!(
                !a.child_delivery.contains_key(&pre_unloaded),
                "owner_stop_subagent must remove pre-unloaded default quiet child's delivery entry"
            );
            assert!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .iter()
                    .all(|w| w.target != pre_unloaded.to_string()),
                "no child_result wait may remain for pre-unloaded stopped child"
            );
            a.ledger.retire_op(job2.id);
            a.recheck_suppressed_for(pre_unloaded).await;
            finish_turn(&mut a, pre_unloaded, "late result 2", "end_turn").await;
            assert_eq!(
                parent_inputs(&a, p).await.len(),
                1,
                "later finish/result for pre-unloaded stopped child must NOT be delivered to parent"
            );
            assert!(a.ledger.pending_for_test(pre_unloaded).is_empty());
            assert!(!a.queued.contains_key(&pre_unloaded));
            let pre_inbox: Vec<_> = a
                .store
                .peer_records(pre_unloaded, None, 20)
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.receipt.to == format!("session:{pre_unloaded}"))
                .collect();
            assert!(
                pre_inbox.is_empty(),
                "no peer delivery may be queued to pre-unloaded stopped child: {pre_inbox:?}"
            );
        }

        /// N4: reminder-only pending branch (both ledger `Kind::Reminder` op alone
        /// and persisted store reminder row alone) suppresses interim turn ends
        /// and flushes once when the reminder is cancelled/settled.
        #[tokio::test]
        async fn reminder_only_pending_branch_suppresses_and_flushes_on_cancel() {
            // Subcase A: ledger `Kind::Reminder` op alone.
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            let rem_op = dummy_op(child, tools::Kind::Reminder("r1".into()));
            a.ledger.admit_op(&rem_op);

            finish_turn(&mut a, child, "armed r1", "end_turn").await;
            assert!(
                parent_inputs(&a, p).await.is_empty(),
                "ledger reminder op alone must suppress interim turn end"
            );
            a.handle_settle(Settle::Finished { op: rem_op.id }).await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 1);
            assert!(rows[0].text.contains("armed r1"), "{}", rows[0].text);
            assert!(rows[0].text.contains("(1 interim update suppressed)"));

            // Subcase B: persisted store reminder row alone (no ledger op).
            let (_scratch2, mut a2) = agents_with(true).await;
            let (p2, _) = in_turn(&mut a2).await;
            let child2 = quiet_kid(&mut a2, p2, "worker2").await;
            a2.store
                .insert_reminder(&store::ReminderRow {
                    id: "r2".into(),
                    session: child2,
                    message: "check back".into(),
                    set_at: 1_700_000_000,
                    fires_at: 1_700_000_060,
                    seconds: 60,
                })
                .await
                .unwrap();

            finish_turn(&mut a2, child2, "waiting on persisted r2", "end_turn").await;
            assert!(
                parent_inputs(&a2, p2).await.is_empty(),
                "persisted reminder row alone must suppress interim turn end"
            );

            a2.handle_reminder_event(ReminderEvent::Cancelled {
                session: child2,
                id: "r2".into(),
            })
            .await;
            let rows2 = parent_inputs(&a2, p2).await;
            assert_eq!(
                rows2.len(),
                1,
                "cancelling persisted reminder must flush suppressed child once"
            );
            assert!(
                rows2[0].text.contains("waiting on persisted r2"),
                "{}",
                rows2[0].text
            );
            assert!(rows2[0].text.contains("(1 interim update suppressed)"));
        }

        /// N4 + B1(b): queued-input-only pending branch suppresses interim turn
        /// ends, and withdrawing/dropping the queued input with no further turn
        /// flushes the suppressed final once.
        #[tokio::test]
        async fn queued_input_only_pending_branch_suppresses_and_flushes_on_withdraw() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;

            let input_id = InputId::new();
            let ticket = a
                .ledger
                .admit(child, InputOrigin::Automatic, Some(input_id));
            finish_turn(&mut a, child, "turn done, queued input pending", "end_turn").await;
            assert!(
                parent_inputs(&a, p).await.is_empty(),
                "queued input alone must suppress interim turn end"
            );

            // Withdraw the queued input -> no further turn -> suppressed final flushes once.
            a.ledger.withdrawn(child, input_id);
            a.recheck_suppressed_for(child).await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "withdrawing queued input must flush suppressed child once"
            );
            assert!(
                rows[0].text.contains("turn done, queued input pending"),
                "{}",
                rows[0].text
            );
            assert!(rows[0].text.contains("(1 interim update suppressed)"));

            // Dropping a second queued ticket via release + recheck also flushes once.
            let _ = ticket;
            let ticket2 = a.ledger.admit(child, InputOrigin::Automatic, None);
            finish_turn(&mut a, child, "turn 2 with dropped input", "end_turn").await;
            assert_eq!(parent_inputs(&a, p).await.len(), 1);
            a.ledger.release(child, ticket2);
            a.recheck_suppressed_for(child).await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 2);
            assert!(rows[1].text.contains("turn 2 with dropped input"));
        }

        /// Round 3 Blocker #1: enqueueing a follow-up peer/external input must
        /// NOT wipe `pending_final` before a real turn actually consumes it.
        /// If intake fails (`peer_intake_failed`) or the external input is
        /// withdrawn/dropped, the suppressed final must survive and flush once
        /// pending work settles; if a real turn DOES consume the follow-up
        /// input, prior suppressed state is cleared.
        #[tokio::test]
        async fn peer_intake_failed_and_withdraw_preserve_suppressed_final() {
            // Subcase A: peer follow-up fails intake (`peer_intake_failed`).
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-r3-b1a", None).await;

            let job = dummy_op(child, tools::Kind::Command("cargo build"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "important suppressed report", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            let step = a
                .deliver_step(
                    Deliver {
                        from: p,
                        to: format!("session:{child}"),
                        text: "follow-up that fails intake".into(),
                        await_reply: false,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            let Step::Done(delivered) = step else {
                panic!("expected local delivery");
            };
            let ticket_id = a.ledger.pending_for_test(child)[0].0;
            a.peer_intake_failed(PeerIntakeFailed {
                session: child,
                id: delivered.receipt.id,
                ticket: InputTicket {
                    id: ticket_id,
                    epoch: 0,
                },
                reason: "runner mailbox closed".into(),
            })
            .await;

            a.handle_settle(Settle::Finished { op: job.id }).await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "suppressed final must survive failed peer intake and flush on settle: {rows:?}"
            );
            assert!(rows[0].text.contains("important suppressed report"));

            // Subcase B: external input is dropped/withdrawn before entering a turn.
            let (_scratch2, mut a2) = agents_with(true).await;
            let (p2, _) = in_turn(&mut a2).await;
            let child2 = quiet_kid(&mut a2, p2, "worker2").await;
            let job2 = dummy_op(child2, tools::Kind::Command("cargo test"));
            a2.ledger.admit_op(&job2);
            finish_turn(
                &mut a2,
                child2,
                "suppressed before external withdraw",
                "end_turn",
            )
            .await;
            assert!(parent_inputs(&a2, p2).await.is_empty());

            let ext_id = InputId::new();
            a2.input(
                child2,
                Some(ext_id),
                "external follow-up later withdrawn".into(),
                Vec::new(),
                None,
                InputOrigin::External,
                Delivery::NextTurn,
                None,
            )
            .await
            .unwrap();
            let ext_ticket = a2.ledger.pending_for_test(child2)[0].0;
            let store2 = a2.store.clone();
            let agents2 = Agents::spawn(a2);
            agents2
                .ask(InputDropped {
                    session: child2,
                    ticket: InputTicket {
                        id: ext_ticket,
                        epoch: 0,
                    },
                })
                .await
                .unwrap();
            agents2.ask(Settle::Finished { op: job2.id }).await.unwrap();
            let mut rows2 = store2.peer_records(p2, None, 20).await.unwrap();
            rows2.retain(|r| r.receipt.to == format!("session:{p2}"));
            assert_eq!(
                rows2.len(),
                1,
                "suppressed final must survive dropped external input and flush on settle: {rows2:?}"
            );
            assert!(
                rows2[0]
                    .text
                    .contains("suppressed before external withdraw")
            );

            // Subcase C: when a follow-up peer input IS consumed into a real
            // turn (`InputConsumed`), prior suppressed digest is cleared.
            let (_scratch3, mut a3) = agents_with(true).await;
            let (p3, _) = in_turn(&mut a3).await;
            let child3 = quiet_kid(&mut a3, p3, "worker3").await;
            let job3 = dummy_op(child3, tools::Kind::Command("cargo clippy"));
            a3.ledger.admit_op(&job3);
            finish_turn(&mut a3, child3, "old task interim", "end_turn").await;
            assert!(parent_inputs(&a3, p3).await.is_empty());

            let _ = a3
                .deliver_step(
                    Deliver {
                        from: p3,
                        to: format!("session:{child3}"),
                        text: "start a brand new task".into(),
                        await_reply: false,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            let follow_ticket = a3.ledger.pending_for_test(child3)[0].0;
            a3.ledger.retire_op(job3.id);
            let store3 = a3.store.clone();
            let agents3 = Agents::spawn(a3);
            let t_new = TurnId::new();
            agents3
                .ask(TurnEntered {
                    session: child3,
                    turn: Some(t_new),
                })
                .await
                .unwrap();
            agents3
                .ask(InputConsumed {
                    session: child3,
                    id: follow_ticket,
                    turn: t_new,
                })
                .await
                .unwrap();
            agents3
                .ask(PeerTurnFinished {
                    session: child3,
                    turn: t_new,
                    scope: None,
                    text: "new task final".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents3
                .ask(TurnReturned {
                    session: child3,
                    turn: Some(t_new),
                })
                .await
                .unwrap();
            agents3
                .ask(AgentEvent::TurnFinished {
                    session: child3,
                    turn: t_new,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let mut rows3 = store3.peer_records(p3, None, 20).await.unwrap();
            rows3.retain(|r| r.receipt.to == format!("session:{p3}"));
            assert_eq!(rows3.len(), 1);
            assert_eq!(
                rows3[0].text, "new task final",
                "consuming a new-task follow-up must clear prior task's suppressed digest"
            );
        }

        /// Round 3 Blocker #2: ACP `continue_turn` emits real `TurnEntered(Some)` +
        /// `TurnStarted` (`turn_began`) and finishes with `HARNESS_CONTINUED`
        /// (which returns early in `child_finished` without delivering).
        /// `pending_final` must survive and flush when pending work settles.
        #[cfg(not(target_os = "ios"))]
        #[tokio::test]
        async fn acp_harness_continued_preserves_suppressed_final() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-r3-b2", None).await;

            let job = dummy_op(child, tools::Kind::Command("cargo build"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "suppressed before continuation", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            let store = a.store.clone();
            let agents = Agents::spawn(a);
            let cont_turn = TurnId::new();
            agents
                .ask(TurnEntered {
                    session: child,
                    turn: Some(cont_turn),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnStarted {
                    session: child,
                    turn: cont_turn,
                    text: "<runtime>harness still working after its turn ended</runtime>".into(),
                    model: "omp".into(),
                    turn_seq: 0,
                    channel: None,
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn: cont_turn,
                    stop_reason: crate::acp_child::HARNESS_CONTINUED.into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            agents
                .ask(TurnReturned {
                    session: child,
                    turn: Some(cont_turn),
                })
                .await
                .unwrap();

            // Pending job settles -> parent MUST receive the suppressed final once.
            agents.ask(Settle::Finished { op: job.id }).await.unwrap();
            let mut rows = store.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            assert_eq!(
                rows.len(),
                1,
                "HARNESS_CONTINUED must not wipe pending_final without delivering: {rows:?}"
            );
            assert!(
                rows[0].text.contains("suppressed before continuation"),
                "{}",
                rows[0].text
            );
        }

        /// Round 3 Blocker #3: engine restart while a `SuppressedCandidate` is
        /// held reconciles the idle child's open `child_result` wait by
        /// delivering its last final from the transcript exactly once, closes
        /// the `child_result` wait, settles any untimed `peer_state` wait via
        /// N1's `last_stop` filter in `rebuild_peer_waits`, and leaves idle
        /// children with a persisted reminder alone.
        #[cfg(not(target_os = "ios"))]
        #[tokio::test]
        async fn restart_reconciles_suppressed_child_and_closes_wait() {
            let scratch = crate::test_dir("quiet-r3-b3-restart");
            let dir = scratch.path().to_path_buf();
            let mut a1 = agents_on(dir.clone(), Some("b"), true).await;
            let (p, _) = in_turn(&mut a1).await;
            let child = quiet_kid(&mut a1, p, "worker").await;
            child_waits::child_spawned(&mut a1, p, child, "call-r3-b3", None).await;

            // Also add an untimed `peer_state` wait on `child` so we verify
            // `rebuild_peer_waits` mirrors N1's `last_stop` filter and does
            // not strand it across restart.
            a1.store
                .wait_put(&tools::WaitRow {
                    session: p,
                    tool_call_id: "wait-peer-r3-b3".into(),
                    kind: tools::WaitKind::PeerState,
                    target: child.to_string(),
                    deadline: None,
                    payload: serde_json::json!({
                        "until": ["done"],
                        "name": "worker",
                        "since_ms": Utc::now().timestamp_millis(),
                    }),
                })
                .await
                .unwrap();

            // Child suppresses Turn 1 on an in-memory Command op (not in `jobs` table),
            // persisting its final assistant message + `turn_finished` + `last_stop`.
            let op = dummy_op(child, tools::Kind::Command("in-memory wait"));
            a1.ledger.admit_op(&op);
            let t1 = TurnId::new();
            a1.store
                .append_final(
                    child,
                    t1,
                    &genai::chat::ChatMessage::assistant("final findings before restart"),
                    None,
                    "end_turn",
                )
                .await
                .unwrap();
            child_turn(&mut a1, child, t1, true);
            a1.turn_text
                .insert((child, t1), "final findings before restart".into());
            a1.child_finished(child, t1, "end_turn").await;
            assert!(parent_inputs(&a1, p).await.is_empty());
            assert_eq!(
                a1.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .len(),
                1
            );

            // Second idle child with a persisted reminder row -> must NOT be
            // prematurely delivered on boot; its reminder will wake it.
            let rem_child = kid(&mut a1, p, "rem-worker").await;
            child_waits::child_spawned(&mut a1, p, rem_child, "call-r3-b3-rem", None).await;
            let tr = TurnId::new();
            a1.store
                .append_final(
                    rem_child,
                    tr,
                    &genai::chat::ChatMessage::assistant("waiting on persisted reminder"),
                    None,
                    "end_turn",
                )
                .await
                .unwrap();
            a1.store
                .insert_reminder(&store::ReminderRow {
                    id: "r-boot".into(),
                    session: rem_child,
                    message: "resume work".into(),
                    set_at: 1_700_000_000,
                    fires_at: 1_700_000_060,
                    seconds: 60,
                })
                .await
                .unwrap();
            drop(a1);

            // Simulate engine restart #1 on the same data_dir / SQLite store.
            let a2 = agents_on(dir.clone(), Some("b"), true).await;
            let store2 = a2.store.clone();
            let agents2 = Agents::spawn(a2);
            agents2.ask(ActivityRegistered).await.unwrap();

            let mut rows = store2.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            let waits = store2.child_waits(crate::store::Scope::Here).await.unwrap();
            assert_eq!(
                rows.len(),
                1,
                "after restart, idle suppressed child must deliver once to parent; rows={rows:?}, waits={waits:?}"
            );
            assert!(
                rows[0].text.contains("final findings before restart"),
                "{}",
                rows[0].text
            );
            assert!(
                waits.iter().all(|w| w.target != child.to_string()),
                "reconciled child's child_result wait must be closed: {waits:?}"
            );
            assert!(
                waits.iter().any(|w| w.target == rem_child.to_string()),
                "child with persisted reminder must keep its child_result wait: {waits:?}"
            );
            let peer_waits = store2
                .peer_state_waits(crate::store::Scope::Here)
                .await
                .unwrap();
            assert!(
                peer_waits.is_empty(),
                "untimed peer_state wait on idle suppressed child must be settled by rebuild_peer_waits: {peer_waits:?}"
            );
            drop(agents2);

            // Simulate engine restart #2 on the same store -> still delivered
            // exactly once (idempotent).
            let a3 = agents_on(dir.clone(), Some("b"), true).await;
            let store3 = a3.store.clone();
            let agents3 = Agents::spawn(a3);
            agents3.ask(ActivityRegistered).await.unwrap();

            let mut rows3 = store3.peer_records(p, None, 20).await.unwrap();
            rows3.retain(|r| r.receipt.to == format!("session:{p}"));
            assert_eq!(
                rows3.len(),
                1,
                "second restart must not deliver a duplicate: {rows3:?}"
            );
        }

        /// R2: racing idle backstop flush with Settle recheck (both orders)
        /// delivers the suppressed final at most once.
        #[tokio::test]
        async fn idle_flush_and_settle_race_delivers_once() {
            // Order A: idle flush first, then Settle.
            let (_scratch1, mut a1) = agents_with(true).await;
            let (p1, _) = in_turn(&mut a1).await;
            let c1 = quiet_kid(&mut a1, p1, "w1").await;
            let job1 = dummy_op(c1, tools::Kind::Command("job1"));
            a1.ledger.admit_op(&job1);
            finish_turn(&mut a1, c1, "race report A", "end_turn").await;
            let t0 = a1.child_delivery[&c1]
                .pending_final
                .as_ref()
                .unwrap()
                .suppressed_at;
            a1.flush_suppressed_idle_at(t0 + SUPPRESSED_IDLE_FLUSH_AFTER)
                .await;
            a1.handle_settle(Settle::Finished { op: job1.id }).await;
            assert_eq!(parent_inputs(&a1, p1).await.len(), 1);

            // Order B: Settle first, then idle flush.
            let (_scratch2, mut a2) = agents_with(true).await;
            let (p2, _) = in_turn(&mut a2).await;
            let c2 = quiet_kid(&mut a2, p2, "w2").await;
            let job2 = dummy_op(c2, tools::Kind::Command("job2"));
            a2.ledger.admit_op(&job2);
            finish_turn(&mut a2, c2, "race report B", "end_turn").await;
            let t1 = a2.child_delivery[&c2]
                .pending_final
                .as_ref()
                .unwrap()
                .suppressed_at;
            a2.handle_settle(Settle::Finished { op: job2.id }).await;
            a2.flush_suppressed_idle_at(t1 + SUPPRESSED_IDLE_FLUSH_AFTER)
                .await;
            assert_eq!(parent_inputs(&a2, p2).await.len(), 1);
        }

        /// R3: when Turn 1 is suppressed with multi-line findings and Turn 2
        /// starts (via reminder / non-external wake) and errors with empty text,
        /// the parent receives the error PLUS the full suppressed Turn 1 text
        /// (not just the 2-line digest tail).
        #[tokio::test]
        async fn new_turn_error_carries_earlier_suppressed_full_text() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;

            let rem = dummy_op(child, tools::Kind::Reminder("r1".into()));
            a.ledger.admit_op(&rem);
            finish_turn(
                &mut a,
                child,
                "LINE1: critical root cause\nLINE2: detailed fix\nLINE3: waiting on reminder",
                "end_turn",
            )
            .await;
            assert!(parent_inputs(&a, p).await.is_empty());

            // Reminder settles -> Turn 2 enters via real TurnEntered -> errors with empty text.
            a.ledger.retire_op(rem.id);
            let store = a.store.clone();
            let agents = Agents::spawn(a);
            let t2 = TurnId::new();
            agents
                .ask(TurnEntered {
                    session: child,
                    turn: Some(t2),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::Error {
                    session: child,
                    turn: Some(t2),
                    message: "provider 503".into(),
                })
                .await
                .unwrap();
            agents
                .ask(PeerTurnFinished {
                    session: child,
                    turn: t2,
                    scope: None,
                    text: String::new(),
                    stop_reason: "error".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(TurnReturned {
                    session: child,
                    turn: Some(t2),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn: t2,
                    stop_reason: "error".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let mut rows = store.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            assert_eq!(rows.len(), 1, "parent must be woken on Turn 2 error");
            assert!(
                rows[0].text.contains("provider 503"),
                "error reason missing: {}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("LINE1: critical root cause"),
                "earlier suppressed full text must be carried on Turn 2 error; delivered:\n{}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("LINE3: waiting on reminder"),
                "{}",
                rows[0].text
            );
        }

        /// Item 6: empty `hand_off` text with a suppressed digest emits no
        /// leading `"\n\n"`, and missing `turn_text` clears suppressed state.
        #[tokio::test]
        async fn hand_off_empty_text_no_leading_blank_and_missing_text_clears_suppressed() {
            // Empty text with suppressed digest -> no leading "\n\n".
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            let job = dummy_op(child, tools::Kind::Command("build"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "interim line", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            a.ledger.retire_op(job.id);
            finish_turn(&mut a, child, "", "end_turn").await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(rows.len(), 1);
            assert!(
                !rows[0].text.starts_with("\n\n"),
                "empty hand_off text must not prepend blank lines: {:?}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("[child turn ended with no reply]"),
                "{:?}",
                rows[0].text
            );
            assert!(
                rows[0].text.contains("(1 interim update suppressed)"),
                "{:?}",
                rows[0].text
            );

            // Missing `turn_text` -> clears suppressed state and pending_final.
            let job2 = dummy_op(child, tools::Kind::Command("build2"));
            a.ledger.admit_op(&job2);
            finish_turn(&mut a, child, "interim before missing", "end_turn").await;
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.suppressed_count == 1 && d.pending_final.is_some())
            );
            let t_missing = TurnId::new();
            child_turn(&mut a, child, t_missing, true);
            a.child_finished(child, t_missing, "end_turn").await;
            assert!(
                a.child_delivery
                    .get(&child)
                    .is_some_and(|d| d.suppressed_count == 0 && d.pending_final.is_none()),
                "missing turn_text must clear suppressed state"
            );
        }

        /// Default spawn with NO `progress` argument (deserialised from JSON
        /// without the key, through the real `SpawnChild` path) defaults to
        /// quiet mode (`progress: false`): interim turn-ends while pending
        /// work remains are suppressed and summarised on the final delivery.
        #[tokio::test]
        async fn quiet_children_default_spawn_suppresses_interim_turn_ends() {
            let args: SpawnSubagentArgs = serde_json::from_value(serde_json::json!({
                "task": "run checks",
                "name": "worker",
            }))
            .unwrap();
            assert!(
                !args.progress,
                "SpawnSubagentArgs.progress must default to false (quiet mode)"
            );

            let (_scratch, a) = agents_with(true).await;
            let store = a.store.clone();
            let (agents, p) = rooted(a).await;
            let (_, child, _) = agents
                .ask(SpawnChild {
                    parent: p,
                    name: args.name,
                    task: args.task,
                    agent: args.agent,
                    cwd: args.cwd,
                    model: args.model,
                    effort: args.effort,
                    cap: None,
                    skills: args.skills,
                    call_id: "call-default-progress".into(),
                    progress: args.progress,
                })
                .await
                .unwrap();

            // Consume the initial spawn brief ticket and admit a pending
            // background op on `child` so `has_pending_work` is driven solely
            // by the background job.
            let job = dummy_op(child, tools::Kind::Command("cargo test"));
            let job_id = job.id;
            agents
                .ask(With(move |a: &mut Agents| {
                    for (id, _) in a.ledger.pending_for_test(child) {
                        a.ledger.consumed(InputConsumed {
                            session: child,
                            id,
                            turn: TurnId::new(),
                        });
                    }
                    a.ledger.admit_op(&job);
                }))
                .await
                .unwrap();

            // Complete two interim turns while the background job is still running.
            for text in ["interim 1: compiling", "interim 2: running tests"] {
                let t = TurnId::new();
                agents
                    .ask(TurnEntered {
                        session: child,
                        turn: Some(t),
                    })
                    .await
                    .unwrap();
                agents
                    .ask(PeerTurnFinished {
                        session: child,
                        turn: t,
                        scope: None,
                        text: text.into(),
                        stop_reason: "end_turn".into(),
                        tools: Vec::new(),
                    })
                    .await
                    .unwrap();
                agents
                    .ask(TurnReturned {
                        session: child,
                        turn: Some(t),
                    })
                    .await
                    .unwrap();
                agents
                    .ask(AgentEvent::TurnFinished {
                        session: child,
                        turn: t,
                        stop_reason: "end_turn".into(),
                        usage: crate::Usage::default(),
                        context: 0,
                    })
                    .await
                    .unwrap();
            }

            let mut rows = store.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            assert!(
                rows.is_empty(),
                "default spawn without progress key must suppress interim turn-ends: {rows:?}"
            );

            // Retire the background job and complete the final turn -> one parent
            // delivery carrying the suppressed-interim digest.
            agents
                .ask(With(move |a: &mut Agents| {
                    a.ledger.retire_op(job_id);
                }))
                .await
                .unwrap();
            let t_final = TurnId::new();
            agents
                .ask(TurnEntered {
                    session: child,
                    turn: Some(t_final),
                })
                .await
                .unwrap();
            agents
                .ask(PeerTurnFinished {
                    session: child,
                    turn: t_final,
                    scope: None,
                    text: "all green".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(TurnReturned {
                    session: child,
                    turn: Some(t_final),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn: t_final,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let mut rows = store.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            assert_eq!(rows.len(), 1, "expected single final delivery: {rows:?}");
            assert!(rows[0].text.starts_with("all green"), "{}", rows[0].text);
            assert!(
                rows[0].text.contains("(2 interim updates suppressed)"),
                "{}",
                rows[0].text
            );
        }

        /// Boot reconciliation skips an idle suppressed child with a persisted
        /// reminder, restoring its `SuppressedCandidate` and idle backstop so
        /// cancelling that reminder after restart still wakes the parent.
        #[cfg(not(target_os = "ios"))]
        #[tokio::test]
        async fn probe_r3_boot_skipped_reminder_cancelled_strands_parent() {
            let scratch = crate::test_dir("quiet-probe-r3-boot-rem-cancel");
            let dir = scratch.path().to_path_buf();
            let mut a1 = agents_on(dir.clone(), Some("b"), true).await;
            let (p, _) = in_turn(&mut a1).await;
            let child = quiet_kid(&mut a1, p, "rem-worker").await;
            child_waits::child_spawned(&mut a1, p, child, "call-probe-rem", None).await;

            let t1 = TurnId::new();
            a1.store
                .append_final(
                    child,
                    t1,
                    &genai::chat::ChatMessage::assistant("suppressed findings before reminder"),
                    None,
                    "end_turn",
                )
                .await
                .unwrap();
            a1.store
                .insert_reminder(&store::ReminderRow {
                    id: "r-boot-cancel".into(),
                    session: child,
                    message: "check later".into(),
                    set_at: 1_700_000_000,
                    fires_at: 1_700_000_060,
                    seconds: 60,
                })
                .await
                .unwrap();
            drop(a1);

            // Restart: boot reconcile skips `child` because of the persisted reminder.
            let a2 = agents_on(dir.clone(), Some("b"), true).await;
            let store2 = a2.store.clone();
            let agents2 = Agents::spawn(a2);
            agents2.ask(ActivityRegistered).await.unwrap();
            assert_eq!(
                store2
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .len(),
                1
            );

            // Reminder is cancelled after restart -> no turn will run on `child`.
            // Liveness rule: parent MUST receive the suppressed final and wait MUST close.
            agents2
                .ask(ReminderEvent::Cancelled {
                    session: child,
                    id: "r-boot-cancel".into(),
                })
                .await
                .unwrap();

            let mut rows = store2.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            let waits = store2.child_waits(crate::store::Scope::Here).await.unwrap();
            assert_eq!(
                rows.len(),
                1,
                "cancelling a boot-rearmed reminder on an idle suppressed child must wake parent; rows={rows:?}, waits={waits:?}"
            );
            assert!(waits.is_empty(), "child_result wait must close: {waits:?}");
        }

        /// Follow-up task (`send_message`) to a previously delivered child
        /// persists a `child_result` wait when suppressed on pending work so
        /// boot reconciliation delivers it after a restart.
        #[cfg(not(target_os = "ios"))]
        #[tokio::test]
        async fn probe_r3_followup_suppressed_restart_strands_parent() {
            let scratch = crate::test_dir("quiet-probe-r3-followup-restart");
            let dir = scratch.path().to_path_buf();
            let mut a1 = agents_on(dir.clone(), Some("b"), true).await;
            let (p, _) = in_turn(&mut a1).await;
            let child = quiet_kid(&mut a1, p, "worker").await;
            child_waits::child_spawned(&mut a1, p, child, "call-probe-fu", None).await;

            // Turn 1 delivers normally -> clears `child_result` wait.
            let t1 = TurnId::new();
            a1.store
                .append_final(
                    child,
                    t1,
                    &genai::chat::ChatMessage::assistant("task 1 done"),
                    None,
                    "end_turn",
                )
                .await
                .unwrap();
            child_turn(&mut a1, child, t1, true);
            a1.turn_text.insert((child, t1), "task 1 done".into());
            a1.child_finished(child, t1, "end_turn").await;
            assert_eq!(parent_inputs(&a1, p).await.len(), 1);
            assert!(
                a1.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .is_empty()
            );

            // Parent sends follow-up task -> Turn 2 suppressed on in-memory op.
            let _ = a1
                .deliver_step(
                    Deliver {
                        from: p,
                        to: format!("session:{child}"),
                        text: "now do task 2".into(),
                        await_reply: false,
                        reply_to: None,
                        request_id: None,
                        admitted: CancellationToken::new(),
                    },
                    None,
                )
                .await
                .unwrap();
            for (id, _) in a1.ledger.pending_for_test(child) {
                a1.ledger.consumed(InputConsumed {
                    session: child,
                    id,
                    turn: TurnId::new(),
                });
            }
            let op = dummy_op(child, tools::Kind::Command("in-memory task2 op"));
            a1.ledger.admit_op(&op);
            let t2 = TurnId::new();
            a1.store
                .append_final(
                    child,
                    t2,
                    &genai::chat::ChatMessage::assistant("task 2 suppressed findings"),
                    None,
                    "end_turn",
                )
                .await
                .unwrap();
            child_turn(&mut a1, child, t2, true);
            a1.turn_text
                .insert((child, t2), "task 2 suppressed findings".into());
            a1.child_finished(child, t2, "end_turn").await;
            assert_eq!(parent_inputs(&a1, p).await.len(), 1);
            drop(a1);

            // Restart -> Turn 2's suppressed final MUST be reconciled to parent.
            let a2 = agents_on(dir.clone(), Some("b"), true).await;
            let store2 = a2.store.clone();
            let agents2 = Agents::spawn(a2);
            agents2.ask(ActivityRegistered).await.unwrap();

            let mut rows = store2.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            assert_eq!(
                rows.len(),
                2,
                "follow-up suppressed final lost across restart (no child_waits row): {rows:?}"
            );
        }

        /// Boot reconciliation must count active `wait_peer` waits in
        /// `self.activity.waits` as pending work so a child waiting on a
        /// sibling with an open turn is not delivered early on boot.
        #[cfg(not(target_os = "ios"))]
        #[tokio::test]
        async fn probe_r3_boot_reconcile_early_delivery_with_active_wait_peer() {
            let scratch = crate::test_dir("quiet-probe-r3-wait-peer-early");
            let dir = scratch.path().to_path_buf();
            let mut a1 = agents_on(dir.clone(), Some("b"), true).await;
            let (p, _) = in_turn(&mut a1).await;
            let worker_a = quiet_kid(&mut a1, p, "worker-a").await;
            let worker_b = quiet_kid(&mut a1, p, "worker-b").await;
            child_waits::child_spawned(&mut a1, p, worker_a, "call-wa", None).await;
            child_waits::child_spawned(&mut a1, p, worker_b, "call-wb", None).await;

            // worker_b has an open turn (still running at crash).
            let tb = TurnId::new();
            a1.store
                .step(
                    worker_b,
                    tb,
                    crate::durability::StepKind::InputAccepted,
                    None,
                    &serde_json::json!({"source": "user"}),
                )
                .await
                .unwrap();

            // worker_a finished Turn 1 (suppressed) while waiting on worker_b via wait_peer.
            let ta = TurnId::new();
            a1.store
                .append_final(
                    worker_a,
                    ta,
                    &genai::chat::ChatMessage::assistant("interim: waiting on worker-b"),
                    None,
                    "end_turn",
                )
                .await
                .unwrap();
            a1.store
                .wait_put(&tools::WaitRow {
                    session: worker_a,
                    tool_call_id: "wait-peer-a-on-b".into(),
                    kind: tools::WaitKind::PeerState,
                    target: worker_b.to_string(),
                    deadline: None,
                    payload: serde_json::json!({
                        "until": ["done"],
                        "name": "worker-b",
                        "since_ms": Utc::now().timestamp_millis(),
                    }),
                })
                .await
                .unwrap();
            drop(a1);

            // Restart: rebuild_peer_waits keeps (worker_a, worker_b) active because worker_b
            // has an open turn; reconcile_suppressed_child_waits must NOT deliver worker_a early.
            let a2 = agents_on(dir.clone(), Some("b"), true).await;
            let store2 = a2.store.clone();
            let agents2 = Agents::spawn(a2);
            agents2.ask(ActivityRegistered).await.unwrap();

            let mut rows = store2.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            let waits = store2.child_waits(crate::store::Scope::Here).await.unwrap();
            assert!(
                rows.is_empty(),
                "worker_a has an active re-armed wait_peer on worker_b and must NOT deliver early on boot: {rows:?}"
            );
            assert!(
                waits.iter().any(|w| w.target == worker_a.to_string()),
                "worker_a's child_result wait must stay open while wait_peer is active: {waits:?}"
            );
        }

        /// Actor unloaded between enqueue and `InputConsumed` must release its
        /// orphaned pending ticket (and stale busy state) so immediate settle
        /// flush (`recheck_suppressed_for`) delivers the suppressed final.
        #[tokio::test]
        async fn probe_r3_unload_between_enqueue_and_consume_blocks_settle_flush() {
            let (_scratch, mut a) = agents_with(true).await;
            let (p, _) = in_turn(&mut a).await;
            let child = quiet_kid(&mut a, p, "worker").await;
            child_waits::child_spawned(&mut a, p, child, "call-probe-unload", None).await;

            let job = dummy_op(child, tools::Kind::Command("cargo build"));
            a.ledger.admit_op(&job);
            finish_turn(&mut a, child, "suppressed before unload", "end_turn").await;
            assert!(parent_inputs(&a, p).await.is_empty());

            // Enqueue external follow-up (admits pending ticket + inserts new_task_tickets).
            let ext_id = InputId::new();
            a.input(
                child,
                Some(ext_id),
                "follow-up before actor unload".into(),
                Vec::new(),
                None,
                InputOrigin::External,
                Delivery::NextTurn,
                None,
            )
            .await
            .unwrap();
            assert_eq!(a.ledger.pending_for_test(child).len(), 1);

            // Actor is unloaded before InputConsumed / InputDropped arrives.
            assert!(a.unload_session(child).await);

            // Pending job settles -> parent MUST receive suppressed final immediately on settle!
            a.handle_settle(Settle::Finished { op: job.id }).await;
            let rows = parent_inputs(&a, p).await;
            assert_eq!(
                rows.len(),
                1,
                "unloaded actor's orphaned pending ticket must not block settle flush: {rows:?}"
            );
        }
    }

    #[tokio::test]
    async fn limit_gate_enforces_spawn_child_and_tracks_live_children() {
        struct CapTwoGate {
            seen_live: parking_lot::Mutex<Vec<usize>>,
            recorded: parking_lot::Mutex<Vec<SessionId>>,
        }
        #[async_trait::async_trait]
        impl AgentLimitGate for CapTwoGate {
            async fn check_spawn(
                &self,
                _parent: SessionId,
                lineage: &[SessionId],
                live_children: &[LiveChildInfo],
            ) -> LimitDecision {
                assert!(!lineage.is_empty());
                self.seen_live.lock().push(live_children.len());
                if live_children.len() >= 2 {
                    LimitDecision::Refuse(format!(
                        "limit: max_live_children 2 reached ({} live)",
                        live_children.len()
                    ))
                } else {
                    LimitDecision::Allow
                }
            }

            fn record_spawned_child(&self, _lineage: &[SessionId], child: SessionId) {
                self.recorded.lock().push(child);
            }

            async fn check_model_call(
                &self,
                _session: SessionId,
                _lineage: &[SessionId],
            ) -> LimitDecision {
                LimitDecision::Allow
            }
        }

        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let gate = Arc::new(CapTwoGate {
            seen_live: parking_lot::Mutex::new(Vec::new()),
            recorded: parking_lot::Mutex::new(Vec::new()),
        });
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();

        let parent = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        let spawn_req = |name: &str, call_id: &str| SpawnChild {
            parent,
            name: Some(name.into()),
            task: "work".into(),
            agent: None,
            cwd: None,
            model: None,
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: call_id.into(),
            progress: true,
        };

        let (_, c1, _) = agents.ask(spawn_req("c1", "call-1")).await.unwrap();
        let (_, c2, _) = agents.ask(spawn_req("c2", "call-2")).await.unwrap();
        let err = agents
            .ask(spawn_req("c3", "call-3"))
            .await
            .expect_err("3rd live child must be refused by limit gate");
        assert!(err.to_string().contains("max_live_children 2"), "{err}");
        assert_eq!(*gate.seen_live.lock(), vec![0, 1, 2]);
        assert_eq!(*gate.recorded.lock(), vec![c1, c2]);
        agents.kill();
    }

    struct HasSession(SessionId);

    impl Message<HasSession> for Agents {
        type Reply = bool;

        async fn handle(&mut self, m: HasSession, _: &mut Context<Self, Self::Reply>) -> bool {
            self.sessions.contains_key(&m.0)
        }
    }

    struct CapGate {
        max: usize,
        seen_live: parking_lot::Mutex<Vec<usize>>,
    }

    #[async_trait::async_trait]
    impl AgentLimitGate for CapGate {
        async fn check_spawn(
            &self,
            _parent: SessionId,
            lineage: &[SessionId],
            live_children: &[LiveChildInfo],
        ) -> LimitDecision {
            assert!(!lineage.is_empty());
            self.seen_live.lock().push(live_children.len());
            if live_children.len() >= self.max {
                LimitDecision::Refuse(format!(
                    "limit: max_live_children {} reached ({} live)",
                    self.max,
                    live_children.len()
                ))
            } else {
                LimitDecision::Allow
            }
        }

        fn record_spawned_child(&self, _lineage: &[SessionId], _child: SessionId) {}

        async fn check_model_call(
            &self,
            _session: SessionId,
            _lineage: &[SessionId],
        ) -> LimitDecision {
            LimitDecision::Allow
        }
    }

    #[tokio::test]
    async fn limit_live_children_drops_on_turn_finished_and_stop_child() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let gate = Arc::new(CapGate {
            max: 2,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();

        let parent = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        let spawn_req = |name: &str, call_id: &str| SpawnChild {
            parent,
            name: Some(name.into()),
            task: "work".into(),
            agent: None,
            cwd: None,
            model: None,
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: call_id.into(),
            progress: true,
        };

        let (_, c1, _) = agents.ask(spawn_req("c1", "call-1")).await.unwrap();
        let (_, c2, _) = agents.ask(spawn_req("c2", "call-2")).await.unwrap();
        let err = agents
            .ask(spawn_req("c3", "call-3"))
            .await
            .expect_err("3rd live child must be refused while c1 and c2 are live");
        assert!(err.to_string().contains("max_live_children 2"), "{err}");

        // Finish c1 normally (TurnFinished) while keeping its warm session in `self.sessions`.
        let t1 = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: c1,
                turn: t1,
                scope: None,
                text: "done".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: c1,
                turn: t1,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        assert!(
            agents.ask(HasSession(c1)).await.unwrap(),
            "c1 must remain loaded in self.sessions after normal TurnFinished"
        );

        // Stop c2 via StopChild + its cancelled TurnFinished while keeping its session loaded.
        agents
            .ask(StopChild {
                caller: parent,
                to: "c2".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        let t2 = TurnId::new();
        agents
            .ask(AgentEvent::TurnFinished {
                session: c2,
                turn: t2,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        assert!(
            agents.ask(HasSession(c2)).await.unwrap(),
            "c2 must remain loaded in self.sessions after StopChild"
        );

        // Both c1 and c2 are idle/stopped; next spawns must see 0 then 1 live and succeed.
        agents
            .ask(spawn_req("c3", "call-3b"))
            .await
            .expect("spawn after finishing c1 and stopping c2 must succeed");
        agents
            .ask(spawn_req("c4", "call-4"))
            .await
            .expect("second fresh spawn under cap 2 must succeed");
        assert_eq!(*gate.seen_live.lock(), vec![0, 1, 2, 0, 1]);
        agents.kill();
    }

    #[tokio::test]
    async fn limit_live_children_ignores_orphan_op_and_unknown_or_dead_child() {
        let (_scratch, mut a) = agents().await;
        let (parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let c1 = SessionId::new();
        a.session(Some(c1), Some((parent, "c1")), None, (None, None))
            .await
            .unwrap();
        assert!(a.sessions.contains_key(&c1));
        assert!(a.all_live_children(parent).await.is_empty());

        // (1) Orphan op whose owner the ledger has never seen makes `ledger.activity(c1)`
        // return `Some(...)` for every session, but must NOT count warm idle child `c1`.
        let unknown_owner = SessionId::new();
        let orphan = tools::Operation {
            id: tools::Activity::untracked(unknown_owner, tools::Kind::Command("orphan")).id(),
            owner: unknown_owner,
            kind: tools::Kind::Command("orphan"),
        };
        a.ledger.admit_op(&orphan);
        assert!(!a.ledger.knows(unknown_owner));
        assert!(
            a.ledger.activity(c1).is_some(),
            "orphan op must poison ledger.activity(c1)"
        );
        assert!(
            a.all_live_children(parent).await.is_empty(),
            "orphan op must not cause warm idle children to count as live"
        );
        a.ledger.retire_op(orphan.id);

        // (2) Child marked unknown via `session_unknown` (e.g. `AcpChild::lose`) stays sticky
        // in `ledger.activity(c1)`, but must NOT count when idle or dead.
        a.ledger.session_unknown(SessionUnknown {
            session: c1,
            failure: "c1: remote harness lost".into(),
        });
        assert!(
            a.ledger.activity(c1).is_some(),
            "session_unknown must make ledger.activity(c1) sticky"
        );
        assert!(
            a.all_live_children(parent).await.is_empty(),
            "idle child marked unknown must not count as live"
        );

        // (3) Dead actor entry left in `self.sessions` (even with stale running state) must NOT count.
        a.sessions[&c1].actor.kill().await;
        for _ in 0..50 {
            if !a.sessions[&c1].actor.is_alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(a.sessions.contains_key(&c1));
        assert!(!a.sessions[&c1].actor.is_alive());
        a.running.insert(c1);
        assert!(
            a.all_live_children(parent).await.is_empty(),
            "dead actor left in self.sessions must not count as live"
        );
    }

    #[tokio::test]
    async fn limit_live_children_ignores_stale_wait_after_restart_resume_off() {
        let scratch = crate::test_dir("limit-stale-resume-off");
        let dir = scratch.path().to_path_buf();
        let parent = SessionId::new();
        let c_off = SessionId::new();
        {
            let mut a = agents_on(dir.clone(), None, true).await;
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            a.store
                .create_session(c_off, "m", Some(parent), Some("c-off"), None)
                .await
                .unwrap();
            child_waits::child_spawned(&mut a, parent, c_off, "call-off", None).await;
            assert_eq!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .len(),
                1
            );
            a.store.close().await;
        }

        // Simulated restart with `durability.resume = Off`: boot skips resuming, leaving the wait row.
        let mut b = agents_on(dir, None, true).await;
        Arc::make_mut(&mut b.cfg).durability.resume = crate::durability::ResumeMode::Off;
        let open = b.open_here().await;
        b.resume_scan(&open).await;
        #[cfg(not(target_os = "ios"))]
        b.respawn_acp_children(0, Vec::new()).await;
        b.deliver_spared_results(&open).await;

        assert_eq!(
            b.store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap()
                .len(),
            1,
            "stale child_waits row remains persisted under resume=Off"
        );
        assert!(
            b.all_live_children(parent).await.is_empty(),
            "stale child_waits row under resume=Off must not count as a live child"
        );

        let gate = Arc::new(CapGate {
            max: 1,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        let agents = Agents::spawn(b);
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();
        agents
            .ask(SpawnChild {
                parent,
                name: Some("fresh".into()),
                task: "work".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "call-fresh".into(),
                progress: true,
            })
            .await
            .expect("spawn must succeed when only a stale resume=Off wait row exists");
        assert_eq!(*gate.seen_live.lock(), vec![0]);
        agents.kill();
    }

    #[tokio::test]
    async fn limit_live_children_ignores_stale_wait_after_restart_skipped_queued_child() {
        let scratch = crate::test_dir("limit-stale-skipped-queued");
        let dir = scratch.path().to_path_buf();
        let parent = SessionId::new();
        let c_queued = SessionId::new();
        {
            let mut a = agents_on(dir.clone(), None, true).await;
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            // Native child (agent = None) queued before starting a turn: no `open_turns` row,
            // only a `child_result` wait row.
            a.store
                .create_session(c_queued, "m", Some(parent), Some("c-queued"), None)
                .await
                .unwrap();
            child_waits::child_spawned(&mut a, parent, c_queued, "call-q", None).await;
            a.store.close().await;
        }

        // Simulated restart with `durability.resume = Auto`: `respawn_acp_child` returns
        // `Outcome::Skipped` for the native child without clearing its wait row.
        let mut b = agents_on(dir, None, true).await;
        Arc::make_mut(&mut b.cfg).durability.resume = crate::durability::ResumeMode::Auto;
        let open = b.open_here().await;
        #[cfg(not(target_os = "ios"))]
        let (acp_open, native) = b.split_acp_turns(&open).await;
        #[cfg(target_os = "ios")]
        let native = open.clone();
        b.resume_scan(&native).await;
        #[cfg(not(target_os = "ios"))]
        b.respawn_acp_children(native.len() as u32, acp_open).await;
        b.deliver_spared_results(&open).await;

        assert_eq!(
            b.store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap()
                .len(),
            1,
            "skipped queued native child leaves its wait row in store"
        );
        assert!(
            b.all_live_children(parent).await.is_empty(),
            "stale wait row of a skipped queued native child must not count as live"
        );

        let gate = Arc::new(CapGate {
            max: 1,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        let agents = Agents::spawn(b);
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();
        agents
            .ask(SpawnChild {
                parent,
                name: Some("fresh".into()),
                task: "work".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "call-fresh".into(),
                progress: true,
            })
            .await
            .expect("spawn must succeed when only a skipped queued wait row exists");
        assert_eq!(*gate.seen_live.lock(), vec![0]);
        agents.kill();
    }

    #[tokio::test]
    async fn limit_live_children_clears_and_ignores_stale_wait_after_spared_delivery() {
        use crate::store::communication::AcceptExchange;

        let scratch = crate::test_dir("limit-stale-spared");
        let dir = scratch.path().to_path_buf();
        let parent = SessionId::new();
        let c_spared = SessionId::new();
        {
            let mut a = agents_on(dir.clone(), None, true).await;
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            a.store
                .create_session(c_spared, "m", Some(parent), Some("c-spared"), None)
                .await
                .unwrap();
            child_waits::child_spawned(&mut a, parent, c_spared, "call-spared", None).await;
            let turn = TurnId::new();
            let from = format!("session:{c_spared}");
            let to = format!("session:{parent}");
            let rid = format!("result:{turn}");
            a.mirror(c_spared).await;
            let g = a.communication.0.write().route(c_spared, parent).unwrap();
            a.store
                .accept_exchange(&AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(c_spared),
                    recipient_session: Some(parent),
                    request_id: Some(&rid),
                    reply_to: None,
                    request_scope: None,
                    generation: g.revision() as i64,
                    body: "spared child result",
                })
                .await
                .unwrap();
            a.store.close().await;
        }

        // Simulated restart: `deliver_spared_results` delivers the spared result and clears the wait.
        let mut b = agents_on(dir, None, true).await;
        Arc::make_mut(&mut b.cfg).durability.resume = crate::durability::ResumeMode::Auto;
        let open = b.open_here().await;
        b.deliver_spared_results(&open).await;

        assert!(
            b.store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap()
                .is_empty(),
            "deliver_spared must clear the delivered child_result wait row"
        );
        assert!(
            b.all_live_children(parent).await.is_empty(),
            "child whose spared result was delivered must not count as live"
        );

        let gate = Arc::new(CapGate {
            max: 1,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        let agents = Agents::spawn(b);
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();
        agents
            .ask(SpawnChild {
                parent,
                name: Some("fresh".into()),
                task: "work".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "call-fresh".into(),
                progress: true,
            })
            .await
            .expect("spawn must succeed after spared child result delivery");
        assert_eq!(*gate.seen_live.lock(), vec![0]);
        agents.kill();
    }

    #[tokio::test]
    async fn reparent_child_redirects_parent_and_guards_old_parent() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let agents = Agents::spawn(a);
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let s2 = agents
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
            })
            .await
            .unwrap();

        // Wrong old_parent guard is a no-op returning Ok(false).
        let wrong = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(desk),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(!wrong);

        // Matching old_parent reparents child to s2 across store, live map, and communication policy.
        let moved = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(s1),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(moved);

        let resolved = agents
            .ask(Resolve {
                from: child,
                to: vec!["parent".into()],
            })
            .await
            .unwrap();
        assert_eq!(resolved, vec![Ok(format!("session:{s2}"))]);

        let store = agents.ask(DurableStore).await.unwrap();
        assert_eq!(
            store.session(child).await.unwrap().unwrap().parent,
            Some(s2)
        );
        let s2_kids = agents.ask(ListAgents { session: s2 }).await.unwrap();
        assert!(s2_kids.iter().any(|k| k.id == child));
        let s1_kids = agents.ask(ListAgents { session: s1 }).await.unwrap();
        assert!(!s1_kids.iter().any(|k| k.id == child));

        agents.kill();
    }

    /// B2 (and M5): when a child of an archived parallel stream `s1` finishes,
    /// its result is parked instead of consumed and dropped; when resume
    /// checkout reparents `child` from `s1` to `s2`, the full result arrives at
    /// `s2` as input exactly once (and `s1` is never resurrected).
    #[tokio::test]
    async fn archived_stream_child_result_reaches_resumed_parent_on_reparent() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let mut rx = tap(&a.rt).await;
        let agents = Agents::spawn(a);
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let s2 = agents
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
            })
            .await
            .unwrap();

        // Archive `s1` before triggering a child turn whose result lands while `s1` is archived.
        agents
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();
        assert!(
            store.session(s1).await.unwrap().unwrap().archived,
            "s1 must be archived"
        );

        // Deliver a child turn result while `s1` is archived.
        let report_body = "B2 full continuing child report payload with details";
        let ct = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        // Synchronize behind `TurnFinished` on the Agents mailbox.
        let _ = agents.ask(ListActivity).await.unwrap();

        // `s1` must not have received a peer turn for `report_body`.
        let mut s1_resurrected = false;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TurnStarted { session, text, .. }
            | AgentEvent::MessageDelivered { session, text, .. } = ev
                && session == s1
                && text.contains(report_body)
            {
                s1_resurrected = true;
            }
        }
        assert!(
            !s1_resurrected,
            "archived stream s1 must not be resurrected by continuing child result"
        );

        // Resume checkout transfers `child` from `s1` to `s2`.
        let moved = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(s1),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(moved);

        // `report_body` must arrive at `s2` as input.
        let delivered_to_s2 = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx.recv().await {
                match ev {
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. }
                        if session == s2 && text.contains(report_body) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(
            delivered_to_s2,
            "parked child result from archived s1 must arrive at resumed holder s2 as input"
        );

        // Calling ReparentChild again must not deliver a duplicate.
        let _ = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(s2),
                new_parent: s2,
            })
            .await;
        let _ = agents.ask(ListActivity).await.unwrap();
        let mut extra_deliveries = 0usize;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::MessageDelivered { session, text, .. } = ev
                && session == s2
                && text.contains(report_body)
            {
                extra_deliveries += 1;
            }
        }
        assert_eq!(
            extra_deliveries, 0,
            "child result must arrive at s2 exactly once"
        );

        agents.kill();
    }

    /// N3 (unclaimed fallback): when no task claims a child of an archived
    /// stream, `DeliverParkedChildResult` flushes its durably parked result
    /// once to the stream's owner desk (`desk`), NEVER reopening archived `s1`.
    #[tokio::test]
    async fn archived_stream_unclaimed_child_result_delivers_on_flush() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let mut rx = tap(&a.rt).await;
        let agents = Agents::spawn(a);
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
            })
            .await
            .unwrap();
        agents
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let report_body = "unclaimed child report for archived stream";
        let ct = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let _ = agents.ask(ListActivity).await.unwrap();
        assert_eq!(
            store.parked_exchanges().await.unwrap().len(),
            1,
            "child result must be durably parked before flush"
        );
        while rx.try_recv().is_ok() {}

        // Flush because no task claimed `child`: must wake `desk`, never archived `s1`.
        agents
            .ask(DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();

        let mut delivered_to_desk = false;
        let mut s1_reopened = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. },
                )) if text.contains(report_body) => {
                    if session == desk {
                        delivered_to_desk = true;
                        break;
                    }
                    if session == s1 {
                        s1_reopened = true;
                    }
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        assert!(
            !s1_reopened,
            "DeliverParkedChildResult must never reopen archived stream s1"
        );
        assert!(
            delivered_to_desk,
            "unclaimed child result on archived stream must flush to owner desk"
        );
        assert!(
            store.parked_exchanges().await.unwrap().is_empty(),
            "parked row must be claimed on flush"
        );

        // Calling DeliverParkedChildResult again must not deliver a duplicate or wake s1.
        agents
            .ask(DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();
        let _ = agents.ask(ListActivity).await.unwrap();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TurnStarted {
                session, ref text, ..
            }
            | AgentEvent::MessageDelivered {
                session, ref text, ..
            } = ev
                && text.contains(report_body)
            {
                assert_ne!(session, s1, "archived stream s1 must never receive a turn");
                if matches!(ev, AgentEvent::MessageDelivered { .. }) {
                    panic!("duplicate delivery on second DeliverParkedChildResult");
                }
            }
        }

        agents.kill();
    }

    /// N1 (restart durability): a parked child result for an archived parallel
    /// stream is stored durably in `peer_exchanges` (`parked = 1`), survives
    /// engine restart + `fail_interrupted` + `deliver_spared_results` without
    /// waking archived `s1`, and is delivered exactly once to `s2` when a new
    /// `Agents` on the same store handles `ReparentChild`.
    #[tokio::test]
    async fn archived_stream_parked_child_result_survives_restart_and_delivers_on_reparent() {
        let (scratch, mut a1) = agents_with(true).await;
        let dir = scratch.path().to_path_buf();
        let store1 = a1.store.clone();
        let (desk, _) = a1.session(None, None, None, (None, None)).await.unwrap();
        store1.set_desk(desk, Some("ops")).await.unwrap();
        store1
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let agents1 = Agents::spawn(a1);
        agents1
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents1
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let s2 = agents1
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents1
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
            })
            .await
            .unwrap();
        agents1
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let report_body = "N1 durable parked report payload surviving engine restart";
        let ct = TurnId::new();
        agents1
            .ask(PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents1
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let _ = agents1.ask(ListActivity).await.unwrap();

        // Probe A4: durable `peer_exchanges` row exists after park.
        let parked_before = store1.parked_exchanges().await.unwrap();
        assert_eq!(
            parked_before.len(),
            1,
            "parked child result must be durably recorded in peer_exchanges"
        );
        assert_eq!(parked_before[0].text, report_body);

        // Simulate engine restart: stop first Agents and build a fresh Agents on the same store.
        agents1.kill();
        drop(store1);

        let mut a2 = agents_on(dir, None, true).await;
        let store2 = a2.store.clone();
        let mut rx2 = tap(&a2.rt).await;
        // Run restart accounting and boot spared-result pass on the fresh Agents.
        store2
            .fail_interrupted("interrupted_by_restart")
            .await
            .unwrap();
        a2.deliver_spared_results(&[]).await;
        assert_eq!(
            store2.parked_exchanges().await.unwrap().len(),
            1,
            "parked row must survive fail_interrupted and deliver_spared_results on boot"
        );
        while let Ok(ev) = rx2.try_recv() {
            if let AgentEvent::TurnStarted { session, text, .. }
            | AgentEvent::MessageDelivered { session, text, .. } = ev
                && session == s1
                && text.contains(report_body)
            {
                panic!("boot must not deliver parked result to archived stream s1");
            }
        }

        let agents2 = Agents::spawn(a2);
        let moved = agents2
            .ask(ReparentChild {
                child,
                old_parent: Some(s1),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(moved);

        let delivered_to_s2 = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx2.recv().await {
                match ev {
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. }
                        if session == s2 && text.contains(report_body) =>
                    {
                        return true;
                    }
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. }
                        if session == s1 && text.contains(report_body) =>
                    {
                        panic!("archived stream s1 must never receive parked result");
                    }
                    _ => {}
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(
            delivered_to_s2,
            "parked child result must survive restart and arrive at resumed holder s2"
        );
        assert!(
            store2.parked_exchanges().await.unwrap().is_empty(),
            "parked row must be cleared once delivered to s2"
        );

        // Repeat reparent and fallback flush must deliver nothing extra.
        let _ = agents2
            .ask(ReparentChild {
                child,
                old_parent: Some(s2),
                new_parent: s2,
            })
            .await;
        agents2
            .ask(DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();
        let _ = agents2.ask(ListActivity).await.unwrap();
        while let Ok(ev) = rx2.try_recv() {
            if let AgentEvent::MessageDelivered { session, text, .. } = ev
                && text.contains(report_body)
            {
                panic!("parked child result delivered more than once after restart (to {session})");
            }
        }

        agents2.kill();
    }

    /// Part 1(a): ending a parent (archive or unload) reaps its IDLE children
    /// (and their idle descendants) while sparing busy children (running turn,
    /// pending approval, or live wait). Documented policy: busy children are
    /// left alone even when they later go idle.
    #[tokio::test]
    async fn ended_parent_reaps_idle_children_and_spares_busy_child() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 3;
        let rt = a.rt.clone();
        let (agents, parent) = rooted(a).await;

        // Create an idle child with an idle grandchild, plus three busy children
        // (running turn, pending approval, live wait).
        let (idle_child, idle_gc, busy_child, approval_child, waiting_child) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );

        // Enable communication so we can obtain a real `Generation` for the live wait.
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();

        // Populate live sessions directly on the isolated supervisor so their
        // initial state is deterministic (no provider calls needed).
        for (id, p, name) in [
            (idle_child, parent, "idle-child"),
            (idle_gc, idle_child, "idle-gc"),
            (busy_child, parent, "busy-child"),
            (approval_child, parent, "approval-child"),
            (waiting_child, parent, "waiting-child"),
        ] {
            let store = agents
                .ask(With(move |a: &mut Agents| a.store.clone()))
                .await
                .unwrap();
            store
                .create_session(id, "m", Some(p), Some(name), None)
                .await
                .unwrap();
        }
        // Load all 5 children as live actors in `self.sessions` first.
        for id in [
            idle_child,
            idle_gc,
            busy_child,
            approval_child,
            waiting_child,
        ] {
            agents
                .ask(PinTitle {
                    session: id,
                    pinned: false,
                })
                .await
                .unwrap();
        }
        // Mark the three busy states (running turn, pending approval, live wait).
        let (idle_epoch_before, busy_epoch_before) = agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(busy_child);
                a.approvals.insert(
                    approval_child,
                    (ApprovalId(Uuid::new_v4()), "shell".into(), 0),
                );
                let wait_id = Uuid::new_v4();
                let (tx, _rx) = oneshot::channel();
                {
                    let mut policy = a.communication.0.write();
                    let _ = policy.record_root(parent, PeerScope::Owner);
                    let _ = policy.record_child(waiting_child, parent);
                }
                let generation = a
                    .communication
                    .0
                    .write()
                    .route(waiting_child, parent)
                    .unwrap();
                a.waits.insert(
                    wait_id,
                    Wait {
                        session: waiting_child,
                        to: format!("session:{parent}"),
                        tx,
                        generation,
                        since_ms: Utc::now().timestamp_millis().max(0) as u64,
                    },
                );
                (a.ledger.epoch(idle_child), a.ledger.epoch(busy_child))
            }))
            .await
            .unwrap();
        let all_loaded = agents
            .ask(With(move |a: &mut Agents| {
                [
                    idle_child,
                    idle_gc,
                    busy_child,
                    approval_child,
                    waiting_child,
                ]
                .into_iter()
                .all(|id| a.sessions.contains_key(&id))
            }))
            .await
            .unwrap();
        assert!(
            all_loaded,
            "all 5 children must start loaded in self.sessions"
        );

        // End the parent via ArchiveSession { archived: true }.
        agents
            .ask(ArchiveSession {
                session: parent,
                archived: true,
            })
            .await
            .unwrap();

        let (
            idle_loaded,
            idle_gc_loaded,
            busy_loaded,
            approval_loaded,
            waiting_loaded,
            idle_epoch_after,
            busy_epoch_after,
        ) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.sessions.contains_key(&idle_child),
                    a.sessions.contains_key(&idle_gc),
                    a.sessions.contains_key(&busy_child),
                    a.sessions.contains_key(&approval_child),
                    a.sessions.contains_key(&waiting_child),
                    a.ledger.epoch(idle_child),
                    a.ledger.epoch(busy_child),
                )
            }))
            .await
            .unwrap();
        assert!(
            !idle_loaded && !idle_gc_loaded,
            "ended parent must reap idle child and its idle grandchild"
        );
        assert!(
            idle_epoch_after > idle_epoch_before,
            "reaping must stop the idle child via stop_child semantics (bumping ledger)"
        );
        assert!(
            busy_loaded,
            "busy child with running turn must NOT be reaped"
        );
        assert_eq!(
            busy_epoch_after, busy_epoch_before,
            "busy child's ledger must be untouched"
        );
        assert!(
            approval_loaded,
            "child with pending approval must NOT be reaped"
        );
        assert!(waiting_loaded, "child with live wait must NOT be reaped");

        // Documented busy-child policy: when `busy_child` later finishes its turn
        // and goes idle, it is left alone (not auto-reaped).
        let bt = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: busy_child,
                turn: bt,
                scope: None,
                text: "finished later".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: busy_child,
                turn: bt,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let busy_still_loaded = agents
            .ask(With(move |a: &mut Agents| {
                a.sessions.contains_key(&busy_child)
            }))
            .await
            .unwrap();
        assert!(
            busy_still_loaded,
            "busy child left alone when parent ended must remain unloaded-untouched when it later goes idle"
        );

        // Also verify UnloadSession reaps an idle child when a session is torn down.
        let p2 = new_root(&agents).await;
        let idle2 = SessionId::new();
        let store = agents
            .ask(With(move |a: &mut Agents| a.store.clone()))
            .await
            .unwrap();
        store
            .create_session(idle2, "m", Some(p2), Some("idle2"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: idle2,
                pinned: false,
            })
            .await
            .unwrap();
        assert!(agents.ask(HasSession(idle2)).await.unwrap());
        assert!(agents.ask(UnloadSession { session: p2 }).await.unwrap());
        assert!(
            !agents.ask(HasSession(idle2)).await.unwrap(),
            "UnloadSession must reap idle children of the unloaded parent"
        );

        drop(rt);
        agents.kill();
    }

    /// Part 1(b): the ROOT `theuth` desk stops a GRANDCHILD (and durable sessions
    /// across the engine), and an owner chat stops its own GRANDCHILD while still
    /// refusing sessions in an unrelated root's tree.
    #[tokio::test]
    async fn root_theuth_desk_stops_grandchild_and_owner_chat_stops_own_grandchild() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 3;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let agents = Agents::spawn(a);

        // Build `theuth_desk -> child -> grandchild` (running) plus an unrelated durable tree.
        let (_, child, _) = agents.ask(spawn(theuth_desk, "c1", "work")).await.unwrap();
        let gc = SessionId::new();
        store
            .create_session(gc, "m", Some(child), Some("gc1"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: gc,
                pinned: false,
            })
            .await
            .unwrap();
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(gc);
            }))
            .await
            .unwrap();

        let other_root = new_root(&agents).await;
        let other_child = SessionId::new();
        store
            .create_session(other_child, "m", Some(other_root), Some("orphan"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: other_child,
                pinned: false,
            })
            .await
            .unwrap();

        // Root `theuth` desk stops its own GRANDCHILD by `session:<uuid>`.
        let r_gc = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{gc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_gc.child, format!("session:{gc}"));
        assert_eq!(r_gc.name.as_deref(), Some("gc1"));
        assert_eq!(r_gc.status, StopChildStatus::Stopped);

        // Root `theuth` desk stops an idle durable session in another tree and unloads it.
        let r_other = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{other_child}"),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(r_other.child, format!("session:{other_child}"));
        assert_eq!(r_other.status, StopChildStatus::AlreadyIdle);
        assert!(
            !agents.ask(HasSession(other_child)).await.unwrap(),
            "stopping an idle session must unload it from self.sessions"
        );

        // Owner chat stops its own GRANDCHILD, but is still refused for another root's tree.
        let owner_chat = new_root(&agents).await;
        let oc = SessionId::new();
        let ogc = SessionId::new();
        store
            .create_session(oc, "m", Some(owner_chat), Some("oc"), None)
            .await
            .unwrap();
        store
            .create_session(ogc, "m", Some(oc), Some("ogc"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: ogc,
                pinned: false,
            })
            .await
            .unwrap();
        let r_owner_gc = agents
            .ask(StopChild {
                caller: owner_chat,
                to: format!("session:{ogc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_owner_gc.child, format!("session:{ogc}"));
        assert_eq!(r_owner_gc.status, StopChildStatus::AlreadyIdle);
        assert!(!agents.ask(HasSession(ogc)).await.unwrap());

        let err = agents
            .ask(StopChild {
                caller: owner_chat,
                to: format!("session:{child}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err, format!("session:{child} is not one of your children"));

        agents.kill();
    }

    /// Part 1(b): a desk that is NOT root `theuth` (e.g. `ops`) keeps the
    /// direct-parent rule and is refused for a grandchild with the exact same
    /// error as before; a subagent / stream under `theuth` is also refused.
    #[tokio::test]
    async fn non_root_desk_is_refused_for_grandchild() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 3;
        let store = a.store.clone();
        let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(ops_desk, Some("ops")).await.unwrap();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let agents = Agents::spawn(a);

        // `ops_desk -> ops_child -> ops_gc`
        let ops_child = SessionId::new();
        let ops_gc = SessionId::new();
        store
            .create_session(ops_child, "m", Some(ops_desk), Some("ops-c"), None)
            .await
            .unwrap();
        store
            .create_session(ops_gc, "m", Some(ops_child), Some("ops-gc"), None)
            .await
            .unwrap();

        let err_id = agents
            .ask(StopChild {
                caller: ops_desk,
                to: format!("session:{ops_gc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            err_id,
            format!("session:{ops_gc} is not one of your children")
        );

        let err_name = agents
            .ask(StopChild {
                caller: ops_desk,
                to: "ops-gc".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err_name, "ops-gc is not one of your children");

        // Direct child of `ops_desk` still succeeds.
        let r_direct = agents
            .ask(StopChild {
                caller: ops_desk,
                to: "ops-c".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_direct.child, format!("session:{ops_child}"));

        // A child under `theuth` desk is NOT the root `theuth` desk and is refused for its grandchild.
        let th_child = SessionId::new();
        let th_gc = SessionId::new();
        let th_ggc = SessionId::new();
        store
            .create_session(th_child, "m", Some(theuth_desk), Some("th-c"), None)
            .await
            .unwrap();
        store
            .create_session(th_gc, "m", Some(th_child), Some("th-gc"), None)
            .await
            .unwrap();
        store
            .create_session(th_ggc, "m", Some(th_gc), Some("th-ggc"), None)
            .await
            .unwrap();
        let err_sub = agents
            .ask(StopChild {
                caller: th_child,
                to: format!("session:{th_ggc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            err_sub,
            format!("session:{th_ggc} is not one of your children")
        );

        agents.kill();
    }

    /// Root `theuth` desk stopping an owner chat (`parent == None`, `desk == None`,
    /// `PeerScope::Owner`) by `session:<uuid>` is refused, and the chat stays running.
    #[tokio::test]
    async fn root_theuth_desk_refuses_stopping_owner_chat_by_uuid() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let agents = Agents::spawn(a);

        let owner_chat = new_root(&agents).await;
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(owner_chat);
            }))
            .await
            .unwrap();

        let err = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{owner_chat}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .expect_err("root theuth desk must refuse stopping an owner chat")
            .to_string();
        assert!(
            err.contains("owner chat"),
            "expected clear owner-chat refusal, got: {err}"
        );
        let (still_running, marked_stopped) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.running.contains(&owner_chat),
                    a.stopped_by_parent.contains(&owner_chat),
                )
            }))
            .await
            .unwrap();
        assert!(still_running, "owner chat must still be running");
        assert!(!marked_stopped, "owner chat must not be marked stopped");
        assert!(
            agents.ask(HasSession(owner_chat)).await.unwrap(),
            "owner chat must remain loaded"
        );

        agents.kill();
    }

    /// Root `theuth` desk stopping another root agent desk (`parent == None`,
    /// `desk.is_some()`) by `session:<uuid>` is refused.
    #[tokio::test]
    async fn root_theuth_desk_refuses_stopping_other_root_desk_by_uuid() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(ops_desk, Some("ops")).await.unwrap();
        let agents = Agents::spawn(a);

        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(ops_desk);
            }))
            .await
            .unwrap();

        let err = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{ops_desk}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .expect_err("root theuth desk must refuse stopping another root desk")
            .to_string();
        assert!(
            err.contains("root desk") && err.contains("ops"),
            "expected clear root-desk refusal naming ops, got: {err}"
        );
        let (still_running, marked_stopped) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.running.contains(&ops_desk),
                    a.stopped_by_parent.contains(&ops_desk),
                )
            }))
            .await
            .unwrap();
        assert!(still_running, "other root desk must still be running");
        assert!(
            !marked_stopped,
            "other root desk must not be marked stopped"
        );
        assert!(
            agents.ask(HasSession(ops_desk)).await.unwrap(),
            "other root desk must remain loaded"
        );

        agents.kill();
    }

    /// Root `theuth` desk stopping an orphaned subagent (whose parent stream ended,
    /// outside root `theuth`'s tree) by `session:<uuid>` still succeeds.
    #[tokio::test]
    async fn root_theuth_desk_stops_orphaned_subagent_under_ended_stream() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(ops_desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(ops_desk, crate::MemoryMode::Log)
            .await
            .unwrap();
        let (ended_stream, _) = store.fork_stream(ops_desk, "s1").await.unwrap();
        store.set_archived(ended_stream, true).await.unwrap();
        let agents = Agents::spawn(a);

        // Running orphaned subagent (e.g. stale pacer) under the ended stream.
        let orphan_running = SessionId::new();
        store
            .create_session(
                orphan_running,
                "m",
                Some(ended_stream),
                Some("stale-pacer"),
                None,
            )
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: orphan_running,
                pinned: false,
            })
            .await
            .unwrap();
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(orphan_running);
            }))
            .await
            .unwrap();

        let receipt = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{orphan_running}"),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(receipt.child, format!("session:{orphan_running}"));
        assert_eq!(receipt.name.as_deref(), Some("stale-pacer"));
        assert_eq!(receipt.status, StopChildStatus::Stopped);

        // Idle orphaned subagent under the same ended stream is also stopped and unloaded.
        let orphan_idle = SessionId::new();
        store
            .create_session(
                orphan_idle,
                "m",
                Some(ended_stream),
                Some("idle-orphan"),
                None,
            )
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: orphan_idle,
                pinned: false,
            })
            .await
            .unwrap();

        let idle_receipt = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{orphan_idle}"),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(idle_receipt.child, format!("session:{orphan_idle}"));
        assert_eq!(idle_receipt.name.as_deref(), Some("idle-orphan"));
        assert_eq!(idle_receipt.status, StopChildStatus::AlreadyIdle);
        assert!(
            !agents.ask(HasSession(orphan_idle)).await.unwrap(),
            "stopped idle orphan must be unloaded from self.sessions"
        );

        agents.kill();
    }

    /// Part 1(b): the owner-only `subagent_stop` RPC stops ANY session (including
    /// a grandchild of a non-root desk and an idle orphan pacer under an ended
    /// session), cascades to descendants, and rejects guest peers.
    #[test]
    fn owner_subagent_stop_rpc_stops_any_session_and_rejects_guest() {
        use crate::rpc_sessions::AgentSessionsApiServer as _;
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(true).await;
            let rt = a.rt.clone();
            let store = a.store.clone();
            let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store.set_desk(ops_desk, Some("ops")).await.unwrap();
            let agents = Agents::spawn(a);
            // Evict any dead stale AGENT_ACTOR before registering our isolated test actor.
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.register(crate::AGENT_ACTOR).unwrap();

            let child = SessionId::new();
            let gc = SessionId::new();
            let gc_child = SessionId::new();
            store
                .create_session(child, "m", Some(ops_desk), Some("child"), None)
                .await
                .unwrap();
            store
                .create_session(gc, "m", Some(child), Some("pacer-gc"), None)
                .await
                .unwrap();
            store
                .create_session(gc_child, "m", Some(gc), Some("gc-child"), None)
                .await
                .unwrap();
            for id in [gc, gc_child] {
                agents
                    .ask(PinTitle {
                        session: id,
                        pinned: false,
                    })
                    .await
                    .unwrap();
            }

            let server = rpc_core::Server::new(rt);
            let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
            let mut guest_ext = jsonrpsee::Extensions::new();
            guest_ext.insert(guest_peer);
            let guest_err = server
                .subagent_stop(&guest_ext, gc, None, None)
                .await
                .expect_err("guest must be refused on owner-only subagent_stop RPC");
            assert!(
                guest_err.message().contains("owner only"),
                "unexpected guest error: {guest_err:?}"
            );

            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let mut owner_ext = jsonrpsee::Extensions::new();
            owner_ext.insert(owner_peer);

            // Owner RPC stops an idle grandchild under a non-root desk and unloads both
            // the grandchild and its idle descendant.
            let receipt = server
                .subagent_stop(&owner_ext, gc, None, None)
                .await
                .unwrap();
            assert_eq!(receipt.child, format!("session:{gc}"));
            assert_eq!(receipt.name.as_deref(), Some("pacer-gc"));
            assert_eq!(receipt.status, StopChildStatus::AlreadyIdle);
            assert!(receipt.jobs_killed);
            assert!(
                !agents.ask(HasSession(gc)).await.unwrap(),
                "stopped idle grandchild must be unloaded from self.sessions"
            );
            assert!(
                !agents.ask(HasSession(gc_child)).await.unwrap(),
                "stopped idle descendant must also be unloaded from self.sessions"
            );

            // Owner RPC also stops a running session and its running descendant.
            let active = SessionId::new();
            let active_kid = SessionId::new();
            store
                .create_session(active, "m", Some(ops_desk), Some("active"), None)
                .await
                .unwrap();
            store
                .create_session(active_kid, "m", Some(active), Some("active-kid"), None)
                .await
                .unwrap();
            for id in [active, active_kid] {
                agents
                    .ask(PinTitle {
                        session: id,
                        pinned: false,
                    })
                    .await
                    .unwrap();
            }
            agents
                .ask(With(move |a: &mut Agents| {
                    a.running.insert(active);
                    a.running.insert(active_kid);
                }))
                .await
                .unwrap();
            let r_active = server
                .subagent_stop(&owner_ext, active, Some(false), Some(true))
                .await
                .unwrap();
            assert_eq!(r_active.status, StopChildStatus::Stopped);
            assert_eq!(r_active.descendants_stopped, 1);

            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.kill();
        });
    }

    /// Part 2 wiring: `Agents` forwards `SpawnChild.task` to `AgentLimitGate::record_spawn_brief`
    /// and completed subagent `PeerTurnFinished` (with tools + reply) to
    /// `AgentLimitGate::record_completed_turn`, while ignoring cancelled turns and root turns.
    #[tokio::test]
    async fn guardrail_hooks_receive_spawn_brief_and_completed_subagent_turn() {
        struct RecordingGate {
            briefs: parking_lot::Mutex<Vec<(SessionId, String)>>,
            turns: parking_lot::Mutex<Vec<(SessionId, bool, usize, String)>>,
        }
        #[async_trait::async_trait]
        impl AgentLimitGate for RecordingGate {
            async fn check_spawn(
                &self,
                _parent: SessionId,
                _lineage: &[SessionId],
                _live_children: &[LiveChildInfo],
            ) -> LimitDecision {
                LimitDecision::Allow
            }
            async fn check_model_call(
                &self,
                _session: SessionId,
                _lineage: &[SessionId],
            ) -> LimitDecision {
                LimitDecision::Allow
            }
            fn record_spawn_brief(&self, parent: SessionId, _lineage: &[SessionId], brief: &str) {
                self.briefs.lock().push((parent, brief.to_owned()));
            }
            fn record_completed_turn(
                &self,
                session: SessionId,
                _lineage: &[SessionId],
                is_subagent: bool,
                tools: &[crate::TurnToolCall],
                reply: &str,
            ) {
                self.turns
                    .lock()
                    .push((session, is_subagent, tools.len(), reply.to_owned()));
            }
        }

        let (_scratch, a) = agents_with(true).await;
        let (agents, parent) = rooted(a).await;
        let gate = Arc::new(RecordingGate {
            briefs: parking_lot::Mutex::new(Vec::new()),
            turns: parking_lot::Mutex::new(Vec::new()),
        });
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();

        let (_, child, _) = agents
            .ask(spawn(parent, "pacer", "sleep 30s and reply ok"))
            .await
            .unwrap();
        assert_eq!(
            *gate.briefs.lock(),
            vec![(parent, "sleep 30s and reply ok".to_owned())]
        );

        // Completed subagent turn is forwarded with its tool summary and reply.
        let tool = crate::TurnToolCall {
            name: "python".into(),
            code: Some("await asyncio.sleep(30)".into()),
            inner_calls: Vec::new(),
        };
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: TurnId::new(),
                scope: None,
                text: "ok".into(),
                stop_reason: "end_turn".into(),
                tools: vec![tool.clone()],
            })
            .await
            .unwrap();
        // Cancelled subagent turn and root turn must NOT be forwarded to pacer detector.
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: TurnId::new(),
                scope: None,
                text: "ok".into(),
                stop_reason: "cancelled".into(),
                tools: vec![tool],
            })
            .await
            .unwrap();
        agents
            .ask(PeerTurnFinished {
                session: parent,
                turn: TurnId::new(),
                scope: None,
                text: "ok".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();

        assert_eq!(*gate.turns.lock(), vec![(child, true, 1, "ok".to_owned())]);
        agents.kill();
    }

    mod subagent_waiting_activity_tests {
        use super::*;
        use crate::{SessionActivityState, WaitingItem, WaitingKind};

        #[derive(kameo::Actor)]
        struct ActivityTap(tokio::sync::mpsc::UnboundedSender<AgentEvent>);

        impl Message<AgentEvent> for ActivityTap {
            type Reply = ();

            async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, ()>) {
                let _ = self.0.send(e);
            }
        }

        async fn drain_activity_events(
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        ) -> Vec<(SessionId, SessionActivityState, Vec<WaitingItem>)> {
            tokio::task::yield_now().await;
            let mut out = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                if let AgentEvent::SessionActivityChanged {
                    session,
                    activity,
                    waiting_on,
                } = ev
                {
                    out.push((session, activity, waiting_on));
                }
            }
            out
        }

        async fn act_of(a: &Agents, id: SessionId) -> SessionActivity {
            a.view()
                .activity_for(&[id])
                .await
                .remove(&id)
                .unwrap_or_default()
        }

        async fn graph_snapshot(a: &Agents, sessions: &[SessionId]) -> crate::graph::AgentGraph {
            let rows = a.store.list_sessions().await.unwrap();
            let activity = a.view().activity_for(sessions).await;
            let now = platform::time::now_ms();
            let seed = crate::graph::Seed {
                sessions: rows,
                last: HashMap::new(),
                activity,
                waits: HashMap::new(),
                stops: HashMap::new(),
                rows: Vec::new(),
                chosen: sessions.to_vec(),
                older: None,
            };
            let model = crate::graph::Model::build(
                seed,
                now,
                crate::graph::DEFAULT_WINDOW_MS,
                &[],
            );
            model.reply(None, now)
        }

        /// t0 (owner scope): an ordinary plain chat session (not an agent desk, no roster entry)
        /// spawns a native theuth subagent, and the child ends its turn with a pending reminder,
        /// a background shell job, and a live PTY. Asserts what the parent's status (`list_agents`,
        /// `list_activity`) and graph (`agent_graph`) views report for that child: `waiting` with
        /// the item in `waiting_on`, then `idle` once it settles.
        #[tokio::test]
        async fn t0_plain_chat_session_child_with_pending_reminder_job_pty_shows_waiting() {
            let (_scratch, mut a) = agents_with(true).await;

            // Plain owner/user chat session: no parent, no desk, no harness agent, no roster entry.
            let (parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
            let parent_row = a.store.session(parent).await.unwrap().expect("parent row");
            assert_eq!(parent_row.kind, SessionKind::Chat);
            assert!(parent_row.desk.is_none(), "plain chat session has no desk");
            assert!(parent_row.parent.is_none(), "plain chat session is a root");
            assert!(parent_row.agent.is_none(), "plain chat session is native");

            // Native theuth subagent spawned by the plain chat session.
            let child = kid(&mut a, parent, "worker").await;
            let child_row = a.store.session(child).await.unwrap().expect("child row");
            assert_eq!(child_row.kind, SessionKind::Chat);
            assert_eq!(child_row.parent, Some(parent));
            assert!(child_row.desk.is_none(), "native subagent has no desk");
            assert!(child_row.agent.is_none(), "native theuth subagent");

            let assert_views = |agents_rows: &[AgentInfo],
                                activity_rows: &[AgentInfo],
                                graph: &crate::graph::AgentGraph,
                                expected_state: SessionActivityState,
                                expected_items: &[WaitingItem]| {
                let agent_row = agents_rows
                    .iter()
                    .find(|r| r.id == child)
                    .expect("child in parent list_agents");
                assert_eq!(agent_row.parent, parent);
                assert_eq!(agent_row.activity.activity, expected_state);
                assert_eq!(agent_row.activity.waiting_on, expected_items);

                let list_row = activity_rows
                    .iter()
                    .find(|r| r.id == child)
                    .expect("child in list_activity");
                assert_eq!(list_row.activity.activity, expected_state);
                assert_eq!(list_row.activity.waiting_on, expected_items);

                let parent_node = graph
                    .nodes
                    .iter()
                    .find(|n| n.id == parent.to_string())
                    .expect("parent node in graph");
                assert_eq!(parent_node.kind, crate::graph::GraphNodeKind::Root);
                assert!(parent_node.desk.is_none());

                let child_node = graph
                    .nodes
                    .iter()
                    .find(|n| n.id == child.to_string())
                    .expect("child node in graph");
                assert_eq!(child_node.kind, crate::graph::GraphNodeKind::Child);
                assert_eq!(
                    child_node.parent.as_deref(),
                    Some(parent.to_string().as_str())
                );
                assert!(child_node.agent.is_none());
                assert_eq!(child_node.activity.activity, expected_state);
                assert_eq!(child_node.activity.waiting_on, expected_items);
            };

            // 1. Pending reminder: child ends turn -> waiting in parent status/graph views -> idle on cancel.
            let t1 = TurnId::new();
            a.running.insert(child);
            a.handle_reminder_event(ReminderEvent::Set {
                session: child,
                id: "r0".into(),
                message: "check build".into(),
                set_at: 1_700_000_000,
                fires_at: 1_700_000_180,
                seconds: 180,
            })
            .await;
            a.turn_finished(child, t1, "end_turn").await;

            let expected_rem = vec![WaitingItem {
                kind: WaitingKind::Reminder,
                id: "r0".into(),
                label: "check build".into(),
                due_ms: Some(1_700_000_180_000),
            }];
            assert_views(
                &a.view().agents(parent).await,
                &a.view().activity_rows().await,
                &graph_snapshot(&a, &[parent, child]).await,
                SessionActivityState::Waiting,
                &expected_rem,
            );

            a.handle_reminder_event(ReminderEvent::Cancelled {
                session: child,
                id: "r0".into(),
            })
            .await;
            assert_views(
                &a.view().agents(parent).await,
                &a.view().activity_rows().await,
                &graph_snapshot(&a, &[parent, child]).await,
                SessionActivityState::Idle,
                &[],
            );

            // 2. Background shell job: child ends turn -> waiting -> idle when job finishes.
            let t2 = TurnId::new();
            a.running.insert(child);
            a.display_activity
                .job_started(child, "j0".into(), "cargo check", false);
            a.turn_finished(child, t2, "end_turn").await;

            let expected_job = vec![WaitingItem {
                kind: WaitingKind::Job,
                id: "j0".into(),
                label: "cargo check".into(),
                due_ms: None,
            }];
            assert_views(
                &a.view().agents(parent).await,
                &a.view().activity_rows().await,
                &graph_snapshot(&a, &[parent, child]).await,
                SessionActivityState::Waiting,
                &expected_job,
            );

            a.display_activity.job_finished(child, "j0");
            a.emit_activity_changed(child).await;
            assert_views(
                &a.view().agents(parent).await,
                &a.view().activity_rows().await,
                &graph_snapshot(&a, &[parent, child]).await,
                SessionActivityState::Idle,
                &[],
            );

            // 3. Live PTY: child ends turn -> waiting -> idle when PTY closes.
            let t3 = TurnId::new();
            a.running.insert(child);
            a.display_activity
                .job_started(child, "p0".into(), "tail -f app.log", true);
            a.turn_finished(child, t3, "end_turn").await;

            let expected_pty = vec![WaitingItem {
                kind: WaitingKind::Terminal,
                id: "p0".into(),
                label: "tail -f app.log".into(),
                due_ms: None,
            }];
            assert_views(
                &a.view().agents(parent).await,
                &a.view().activity_rows().await,
                &graph_snapshot(&a, &[parent, child]).await,
                SessionActivityState::Waiting,
                &expected_pty,
            );

            a.display_activity.job_finished(child, "p0");
            a.emit_activity_changed(child).await;
            assert_views(
                &a.view().agents(parent).await,
                &a.view().activity_rows().await,
                &graph_snapshot(&a, &[parent, child]).await,
                SessionActivityState::Idle,
                &[],
            );
        }

        /// t1: plain user/owner chat session (not an agent desk, no roster entry) spawns a native
        /// theuth subagent; when that child ends its turn with a pending reminder, background job,
        /// or live PTY, both the parent's `list_agents` snapshot and the live `agent.events` UI
        /// stream report `activity == waiting` with `waiting_on` naming the item, and return to
        /// `idle` once it fires, cancels, or finishes. Also verifies `schedule`, `reply`, and
        /// `PeerActivity`.
        #[tokio::test]
        async fn t1_child_waiting_on_reminder_job_and_pty_goes_idle_when_settled() {
            let (_scratch, mut a) = agents_with(true).await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let tap = ActivityTap::spawn(ActivityTap(tx));
            a.rt.subscribe::<ActivityTap, AgentEvent>(&tap).await;

            // Ordinary user/owner chat session (no desk, no roster entry) + native theuth child.
            let (parent, _) = in_turn(&mut a).await;
            let parent_row = a.store.session(parent).await.unwrap().expect("parent row");
            assert!(
                parent_row.desk.is_none() && parent_row.parent.is_none(),
                "plain chat session must have desk == None and parent == None"
            );
            let child = kid(&mut a, parent, "worker").await;
            let child_row = a.store.session(child).await.unwrap().expect("child row");
            assert!(
                child_row.agent.is_none(),
                "native theuth subagent must have agent == None"
            );

            // --- Reminder: set -> turn ends -> waiting -> cancelled -> idle ---
            let t1 = TurnId::new();
            a.running.insert(child);
            a.emit_activity_changed(child).await;
            a.handle_reminder_event(ReminderEvent::Set {
                session: child,
                id: "r1".into(),
                message: "check deploy status".into(),
                set_at: 1_700_000_000,
                fires_at: 1_700_000_300,
                seconds: 300,
            })
            .await;
            let _ = drain_activity_events(&mut rx).await;
            a.turn_finished(child, t1, "end_turn").await;

            let expected_rem = vec![WaitingItem {
                kind: WaitingKind::Reminder,
                id: "r1".into(),
                label: "check deploy status".into(),
                due_ms: Some(1_700_000_300_000),
            }];
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Waiting);
            assert_eq!(act.waiting_on, expected_rem);

            // Parent's `list_agents` snapshot (feeds composer subagent dashes).
            let roster = a.view().agents(parent).await;
            let roster_row = roster
                .iter()
                .find(|r| r.id == child)
                .expect("child in list_agents");
            assert_eq!(roster_row.activity.activity, SessionActivityState::Waiting);
            assert_eq!(roster_row.activity.waiting_on, expected_rem);

            // Live `agent.events` UI stream delivered `activity=waiting` with the reminder.
            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, st, w)| *s == child
                    && *st == SessionActivityState::Waiting
                    && *w == expected_rem),
                "UI stream must report waiting with reminder r1: {events:?}"
            );

            // PeerActivity (directory / discover_peers) carries the same additive fields.
            let dir = a.directory(parent).await.unwrap();
            let row = dir
                .iter()
                .find(|p| p.address == format!("session:{child}"))
                .expect("child row in directory");
            let pa = row.activity.as_ref().expect("peer activity");
            assert_eq!(pa.activity, SessionActivityState::Waiting);
            assert_eq!(pa.waiting_on, expected_rem);

            // Cancel reminder -> idle (both snapshot and UI stream).
            a.handle_reminder_event(ReminderEvent::Cancelled {
                session: child,
                id: "r1".into(),
            })
            .await;
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Idle);
            assert!(act.waiting_on.is_empty());
            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, st, w)| *s == child
                    && *st == SessionActivityState::Idle
                    && w.is_empty()),
                "UI stream must report idle on reminder cancel: {events:?}"
            );

            // Reminder fired via Settle::Reminder -> idle.
            let rem_op = tools::Operation {
                id: tools::Activity::untracked(child, tools::Kind::Reminder("r2".into())).id(),
                owner: child,
                kind: tools::Kind::Reminder("r2".into()),
            };
            a.ledger.admit_op(&rem_op);
            a.display_activity.admit_op(&rem_op);
            a.handle_reminder_event(ReminderEvent::Set {
                session: child,
                id: "r2".into(),
                message: "wake me".into(),
                set_at: 1_700_000_000,
                fires_at: 1_700_000_060,
                seconds: 60,
            })
            .await;
            assert_eq!(
                act_of(&a, child).await.activity,
                SessionActivityState::Waiting
            );
            let _ = drain_activity_events(&mut rx).await;
            a.handle_settle(Settle::Reminder {
                op: rem_op.id,
                id: "r2".into(),
                message: "wake me".into(),
                set_at: 1_700_000_000,
                seconds: 60,
                late: false,
            })
            .await;
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Idle);
            assert!(act.waiting_on.is_empty());

            // --- Background shell job: start -> turn ends -> waiting -> finished -> idle ---
            let t2 = TurnId::new();
            a.running.insert(child);
            a.emit_activity_changed(child).await;
            a.display_activity
                .job_started(child, "j1".into(), "cargo test", false);
            let _ = drain_activity_events(&mut rx).await;
            a.turn_finished(child, t2, "end_turn").await;
            let expected_job = vec![WaitingItem {
                kind: WaitingKind::Job,
                id: "j1".into(),
                label: "cargo test".into(),
                due_ms: None,
            }];
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Waiting);
            assert_eq!(act.waiting_on, expected_job);
            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, st, w)| *s == child
                    && *st == SessionActivityState::Waiting
                    && *w == expected_job),
                "UI stream must report waiting with background job j1: {events:?}"
            );
            a.display_activity.job_finished(child, "j1");
            a.emit_activity_changed(child).await;
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Idle);
            assert!(act.waiting_on.is_empty());

            // --- Live PTY: open -> turn ends -> waiting -> closed -> idle ---
            let t3 = TurnId::new();
            a.running.insert(child);
            a.emit_activity_changed(child).await;
            a.display_activity
                .job_started(child, "j2".into(), "dev-server", true);
            let _ = drain_activity_events(&mut rx).await;
            a.turn_finished(child, t3, "end_turn").await;
            let expected_pty = vec![WaitingItem {
                kind: WaitingKind::Terminal,
                id: "j2".into(),
                label: "dev-server".into(),
                due_ms: None,
            }];
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Waiting);
            assert_eq!(act.waiting_on, expected_pty);
            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, st, w)| *s == child
                    && *st == SessionActivityState::Waiting
                    && *w == expected_pty),
                "UI stream must report waiting with live PTY j2: {events:?}"
            );
            a.display_activity.job_finished(child, "j2");
            a.emit_activity_changed(child).await;
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Idle);
            assert!(act.waiting_on.is_empty());

            // --- Schedule fire: set -> waiting -> cleared -> idle ---
            a.display_activity.set_schedules(
                child,
                vec![WaitingItem {
                    kind: WaitingKind::Schedule,
                    id: "nightly".into(),
                    label: "nightly".into(),
                    due_ms: Some(1_700_010_000_000),
                }],
            );
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Waiting);
            assert_eq!(act.waiting_on[0].kind, WaitingKind::Schedule);
            assert_eq!(act.waiting_on[0].id, "nightly");
            a.display_activity.set_schedules(child, Vec::new());
            assert_eq!(act_of(&a, child).await.activity, SessionActivityState::Idle);

            // --- Awaited send_message reply: waiting (kind reply) -> settled -> running/idle ---
            let (msg_id, _rx) = awaited(&mut a, child, parent).await;
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Waiting);
            assert_eq!(
                act.waiting_on,
                vec![WaitingItem {
                    kind: WaitingKind::Reply,
                    id: msg_id.to_string(),
                    label: "parent".into(),
                    due_ms: None,
                }]
            );
            a.expire_waits("done", |w| w.session == child);
            let act = act_of(&a, child).await;
            assert_eq!(act.activity, SessionActivityState::Idle);
            assert!(act.waiting_on.is_empty());
            tap.kill();
        }

        /// Desk session companion: an agent desk session (`desk == Some("ops")`) spawning a
        /// subagent follows the exact same waiting/idle rule as a plain chat session.
        #[tokio::test]
        async fn t1b_desk_session_subagent_waiting_same_rule() {
            let (_scratch, mut a) = agents_with(true).await;
            let (desk, _) = in_turn(&mut a).await;
            a.store.set_desk(desk, Some("ops")).await.unwrap();
            let desk_row = a.store.session(desk).await.unwrap().expect("desk row");
            assert_eq!(desk_row.desk.as_deref(), Some("ops"));

            let child = kid(&mut a, desk, "ops-worker").await;
            let t1 = TurnId::new();
            a.running.insert(child);
            a.handle_reminder_event(ReminderEvent::Set {
                session: child,
                id: "r1".into(),
                message: "check ops alert".into(),
                set_at: 1_700_000_000,
                fires_at: 1_700_000_300,
                seconds: 300,
            })
            .await;
            a.turn_finished(child, t1, "end_turn").await;

            let roster = a.view().agents(desk).await;
            let row = roster
                .iter()
                .find(|r| r.id == child)
                .expect("child in desk list_agents");
            assert_eq!(row.activity.activity, SessionActivityState::Waiting);
            assert_eq!(row.activity.waiting_on.len(), 1);
            assert_eq!(row.activity.waiting_on[0].kind, WaitingKind::Reminder);
            assert_eq!(row.activity.waiting_on[0].id, "r1");

            a.handle_reminder_event(ReminderEvent::Cancelled {
                session: child,
                id: "r1".into(),
            })
            .await;
            assert_eq!(act_of(&a, child).await.activity, SessionActivityState::Idle);
        }

        /// t2: stopping a child while it owns a pending reminder or background job makes it
        /// `idle` at once (even if items linger until cleanup, e.g. `kill_jobs: false`).
        #[tokio::test]
        async fn t2_stopped_child_owning_reminder_or_job_becomes_idle_at_once() {
            let (_scratch, mut a) = agents_with(true).await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let tap = ActivityTap::spawn(ActivityTap(tx));
            a.rt.subscribe::<ActivityTap, AgentEvent>(&tap).await;

            let (parent, _) = in_turn(&mut a).await;
            let child = kid(&mut a, parent, "worker").await;
            a.handle_reminder_event(ReminderEvent::Set {
                session: child,
                id: "r1".into(),
                message: "still pending".into(),
                set_at: 1_700_000_000,
                fires_at: 1_700_000_600,
                seconds: 600,
            })
            .await;
            a.display_activity
                .job_started(child, "j1".into(), "sleep 999", false);
            a.emit_activity_changed(child).await;
            let _ = drain_activity_events(&mut rx).await;

            let before = act_of(&a, child).await;
            assert_eq!(before.activity, SessionActivityState::Waiting);
            assert_eq!(before.waiting_on.len(), 2);

            // Stop with `kill_jobs: false` so pending reminder/job entries linger in trackers.
            let receipt = a
                .stop_child(StopChild {
                    caller: parent,
                    to: "worker".into(),
                    force: false,
                    kill_jobs: false,
                })
                .await
                .unwrap();
            assert_eq!(receipt.child, format!("session:{child}"));

            let after = act_of(&a, child).await;
            assert_eq!(
                after.activity,
                SessionActivityState::Idle,
                "stopped child must become idle immediately even while items linger"
            );
            assert!(after.waiting_on.is_empty(), "{after:?}");

            // Parent no longer sees the stopped child in `waiting_on`.
            let parent_act = act_of(&a, parent).await;
            assert!(
                !parent_act
                    .waiting_on
                    .iter()
                    .any(|w| w.kind == WaitingKind::Child && w.id == child.to_string()),
                "{parent_act:?}"
            );

            // An immediate `SessionActivityChanged(..., Idle, [])` was published for the child.
            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, act, w)| *s == child
                    && *act == SessionActivityState::Idle
                    && w.is_empty()),
                "expected Idle SessionActivityChanged on stop: {events:?}"
            );
            tap.kill();
        }

        /// t3: a child whose own grandchild is running stays `waiting` (kind `child`) while its
        /// own turn is over, and goes `idle` when the grandchild finishes.
        #[tokio::test]
        async fn t3_child_with_running_grandchild_stays_waiting_until_grandchild_finishes() {
            let (_scratch, mut a) = agents_with(true).await;
            let parent = SessionId::new();
            a.session(Some(parent), None, None, (None, None))
                .await
                .unwrap();
            let child = kid(&mut a, parent, "mid").await;
            let grand = kid(&mut a, child, "grand").await;

            // Both child and grandchild start; child's turn finishes while grandchild keeps running.
            let ct = TurnId::new();
            let gt = TurnId::new();
            a.running.insert(child);
            a.running.insert(grand);
            a.emit_activity_changed(grand).await;
            a.turn_finished(child, ct, "end_turn").await;

            let child_act = act_of(&a, child).await;
            assert_eq!(child_act.activity, SessionActivityState::Waiting);
            assert_eq!(
                child_act.waiting_on,
                vec![WaitingItem {
                    kind: WaitingKind::Child,
                    id: grand.to_string(),
                    label: "grand".into(),
                    due_ms: None,
                }]
            );
            // Recursive propagation: root parent also sees `mid` as active.
            let parent_act = act_of(&a, parent).await;
            assert_eq!(parent_act.activity, SessionActivityState::Waiting);
            assert_eq!(
                parent_act.waiting_on,
                vec![WaitingItem {
                    kind: WaitingKind::Child,
                    id: child.to_string(),
                    label: "mid".into(),
                    due_ms: None,
                }]
            );

            // Grandchild finishes -> grandchild, child, and parent all become idle.
            a.turn_finished(grand, gt, "end_turn").await;
            assert_eq!(act_of(&a, grand).await.activity, SessionActivityState::Idle);
            let child_after = act_of(&a, child).await;
            assert_eq!(child_after.activity, SessionActivityState::Idle);
            assert!(child_after.waiting_on.is_empty());
            let parent_after = act_of(&a, parent).await;
            assert_eq!(parent_after.activity, SessionActivityState::Idle);
            assert!(parent_after.waiting_on.is_empty());
        }

        /// t4: an update event (`AgentEvent::SessionActivityChanged`) is emitted when a reminder
        /// is added AFTER the child's turn has ended (not only at turn edges), and propagates to
        /// the parent's view.
        #[tokio::test]
        async fn t4_update_event_emitted_when_reminder_added_after_turn_ended() {
            let (_scratch, mut a) = agents_with(true).await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let tap = ActivityTap::spawn(ActivityTap(tx));
            a.rt.subscribe::<ActivityTap, AgentEvent>(&tap).await;

            let parent = SessionId::new();
            a.session(Some(parent), None, None, (None, None))
                .await
                .unwrap();
            let child = kid(&mut a, parent, "worker").await;

            // Child runs and finishes its turn -> becomes idle.
            let t1 = TurnId::new();
            a.running.insert(child);
            a.emit_activity_changed(child).await;
            a.turn_finished(child, t1, "end_turn").await;
            let _ = drain_activity_events(&mut rx).await;
            assert_eq!(act_of(&a, child).await.activity, SessionActivityState::Idle);

            // Add a reminder AFTER the turn has already ended (no turn running).
            a.handle_reminder_event(ReminderEvent::Set {
                session: child,
                id: "r7".into(),
                message: "follow up later".into(),
                set_at: 1_700_000_000,
                fires_at: 1_700_000_120,
                seconds: 120,
            })
            .await;

            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, act, w)| *s == child
                    && *act == SessionActivityState::Waiting
                    && w.len() == 1
                    && w[0].kind == WaitingKind::Reminder
                    && w[0].id == "r7"
                    && w[0].due_ms == Some(1_700_000_120_000)),
                "expected SessionActivityChanged(Waiting, r7) for child: {events:?}"
            );
            assert!(
                events.iter().any(|(s, act, w)| *s == parent
                    && *act == SessionActivityState::Waiting
                    && w.len() == 1
                    && w[0].kind == WaitingKind::Child
                    && w[0].id == child.to_string()),
                "expected propagated SessionActivityChanged(Waiting, child) for parent: {events:?}"
            );

            // Cancel reminder -> Idle emitted for both child and parent.
            a.handle_reminder_event(ReminderEvent::Cancelled {
                session: child,
                id: "r7".into(),
            })
            .await;
            let events = drain_activity_events(&mut rx).await;
            assert!(
                events.iter().any(|(s, act, w)| *s == child
                    && *act == SessionActivityState::Idle
                    && w.is_empty()),
                "expected Idle for child on cancel: {events:?}"
            );
            assert!(
                events.iter().any(|(s, act, w)| *s == parent
                    && *act == SessionActivityState::Idle
                    && w.is_empty()),
                "expected Idle for parent on cancel: {events:?}"
            );
            tap.kill();
        }

        /// Wire compatibility: old payloads lacking `activity` / `waiting_on` deserialize via
        /// `#[serde(default)]`, and new payloads serialize the exact expected JSON wire shape.
        #[test]
        fn wire_activity_and_waiting_on_serde_round_trip() {
            let legacy = serde_json::json!({
                "state": { "state": "idle" },
                "last_active": null,
                "turn_started_at": null,
                "jobs": 0,
                "ptys": 0,
                "children": 0,
                "asks": null,
                "live": false
            });
            let decoded: SessionActivity = serde_json::from_value(legacy).unwrap();
            assert_eq!(decoded.activity, SessionActivityState::Idle);
            assert!(decoded.waiting_on.is_empty());

            let item = WaitingItem {
                kind: WaitingKind::Reminder,
                id: "r1".into(),
                label: "check build".into(),
                due_ms: Some(1_700_000_300_000),
            };
            let v = serde_json::to_value(&item).unwrap();
            assert_eq!(
                v,
                serde_json::json!({
                    "kind": "reminder",
                    "id": "r1",
                    "label": "check build",
                    "due_ms": 1_700_000_300_000u64
                })
            );
            let job_item = WaitingItem {
                kind: WaitingKind::Job,
                id: "j1".into(),
                label: "cargo test".into(),
                due_ms: None,
            };
            let jv = serde_json::to_value(&job_item).unwrap();
            assert_eq!(
                jv,
                serde_json::json!({
                    "kind": "job",
                    "id": "j1",
                    "label": "cargo test"
                })
            );
            assert!(jv.get("due_ms").is_none(), "due_ms omitted when None");
        }
    }

    struct NoTestKeychain;

    impl secrets::envelope::Keychain for NoTestKeychain {
        fn read(&self, _: &Path) -> anyhow::Result<Option<[u8; 32]>> {
            Ok(None)
        }
        fn write(&self, _: &Path, _: &[u8; 32]) -> anyhow::Result<()> {
            anyhow::bail!("no keychain in tests")
        }
    }

    /// Delayed unseal after supervisor/Auth startup wires `Auth.vault`, `Auth.oauth` grants, and
    /// `Auth.gateways` live so replicated OAuth grants and providers become usable without restart.
    #[tokio::test]
    async fn delayed_unseal_after_supervisor_start_makes_oauth_providers_usable() {
        const PW: &str = "correct-horse-battery-staple";
        let (_scratch, mut a) = agents().await;
        a.configured = configured(a.auth.clone());
        let data_dir = a.rt.data_dir.clone();

        // Populate a vault with a replicated Anthropic OAuth grant, a Cursor OAuth grant (no env
        // fallback), and a custom gateway key, then protect it with a test password seal.
        {
            let gate =
                secrets::seal::Gate::boot_with(&data_dir, secrets::KeyStore::File, &NoTestKeychain)
                    .await
                    .unwrap();
            let v = gate.require().unwrap();
            let store = oauth::Store::new(&data_dir).with_grants(Some(v.clone()));
            for ns in ["anthropic", "openai", "cursor"] {
                store
                    .save(
                        ns,
                        &oauth::Tokens {
                            access_token: format!("{ns}-replicated-token"),
                            refresh_token: Some(format!("{ns}-refresh")),
                            expires_at: 4_102_444_800,
                            account_id: Some("acct-1".into()),
                        },
                    )
                    .await
                    .unwrap();
            }
            v.set("mygw", "gw-secret-key", None, "test").await.unwrap();
            std::fs::write(
                data_dir.join("providers.yaml"),
                "mygw:\n  base_url: https://gw.example/v1/\n",
            )
            .unwrap();
            gate.add_password(secrets::Zeroizing::new(PW.into()))
                .await
                .unwrap();
        }

        // Reboot sealed: simulates an engine booting with a sealed vault.
        let gate =
            secrets::seal::Gate::boot_with(&data_dir, secrets::KeyStore::Auto, &NoTestKeychain)
                .await
                .unwrap();
        assert!(gate.is_sealed());

        // Start supervisor Auth + Agents actor while the vault is still sealed.
        let auth = a.auth.clone();
        let pred = a.configured.clone();
        let agents_actor = Agents::spawn(a);
        assert!(auth.vault().is_none());
        assert!(auth.oauth.load("anthropic").is_none());
        assert!(!auth.login("anthropic"));
        assert!(!pred("cursor"), "cursor has no env key and vault is sealed");
        assert!(auth.gateway("mygw").is_none());

        let shutdown = tokio_util::sync::CancellationToken::new();
        let watcher = tokio::spawn(watch_vault_unseal(
            gate.subscribe(),
            auth.clone(),
            data_dir.clone(),
            shutdown.clone(),
            Some(agents_actor.clone()),
        ));
        tokio::task::yield_now().await;
        assert!(
            !watcher.is_finished(),
            "watcher parks while vault is sealed"
        );

        // Unseal after startup: watcher must pick up the vault without any restart.
        gate.unseal_password(secrets::Zeroizing::new(PW.into()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), watcher)
            .await
            .expect("watcher woke on unseal")
            .unwrap();

        assert!(auth.vault().is_some());
        let grant = auth
            .oauth
            .load("anthropic")
            .expect("replicated anthropic OAuth grant readable after unseal");
        assert_eq!(grant.access_token, "anthropic-replicated-token");
        assert!(auth.login("anthropic"));
        assert!(pred("anthropic"));
        assert!(pred("cursor"), "cursor OAuth provider now configured");
        assert_eq!(
            auth.gateway("mygw").map(|g| g.key),
            Some("gw-secret-key".to_owned()),
            "custom gateway loaded after unseal"
        );
        // Provider & model listing on the live Agents actor includes the OAuth providers.
        let rows = agents_actor.ask(crate::ListProviders).await.unwrap();
        let ant = rows.iter().find(|r| r.name == "anthropic").unwrap();
        assert!(ant.configured && ant.supports_login, "{ant:?}");
        let cur = rows.iter().find(|r| r.name == "cursor").unwrap();
        assert!(cur.configured && cur.supports_login, "{cur:?}");
        let models = agents_actor.ask(crate::ListModels).await.unwrap();
        assert!(
            models.iter().any(|m| m.provider == "anthropic"),
            "model list includes anthropic after delayed unseal"
        );
        assert!(
            models.iter().any(|m| m.provider == "openai"),
            "model list includes openai after delayed unseal"
        );
        agents_actor.kill();
    }

    /// Late vault unseal re-resolves every configured role model (title, polish,
    /// subagent, vision, escalate, approval, knowledge_harvester) that was `None`
    /// while sealed, clears `vision_error`, and never overwrites a role that
    /// already resolved before unseal.
    #[tokio::test]
    async fn late_unseal_backfills_every_role_model() {
        const PW: &str = "correct-horse-battery-staple";
        const MODEL_BARE: &str = "vault-only-eye";
        const MODEL_FULL: &str = "mygw/vault-only-eye";

        let scratch = crate::test_dir("late-unseal-roles");
        let data_dir = scratch.path().to_path_buf();

        // Populate a password-sealed vault with a custom gateway key `mygw`
        // (no env fallback) and a catalog entry serving `vault-only-eye` with image support.
        {
            let gate =
                secrets::seal::Gate::boot_with(&data_dir, secrets::KeyStore::File, &NoTestKeychain)
                    .await
                    .unwrap();
            let v = gate.require().unwrap();
            v.set("mygw", "gw-secret-key", None, "test").await.unwrap();
            std::fs::write(
                data_dir.join("providers.yaml"),
                "mygw:\n  base_url: https://gw.example/v1/\n",
            )
            .unwrap();
            let models_json = serde_json::json!({
                "mygw": {
                    "id": "mygw",
                    "name": "My Vault Gateway",
                    "models": {
                        MODEL_BARE: {
                            "id": MODEL_BARE,
                            "name": MODEL_BARE,
                            "limit": { "context": 100_000, "output": 4_096 },
                            "image": true
                        }
                    }
                },
                "already": {
                    "id": "already",
                    "name": "Already Resolved",
                    "models": {
                        "preset": {
                            "id": "preset",
                            "name": "preset",
                            "limit": { "context": 100_000, "output": 4_096 },
                            "image": true
                        }
                    }
                }
            });
            std::fs::write(data_dir.join("models.json"), models_json.to_string()).unwrap();
            gate.add_password(secrets::Zeroizing::new(PW.into()))
                .await
                .unwrap();
        }

        // Re-boot sealed: `mygw` is NOT configured while the vault is sealed.
        let gate =
            secrets::seal::Gate::boot_with(&data_dir, secrets::KeyStore::Auto, &NoTestKeychain)
                .await
                .unwrap();
        assert!(gate.is_sealed());

        // Build `Runtime` with `[voice] polish_model = "vault-only-eye"` and every
        // `AgentConfig` role pointing at `vault-only-eye`.
        let fig = figment::Figment::new().merge(figment::providers::Serialized::defaults(
            serde_json::json!({
                "voice": { "polish_model": MODEL_BARE }
            }),
        ));
        let rt = Runtime::new(fig, data_dir.clone());
        let mut a = bare_agents(rt, None, false).await;
        a.configured = configured(a.auth.clone());
        a.catalog = Arc::new(load_catalog(&data_dir, &a.auth));
        assert!(
            !(a.configured)("mygw"),
            "mygw has no env fallback and vault is sealed"
        );

        let mut cfg = (*a.cfg).clone();
        cfg.title_model = Some(MODEL_BARE.into());
        cfg.subagents.model = Some(MODEL_BARE.into());
        cfg.vision_model = Some(MODEL_BARE.into());
        cfg.escalate_model = Some(MODEL_BARE.into());
        cfg.approval_model = Some(MODEL_BARE.into());
        cfg.knowledge_harvester_model = Some(MODEL_BARE.into());
        a.cfg = Arc::new(cfg);

        // Verify what the shared boot helper produces while sealed: strict roles
        // resolve to None (with vision_error set), and bare-resolve roles have no provider.
        let (voice_polish_model, _, _) = voice_polish_config(&a.rt);
        let sealed_boot = resolve_role_models(
            &a.catalog,
            &*a.configured,
            &a.cfg,
            voice_polish_model.as_deref(),
            false,
        );
        assert!(sealed_boot.vision.is_none());
        assert!(sealed_boot.vision_error.is_some());
        assert!(sealed_boot.escalate.is_none());
        assert!(sealed_boot.approval.is_none());
        assert!(sealed_boot.title.as_ref().unwrap().provider.is_none());
        assert!(sealed_boot.polish.as_ref().unwrap().provider.is_none());
        assert!(sealed_boot.subagent.as_ref().unwrap().provider.is_none());
        assert!(
            sealed_boot
                .knowledge_harvester
                .as_ref()
                .unwrap()
                .provider
                .is_none()
        );

        // Start the Agents actor while sealed with all 7 role slots `None` (and
        // `vision_error` populated from the sealed boot attempt).
        a.vision_error = sealed_boot.vision_error;
        let auth = a.auth.clone();
        let agents_actor = Agents::spawn(a);

        // Assert every role is None while sealed.
        assert!(agents_actor.ask(GetTitleModel).await.unwrap().is_none());
        assert!(agents_actor.ask(GetPolishModel).await.unwrap().is_none());
        assert!(agents_actor.ask(GetSubagentModel).await.unwrap().is_none());
        assert!(agents_actor.ask(GetVisionModel).await.unwrap().is_none());
        assert!(
            agents_actor
                .ask(GetEscalateModel)
                .await
                .unwrap()
                .model
                .is_none()
        );
        assert!(
            agents_actor
                .ask(crate::GetApprovalModel)
                .await
                .unwrap()
                .model
                .is_none()
        );
        assert!(
            agents_actor
                .ask(crate::GetKnowledgeHarvesterModel)
                .await
                .unwrap()
                .is_none()
        );

        let shutdown = tokio_util::sync::CancellationToken::new();
        let watcher = tokio::spawn(watch_vault_unseal(
            gate.subscribe(),
            auth.clone(),
            data_dir.clone(),
            shutdown.clone(),
            Some(agents_actor.clone()),
        ));
        tokio::task::yield_now().await;
        assert!(!watcher.is_finished(), "watcher parks while sealed");

        // Unseal: VaultUnsealed reloads catalog & backfills every role model.
        gate.unseal_password(secrets::Zeroizing::new(PW.into()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), watcher)
            .await
            .expect("watcher woke on unseal")
            .unwrap();

        assert_eq!(
            agents_actor.ask(GetTitleModel).await.unwrap().map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "title_model backfilled on unseal"
        );
        assert_eq!(
            agents_actor
                .ask(GetPolishModel)
                .await
                .unwrap()
                .map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "polish_model backfilled on unseal"
        );
        assert_eq!(
            agents_actor
                .ask(GetSubagentModel)
                .await
                .unwrap()
                .map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "subagent_model backfilled on unseal"
        );
        assert_eq!(
            agents_actor
                .ask(GetVisionModel)
                .await
                .unwrap()
                .map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "vision_model backfilled on unseal"
        );
        assert_eq!(
            agents_actor
                .ask(GetEscalateModel)
                .await
                .unwrap()
                .model
                .map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "escalate_model backfilled on unseal"
        );
        assert_eq!(
            agents_actor
                .ask(crate::GetApprovalModel)
                .await
                .unwrap()
                .model
                .map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "approval_model backfilled on unseal"
        );
        assert_eq!(
            agents_actor
                .ask(crate::GetKnowledgeHarvesterModel)
                .await
                .unwrap()
                .map(|m| m.id),
            Some(MODEL_FULL.to_owned()),
            "knowledge_harvester_model backfilled on unseal"
        );
        agents_actor.kill();

        // Also verify: (a) a sealed-boot bare pass-through upgrades to the
        // configured provider on unseal, and (b) a role that already resolved
        // before unseal is never overwritten.
        let fig = figment::Figment::new().merge(figment::providers::Serialized::defaults(
            serde_json::json!({
                "voice": { "polish_model": MODEL_BARE }
            }),
        ));
        let rt = Runtime::new(fig, data_dir.clone());
        let mut b = bare_agents(rt, None, false).await;
        b.configured = configured(b.auth.clone());
        b.catalog = Arc::new(load_catalog(&data_dir, &b.auth));
        let mut cfg = (*b.cfg).clone();
        cfg.title_model = Some(MODEL_BARE.into());
        cfg.subagents.model = Some(MODEL_BARE.into());
        cfg.vision_model = Some(MODEL_BARE.into());
        cfg.escalate_model = Some(MODEL_BARE.into());
        cfg.approval_model = Some(MODEL_BARE.into());
        cfg.knowledge_harvester_model = Some(MODEL_BARE.into());
        b.cfg = Arc::new(cfg);

        // Simulate boot while sealed: bare pass-through in title/polish/subagent/harvester,
        // None in vision/escalate/approval, PLUS a pre-resolved model in subagent_model.
        let sealed =
            resolve_role_models(&b.catalog, &*b.configured, &b.cfg, Some(MODEL_BARE), false);
        *b.title_model.write().unwrap() = sealed.title;
        *b.polish_model.write().unwrap() = sealed.polish;
        *b.subagent_model.write().unwrap() =
            Some(b.catalog.resolve("already/preset", &|_| true).unwrap());
        *b.vision_model.write().unwrap() = sealed.vision;
        b.vision_error = sealed.vision_error;
        *b.escalate_model.write().unwrap() = sealed.escalate;
        *b.approval_model.write().unwrap() = sealed.approval;
        *b.knowledge_harvester_model.write().unwrap() = sealed.knowledge_harvester;

        // Apply the already-unsealed vault & trigger backfill.
        b.auth.apply_vault(&data_dir, gate.require().unwrap());
        b.reload_catalog().await;
        b.backfill_role_models();

        assert_eq!(
            b.title_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some(MODEL_FULL),
            "bare pass-through title_model upgraded after unseal"
        );
        assert_eq!(
            b.polish_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some(MODEL_FULL),
            "bare pass-through polish_model upgraded after unseal"
        );
        assert_eq!(
            b.subagent_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some("already/preset"),
            "already-resolved subagent_model must not be overwritten"
        );
        assert_eq!(
            b.vision_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some(MODEL_FULL),
        );
        assert!(
            b.vision_error.is_none(),
            "vision_error cleared after backfill"
        );
        assert_eq!(
            b.escalate_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some(MODEL_FULL),
        );
        assert_eq!(
            b.approval_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some(MODEL_FULL),
        );
        assert_eq!(
            b.knowledge_harvester_model
                .read()
                .unwrap()
                .as_ref()
                .map(|r| r.id.as_str()),
            Some(MODEL_FULL),
        );
        b.store.close().await;
    }

    /// A poll-counting wrapper proving a waiting task is genuinely parked (never polled again
    /// while time advances).
    struct PollCounted<F> {
        inner: std::pin::Pin<Box<F>>,
        polls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl<F: Future> Future for PollCounted<F> {
        type Output = F::Output;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            self.polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.as_mut().poll(cx)
        }
    }

    /// When a sealed vault never unseals, the watcher stays parked with zero CPU spin / repeated
    /// work, nothing panics, and file `/login` (and env) paths keep working.
    #[tokio::test]
    async fn never_unsealed_vault_stays_on_env_login_path() {
        const PW: &str = "correct-horse-battery-staple";
        let scratch = crate::test_dir("never-unsealed");
        let dir = scratch.path().to_path_buf();

        // Build a password-sealed vault on real time (Argon2id), then pause time to assert no
        // busy loop or timer wakeups occur while the vault stays sealed.
        {
            let gate =
                secrets::seal::Gate::boot_with(&dir, secrets::KeyStore::File, &NoTestKeychain)
                    .await
                    .unwrap();
            gate.add_password(secrets::Zeroizing::new(PW.into()))
                .await
                .unwrap();
        }
        let gate = secrets::seal::Gate::boot_with(&dir, secrets::KeyStore::Auto, &NoTestKeychain)
            .await
            .unwrap();
        assert!(gate.is_sealed());

        // Write a file-based `/login` grant on disk for `cursor` (no env fallback).
        let auth = Auth::stub(&dir);
        let pred = configured(auth.clone());
        auth.oauth
            .save(
                "cursor",
                &oauth::Tokens {
                    access_token: "file-login-token".into(),
                    refresh_token: None,
                    expires_at: 4_102_444_800,
                    account_id: None,
                },
            )
            .await
            .unwrap();

        tokio::time::pause();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fut = PollCounted {
            inner: Box::pin(watch_vault_unseal(
                gate.subscribe(),
                auth.clone(),
                dir.clone(),
                shutdown.clone(),
                None,
            )),
            polls: polls.clone(),
        };
        let handle = tokio::spawn(fut);
        tokio::task::yield_now().await;
        let initial_polls = polls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(initial_polls, 1, "parked after one initial poll");

        // Advance simulated time by 6 hours in chunks; watcher must never spin or wake.
        for _ in 0..12 {
            tokio::time::advance(Duration::from_secs(1800)).await;
            tokio::task::yield_now().await;
        }
        assert!(!handle.is_finished(), "watcher still parked while sealed");
        assert_eq!(
            polls.load(std::sync::atomic::Ordering::SeqCst),
            initial_polls,
            "zero repeated polls across 6 hours of simulated time"
        );

        // File `/login` path still works with no vault; vault remains None.
        assert!(auth.vault().is_none());
        assert_eq!(
            auth.oauth.load("cursor").map(|t| t.access_token),
            Some("file-login-token".to_owned())
        );
        assert!(auth.login("cursor"));
        assert!(pred("cursor"));

        // Clean exit on shutdown.
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("watcher exits cleanly on shutdown")
            .unwrap();
    }
