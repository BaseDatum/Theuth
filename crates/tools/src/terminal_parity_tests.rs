//! Unified terminal parity test suite.
//!
//! Runs every terminal action against an agent PTY, an owner terminal, and a
//! mocked remote engine backed by a second [`Jobs`] actor to prove behavioral
//! parity across all three targets.

use std::borrow::Cow;
#[cfg(unix)]
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kameo::Actor;
use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use runtime::{Runtime, SessionId};

use crate::activity::{ActivitySink, Admission, Admit, Notice, Settle};
use crate::approval::{Approval, ApprovalRequested, Decision, Resolve};
#[cfg(unix)]
use crate::jobs::InstallTerminalMesh;
use crate::jobs::tests::{Fx, fixture};
use crate::jobs::{
    CancelJob, CancelJobArgs, CancelJobTool, CancelOrigin, InstallActivity, JobEvent, JobExit,
    JobId, Jobs, JobsArgs, JobsTool, SetOwnerIdle,
};
use crate::pty::{
    AttachWatcher, CloseOwnerTerminal, Key, ListAllTerminals, OpenOwnerTerminal,
    OwnerTerminalInput, OwnerTerminalResize, Screen, ScreenArgs, ScreenTool, SendArgs, SendInput,
    SendTool, StartArgs, StartTool, TerminalInfo, TerminalMesh, TerminalWake, Wait, WaitArgs,
    WaitTool,
};
#[cfg(unix)]
use crate::pty::{Signal, TerminalOpener};
use crate::registry::tests::registry_with;
use crate::registry::{Invoke, SetApprovals};
use crate::secrets::{Secrets, test_override};
use crate::{Policy, Risk, SessionResources, Tool, ToolCall, ToolCx, ToolOutput};

