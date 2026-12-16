use super::*;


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
                            plan_type: None,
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
                    plan_type: None,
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
