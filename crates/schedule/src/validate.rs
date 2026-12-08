//! Creation-time validation of a `when:` file (40 §1.12): resolve the sensor,
//! dry-run `check` twice, run `probe`, and say what the gate would do now.
//! The `schedule` tool refuses the file on `Err`; `/schedules test` and the
//! desktop's Test button show the `Ok` verdict through [`render`].

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agent::sensor::{
    SensorError, SensorMeta, SensorProfile, SensorRun, SensorRunner, payload_hash,
};
use kameo::actor::ActorRef;
use serde::{Deserialize, Serialize};

use crate::file::{Fire, Spec};
use crate::{TaskCreator, Verdict};

/// The three sensor calls the dry run makes, so tests can run it against a
/// scripted runner; [`SensorRunner`] is the only production implementation.
pub(crate) trait Runner {
    fn resolve(&self, file: &str) -> Result<SensorMeta, SensorError>;
    async fn check(
        &self,
        meta: &SensorMeta,
        args: &BTreeMap<String, String>,
        state: &serde_json::Value,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<SensorRun, SensorError>;
    async fn probe(
        &self,
        meta: &SensorMeta,
        args: &BTreeMap<String, String>,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<Option<String>, SensorError>;
}

impl Runner for SensorRunner {
    fn resolve(&self, file: &str) -> Result<SensorMeta, SensorError> {
        SensorRunner::resolve(self, file)
    }

    async fn check(
        &self,
        meta: &SensorMeta,
        args: &BTreeMap<String, String>,
        state: &serde_json::Value,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<SensorRun, SensorError> {
        SensorRunner::check(self, meta, args, state, cwd, timeout).await
    }

    async fn probe(
        &self,
        meta: &SensorMeta,
        args: &BTreeMap<String, String>,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<Option<String>, SensorError> {
        SensorRunner::probe(self, meta, args, cwd, timeout).await
    }
}

/// The 40 §1.12 dry run: resolve (`when: no such sensor: …` / `when: needs
/// cpython, none found`), run `check` twice with an empty state under the
/// spec's `timeout` (`dry run: <reason>` on either failure; `elapsed_ms` is
/// the slower), `flaps` when the two payloads hash differently, then `probe`
/// when the sensor has one (`probe: <reason>` refuses). `last_hash` is the
/// last fired payload's hash (`None` at creation): `would_fire` is `fire`
/// unless `fire: on_change` and the hash is unchanged. For a non-watcher,
/// returns the pre-flight checklist with defaulted sensor fields.
pub async fn dry_run(
    spec: &Spec,
    sensors: &SensorRunner,
    last_hash: Option<&str>,
) -> Result<Verdict, String> {
    dry_run_with_ctx(spec, sensors, last_hash, &PreflightCtx::live()).await
}

/// [`dry_run`] using an explicit [`PreflightCtx`] (the actor path passes its
/// [`crate::Schedule::preflight_ctx`]).
pub(crate) async fn dry_run_with_ctx(
    spec: &Spec,
    sensors: &SensorRunner,
    last_hash: Option<&str>,
    ctx: &PreflightCtx,
) -> Result<Verdict, String> {
    run(spec, sensors, last_hash, ctx).await.map(|(v, _)| v)
}

/// [`dry_run`] plus the first payload's `subject=` envelope value: the title
/// `BindSession` gives the watcher's session at creation (40 §1.12).
pub async fn dry_run_with_subject(
    spec: &Spec,
    sensors: &SensorRunner,
) -> Result<(Verdict, Option<String>), String> {
    run(spec, sensors, None, &PreflightCtx::live()).await
}

/// [`dry_run_with_subject`] using a caller-supplied preflight runner, invoked
/// once after sensor validation succeeds so callers (such as `ScheduleTool`)
/// can run preflight through the actor and reuse the checks without running
/// preflight twice.
pub(crate) async fn dry_run_with_subject_preflight<F, Fut>(
    spec: &Spec,
    sensors: &SensorRunner,
    preflight_fn: F,
) -> Result<(Verdict, Option<String>), String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Vec<Check>>,
{
    run_with(spec, sensors, None, preflight_fn).await
}

/// 108 §9.4: the verdict on an unsaved file — `render` + `parse` as `Put`
/// does, then [`dry_run`] with no last hash. Nothing is written, bound or
/// reconciled. `Err` with the name rule, parse error, or watcher dry-run error.
pub async fn test_file(
    file: &crate::file::ScheduleFile,
    sensors: &SensorRunner,
) -> Result<Verdict, String> {
    test_file_with_ctx(file, sensors, &PreflightCtx::live()).await
}

/// [`test_file`] using an explicit [`PreflightCtx`].
pub(crate) async fn test_file_with_ctx(
    file: &crate::file::ScheduleFile,
    sensors: &SensorRunner,
    ctx: &PreflightCtx,
) -> Result<Verdict, String> {
    if !crate::file::valid_name(&file.name) {
        return Err("name: [a-z0-9][a-z0-9-]*, at most 40 chars".into());
    }
    let spec = crate::file::parse(&file.name, &crate::file::render(&file.args()))?;
    dry_run_with_ctx(&spec, sensors, None, ctx).await
}

async fn run<R: Runner>(
    spec: &Spec,
    sensors: &R,
    last_hash: Option<&str>,
    ctx: &PreflightCtx,
) -> Result<(Verdict, Option<String>), String> {
    run_with(spec, sensors, last_hash, || preflight(spec, ctx)).await
}

async fn run_with<R, F, Fut>(
    spec: &Spec,
    sensors: &R,
    last_hash: Option<&str>,
    preflight_fn: F,
) -> Result<(Verdict, Option<String>), String>
where
    R: Runner,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Vec<Check>>,
{
    let Some(sensor) = spec.sensor.as_ref() else {
        let checks = preflight_fn().await;
        return Ok((
            Verdict {
                checks,
                ..Verdict::default()
            },
            None,
        ));
    };
    let meta = sensors.resolve(&sensor.file).map_err(|e| e.to_string())?;
    let first = check_once(sensors, &meta, spec)
        .await
        .map_err(|e| format!("dry run: {e}"))?;
    let second = check_once(sensors, &meta, spec)
        .await
        .map_err(|e| format!("dry run: {e}"))?;
    let hash = payload_hash(&first.payload);
    let flaps = hash != payload_hash(&second.payload);
    let probe = if meta.has_probe {
        match sensors
            .probe(&meta, &sensor.args, spec.cwd.as_deref(), spec.timeout)
            .await
        {
            Ok(None) => Some("ok".to_owned()),
            Ok(Some(reason)) => return Err(format!("probe: {reason}")),
            Err(e) => return Err(format!("probe: {e}")),
        }
    } else {
        None
    };
    let would_fire =
        first.fire && (spec.fire != Fire::OnChange || last_hash != Some(hash.as_str()));
    let subject = agent::sensor::parse_envelope(&first.payload).remove("subject");
    let checks = preflight_fn().await;
    let verdict = Verdict {
        sensor: meta.name,
        elapsed_ms: u64::try_from(first.elapsed.max(second.elapsed).as_millis())
            .unwrap_or(u64::MAX),
        fire: first.fire,
        hash,
        flaps,
        probe,
        would_fire,
        needs_approvals_off: spec.approvals && body_mutates(spec),
        error: None,
        checks,
    };
    Ok((verdict, subject))
}

async fn check_once<R: Runner>(
    sensors: &R,
    meta: &SensorMeta,
    spec: &Spec,
) -> Result<SensorRun, SensorError> {
    let sensor = spec.sensor.as_ref().expect("checked by caller");
    sensors
        .check(
            meta,
            &sensor.args,
            &serde_json::Value::Object(Default::default()),
            spec.cwd.as_deref(),
            spec.timeout,
        )
        .await
}

/// Does the body look like it will change the world (40 §1.12: "needs
/// `approvals: false` when the body will mutate")? A conservative keyword
/// heuristic — `push`, `merge`, `commit`, `write`, `gh pr` anywhere in the
/// body, case-insensitive, substrings included (`pushed`, `written`) — so it
/// over-reports rather than lets an unattended prompt stall on an approval.
pub fn body_mutates(spec: &Spec) -> bool {
    let body = spec.prompt.to_ascii_lowercase();
    ["push", "merge", "commit", "write", "gh pr"]
        .iter()
        .any(|k| body.contains(k))
}

/// One line for the tool reply, `/schedules test` and the desktop: `sensor
/// pr_watch.py · 1.2 s · fire: true · would NOT fire now · hash a1b2c3d4… ·
/// probe ok · needs approvals: false (body mutates) · payload flaps — … ·
/// preflight failed — …`; `sensor x.py · check broken: <error>` when `error`
/// is set.
pub fn render(v: &Verdict) -> String {
    if v.sensor.is_empty() {
        if let Some(e) = &v.error {
            return format!("check broken: {e}");
        }
        return match format_failures(&v.checks) {
            Some(summary) => format!("preflight failed — {summary}"),
            None => "preflight: ok".to_owned(),
        };
    }
    if let Some(e) = &v.error {
        return format!("sensor {} · check broken: {e}", v.sensor);
    }
    let hash = if v.hash.is_empty() {
        "—".to_owned()
    } else {
        format!("{}…", v.hash.chars().take(8).collect::<String>())
    };
    let mut s = format!(
        "sensor {} · {:.1} s · fire: {} · would {}fire now · hash {hash}",
        v.sensor,
        v.elapsed_ms as f64 / 1000.0,
        v.fire,
        if v.would_fire { "" } else { "NOT " },
    );
    if let Some(p) = &v.probe {
        s.push_str(&format!(" · probe {p}"));
    }
    if v.needs_approvals_off {
        s.push_str(" · needs approvals: false (body mutates)");
    }
    if v.flaps {
        s.push_str(" · payload flaps — include only stable fields");
    }
    if let Some(summary) = format_failures(&v.checks) {
        s.push_str(&format!(" · preflight failed — {summary}"));
    }
    s
}

// ---------------------------------------------------------------------------
// Routine preflight (story 01a24660 / task 01a24772-3de3)
// ---------------------------------------------------------------------------

/// One item of a routine's preflight checklist.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// Item name: `model`, `effort`, `cwd`, `agent`, `engine`, `sensor`, `until`, `secrets`, or `environments`.
    pub item: String,
    /// `true` when the requirement is satisfied or does not apply to this routine.
    pub ok: bool,
    /// Failure reason when `ok` is `false`; `None` when `ok` is `true`.
    pub reason: Option<String>,
}

impl Check {
    fn pass(item: &'static str) -> Self {
        Self {
            item: item.to_owned(),
            ok: true,
            reason: None,
        }
    }

    fn fail(item: &'static str, reason: impl Into<String>) -> Self {
        Self {
            item: item.to_owned(),
            ok: false,
            reason: Some(reason.into()),
        }
    }

    fn from_result(item: &'static str, res: Result<(), String>) -> Self {
        match res {
            Ok(()) => Self::pass(item),
            Err(why) => Self::fail(item, why),
        }
    }
}

/// Process-wide live `SensorRunner` registered by `SchedulePlugin::start` for [`checklist`].
static LIVE_SENSORS: RwLock<Option<Arc<SensorRunner>>> = RwLock::new(None);

/// Process-wide live `TaskCreator` registered via `RegisterTaskCreator` for [`checklist`].
static LIVE_TASK_CREATOR: RwLock<Option<Arc<dyn TaskCreator>>> = RwLock::new(None);

pub(crate) fn register_live_sensors(sensors: Arc<SensorRunner>) {
    if let Ok(mut g) = LIVE_SENSORS.write() {
        *g = Some(sensors);
    }
}

pub(crate) fn register_live_task_creator(creator: Arc<dyn TaskCreator>) {
    if let Ok(mut g) = LIVE_TASK_CREATOR.write() {
        *g = Some(creator);
    }
}

#[cfg(test)]
pub(crate) fn swap_live_task_creator(
    next: Option<Arc<dyn TaskCreator>>,
) -> Option<Arc<dyn TaskCreator>> {
    let mut g = LIVE_TASK_CREATOR.write().unwrap_or_else(|p| p.into_inner());
    std::mem::replace(&mut *g, next)
}

type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type AsyncCheckFn<A> = Arc<dyn Fn(A) -> BoxFut<Result<(), String>> + Send + Sync>;
type AsyncPairCheckFn = Arc<dyn Fn(String, String) -> BoxFut<Result<(), String>> + Send + Sync>;
type AsyncBoolFn<A> = Arc<dyn Fn(A) -> BoxFut<bool> + Send + Sync>;
type AsyncPathFn = Arc<dyn Fn() -> BoxFut<Option<String>> + Send + Sync>;
type SyncCheckFn = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
type SecretExistsFn = Arc<dyn Fn(&str, u8) -> bool + Send + Sync>;
type ConnCheckFn = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// Injectable lookup table for [`preflight`].
///
/// Production code constructs [`PreflightCtx::live`] (optionally overriding per-actor
/// fields such as `sensors`, `task_creator`, or `engine`); unit tests start from
/// [`PreflightCtx::all_ok`] and override only the check(s) under test.
#[derive(Clone)]
pub struct PreflightCtx {
    model: AsyncCheckFn<String>,
    effort: AsyncPairCheckFn,
    cwd_is_dir: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
    agent_exists: AsyncBoolFn<String>,
    engine_known: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    sensor_resolve: SyncCheckFn,
    until_path: AsyncPathFn,
    until_exec: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
    vault_sealed: Arc<dyn Fn() -> bool + Send + Sync>,
    secret_exists: SecretExistsFn,
    connection_configured: ConnCheckFn,
    environments: AsyncCheckFn<Vec<String>>,
}

impl PreflightCtx {
    /// Real runtime lookups against the live agent catalog, filesystem, roster, mesh,
    /// sensor directory, login-shell `PATH`, secrets vault, and environments hook.
    pub fn live() -> Self {
        Self {
            model: Arc::new(|model| {
                Box::pin(async move {
                    let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                        .ok()
                        .flatten()
                        .ok_or_else(|| "agent is not running".to_owned())?;
                    let info = agents
                        .ask(agent::ResolveModel {
                            model: model.clone(),
                        })
                        .await
                        .map_err(|e| match e {
                            kameo::error::SendError::HandlerError(s) => s,
                            other => other.to_string(),
                        })?;
                    if info.provider.is_empty() {
                        return Err(format!("unknown model `{model}`"));
                    }
                    Ok(())
                })
            }),
            effort: Arc::new(|model, effort| {
                Box::pin(async move {
                    let info = agent::lifecycle::effort_model(Some(&model)).await;
                    agent::lifecycle::settle_effort(Some(&model), &info, Some(&effort), false)
                        .map(|_| ())
                })
            }),
            cwd_is_dir: Arc::new(Path::is_dir),
            agent_exists: Arc::new(|agent| {
                Box::pin(async move {
                    let creator = LIVE_TASK_CREATOR.read().ok().and_then(|g| g.clone());
                    if let Some(creator) = creator {
                        return creator.agent_exists(&agent).await;
                    }
                    agent == "theuth"
                        || platform::env::data_dir()
                            .join("agents")
                            .join(format!("{agent}.md"))
                            .is_file()
                })
            }),
            engine_known: Arc::new(|engine| {
                if mesh::self_id().as_deref() == Some(engine) {
                    return true;
                }
                // `None` = mesh endpoint not bound yet; treat only an explicit `Some(false)` as unknown.
                mesh::is_paired(engine) != Some(false)
            }),
            sensor_resolve: Arc::new(|file| {
                let runner = LIVE_SENSORS
                    .read()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_else(|| {
                        Arc::new(SensorRunner::new(
                            platform::env::data_dir(),
                            None,
                            None,
                            SensorProfile::default(),
                        ))
                    });
                runner.resolve(file).map(|_| ()).map_err(|e| e.to_string())
            }),
            until_path: Arc::new(|| {
                Box::pin(async {
                    ::tools::shell::login_path()
                        .await
                        .or_else(|| std::env::var("PATH").ok())
                })
            }),
            until_exec: Arc::new(is_executable_file),
            vault_sealed: Arc::new(|| ::tools::secrets::sealed().is_some()),
            secret_exists: Arc::new(|name, back| {
                ::tools::secrets::has_secret(name, back).unwrap_or(false)
            }),
            connection_configured: Arc::new(|backend, conn| {
                ::tools::secrets::has_connection(backend, conn).unwrap_or(false)
            }),
            environments: Arc::new(|envs| {
                Box::pin(async move {
                    crate::check_routine_environments(&envs, agent::env_hooks::env_runtime_hook())
                        .await
                })
            }),
        }
    }

    /// Test helper: every lookup succeeds by default; override only the item(s) under test.
    pub fn all_ok() -> Self {
        Self {
            model: Arc::new(|_| Box::pin(async { Ok(()) })),
            effort: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            cwd_is_dir: Arc::new(|_| true),
            agent_exists: Arc::new(|_| Box::pin(async { true })),
            engine_known: Arc::new(|_| true),
            sensor_resolve: Arc::new(|_| Ok(())),
            until_path: Arc::new(|| Box::pin(async { Some("/usr/bin:/bin".to_owned()) })),
            until_exec: Arc::new(|_| true),
            vault_sealed: Arc::new(|| false),
            secret_exists: Arc::new(|_, _| true),
            connection_configured: Arc::new(|_, _| true),
            environments: Arc::new(|_| Box::pin(async { Ok(()) })),
        }
    }

    /// Override the `model` check with a synchronous closure.
    pub fn with_model<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        self.model = Arc::new(move |m| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(&m) })
        });
        self
    }

    /// Override the `effort` check with a synchronous closure `(model, effort) -> Result<(), String>`.
    pub fn with_effort<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        self.effort = Arc::new(move |m, e| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(&m, &e) })
        });
        self
    }

    /// Override the `cwd` directory check.
    pub fn with_cwd<F>(mut self, f: F) -> Self
    where
        F: Fn(&Path) -> bool + Send + Sync + 'static,
    {
        self.cwd_is_dir = Arc::new(f);
        self
    }

    /// Override the `agent` existence check with a synchronous closure.
    pub fn with_agent<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        self.agent_exists = Arc::new(move |a| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(&a) })
        });
        self
    }

    /// Override the `agent` check to query a specific [`TaskCreator`] handle.
    pub fn with_task_creator(mut self, creator: Option<Arc<dyn TaskCreator>>) -> Self {
        self.agent_exists = Arc::new(move |agent| {
            let creator = creator.clone();
            Box::pin(async move {
                match creator {
                    Some(c) => c.agent_exists(&agent).await,
                    None => {
                        agent == "theuth"
                            || platform::env::data_dir()
                                .join("agents")
                                .join(format!("{agent}.md"))
                                .is_file()
                    }
                }
            })
        });
        self
    }

    /// Override the `engine` known check.
    pub fn with_engine<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.engine_known = Arc::new(f);
        self
    }

    /// Override the `sensor` resolution check with a closure.
    pub fn with_sensor<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    {
        self.sensor_resolve = Arc::new(f);
        self
    }

    /// Override the `sensor` check to use a specific [`SensorRunner`].
    pub fn with_sensors(mut self, sensors: Arc<SensorRunner>) -> Self {
        self.sensor_resolve =
            Arc::new(move |file| sensors.resolve(file).map(|_| ()).map_err(|e| e.to_string()));
        self
    }

    /// Override the `PATH` string used to resolve bare `until:` programs.
    pub fn with_until_path(mut self, path: Option<String>) -> Self {
        self.until_path = Arc::new(move || {
            let p = path.clone();
            Box::pin(async move { p })
        });
        self
    }

    /// Override the executable-file check used by `until:` resolution.
    pub fn with_until_exec<F>(mut self, f: F) -> Self
    where
        F: Fn(&Path) -> bool + Send + Sync + 'static,
    {
        self.until_exec = Arc::new(f);
        self
    }

    /// Override whether the vault is treated as sealed (225 deferral).
    pub fn with_vault_sealed<F>(mut self, f: F) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        self.vault_sealed = Arc::new(f);
        self
    }

    /// Override the local vault secret existence check `(name, back) -> bool`.
    pub fn with_secret<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, u8) -> bool + Send + Sync + 'static,
    {
        self.secret_exists = Arc::new(f);
        self
    }

    /// Override the external secret connection check `(backend, conn) -> bool`.
    pub fn with_connection<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, &str) -> bool + Send + Sync + 'static,
    {
        self.connection_configured = Arc::new(f);
        self
    }

    /// Override the `environments` check with a synchronous closure.
    pub fn with_environments<F>(mut self, f: F) -> Self
    where
        F: Fn(&[String]) -> Result<(), String> + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        self.environments = Arc::new(move |envs| {
            let f = Arc::clone(&f);
            Box::pin(async move { f(&envs) })
        });
        self
    }
}