fn cx(fx: &Fx, session: SessionId) -> ToolCx {
    ToolCx {
        session,
        call_id: String::new(),
        quiet: false,
        resources: SessionResources::durable_arc(&fx.dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

fn start_args(cmd: &str) -> StartArgs {
    StartArgs {
        command: cmd.into(),
        name: None,
        cwd: None,
        env: None,
        ready: None,
        idle_secs: Some(0),
    }
}

fn pty_tools(
    fx: &Fx,
) -> (
    StartTool,
    SendTool,
    ScreenTool,
    WaitTool,
    JobsTool,
    CancelJobTool,
) {
    (
        StartTool::new(
            fx.jobs.clone(),
            Arc::default(),
            Duration::from_secs(30),
            Arc::new(AtomicU64::new(0)),
            None,
        ),
        SendTool(fx.jobs.clone()),
        ScreenTool(fx.jobs.clone()),
        WaitTool(fx.jobs.clone()),
        JobsTool(fx.jobs.clone()),
        CancelJobTool(fx.jobs.clone()),
    )
}

fn rows(out: &ToolOutput) -> Vec<String> {
    serde_json::from_value(out.structured.as_ref().unwrap()["rows"].clone()).unwrap()
}

/// Recording [`ActivitySink`] actor: captures every `Admit`, `Settle`, and
/// `Notice` (including `Notice::TerminalIdle` and `Notice::TerminalResult`).
#[derive(Actor, Default)]
struct Recorder {
    next_op: AtomicU64,
    admits: Arc<Mutex<Vec<(SessionId, String)>>>,
    notices: Arc<Mutex<Vec<Notice>>>,
}

impl Message<Admit> for Recorder {
    type Reply = Admission;

    async fn handle(&mut self, m: Admit, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let _ = self.next_op.fetch_add(1, SeqCst);
        self.admits
            .lock()
            .unwrap()
            .push((m.0.owner, format!("{:?}", m.0.kind)));
        Admission::Admitted
    }
}

impl Message<Settle> for Recorder {
    type Reply = ();

    async fn handle(&mut self, _: Settle, _: &mut Context<Self, Self::Reply>) {}
}

impl Message<Notice> for Recorder {
    type Reply = ();

    async fn handle(&mut self, m: Notice, _: &mut Context<Self, Self::Reply>) {
        self.notices.lock().unwrap().push(m);
    }
}

/// Mock [`TerminalMesh`] bridging two in-process [`Jobs`] actors (`local` ↔
/// `remote`) to test remote routing and remote wake-up delivery end-to-end.
#[cfg_attr(not(unix), allow(dead_code))]
struct MockMesh {
    local_name: String,
    remote_name: String,
    remote_jobs: ActorRef<Jobs>,
    local_sink: ActivitySink,
    remote_wakes: Arc<Mutex<Vec<(String, TerminalWake)>>>,
}

#[async_trait::async_trait]
impl TerminalMesh for MockMesh {
    fn local_engine(&self) -> String {
        self.local_name.clone()
    }

    fn resolve_engine(&self, engine: &str) -> Result<Option<String>, String> {
        let e = engine.trim();
        if e.is_empty() || e == self.local_name {
            Ok(None)
        } else if e == self.remote_name {
            Ok(Some(self.remote_name.clone()))
        } else {
            Err(format!("unknown engine `{e}`"))
        }
    }

    async fn list_remote(&self, only_peer: Option<&str>) -> Result<Vec<TerminalInfo>, String> {
        if let Some(peer) = only_peer
            && peer != self.remote_name
        {
            return Err(format!("unknown peer `{peer}`"));
        }
        let mut list = self
            .remote_jobs
            .ask(ListAllTerminals {
                engine: None,
                include_remote: false,
            })
            .await
            .map_err(|e| e.to_string())?;
        for t in &mut list {
            t.engine = self.remote_name.clone();
        }
        Ok(list)
    }

    async fn screen(&self, peer: &str, session: SessionId, id: &str) -> Result<ToolOutput, String> {
        if peer != self.remote_name {
            return Err(format!("unknown peer `{peer}`"));
        }
        self.remote_jobs
            .ask(Screen {
                session,
                id: id.to_owned(),
                engine: None,
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(s) => s,
                other => other.to_string(),
            })
    }

    async fn send(
        &self,
        peer: &str,
        session: SessionId,
        session_engine: &str,
        args: SendArgs,
    ) -> Result<ToolOutput, String> {
        if peer != self.remote_name {
            return Err(format!("unknown peer `{peer}`"));
        }
        self.remote_jobs
            .ask(SendInput {
                session,
                session_engine: Some(session_engine.to_owned()),
                args,
                activity: None,
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(s) => s,
                other => other.to_string(),
            })
    }

    async fn wait(
        &self,
        peer: &str,
        session: SessionId,
        session_engine: &str,
        args: WaitArgs,
    ) -> Result<ToolOutput, String> {
        if peer != self.remote_name {
            return Err(format!("unknown peer `{peer}`"));
        }
        self.remote_jobs
            .ask(Wait {
                session,
                session_engine: Some(session_engine.to_owned()),
                call_id: String::new(),
                args,
                activity: None,
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(s) => s,
                other => other.to_string(),
            })
    }

    async fn cancel(&self, peer: &str, session: SessionId, id: &str) -> Result<(), String> {
        if peer != self.remote_name {
            return Err(format!("unknown peer `{peer}`"));
        }
        self.remote_jobs
            .ask(CancelJob {
                session,
                id: JobId(id.to_owned()),
                origin: CancelOrigin::Tool,
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(s) => s,
                other => other.to_string(),
            })
    }

    async fn watch(
        &self,
        peer: &str,
        id: &str,
        session: SessionId,
        session_engine: &str,
        arm_idle: bool,
    ) -> Result<(), String> {
        if peer != self.remote_name {
            return Err(format!("unknown peer `{peer}`"));
        }
        self.remote_jobs
            .ask(AttachWatcher {
                id: id.to_owned(),
                engine: None,
                session,
                session_engine: Some(session_engine.to_owned()),
                arm_idle,
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(s) => s,
                other => other.to_string(),
            })
    }

    async fn deliver_wake(&self, target_engine: &str, wake: TerminalWake) -> Result<(), String> {
        self.remote_wakes
            .lock()
            .unwrap()
            .push((target_engine.to_owned(), wake.clone()));
        let notice = match wake {
            TerminalWake::Idle { session, event } => Notice::TerminalIdle { session, event },
            TerminalWake::Result { session, event } => Notice::TerminalResult { session, event },
        };
        self.local_sink.notify(notice);
        Ok(())
    }
}

/// Minimal test [`Secrets`] implementation that redacts a single literal value.
struct TestSecret {
    literal: String,
    placeholder: String,
}

impl Secrets for TestSecret {
    fn expand(&self, _args: &mut serde_json::Value) -> Result<usize, String> {
        Ok(0)
    }

    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if text.contains(&self.literal) {
            Cow::Owned(text.replace(&self.literal, &self.placeholder))
        } else {
            Cow::Borrowed(text)
        }
    }

    fn redact_value(&self, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) => {
                if s.contains(&self.literal) {
                    *s = s.replace(&self.literal, &self.placeholder);
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(|x| self.redact_value(x)),
            serde_json::Value::Object(o) => o.values_mut().for_each(|x| self.redact_value(x)),
            _ => {}
        }
    }

    fn redact_spans(&self, text: &str) -> Vec<Range<usize>> {
        text.match_indices(&self.literal)
            .map(|(start, m)| start..start + m.len())
            .collect()
    }

    fn max_literal_len(&self) -> usize {
        self.literal.len()
    }
}

async fn wait_screen_contains(
    screen: &ScreenTool,
    fx: &Fx,
    session: SessionId,
    id: &str,
    needle: &str,
    within: Duration,
) -> ToolOutput {
    let deadline = Instant::now() + within;
    loop {
        let out = Tool::call(
            screen,
            ScreenArgs {
                id: id.into(),
                engine: None,
            },
            cx(fx, session),
        )
        .await
        .unwrap();
        if !out.is_error && out.content.contains(needle) {
            return out;
        }
        assert!(
            Instant::now() < deadline,
            "screen for `{id}` never contained `{needle}`; last: {}",
            out.content
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 1. Same byte stream gives an identical `screen` on agent PTY and owner
/// terminal; `screen` reflects the terminal's real current size and reading
/// never resizes it; `THEUTH_AGENT_PTY` is set on agent PTY and removed on
/// owner terminal.
#[tokio::test]
async fn parity_screen_identical_bytes_real_size_and_env() {
    let _secrets = crate::secrets::test_secrets_read();
    let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let (start, _, screen, _, _, _) = pty_tools(&fx);

    let script = r"printf 'hello\rX\nline2\nENV=%s\n' ${THEUTH_AGENT_PTY:-unset}; sleep 30";

    // Agent PTY
    let out = Tool::call(&start, start_args(script), cx(&fx, fx.session))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    // Owner terminal at matching 40×120 initially
    let owner_id = fx
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-screen".into()),
            name: Some("owner-screen".into()),
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), script.into()]),
            cwd: Some(fx.dir.clone()),
            rows: 40,
            cols: 120,
        })
        .await
        .unwrap();
    assert_eq!(owner_id, "owner-screen");

    let agent_out = wait_screen_contains(
        &screen,
        &fx,
        fx.session,
        "j1",
        "ENV=1",
        Duration::from_secs(5),
    )
    .await;
    let owner_out = wait_screen_contains(
        &screen,
        &fx,
        fx.session,
        "owner-screen",
        "ENV=unset",
        Duration::from_secs(5),
    )
    .await;

    // Rendered lines for the identical prefix (`printf 'hello\rX\nline2\n'`) match identically.
    let agent_rows = rows(&agent_out);
    let owner_rows = rows(&owner_out);
    assert_eq!(&agent_rows[..2], &["Xello", "line2"], "{agent_rows:?}");
    assert_eq!(&owner_rows[..2], &["Xello", "line2"], "{owner_rows:?}");
    // Env invariant: agent has THEUTH_AGENT_PTY=1, owner has it removed.
    assert!(agent_rows.iter().any(|r| r == "ENV=1"), "{agent_rows:?}");
    assert!(
        owner_rows.iter().any(|r| r == "ENV=unset"),
        "{owner_rows:?}"
    );

    // Real current size reflected in `screen`, and reading does NOT resize.
    fx.jobs
        .ask(OwnerTerminalResize {
            id: "owner-screen".into(),
            rows: 15,
            cols: 60,
        })
        .await
        .unwrap();
    let resized = Tool::call(
        &screen,
        ScreenArgs {
            id: "owner-screen".into(),
            engine: None,
        },
        cx(&fx, fx.session),
    )
    .await
    .unwrap();
    assert!(
        resized.content.contains("60×15"),
        "expected real size 60×15 in header: {}",
        resized.content
    );
    assert_eq!(
        resized.structured.as_ref().unwrap()["size"],
        serde_json::json!([15, 60])
    );
    // Reading again confirms size was not mutated by `screen`.
    let after_read = Tool::call(
        &screen,
        ScreenArgs {
            id: "owner-screen".into(),
            engine: None,
        },
        cx(&fx, fx.session),
    )
    .await
    .unwrap();
    assert_eq!(
        after_read.structured.as_ref().unwrap()["size"],
        serde_json::json!([15, 60])
    );

    fx.jobs
        .ask(CancelJob {
            session: fx.session,
            id: JobId("j1".into()),
            origin: CancelOrigin::Shutdown,
        })
        .await
        .unwrap();
    fx.jobs
        .ask(CloseOwnerTerminal {
            id: "owner-screen".into(),
            origin: CancelOrigin::Shutdown,
            by_session: None,
        })
        .await
        .unwrap();
}

