use super::*;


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