/// Run all nine preflight checks for `spec` against `ctx`.
///
/// Returned item order is fixed: `model`, `effort`, `cwd`, `agent`, `engine`,
/// `sensor`, `until`, `secrets`, `environments`. Any item that does not apply
/// to `spec` returns `ok: true` with `reason: None`.
pub async fn preflight(spec: &Spec, ctx: &PreflightCtx) -> Vec<Check> {
    let model = match spec.model.as_deref() {
        None => Check::pass("model"),
        Some(m) => Check::from_result("model", (ctx.model)(m.to_owned()).await),
    };

    let effort = match (&spec.model, &spec.effort) {
        (_, None) => Check::pass("effort"),
        (None, Some(_)) => Check::fail("effort", "needs model:"),
        (Some(m), Some(e)) => {
            Check::from_result("effort", (ctx.effort)(m.clone(), e.clone()).await)
        }
    };

    let cwd = match spec.cwd.as_deref() {
        None => Check::pass("cwd"),
        Some(dir) if (ctx.cwd_is_dir)(dir) => Check::pass("cwd"),
        Some(dir) => Check::fail("cwd", format!("not a directory: {}", dir.display())),
    };

    let agent = match spec.agent.as_deref() {
        None => Check::pass("agent"),
        Some(name) => {
            if (ctx.agent_exists)(name.to_owned()).await {
                Check::pass("agent")
            } else {
                Check::fail("agent", format!("unknown agent `{name}`"))
            }
        }
    };

    let engine = match spec.engine.as_deref() {
        None => Check::pass("engine"),
        Some(id) if (ctx.engine_known)(id) => Check::pass("engine"),
        Some(id) => Check::fail("engine", format!("unknown engine `{id}`")),
    };

    let sensor = match spec.sensor.as_ref() {
        None => Check::pass("sensor"),
        Some(s) => Check::from_result("sensor", (ctx.sensor_resolve)(&s.file)),
    };

    let until = match spec.until.as_deref() {
        None => Check::pass("until"),
        Some(cmd) => Check::from_result("until", check_until(cmd, spec.cwd.as_deref(), ctx).await),
    };

    let secrets = Check::from_result("secrets", check_secrets(spec, ctx));

    let environments = if spec.environments.is_empty() {
        Check::pass("environments")
    } else {
        Check::from_result(
            "environments",
            (ctx.environments)(spec.environments.clone()).await,
        )
    };

    vec![
        model,
        effort,
        cwd,
        agent,
        engine,
        sensor,
        until,
        secrets,
        environments,
    ]
}

