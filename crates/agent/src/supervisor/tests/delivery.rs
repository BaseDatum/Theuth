use super::*;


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
                mcp_app: None,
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
            mcp_app: None,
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
            mcp_app: None,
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

    /// T-892: an assistant tool call whose `ChatRole::Tool` response was never
    /// persisted (e.g. store pool timeout) before a later assistant message
    /// stays in chronological order at its own seq with a terminal error rather
    /// than floating to the tail of the transcript as a spinning group, and
    /// `attach_inner` closes its unfinished nested calls even while a later turn
    /// is running.
    #[test]
    fn render_flushes_orphaned_tool_calls_before_next_assistant() {
        use genai::chat::ToolCall;
        let call = |id: &str, name: &str| ToolCall {
            thought_signatures: None,
            call_id: id.into(),
            fn_name: name.into(),
            fn_arguments: serde_json::json!({}),
        };
        let messages = vec![
            (0, ChatMessage::user("check infra")),
            (
                1,
                ChatMessage::from(vec![
                    call("py1", repl::NAME),
                    call("st1", "set_status"),
                ]),
            ),
            // No ChatRole::Tool row for seq 1; turn moved on to seq 2 and later turns.
            (2, ChatMessage::assistant("moving on")),
            (3, ChatMessage::user("later turn")),
            (4, ChatMessage::assistant("latest reply")),
        ];
        let got = render(&messages, &BTreeMap::new(), &BTreeMap::new());
        // Orphaned tool calls stay at seq 1, BEFORE seq 2 ("moving on"), with a terminal error.
        let seqs: Vec<i64> = got.iter().map(|(s, _)| *s).collect();
        assert_eq!(seqs, [0, 1, 1, 2, 3, 4]);
        assert!(matches!(
            &got[1].1,
            HistoryEntry::Tool { call_id, name, result: Some((out, true)), .. }
                if call_id == "py1" && name == repl::NAME && out == ORPHANED_TOOL
        ));
        assert!(matches!(
            &got[2].1,
            HistoryEntry::Tool { call_id, name, result: Some((out, true)), .. }
                if call_id == "st1" && name == "set_status" && out == ORPHANED_TOOL
        ));
        // Even if a newer turn is currently running (`running = true`), `py1`'s
        // 4 unfinished `shell` inner calls settle to `NOT_RUN` because `py1` is terminal.
        let mut history: Vec<HistoryEntry> = got.into_iter().map(|(_, e)| e).collect();
        let mut inner = HashMap::from([(
            "py1".to_owned(),
            (1..=4)
                .map(|n| store::InnerCall {
                    n,
                    name: "shell".into(),
                    args: serde_json::json!({ "command": format!("cmd {n}") }),
                    result: None,
                    files: Vec::new(),
                })
                .collect(),
        )]);
        attach_inner(&mut history, &mut inner, true);
        for n in 1..=4 {
            assert!(matches!(
                &history[1 + n],
                HistoryEntry::Tool { call_id, name, result: Some((out, true)), .. }
                    if call_id == &format!("py1.{n}") && name == "shell" && out == NOT_RUN
            ));
        }
    }

    /// T-892: `Store::close_open_inner_calls` marks every `output IS NULL`
    /// nested call in the session as `NOT_RUN` while preserving already-settled
    /// calls.
    #[tokio::test]
    async fn close_open_inner_calls_marks_unclosed_not_run() {
        let store = Store::open_memory().await.unwrap();
        let id = SessionId::new();
        store.create_session(id, "m", None, None, None).await.unwrap();
        store.append(id, &ChatMessage::user("go")).await.unwrap();
        store
            .inner_call_started(id, "py1.1", "shell", &serde_json::json!({"c": 1}))
            .await
            .unwrap();
        store
            .inner_call_finished(id, "py1.1", "done", false, &[])
            .await
            .unwrap();
        for n in 1..=4 {
            store
                .inner_call_started(
                    id,
                    &format!("py2.{n}"),
                    "shell",
                    &serde_json::json!({"c": n}),
                )
                .await
                .unwrap();
        }
        let closed = store.close_open_inner_calls(id, NOT_RUN).await.unwrap();
        assert_eq!(closed, 4);
        let all = store.inner_calls(id).await.unwrap();
        assert_eq!(all["py1"][0].result, Some(("done".into(), false)));
        assert_eq!(all["py2"].len(), 4);
        for call in &all["py2"] {
            assert_eq!(call.result, Some((NOT_RUN.into(), true)));
        }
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
            mcp_app: None,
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
