//! Concurrent topological DAG scheduler for engine plugin boot.
//!
//! Independent plugins start simultaneously at `t = 0`, while explicit hard
//! dependency edges gate only the few plugins that require a predecessor to
//! finish `start()` first. Any dependency absent from the active plugin set
//! (e.g. skipped by subsystem gating or hub-only) is immediately treated as
//! satisfied so no combination of config or flags can deadlock.

use std::collections::{HashMap, HashSet, VecDeque};

use runtime::{Plugin, Runtime};
use tokio::task::JoinSet;

/// Minimal hard startup dependency edges keyed by `plugin.name()`.
///
/// Plugins not listed here have `&[]` dependencies and launch simultaneously
/// at `t = 0`.
///
/// Barrier plugins handled specially by [`start_with`]:
/// - `"rpc"` starts only after every non-frontend plugin finishes, so the RPC
///   listener only advertises ready once every engine actor is up.
/// - `"tui"` and `"acp"` start after `"rpc"` (and all engine plugins) so
///   interactive/stdio frontends see the complete engine.
pub const DEPS: &[(&str, &[&str])] = &[
    ("document", &["secrets"]),
    ("environments", &["guard", "tools", "secrets"]),
    ("agent", &["secrets", "environments"]),
    ("link", &["secrets"]),
    ("cloudnodes", &["secrets"]),
    ("tasks", &["replica"]),
    ("share", &["replica"]),
    ("schedule", &["agent"]),
    ("sessions", &["agent"]),
    ("roster", &["replica", "agent"]),
    ("decks", &["document", "tools", "mesh"]),
    ("widgets", &["decks", "tools", "replica"]),
];

/// Interactive / stdio frontend plugins that start after `"rpc"`.
const FRONTENDS: &[&str] = &["tui", "acp"];

/// Start `plugins` concurrently according to [`DEPS`].
pub async fn start(rt: &Runtime, plugins: Vec<Box<dyn Plugin>>) -> anyhow::Result<()> {
    start_with(rt, plugins, DEPS).await
}

