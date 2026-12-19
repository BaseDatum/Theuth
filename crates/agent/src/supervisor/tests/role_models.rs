use super::*;


    /// 183 Z3-R2 (M4): a child gets the stricter of its requested cap and the spawner's
    /// ceiling as its own, native or external (an external harness reads it in its brief); an
    /// owner override (`exceed`) lets an explicit request stand; `destructive` is no cap.
    #[test]
    fn a_child_takes_the_spawners_ceiling_unless_the_owner_lets_it_exceed() {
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
        assert_eq!(
            child_cap(Some(Mutating), Some(ReadOnly), false),
            Some(ReadOnly)
        );
        assert_eq!(child_cap(Some(Destructive), None, false), None);
        assert_eq!(child_cap(None, None, false), None);
        assert_eq!(
            child_cap(Some(Mutating), Some(ReadOnly), true),
            Some(Mutating)
        );
        assert_eq!(child_cap(Some(Destructive), Some(ReadOnly), true), None);
        assert_eq!(child_cap(None, Some(ReadOnly), true), Some(ReadOnly));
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

    /// 148 E2 (01a25742): in a desk session, both the system prompt (`ShowPrompt`)
    /// and the `spawn_subagent` tool description (via `ToolRegistry::ListTools`)
    /// name the exact model and effort a child actually gets when `model`/`effort`
    /// are omitted, generated from the same resolver `Agents::session` uses; non-desk
    /// sessions keep naming the user's subagent default.
    ///
    /// Starts the process-global tools registry, so it runs under
    /// [`crate::with_test_registry`]: a concurrent registry-starting test
    /// otherwise races it for the registry name (`start` fails).
    #[test]
    fn desk_prompt_and_spawn_tool_match_actual_child_model_and_non_desk_keeps_subagent_default() {
        crate::with_test_registry(desk_prompt_and_spawn_tool_match_actual_child_model_body());
    }

    async fn desk_prompt_and_spawn_tool_match_actual_child_model_body() {
        let (_scratch, mut a) = agents().await;
        let dir = a.rt.data_dir.clone();
        a.catalog = Arc::new(effort_catalog(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testvis");
        a.default_model = "testvis/think".into();
        let store = a.store.clone();
        let rt = a.rt.clone();
        let defaults_view = a.child_defaults_view();
        let agents = Agents::spawn(a);

        // Register a live ToolRegistry with SpawnSubagentTool wired to the same ChildDefaultsView.
        struct AllowAll;
        impl tools::CommunicationAccess for AllowAll {
            fn enabled(&self, _: SessionId) -> bool {
                true
            }
            fn generation(&self, _: SessionId) -> Option<tools::CancellationToken> {
                Some(tools::CancellationToken::new())
            }
        }
        let registry = tools::registry::start(&rt).await.unwrap();
        let _ = registry
            .ask(tools::InstallCommunicationAccess(Arc::new(AllowAll)))
            .await;
        let _ = registry
            .ask(RegisterTool(Arc::new(SpawnSubagentTool {
                data_dir: dir.clone(),
                nodes: Nodes::default(),
                child_defaults: Some(defaults_view),
            })))
            .await;

        let spawn_spec = |session: SessionId| {
            let registry = registry.clone();
            async move {
                registry
                    .ask(ListTools(Some(session)))
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|s| s.name == "spawn_subagent")
                    .expect("spawn_subagent listed")
            }
        };
        let spawn_child_model_and_effort = |parent: SessionId| {
            let agents = agents.clone();
            let store = store.clone();
            async move {
                let (_, child, _) = agents
                    .ask(SpawnChild {
                        parent,
                        name: None,
                        role: None,
                        task: "extract".into(),
                        agent: None,
                        cwd: None,
                        model: None,
                        effort: None,
                        cap: None,
                        skills: Vec::new(),
                        call_id: String::new(),
                        progress: false,
                        profiles: None,
                    })
                    .await
                    .unwrap();
                let row = store.session(child).await.unwrap().unwrap();
                (row.model, row.effort)
            }
        };

        // Configure user's subagent defaults: `testvis/think` at effort `high`.
        agents
            .ask(SetSubagentModel {
                model: Some("testvis/think".into()),
            })
            .await
            .unwrap();
        agents
            .ask(SetSubagentEffort {
                effort: Some("high".into()),
            })
            .await
            .unwrap();

        // 1. Desk with agent model `testvis/blind` (no reasoning effort support -> F6 drops effort).
        let desk_blind = new_root(&agents).await;
        agents
            .ask(SetDeskModel {
                session: desk_blind,
                model: Some("testvis/blind".into()),
                effort: None,
            })
            .await
            .unwrap();
        let (actual_model, actual_effort) = spawn_child_model_and_effort(desk_blind).await;
        assert_eq!(actual_model, "testvis/blind");
        assert_eq!(actual_effort, None);

        let prompt = agents
            .ask(ShowPrompt {
                session: Some(desk_blind),
            })
            .await
            .unwrap();
        assert!(
            prompt.contains("\nSubagent default model: testvis/blind (this desk's model;"),
            "{prompt}"
        );
        assert!(
            !prompt.contains("testvis/think"),
            "desk prompt must not claim the user's subagent model applies: {prompt}"
        );
        assert!(
            !prompt.contains("the user's subagent defaults apply"),
            "desk guidance must not claim the user's subagent defaults apply: {prompt}"
        );

        let spec = spawn_spec(desk_blind).await;
        assert!(
            spec.description
                .contains("omitting `model` and `effort` starts it on testvis/blind (this desk's model)"),
            "{}",
            spec.description
        );
        assert!(
            !spec.description.contains("testvis/think"),
            "{}",
            spec.description
        );
        assert!(
            spec.schema["properties"]["model"]["description"]
                .as_str()
                .unwrap()
                .contains("default: testvis/blind (this desk's model)"),
            "{}",
            spec.schema
        );

        // 2. Desk with agent model `testvis/think` and agent effort `low` (overrides user subagent `high`).
        let desk_low = new_root(&agents).await;
        agents
            .ask(SetDeskModel {
                session: desk_low,
                model: Some("testvis/think".into()),
                effort: Some("low".into()),
            })
            .await
            .unwrap();
        let (actual_model, actual_effort) = spawn_child_model_and_effort(desk_low).await;
        assert_eq!(actual_model, "testvis/think");
        assert_eq!(actual_effort.as_deref(), Some("low"));

        let prompt_low = agents
            .ask(ShowPrompt {
                session: Some(desk_low),
            })
            .await
            .unwrap();
        assert!(
            prompt_low.contains(
                "\nSubagent default model: testvis/think, effort low (this desk's setting;"
            ),
            "{prompt_low}"
        );
        let spec_low = spawn_spec(desk_low).await;
        assert!(
            spec_low.description.contains(
                "omitting `model` and `effort` starts it on testvis/think at effort low (this desk's setting)"
            ),
            "{}",
            spec_low.description
        );

        // 2b. Parallel stream forked from `desk_low` matches its desk in spawn, prompt, and tool spec.
        store.set_desk(desk_low, Some("research")).await.unwrap();
        store
            .set_session_memory(desk_low, MemoryMode::Log)
            .await
            .unwrap();
        let stream = agents
            .ask(ForkStream {
                desk: desk_low,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let (stream_child_model, stream_child_effort) = spawn_child_model_and_effort(stream).await;
        assert_eq!(stream_child_model, "testvis/think");
        assert_eq!(stream_child_effort.as_deref(), Some("low"));
        let prompt_stream = agents
            .ask(ShowPrompt {
                session: Some(stream),
            })
            .await
            .unwrap();
        assert!(
            prompt_stream.contains(
                "\nSubagent default model: testvis/think, effort low (this desk's setting;"
            ),
            "{prompt_stream}"
        );
        let spec_stream = spawn_spec(stream).await;
        assert_eq!(spec_stream.description, spec_low.description);
        assert_eq!(spec_stream.schema, spec_low.schema);

        // 3. Bare desk (agent file names no model/effort): falls through to user's subagent defaults.
        let bare_desk = new_root(&agents).await;
        agents
            .ask(SetDeskModel {
                session: bare_desk,
                model: None,
                effort: None,
            })
            .await
            .unwrap();
        let (bare_model, bare_effort) = spawn_child_model_and_effort(bare_desk).await;
        assert_eq!(bare_model, "testvis/think");
        assert_eq!(bare_effort.as_deref(), Some("high"));
        let prompt_bare = agents
            .ask(ShowPrompt {
                session: Some(bare_desk),
            })
            .await
            .unwrap();
        assert!(
            prompt_bare.contains(
                "\nSubagent default model: testvis/think, effort high (the user's subagent defaults;"
            ),
            "{prompt_bare}"
        );
        let spec_bare = spawn_spec(bare_desk).await;
        assert!(
            spec_bare.description.contains(
                "omitting `model` and `effort` starts it on testvis/think at effort high (the user's subagent defaults)"
            ),
            "{}",
            spec_bare.description
        );

        // 4. Non-desk session keeps naming the user's subagent default.
        let plain = new_root(&agents).await;
        let (plain_model, plain_effort) = spawn_child_model_and_effort(plain).await;
        assert_eq!(plain_model, "testvis/think");
        assert_eq!(plain_effort.as_deref(), Some("high"));
        let prompt_plain = agents
            .ask(ShowPrompt {
                session: Some(plain),
            })
            .await
            .unwrap();
        assert!(
            prompt_plain.contains(
                "\nSubagent default model: testvis/think, effort high (the user's setting;"
            ),
            "{prompt_plain}"
        );
        assert!(
            prompt_plain.contains("the user's subagent defaults apply"),
            "{prompt_plain}"
        );
        let spec_plain = spawn_spec(plain).await;
        assert!(
            spec_plain.description.contains(
                "the user's subagent defaults apply (testvis/think, effort high)"
            ),
            "{}",
            spec_plain.description
        );
        assert!(
            !spec_plain.description.contains("testvis/blind"),
            "{}",
            spec_plain.description
        );

        std::fs::remove_dir_all(&dir).unwrap();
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
    #[cfg(unix)]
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
