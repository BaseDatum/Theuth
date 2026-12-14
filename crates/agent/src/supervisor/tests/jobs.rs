use super::*;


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
