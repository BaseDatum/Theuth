//! 243 D11 mechanical action runner (`run`, `worktree`, `cleanup`):
//! - runs on the task's home engine with no model, as actor `system`
//! - approved graph text = approval of its `run` commands (no per-run approval card, §4 Q2)
//! - concurrency cap (`graphs.max_actions`, default 2) and per-`lock:` mutual exclusion
//! - 2 KiB UTF-8 output tail, `kill_on_drop(true)`, timeout (default 20m, max 2h)
//! - idempotent `worktree` creation under `<data_dir>/trees/<task-id>` and `cleanup`

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Semaphore};

use crate::graph::engine::{render_action_command, render_raw_params};
use crate::graph::file::{ActionCwd, StageAction};
use crate::types::{StageTree, TaskId};

/// Maximum bytes kept from a mechanical action's combined stdout+stderr (243 D10, D11).
pub const ACTION_TAIL_BYTES: usize = 2048;

/// Subdirectory under `<data_dir>` holding stage git worktrees (`<data_dir>/trees/<task-id>`).
pub const TREES_DIR: &str = "trees";

/// Result of executing one mechanical stage action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionResult {
    /// Exit status code (`Some(0)` = `exit_ok`); `None` on timeout, signal, or spawn error.
    pub exit_code: Option<i32>,
    /// `true` on timeout, spawn failure, or precondition failure (evaluates as `exit_fail`).
    pub failed: bool,
    /// Combined stdout+stderr tail (≤ 2 KiB, UTF-8 safe).
    pub output_tail: String,
    /// Set by `worktree` actions to populate `Task.tree`.
    pub tree: Option<StageTree>,
    /// Set to `true` by `cleanup` actions so the ledger clears `Task.tree`.
    pub cleared_tree: bool,
}

impl ActionResult {
    /// Short summary string recorded on `action_end` task events (243 D13).
    #[must_use]
    pub fn status_label(&self) -> String {
        if self.failed {
            match self.exit_code {
                Some(code) => format!("failed (exit {code})"),
                None => "failed".to_owned(),
            }
        } else {
            match self.exit_code {
                Some(code) => format!("exit {code}"),
                None => "exit unknown".to_owned(),
            }
        }
    }
}

/// A mechanical stage action queued by [`crate::ledger::Ledger`] for execution on the home engine.
#[derive(Clone, Debug)]
pub struct PendingAction {
    /// Task id.
    pub task_id: TaskId,
    /// Stage id being executed (checked on completion to ignore stale completions).
    pub stage_id: String,
    /// Mechanical action spec.
    pub action: StageAction,
    /// Task's filled parameters.
    pub params: std::collections::BTreeMap<String, String>,
    /// Task's existing stage tree, if any.
    pub tree: Option<StageTree>,
    /// Optional graph-level `lock:` name (actions sharing a lock run one at a time per engine).
    pub lock: Option<String>,
}

/// Concurrency-controlled runner for mechanical graph actions on one engine (243 D11).
pub struct ActionRunner {
    data_dir: PathBuf,
    engine_name: Mutex<String>,
    slots: Arc<Semaphore>,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    in_flight: Mutex<HashSet<TaskId>>,
}

impl Default for ActionRunner {
    fn default() -> Self {
        Self::new(std::env::temp_dir(), "local".to_owned(), 2)
    }
}

impl ActionRunner {
    /// Create a runner with global concurrency cap `max_actions` (clamped to `>= 1`).
    pub fn new(data_dir: PathBuf, engine_name: String, max_actions: usize) -> Self {
        Self {
            data_dir,
            engine_name: Mutex::new(engine_name),
            slots: Arc::new(Semaphore::new(max_actions.max(1))),
            locks: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
        }
    }

    /// Update the engine name stamped onto newly created `StageTree` records.
    pub async fn set_engine_name(&self, name: String) {
        *self.engine_name.lock().await = name;
    }

    /// Try to mark `task_id` as in-flight. Returns `false` if an action is already running for it.
    pub async fn try_claim(&self, task_id: &TaskId) -> bool {
        self.in_flight.lock().await.insert(task_id.clone())
    }

    /// Mark `task_id` as no longer in-flight.
    pub async fn release(&self, task_id: &TaskId) {
        self.in_flight.lock().await.remove(task_id);
    }

