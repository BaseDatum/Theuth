use std::sync::Arc;

use tools::Journal as _;
use tools::terminal_history::{
    Actor, OscMarkKind, TerminalCommand, TerminalEvent, TerminalFinalize, TerminalKind,
    TerminalRecord, TerminalRecordId, TerminalState, generate_ulid, plain_txt_path, raw_log_path,
    raw_zst_path, terminal_dir,
};

use super::*;
use crate::durability::journal::StoreJournal;

async fn open_store(name: &str, engine: Option<&str>) -> (Store, crate::TestDir) {
    let dir = crate::test_dir(name);
    let store = Store::open(
        &dir.path().join("sessions.sqlite"),
        engine.map(|e| mesh::EngineId(e.to_owned())),
    )
    .await
    .unwrap();
    (store, dir)
}

fn sample_record(
    kind: TerminalKind,
    engine: &str,
    session_id: Option<SessionId>,
    started_ms: i64,
) -> TerminalRecord {
    let agent_visible = !matches!(kind, TerminalKind::OwnerPty);
    let visible_sessions = if agent_visible {
        session_id.into_iter().collect()
    } else {
        Vec::new()
    };
    TerminalRecord {
        id: TerminalRecordId::generate(),
        kind,
        engine: engine.to_owned(),
        opener: TerminalRecord::derive_opener(kind, session_id, engine),
        session_id,
        job_id: Some("j1".to_owned()),
        call_id: Some("call-1".to_owned()),
        name: Some("build".to_owned()),
        command: "cargo test".to_owned(),
        cwd: "/workspace/theuth".to_owned(),
        last_cwd: None,
        state: TerminalState::Running,
        exit: None,
        exit_code: None,
        started_ms,
        ended_ms: None,
        rows: Some(40),
        cols: Some(120),
        agent_visible,
        visible_sessions,
        pinned: false,
        has_shell_integration: false,
        total_raw_bytes: 0,
        total_plain_bytes: 0,
        raw_truncated_bytes: 0,
        raw_head_bytes: 0,
        raw_compressed: false,
        disk_bytes: 0,
        plain_summary: String::new(),
        updated_ms: started_ms,
    }
}