/// Build the resolved adjacency graph `(dependents, remaining_deps)` for the
/// given ordered plugin `names` and dependency table `deps`, validating that
/// there are zero cycles.
fn build_graph(
    names: &[&'static str],
    deps: &[(&str, &[&str])],
) -> anyhow::Result<(Vec<Vec<usize>>, Vec<usize>)> {
    let n = names.len();
    let dep_map: HashMap<&str, &[&str]> = deps.iter().copied().collect();
    let mut name_to_indices: HashMap<&str, Vec<usize>> = HashMap::with_capacity(n);
    for (idx, &name) in names.iter().enumerate() {
        name_to_indices.entry(name).or_default().push(idx);
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut remaining_deps: Vec<usize> = vec![0; n];

    for (i, &name) in names.iter().enumerate() {
        let mut prereqs: HashSet<usize> = HashSet::new();
        if name == "rpc" {
            // RPC waits for every non-frontend plugin in the active set.
            for (j, &other) in names.iter().enumerate() {
                if j != i && other != "rpc" && !FRONTENDS.contains(&other) {
                    prereqs.insert(j);
                }
            }
        } else if FRONTENDS.contains(&name) {
            // Frontends wait for RPC and every non-frontend plugin.
            for (j, &other) in names.iter().enumerate() {
                if j != i && !FRONTENDS.contains(&other) {
                    prereqs.insert(j);
                }
            }
        } else if let Some(required) = dep_map.get(name) {
            for &dep_name in *required {
                // Absent dependencies are immediately satisfied (no deadlock on
                // subsystem-skipped or hub-only plugins).
                if let Some(indices) = name_to_indices.get(dep_name) {
                    for &j in indices {
                        if j != i {
                            prereqs.insert(j);
                        }
                    }
                }
            }
        }

        remaining_deps[i] = prereqs.len();
        for prereq in prereqs {
            dependents[prereq].push(i);
        }
    }

    // Kahn's algorithm cycle check before launching any task.
    let mut in_deg = remaining_deps.clone();
    let mut q: VecDeque<usize> = in_deg
        .iter()
        .enumerate()
        .filter_map(|(i, &d)| (d == 0).then_some(i))
        .collect();
    let mut visited = 0usize;
    while let Some(u) = q.pop_front() {
        visited += 1;
        for &v in &dependents[u] {
            in_deg[v] -= 1;
            if in_deg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    if visited != n {
        let stuck: Vec<&str> = in_deg
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d > 0).then_some(names[i]))
            .collect();
        anyhow::bail!(
            "plugin startup dependency cycle involving: {}",
            stuck.join(", ")
        );
    }

    Ok((dependents, remaining_deps))
}

/// Start `plugins` concurrently according to `deps`, reporting progress via
/// `platform::startup`. Fails fast if any plugin returns `Err`.
pub async fn start_with(
    rt: &Runtime,
    plugins: Vec<Box<dyn Plugin>>,
    deps: &[(&str, &[&str])],
) -> anyhow::Result<()> {
    if plugins.is_empty() {
        return Ok(());
    }
    let names: Vec<&'static str> = plugins.iter().map(|p| p.name()).collect();
    let (dependents, mut remaining_deps) = build_graph(&names, deps)?;

    let total = plugins.len() as u64;
    platform::startup::phase("plugins", "Starting plugins", Some((0, total)));

    let mut pending: Vec<Option<Box<dyn Plugin>>> = plugins.into_iter().map(Some).collect();
    let mut join_set: JoinSet<anyhow::Result<(usize, &'static str)>> = JoinSet::new();

    let spawn_node =
        |idx: usize,
         pending: &mut [Option<Box<dyn Plugin>>],
         join_set: &mut JoinSet<anyhow::Result<(usize, &'static str)>>| {
            let plugin = pending[idx].take().expect("plugin node spawned once");
            let name = plugin.name();
            let rt = rt.clone();
            join_set.spawn(async move {
                let _scope = platform::startup::scope(
                    &format!("plugin:{name}"),
                    &format!("Starting {name}"),
                );
                plugin
                    .start(&rt)
                    .await
                    .map_err(|e| anyhow::anyhow!("plugin {name} failed to start: {e:#}"))?;
                tracing::info!(plugin = name, "started");
                Ok((idx, name))
            });
        };

    for (idx, &deg) in remaining_deps.iter().enumerate() {
        if deg == 0 {
            spawn_node(idx, &mut pending, &mut join_set);
        }
    }

    let mut completed = 0u64;
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(Ok((done_idx, _name))) => {
                completed += 1;
                platform::startup::phase_step(completed, total);
                for &next in &dependents[done_idx] {
                    remaining_deps[next] -= 1;
                    if remaining_deps[next] == 0 {
                        spawn_node(next, &mut pending, &mut join_set);
                    }
                }
            }
            Ok(Err(e)) => {
                join_set.abort_all();
                return Err(e);
            }
            Err(join_err) => {
                join_set.abort_all();
                return Err(anyhow::anyhow!("plugin start task failed: {join_err}"));
            }
        }
    }

    anyhow::ensure!(
        completed == total,
        "plugin startup DAG stopped with {completed}/{total} completed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use figment::Figment;

    struct FakePlugin {
        name: &'static str,
        delay: Duration,
        fail: bool,
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<(String, &'static str)>>>,
    }

    impl FakePlugin {
        #[allow(clippy::new_ret_no_self)]
        fn new(
            name: &'static str,
            delay_ms: u64,
            in_flight: &Arc<AtomicUsize>,
            max_in_flight: &Arc<AtomicUsize>,
            log: &Arc<Mutex<Vec<(String, &'static str)>>>,
        ) -> Box<dyn Plugin> {
            Box::new(Self {
                name,
                delay: Duration::from_millis(delay_ms),
                fail: false,
                in_flight: in_flight.clone(),
                max_in_flight: max_in_flight.clone(),
                log: log.clone(),
            })
        }

        fn failing(
            name: &'static str,
            delay_ms: u64,
            in_flight: &Arc<AtomicUsize>,
            max_in_flight: &Arc<AtomicUsize>,
            log: &Arc<Mutex<Vec<(String, &'static str)>>>,
        ) -> Box<dyn Plugin> {
            Box::new(Self {
                name,
                delay: Duration::from_millis(delay_ms),
                fail: true,
                in_flight: in_flight.clone(),
                max_in_flight: max_in_flight.clone(),
                log: log.clone(),
            })
        }
    }

    #[async_trait::async_trait]
    impl Plugin for FakePlugin {
        fn name(&self) -> &'static str {
            self.name
        }

        async fn start(self: Box<Self>, _rt: &Runtime) -> anyhow::Result<()> {
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
            self.log
                .lock()
                .unwrap()
                .push((self.name.to_owned(), "start"));
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.log.lock().unwrap().push((self.name.to_owned(), "end"));
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if self.fail {
                anyhow::bail!("boom in {}", self.name);
            }
            Ok(())
        }
    }

    #[test]
    fn every_declared_dep_edge_names_a_valid_production_plugin_and_graph_is_acyclic() {
        let plugins = crate::engine_plugins(true, true);
        let names: Vec<&'static str> = plugins.iter().map(|p| p.name()).collect();
        let valid: HashSet<&str> = names.iter().copied().collect();

        for &(plugin, deps) in DEPS {
            assert!(
                valid.contains(plugin),
                "DAG source plugin `{plugin}` is not in engine_plugins"
            );
            for &dep in deps {
                assert!(
                    valid.contains(dep),
                    "DAG dependency `{dep}` of `{plugin}` is not in engine_plugins"
                );
            }
        }

        // Acyclic on full production set (and with TUI/ACP appended).
        build_graph(&names, DEPS).expect("production DAG must be acyclic");
        let mut with_tui = names.clone();
        with_tui.push("tui");
        build_graph(&with_tui, DEPS).expect("production DAG + tui must be acyclic");
        let mut with_acp = names;
        with_acp.push("acp");
        build_graph(&with_acp, DEPS).expect("production DAG + acp must be acyclic");
    }

    #[test]
    fn rejects_dependency_cycles() {
        let err = build_graph(&["a", "b"], &[("a", &["b"]), ("b", &["a"])]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("cycle"), "unexpected error: {msg}");
    }

    #[tokio::test]
    async fn independent_plugins_overlap_concurrently_and_deps_respect_order() {
        let rt = Runtime::new(Figment::new(), std::env::temp_dir());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));

        let plugins = vec![
            FakePlugin::new("secrets", 40, &in_flight, &max_in_flight, &log),
            FakePlugin::new("replica", 40, &in_flight, &max_in_flight, &log),
            FakePlugin::new("tools", 40, &in_flight, &max_in_flight, &log),
            FakePlugin::new("guard", 40, &in_flight, &max_in_flight, &log),
            FakePlugin::new("mesh", 40, &in_flight, &max_in_flight, &log),
            FakePlugin::new("environments", 20, &in_flight, &max_in_flight, &log),
            FakePlugin::new("document", 20, &in_flight, &max_in_flight, &log),
            FakePlugin::new("agent", 20, &in_flight, &max_in_flight, &log),
            FakePlugin::new("schedule", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("sessions", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("roster", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("decks", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("rpc", 5, &in_flight, &max_in_flight, &log),
            FakePlugin::new("tui", 5, &in_flight, &max_in_flight, &log),
        ];

        start(&rt, plugins).await.unwrap();

        assert!(
            max_in_flight.load(Ordering::SeqCst) >= 3,
            "independent plugins must overlap concurrently (max_in_flight={})",
            max_in_flight.load(Ordering::SeqCst)
        );

        let events = log.lock().unwrap();
        let pos = |name: &str, kind: &str| {
            events
                .iter()
                .position(|(n, k)| n == name && *k == kind)
                .unwrap_or_else(|| panic!("missing ({name}, {kind})"))
        };

        // Hard dependency edges.
        assert!(pos("secrets", "end") < pos("document", "start"));
        assert!(pos("guard", "end") < pos("environments", "start"));
        assert!(pos("tools", "end") < pos("environments", "start"));
        assert!(pos("secrets", "end") < pos("environments", "start"));
        assert!(pos("secrets", "end") < pos("agent", "start"));
        assert!(pos("environments", "end") < pos("agent", "start"));
        assert!(pos("agent", "end") < pos("schedule", "start"));
        assert!(pos("agent", "end") < pos("sessions", "start"));
        assert!(pos("replica", "end") < pos("roster", "start"));
        assert!(pos("agent", "end") < pos("roster", "start"));
        assert!(pos("document", "end") < pos("decks", "start"));
        assert!(pos("tools", "end") < pos("decks", "start"));
        assert!(pos("mesh", "end") < pos("decks", "start"));

        // RPC starts only after every non-frontend plugin has ended.
        let rpc_start = pos("rpc", "start");
        for name in [
            "secrets",
            "replica",
            "tools",
            "guard",
            "mesh",
            "environments",
            "document",
            "agent",
            "schedule",
            "sessions",
            "roster",
            "decks",
        ] {
            assert!(
                pos(name, "end") < rpc_start,
                "{name} must finish before rpc starts"
            );
        }
        // TUI starts after RPC ends.
        assert!(pos("rpc", "end") < pos("tui", "start"));
    }

    #[tokio::test]
    async fn absent_or_skipped_dependencies_do_not_deadlock() {
        let rt = Runtime::new(Figment::new(), std::env::temp_dir());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));

        // `decks` depends on document/tools/mesh; `roster` depends on replica/agent.
        // Only `decks`, `roster`, and `rpc` are present — all their deps were skipped.
        let plugins = vec![
            FakePlugin::new("decks", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("roster", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("rpc", 5, &in_flight, &max_in_flight, &log),
        ];

        tokio::time::timeout(Duration::from_secs(2), start(&rt, plugins))
            .await
            .expect("must not deadlock when dependencies are absent")
            .unwrap();

        let events = log.lock().unwrap();
        let pos = |name: &str, kind: &str| {
            events
                .iter()
                .position(|(n, k)| n == name && *k == kind)
                .unwrap()
        };
        assert!(pos("decks", "end") < pos("rpc", "start"));
        assert!(pos("roster", "end") < pos("rpc", "start"));
    }

    #[tokio::test]
    async fn fails_fast_on_plugin_error() {
        let rt = Runtime::new(Figment::new(), std::env::temp_dir());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));

        let plugins = vec![
            FakePlugin::failing("secrets", 10, &in_flight, &max_in_flight, &log),
            FakePlugin::new("slow", 5_000, &in_flight, &max_in_flight, &log),
            FakePlugin::new("agent", 10, &in_flight, &max_in_flight, &log),
        ];

        let err = tokio::time::timeout(Duration::from_secs(2), start(&rt, plugins))
            .await
            .expect("fail-fast must abort slow siblings rather than waiting 5 s")
            .unwrap_err();
        assert!(err.to_string().contains("secrets"));
        let events = log.lock().unwrap();
        assert!(
            !events.iter().any(|(n, _)| n == "agent"),
            "dependent `agent` must not start when `secrets` fails"
        );
    }
}
