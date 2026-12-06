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