    /// Look up or create the per-lock mutex for `lock_name`.
    async fn lock_for(&self, lock_name: &str) -> Arc<Mutex<()>> {
        let mut guard = self.locks.lock().await;
        guard
            .entry(lock_name.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Execute `pending` respecting the optional `lock:` mutex and global `max_actions` cap.
    ///
    /// Acquires the named lock (if any) BEFORE the global semaphore permit? Actually:
    /// acquiring the named lock first ensures two tasks sharing `lock: cargo` never hold
    /// two global slots while one waits on the lock, and never run concurrently.
    pub async fn execute(&self, pending: &PendingAction) -> ActionResult {
        let lock_arc = match pending.lock.as_deref() {
            Some(name) => Some(self.lock_for(name).await),
            None => None,
        };
        let _lock_guard = match &lock_arc {
            Some(m) => Some(m.lock().await),
            None => None,
        };
        let _permit = match self.slots.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => {
                return ActionResult {
                    exit_code: None,
                    failed: true,
                    output_tail: "action runner closed".into(),
                    tree: None,
                    cleared_tree: false,
                };
            }
        };
        let engine_name = self.engine_name.lock().await.clone();
        execute_action(
            &pending.action,
            &pending.params,
            pending.tree.as_ref(),
            &pending.task_id,
            &self.data_dir,
            &engine_name,
        )
        .await
    }

    /// Run automatic tree cleanup when a task reaches `end` or `cancelled` (243 D11).
    pub async fn cleanup_tree(&self, tree: &StageTree) {
        let _ = cleanup_tree_dir(&self.data_dir, tree).await;
    }
}

/// Path for a task's managed worktree directory (`<data_dir>/trees/<task-id>`).
#[must_use]
pub fn task_tree_path(data_dir: &Path, task_id: &TaskId) -> PathBuf {
    data_dir.join(TREES_DIR).join(&task_id.0)
}

/// Keep the last `ACTION_TAIL_BYTES` bytes of `text` on a valid UTF-8 char boundary.
#[must_use]
pub fn tail_2k(text: &str) -> &str {
    if text.len() <= ACTION_TAIL_BYTES {
        return text;
    }
    let mut start = text.len() - ACTION_TAIL_BYTES;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Execute one mechanical [`StageAction`] (243 D11).
pub async fn execute_action(
    action: &StageAction,
    params: &std::collections::BTreeMap<String, String>,
    existing_tree: Option<&StageTree>,
    task_id: &TaskId,
    data_dir: &Path,
    engine_name: &str,
) -> ActionResult {
    match action {
        StageAction::Run {
            run,
            cwd,
            timeout_secs,
            environments: _,
        } => {
            let resolved_cwd = match cwd {
                Some(ActionCwd::Tree) => match existing_tree {
                    Some(tree) => {
                        let p = PathBuf::from(&tree.path);
                        if !p.exists() {
                            return ActionResult {
                                exit_code: None,
                                failed: true,
                                output_tail: format!("tree gone: {}", tree.path),
                                tree: None,
                                cleared_tree: false,
                            };
                        }
                        Some(p)
                    }
                    None => {
                        return ActionResult {
                            exit_code: None,
                            failed: true,
                            output_tail: "cwd: tree requested but task has no stage tree".into(),
                            tree: None,
                            cleared_tree: false,
                        };
                    }
                },
                Some(ActionCwd::Path { path }) => Some(PathBuf::from(path)),
                None => None,
            };
            let cmd_str = render_action_command(run, params);
            run_shell_command(
                &cmd_str,
                resolved_cwd.as_deref(),
                Duration::from_secs(*timeout_secs),
            )
            .await
        }
        StageAction::Worktree { repo, git_ref } => {
            let repo_path = render_raw_params(repo, params);
            let git_ref_val = render_raw_params(git_ref, params);
            run_worktree(&repo_path, &git_ref_val, task_id, data_dir, engine_name).await
        }
        StageAction::Cleanup => match existing_tree {
            Some(tree) => match cleanup_tree_dir(data_dir, tree).await {
                Ok(msg) => ActionResult {
                    exit_code: Some(0),
                    failed: false,
                    output_tail: tail_2k(&msg).to_owned(),
                    tree: None,
                    cleared_tree: true,
                },
                Err(err) => ActionResult {
                    exit_code: None,
                    failed: true,
                    output_tail: tail_2k(&err).to_owned(),
                    tree: None,
                    cleared_tree: false,
                },
            },
            None => ActionResult {
                exit_code: Some(0),
                failed: false,
                output_tail: "no tree to clean up".into(),
                tree: None,
                cleared_tree: true,
            },
        },
    }
}

/// Run a login-shell command without a model (mirrors `schedule::until_check`, 243 D11).
async fn run_shell_command(cmd: &str, cwd: Option<&Path>, timeout: Duration) -> ActionResult {
    let Some(mut c) = platform::shell().command(cmd, true) else {
        return ActionResult {
            exit_code: None,
            failed: true,
            output_tail: "no login shell available on this platform".into(),
            tree: None,
            cleared_tree: false,
        };
    };
    c.kill_on_drop(true);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    match tokio::time::timeout(timeout, c.output()).await {
        Err(_) => ActionResult {
            exit_code: None,
            failed: true,
            output_tail: format!("action timed out after {}s", timeout.as_secs()),
            tree: None,
            cleared_tree: false,
        },
        Ok(Err(e)) => ActionResult {
            exit_code: None,
            failed: true,
            output_tail: format!("action failed to spawn: {e}"),
            tree: None,
            cleared_tree: false,
        },
        Ok(Ok(out)) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            let code = out.status.code();
            let failed = code != Some(0);
            ActionResult {
                exit_code: code,
                failed,
                output_tail: tail_2k(&text).to_owned(),
                tree: None,
                cleared_tree: false,
            }
        }
    }
}

/// Idempotent `git -C <repo> worktree add --detach <data_dir>/trees/<task-id> <ref>` (243 D11).
async fn run_worktree(
    repo: &str,
    git_ref: &str,
    task_id: &TaskId,
    data_dir: &Path,
    engine_name: &str,
) -> ActionResult {
    let target = task_tree_path(data_dir, task_id);
    if let Some(parent) = target.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return ActionResult {
            exit_code: None,
            failed: true,
            output_tail: format!("create trees dir {}: {e}", parent.display()),
            tree: None,
            cleared_tree: false,
        };
    }

