//! Isolated integration tests for `PauseAllJobs` SIGSTOP/SIGCONT behavior
//! (items 5 and 6).
//!
//! Kept in its own integration-test binary so sending `SIGSTOP` to a child
//! process never triggers `brush-core`'s process-wide `SIGCHLD` stopped-child
//! monitor inside concurrent unit tests of `tools --lib`.

#![cfg(all(unix, not(target_os = "ios")))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runtime::kameo::actor::Spawn as _;
use runtime::{Runtime, SessionId};
use tools::shell::ShellTool;
use tools::{
    CancelJob, CancelOrigin, CloseOwnerTerminal, Jobs, ListJobs, OpenOwnerTerminal,
    OwnerTerminalInput, PauseAllJobs, SessionResources, Tool, ToolCx,
};

fn ps_stat(pid: u32) -> String {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Item 5: an agent-started shell job is SIGSTOPped while paused (state `T` via `ps -o stat= -p`)
/// and SIGCONTed (running again) after resume.
#[tokio::test]
async fn pause_all_sigstops_agent_shell_job_and_sigconts_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    let jobs = Jobs::spawn(Jobs::new(rt, Duration::ZERO, Duration::from_secs(60)));
    let session = SessionId::new();
    let pid_file = dir.path().join("agent_sleep.pid");

    let shell = ShellTool::new(jobs.clone(), false);
    let cx = ToolCx {
        session,
        call_id: "c_pause_job".into(),
        quiet: false,
        resources: Arc::new(SessionResources::durable(dir.path())),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };
    let cmd = format!("sh -c 'echo $$ > {:?}; exec sleep 60'", pid_file.display());
    let _ = shell
        .call(
            serde_json::from_value(serde_json::json!({ "command": cmd })).unwrap(),
            cx,
        )
        .await
        .unwrap();

    let job_id = jobs
        .ask(ListJobs(session))
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("agent shell job listed")
        .id;

    let deadline = Instant::now() + Duration::from_secs(5);
    let pgid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(p) = raw.trim().parse::<u32>()
        {
            break p;
        }
        assert!(
            Instant::now() < deadline,
            "pid file was not written in time"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // Pause: agent job's process group must enter stopped state ('T').
    let stopped = jobs.ask(PauseAllJobs { paused: true }).await.unwrap();
    assert!(
        stopped.contains(&pgid),
        "expected pgid {pgid} in stopped list: {stopped:?}"
    );
    let stop_deadline = Instant::now() + Duration::from_secs(3);
    let stat_paused = loop {
        let st = ps_stat(pgid);
        if st.starts_with('T') {
            break st;
        }
        assert!(
            Instant::now() < stop_deadline,
            "expected process {pgid} to enter state T while paused, got {st:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(stat_paused.starts_with('T'), "got {stat_paused:?}");

    // Resume: agent job's process group must leave stopped state ('T').
    let resumed = jobs.ask(PauseAllJobs { paused: false }).await.unwrap();
    assert!(
        resumed.contains(&pgid),
        "expected pgid {pgid} in resumed list: {resumed:?}"
    );
    let cont_deadline = Instant::now() + Duration::from_secs(3);
    let stat_resumed = loop {
        let st = ps_stat(pgid);
        if !st.is_empty() && !st.starts_with('T') {
            break st;
        }
        assert!(
            Instant::now() < cont_deadline,
            "expected process {pgid} to resume from state T, got {st:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(
        !stat_resumed.starts_with('T') && !stat_resumed.is_empty(),
        "got {stat_resumed:?}"
    );

    // Clean up the test job we spawned.
    let _ = jobs
        .ask(CancelJob {
            session,
            id: job_id,
            origin: CancelOrigin::Ui,
        })
        .await;
}

/// Item 6: an owner-opened PTY is NOT stopped by `pause_all` and keeps running
/// through pause and resume.
#[tokio::test]
async fn pause_all_does_not_stop_owner_pty() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    let jobs = Jobs::spawn(Jobs::new(rt, Duration::ZERO, Duration::from_secs(60)));
    let term_id = jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-test".into()),
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(Vec::new()),
            cwd: Some(dir.path().to_path_buf()),
            cols: 80,
            rows: 24,
            name: Some("owner-test".into()),
        })
        .await
        .unwrap();
    let pid_file = dir.path().join("owner_pty.pid");
    jobs.ask(OwnerTerminalInput {
        id: term_id.clone(),
        text: Some(format!("echo $$ > {:?}\n", pid_file.display())),
        keys: Vec::new(),
    })
    .await
    .unwrap();
    let pid_deadline = Instant::now() + Duration::from_secs(5);
    let pid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(p) = raw.trim().parse::<u32>()
        {
            break p;
        }
        assert!(
            Instant::now() < pid_deadline,
            "owner PTY did not write pid file in time"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    let stopped = jobs.ask(PauseAllJobs { paused: true }).await.unwrap();
    assert!(
        !stopped.contains(&pid),
        "owner PTY pid {pid} must never be SIGSTOPped: {stopped:?}"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    let stat_during_pause = ps_stat(pid);
    assert!(
        !stat_during_pause.is_empty() && !stat_during_pause.starts_with('T'),
        "owner PTY pid {pid} must stay running during pause_all, got stat={stat_during_pause:?}"
    );

    // Owner terminal remains interactive while paused.
    let marker = dir.path().join("owner_alive_while_paused");
    let cmd = format!("touch {}\n", marker.display());
    jobs.ask(OwnerTerminalInput {
        id: term_id.clone(),
        text: Some(cmd),
        keys: Vec::new(),
    })
    .await
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "owner PTY did not execute command while engine was paused"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let _ = jobs.ask(PauseAllJobs { paused: false }).await.unwrap();
    let stat_after_resume = ps_stat(pid);
    assert!(
        !stat_after_resume.is_empty() && !stat_after_resume.starts_with('T'),
        "owner PTY pid {pid} must remain running after resume, got stat={stat_after_resume:?}"
    );

    let _ = jobs
        .ask(CloseOwnerTerminal {
            id: term_id,
            origin: CancelOrigin::Ui,
            by_session: None,
        })
        .await;
}

/// Round 5: a job started in an owner-driven tree stays running (NOT state `T`),
/// while a job in a held tree is SIGSTOPped (state `T`).
#[tokio::test]
async fn round5_owner_tree_job_runs_while_held_tree_job_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    let jobs = Jobs::spawn(Jobs::new(
        rt.clone(),
        Duration::ZERO,
        Duration::from_secs(60),
    ));

    let held_session = SessionId::new();
    let owner_session = SessionId::new();
    let held_pid_file = dir.path().join("held_sleep.pid");
    let owner_pid_file = dir.path().join("owner_sleep.pid");
    let shell = ShellTool::new(jobs.clone(), false);

    // 1. Start a job in the held tree before pause turns on.
    let held_cmd = format!(
        "sh -c 'echo $$ > {:?}; exec sleep 60'",
        held_pid_file.display()
    );
    let _ = shell
        .call(
            serde_json::from_value(serde_json::json!({ "command": held_cmd })).unwrap(),
            ToolCx {
                session: held_session,
                call_id: "c_held_job".into(),
                quiet: false,
                resources: Arc::new(SessionResources::durable(dir.path())),
                cancel: tokio_util::sync::CancellationToken::new(),
                promote_after: None,
            },
        )
        .await
        .unwrap();
    let held_job_id = jobs
        .ask(ListJobs(held_session))
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("held shell job listed")
        .id;

    let deadline = Instant::now() + Duration::from_secs(5);
    let held_pgid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&held_pid_file)
            && let Ok(p) = raw.trim().parse::<u32>()
        {
            break p;
        }
        assert!(Instant::now() < deadline, "held pid file not written");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // 2. Engage pause_all and SIGSTOP held jobs.
    rt.pause_all_gate()
        .set(runtime::PauseAll::active(1_700_000_000_000, "test"))
        .unwrap();
    let stopped = jobs.ask(PauseAllJobs { paused: true }).await.unwrap();
    assert!(
        stopped.contains(&held_pgid),
        "held pgid {held_pgid} must be SIGSTOPped: {stopped:?}"
    );

    // 3. Mark owner_session owner-driven and start a job in it while paused.
    rt.pause_all_gate()
        .mark_owner_driven(owner_session, owner_session);
    let owner_cmd = format!(
        "sh -c 'echo $$ > {:?}; exec sleep 60'",
        owner_pid_file.display()
    );
    let _ = shell
        .call(
            serde_json::from_value(serde_json::json!({ "command": owner_cmd })).unwrap(),
            ToolCx {
                session: owner_session,
                call_id: "c_owner_job".into(),
                quiet: false,
                resources: Arc::new(SessionResources::durable(dir.path())),
                cancel: tokio_util::sync::CancellationToken::new(),
                promote_after: None,
            },
        )
        .await
        .unwrap();
    let owner_job_id = jobs
        .ask(ListJobs(owner_session))
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("owner shell job listed")
        .id;

    let deadline = Instant::now() + Duration::from_secs(5);
    let owner_pgid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&owner_pid_file)
            && let Ok(p) = raw.trim().parse::<u32>()
        {
            break p;
        }
        assert!(Instant::now() < deadline, "owner pid file not written");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // Even a repeat PauseAllJobs { paused: true } must NOT stop the owner-driven job.
    let stopped_again = jobs.ask(PauseAllJobs { paused: true }).await.unwrap();
    assert!(
        !stopped_again.contains(&owner_pgid),
        "owner-driven job pgid {owner_pgid} must NOT be SIGSTOPped: {stopped_again:?}"
    );

    let check_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let held_stat = ps_stat(held_pgid);
        let owner_stat = ps_stat(owner_pgid);
        if held_stat.starts_with('T') && !owner_stat.is_empty() && !owner_stat.starts_with('T') {
            break;
        }
        assert!(
            Instant::now() < check_deadline,
            "expected held job in state T (got {held_stat:?}) and owner job running (got {owner_stat:?})"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Resume and wait for held job to leave state T before cancelling cleanly.
    let _ = jobs.ask(PauseAllJobs { paused: false }).await.unwrap();
    let cont_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let st = ps_stat(held_pgid);
        if !st.is_empty() && !st.starts_with('T') {
            break;
        }
        assert!(
            Instant::now() < cont_deadline,
            "held job {held_pgid} did not resume from state T, got {st:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    rt.pause_all_gate()
        .set(runtime::PauseAll::inactive())
        .unwrap();
    for (sess, jid) in [(held_session, held_job_id), (owner_session, owner_job_id)] {
        let _ = jobs
            .ask(CancelJob {
                session: sess,
                id: jid,
                origin: CancelOrigin::Ui,
            })
            .await;
    }
}