/// Run [`preflight`] for `spec` using the live runtime context (model registry,
/// vault, environments hook, login-shell `PATH`, sensor directory, roster, mesh).
pub async fn checklist(spec: &Spec) -> Vec<Check> {
    preflight(spec, &PreflightCtx::live()).await
}

/// Format the history skip reason for the first failing check (`preflight: <item>: <reason>`).
/// Returns `None` when every check passed.
pub fn skip_reason(checks: &[Check]) -> Option<String> {
    checks.iter().find(|c| !c.ok).map(|c| {
        let reason = c.reason.as_deref().unwrap_or("failed");
        format!("preflight: {}: {reason}", c.item)
    })
}

/// Format every failing check as `"<item>: <reason>; ..."`, or `None` when every
/// check passed.
pub fn format_failures(checks: &[Check]) -> Option<String> {
    let failed: Vec<String> = checks
        .iter()
        .filter(|c| !c.ok)
        .map(|c| {
            let reason = c.reason.as_deref().unwrap_or("failed");
            format!("{}: {reason}", c.item)
        })
        .collect();
    if failed.is_empty() {
        None
    } else {
        Some(failed.join("; "))
    }
}

/// Verify that every unescaped `{{secret:…}}` placeholder in `spec.prompt` or
/// `spec.sensor.args` resolves to an existing local secret or configured external connection.
fn check_secrets(spec: &Spec, ctx: &PreflightCtx) -> Result<(), String> {
    let mut found = ::tools::secrets::placeholders(&spec.prompt);
    if let Some(sensor) = &spec.sensor {
        for v in sensor.args.values() {
            found.extend(::tools::secrets::placeholders(v));
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    // 225: a sealed vault defers rather than failing preflight.
    if (ctx.vault_sealed)() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    for ph in found {
        if !seen.insert(ph.clone()) {
            continue;
        }
        match ph {
            ::tools::secrets::Placeholder::Local { name, back } => {
                if !(ctx.secret_exists)(&name, back) {
                    return if back == 0 {
                        Err(format!("missing secret `{name}`"))
                    } else {
                        Err(format!("missing secret `{name}:-{back}`"))
                    };
                }
            }
            ::tools::secrets::Placeholder::External {
                backend,
                conn,
                rest,
            } => {
                let Some(conn) = conn else {
                    return Err(format!(
                        "invalid external secret reference `{backend}/{rest}`"
                    ));
                };
                if !(ctx.connection_configured)(&backend, &conn) {
                    return Err(format!(
                        "secret connection `{backend}/{conn}` is not configured"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// POSIX/login-shell builtins and keywords that never need a `PATH` lookup for `until:`.
const SHELL_BUILTINS: &[&str] = &[
    ":", ".", "[", "[[", "!", "(", "{", "builtin", "case", "cd", "command", "echo", "eval", "exec",
    "exit", "export", "false", "for", "if", "printf", "pwd", "read", "return", "set", "shift",
    "source", "test", "true", "type", "unset", "until", "while",
];

/// Extract the program token from an `until:` shell command, skipping leading
/// `KEY=VAL` environment assignments and `!` negation.
fn extract_until_program(cmd: &str) -> Option<String> {
    let bytes = cmd.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Skip whitespace.
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'#' {
            return None;
        }
        // Read one shell word respecting single/double quotes and backslash escapes.
        let mut word = String::new();
        let mut quoted = false;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            match quote {
                Some(q) if b == q => {
                    quote = None;
                    i += 1;
                }
                Some(b'"') if b == b'\\' && i + 1 < bytes.len() => {
                    i += 1;
                    word.push(bytes[i] as char);
                    i += 1;
                }
                Some(_) => {
                    let ch = cmd[i..].chars().next()?;
                    word.push(ch);
                    i += ch.len_utf8();
                }
                None if b.is_ascii_whitespace() => break,
                None if b == b'\'' || b == b'"' => {
                    quoted = true;
                    quote = Some(b);
                    i += 1;
                }
                None if b == b'\\' && i + 1 < bytes.len() => {
                    i += 1;
                    let ch = cmd[i..].chars().next()?;
                    word.push(ch);
                    i += ch.len_utf8();
                }
                None => {
                    let ch = cmd[i..].chars().next()?;
                    word.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        if word.is_empty() {
            continue;
        }
        if !quoted && word == "!" {
            continue;
        }
        if !quoted && is_env_assignment(&word) {
            continue;
        }
        return Some(word);
    }
    None
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

async fn check_until(cmd: &str, cwd: Option<&Path>, ctx: &PreflightCtx) -> Result<(), String> {
    let Some(program) = extract_until_program(cmd) else {
        return Err("empty command".to_owned());
    };
    if SHELL_BUILTINS.contains(&program.as_str()) {
        return Ok(());
    }
    // Explicit path (absolute, relative, or `~/`).
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        let expanded = match program.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => dirs::home_dir()
                .map(|h| h.join(rest.trim_start_matches('/')))
                .unwrap_or_else(|| PathBuf::from(&program)),
            _ => PathBuf::from(&program),
        };
        let candidate = if expanded.is_relative() {
            cwd.map_or(expanded.clone(), |d| d.join(&expanded))
        } else {
            expanded
        };
        if (ctx.until_exec)(&candidate) {
            return Ok(());
        }
        return Err(format!("program `{program}` is not executable"));
    }
    let path_var = (ctx.until_path)().await.unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(&program);
        if (ctx.until_exec)(&candidate) {
            return Ok(());
        }
        #[cfg(windows)]
        {
            for ext in [".exe", ".cmd", ".bat", ".com"] {
                let with_ext = dir.join(format!("{program}{ext}"));
                if (ctx.until_exec)(&with_ext) {
                    return Ok(());
                }
            }
        }
    }
    Err(format!("program `{program}` not found on PATH"))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;
    use crate::file;

    struct Fake {
        meta: Result<SensorMeta, SensorError>,
        checks: RefCell<VecDeque<Result<SensorRun, SensorError>>>,
        probe: Result<Option<String>, SensorError>,
    }

    impl Runner for Fake {
        fn resolve(&self, _: &str) -> Result<SensorMeta, SensorError> {
            self.meta.clone()
        }
        async fn check(
            &self,
            _: &SensorMeta,
            _: &BTreeMap<String, String>,
            state: &serde_json::Value,
            _: Option<&Path>,
            timeout: Duration,
        ) -> Result<SensorRun, SensorError> {
            assert_eq!(state, &serde_json::json!({}));
            assert_eq!(timeout, Duration::from_secs(20));
            self.checks.borrow_mut().pop_front().expect("a third check")
        }
        async fn probe(
            &self,
            _: &SensorMeta,
            _: &BTreeMap<String, String>,
            _: Option<&Path>,
            _: Duration,
        ) -> Result<Option<String>, SensorError> {
            self.probe.clone()
        }
    }

    fn meta(has_probe: bool) -> SensorMeta {
        SensorMeta {
            name: "fs_exists.py".into(),
            path: "/tmp/fs_exists.py".into(),
            version: None,
            needs_cpython: false,
            hosts: Vec::new(),
            mcp: Vec::new(),
            has_probe,
            args: Vec::new(),
            description: None,
            usage: None,
        }
    }

    fn ok(fire: bool, payload: &str, ms: u64) -> Result<SensorRun, SensorError> {
        Ok(SensorRun {
            fire,
            payload: payload.into(),
            state: serde_json::json!({}),
            next: None,
            elapsed: Duration::from_millis(ms),
            truncated: false,
        })
    }

    fn fake(has_probe: bool, checks: [Result<SensorRun, SensorError>; 2]) -> Fake {
        Fake {
            meta: Ok(meta(has_probe)),
            checks: RefCell::new(checks.into()),
            probe: Ok(None),
        }
    }

    fn spec(body: &str) -> Spec {
        file::parse(
            "x",
            &format!("---\nevery: 60s\nwhen: fs_exists.py path=/tmp/x\nmax_runs: 3\n---\n{body}\n"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn two_equal_runs_give_a_stable_verdict() {
        let v = run(
            &spec("say hi"),
            &fake(false, [ok(true, "p=1", 700), ok(true, "p=1", 1200)]),
            None,
            &PreflightCtx::all_ok(),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(v.sensor, "fs_exists.py");
        assert_eq!(v.elapsed_ms, 1200);
        assert!(v.fire && v.would_fire && !v.flaps && !v.needs_approvals_off);
        assert_eq!(v.hash, payload_hash("p=1"));
        assert_eq!(v.probe, None);
        assert_eq!(v.checks.len(), 9);
        assert!(v.checks.iter().all(|c| c.ok));
    }

    #[tokio::test]
    async fn differing_hashes_flap_and_last_hash_gates_on_change() {
        let v = run(
            &spec("say hi"),
            &fake(false, [ok(true, "p=1", 1), ok(true, "p=2", 1)]),
            None,
            &PreflightCtx::all_ok(),
        )
        .await
        .unwrap()
        .0;
        assert!(v.flaps);
        let h = payload_hash("p=1");
        let v = run(
            &spec("say hi"),
            &fake(false, [ok(true, "p=1", 1), ok(true, "p=1", 1)]),
            Some(&h),
            &PreflightCtx::all_ok(),
        )
        .await
        .unwrap()
        .0;
        assert!(
            v.fire && !v.would_fire,
            "on_change with the same hash is `unchanged`"
        );
    }

    #[tokio::test]
    async fn probe_reason_and_failures_refuse() {
        let mut f = fake(true, [ok(false, "p", 1), ok(false, "p", 1)]);
        f.probe = Ok(Some("token invalid".into()));
        assert_eq!(
            run(&spec("say hi"), &f, None, &PreflightCtx::all_ok())
                .await
                .unwrap_err(),
            "probe: token invalid"
        );

        let f = fake(true, [ok(false, "p", 1), ok(false, "p", 1)]);
        let v = run(&spec("say hi"), &f, None, &PreflightCtx::all_ok())
            .await
            .unwrap()
            .0;
        assert_eq!(v.probe.as_deref(), Some("ok"));
        assert!(!v.would_fire);

        let mut f = fake(false, [ok(false, "p", 1), ok(false, "p", 1)]);
        f.meta = Err(SensorError::NeedsCpython);
        assert_eq!(
            run(&spec("say hi"), &f, None, &PreflightCtx::all_ok())
                .await
                .unwrap_err(),
            "when: needs cpython, none found"
        );

        let f = fake(
            false,
            [
                ok(true, "p", 1),
                Err(SensorError::Timeout(Duration::from_secs(20))),
            ],
        );
        assert_eq!(
            run(&spec("say hi"), &f, None, &PreflightCtx::all_ok())
                .await
                .unwrap_err(),
            "dry run: timeout after 20s"
        );
    }

    #[test]
    fn body_mutates_is_a_keyword_heuristic() {
        assert!(body_mutates(&spec("open a PR with `gh pr create`")));
        assert!(body_mutates(&spec("Push the fix")));
        assert!(body_mutates(&spec("the change was already pushed")));
        assert!(!body_mutates(&spec("read the log and summarise it")));
        let mut s = spec("git commit -am fix");
        assert!(s.approvals);
        s.approvals = false;
        assert!(body_mutates(&s), "approvals is the caller's concern");
    }

    /// The actor's `TestSchedule` on a scratch data dir with a (fake) `fs_exists.py`:
    /// the checks before the dry run, then the runner's own refusal (no Monty
    /// pool in a test; with one the last case is an `Ok` verdict).
    #[tokio::test]
    async fn test_schedule_handler_refuses_before_and_through_the_dry_run() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(agent::sensor::DIR)).unwrap();
        std::fs::write(
            dir.path().join(agent::sensor::DIR).join("fs_exists.py"),
            "# theuth-sensor: fs_exists 1\nasync def check(state, args):\n    return {\"fire\": False, \"payload\": \"\", \"state\": {}, \"next\": None}\n",
        )
        .unwrap();
        let (s, _) = crate::fire_tests::actor(
            dir.path(),
            &[
                ("clock", "---\nevery: 1h\n---\nplain\n"),
                (
                    "gone",
                    "---\nevery: 60s\nwhen: nope.py\nmax_runs: 3\n---\nwatch\n",
                ),
                (
                    "w",
                    "---\nevery: 60s\nwhen: fs_exists.py path=/tmp/x\nmax_runs: 3\n---\nwatch\n",
                ),
            ],
        )
        .await;
        let actor = crate::Schedule::spawn(s);
        let err = |name: &str| {
            let actor = actor.clone();
            let name = name.to_owned();
            async move {
                actor
                    .ask(crate::TestSchedule { name })
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        assert_eq!(err("nope").await, "no such schedule");
        let clock = actor
            .ask(crate::TestSchedule {
                name: "clock".into(),
            })
            .await
            .expect("plain routine returns preflight checklist");
        assert_eq!(clock.checks.len(), 9);
        assert!(clock.sensor.is_empty());
        assert_eq!(err("gone").await, "when: no such sensor: nope.py");
        assert_eq!(err("w").await, "dry run: sensor runtime: no worker pool");
    }

    #[test]
    fn render_snapshot() {
        let v = Verdict {
            sensor: "pr_watch.py".into(),
            elapsed_ms: 1234,
            fire: true,
            hash: "a1b2c3d4e5f6".into(),
            flaps: true,
            probe: Some("ok".into()),
            would_fire: false,
            needs_approvals_off: true,
            error: None,
            checks: Vec::new(),
        };
        assert_eq!(
            render(&v),
            "sensor pr_watch.py · 1.2 s · fire: true · would NOT fire now · hash a1b2c3d4… · probe ok · \
             needs approvals: false (body mutates) · payload flaps — include only stable fields"
        );
        let v = Verdict {
            sensor: "x.py".into(),
            error: Some("timeout after 20s".into()),
            ..Verdict::default()
        };
        assert_eq!(render(&v), "sensor x.py · check broken: timeout after 20s");
    }

    // -----------------------------------------------------------------------
    // Preflight unit tests
    // -----------------------------------------------------------------------

    fn plain_spec(front: &str, body: &str) -> Spec {
        file::parse("r", &format!("---\nevery: 1h\n{front}---\n{body}\n")).unwrap()
    }

    fn item<'a>(checks: &'a [Check], name: &str) -> &'a Check {
        checks
            .iter()
            .find(|c| c.item == name)
            .unwrap_or_else(|| panic!("missing check item {name}"))
    }

    #[tokio::test]
    async fn preflight_returns_exact_nine_items_and_passes_when_not_applicable() {
        let s = plain_spec("", "just say hi");
        let checks = preflight(&s, &PreflightCtx::all_ok()).await;
        let names: Vec<&str> = checks.iter().map(|c| c.item.as_str()).collect();
        assert_eq!(
            names,
            [
                "model",
                "effort",
                "cwd",
                "agent",
                "engine",
                "sensor",
                "until",
                "secrets",
                "environments",
            ]
        );
        assert!(checks.iter().all(|c| c.ok && c.reason.is_none()));
        assert_eq!(skip_reason(&checks), None);

        // Serde shape matches the camelCase contract.
        let json = serde_json::to_value(&checks[0]).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "item": "model", "ok": true, "reason": null })
        );
    }

    #[tokio::test]
    async fn preflight_model_and_effort() {
        let s = plain_spec("model: nope/none\neffort: high\n", "go");
        let ctx = PreflightCtx::all_ok()
            .with_model(|m| {
                if m == "ok/model" {
                    Ok(())
                } else {
                    Err(format!("provider `{m}` has no credentials"))
                }
            })
            .with_effort(|m, e| {
                if m == "ok/model" && e == "high" {
                    Ok(())
                } else {
                    Err(format!("{m} rejects effort {e}"))
                }
            });

        let checks = preflight(&s, &ctx).await;
        assert!(!item(&checks, "model").ok);
        assert!(
            item(&checks, "model")
                .reason
                .as_deref()
                .unwrap()
                .contains("no credentials")
        );
        assert!(!item(&checks, "effort").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: model: provider `nope/none` has no credentials")
        );

        let good_model_bad_effort = plain_spec("model: ok/model\neffort: low\n", "go");
        let checks = preflight(&good_model_bad_effort, &ctx).await;
        assert!(item(&checks, "model").ok);
        assert!(!item(&checks, "effort").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: effort: ok/model rejects effort low")
        );

        let good = plain_spec("model: ok/model\neffort: high\n", "go");
        let checks = preflight(&good, &ctx).await;
        assert_eq!(skip_reason(&checks), None);

        // No model set -> ok (default applies).
        let no_model = plain_spec("", "go");
        let checks = preflight(&no_model, &ctx).await;
        assert!(item(&checks, "model").ok);
        assert!(item(&checks, "effort").ok);
    }

    #[tokio::test]
    async fn preflight_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let regular_file = dir.path().join("not-a-dir");
        std::fs::write(&regular_file, "hi").unwrap();

        let ok_spec = plain_spec(&format!("cwd: {}\n", dir.path().display()), "go");
        let missing_spec = plain_spec("cwd: /does/not/exist\n", "go");
        let file_spec = plain_spec(&format!("cwd: {}\n", regular_file.display()), "go");

        let ctx = PreflightCtx::all_ok().with_cwd(Path::is_dir);
        assert!(item(&preflight(&ok_spec, &ctx).await, "cwd").ok);

        let missing_checks = preflight(&missing_spec, &ctx).await;
        assert!(!item(&missing_checks, "cwd").ok);
        assert_eq!(
            skip_reason(&missing_checks).as_deref(),
            Some("preflight: cwd: not a directory: /does/not/exist")
        );

        let file_checks = preflight(&file_spec, &ctx).await;
        assert!(!item(&file_checks, "cwd").ok);
    }

    #[tokio::test]
    async fn preflight_agent_and_engine() {
        let ctx = PreflightCtx::all_ok()
            .with_agent(|a| a == "ops")
            .with_engine(|e| e == "eng-1");

        let ok_spec = plain_spec("agent: ops\nengine: eng-1\n", "go");
        assert_eq!(skip_reason(&preflight(&ok_spec, &ctx).await), None);

        let bad_agent = plain_spec("agent: ghost\nengine: eng-1\n", "go");
        let checks = preflight(&bad_agent, &ctx).await;
        assert!(!item(&checks, "agent").ok);
        assert!(item(&checks, "engine").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: agent: unknown agent `ghost`")
        );

        let bad_engine = plain_spec("agent: ops\nengine: unknown-eng\n", "go");
        let checks = preflight(&bad_engine, &ctx).await;
        assert!(item(&checks, "agent").ok);
        assert!(!item(&checks, "engine").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: engine: unknown engine `unknown-eng`")
        );
    }

    #[tokio::test]
    async fn preflight_sensor() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(agent::sensor::DIR)).unwrap();
        std::fs::write(
            dir.path().join(agent::sensor::DIR).join("fs_exists.py"),
            "# theuth-sensor: fs_exists 1\nasync def check(state, args):\n    return {}\n",
        )
        .unwrap();
        let runner = Arc::new(SensorRunner::new(
            dir.path().to_path_buf(),
            None,
            None,
            SensorProfile::default(),
        ));
        let ctx = PreflightCtx::all_ok().with_sensors(runner);

        let ok_spec = file::parse(
            "w",
            "---\nevery: 60s\nwhen: fs_exists.py path=/tmp/x\nmax_runs: 3\n---\nwatch\n",
        )
        .unwrap();
        assert!(item(&preflight(&ok_spec, &ctx).await, "sensor").ok);

        let missing = file::parse(
            "w",
            "---\nevery: 60s\nwhen: nope.py\nmax_runs: 3\n---\nwatch\n",
        )
        .unwrap();
        let checks = preflight(&missing, &ctx).await;
        assert!(!item(&checks, "sensor").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: sensor: when: no such sensor: nope.py")
        );
    }

    #[tokio::test]
    async fn preflight_until_resolves_builtins_path_and_explicit_paths() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let tool = bin.join("my-custom-check");
        std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let non_exec = bin.join("not-exec");
        std::fs::write(&non_exec, "hello").unwrap();

        let ctx = PreflightCtx::all_ok()
            .with_until_path(Some(bin.to_string_lossy().into_owned()))
            .with_until_exec(is_executable_file);

        // Builtin passes even without being in `bin`.
        let builtin = plain_spec("until: \"true\"\n", "go");
        assert!(item(&preflight(&builtin, &ctx).await, "until").ok);

        // Env assignments and `!` negation before a program on login PATH pass.
        let env_and_neg = plain_spec("until: \"! FOO=1 BAR=2 my-custom-check --flag\"\n", "go");
        assert!(item(&preflight(&env_and_neg, &ctx).await, "until").ok);

        // Relative path resolved against `cwd`.
        let rel = plain_spec(
            &format!(
                "cwd: {}\nuntil: \"./bin/my-custom-check\"\n",
                dir.path().display()
            ),
            "go",
        );
        assert!(item(&preflight(&rel, &ctx).await, "until").ok);

        // Missing program fails.
        let missing = plain_spec("until: \"definitely-not-installed-xyz --ok\"\n", "go");
        let checks = preflight(&missing, &ctx).await;
        assert!(!item(&checks, "until").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: until: program `definitely-not-installed-xyz` not found on PATH")
        );

        // Non-executable file fails on Unix.
        #[cfg(unix)]
        {
            let bad_exec = plain_spec("until: \"not-exec\"\n", "go");
            let checks = preflight(&bad_exec, &ctx).await;
            assert!(!item(&checks, "until").ok);
        }
    }

    #[tokio::test]
    async fn preflight_secrets_checks_local_args_external_and_escaped() {
        let _secrets = ::tools::secrets::test_secrets_read();
        let ctx = PreflightCtx::all_ok()
            .with_secret(|name, back| name == "EXISTING" && back <= 1)
            .with_connection(|backend, conn| {
                (backend == "aws" && conn == "prod") || (backend == "bw" && conn == "personal")
            });

        // No placeholders -> ok.
        let plain = plain_spec("", "hello world");
        assert!(item(&preflight(&plain, &ctx).await, "secrets").ok);

        // Escaped placeholder is literal text, not a secret ref -> ok.
        let escaped = plain_spec("", r"show \{{secret:MISSING}} literally");
        assert!(item(&preflight(&escaped, &ctx).await, "secrets").ok);

        // Existing local secret + historical version + configured aws & bw -> ok.
        let all_good = plain_spec(
            "",
            "use {{secret:EXISTING}} and {{secret:EXISTING:-1}} and {{secret:aws/prod/app/db#pass}} and {{secret:bw/personal/2f1c#password}}",
        );
        assert!(item(&preflight(&all_good, &ctx).await, "secrets").ok);

        // Missing local secret in body -> fail.
        let missing_body = plain_spec("", "token is {{secret:NOPE_TOKEN}}");
        let checks = preflight(&missing_body, &ctx).await;
        assert!(!item(&checks, "secrets").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: secrets: missing secret `NOPE_TOKEN`")
        );

        // Missing historical version -> fail.
        let missing_ver = plain_spec("", "old {{secret:EXISTING:-3}}");
        let checks = preflight(&missing_ver, &ctx).await;
        assert!(!item(&checks, "secrets").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: secrets: missing secret `EXISTING:-3`")
        );

        // Missing local secret in sensor args -> fail.
        let missing_arg = file::parse(
            "w",
            "---\nevery: 60s\nwhen: fs_exists.py token={{secret:ARG_MISSING}}\nmax_runs: 3\n---\nwatch\n",
        )
        .unwrap();
        let checks = preflight(&missing_arg, &ctx).await;
        assert!(!item(&checks, "secrets").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: secrets: missing secret `ARG_MISSING`")
        );

        // Unconfigured aws/ and bw/ connections -> fail.
        let bad_aws = plain_spec("", "db {{secret:aws/staging/db}}");
        let checks = preflight(&bad_aws, &ctx).await;
        assert!(!item(&checks, "secrets").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: secrets: secret connection `aws/staging` is not configured")
        );

        let bad_bw = plain_spec("", "pw {{secret:bw/work/1234#password}}");
        let checks = preflight(&bad_bw, &ctx).await;
        assert!(!item(&checks, "secrets").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: secrets: secret connection `bw/work` is not configured")
        );

        // Sealed vault does not fail preflight (225 defers instead).
        let sealed_ctx = ctx.with_vault_sealed(|| true);
        assert!(item(&preflight(&missing_body, &sealed_ctx).await, "secrets").ok);
    }

    #[tokio::test]
    async fn preflight_environments() {
        let with_env = plain_spec("environments:\n  - acme-prod\n", "deploy");
        let ok_ctx = PreflightCtx::all_ok().with_environments(|_| Ok(()));
        assert!(item(&preflight(&with_env, &ok_ctx).await, "environments").ok);

        let fail_ctx = PreflightCtx::all_ok()
            .with_environments(|envs| Err(format!("environment `{}` is archived", envs[0])));
        let checks = preflight(&with_env, &fail_ctx).await;
        assert!(!item(&checks, "environments").ok);
        assert_eq!(
            skip_reason(&checks).as_deref(),
            Some("preflight: environments: environment `acme-prod` is archived")
        );

        // Routine without environments does not invoke the hook.
        let no_env = plain_spec("", "hello");
        assert!(item(&preflight(&no_env, &fail_ctx).await, "environments").ok);
    }

    #[tokio::test]
    async fn test_schedule_plain_cron_returns_nine_checks() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        let (s, _) = crate::fire_tests::actor(
            dir.path(),
            &[(
                "cron-job",
                "---\ncron: \"0 9 * * 1-5\"\n---\nmorning brief\n",
            )],
        )
        .await;
        let actor = crate::Schedule::spawn(s);
        let verdict = actor
            .ask(crate::TestSchedule {
                name: "cron-job".into(),
            })
            .await
            .expect("plain cron routine must return Ok Verdict, not `not a watcher`");
        assert!(verdict.sensor.is_empty());
        assert_eq!(verdict.checks.len(), 9);
        let names: Vec<&str> = verdict.checks.iter().map(|c| c.item.as_str()).collect();
        assert_eq!(
            names,
            [
                "model",
                "effort",
                "cwd",
                "agent",
                "engine",
                "sensor",
                "until",
                "secrets",
                "environments",
            ]
        );
        assert!(verdict.checks.iter().all(|c| c.ok && c.reason.is_none()));
        assert_eq!(render(&verdict), "preflight: ok");
    }

    #[tokio::test]
    async fn test_schedule_file_plain_with_bad_model_reports_model_check_failed() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        let (mut s, _) = crate::fire_tests::actor(dir.path(), &[]).await;
        s.fake_preflight =
            Some(PreflightCtx::all_ok().with_model(|m| Err(format!("unknown model `{m}`"))));
        let actor = crate::Schedule::spawn(s);
        let file = crate::file::ScheduleFile {
            name: "bad-model".into(),
            cron: Some("0 9 * * 1-5".into()),
            model: Some("nope/none".into()),
            prompt: "morning brief".into(),
            enabled: true,
            approvals: true,
            ..Default::default()
        };
        let verdict = actor
            .ask(crate::TestFile(file))
            .await
            .expect("plain routine with bad model returns Verdict with checks");
        assert!(verdict.sensor.is_empty());
        assert_eq!(verdict.checks.len(), 9);
        let model = item(&verdict.checks, "model");
        assert!(!model.ok);
        assert_eq!(model.reason.as_deref(), Some("unknown model `nope/none`"));
        assert!(
            verdict
                .checks
                .iter()
                .filter(|c| c.item != "model")
                .all(|c| c.ok)
        );
        assert_eq!(
            render(&verdict),
            "preflight failed — model: unknown model `nope/none`"
        );

        // Real parse errors still return Err.
        let broken = crate::file::ScheduleFile {
            name: "bad name!".into(),
            cron: Some("0 9 * * 1-5".into()),
            prompt: "hi".into(),
            ..Default::default()
        };
        assert!(actor.ask(crate::TestFile(broken)).await.is_err());
    }

    #[tokio::test]
    async fn preflight_schedule_returns_checks_and_errors_on_unknown() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(agent::sensor::DIR)).unwrap();
        std::fs::write(
            dir.path().join(agent::sensor::DIR).join("fs_exists.py"),
            "# theuth-sensor: fs_exists 1\nasync def check(state, args):\n    return {}\n",
        )
        .unwrap();
        let (mut s, _) = crate::fire_tests::actor(
            dir.path(),
            &[
                ("plain", "---\ncron: \"0 9 * * 1-5\"\n---\nhi\n"),
                (
                    "watcher",
                    "---\nevery: 60s\nwhen: fs_exists.py path=/tmp/x\nmax_runs: 3\nmodel: nope/none\n---\nwatch\n",
                ),
            ],
        )
        .await;
        s.fake_preflight =
            Some(PreflightCtx::all_ok().with_model(|m| Err(format!("unknown model `{m}`"))));
        let actor = crate::Schedule::spawn(s);

        let plain = actor
            .ask(crate::PreflightSchedule {
                name: "plain".into(),
            })
            .await
            .expect("saved plain routine preflights cleanly");
        assert_eq!(plain.checks.len(), 9);
        assert!(plain.checks.iter().all(|c| c.ok));

        // Watcher succeeds even without a Monty worker pool because preflight_schedule skips dry-run.
        let watcher = actor
            .ask(crate::PreflightSchedule {
                name: "watcher".into(),
            })
            .await
            .expect("preflight_schedule skips sensor dry-run");
        assert_eq!(watcher.checks.len(), 9);
        let model = item(&watcher.checks, "model");
        assert!(!model.ok);
        assert_eq!(model.reason.as_deref(), Some("unknown model `nope/none`"));

        // Unknown name returns the same error as test_schedule.
        let err = actor
            .ask(crate::PreflightSchedule {
                name: "missing".into(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err, "no such schedule");
    }

    #[tokio::test]
    async fn test_schedule_plain_uses_actor_preflight_ctx() {
        use kameo::actor::Spawn as _;
        let _secrets = ::tools::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let (mut s, _) = crate::fire_tests::actor(
            dir.path(),
            &[(
                "plain-m5",
                "---\ncron: \"0 9 * * 1-5\"\nmodel: nope/none\n---\ncheck {{secret:MISSING_KEY}}\n",
            )],
        )
        .await;
        s.fake_preflight = Some(
            PreflightCtx::all_ok()
                .with_model(|m| Err(format!("unknown model `{m}`")))
                .with_secret(|_, _| false),
        );
        let actor = crate::Schedule::spawn(s);
        let verdict = actor
            .ask(crate::TestSchedule {
                name: "plain-m5".into(),
            })
            .await
            .expect("plain routine returns Verdict with checks");
        assert!(verdict.sensor.is_empty());
        assert_eq!(verdict.checks.len(), 9);
        let model = item(&verdict.checks, "model");
        assert!(!model.ok);
        assert_eq!(model.reason.as_deref(), Some("unknown model `nope/none`"));
        let secrets = item(&verdict.checks, "secrets");
        assert!(!secrets.ok);
        assert_eq!(
            secrets.reason.as_deref(),
            Some("missing secret `MISSING_KEY`")
        );
        assert!(
            verdict
                .checks
                .iter()
                .filter(|c| c.item != "model" && c.item != "secrets")
                .all(|c| c.ok)
        );
        assert_eq!(
            render(&verdict),
            "preflight failed — model: unknown model `nope/none`; secrets: missing secret `MISSING_KEY`"
        );
    }

    #[test]
    fn render_watcher_appends_failed_preflight_checks_and_omits_when_ok() {
        let mut v = Verdict {
            sensor: "pr_watch.py".into(),
            elapsed_ms: 500,
            fire: true,
            hash: "a1b2c3d4e5f6".into(),
            flaps: false,
            probe: Some("ok".into()),
            would_fire: true,
            needs_approvals_off: false,
            error: None,
            checks: vec![
                Check::fail("model", "unknown model `nope/none`"),
                Check::pass("effort"),
                Check::pass("cwd"),
                Check::pass("agent"),
                Check::pass("engine"),
                Check::pass("sensor"),
                Check::pass("until"),
                Check::fail("secrets", "missing secret `API_KEY`"),
                Check::pass("environments"),
            ],
        };
        assert_eq!(
            render(&v),
            "sensor pr_watch.py · 0.5 s · fire: true · would fire now · hash a1b2c3d4… · probe ok · \
             preflight failed — model: unknown model `nope/none`; secrets: missing secret `API_KEY`"
        );

        v.checks = vec![
            Check::pass("model"),
            Check::pass("effort"),
            Check::pass("cwd"),
            Check::pass("agent"),
            Check::pass("engine"),
            Check::pass("sensor"),
            Check::pass("until"),
            Check::pass("secrets"),
            Check::pass("environments"),
        ];
        let clean = render(&v);
        assert!(
            !clean.contains("preflight failed"),
            "clean watcher render must stay concise: {clean}"
        );
    }

    #[tokio::test]
    async fn watcher_verdict_keeps_sensor_fields_and_gains_checks() {
        let s = file::parse(
            "w",
            "---\nevery: 60s\nwhen: fs_exists.py path=/tmp/x\nmax_runs: 3\nmodel: nope/none\n---\npush the fix\n",
        )
        .unwrap();
        let ctx = PreflightCtx::all_ok().with_model(|m| Err(format!("unknown model `{m}`")));
        let (v, subject) = run(
            &s,
            &fake(
                true,
                [
                    ok(true, "subject=PR#1\np=1", 400),
                    ok(true, "subject=PR#1\np=1", 900),
                ],
            ),
            None,
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(subject.as_deref(), Some("PR#1"));
        assert_eq!(v.sensor, "fs_exists.py");
        assert_eq!(v.elapsed_ms, 900);
        assert!(v.fire);
        assert!(v.would_fire);
        assert!(!v.flaps);
        assert_eq!(v.probe.as_deref(), Some("ok"));
        assert!(v.needs_approvals_off);
        assert_eq!(v.error, None);
        assert_eq!(v.checks.len(), 9);
        assert!(!item(&v.checks, "model").ok);
        assert_eq!(
            item(&v.checks, "model").reason.as_deref(),
            Some("unknown model `nope/none`")
        );
    }
}
