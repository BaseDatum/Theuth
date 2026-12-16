use super::*;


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
                include_archived: false,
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

    /// Gap 5a: `agent:<name>` resolves to the desk session of that roster agent,
    /// and to nothing for a name no desk carries.
    #[tokio::test]
    async fn resolve_agent_prefix_targets_local_desk_session() {
        let (_scratch, mut a) = agents_with(true).await;
        let (me, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("eng-lead")).await.unwrap();
        for r in [me, desk] {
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
        match a.resolve(me, "agent:eng-lead").await {
            Ok(Target::Local(id)) => assert_eq!(id, desk),
            Ok(_) => panic!("agent:eng-lead did not resolve to a local desk target"),
            Err(e) => panic!("agent:eng-lead did not resolve: {e}"),
        }
        // The canonical form the receipt carries is the session, as for `session:<uuid>`.
        assert_eq!(
            a.resolve_all(me, &["agent:eng-lead".to_owned()]).await,
            vec![Ok(format!("session:{desk}"))]
        );
        assert_eq!(
            a.resolve(me, "agent:ghost").await.err().unwrap(),
            "unknown peer `agent:ghost`"
        );
        // The hint of gap 5b names exactly this address, and it now works.
        assert!(
            a.peer_prefix_hint("eng-lead")
                .await
                .contains("use agent:eng-lead")
        );
    }

    /// Gap 5a: `agent:<desk>` still goes through `Policy::route`: an isolated desk is
    /// refused with the answer `session:<uuid>` gives, and an owner desk takes the message.
    #[tokio::test]
    async fn agent_prefix_to_an_isolated_desk_is_refused_by_policy() {
        let (_scratch, mut a) = agents_with(true).await;
        let (me, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("eng-lead")).await.unwrap();
        a.store
            .set_root_scope(me, PeerScope::Owner, None)
            .await
            .unwrap();
        a.communication
            .0
            .write()
            .set_scope(me, PeerScope::Owner, None)
            .unwrap();
        let (agents, _) = (Agents::spawn(a), ());
        let deliver = |to: &str| Deliver {
            from: me,
            to: to.into(),
            text: "hello".into(),
            await_reply: false,
            reply_to: None,
            request_id: None,
            admitted: CancellationToken::new(),
        };
        // The desk root is still Isolated: refused, and as `session:<uuid>` is.
        let by_agent = agents
            .ask(deliver("agent:eng-lead"))
            .await
            .unwrap_err()
            .to_string();
        let by_session = agents
            .ask(deliver(&format!("session:{desk}")))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(by_agent, format!("unknown peer `session:{desk}`"));
        assert_eq!(by_agent, by_session);
        // Opened to the owner scope, the same address delivers.
        agents
            .ask(SetPeerScope {
                root: desk,
                scope: PeerScope::Owner,
                alias: None,
            })
            .await
            .unwrap();
        let receipt = agents.ask(deliver("agent:eng-lead")).await.unwrap().receipt;
        assert_eq!(receipt.to, format!("session:{desk}"));
        agents.kill();
    }

    /// A roster that knows exactly the names it is given (test stand-in for the roster plugin).
    struct FixedRoster(&'static [&'static str]);

    #[async_trait::async_trait]
    impl IdentitySource for FixedRoster {
        async fn identity(&self, _lineage: &[SessionId]) -> Option<String> {
            None
        }

        fn rostered(&self, agent: &str) -> bool {
            self.0.contains(&agent)
        }
    }

    /// Gap 5a: a rostered agent with no desk session row is "no live desk", not an
    /// unknown peer; a name outside the roster stays unknown.
    #[tokio::test]
    async fn agent_prefix_for_rostered_desk_without_session_explains() {
        let (_scratch, mut a) = agents_with(true).await;
        a.identity = Some(Arc::new(FixedRoster(&["eng-lead"])));
        let (me, _) = a.session(None, None, None, (None, None)).await.unwrap();
        assert_eq!(
            a.resolve(me, "agent:eng-lead").await.err().unwrap(),
            "agent:eng-lead has no live desk session on this engine (no desk has been opened for it yet)"
        );
        assert_eq!(
            a.resolve(me, "agent:ghost").await.err().unwrap(),
            "unknown peer `agent:ghost`"
        );
    }

    /// Gap 5b: a2a off, `peer:<rostered>` with no session row names `agent:<x>`.
    #[tokio::test]
    async fn peer_prefix_for_rostered_desk_without_session_names_agent_address() {
        let (_scratch, mut a) = agents_with(true).await;
        a.identity = Some(Arc::new(FixedRoster(&["eng-lead"])));
        let hint = a.peer_prefix_hint("eng-lead").await;
        assert!(hint.contains("agent:eng-lead"), "{hint}");
        assert!(!hint.contains("unknown remote peer"), "{hint}");
        // Not rostered: unchanged.
        assert!(
            a.peer_prefix_hint("ghost")
                .await
                .contains("unknown remote peer")
        );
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
                include_archived: false,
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
                include_archived: false,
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