/// 2. `wait`: match, timeout, and exit on BOTH agent PTY and owner terminal.
#[tokio::test]
async fn parity_wait_match_timeout_and_exit() {
    let _secrets = crate::secrets::test_secrets_read();
    let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let (start, send, _, wait, _, _) = pty_tools(&fx);

    let cmd = "sleep 0.3; echo READY_MARKER; read line; sleep 0.4; exit 0";

    // Start agent PTY
    let out = Tool::call(&start, start_args(cmd), cx(&fx, fx.session))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    // Open owner terminal
    fx.jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-wait".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), cmd.into()]),
            cwd: Some(fx.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    for id in ["j1", "owner-wait"] {
        // Match
        let matched = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: Some("READY_MARKER".into()),
                timeout: Some(5),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert!(!matched.is_error, "{id}: {}", matched.content);
        assert_eq!(
            matched.structured.as_ref().unwrap()["matched"],
            "READY_MARKER"
        );

        // Timeout
        let timed = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: Some("NEVER_APPEARS".into()),
                timeout: Some(1),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert!(!timed.is_error, "{id}: {}", timed.content);
        assert!(
            timed.content.contains("timed out after 1s"),
            "{id}: {}",
            timed.content
        );

        // Exit (unblock `read line` via `send`, then wait for exit with no pattern)
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: Some("go".into()),
                enter: Some(true),
                keys: None,
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        let exited = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: None,
                timeout: Some(5),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert!(!exited.is_error, "{id}: {}", exited.content);
        assert!(
            exited.content.contains("exited 0"),
            "{id}: expected exited 0 in {}",
            exited.content
        );
    }
}

/// 3. `send`: text, keys, and `signal: Signal::Int` stops a running `sleep` on
/// BOTH agent PTY and owner terminal.
#[cfg(unix)]
#[tokio::test]
async fn parity_send_text_keys_and_signal_int() {
    let _secrets = crate::secrets::test_secrets_read();
    let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let (start, send, _, wait, _, _) = pty_tools(&fx);

    // Interactive bash on both agent PTY and owner terminal so both test text,
    // keys (Ctrl-U / Enter), and SIGINT interrupting a foreground `sleep 30`.
    let out = Tool::call(&start, start_args("bash --norc -i"), cx(&fx, fx.session))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    fx.jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-send".into()),
            name: None,
            program: Some(PathBuf::from("bash")),
            argv: Some(vec!["--norc".into(), "-i".into()]),
            cwd: Some(fx.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    for id in ["j1", "owner-send"] {
        // Text + Enter
        let out = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: Some("echo TEXT_OK".into()),
                enter: Some(true),
                keys: None,
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert!(!out.is_error, "{id}: {}", out.content);
        let w = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: Some("TEXT_OK".into()),
                timeout: Some(5),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert_eq!(w.structured.as_ref().unwrap()["matched"], "TEXT_OK");

        // Keys (type without enter, then send Key::Enter)
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: Some("echo KEYS_OK".into()),
                enter: Some(false),
                keys: Some(vec![Key::Enter]),
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        let w = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: Some("KEYS_OK".into()),
                timeout: Some(5),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert_eq!(w.structured.as_ref().unwrap()["matched"], "KEYS_OK");

        // Signal INT stops a foreground `sleep 30`, then echo AFTER_INT runs.
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: Some("sleep 30; echo AFTER_INT".into()),
                enter: Some(true),
                keys: None,
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: None,
                enter: None,
                keys: None,
                signal: Some(Signal::Int),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        // Verify shell survived SIGINT (or sleep ended) and responds to new input.
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: Some("echo STILL_ALIVE".into()),
                enter: Some(true),
                keys: None,
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        let w = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: Some("STILL_ALIVE".into()),
                timeout: Some(5),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert_eq!(
            w.structured.as_ref().unwrap()["matched"],
            "STILL_ALIVE",
            "{id}: SIGINT should interrupt sleep 30 and return to prompt: {}",
            w.content
        );
    }

    fx.jobs
        .ask(CancelJob {
            session: fx.session,
            id: JobId("j1".into()),
            origin: CancelOrigin::Shutdown,
        })
        .await
        .unwrap();
    fx.jobs
        .ask(CloseOwnerTerminal {
            id: "owner-send".into(),
            origin: CancelOrigin::Shutdown,
            by_session: None,
        })
        .await
        .unwrap();
}

/// 4. An unattached owner terminal registers NO `Activity` guard and wakes
/// nobody even when typed into; once attached to a session, idle produces
/// `Notice::TerminalIdle` (`<job_idle>`) and exit produces
/// `Notice::TerminalResult` (`<job_result>`) with its exit code — only for
/// attached sessions.
#[tokio::test]
async fn parity_owner_terminal_wakeups_and_no_activity_guard() {
    let _secrets = crate::secrets::test_secrets_read();
    let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let rec = Recorder::default();
    let admits = Arc::clone(&rec.admits);
    let notices = Arc::clone(&rec.notices);
    let rec_ref = Recorder::spawn(rec);
    fx.jobs
        .tell(InstallActivity(ActivitySink::new(rec_ref)))
        .await
        .unwrap();
    fx.jobs
        .tell(SetOwnerIdle(Duration::from_secs(1)))
        .await
        .unwrap();

    let attached_session = fx.session;
    let bystander_session = SessionId::new();

    fx.jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-wake".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "cat; exit 42".into()]),
            cwd: Some(fx.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    // Standing order: opening an owner terminal registers NO blocking Activity op.
    assert!(
        admits.lock().unwrap().is_empty(),
        "owner terminal must never register Activity guards: {:?}",
        admits.lock().unwrap()
    );

    // Owner typing while unattached wakes NOBODY.
    fx.jobs
        .ask(OwnerTerminalInput {
            id: "owner-wake".into(),
            text: Some("hello alone\r".into()),
            keys: Vec::new(),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(
        notices.lock().unwrap().is_empty(),
        "unattached owner terminal must wake nobody: {:?}",
        notices.lock().unwrap()
    );

    // Now attach `attached_session` (as `[attached terminal ...]` does).
    fx.jobs
        .ask(AttachWatcher {
            id: "owner-wake".into(),
            engine: None,
            session: attached_session,
            session_engine: None,
            arm_idle: true,
        })
        .await
        .unwrap();

    // Wait for `<job_idle>` notice on `attached_session`.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let got_idle = notices.lock().unwrap().iter().any(|n| {
            matches!(
                n,
                Notice::TerminalIdle {
                    session,
                    event: JobEvent::Idle { id, .. },
                } if *session == attached_session && id.0 == "owner-wake"
            )
        });
        if got_idle {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected Notice::TerminalIdle for attached owner terminal; got {:?}",
            notices.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Exit `cat` with Ctrl-D so the shell exits with code 42.
    fx.jobs
        .ask(OwnerTerminalInput {
            id: "owner-wake".into(),
            text: None,
            keys: vec![Key::CtrlD],
        })
        .await
        .unwrap();

    // Wait for `<job_result>` notice with exit code 42.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let got_result = notices.lock().unwrap().iter().any(|n| {
            matches!(
                n,
                Notice::TerminalResult {
                    session,
                    event: JobEvent::Finished {
                        id,
                        exit: JobExit::Exited(42),
                        ..
                    },
                } if *session == attached_session && id.0 == "owner-wake"
            )
        });
        if got_result {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected Notice::TerminalResult with exit 42; got {:?}",
            notices.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Bystander session never received any notice.
    assert!(
        notices.lock().unwrap().iter().all(|n| match n {
            Notice::TerminalIdle { session, .. } | Notice::TerminalResult { session, .. } => {
                *session != bystander_session
            }
            _ => true,
        }),
        "bystander session must never be woken"
    );
}

type SeenApprovals = Arc<Mutex<Vec<(SessionId, String, Risk, bool)>>>;

/// Approver actor for testing human-only approval requests in `ToolRegistry`.
#[derive(Actor)]
struct RecordingApprover {
    approval: ActorRef<Approval>,
    seen: SeenApprovals,
    decision: Decision,
}

impl Message<ApprovalRequested> for RecordingApprover {
    type Reply = ();

    async fn handle(&mut self, m: ApprovalRequested, _: &mut Context<Self, Self::Reply>) {
        self.seen
            .lock()
            .unwrap()
            .push((m.session, m.tool, m.risk, m.human_only));
        let _ = self
            .approval
            .ask(Resolve {
                id: m.id,
                decision: self.decision,
            })
            .await;
    }
}

/// 5. `cancel_job` on an owner terminal (or another session's terminal, or a
/// remote terminal) asks the owner first (Risk::Destructive + human_only); on
/// the agent's own job it is Mutating and does NOT ask when approvals are off.
#[tokio::test]
async fn parity_cancel_job_risk_and_owner_approval() {
    let _secrets = crate::secrets::test_secrets_read();
    let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let (start, _, _, _, _, cancel_tool) = pty_tools(&fx);
    let session_a = fx.session;
    let session_b = SessionId::new();

    // Start agent PTY owned by session_a
    let out = Tool::call(&start, start_args("sleep 30"), cx(&fx, session_a))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    // Open owner terminal
    fx.jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-cancel".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "sleep 30".into()]),
            cwd: Some(fx.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    // Unit-level risk_for / human_only_for_session checks
    let own_args = crate::jobs::CancelJobArgs {
        id: "j1".into(),
        engine: None,
    };
    let owner_args = crate::jobs::CancelJobArgs {
        id: "owner-cancel".into(),
        engine: None,
    };
    let remote_args = crate::jobs::CancelJobArgs {
        id: "remote-node:main".into(),
        engine: None,
    };

    assert_eq!(cancel_tool.risk_for(session_a, &own_args), Risk::Mutating);
    assert!(!cancel_tool.human_only_for_session(Some(session_a), &own_args));

    assert_eq!(
        cancel_tool.risk_for(session_a, &owner_args),
        Risk::Destructive
    );
    assert!(cancel_tool.human_only_for_session(Some(session_a), &owner_args));

    assert_eq!(
        cancel_tool.risk_for(session_b, &own_args),
        Risk::Destructive
    );
    assert!(cancel_tool.human_only_for_session(Some(session_b), &own_args));

    assert_eq!(
        cancel_tool.risk_for(session_a, &remote_args),
        Risk::Destructive
    );
    assert!(cancel_tool.human_only_for_session(Some(session_a), &remote_args));

    // End-to-end through ToolRegistry + Approval actor with session approvals disabled
    let rt = Runtime::new(figment::Figment::new(), fx.dir.clone());
    let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
    let reg = registry_with(
        vec![Arc::new(CancelJobTool(fx.jobs.clone()))],
        None,
        Policy::default(),
        Some(approval.clone()),
    );
    // Turning approvals off skips prompts for Mutating calls, but human_only_for_session still asks!
    reg.ask(SetApprovals {
        session: Some(session_a),
        enabled: false,
        clear: false,
    })
    .await
    .unwrap();

    let seen: SeenApprovals = Arc::default();
    let approver = RecordingApprover::spawn(RecordingApprover {
        approval: approval.clone(),
        seen: Arc::clone(&seen),
        decision: Decision::Allow,
    });
    rt.subscribe::<RecordingApprover, ApprovalRequested>(&approver)
        .await;

    // 1) Cancelling own job j1 with approvals off: NO approval requested.
    let res = reg
        .ask(Invoke(ToolCall {
            id: "c-own".into(),
            name: "cancel_job".into(),
            args: serde_json::to_value(&own_args).unwrap(),
            session: session_a,
            quiet: false,
        }))
        .await
        .unwrap();
    assert!(!res.is_error, "{}", res.content);
    assert!(
        seen.lock().unwrap().is_empty(),
        "cancelling own job must not ask the owner: {:?}",
        seen.lock().unwrap()
    );

    // 2) Cancelling owner terminal even with approvals off: MUST ask the owner (human_only=true, Destructive).
    let res = reg
        .ask(Invoke(ToolCall {
            id: "c-owner".into(),
            name: "cancel_job".into(),
            args: serde_json::to_value(&owner_args).unwrap(),
            session: session_a,
            quiet: false,
        }))
        .await
        .unwrap();
    assert!(!res.is_error, "{}", res.content);
    let recorded = seen.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].0, session_a);
    assert_eq!(recorded[0].1, "cancel_job");
    assert_eq!(recorded[0].2, Risk::Destructive);
    assert!(recorded[0].3, "owner terminal cancel must be human_only");
}

/// 6. A vault secret printed in either an agent PTY or an owner terminal comes
/// back scrubbed from `screen`, `wait`, `<job_idle>`, and `<job_result>`.
#[tokio::test]
async fn parity_secrets_scrubbed_on_both_kinds() {
    const SECRET: &str = "sk-topsecret-parity-998877";
    let _guard = test_override(Arc::new(TestSecret {
        literal: SECRET.to_owned(),
        placeholder: "{{secret:PARITY}}".to_owned(),
    }));

    let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let rec = Recorder::default();
    let notices = Arc::clone(&rec.notices);
    let rec_ref = Recorder::spawn(rec);
    fx.jobs
        .tell(InstallActivity(ActivitySink::new(rec_ref)))
        .await
        .unwrap();
    fx.jobs
        .tell(SetOwnerIdle(Duration::from_secs(1)))
        .await
        .unwrap();

    let (start, send, screen, wait, _, _) = pty_tools(&fx);
    // Use short idle on agent PTY too (StartTool clamps to IDLE_MIN, so use direct StartPty via StartTool or wait on owner + agent).
    // Start agent PTY with 1s idle via StartPty so we can test <job_idle> quickly on BOTH kinds!
    let _ = fx
        .jobs
        .ask(crate::pty::StartPty {
            session: fx.session,
            call_id: String::new(),
            args: start_args("cat"),
            cwd: fx.dir.clone(),
            ready_timeout: Duration::from_secs(5),
            idle_after: Some(Duration::from_secs(1)),
            root: fx.dir.clone(),
            activity: None,
            pty_shell: None,
            program: None,
            cell: None,
        })
        .await
        .unwrap();

    fx.jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-secret".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "cat".into()]),
            cwd: Some(fx.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();
    fx.jobs
        .ask(AttachWatcher {
            id: "owner-secret".into(),
            engine: None,
            session: fx.session,
            session_engine: None,
            arm_idle: true,
        })
        .await
        .unwrap();

    let _ = &start; // keep tuple destructure clear

    for id in ["j1", "owner-secret"] {
        // Print the secret followed by a visible marker
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: Some(format!("TOKEN={SECRET} DONE")),
                enter: Some(true),
                keys: None,
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();

        // Wait for TOKEN=.*DONE and verify the secret is scrubbed in match + screen
        let w = Tool::call(
            &wait,
            WaitArgs {
                id: id.into(),
                pattern: Some("TOKEN=.*DONE".into()),
                timeout: Some(5),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert!(!w.is_error, "{id}: {}", w.content);
        assert!(
            !w.content.contains(SECRET),
            "{id}: secret leaked in wait content: {}",
            w.content
        );
        assert!(
            w.content.contains("{{secret:PARITY}}"),
            "{id}: expected redacted placeholder in wait content: {}",
            w.content
        );

        // Screen must also scrub the secret
        let s = Tool::call(
            &screen,
            ScreenArgs {
                id: id.into(),
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
        assert!(
            !s.content.contains(SECRET),
            "{id}: secret leaked in screen: {}",
            s.content
        );
    }

    // Wait for <job_idle> on BOTH: agent PTY via bus (`fx.events`), owner via `notices`.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let agent_idle = fx.events.lock().unwrap().iter().find_map(|e| match e {
            JobEvent::Idle { id, output, .. } if id.0 == "j1" => Some(output.clone()),
            _ => None,
        });
        let owner_idle = notices.lock().unwrap().iter().find_map(|n| match n {
            Notice::TerminalIdle {
                event: JobEvent::Idle { id, output, .. },
                ..
            } if id.0 == "owner-secret" => Some(output.clone()),
            _ => None,
        });
        if let (Some(a_out), Some(o_out)) = (agent_idle, owner_idle) {
            assert!(!a_out.contains(SECRET), "agent idle leaked secret: {a_out}");
            assert!(!o_out.contains(SECRET), "owner idle leaked secret: {o_out}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for idle wakes"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Exit both via Ctrl-D and verify <job_result> scrubs the secret on both!
    for id in ["j1", "owner-secret"] {
        let _ = Tool::call(
            &send,
            SendArgs {
                id: id.into(),
                text: None,
                enter: None,
                keys: Some(vec![Key::CtrlD]),
                signal: None,
                engine: None,
            },
            cx(&fx, fx.session),
        )
        .await
        .unwrap();
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let agent_fin = fx.events.lock().unwrap().iter().find_map(|e| match e {
            JobEvent::Finished { id, output, .. } if id.0 == "j1" => Some(output.clone()),
            _ => None,
        });
        let owner_fin = notices.lock().unwrap().iter().find_map(|n| match n {
            Notice::TerminalResult {
                event: JobEvent::Finished { id, output, .. },
                ..
            } if id.0 == "owner-secret" => Some(output.clone()),
            _ => None,
        });
        if let (Some(a_out), Some(o_out)) = (agent_fin, owner_fin) {
            assert!(
                !a_out.contains(SECRET),
                "agent result leaked secret: {a_out}"
            );
            assert!(
                !o_out.contains(SECRET),
                "owner result leaked secret: {o_out}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for finished wakes"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 7 & 8. `jobs` and `ListAllTerminals` return the exact same terminal set
/// across local agent PTY, local owner terminal, and mocked remote engine;
/// every action (`list`, `screen`, `wait`, `send` text/keys/signal, `cancel_job`,
/// and remote `TerminalWake` idle + exit delivery) works against a mocked
/// remote engine.
#[cfg(unix)]
#[tokio::test]
async fn parity_list_same_set_and_remote_engine_all_actions() {
    let _secrets = crate::secrets::test_secrets_read();
    let local = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let remote = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;

    let rec = Recorder::default();
    let notices = Arc::clone(&rec.notices);
    let rec_ref = Recorder::spawn(rec);
    let local_sink = ActivitySink::new(rec_ref);
    local
        .jobs
        .tell(InstallActivity(local_sink.clone()))
        .await
        .unwrap();
    remote
        .jobs
        .tell(SetOwnerIdle(Duration::from_secs(1)))
        .await
        .unwrap();

    let remote_wakes: Arc<Mutex<Vec<(String, TerminalWake)>>> = Arc::default();
    let local_mesh: Arc<dyn TerminalMesh> = Arc::new(MockMesh {
        local_name: "local-box".into(),
        remote_name: "remote-box".into(),
        remote_jobs: remote.jobs.clone(),
        local_sink: local_sink.clone(),
        remote_wakes: Arc::clone(&remote_wakes),
    });
    let remote_mesh: Arc<dyn TerminalMesh> = Arc::new(MockMesh {
        local_name: "remote-box".into(),
        remote_name: "local-box".into(),
        remote_jobs: local.jobs.clone(),
        local_sink: local_sink.clone(),
        remote_wakes: Arc::clone(&remote_wakes),
    });
    local
        .jobs
        .tell(InstallTerminalMesh(local_mesh))
        .await
        .unwrap();
    remote
        .jobs
        .tell(InstallTerminalMesh(remote_mesh))
        .await
        .unwrap();

    let (start, send, screen, wait, jobs_tool, cancel_tool) = pty_tools(&local);

    // 1) Local agent PTY + local owner terminal
    let out = Tool::call(&start, start_args("sleep 30"), cx(&local, local.session))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    local
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some("local-owner".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "sleep 30".into()]),
            cwd: Some(local.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    // 2) Remote owner terminal (interactive bash) + remote agent PTY
    remote
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some("rterm".into()),
            name: None,
            program: Some(PathBuf::from("bash")),
            argv: Some(vec!["--norc".into(), "-i".into()]),
            cwd: Some(remote.dir.clone()),
            rows: 20,
            cols: 90,
        })
        .await
        .unwrap();
    let remote_start = StartTool::new(
        remote.jobs.clone(),
        Arc::default(),
        Duration::from_secs(30),
        Arc::new(AtomicU64::new(0)),
        None,
    );
    let out = Tool::call(
        &remote_start,
        start_args("sleep 30"),
        cx(&remote, remote.session),
    )
    .await
    .unwrap();
    assert!(!out.is_error, "{}", out.content);

    // 7: `jobs` and `ListAllTerminals` (backing `node_shell(action="list")`) return the exact same terminal set!
    let all = local
        .jobs
        .ask(ListAllTerminals {
            engine: None,
            include_remote: true,
        })
        .await
        .unwrap();
    let jobs_out = Tool::call(
        &jobs_tool,
        JobsArgs { engine: None },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert!(!jobs_out.is_error, "{}", jobs_out.content);
    let jobs_terms: Vec<TerminalInfo> =
        serde_json::from_value(jobs_out.structured.as_ref().unwrap()["terminals"].clone()).unwrap();

    let key_set = |v: &[TerminalInfo]| -> HashMap<(String, String), TerminalOpener> {
        v.iter()
            .map(|t| ((t.engine.clone(), t.id.clone()), t.opener))
            .collect()
    };
    let s1 = key_set(&all);
    let s2 = key_set(&jobs_terms);
    assert_eq!(
        s1, s2,
        "jobs and ListAllTerminals must return identical terminal sets"
    );
    assert_eq!(s1.len(), 4, "{s1:?}");
    assert_eq!(
        s1.get(&("local-box".into(), "j1".into())),
        Some(&TerminalOpener::Agent {
            session: local.session
        })
    );
    assert_eq!(
        s1.get(&("local-box".into(), "local-owner".into())),
        Some(&TerminalOpener::Owner)
    );
    assert_eq!(
        s1.get(&("remote-box".into(), "rterm".into())),
        Some(&TerminalOpener::Owner)
    );
    assert_eq!(
        s1.get(&("remote-box".into(), "j1".into())),
        Some(&TerminalOpener::Agent {
            session: remote.session
        })
    );

    // 8: Route every action to `remote-box:rterm` from local `Jobs`!
    // send text + keys
    let send_out = Tool::call(
        &send,
        SendArgs {
            id: "remote-box:rterm".into(),
            text: Some("echo REMOTE_HI".into()),
            enter: Some(false),
            keys: Some(vec![Key::Enter]),
            signal: None,
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert!(!send_out.is_error, "{}", send_out.content);

    // wait (using explicit `engine` field too)
    let wait_out = Tool::call(
        &wait,
        WaitArgs {
            id: "rterm".into(),
            pattern: Some("REMOTE_HI".into()),
            timeout: Some(5),
            engine: Some("remote-box".into()),
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert!(!wait_out.is_error, "{}", wait_out.content);
    assert_eq!(
        wait_out.structured.as_ref().unwrap()["matched"],
        "REMOTE_HI"
    );

    // screen reflects remote real size 90×20
    let scr = Tool::call(
        &screen,
        ScreenArgs {
            id: "remote-box:rterm".into(),
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert!(!scr.is_error, "{}", scr.content);
    assert!(scr.content.contains("90×20"), "{}", scr.content);
    assert!(scr.content.contains("REMOTE_HI"), "{}", scr.content);

    // send signal INT stops remote foreground sleep 30
    let _ = Tool::call(
        &send,
        SendArgs {
            id: "remote-box:rterm".into(),
            text: Some("sleep 30".into()),
            enter: Some(true),
            keys: None,
            signal: None,
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = Tool::call(
        &send,
        SendArgs {
            id: "remote-box:rterm".into(),
            text: None,
            enter: None,
            keys: None,
            signal: Some(Signal::Int),
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    let _ = Tool::call(
        &send,
        SendArgs {
            id: "remote-box:rterm".into(),
            text: Some("echo REMOTE_AFTER_INT".into()),
            enter: Some(true),
            keys: None,
            signal: None,
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    let w2 = Tool::call(
        &wait,
        WaitArgs {
            id: "remote-box:rterm".into(),
            pattern: Some("REMOTE_AFTER_INT".into()),
            timeout: Some(5),
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert_eq!(
        w2.structured.as_ref().unwrap()["matched"],
        "REMOTE_AFTER_INT"
    );

    // Because `send`/`wait` attached `local.session` (with `session_engine = "local-box"`),
    // remote idle delivers a `TerminalWake::Idle` back to `local-box`!
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let got_remote_idle = notices.lock().unwrap().iter().any(|n| {
            matches!(
                n,
                Notice::TerminalIdle {
                    session,
                    event: JobEvent::Idle { id, .. },
                } if *session == local.session && id.0 == "remote-box:rterm"
            )
        });
        if got_remote_idle {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected remote TerminalWake::Idle back to local session; wakes={:?}, notices={:?}",
            remote_wakes.lock().unwrap(),
            notices.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Remote cancel_job via `<engine>:<id>` closes `remote-box:rterm` and `remote-box:j1`.
    let cancel_out = Tool::call(
        &cancel_tool,
        CancelJobArgs {
            id: "remote-box:rterm".into(),
            engine: None,
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert!(!cancel_out.is_error, "{}", cancel_out.content);

    let cancel_remote_agent = Tool::call(
        &cancel_tool,
        CancelJobArgs {
            id: "j1".into(),
            engine: Some("remote-box".into()),
        },
        cx(&local, local.session),
    )
    .await
    .unwrap();
    assert!(
        !cancel_remote_agent.is_error,
        "{}",
        cancel_remote_agent.content
    );

    // Clean up local terminals
    local
        .jobs
        .ask(CancelJob {
            session: local.session,
            id: JobId("j1".into()),
            origin: CancelOrigin::Shutdown,
        })
        .await
        .unwrap();
    local
        .jobs
        .ask(CloseOwnerTerminal {
            id: "local-owner".into(),
            origin: CancelOrigin::Shutdown,
            by_session: None,
        })
        .await
        .unwrap();
}

/// Regression (review #4): remote `<job_idle>` and `<job_result>` wake-ups
/// qualify the terminal id with `<engine>:<id>` so follow-up tool calls route
/// back to the remote peer rather than the watching session's local engine.
#[cfg(unix)]
#[tokio::test]
async fn remote_wake_carries_engine_qualified_id() {
    let _secrets = crate::secrets::test_secrets_read();
    let local = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let remote = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;

    let rec = Recorder::default();
    let notices = Arc::clone(&rec.notices);
    let rec_ref = Recorder::spawn(rec);
    let local_sink = ActivitySink::new(rec_ref);
    local
        .jobs
        .tell(InstallActivity(local_sink.clone()))
        .await
        .unwrap();
    remote
        .jobs
        .tell(SetOwnerIdle(Duration::from_secs(1)))
        .await
        .unwrap();

    let remote_wakes: Arc<Mutex<Vec<(String, TerminalWake)>>> = Arc::default();
    let local_mesh: Arc<dyn TerminalMesh> = Arc::new(MockMesh {
        local_name: "local-box".into(),
        remote_name: "remote-box".into(),
        remote_jobs: remote.jobs.clone(),
        local_sink: local_sink.clone(),
        remote_wakes: Arc::clone(&remote_wakes),
    });
    let remote_mesh: Arc<dyn TerminalMesh> = Arc::new(MockMesh {
        local_name: "remote-box".into(),
        remote_name: "local-box".into(),
        remote_jobs: local.jobs.clone(),
        local_sink: local_sink.clone(),
        remote_wakes: Arc::clone(&remote_wakes),
    });
    local
        .jobs
        .tell(InstallTerminalMesh(local_mesh))
        .await
        .unwrap();
    remote
        .jobs
        .tell(InstallTerminalMesh(remote_mesh))
        .await
        .unwrap();

    remote
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some("main".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "echo hi; sleep 2; exit 0".into()]),
            cwd: Some(remote.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    local
        .jobs
        .ask(AttachWatcher {
            id: "remote-box:main".into(),
            engine: None,
            session: local.session,
            session_engine: None,
            arm_idle: true,
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let got_result = notices.lock().unwrap().iter().any(|n| {
            matches!(
                n,
                Notice::TerminalResult {
                    session,
                    event: JobEvent::Finished { id, .. },
                } if *session == local.session && id.0 == "remote-box:main"
            )
        });
        if got_result {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected qualified remote-box:main result wake; wakes={:?}, notices={:?}",
            remote_wakes.lock().unwrap(),
            notices.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Regression (review #6): a delayed `OwnerTerminalFinished` from a closed
/// owner terminal must not mark a newly reopened owner terminal of the same id
/// as exited/killed or leak its process.
#[cfg(unix)]
#[tokio::test]
async fn stale_owner_terminal_finished_does_not_poison_reopened_terminal() {
    let _secrets = crate::secrets::test_secrets_read();
    let f = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    // Trap HUP and TERM so terminate_owner_gracefully waits ~700ms before SIGKILL.
    f.jobs
        .ask(OpenOwnerTerminal {
            id: Some("reopen-me".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "trap '' HUP TERM; sleep 30".into()]),
            cwd: Some(f.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();
    let old_pid = f
        .jobs
        .ask(crate::pty::OwnerTerminalPid("reopen-me".into()))
        .await
        .unwrap()
        .expect("old owner terminal pid");

    // Close the first instance (fires cancel; run_owner takes ~700ms to finish)
    // and immediately reopen the same id.
    let closed = f
        .jobs
        .ask(CloseOwnerTerminal {
            id: "reopen-me".into(),
            origin: CancelOrigin::Ui,
            by_session: None,
        })
        .await
        .unwrap();
    assert!(closed);

    f.jobs
        .ask(OpenOwnerTerminal {
            id: Some("reopen-me".into()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "echo FRESH_LIVE; sleep 30".into()]),
            cwd: Some(f.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();
    let new_pid = f
        .jobs
        .ask(crate::pty::OwnerTerminalPid("reopen-me".into()))
        .await
        .unwrap()
        .expect("new owner terminal pid");
    assert_ne!(old_pid, new_pid);

    // Wait long enough for the old run_owner to finish SIGKILL + send stale OwnerTerminalFinished.
    tokio::time::sleep(Duration::from_millis(1200)).await;

    // The reopened terminal must still be running (not poisoned to killed).
    let list = f
        .jobs
        .ask(ListAllTerminals {
            engine: None,
            include_remote: false,
        })
        .await
        .unwrap();
    let term = list
        .iter()
        .find(|t| t.id == "reopen-me")
        .expect("reopened terminal must still be present");
    assert_eq!(
        term.state, "running",
        "stale OwnerTerminalFinished poisoned reopened terminal: {term:?}"
    );
    assert_eq!(
        f.jobs
            .ask(crate::pty::OwnerTerminalPid("reopen-me".into()))
            .await
            .unwrap(),
        Some(new_pid)
    );

    // Clean up.
    f.jobs
        .ask(CloseOwnerTerminal {
            id: "reopen-me".into(),
            origin: CancelOrigin::Shutdown,
            by_session: None,
        })
        .await
        .unwrap();
}

/// Regression (review #13): opening an owner terminal with an id already used
/// by an agent job is rejected and does not overwrite agent ownership.
#[cfg(unix)]
#[tokio::test]
async fn open_owner_terminal_rejects_agent_job_id_collision() {
    let _secrets = crate::secrets::test_secrets_read();
    let f = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let (start, _, _, _, _, cancel_tool) = pty_tools(&f);

    let out = Tool::call(&start, start_args("sleep 30"), cx(&f, f.session))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let agent_id = f
        .jobs
        .ask(crate::ListJobs(f.session))
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("agent job listed")
        .id
        .0;

    let err = f
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some(agent_id.clone()),
            name: None,
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "sleep 30".into()]),
            cwd: Some(f.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .expect_err("colliding owner terminal id must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("already used by an agent job"),
        "unexpected error: {msg}"
    );

    // Ownership must still belong to the agent session (not overwritten to Owner).
    let cancel_args = CancelJobArgs {
        id: agent_id.clone(),
        engine: None,
    };
    assert_eq!(
        Tool::risk_for(&cancel_tool, f.session, &cancel_args),
        Risk::Mutating,
        "agent's own job must not be misclassified as foreign/destructive after rejected collision"
    );
    assert!(
        !Tool::human_only_for_session(&cancel_tool, Some(f.session), &cancel_args),
        "agent's own job must not require owner confirmation after rejected collision"
    );

    f.jobs
        .ask(CancelJob {
            session: f.session,
            id: JobId(agent_id),
            origin: CancelOrigin::Shutdown,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn lookup_terminal_returns_owner_and_agent_metadata() {
    let _secrets = crate::secrets::test_secrets_read();
    let f = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    let owner_id = f
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some("term-meta-1".into()),
            name: Some("Deploy shell".into()),
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "sleep 30".into()]),
            cwd: Some(f.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    let by_id = f
        .jobs
        .ask(crate::LookupTerminal {
            id: owner_id.clone(),
        })
        .await
        .unwrap()
        .expect("owner terminal found by id");
    assert_eq!(by_id.id, "term-meta-1");
    assert_eq!(by_id.name.as_deref(), Some("Deploy shell"));

    let by_name = f
        .jobs
        .ask(crate::LookupTerminal {
            id: "Deploy shell".into(),
        })
        .await
        .unwrap()
        .expect("owner terminal found by running name");
    assert_eq!(by_name.id, "term-meta-1");

    let missing = f
        .jobs
        .ask(crate::LookupTerminal {
            id: "does-not-exist".into(),
        })
        .await
        .unwrap();
    assert!(missing.is_none());

    let _ = f
        .jobs
        .ask(CloseOwnerTerminal {
            id: owner_id,
            origin: CancelOrigin::Ui,
            by_session: None,
        })
        .await;
}

/// Full self-started parity for attached terminals (both owner-opened and
/// opened by another session):
/// - `ListJobs`, `ListTerminals`, `JobCounts`, `LiveCounts`, and `jobs()`
///   surface attached terminals just like self-started PTYs without duplicating;
/// - `PtyScreen`, `PtyInput`, `PtyResize`, and `PtyAttach` work directly on
///   attached terminals for the watching session;
/// - live `JobEvent::{Started, Screen, Idle, Finished}` bus events update UI
///   status dashes in real time;
/// - `session_engine = Some("local")` delivers `<job_idle>` and `<job_result>`
///   locally without being dropped as a remote peer;
/// - `cancel_job` keeps the one agreed exception (`Risk::Destructive` +
///   `human_only`), suppresses `<job_result>` for the cancelling session, and
///   still publishes `JobEvent::Finished { inline: true }` for UI cleanup.
#[tokio::test]
async fn attached_terminal_full_listing_counts_pty_stream_and_bus_event_parity() {
    let _secrets = crate::secrets::test_secrets_read();
    let f = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
    f.jobs
        .tell(SetOwnerIdle(Duration::from_secs(1)))
        .await
        .unwrap();

    let rec = Recorder::default();
    let notices = Arc::clone(&rec.notices);
    let rec_actor = Recorder::spawn(rec);
    f.jobs
        .ask(InstallActivity(ActivitySink::new(rec_actor)))
        .await
        .unwrap();

    let (start, _, _, _, jobs_tool, cancel_tool) = pty_tools(&f);
    let owner_session = f.session;
    let watcher_session = SessionId::new();

    // 1) Open an owner terminal AND another session's PTY job.
    let owner_id = f
        .jobs
        .ask(OpenOwnerTerminal {
            id: Some("owner-parity".into()),
            name: Some("Owner Shell".into()),
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec!["-c".into(), "cat; exit 17".into()]),
            cwd: Some(f.dir.clone()),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();

    let agent_out = Tool::call(&start, start_args("cat; exit 0"), cx(&f, owner_session))
        .await
        .unwrap();
    assert!(!agent_out.is_error, "{}", agent_out.content);
    let other_agent_id = f
        .jobs
        .ask(crate::ListJobs(owner_session))
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("other session job")
        .id
        .0;

    // 2) Attach `watcher_session` to BOTH terminals — passing `Some("local")` on the
    //    owner terminal to cover local-engine normalization.
    f.jobs
        .ask(AttachWatcher {
            id: owner_id.clone(),
            engine: None,
            session: watcher_session,
            session_engine: Some("local".into()),
            arm_idle: true,
        })
        .await
        .unwrap();
    f.jobs
        .ask(AttachWatcher {
            id: other_agent_id.clone(),
            engine: None,
            session: watcher_session,
            session_engine: None,
            arm_idle: true,
        })
        .await
        .unwrap();

    // Bus received `JobEvent::Started { pty: true }` for `watcher_session` on both!
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let started_ids: Vec<String> = f
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                JobEvent::Started {
                    session,
                    id,
                    pty: true,
                    ..
                } if *session == watcher_session => Some(id.0.clone()),
                _ => None,
            })
            .collect();
        if started_ids.contains(&owner_id) && started_ids.contains(&other_agent_id) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected JobEvent::Started for both attached terminals, got {started_ids:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 3) Per-session listing & counts parity (even though watcher_session opened 0 jobs!).
    let list_jobs = f.jobs.ask(crate::ListJobs(watcher_session)).await.unwrap();
    let listed_job_ids: Vec<&str> = list_jobs.iter().map(|j| j.id.0.as_str()).collect();
    assert!(
        listed_job_ids.contains(&owner_id.as_str())
            && listed_job_ids.contains(&other_agent_id.as_str()),
        "ListJobs must include both attached terminals: {listed_job_ids:?}"
    );
    assert!(list_jobs.iter().all(|j| j.pty && j.state == "running"));

    let list_terms = f
        .jobs
        .ask(crate::ListTerminals {
            sessions: vec![watcher_session],
        })
        .await
        .unwrap();
    let listed_term_ids: Vec<&str> = list_terms.iter().map(|t| t.id.0.as_str()).collect();
    assert!(
        listed_term_ids.contains(&owner_id.as_str())
            && listed_term_ids.contains(&other_agent_id.as_str()),
        "ListTerminals must include both attached terminals: {listed_term_ids:?}"
    );

    let counts = f
        .jobs
        .ask(crate::JobCounts(vec![watcher_session]))
        .await
        .unwrap();
    assert_eq!(
        counts.get(&watcher_session),
        Some(&(0, 2)),
        "JobCounts must count attached running terminals as PTYs"
    );

    let live_rows = f.jobs.ask(crate::LiveCounts).await.unwrap();
    let watcher_row = live_rows
        .iter()
        .find(|r| r.session == watcher_session)
        .expect("LiveCounts must include watcher_session");
    assert!(
        watcher_row.ptys.contains(&JobId(owner_id.clone()))
            && watcher_row.ptys.contains(&JobId(other_agent_id.clone())),
        "LiveCounts.ptys must list attached terminals: {:?}",
        watcher_row.ptys
    );

    // `jobs()` tool must NOT duplicate attached terminals into non-PTY `jobs`.
    let jobs_out = Tool::call(&jobs_tool, JobsArgs::default(), cx(&f, watcher_session))
        .await
        .unwrap();
    assert!(!jobs_out.is_error, "{}", jobs_out.content);
    let non_pty = jobs_out.structured.as_ref().unwrap()["jobs"]
        .as_array()
        .unwrap();
    assert!(
        non_pty.is_empty(),
        "attached PTYs must not duplicate into non-PTY jobs table: {non_pty:?}"
    );

    // 4) Interactive UI PTY messages (`PtyAttach`, `PtyResize`, `PtyInput`, `PtyScreen`)
    //    all work seamlessly on attached terminals using `watcher_session`.
    for (tid, pre_size) in [
        (&owner_id, (24u16, 80u16)),
        (&other_agent_id, (40u16, 120u16)),
    ] {
        let attached = f
            .jobs
            .ask(crate::PtyAttach {
                session: watcher_session,
                id: JobId(tid.clone()),
                size: Some((30, 100)),
            })
            .await
            .unwrap();
        // Reset snapshot carries the pre-resize grid dimensions; the live PTY is resized right after.
        assert_eq!((attached.rows, attached.cols), pre_size);
        let terms = f
            .jobs
            .ask(crate::ListTerminals {
                sessions: vec![watcher_session],
            })
            .await
            .unwrap();
        let live = terms
            .iter()
            .find(|t| &t.id.0 == tid)
            .expect("listed terminal");
        assert_eq!((live.rows, live.cols), (30, 100));
        f.jobs
            .ask(crate::PtyResize {
                session: watcher_session,
                id: JobId(tid.clone()),
                rows: 25,
                cols: 90,
            })
            .await
            .unwrap();
        f.jobs
            .ask(crate::PtyInput {
                session: watcher_session,
                id: JobId(tid.clone()),
                text: Some("PARITY_PING\n".into()),
                keys: vec![],
            })
            .await
            .unwrap();
        let scr = f
            .jobs
            .ask(crate::PtyScreen {
                session: watcher_session,
                id: JobId(tid.clone()),
                viewport: crate::PtyViewport::Live,
                if_revision: None,
            })
            .await
            .unwrap();
        assert!(matches!(scr, crate::PtyScreenReply::Updated(_)));
    }

    // 5) Live `JobEvent::Screen` + `<job_idle>` (both `Notice::TerminalIdle` AND bus `JobEvent::Idle`)
    //    arrive for `watcher_session` on the owner terminal (with `session_engine: Some("local")`).
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let got_notice_idle = notices.lock().unwrap().iter().any(|n| {
            matches!(
                n,
                Notice::TerminalIdle {
                    session,
                    event: JobEvent::Idle { id, .. },
                } if *session == watcher_session && id.0 == owner_id
            )
        });
        let got_bus_screen = f.events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                JobEvent::Screen { session, id, .. } if *session == watcher_session && id.0 == owner_id
            )
        });
        let got_bus_idle = f.events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                JobEvent::Idle { session, id, .. } if *session == watcher_session && id.0 == owner_id
            )
        });
        if got_notice_idle && got_bus_screen && got_bus_idle {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected Screen + TerminalIdle + bus JobEvent::Idle for watcher_session; notices={:?}",
            notices.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 6) Exit owner terminal via Ctrl-D -> both `Notice::TerminalResult` (exit 17) AND bus `JobEvent::Finished` arrive.
    f.jobs
        .ask(crate::PtyInput {
            session: watcher_session,
            id: JobId(owner_id.clone()),
            text: None,
            keys: vec![Key::CtrlD],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let got_notice = notices.lock().unwrap().iter().any(|n| {
            matches!(
                n,
                Notice::TerminalResult {
                    session,
                    event: JobEvent::Finished {
                        id,
                        exit: JobExit::Exited(17),
                        inline: false,
                        ..
                    },
                } if *session == watcher_session && id.0 == owner_id
            )
        });
        let got_bus = f.events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                JobEvent::Finished {
                    session,
                    id,
                    exit: JobExit::Exited(17),
                    inline: false,
                    ..
                } if *session == watcher_session && id.0 == owner_id
            )
        });
        if got_notice && got_bus {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected TerminalResult + bus Finished for owner terminal exit"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 7) `cancel_job` keeps the one agreed exception on attached foreign terminals,
    //    suppresses `<job_result>` for the cancelling watcher, and still emits
    //    `JobEvent::Finished { inline: true }` so the UI clears the status dash.
    let cancel_args = CancelJobArgs {
        id: other_agent_id.clone(),
        engine: None,
    };
    assert_eq!(
        Tool::risk_for(&cancel_tool, watcher_session, &cancel_args),
        Risk::Destructive
    );
    assert!(Tool::human_only_for_session(
        &cancel_tool,
        Some(watcher_session),
        &cancel_args
    ));
    let cancel_out = Tool::call(&cancel_tool, cancel_args, cx(&f, watcher_session))
        .await
        .unwrap();
    assert!(!cancel_out.is_error, "{}", cancel_out.content);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let got_inline_bus = f.events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                JobEvent::Finished {
                    session,
                    id,
                    inline: true,
                    ..
                } if *session == watcher_session && id.0 == other_agent_id
            )
        });
        if got_inline_bus {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected inline JobEvent::Finished on bus after watcher cancel_job"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !notices.lock().unwrap().iter().any(|n| matches!(
            n,
            Notice::TerminalResult {
                session,
                event: JobEvent::Finished { id, .. },
            } if *session == watcher_session && id.0 == other_agent_id
        )),
        "cancelling watcher must not receive <job_result> after cancel_job"
    );
}