#[tokio::test]
async fn migration_0083_crud_commands_events_and_store_journal_round_trip() {
    let (store, dir) = open_store("terminals-crud", Some("eng-local")).await;
    let data_dir = dir.path();
    let sess = SessionId::new();

    // StoreJournal stamps engine and delegates every method.
    let journal = StoreJournal(Arc::new(store.clone()));
    let mut rec = sample_record(TerminalKind::AgentPty, "", Some(sess), 1_000);
    rec.job_id = Some("j7".to_owned());
    let id = rec.id.clone();

    journal.terminal_upsert(rec.clone()).await;

    let fetched = store
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .unwrap()
        .expect("record inserted");
    assert_eq!(fetched.engine, "eng-local");
    assert_eq!(fetched.kind, TerminalKind::AgentPty);
    assert_eq!(fetched.session_id, Some(sess));
    assert_eq!(fetched.job_id.as_deref(), Some("j7"));
    assert!(fetched.agent_visible);
    assert_eq!(fetched.visible_sessions, vec![sess]);

    // terminal_id_for_job resolves (session, job_id)
    assert_eq!(
        store.terminal_id_for_job(sess, "j7").await.unwrap(),
        Some(id.clone())
    );
    assert_eq!(store.terminal_id_for_job(sess, "j99").await.unwrap(), None);

    // Command upsert via StoreJournal
    let cmd = TerminalCommand {
        id: generate_ulid(),
        terminal_id: id.clone(),
        seq: 1,
        command_text: Some("cargo test -p agent".to_owned()),
        cwd: Some("/workspace/theuth".to_owned()),
        exit_code: Some(0),
        started_ms: 1_100,
        ended_ms: Some(1_500),
        raw_start: 0,
        raw_end: Some(128),
        plain_start: 0,
        plain_end: Some(64),
        output_preview: "test result: ok. 12 passed".to_owned(),
    };
    journal.terminal_command(cmd.clone()).await;
    let cmds = store
        .terminal_commands(&id, VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(cmds, vec![cmd.clone()]);

    // Checkpoint + finalize via StoreJournal
    let p_path = plain_txt_path(data_dir, &id);
    std::fs::create_dir_all(p_path.parent().unwrap()).unwrap();
    std::fs::write(&p_path, "checkpoint alpha output\nfinal omega line\n").unwrap();

    journal
        .terminal_checkpoint(
            id.clone(),
            "checkpoint summary".to_owned(),
            200,
            40,
            0,
            0,
            Some("/workspace/theuth/crates".to_owned()),
            p_path.clone(),
        )
        .await;

    let after_cp = store
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_cp.total_raw_bytes, 200);
    assert_eq!(
        after_cp.last_cwd.as_deref(),
        Some("/workspace/theuth/crates")
    );

    journal
        .terminal_finalize(TerminalFinalize {
            id: id.clone(),
            state: TerminalState::Settled,
            exit: Some("exited 0".to_owned()),
            exit_code: Some(0),
            ended_ms: 2_000,
            last_cwd: Some("/workspace/theuth/crates/agent".to_owned()),
            has_shell_integration: true,
            total_raw_bytes: 256,
            total_plain_bytes: 41,
            raw_truncated_bytes: 0,
            raw_head_bytes: 0,
            raw_compressed: true,
            disk_bytes: 180,
            plain_summary: "final summary".to_owned(),
            plain_path: p_path,
        })
        .await;

    let fin = store
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fin.state, TerminalState::Settled);
    assert_eq!(fin.exit.as_deref(), Some("exited 0"));
    assert_eq!(fin.exit_code, Some(0));
    assert_eq!(fin.ended_ms, Some(2_000));
    assert!(fin.raw_compressed);
    assert_eq!(fin.disk_bytes, 180);

    // Events append & paginated read
    let ev1 = TerminalEvent::Input {
        at_ms: 1_050,
        actor: Actor::Owner,
        text: Some("ls -la\n".to_owned()),
        keys: Vec::new(),
        suppressed_echo_off: false,
        raw_offset: 0,
    };
    let ev2 = TerminalEvent::Mark {
        at_ms: 1_100,
        kind: OscMarkKind::Start,
        exit_code: None,
        raw_offset: 12,
    };
    let ev3 = TerminalEvent::Exit {
        at_ms: 2_000,
        exit: "exited 0".to_owned(),
        raw_offset: 256,
    };
    store
        .terminal_append_event(data_dir, &id, &ev1)
        .await
        .unwrap();
    store
        .terminal_append_event(data_dir, &id, &ev2)
        .await
        .unwrap();
    store
        .terminal_append_event(data_dir, &id, &ev3)
        .await
        .unwrap();

    let (p1, next1, eof1) = store
        .terminal_read_events(data_dir, &id, None, Some(2), VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(p1, vec![ev1, ev2]);
    assert_eq!(next1, 2);
    assert!(!eof1);

    let (p2, next2, eof2) = store
        .terminal_read_events(data_dir, &id, Some(next1), Some(2), VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(p2, vec![ev3]);
    assert_eq!(next2, 3);
    assert!(eof2);

    // Delete removes DB rows + disk directory
    assert!(store.terminal_delete(data_dir, &id).await.unwrap());
    assert!(
        store
            .terminal_get(&id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!terminal_dir(data_dir, &id).exists());
}

#[tokio::test]
async fn owner_privacy_visibility_monotonicity_and_filtering() {
    let (store, dir) = open_store("terminals-privacy", Some("eng-1")).await;
    let data_dir = dir.path();

    let mut owner_rec = sample_record(TerminalKind::OwnerPty, "eng-1", None, 5_000);
    owner_rec.command = "zsh".to_owned();
    owner_rec.plain_summary = "secretownerphrase inside private shell".to_owned();
    let id = owner_rec.id.clone();

    store.terminal_insert(&owner_rec).await.unwrap();
    let cmd = TerminalCommand {
        id: generate_ulid(),
        terminal_id: id.clone(),
        seq: 1,
        command_text: Some("cat notes.txt".to_owned()),
        cwd: Some("/home/owner".to_owned()),
        exit_code: Some(0),
        started_ms: 5_100,
        ended_ms: Some(5_200),
        raw_start: 0,
        raw_end: Some(20),
        plain_start: 0,
        plain_end: Some(20),
        output_preview: "secretownerphrase".to_owned(),
    };
    store.terminal_command_put(&cmd).await.unwrap();
    store
        .terminal_append_event(
            data_dir,
            &id,
            &TerminalEvent::Cwd {
                at_ms: 5_050,
                cwd: "/home/owner".to_owned(),
                raw_offset: 0,
            },
        )
        .await
        .unwrap();

    // Owner scope sees everything
    assert!(
        store
            .terminal_get(&id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store
            .terminal_list(&TerminalListFilter::default(), VisibilityScope::Owner)
            .await
            .unwrap()
            .records
            .len(),
        1
    );
    assert_eq!(
        store
            .terminal_search("secretownerphrase", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        store
            .terminal_commands(&id, VisibilityScope::Owner)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .terminal_read_page(
                data_dir,
                &id,
                &TerminalReadPageReq::default(),
                VisibilityScope::Owner
            )
            .await
            .is_ok()
    );

    // Agent scope MUST NOT see private OwnerPty anywhere
    assert!(
        store
            .terminal_get(&id, VisibilityScope::Agent)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .terminal_list(&TerminalListFilter::default(), VisibilityScope::Agent)
            .await
            .unwrap()
            .records
            .is_empty()
    );
    assert!(
        store
            .terminal_search("secretownerphrase", 10, VisibilityScope::Agent)
            .await
            .unwrap()
            .hits
            .is_empty()
    );
    assert!(
        store
            .terminal_commands(&id, VisibilityScope::Agent)
            .await
            .unwrap()
            .is_empty()
    );
    let err_page = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq::default(),
            VisibilityScope::Agent,
        )
        .await
        .unwrap_err();
    assert!(err_page.to_string().contains("terminal not found"));
    let err_ev = store
        .terminal_read_events(data_dir, &id, None, None, VisibilityScope::Agent)
        .await
        .unwrap_err();
    assert!(err_ev.to_string().contains("terminal not found"));

    // Mark visible from session s1, then duplicate s1, then s2
    let s1 = SessionId::new();
    let s2 = SessionId::new();
    assert!(store.terminal_mark_visible(&id, s1).await.unwrap());
    assert!(!store.terminal_mark_visible(&id, s1).await.unwrap());
    assert!(store.terminal_mark_visible(&id, s2).await.unwrap());

    let visible_rec = store
        .terminal_get(&id, VisibilityScope::Agent)
        .await
        .unwrap()
        .expect("now visible to agent");
    assert!(visible_rec.agent_visible);
    assert_eq!(visible_rec.visible_sessions, vec![s1, s2]);

    // Monotonicity: a subsequent terminal_update with agent_visible=false must NOT revert visibility
    let mut stale_update = owner_rec.clone();
    stale_update.agent_visible = false;
    stale_update.visible_sessions.clear();
    stale_update.updated_ms = 6_000;
    store.terminal_update(&stale_update).await.unwrap();

    let after_update = store
        .terminal_get(&id, VisibilityScope::Agent)
        .await
        .unwrap()
        .expect("still visible to agent");
    assert!(after_update.agent_visible);
    assert_eq!(after_update.visible_sessions, vec![s1, s2]);

    // Agent search & read now succeed
    assert_eq!(
        store
            .terminal_search("secretownerphrase", 10, VisibilityScope::Agent)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
}

#[tokio::test]
async fn fts5_search_snippets_unicode_ranges_and_list_pagination() {
    let (store, dir) = open_store("terminals-fts", Some("eng-a")).await;
    let data_dir = dir.path();
    let sess = SessionId::new();

    // Create 3 terminals with distinct timestamps for cursor pagination
    let mut r1 = sample_record(TerminalKind::ShellJob, "eng-a", Some(sess), 1000);
    r1.command = "echo alpha".to_owned();
    r1.plain_summary = "short summary".to_owned();
    let mut r2 = sample_record(TerminalKind::AgentPty, "eng-a", Some(sess), 2000);
    r2.command = "cargo check".to_owned();
    r2.name = Some("backend".to_owned());
    r2.plain_summary = "compiled café module with unique_needle_token cleanly".to_owned();
    let mut r3 = sample_record(TerminalKind::AgentPty, "eng-b", Some(sess), 3000);
    r3.command = "pytest".to_owned();
    r3.plain_summary = "all tests passed".to_owned();

    store.terminal_insert(&r1).await.unwrap();
    store.terminal_insert(&r2).await.unwrap();
    store.terminal_insert(&r3).await.unwrap();

    // Index full plain.txt on r1 containing text NOT in plain_summary
    let p1 = plain_txt_path(data_dir, &r1.id);
    std::fs::create_dir_all(p1.parent().unwrap()).unwrap();
    std::fs::write(
        &p1,
        "line 1\nfull_transcript_only_keyword appeared here\nline 3\n",
    )
    .unwrap();
    store
        .terminal_checkpoint(&r1.id, "short summary", 100, 56, 0, 0, None, &p1)
        .await
        .unwrap();

    // Attach a segmented command to r2
    store
        .terminal_command_put(&TerminalCommand {
            id: generate_ulid(),
            terminal_id: r2.id.clone(),
            seq: 2,
            command_text: Some("cargo build --workspace".to_owned()),
            cwd: Some("/workspace".to_owned()),
            exit_code: Some(0),
            started_ms: 2100,
            ended_ms: Some(2500),
            raw_start: 0,
            raw_end: Some(100),
            plain_start: 0,
            plain_end: Some(50),
            output_preview: "compiled café module with unique_needle_token cleanly".to_owned(),
        })
        .await
        .unwrap();

    // Search full plain.txt keyword (not in summary)
    let page1 = store
        .terminal_search("full_transcript_only_keyword", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(page1.hits.len(), 1);
    assert_eq!(page1.hits[0].id, r1.id);
    assert!(page1.hits[0].is_local_transcript);
    assert!(!page1.hits[0].ranges.is_empty());

    // Verify Unicode scalar MatchRange correctness (note 'é' is 2 bytes, 1 scalar!)
    let page2 = store
        .terminal_search("unique_needle_token", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(page2.hits.len(), 1);
    let hit = &page2.hits[0];
    assert_eq!(hit.id, r2.id);
    assert_eq!(hit.command_seq, Some(2));
    assert_eq!(hit.href, format!("theuth://terminals/{}#cmd-2", r2.id));
    assert!(!hit.ranges.is_empty());
    let chars: Vec<char> = hit.snippet.chars().collect();
    let r = hit.ranges[0];
    let highlighted: String = chars[r.start as usize..r.end as usize].iter().collect();
    assert_eq!(highlighted.to_lowercase(), "unique_needle_token");

    // Remote engine record has is_local_transcript == false
    let page3 = store
        .terminal_search("pytest", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(page3.hits.len(), 1);
    assert_eq!(page3.hits[0].id, r3.id);
    assert!(!page3.hits[0].is_local_transcript);

    // Operator / punctuation queries do not error
    let special = store
        .terminal_search("fail-over AND \"x\"", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert!(special.hits.is_empty());

    // Keyset pagination on terminal_list
    let p_first = store
        .terminal_list(
            &TerminalListFilter {
                limit: Some(2),
                ..Default::default()
            },
            VisibilityScope::Owner,
        )
        .await
        .unwrap();
    assert_eq!(p_first.records.len(), 2);
    assert!(p_first.has_more);
    assert_eq!(p_first.records[0].id, r3.id);
    assert_eq!(p_first.records[1].id, r2.id);

    let p_second = store
        .terminal_list(
            &TerminalListFilter {
                before: p_first.next_cursor,
                limit: Some(2),
                ..Default::default()
            },
            VisibilityScope::Owner,
        )
        .await
        .unwrap();
    assert_eq!(p_second.records.len(), 1);
    assert!(!p_second.has_more);
    assert_eq!(p_second.records[0].id, r1.id);
}

#[tokio::test]
async fn read_page_plain_raw_zst_command_seq_grep_and_boundary_scrub() {
    let (store, dir) = open_store("terminals-read", Some("eng-1")).await;
    let data_dir = dir.path();
    let sess = SessionId::new();

    let rec = sample_record(TerminalKind::AgentPty, "eng-1", Some(sess), 1000);
    let id = rec.id.clone();
    store.terminal_insert(&rec).await.unwrap();

    let tdir = terminal_dir(data_dir, &id);
    std::fs::create_dir_all(&tdir).unwrap();

    // Write plain.txt with two commands' outputs
    let plain_content =
        "header line\ncmd1: hello alpha\ncmd1: WARN disk slow\ncmd2: ERROR failed\ncmd2: done\n";
    let cmd2_start = plain_content.find("cmd2:").unwrap() as u64;
    let cmd2_end = plain_content.len() as u64;
    std::fs::write(plain_txt_path(data_dir, &id), plain_content).unwrap();

    // Write raw.log.zst (no raw.log, forcing zstd decompression path)
    let raw_content =
        "\x1b[32mraw start\x1b[0m\nmiddle payload 1234567890\n\x1b[31mraw tail end\x1b[0m\n";
    {
        let f = std::fs::File::create(raw_zst_path(data_dir, &id)).unwrap();
        let mut enc = zstd::stream::Encoder::new(f, 3).unwrap();
        enc.write_all(raw_content.as_bytes()).unwrap();
        enc.finish().unwrap();
    }
    assert!(!raw_log_path(data_dir, &id).exists());

    store
        .terminal_command_put(&TerminalCommand {
            id: generate_ulid(),
            terminal_id: id.clone(),
            seq: 2,
            command_text: Some("run_step_2".to_owned()),
            cwd: Some("/tmp".to_owned()),
            exit_code: Some(1),
            started_ms: 1100,
            ended_ms: Some(1200),
            raw_start: 0,
            raw_end: Some(raw_content.len() as u64),
            plain_start: cmd2_start,
            plain_end: Some(cmd2_end),
            output_preview: "cmd2: ERROR failed".to_owned(),
        })
        .await
        .unwrap();

    // 1. Plain tail read (offset: None)
    let tail = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq {
                stream: ReadStream::Plain,
                offset: None,
                limit: Some(20),
                ..Default::default()
            },
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert!(tail.eof);
    assert_eq!(tail.total_bytes, plain_content.len() as u64);
    assert!(tail.text.ends_with("cmd2: done\n"));

    // 2. Plain command_seq slice
    let cmd_slice = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq {
                stream: ReadStream::Plain,
                offset: Some(0),
                limit: Some(1024),
                command_seq: Some(2),
                ..Default::default()
            },
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert_eq!(cmd_slice.text, "cmd2: ERROR failed\ncmd2: done\n");
    assert!(cmd_slice.eof);

    // 3. Plain grep (case-insensitive substring and /regex/)
    let sub_grep = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq {
                stream: ReadStream::Plain,
                grep: Some("warn".to_owned()),
                ..Default::default()
            },
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert_eq!(sub_grep.text, "3: cmd1: WARN disk slow\n");

    let re_grep = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq {
                stream: ReadStream::Plain,
                grep: Some("/(WARN|ERROR)/".to_owned()),
                ..Default::default()
            },
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert_eq!(
        re_grep.text,
        "3: cmd1: WARN disk slow\n4: cmd2: ERROR failed\n"
    );

    // 4. Raw .zst offset read AND tail read
    let zst_head = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq {
                stream: ReadStream::Raw,
                offset: Some(0),
                limit: Some(19),
                ..Default::default()
            },
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert_eq!(zst_head.text, "\x1b[32mraw start\x1b[0m\n");
    assert!(!zst_head.eof);
    assert_eq!(zst_head.total_bytes, raw_content.len() as u64);

    let zst_tail = store
        .terminal_read_page(
            data_dir,
            &id,
            &TerminalReadPageReq {
                stream: ReadStream::Raw,
                offset: None,
                limit: Some(22),
                ..Default::default()
            },
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert!(zst_tail.eof);
    assert_eq!(zst_tail.text, "\x1b[31mraw tail end\x1b[0m\n");

    // 5. Boundary overlap secret scrubbing (both uncompressed and zst)
    let secret = "SUPER_SECRET_TOKEN_99";
    let payload = format!("prefix-{secret}-suffix");
    let boundary_path = dir.path().join("boundary.log");
    std::fs::write(&boundary_path, &payload).unwrap();
    let boundary_zst = dir.path().join("boundary.log.zst");
    {
        let f = std::fs::File::create(&boundary_zst).unwrap();
        let mut enc = zstd::stream::Encoder::new(f, 3).unwrap();
        enc.write_all(payload.as_bytes()).unwrap();
        enc.finish().unwrap();
    }

    let find_spans = |text: &str| -> Vec<Range<usize>> {
        text.match_indices(secret)
            .map(|(i, m)| i..i + m.len())
            .collect()
    };
    let do_redact = |text: &str| -> String { text.replace(secret, "{{secret:TOKEN}}") };

    // Page cuts right through the middle of `secret` (bytes 0..15)
    let page_plain = read_uncompressed_page_with(
        &boundary_path,
        0,
        None,
        Some(0),
        15,
        None,
        secret.len(),
        &find_spans,
        &do_redact,
    )
    .unwrap();
    assert_eq!(page_plain.text, "prefix-********");
    assert!(!page_plain.text.contains("SUPER"));

    let page_zst = read_zst_page_with(
        &boundary_zst,
        0,
        None,
        Some(0),
        15,
        None,
        secret.len(),
        &find_spans,
        &do_redact,
    )
    .unwrap();
    assert_eq!(page_zst.text, "prefix-********");

    // Grep must NOT match redacted secret
    let matcher = GrepMatcher::compile("SUPER_SECRET").unwrap();
    let grep_page = read_uncompressed_page_with(
        &boundary_path,
        0,
        None,
        Some(0),
        1024,
        Some(&matcher),
        secret.len(),
        &find_spans,
        &do_redact,
    )
    .unwrap();
    assert!(grep_page.text.is_empty());

    // 6. Remote offline fallback to replicated plain_summary
    let mut remote = sample_record(TerminalKind::AgentPty, "eng-remote", Some(sess), 2000);
    remote.plain_summary = "replicated summary from peer".to_owned();
    let remote_id = remote.id.clone();
    store.terminal_insert(&remote).await.unwrap();

    let offline_page = store
        .terminal_read_page(
            data_dir,
            &remote_id,
            &TerminalReadPageReq::default(),
            VisibilityScope::Agent,
        )
        .await
        .unwrap();
    assert!(offline_page.partial_remote_offline);
    assert_eq!(offline_page.text, "replicated summary from peer");
    assert!(offline_page.notice.as_deref().unwrap().contains("offline"));
}

#[tokio::test]
async fn gc_evicts_oldest_unpinned_and_exempts_pinned_running_and_remote() {
    let (store, dir) = open_store("terminals-gc", Some("eng-1")).await;
    let data_dir = dir.path();
    let sess = SessionId::new();

    let make = |started_ms: i64, state: TerminalState, pinned: bool, engine: &str, disk: u64| {
        let mut r = sample_record(TerminalKind::ShellJob, engine, Some(sess), started_ms);
        r.state = state;
        r.ended_ms = (state != TerminalState::Running).then_some(started_ms + 100);
        r.pinned = pinned;
        r.disk_bytes = disk;
        r.plain_summary = format!("rec-{started_ms}");
        r
    };

    let pinned_oldest = make(100, TerminalState::Settled, true, "eng-1", 400);
    let running_old = make(200, TerminalState::Running, false, "eng-1", 400);
    let settled_old = make(300, TerminalState::Settled, false, "eng-1", 500);
    let lost_mid = make(400, TerminalState::Lost, false, "eng-1", 500);
    let settled_new = make(500, TerminalState::Settled, false, "eng-1", 500);
    let remote_old = make(50, TerminalState::Settled, false, "eng-peer", 900);

    for r in [
        &pinned_oldest,
        &running_old,
        &settled_old,
        &lost_mid,
        &settled_new,
        &remote_old,
    ] {
        store.terminal_insert(r).await.unwrap();
        let d = terminal_dir(data_dir, &r.id);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("plain.txt"), "data").unwrap();
    }

    // Unlimited cap (0) evicts nothing
    let noop = store.terminal_gc(data_dir, 0).await.unwrap();
    assert_eq!(noop.evicted_count, 0);
    assert_eq!(noop.remaining_bytes, 2300);

    // Cap = 1400: local total is 2300 -> must evict settled_old (500) and lost_mid (500) -> remaining = 1300
    let report = store.terminal_gc(data_dir, 1400).await.unwrap();
    assert_eq!(report.evicted_count, 2);
    assert_eq!(report.freed_bytes, 1000);
    assert_eq!(report.remaining_bytes, 1300);
    assert!(!report.over_cap_pinned_or_running);

    assert!(
        store
            .terminal_get(&settled_old.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!terminal_dir(data_dir, &settled_old.id).exists());
    assert!(
        store
            .terminal_get(&lost_mid.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_none()
    );
    // Pinned, running, newest settled, and remote survive
    assert!(
        store
            .terminal_get(&pinned_oldest.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .terminal_get(&running_old.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .terminal_get(&settled_new.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .terminal_get(&remote_old.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_some()
    );

    // Cap = 500: evicts settled_new (500), leaves pinned_oldest (400) + running_old (400) = 800 > 500
    let over = store.terminal_gc(data_dir, 500).await.unwrap();
    assert_eq!(over.evicted_count, 1);
    assert_eq!(over.remaining_bytes, 800);
    assert!(over.over_cap_pinned_or_running);

    // Unpin pinned_oldest via terminal_pin, then GC can evict it
    let unpinned = store
        .terminal_pin(&pinned_oldest.id, false)
        .await
        .unwrap()
        .unwrap();
    assert!(!unpinned.pinned);

    let after_unpin = store.terminal_gc(data_dir, 500).await.unwrap();
    assert_eq!(after_unpin.evicted_count, 1);
    assert_eq!(after_unpin.remaining_bytes, 400);
    assert!(!after_unpin.over_cap_pinned_or_running);
}

#[tokio::test]
async fn startup_recovery_marks_only_local_running_rows_lost() {
    let (store, _dir) = open_store("terminals-recover", Some("eng-1")).await;
    let sess = SessionId::new();

    let local_running = sample_record(TerminalKind::AgentPty, "eng-1", Some(sess), 100);
    let mut local_settled = sample_record(TerminalKind::AgentPty, "eng-1", Some(sess), 200);
    local_settled.state = TerminalState::Settled;
    local_settled.exit = Some("exited 0".to_owned());
    local_settled.ended_ms = Some(250);
    let remote_running = sample_record(TerminalKind::AgentPty, "eng-2", Some(sess), 300);

    store.terminal_insert(&local_running).await.unwrap();
    store.terminal_insert(&local_settled).await.unwrap();
    store.terminal_insert(&remote_running).await.unwrap();

    let recovered = store.terminal_recover_running_on_startup().await.unwrap();
    assert_eq!(recovered, vec![local_running.id.clone()]);

    let lr = store
        .terminal_get(&local_running.id, VisibilityScope::Owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lr.state, TerminalState::Lost);
    assert_eq!(lr.exit.as_deref(), Some("lost"));
    assert!(lr.ended_ms.is_some());

    let ls = store
        .terminal_get(&local_settled.id, VisibilityScope::Owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ls.state, TerminalState::Settled);

    let rr = store
        .terminal_get(&remote_running.id, VisibilityScope::Owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rr.state, TerminalState::Running);
}

#[tokio::test]
async fn replica_peer_batch_reindexes_local_fts5_and_preserves_privacy() {
    let (store, _dir) = open_store("terminals-replica-fts", Some("eng-local")).await;

    let peer_public_id = TerminalRecordId::generate();
    let peer_private_id = TerminalRecordId::generate();
    let peer_cmd_id = generate_ulid();

    // Simulate replica::attach applying rows directly into SQLite (bypassing Store::terminal_insert)
    {
        let mut tx = store.begin_write().await.unwrap();
        sqlx::query(
            "INSERT INTO terminal_records \
             (id, kind, engine, command, cwd, state, started_ms, agent_visible, \
              visible_sessions_json, pinned, has_shell_integration, plain_summary, updated_ms) \
             VALUES (?1, 'agent_pty', 'eng-peer', 'deploy.sh', '/srv', 'settled', 1000, 1, \
                     '[]', 0, 1, 'replicated_peer_public_phrase', 1000)",
        )
        .bind(peer_public_id.as_str())
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO terminal_records \
             (id, kind, engine, command, cwd, state, started_ms, agent_visible, \
              visible_sessions_json, pinned, has_shell_integration, plain_summary, updated_ms) \
             VALUES (?1, 'owner_pty', 'eng-peer', 'zsh', '/home', 'settled', 1100, 0, \
                     '[]', 0, 0, 'replicated_peer_private_phrase', 1100)",
        )
        .bind(peer_private_id.as_str())
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO terminal_commands \
             (id, terminal_id, seq, command_text, cwd, exit_code, started_ms, output_preview) \
             VALUES (?1, ?2, 3, 'kubectl rollout status', '/srv', 0, 1050, 'rollout_peer_cmd_token')",
        )
        .bind(&peer_cmd_id)
        .bind(peer_public_id.as_str())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    // Not in local FTS5 yet
    assert!(
        store
            .terminal_search("replicated_peer_public_phrase", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .is_empty()
    );

    // Resolve command parent PK + run peer-batch reindex hook
    let parent_ids = store
        .terminal_ids_for_command_pks(&[peer_cmd_id])
        .await
        .unwrap();
    assert_eq!(parent_ids, vec![peer_public_id.as_str().to_owned()]);

    store
        .terminal_reindex_from_replicated(&[
            peer_public_id.as_str().to_owned(),
            peer_private_id.as_str().to_owned(),
        ])
        .await
        .unwrap();

    // Public peer record + command now searchable by both Owner and Agent
    let pub_hits = store
        .terminal_search("rollout_peer_cmd_token", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(pub_hits.hits.len(), 1);
    assert_eq!(pub_hits.hits[0].id, peer_public_id);
    assert_eq!(pub_hits.hits[0].command_seq, Some(3));
    assert!(!pub_hits.hits[0].is_local_transcript);

    // Private peer owner terminal searchable by Owner ONLY, hidden from Agent
    let priv_owner = store
        .terminal_search("replicated_peer_private_phrase", 10, VisibilityScope::Owner)
        .await
        .unwrap();
    assert_eq!(priv_owner.hits.len(), 1);
    let priv_agent = store
        .terminal_search("replicated_peer_private_phrase", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert!(priv_agent.hits.is_empty());

    // Simulate replicated tombstone delete + reindex -> removed from FTS5
    {
        let mut tx = store.begin_write().await.unwrap();
        sqlx::query("DELETE FROM terminal_records WHERE id = ?")
            .bind(peer_public_id.as_str())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    store
        .terminal_reindex_from_replicated(&[peer_public_id.as_str().to_owned()])
        .await
        .unwrap();
    assert!(
        store
            .terminal_search("replicated_peer_public_phrase", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .is_empty()
    );
}

#[test]
fn scrub_terminal_event_redacts_text_and_key_paste_and_echo_off() {
    let redact = |s: &str| s.replace("sk-live-secret-9999", "[REDACTED]");

    let mut ev = TerminalEvent::Input {
        at_ms: 100,
        actor: Actor::Owner,
        text: Some("export TOKEN=sk-live-secret-9999".to_owned()),
        keys: vec![
            tools::pty::Key::Enter,
            tools::pty::Key::Paste("paste:sk-live-secret-9999:end".to_owned()),
        ],
        suppressed_echo_off: false,
        raw_offset: 10,
    };
    scrub_terminal_event_with(&mut ev, &redact);
    match ev {
        TerminalEvent::Input { text, keys, .. } => {
            assert_eq!(text.as_deref(), Some("export TOKEN=[REDACTED]"));
            assert_eq!(
                keys,
                vec![
                    tools::pty::Key::Enter,
                    tools::pty::Key::Paste("paste:[REDACTED]:end".to_owned()),
                ]
            );
        }
        other => panic!("unexpected event variant: {other:?}"),
    }

    let mut suppressed = TerminalEvent::Input {
        at_ms: 101,
        actor: Actor::Owner,
        text: Some("hunter2".to_owned()),
        keys: vec![tools::pty::Key::Paste("hunter2".to_owned())],
        suppressed_echo_off: true,
        raw_offset: 12,
    };
    scrub_terminal_event_with(&mut suppressed, &redact);
    match suppressed {
        TerminalEvent::Input { text, keys, .. } => {
            assert!(text.is_none());
            assert!(keys.is_empty());
        }
        other => panic!("unexpected event variant: {other:?}"),
    }
}

#[tokio::test]
async fn gc_evict_candidate_rechecks_pinned_and_running_inside_txn_before_removing_files() {
    let (store, dir) = open_store("terminals-gc-toctou", Some("eng-1")).await;
    let data_dir = dir.path();
    let sess = SessionId::new();

    let mut rec = sample_record(TerminalKind::AgentPty, "eng-1", Some(sess), 1_000);
    rec.state = TerminalState::Settled;
    rec.ended_ms = Some(2_000);
    rec.disk_bytes = 500;
    rec.plain_summary = "toctou_pinned_survivor_token".to_owned();
    store.terminal_insert(&rec).await.unwrap();

    let cmd = TerminalCommand {
        id: generate_ulid(),
        terminal_id: rec.id.clone(),
        seq: 1,
        command_text: Some("echo keep_me".to_owned()),
        cwd: None,
        exit_code: Some(0),
        started_ms: 1_100,
        ended_ms: Some(1_200),
        raw_start: 0,
        raw_end: Some(16),
        plain_start: 0,
        plain_end: Some(16),
        output_preview: "keep_me".to_owned(),
    };
    store.terminal_command_put(&cmd).await.unwrap();

    let tdir = terminal_dir(data_dir, &rec.id);
    std::fs::create_dir_all(&tdir).unwrap();
    std::fs::write(plain_txt_path(data_dir, &rec.id), "keep_me\n").unwrap();

    // Simulate concurrent pin racing between candidate selection and eviction.
    store.terminal_pin(&rec.id, true).await.unwrap().unwrap();

    let evicted = store
        .terminal_gc_evict_candidate(data_dir, &rec.id)
        .await
        .unwrap();
    assert!(
        !evicted,
        "concurrently pinned candidate must not be evicted"
    );

    // DB row, commands, FTS, and on-disk files MUST all survive intact.
    assert!(
        store
            .terminal_get(&rec.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store
            .terminal_commands(&rec.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .terminal_search("toctou_pinned_survivor_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    assert!(plain_txt_path(data_dir, &rec.id).exists());

    // Once unpinned, eviction succeeds and cleans DB + FTS + commands + disk.
    store.terminal_pin(&rec.id, false).await.unwrap().unwrap();
    let evicted = store
        .terminal_gc_evict_candidate(data_dir, &rec.id)
        .await
        .unwrap();
    assert!(evicted);
    assert!(
        store
            .terminal_get(&rec.id, VisibilityScope::Owner)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!tdir.exists());
}

#[tokio::test]
async fn reconcile_command_fts_clears_stale_deleted_command_text_and_preserves_local_body() {
    let (store, _dir) = open_store("terminals-reconcile-cmd-fts", Some("eng-1")).await;
    let sess = SessionId::new();

    let mut rec = sample_record(TerminalKind::AgentPty, "eng-1", Some(sess), 1_000);
    rec.plain_summary = "short summary".to_owned();
    store.terminal_insert(&rec).await.unwrap();

    // Give the terminal a longer local plain.txt body in FTS.
    let long_body = format!("{} preserved_local_transcript_token", "x".repeat(256));
    store
        .terminal_reindex_fts(&rec.id, Some(&long_body))
        .await
        .unwrap();

    let cmd1 = TerminalCommand {
        id: generate_ulid(),
        terminal_id: rec.id.clone(),
        seq: 1,
        command_text: Some("alpha_ephemeral_cmd_token".to_owned()),
        cwd: None,
        exit_code: Some(0),
        started_ms: 1_100,
        ended_ms: Some(1_200),
        raw_start: 0,
        raw_end: Some(10),
        plain_start: 0,
        plain_end: Some(10),
        output_preview: "alpha_ephemeral_preview_token".to_owned(),
    };
    let cmd2 = TerminalCommand {
        id: generate_ulid(),
        terminal_id: rec.id.clone(),
        seq: 2,
        command_text: Some("beta_kept_cmd_token".to_owned()),
        cwd: None,
        exit_code: Some(0),
        started_ms: 1_300,
        ended_ms: Some(1_400),
        raw_start: 10,
        raw_end: Some(20),
        plain_start: 10,
        plain_end: Some(20),
        output_preview: String::new(),
    };
    store.terminal_command_put(&cmd1).await.unwrap();
    store.terminal_command_put(&cmd2).await.unwrap();

    assert_eq!(
        store
            .terminal_search("alpha_ephemeral_cmd_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );

    // Simulate a replicated standalone command delete bypassing local FTS maintenance.
    sqlx::query("DELETE FROM terminal_commands WHERE id = ?")
        .bind(&cmd1.id)
        .execute(&store.write)
        .await
        .unwrap();

    let reconciled = store.terminal_reconcile_command_fts().await.unwrap();
    assert_eq!(reconciled, 1);

    assert!(
        store
            .terminal_search("alpha_ephemeral_cmd_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .is_empty(),
        "deleted command text must be purged from FTS"
    );
    assert!(
        store
            .terminal_search("alpha_ephemeral_preview_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .is_empty(),
        "deleted command preview must be purged from FTS"
    );
    assert_eq!(
        store
            .terminal_search("beta_kept_cmd_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        store
            .terminal_search(
                "preserved_local_transcript_token",
                10,
                VisibilityScope::Owner
            )
            .await
            .unwrap()
            .hits
            .len(),
        1,
        "longer local plain.txt body must be preserved on command reconcile"
    );

    // Second pass is a no-op.
    assert_eq!(store.terminal_reconcile_command_fts().await.unwrap(), 0);
}

#[tokio::test]
async fn reconcile_replicated_fts_recovers_missing_stale_and_orphaned_rows_after_lag() {
    let (store, _dir) = open_store("terminals-reconcile-lag-fts", Some("eng-1")).await;
    let sess = SessionId::new();

    let mut rec_missing = sample_record(TerminalKind::AgentPty, "eng-remote", Some(sess), 1_000);
    rec_missing.plain_summary = "lag_missing_fts_token".to_owned();
    store.terminal_insert(&rec_missing).await.unwrap();

    let mut rec_stale = sample_record(TerminalKind::AgentPty, "eng-1", Some(sess), 2_000);
    rec_stale.plain_summary = "initial summary".to_owned();
    store.terminal_insert(&rec_stale).await.unwrap();
    let long_body = format!("{} lag_preserved_local_body_token", "y".repeat(256));
    store
        .terminal_reindex_fts(&rec_stale.id, Some(&long_body))
        .await
        .unwrap();

    let mut rec_orphan = sample_record(TerminalKind::AgentPty, "eng-remote", Some(sess), 3_000);
    rec_orphan.plain_summary = "lag_orphan_fts_token".to_owned();
    store.terminal_insert(&rec_orphan).await.unwrap();

    // Simulate missed replica batches during RecvError::Lagged:
    // 1. Missing FTS row for rec_missing
    sqlx::query("DELETE FROM terminal_history_fts WHERE terminal_id = ?")
        .bind(rec_missing.id.as_str())
        .execute(&store.write)
        .await
        .unwrap();
    // 2. Stale metadata/command on rec_stale
    sqlx::query("UPDATE terminal_records SET name = ? WHERE id = ?")
        .bind("lag_updated_title_token")
        .bind(rec_stale.id.as_str())
        .execute(&store.write)
        .await
        .unwrap();
    // 3. Orphaned FTS row after rec_orphan was deleted from terminal_records
    sqlx::query("DELETE FROM terminal_records WHERE id = ?")
        .bind(rec_orphan.id.as_str())
        .execute(&store.write)
        .await
        .unwrap();

    let reconciled = store.terminal_reconcile_replicated_fts().await.unwrap();
    assert_eq!(reconciled, 3);

    assert_eq!(
        store
            .terminal_search("lag_missing_fts_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        store
            .terminal_search("lag_updated_title_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        store
            .terminal_search("lag_preserved_local_body_token", 10, VisibilityScope::Owner)
            .await
            .unwrap()
            .hits
            .len(),
        1
    );
    let orphan_fts_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM terminal_history_fts WHERE terminal_id = ?")
            .bind(rec_orphan.id.as_str())
            .fetch_one(&store.read)
            .await
            .unwrap();
    assert_eq!(orphan_fts_count, 0, "orphaned FTS row must be deleted");

    // Idempotent second sweep.
    assert_eq!(store.terminal_reconcile_replicated_fts().await.unwrap(), 0);
}

#[test]
fn zst_streaming_grep_supports_spans_pagination_and_bounded_oversized_lines() {
    let dir = tempfile::tempdir().unwrap();
    let zst_path = dir.path().join("stream_grep.raw.log.zst");

    // Build a payload with:
    // - prefix skipped by `span_start`
    // - a pathological >256 KiB single line without '\n' containing a needle near the end
    // - a second line with a secret (must be redacted BEFORE grep) and a normal match
    // - a trailing suffix beyond `span_end`
    let prefix = "SKIP_PREFIX_MATCH\n";
    let huge_line = format!(
        "{}HUGE_NEEDLE_FOUND{}\n",
        "a".repeat(MAX_GREP_LINE_BYTES + 128),
        "b".repeat(64)
    );
    let line2 = "secret=sk-zst-secret-9999 SECOND_NEEDLE_OK\n";
    let suffix = "SKIP_SUFFIX_NEEDLE\n";

    let full = format!("{prefix}{huge_line}{line2}{suffix}");
    {
        let f = std::fs::File::create(&zst_path).unwrap();
        let mut enc = zstd::stream::Encoder::new(f, 3).unwrap();
        std::io::Write::write_all(&mut enc, full.as_bytes()).unwrap();
        enc.finish().unwrap();
    }

    let span_start = prefix.len() as u64;
    let span_end = (prefix.len() + huge_line.len() + line2.len()) as u64;
    let redact = |s: &str| s.replace("sk-zst-secret-9999", "[REDACTED]");
    let spans = |_s: &str| Vec::<std::ops::Range<usize>>::new();

    // 1. Grep must NOT match the skipped prefix, skipped suffix, or raw secret.
    let skip_matcher = GrepMatcher::compile("SKIP_").unwrap();
    let skip_page = read_zst_page_with(
        &zst_path,
        span_start,
        Some(span_end),
        None,
        4096,
        Some(&skip_matcher),
        0,
        &spans,
        &redact,
    )
    .unwrap();
    assert!(skip_page.text.is_empty());
    assert!(skip_page.eof);

    let secret_matcher = GrepMatcher::compile("sk-zst-secret").unwrap();
    let secret_page = read_zst_page_with(
        &zst_path,
        span_start,
        Some(span_end),
        None,
        4096,
        Some(&secret_matcher),
        0,
        &spans,
        &redact,
    )
    .unwrap();
    assert!(
        secret_page.text.is_empty(),
        "zst grep must redact before matching"
    );

    // 2. Oversized >256 KiB line is scanned in bounded chunks while preserving logical line numbers:
    //    HUGE_NEEDLE_FOUND is on logical line 1 (second chunk), SECOND_NEEDLE_OK is on line 2.
    let needle_matcher = GrepMatcher::compile("NEEDLE").unwrap();
    let page1 = read_zst_page_with(
        &zst_path,
        span_start,
        Some(span_end),
        Some(0),
        230,
        Some(&needle_matcher),
        0,
        &spans,
        &redact,
    )
    .unwrap();
    assert!(
        page1.text.starts_with("1: "),
        "oversized line continuation must keep line number 1, got: {:?}",
        page1.text
    );
    assert!(page1.text.contains("HUGE_NEEDLE_FOUND"));
    assert!(!page1.eof, "page1 should paginate before line 2");

    let page2 = read_zst_page_with(
        &zst_path,
        span_start,
        Some(span_end),
        Some(page1.end),
        4096,
        Some(&needle_matcher),
        0,
        &spans,
        &redact,
    )
    .unwrap();
    assert!(
        page2.text.starts_with("2: "),
        "line after oversized line must be line number 2, got: {:?}",
        page2.text
    );
    assert!(page2.text.contains("[REDACTED]"));
    assert!(page2.text.contains("SECOND_NEEDLE_OK"));
    assert!(!page2.text.contains("sk-zst-secret-9999"));
    assert!(page2.eof);
}
