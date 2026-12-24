//! Actor startup, topology load and the test/engine constructors.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

/// Open the store, spawn and register the supervisor.
pub async fn start(rt: &Runtime) -> anyhow::Result<()> {
    let mut cfg = agent_config(rt)?;
    // Design doc 30 §12: its own top-level section, carried on `cfg` so the loop sees it.
    if rt.config.contains("surface") {
        cfg.surface = rt.section("surface")?;
    }
    // 109 §10.1: its own top-level section, carried on `cfg` like `surface`.
    if rt.config.contains("durability") {
        cfg.durability = rt.section("durability")?;
    }
    // 125 §6.5: the top-level `advisor:` section (the `surface:` pattern).
    if rt.config.contains("advisor") {
        cfg.advisor = rt.section("advisor")?;
    }
    // 176 A1: the top-level `acp:` section (the `surface:` pattern).
    if rt.config.contains("acp") {
        cfg.acp = rt.section("acp")?;
    }
    // 212 §15: `knowledge.peek`, carried on `cfg` so each session snapshots it.
    cfg.knowledge_peek = rt
        .section::<knowledge::KnowledgeConfig>("knowledge")
        .map_or(true, |k| k.peek);
    let cfg = Arc::new(cfg);
    // 68 §2: `sessions.owner` is this engine's mesh id. The mesh plugin
    // starts after us, so read (or create) the identity file directly.
    let engine = match mesh::identity::Identity::load_or_create(&rt.data_dir.join(mesh::DIR)) {
        Ok(i) => Some(i.id()),
        Err(e) => {
            tracing::warn!("mesh identity unavailable; sessions stay owned by '': {e:#}");
            None
        }
    };
    // 254 P7: each step below is a `startup.json` phase, so a slow `agent` start names its step.
    let store = {
        let _s = platform::startup::scope("agent:sessions-open", "Opening sessions");
        Store::open(&rt.data_dir.join("sessions.sqlite"), engine).await?
    };
    // 51 §6.4: calls a previous process left open can never settle.
    let unresolve = platform::startup::scope("agent:unresolve", "Settling open calls");
    let unresolved = store.unresolve_open_calls().await;
    drop(unresolve);
    match unresolved {
        Ok(n) if n > 0 => tracing::info!("accounting: {n} open call(s) marked unresolved"),
        Ok(_) => {}
        Err(e) => tracing::error!("accounting restart: {e:#}"),
    }
    // 68 decision 8: `projects`/`cost_owners` ride the record replica, which
    // starts after us.
    {
        let rt2 = rt.clone();
        let store = store.clone();
        tokio::spawn(async move {
            if rt2
                .lookup_when::<replica::Replica>(replica::REPLICA_ACTOR)
                .await
                .is_none()
            {
                return;
            }
            match store.replicate_records().await {
                Ok((n, handle)) => {
                    tracing::info!(
                        "accounting: projects/cost_owners replicated ({n} row(s) announced)"
                    );
                    crate::projects::watch(rt2.clone(), &handle);
                    crate::rpc_suffixes::watch(rt2, handle);
                }
                Err(e) => tracing::info!("accounting: replication unavailable ({e}); local only"),
            }
        });
    }
    // 136 §2.1: knowledge's consolidation gate — "is this session an unattended
    // root (the dreaming routine) or the owner's own root (no parent, no desk)?"
    // answered from `sessions`. Knowledge starts before us; wait for its actor.
    {
        let rt2 = rt.clone();
        let store = store.clone();
        tokio::spawn(async move {
            if let Some(k) = rt2
                .lookup_when::<knowledge::KnowledgeActor>(knowledge::KNOWLEDGE_ACTOR)
                .await
            {
                let _ = k
                    .ask(knowledge::RegisterConsolidator(Arc::new(
                        StoreConsolidator(store),
                    )))
                    .await;
            }
        });
    }
    // 51 §4.5: scratch dirs of dead processes, proven free by their lock.
    tokio::task::spawn_blocking(|| {
        let swept = crate::private::sweep_stale();
        if swept > 0 {
            tracing::info!("private: {swept} stale scratch dir(s) removed");
        }
    });
    // Plugins start in order and `secrets` precedes `agent`, so the seal gate
    // is installed by now (open or sealed) or the vault permanently failed.
    let mut vault_rx = secrets::watch_now().await;
    let (vault, waiting_unseal) = match vault_rx.borrow_and_update().clone() {
        secrets::VaultState::Unsealed(v) => (Some(v), false),
        secrets::VaultState::Sealed => {
            tracing::info!("agent: vault sealed; waiting for unseal");
            (None, true)
        }
        secrets::VaultState::Unavailable => {
            tracing::error!(
                "secrets vault unavailable; provider keys come from the environment and /login only"
            );
            (None, false)
        }
    };
    let gateways = crate::providers::load(&rt.data_dir, vault.as_deref());
    let auth = Auth {
        oauth: oauth::Store::new(&rt.data_dir)
            .with_grants(vault.clone().map(|v| v as Arc<dyn oauth::Grants>)),
        vault: Arc::new(RwLock::new(vault)),
        gateways: Arc::new(RwLock::new(gateways)),
        instances: Arc::new(RwLock::new(crate::providers::accounts(&rt.data_dir))),
        aws_profile: Arc::new(parking_lot::RwLock::new(cfg.aws_profile.clone())),
        openrouter: Arc::new(cfg.openrouter.clone()),
        pause_all: Some(rt.pause_all_gate()),
    };
    auth.oauth.migrate_files().await;
    {
        let instances = auth.instances.clone();
        let shutdown = rt.shutdown.clone();
        auth.oauth.spawn_refresher(
            move || {
                let mut list: Vec<oauth::Provider> = oauth::PROVIDERS.to_vec();
                let map = instances.read().unwrap_or_else(|e| e.into_inner());
                list.extend(map.iter().map(|(ns, kind)| oauth::instance(kind, ns)));
                list
            },
            async move { shutdown.cancelled().await },
        );
    }
    crate::limits::LimitsHub::global().start(rt, auth.clone()); // 160:LIM pollers
    crate::claude_code::start(&rt.data_dir, auth.clone(), rt.shutdown.clone());
    // A harness-wide ceiling on Python workers (08 §9), decoupled from the
    // per-tree child caps (01 §2.6); lazy, so idle trees cost nothing.
    // On iOS (or with `--features inproc-monty`), workers run on dedicated
    // 6 MiB OS threads inside this process (no `current_exe()` subprocess).
    #[cfg(any(target_os = "ios", feature = "inproc-monty"))]
    let pool = Some(repl::open_inproc_pool(if cfg!(target_os = "ios") {
        2
    } else {
        repl::REPL_POOL_MAX
    }));
    #[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
    let pool = match std::env::current_exe() {
        Ok(exe) => repl::open_pool(&exe, repl::REPL_POOL_MAX).await,
        Err(e) => {
            tracing::warn!("cannot locate own executable ({e}); python runtime disabled");
            None
        }
    };
    {
        let spill_dir = rt.data_dir.join("spill");
        tokio::task::spawn_blocking(move || {
            spill::sweep(&spill_dir, Duration::from_secs(7 * 24 * 3600));
        });
    }
    let catalog = Arc::new(load_catalog(&rt.data_dir, &auth));
    let configured = configured(auth.clone());
    let (voice_polish_model, voice_polish_effort, voice_polish_enabled) = voice_polish_config(rt);
    let ResolvedRoleModels {
        title: title_model,
        polish: polish_model,
        subagent: subagent_model,
        vision: vision_model,
        vision_error,
        escalate: escalate_model,
        approval: approval_model,
        knowledge_harvester: knowledge_harvester_model,
    } = resolve_role_models(
        &catalog,
        &*configured,
        &cfg,
        voice_polish_model.as_deref(),
        true,
    );
    // 194: the side-call roles' own efforts; one its model does not take is dropped at call time.
    let role_efforts = crate::loop_::RoleEfforts {
        title: cfg.title_effort.clone(),
        vision: cfg.vision_effort.clone(),
        escalate: cfg.escalate_effort.clone(),
        approval: cfg.approval_effort.clone(),
        polish: voice_polish_effort,
        knowledge_harvester: cfg.knowledge_harvester_effort.clone(),
    };
    let nodes = Nodes::default();
    // 50 §2.1: the switch and where it came from; every persisted root and
    // parent link root-first, so the registry's synchronous view never sees
    // a dangling ancestor; then restart accounting (§7: nothing re-runs).
    let source = if std::env::var_os("THEUTH_AGENT__COMMUNICATION").is_some() {
        "env"
    } else if rt.config.contains("agent.communication") {
        "config"
    } else {
        "default"
    };
    // 183 §6.1 (D3, D6): absent → on once this engine has a paired machine (source `mesh`),
    // re-evaluated on mesh events ([`Agents::mesh_default`]); an explicit value wins.
    let mut has_peers = None;
    let (enabled, source) = match cfg.communication {
        Some(on) => (on, source),
        None => {
            let paired = match mesh::paired_count() {
                Some(n) => n > 0,
                None => mesh::has_stored_peers(&rt.data_dir).await,
            };
            has_peers = Some(paired);
            (paired, if paired { "mesh" } else { source })
        }
    };
    let communication = SharedPolicy::new(Policy::new(enabled, source));
    {
        let _s = platform::startup::scope("agent:topology", "Loading the session tree");
        load_topology(&store, &communication).await;
    }
    // 179 D8: paused agents' trees are held from the start — before the
    // reminders re-arm and spared results go — and what was sent to them
    // stays `accepted` for the un-pause (the restart accounting spares it).
    let boot_paused = {
        let _s = platform::startup::scope("agent:accounting", "Restart accounting");
        pause::boot_accounting_with_peers(&store, &rt.data_dir, has_peers).await
    };
    // 199: this engine's file service, after the restart accounting (its first pass fails
    // the files of the exchanges that failed there); it registers the offers the a2a file
    // route serves through.
    crate::communication::files::service::FileService::new(
        store.clone(),
        rt.data_dir.clone(),
        Some(rt.clone()),
        Arc::new(crate::communication::files::notices::FrontDoor),
    )
    .start(rt.shutdown.clone());
    // 125 §4.14: the Advisors actor loads every link before `resume_scan`
    // (which the activity registration triggers later).
    let advisor_store = store.clone();
    let redact_auth = auth.clone();
    let redact: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(move |text: &str| {
        redact_auth
            .vault()
            .as_deref()
            .map_or_else(|| text.to_owned(), |v| v.redact(text).into_owned())
    });
    // 139 D15 (§5.3): finished-turn journal retention runs where the rows
    // are owned — hourly, `Scope::Here`; the deletes replicate as log rows.
    // ponytail: no config key for the interval (sessionsync's orphan sweep shape).
    {
        let store = store.clone();
        let keep_days = cfg.durability.journal_keep_days;
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut wait = Duration::from_secs(45);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                match store.journal_prune(store::Scope::Here, keep_days).await {
                    Ok(n) if n > 0 => {
                        tracing::info!(
                            "109: pruned {n} finished turn(s) older than {keep_days} days"
                        )
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("109: journal prune: {e:#}"),
                }
                wait = Duration::from_secs(3600);
            }
        });
    }
    // Periodic SQLite WAL checkpoint, incremental vacuum, and PRAGMA optimize.
    {
        let store = store.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut wait = Duration::from_secs(120);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                if let Err(e) = store.maintenance_tick().await {
                    tracing::warn!("store maintenance tick: {e:#}");
                }
                wait = Duration::from_secs(600);
            }
        });
    }
    let client = client(auth.clone())?;
    // 137G R1-1: the bytes/token the preflight learned before this restart.
    crate::tokens::init(&rt.data_dir);
    // 137: one endless service per engine; its pumps restart from the rows
    // once the actor is up (`resume_all` below).
    let endless = Endless::new(
        store.clone(),
        rt.clone(),
        client.clone(),
        auth.clone(),
        catalog.clone(),
        cfg.endless.clone(),
        // R1-D3: the compactor chain's middle link (`agent.endless.model` → title model → session).
        cfg.title_model.clone(),
    );
    // 235: derived local log index over durable `sessions.sqlite` (never private stores).
    // Always open one `LogIndex` at startup (even when `cfg.log.index` is false — it
    // stays `Off` without creating `log.sqlite`) and attach its single sink once so
    // live toggles via `SetLogSettings` never spawn a second writer or orphan the sink.
    let log_scope = platform::startup::scope("agent:log-index", "Opening the log index");
    let log_opened = LogIndex::open(
        rt.data_dir.join("log.sqlite"),
        rt.data_dir.join("sessions.sqlite"),
        cfg.log.clone(),
    )
    .await;
    drop(log_scope);
    let log_index = match log_opened {
        Ok(idx) => {
            store.set_log_sink(idx.sink());
            idx
        }
        Err(e) => {
            tracing::error!("log index open failed; running disabled: {e:#}");
            LogIndex::disabled()
        }
    };
    // 160: the cost cube builds in the background; RPCs answer from memory
    // through `CostService::engine()`, never through this mailbox.
    let costs = CostService::new(
        store.clone(),
        catalog.clone(),
        platform::process::hostname().to_owned(),
    );
    {
        let rt2 = rt.clone();
        costs.spawn(rt.shutdown.clone(), move |ev| {
            let rt = rt2.clone();
            async move { rt.publish(ev).await }
        });
        costs.install();
    }
    let cell_jobs = Arc::new(CellJobs::default());
    #[cfg(not(target_os = "ios"))]
    let idle_stop = Duration::from_secs(cfg.acp.idle_stop_secs);
    let remote_parent: HashMap<SessionId, RemoteParent> = store
        .remote_parents()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("load remote_parents: {e:#}");
            Vec::new()
        })
        .into_iter()
        .map(|(id, session, engine)| (id, RemoteParent { session, engine }))
        .collect();
    register_session_project_resolver(store.clone());
    let watcher_auth = auth.clone();
    let subagent_model = Arc::new(RwLock::new(subagent_model));
    let subagent_effort = Arc::new(RwLock::new(cfg.subagents.effort.clone()));
    let child_defaults = Arc::new(crate::peers::ChildDefaultsView::new(
        subagent_model.clone(),
        subagent_effort.clone(),
        cfg.model.clone(),
        cfg.effort.clone(),
        catalog.clone(),
        configured.clone(),
    ));
    // Sign-ins share the supervisor's `Auth` and waiting logins but never its mailbox.
    let logins = oauth::Logins::default();
    let sign_ins = SignIns::new(
        rt.clone(),
        auth.clone(),
        logins.clone(),
        store.clone(),
        Some(crate::backend::CODEX_ENDPOINT.to_owned()),
    );
    let catalog_refresh = Arc::new(crate::catalog_refresh::CatalogRefreshCoordinator::new(
        rt.data_dir.clone(),
    ));
    let agents = Agents::spawn_with_mailbox(
        Agents {
            rt: rt.clone(),
            logins,
            cursor_models: HashMap::new(),
            codex_models: HashMap::new(),
            codex_models_url: Some(crate::backend::CODEX_ENDPOINT.to_owned()),
            cfg: cfg.clone(),
            default_model: cfg.model.clone(),
            default_effort: cfg.effort.clone(),
            favorite_models: cfg.favorite_models.clone(),
            compact_style: Arc::new(RwLock::new(cfg.compact_style)),
            epochs_settings: Arc::new(parking_lot::RwLock::new(EpochsSettings::from_config(&cfg))),
            title_model: Arc::new(RwLock::new(title_model)),
            polish_model: Arc::new(RwLock::new(polish_model)),
            // 204: `voice.polish_enabled`, default on; unreadable section → on.
            polish_enabled: voice_polish_enabled,
            subagent_model,
            subagent_effort,
            desk_models: HashMap::new(),
            desk_efforts: HashMap::new(),
            stream_owners: HashMap::new(),
            child_defaults: child_defaults.clone(),
            desk_suggestions: HashMap::new(),
            desk_fallbacks: HashMap::new(),
            #[cfg(not(target_os = "ios"))]
            acp_fallbacks: HashMap::new(),
            vision_model: Arc::new(RwLock::new(vision_model)),
            escalate_model: Arc::new(RwLock::new(escalate_model)),
            approval_model: Arc::new(RwLock::new(approval_model)),
            knowledge_harvester_model: Arc::new(RwLock::new(knowledge_harvester_model)),
            role_efforts: Arc::new(parking_lot::RwLock::new(role_efforts)),
            vision_error,
            catalog,
            catalog_generation: 0,
            catalog_refresh: catalog_refresh.clone(),
            catalog_url_override: None,
            pool,
            configured,
            store,
            costs,
            client,
            auth,
            endless: endless.clone(),
            log_index,
            sessions: HashMap::new(),
            attached_terminals: HashMap::new(),
            running: HashSet::new(),
            running_turn_seq: HashMap::new(),
            streams: crate::streams::StreamRegistry::default(),
            #[cfg(not(target_os = "ios"))]
            boot: None,
            last_boot: None,
            draining_sessions: HashMap::new(),
            pending_takeovers: HashMap::new(),
            paused: boot_paused
                .iter()
                .map(|(_, desk)| (*desk, Vec::new()))
                .collect(),
            pausing: HashMap::new(),
            acp_cut: HashSet::new(),
            pause_all_applied: rt.pause_all_state(),
            pause_all_queued: pause_all::load_queued(&rt.data_dir),
            pause_all_held: Vec::new(),
            pause_all_held_persisted: pause_all::load_held(&rt.data_dir),
            pause_all_resume_trees: pause_all::load_resume_trees(&rt.data_dir),
            pause_all_boot_pending: rt.is_paused_all(),
            clock: crate::clock::system_clock(),
            limits: crate::limits::LimitsHub::global().clone(),
            usage_parks: HashMap::new(),
            self_ref: None,
            #[cfg(test)]
            pause_all_abort_before_deliver: false,
            #[cfg(test)]
            pause_all_abort_after_first_queued: false,
            communication: communication.clone(),
            network: network::NetworkState::default(),
            waits: HashMap::new(),
            bound: HashMap::new(),
            turn_text: HashMap::new(),
            delivered: HashMap::new(),
            enqueued: HashSet::new(),
            forwarding: HashMap::new(),
            pools: HashMap::new(),
            child_turns: HashMap::new(),
            queued: HashMap::new(),
            undelivered: HashMap::new(),
            timed_out: HashSet::new(),
            stopped_by_parent: HashSet::new(),
            display_activity: view::DisplayActivityTracker::default(),
            task_wake_probe: None,
            child_delivery: HashMap::new(),
            suppressed_idle_flush_after: SUPPRESSED_IDLE_FLUSH_AFTER,
            arms: 0,
            child_errors: HashMap::new(),
            caps: HashMap::new(),
            requested_models: HashMap::new(),
            remote_parent,
            owned_children: HashMap::new(),
            last_stop: HashMap::new(),
            last_input: HashMap::new(),
            seen: HashMap::new(),
            talk: HashMap::new(),
            cell_jobs: cell_jobs.clone(),
            approvals: HashMap::new(),
            pending_approval_reqs: HashMap::new(),
            last_user_messages: HashMap::new(),
            explain_tracker: Arc::new(tokio::sync::Mutex::new(
                crate::approval_explain::ExplainTracker::default(),
            )),
            parked: HashMap::new(),
            parking: HashMap::new(),
            search: Arc::default(),
            nodes: nodes.clone(),
            ledger: Ledger::default(),
            private: HashMap::new(),
            private_member: HashMap::new(),
            closing: HashSet::new(),
            generation: 0,
            durable_resources: SessionResources::durable_arc(&rt.data_dir),
            private_grace: PRIVATE_GRACE,
            transport: None,
            inbound_chain: None,
            identity: None,
            limit_gate: Arc::default(),
            contacts_ready: crate::communication::network::CONTACTS_READY.clone(),
            advisors: HashSet::new(),
            advisor_cfg: cfg.advisor.clone(),
            activity: crate::activity::Monitor::default(),
            deck_invoke_sems: HashMap::new(),
        },
        runtime::subscriber_mailbox(),
    );
    agents.register(AGENT_ACTOR)?;
    sign_ins.with_agents(agents.clone()).install();
    if waiting_unseal {
        tokio::spawn(watch_vault_unseal(
            vault_rx,
            watcher_auth,
            rt.data_dir.clone(),
            rt.shutdown.clone(),
            Some(agents.clone()),
        ));
    }
    notice_authority(rt, &agents);
    // `agent.auto_archive`: inactive chats are archived, looked for shortly after
    // startup and then hourly; the switch is read per sweep, so Settings applies live.
    {
        let agents = agents.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            let mut wait = auto_archive::FIRST_SWEEP;
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                if agents.tell(crate::AutoArchiveSweep).await.is_err() {
                    return;
                }
                wait = auto_archive::SWEEP_EVERY;
            }
        });
    }
    // Supervisor watchdog: recover any running session whose turn task died.
    watchdog::spawn_watchdog(
        agents.clone(),
        rt.shutdown.clone(),
        watchdog::WATCHDOG_EVERY,
    );
    // 01a25c7c-8688: wake-aware Anthropic 1-hour prompt-cache keep-warm sweeper.
    keep_warm::spawn_keep_warm_sweeper(
        agents.clone(),
        rt.shutdown.clone(),
        keep_warm::KEEP_WARM_SWEEP_EVERY,
    );
    // 176 A1: idle ACP children are parked, checked once a minute.
    #[cfg(not(target_os = "ios"))]
    if !idle_stop.is_zero() {
        let agents = agents.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(PARK_EVERY) => {}
                }
                if agents.tell(ParkIdle(idle_stop)).await.is_err() {
                    return;
                }
            }
        });
    }
    // 137 §8.7: pumps for every endless session with unbuilt nodes — spawned
    // off the boot critical path so startup doesn't wait for session hydration.
    {
        let endless = endless.clone();
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => (),
                res = endless.resume_all() => match res {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(pumps = n, "endless: resumed"),
                    Err(e) => tracing::warn!("endless resume_all: {e:#}"),
                }
            }
        });
    }
    {
        let _s = platform::startup::scope("agent:advisors", "Starting advisors");
        crate::advisor::Advisors::start_async(
            advisor_store,
            rt.clone(),
            cfg.advisor.clone(),
            cfg.compact_at,
            redact,
        )
        .await?;
    }
    UserChannels::spawn(UserChannels::default()).register(USER_ACTOR)?;
    rt.subscribe::<Agents, AgentEvent>(&agents).await;
    // 183 §6.1: the absent-`agent.communication` default follows the paired set.
    rt.subscribe::<Agents, mesh::MeshEvent>(&agents).await;
    let watch = CellJobWatch::spawn_with_mailbox(
        CellJobWatch {
            cell_jobs,
            agents: agents.downgrade(),
        },
        runtime::subscriber_mailbox(),
    );
    rt.subscribe::<CellJobWatch, JobEvent>(&watch).await;
    // Finished jobs reach the model through `Settle::FinishedWithResult`
    // (47 §4.1), never a second time through the public `JobEvent`.
    rt.subscribe::<Agents, ApprovalRequested>(&agents).await;
    rt.subscribe::<Agents, ApprovalResolved>(&agents).await;
    // Reminder rows mirror the jobs actor (14 as-built): set → insert, cancel → delete.
    rt.subscribe::<Agents, ReminderEvent>(&agents).await;
    // Reconcile any existing ChatGPT Codex login (repair stale unusable defaults like
    // `openai/gpt-5.4` and warm the live Codex model catalog off the boot critical path).
    let _ = agents.tell(BootCodexCheck).await;
    // 255: live `models.dev` periodic background refresh and disk watcher (off boot critical path).
    crate::catalog_refresh::CatalogRefreshCoordinator::spawn_periodic_refresh(
        agents.clone(),
        catalog_refresh.clone(),
        cfg.model_catalog.clone(),
        rt.shutdown.clone(),
    );
    crate::catalog_refresh::CatalogRefreshCoordinator::spawn_file_watcher(
        agents.clone(),
        catalog_refresh,
        rt.data_dir.clone(),
        rt.shutdown.clone(),
    );

    // First use of the registry (00 §4, 12 §2).
    let data_dir = rt.data_dir.clone();
    let rt = rt.clone();
    tokio::spawn(async move {
        let Some(reg) = rt.lookup_when::<ToolRegistry>(REGISTRY_ACTOR).await else {
            return;
        };
        // Availability source before any gated tool exists (50 §2.2): until
        // this lands the registry disables them fail-closed.
        if let Err(e) = reg
            .ask(InstallCommunicationAccess(Arc::new(communication)))
            .await
        {
            tracing::error!("communication access not installed; peer tools stay off: {e}");
        }
        // 47 §4.2 rule 7: coverage first. The registry's ack means every
        // invocation/job from here on is admitted through `Admit`, and any
        // already running was admitted before the reply (its barrier asks back
        // into `Agents`, which is why this runs off the mailbox). Only the
        // ack certifies; an unreachable registry leaves nudges off for good.
        match reg
            .ask(RegisterActivity(ActivitySink::new(agents.clone())))
            .await
        {
            Ok(()) => {
                // 109: journal seam — installed before anything can be resumed.
                let local_store_engine = if let Ok(store) = agents.ask(DurableStore).await {
                    let eng = store.engine().to_owned();
                    let store_arc = Arc::new(store.clone());
                    let _ = reg
                        .ask(tools::InstallJournal(Arc::new(
                            crate::durability::journal::StoreJournal(Arc::clone(&store_arc)),
                        )))
                        .await;
                    // 234: wire MeshTerminalFetcher (`ALPN_RPC`), register `terminal_read`,
                    // and start startup `Running -> Lost` recovery + periodic retention GC.
                    let fetcher = Arc::new(
                        crate::terminal_mesh::MeshTerminalFetcher::new(rt.data_dir.clone())
                            .with_lookup(store_arc),
                    );
                    crate::rpc_terminals::install_remote_fetcher(Arc::clone(&fetcher)
                        as Arc<dyn crate::rpc_terminals::TerminalRemoteFetcher>);
                    let term_backend = crate::rpc_terminals::backend_for(store);
                    let _ = reg
                        .ask(RegisterTool(Arc::new(
                            crate::terminal_read::TerminalReadTool::new(
                                rt.data_dir.clone(),
                                Arc::clone(&term_backend),
                                fetcher,
                            ),
                        )))
                        .await;
                    crate::rpc_terminals::start_gc_task(rt.clone(), term_backend);
                    Some(eng)
                } else {
                    None
                };
                if let Some(jobs) = rt.lookup_when::<tools::Jobs>(tools::JOBS_ACTOR).await
                    && let Err(e) = jobs
                        .ask(tools::InstallTerminalMesh(
                            crate::shells::AgentTerminalMesh::production(local_store_engine),
                        ))
                        .await
                {
                    tracing::warn!("terminal mesh bridge not installed: {e}");
                }
                let _ = agents.tell(ActivityRegistered).await;
            }
            // A handler `Err` (no `Jobs` actor / install failed: jobs not
            // covered) is lifted into `SendError::HandlerError`; with no
            // registry reply at all it is another `SendError`. Neither certifies.
            Err(e) => {
                tracing::error!("activity coverage incomplete; todo continuation stays off: {e}")
            }
        }
        let _ = reg
            .ask(RegisterPrompt {
                plugin: "agent",
                text: format!(
                    "This harness is `theuth`; its state is under {d}: config.yaml (every plugin's section: \
                     `agent.model` = default `provider/model`, `tools.policy`, `rpc`, `web`, `knowledge`, `surface`, `signal`, `secrets`), \
                     secrets.vault (encrypted; provider keys and every other secret — `secret_list()` shows the names, never values), \
                     prompt.md (standing instructions, read every call), \
                     skills/ (markdown skills; this index), knowledge/, sessions.sqlite, logs/theuth.log.<date>. \
                     Load the `harness` skill before editing any of them; it has the full layout and every key. \
                     config.yaml is read once at startup (mcp/, skills/, prompt.md and the vault are live); \
                     the user switches the running model with /model.",
                    d = data_dir.display()
                ),
            })
            .await;
        let _ = reg
            .ask(RegisterPrompt {
                plugin: "attachments",
                text: attach::PROMPT.to_owned(),
            })
            .await;
        if cfg.surface.enabled {
            let _ = reg
                .ask(RegisterPrompt {
                    plugin: "surface",
                    text: surface::prompt_block(),
                })
                .await;
        }
        let dir = skills::dir(&data_dir);
        // 67 §5.1: flat skill files replicate; `skills/<repo>/` clones sync by `sync_skills`.
        tokio::spawn(replica::files::mirror_at(
            data_dir.join("skills.sqlite"),
            dir.clone(),
            "skills",
            std::time::Duration::from_secs(120),
            None,
        ));
        let _ = reg
            .ask(RegisterTool(Arc::new(LoadSkillTool { dir: dir.clone() })))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(AddSkillTool { dir: dir.clone() })))
            .await;
        #[cfg(not(target_os = "ios"))]
        {
            let _ = reg
                .ask(RegisterTool(Arc::new(AddSkillRepoTool {
                    dir: dir.clone(),
                })))
                .await;
            let _ = reg
                .ask(RegisterTool(Arc::new(RemoveSkillRepoTool {
                    dir: dir.clone(),
                })))
                .await;
            let _ = reg
                .ask(RegisterTool(Arc::new(SyncSkillsTool { dir: dir.clone() })))
                .await;
        }
        let _ = reg
            .ask(RegisterTool(Arc::new(RemoveSkillTool { dir })))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(SpawnSubagentTool {
                data_dir,
                nodes,
                child_defaults: Some(child_defaults),
            })))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(SendMessageTool { cfg })))
            .await;
        let _ = reg.ask(RegisterTool(Arc::new(DiscoverPeersTool))).await;
        let _ = reg.ask(RegisterTool(Arc::new(PeerMessageTool))).await;
        // 155 §5.2: the state wait, beside the directory and the record.
        let _ = reg.ask(RegisterTool(Arc::new(WaitPeerTool))).await;
        // 245: one-shot schema-typed model call for Monty Python cells.
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::invoke::InvokeTool::new())))
            .await;
        let _ = reg.ask(RegisterTool(Arc::new(StopSubagentTool))).await;
        let _ = reg
            .ask(RegisterTool(Arc::new(ArchiveFinishedSubagentsTool)))
            .await;
        let _ = reg.ask(RegisterTool(Arc::new(MessageUserTool))).await;
        let _ = reg.ask(RegisterTool(Arc::new(ListModelsTool))).await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::session_read::SessionReadTool)))
            .await;
        let _ = reg
            .ask(RegisterPrompt {
                plugin: "spaces",
                text: crate::space_tools::PROMPT.to_owned(),
            })
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::space_tools::SpaceListTool)))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::space_tools::SessionMoveTool)))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::shells::NodeShellTool)))
            .await;
        // 144 §13.2 (E2): ask across notebooks and the overviews.
        let _ = reg
            .ask(RegisterTool(Arc::new(crate::ask::NotebookAskTool)))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(
                crate::overviews::NotebookOverviewRunTool,
            )))
            .await;
        let _ = reg
            .ask(RegisterTool(Arc::new(
                crate::overviews::NotebookOverviewsTool,
            )))
            .await;
    });
    Ok(())
}

