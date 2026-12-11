use super::*;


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
