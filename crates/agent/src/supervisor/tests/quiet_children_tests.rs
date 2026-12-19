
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
                child_defaults: None,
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
        #[test]
        fn restart_reconciles_suppressed_child_and_closes_wait() {
            crate::with_test_registry(restart_reconciles_suppressed_child_and_closes_wait_body());
        }

        async fn restart_reconciles_suppressed_child_and_closes_wait_body() {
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
                    role: None,
                    task: args.task,
                    agent: args.agent,
                    cwd: args.cwd,
                    model: args.model,
                    effort: args.effort,
                    cap: None,
                    skills: args.skills,
                    call_id: "call-default-progress".into(),
                    progress: args.progress,
                    profiles: None,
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
        #[test]
        fn probe_r3_boot_skipped_reminder_cancelled_strands_parent() {
            crate::with_test_registry(probe_r3_boot_skipped_reminder_cancelled_strands_parent_body());
        }

        async fn probe_r3_boot_skipped_reminder_cancelled_strands_parent_body() {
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
        #[test]
        fn probe_r3_followup_suppressed_restart_strands_parent() {
            crate::with_test_registry(probe_r3_followup_suppressed_restart_strands_parent_body());
        }

        async fn probe_r3_followup_suppressed_restart_strands_parent_body() {
            let scratch = crate::test_dir("quiet-probe-r3-followup-restart");
            let dir = scratch.path().to_path_buf();
            let (p, child) = crate::first_life(probe_r3_followup_first_life(dir.clone()));

            // Restart -> Turn 2's suppressed final MUST be reconciled to parent.
            let a2 = agents_on(dir.clone(), Some("b"), true).await;
            let store2 = a2.store.clone();
            let open_at_boot = store2.open_turns(crate::store::Scope::Here).await.unwrap();
            let agents2 = Agents::spawn(a2);
            agents2.ask(ActivityRegistered).await.unwrap();

            let mut rows = store2.peer_records(p, None, 20).await.unwrap();
            rows.retain(|r| r.receipt.to == format!("session:{p}"));
            let waits = store2.child_waits(crate::store::Scope::Here).await.unwrap();
            let last_stop = store2.last_stop(child).await.unwrap();
            let reminders = store2.reminders().await.unwrap().len();
            assert_eq!(
                rows.len(),
                2,
                "follow-up suppressed final lost across restart (no child_waits row): {rows:?}\n\
                 open_at_boot={open_at_boot:?}\nwaits={waits:?}\nlast_stop={last_stop:?}\n\
                 reminders={reminders}"
            );
        }

        /// The engine life before the restart: its runtime, and every actor it
        /// spawned, dies on return.
        async fn probe_r3_followup_first_life(dir: PathBuf) -> (SessionId, SessionId) {
            let mut a1 = agents_on(dir, Some("b"), true).await;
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
            // The child's real actor runs its own turn for that input (it ends
            // `error`: no registry). Let it settle before Turn 2 is staged: an
            // open turn at the restart is resumable boot work that rightly holds
            // the result, which is not this scenario (T-769).
            let actor = a1.sessions.get(&child).expect("child live").actor.clone();
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let open = a1.store.open_turns(crate::store::Scope::Here).await.unwrap();
                    if !actor.is_running().await && !open.iter().any(|(s, _, _)| *s == child) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("child's own follow-up turn settles");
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
            // As `archived_stream_parked_first_life`: no first-life writer
            // outlives this life.
            a1.store.close().await;
            (p, child)
        }

        /// Boot reconciliation must count active `wait_peer` waits in
        /// `self.activity.waits` as pending work so a child waiting on a
        /// sibling with an open turn is not delivered early on boot.
        #[cfg(not(target_os = "ios"))]
        #[test]
        fn probe_r3_boot_reconcile_early_delivery_with_active_wait_peer() {
            crate::with_test_registry(probe_r3_boot_reconcile_early_delivery_with_active_wait_peer_body());
        }

        async fn probe_r3_boot_reconcile_early_delivery_with_active_wait_peer_body() {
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