/// An `Agents` value (no actor, no tool registry) over `rt.data_dir`: the
/// store at `sessions.sqlite`, the catalog from `models.json`, one native and
/// one external child slot per tree. Session actors it spawns are real; with
/// no registry their turns end as `error` before any model is called. The
/// in-crate tests' rig, shared with other crates' tests under `test-support`.
#[cfg(test)]
impl Agents {
    /// The OAuth grant store sign-ins save to (`login_tile_tests`).
    pub(crate) fn oauth_store(&self) -> oauth::Store {
        self.auth.oauth.clone()
    }

    /// Install a fake gateway + subagent default model for `invoke` unit tests.
    pub(crate) fn set_test_fake_provider(&self, base_url: String, model: Resolved) {
        self.auth
            .gateways
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                "fake".into(),
                crate::providers::Gateway {
                    base_url,
                    key: "k".into(),
                    runtime: None,
                    protocol: None,
                },
            );
        *self
            .subagent_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(model);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) async fn bare_agents(rt: Runtime, engine: Option<&str>, communication: bool) -> Agents {
    let dir = rt.data_dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    // One native and one external child slot per tree: a second spawn queues.
    let mut cfg = AgentConfig::default();
    cfg.subagents.max_concurrent = 1;
    cfg.subagents.max_concurrent_external = 1;
    let cfg = Arc::new(cfg);
    let engine = engine.map(|e| mesh::EngineId(e.to_owned()));
    let store = Store::open(&dir.join("sessions.sqlite"), engine)
        .await
        .unwrap();
    let client = Client::new().unwrap();
    let mut auth = Auth::stub(&dir);
    auth.pause_all = Some(rt.pause_all_gate());
    let catalog = Arc::new(Catalog::load(&dir));
    let endless = Endless::new(
        store.clone(),
        rt.clone(),
        client.clone(),
        auth.clone(),
        catalog.clone(),
        cfg.endless.clone(),
        cfg.title_model.clone(),
    );
    // 179 D8 / 182 M2a, as `start` builds it: held from the agent files, and
    // desk trees with an open turn while the mesh has peers.
    let mut boot_paused = pause::paused_desks(&store, &dir).await;
    let sync = pause::sync_held(&store, &dir, &boot_paused).await;
    boot_paused.extend(sync);
    let remote_parent: HashMap<SessionId, RemoteParent> = store
        .remote_parents()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("load remote_parents: {e:#}");
            Vec::new()
        })
        .into_iter()
        .map(|(id, session, engine)| (id, RemoteParent { session, engine }))
        .collect();
    let pause_all_applied = rt.pause_all_state();
    let subagent_model: Arc<RwLock<Option<Resolved>>> = Arc::default();
    let subagent_effort: Arc<RwLock<Option<String>>> = Arc::default();
    let configured: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_: &str| false);
    let child_defaults = Arc::new(crate::peers::ChildDefaultsView::new(
        subagent_model.clone(),
        subagent_effort.clone(),
        cfg.model.clone(),
        None,
        catalog.clone(),
        configured.clone(),
    ));
    Agents {
        rt,
        logins: oauth::Logins::default(),
        cursor_models: HashMap::new(),
        codex_models: HashMap::new(),
        codex_models_url: None,
        default_model: cfg.model.clone(),
        default_effort: None,
        favorite_models: Vec::new(),
        epochs_settings: Arc::new(parking_lot::RwLock::new(EpochsSettings::from_config(&cfg))),
        cfg,
        compact_style: Arc::default(),
        title_model: Arc::default(),
        polish_model: Arc::default(),
        polish_enabled: true,
        subagent_model,
        subagent_effort,
        vision_model: Arc::default(),
        escalate_model: Arc::default(),
        approval_model: Arc::default(),
        knowledge_harvester_model: Arc::default(),
        role_efforts: Arc::default(),
        vision_error: None,
        catalog: catalog.clone(),
        catalog_generation: 0,
        catalog_refresh: Arc::new(crate::catalog_refresh::CatalogRefreshCoordinator::new(
            dir.clone(),
        )),
        catalog_url_override: None,
        pool: None,
        configured,
        costs: CostService::new(store.clone(), catalog.clone(), "test".to_owned()),
        store,
        client,
        auth,
        endless,
        log_index: LogIndex::disabled(),
        sessions: HashMap::new(),
        attached_terminals: HashMap::new(),
        desk_models: HashMap::new(),
        desk_efforts: HashMap::new(),
        stream_owners: HashMap::new(),
        child_defaults,
        desk_suggestions: HashMap::new(),
        desk_fallbacks: HashMap::new(),
        #[cfg(not(target_os = "ios"))]
        acp_fallbacks: HashMap::new(),
        running: HashSet::new(),
        running_turn_seq: HashMap::new(),
        streams: crate::streams::StreamRegistry::default(),
        #[cfg(not(target_os = "ios"))]
        boot: None,
        last_boot: None,
        draining_sessions: HashMap::new(),
        pending_takeovers: HashMap::new(),
        paused: boot_paused
            .into_iter()
            .map(|(_, desk)| (desk, Vec::new()))
            .collect(),
        pausing: HashMap::new(),
        acp_cut: HashSet::new(),
        pause_all_boot_pending: pause_all_applied.paused,
        clock: crate::clock::system_clock(),
        task_wake_probe: None,
        limits: crate::limits::LimitsHub::global().clone(),
        usage_parks: HashMap::new(),
        self_ref: None,
        #[cfg(test)]
        pause_all_abort_before_deliver: false,
        #[cfg(test)]
        pause_all_abort_after_first_queued: false,
        pause_all_applied,
        pause_all_queued: pause_all::load_queued(&dir),
        pause_all_held: Vec::new(),
        pause_all_held_persisted: pause_all::load_held(&dir),
        pause_all_resume_trees: pause_all::load_resume_trees(&dir),
        communication: SharedPolicy::new(Policy::new(communication, "config")),
        network: network::NetworkState::default(),
        waits: HashMap::new(),
        bound: HashMap::new(),
        turn_text: HashMap::new(),
        delivered: HashMap::new(),
        enqueued: HashSet::new(),
        forwarding: HashMap::new(),
        pools: HashMap::new(),
        child_turns: HashMap::new(),
        queued: HashMap::new(),
        undelivered: HashMap::new(),
        timed_out: HashSet::new(),
        stopped_by_parent: HashSet::new(),
        display_activity: view::DisplayActivityTracker::default(),
        child_delivery: HashMap::new(),
        suppressed_idle_flush_after: SUPPRESSED_IDLE_FLUSH_AFTER,
        arms: 0,
        child_errors: HashMap::new(),
        caps: HashMap::new(),
        requested_models: HashMap::new(),
        remote_parent,
        owned_children: HashMap::new(),
        last_stop: HashMap::new(),
        last_input: HashMap::new(),
        seen: HashMap::new(),
        talk: HashMap::new(),
        cell_jobs: Arc::default(),
        approvals: HashMap::new(),
        pending_approval_reqs: HashMap::new(),
        last_user_messages: HashMap::new(),
        explain_tracker: Arc::new(tokio::sync::Mutex::new(
            crate::approval_explain::ExplainTracker::default(),
        )),
        parked: HashMap::new(),
        parking: HashMap::new(),
        search: Arc::default(),
        nodes: Nodes::default(),
        ledger: Ledger::default(),
        private: HashMap::new(),
        private_member: HashMap::new(),
        closing: HashSet::new(),
        generation: 0,
        durable_resources: SessionResources::durable_arc(&dir),
        // Short enough for a test to outwait it (`resume_rebinds_and_cancels_old_watcher`).
        private_grace: Duration::from_millis(200),
        transport: None,
        inbound_chain: None,
        identity: None,
        limit_gate: Arc::default(),
        // A test rig is past the latch unless it says otherwise (its own flag, never the
        // process-wide one).
        contacts_ready: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        advisors: HashSet::new(),
        advisor_cfg: AdvisorConfig::default(),
        activity: crate::activity::Monitor::default(),
        deck_invoke_sems: HashMap::new(),
    }
}

