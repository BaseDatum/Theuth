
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