    let mut combined = String::new();
    // Idempotent: if the worktree already exists (e.g. restart recovery), keep it and read HEAD.
    if !target.join(".git").exists() {
        if target.exists() {
            let _ = std::fs::remove_dir_all(&target);
        }
        let mut c = tokio::process::Command::new("git");
        c.kill_on_drop(true)
            .arg("-C")
            .arg(repo)
            .arg("worktree")
            .arg("add")
            .arg("--detach")
            .arg(&target)
            .arg(git_ref);
        match tokio::time::timeout(Duration::from_secs(300), c.output()).await {
            Err(_) => {
                return ActionResult {
                    exit_code: None,
                    failed: true,
                    output_tail: "git worktree add timed out".into(),
                    tree: None,
                    cleared_tree: false,
                };
            }
            Ok(Err(e)) => {
                return ActionResult {
                    exit_code: None,
                    failed: true,
                    output_tail: format!("git worktree add failed to spawn: {e}"),
                    tree: None,
                    cleared_tree: false,
                };
            }
            Ok(Ok(out)) => {
                combined.push_str(&String::from_utf8_lossy(&out.stdout));
                combined.push_str(&String::from_utf8_lossy(&out.stderr));
                if !out.status.success() {
                    return ActionResult {
                        exit_code: out.status.code(),
                        failed: true,
                        output_tail: tail_2k(&combined).to_owned(),
                        tree: None,
                        cleared_tree: false,
                    };
                }
            }
        }
    }

    // Read HEAD commit SHA from the worktree.
    let head = tokio::process::Command::new("git")
        .kill_on_drop(true)
        .arg("-C")
        .arg(&target)
        .arg("rev-parse")
        .arg("HEAD")
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    let branch = tokio::process::Command::new("git")
        .kill_on_drop(true)
        .arg("-C")
        .arg(&target)
        .arg("symbolic-ref")
        .arg("--short")
        .arg("HEAD")
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    ActionResult {
        exit_code: Some(0),
        failed: false,
        output_tail: tail_2k(&combined).to_owned(),
        tree: Some(StageTree {
            engine: engine_name.to_owned(),
            path: target.to_string_lossy().into_owned(),
            branch,
            head,
        }),
        cleared_tree: false,
    }
}

/// Remove a stage worktree or directory under `<data_dir>/trees/` (idempotent, 243 D11).
pub async fn cleanup_tree_dir(data_dir: &Path, tree: &StageTree) -> Result<String, String> {
    let path = PathBuf::from(&tree.path);
    if !path.exists() {
        return Ok(format!("tree already absent: {}", tree.path));
    }
    // Attempt `git worktree remove --force` first when this is a git worktree.
    if path.join(".git").exists()
        && let Ok(out) = tokio::process::Command::new("git")
            .kill_on_drop(true)
            .arg("-C")
            .arg(&path)
            .arg("rev-parse")
            .arg("--git-common-dir")
            .output()
            .await
        && out.status.success()
    {
        let common = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let common_path = if Path::new(&common).is_absolute() {
            PathBuf::from(&common)
        } else {
            path.join(&common)
        };
        if let Some(repo_root) = common_path.parent() {
            let rm = tokio::process::Command::new("git")
                .kill_on_drop(true)
                .arg("-C")
                .arg(repo_root)
                .arg("worktree")
                .arg("remove")
                .arg("--force")
                .arg(&path)
                .output()
                .await;
            if let Ok(r) = rm
                && r.status.success()
            {
                return Ok(format!("removed worktree {}", tree.path));
            }
        }
    }
    // Safety fallback: only `remove_dir_all` directly if inside `<data_dir>/trees/`.
    let trees_root = data_dir.join(TREES_DIR);
    if path.starts_with(&trees_root) {
        std::fs::remove_dir_all(&path)
            .map_err(|e| format!("remove tree {}: {e}", path.display()))?;
        return Ok(format!("removed tree directory {}", tree.path));
    }
    Err(format!(
        "refusing to delete non-worktree path outside trees dir: {}",
        tree.path
    ))
}