/// SEC-200-1: `rt`'s engine judges a contact's file notice at consumption through this
/// supervisor (`notices::consumption_live`); every spawn of an engine's [`Agents`] does this.
pub(crate) fn notice_authority(rt: &Runtime, agents: &ActorRef<Agents>) {
    crate::communication::files::notices::set_authority(
        rt,
        Arc::new(crate::communication::files::notices::Supervisor(
            agents.downgrade(),
        )),
    );
}

/// 233 §4.2: register the process-wide session-project resolver used by tools in crates
/// that do not depend on `agent` (`document`, etc.).
fn register_session_project_resolver(store: Store) {
    tools::project_gate::register_session_project_resolver(Arc::new(move |sid| {
        let store = store.clone();
        Box::pin(async move {
            let root = store.root_of(sid).await.unwrap_or(sid);
            store
                .session(root)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.project)
        })
    }));
}

/// 148 R1 (`test-support`): [`bare_agents`] with `configured` deciding which
/// providers count as keyed, spawned and registered as [`AGENT_ACTOR`] so a
/// dependent crate's tests (the roster's desks) can talk to a live engine
/// that never calls a model. `Err` when an actor already holds the name.
#[cfg(feature = "test-support")]
pub async fn spawn_test_agents(
    rt: Runtime,
    configured: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Result<ActorRef<Agents>, String> {
    let mut a = bare_agents(rt.clone(), None, false).await;
    a.configured = Arc::new(configured);
    register_session_project_resolver(a.store.clone());
    let agents = Agents::spawn(a);
    notice_authority(&rt, &agents);
    agents.register(AGENT_ACTOR).map_err(|e| e.to_string())?;
    Ok(agents)
}

/// 183 (`test-support`): one engine's live [`Agents`] with agent communication on and no
/// keyed provider, spawned but not registered, so a test can run two engines in one process
/// (the a2a contact tests). 191: `ready` is that engine's own `contacts_ready` (its a2a
/// context holds the same one), never the process-wide flag another engine sets. 199:
/// `engine` is its store's engine id (`sessions.owner`, a file offer's holder), its iroh
/// endpoint as in a binary; `None` is `""`.
#[cfg(feature = "test-support")]
pub async fn spawn_engine_agents(
    rt: Runtime,
    ready: Arc<std::sync::atomic::AtomicBool>,
    engine: Option<&str>,
) -> ActorRef<Agents> {
    let mut a = bare_agents(rt.clone(), engine, true).await;
    a.configured = Arc::new(|_| false);
    a.contacts_ready = ready;
    let agents = Agents::spawn(a);
    notice_authority(&rt, &agents);
    agents
}
