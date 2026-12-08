use crate as schedule;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, send};
use runtime::SessionId;
use schedule::rpc_support::schedule;

#[rpc_core_macros::rpc_descriptors(owner = "schedule", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait RoutinesApi {
    /// Persist `schedule.run_timeout_secs` (88); runs fired from then on use it.
    #[method(name = "set_schedule_run_timeout")]
    async fn set_schedule_run_timeout(&self, seconds: u64) -> RpcResult<()>;
    /// Every schedule file with its next/last fire and parse state (34 §8).
    #[method(name = "list_schedules")]
    async fn list_schedules(&self) -> RpcResult<Vec<schedule::ScheduleInfo>>;
    /// Every installed sensor with its `# arg:` header, description and
    /// install state (108 §9.2) for the Routines form and the `routines` skill.
    #[method(name = "list_sensors")]
    async fn list_sensors(&self) -> RpcResult<Vec<schedule::SensorInfo>>;
    /// Fire a schedule now, ignoring `next`; returns its session (34 §8).
    /// Refused while a run is in flight (`busy`) or the file does not parse.
    #[method(name = "fire_schedule")]
    async fn fire_schedule(&self, name: String) -> RpcResult<SessionId>;
    /// Flip a schedule's `enabled:` line (33 §3.5): pause/resume a loop.
    /// `Err` when unknown.
    #[method(name = "enable_schedule")]
    async fn enable_schedule(
        &self,
        name: String,
        enabled: bool,
    ) -> RpcResult<schedule::ScheduleInfo>;
    /// The last `limit` fires and skips of `name`, newest first (34 §8).
    #[method(name = "schedule_history")]
    async fn schedule_history(&self, name: String, limit: u32)
    -> RpcResult<Vec<schedule::RunInfo>>;
    /// A schedule file's front matter and body for the editor. `Err` when unknown.
    #[method(name = "get_schedule")]
    async fn get_schedule(&self, name: String) -> RpcResult<schedule::file::ScheduleFile>;
    /// Validate and write a schedule file (create or replace); returns its live row.
    /// `Err` with the name rule, the parse error, or the io error.
    #[method(name = "put_schedule")]
    async fn put_schedule(
        &self,
        file: schedule::file::ScheduleFile,
    ) -> RpcResult<schedule::ScheduleInfo>;
    /// Remove a schedule file; its history gets a `removed` row. `Err` when unknown.
    #[method(name = "delete_schedule")]
    async fn delete_schedule(&self, name: String) -> RpcResult<()>;
    /// Pre-flight checklist for a schedule; for a `when:` watcher, also dry-runs
    /// its sensor twice, probes, and reports `fire?`, hash, flaps, and "would fire now".
    /// `Err` when unknown, unparseable, or the watcher dry-run fails.
    #[method(name = "test_schedule")]
    async fn test_schedule(&self, name: String) -> RpcResult<schedule::Verdict>;
    /// Pre-flight checklist (and watcher dry-run for `when:` files) on an unsaved
    /// file (108 §9.4): render + parse + test, nothing written.
    #[method(name = "test_schedule_file")]
    async fn test_schedule_file(
        &self,
        file: schedule::file::ScheduleFile,
    ) -> RpcResult<schedule::Verdict>;
    /// Cheap pre-flight checklist for a saved schedule (no sensor dry-run).
    /// `Err` when unknown or the file does not parse.
    #[method(name = "preflight_schedule")]
    async fn preflight_schedule(&self, name: String) -> RpcResult<schedule::PreflightResult>;
    /// Pin a schedule file to an engine (`engine:` in front matter); returns its live row.
    /// With no `engine`, pins to the engine serving the call. `Err` when unknown schedule or engine.
    #[method(name = "pin_schedule")]
    async fn pin_schedule(
        &self,
        name: String,
        engine: Option<String>,
    ) -> RpcResult<schedule::ScheduleInfo>;
}

#[async_trait]
impl RoutinesApiServer for Server {

    async fn set_schedule_run_timeout(&self, seconds: u64) -> RpcResult<()> {
        send(&schedule()?, schedule::SetRunTimeout { seconds }).await
    }

    async fn list_schedules(&self) -> RpcResult<Vec<schedule::ScheduleInfo>> {
        send(&schedule()?, schedule::ListSchedules).await
    }

    async fn list_sensors(&self) -> RpcResult<Vec<schedule::SensorInfo>> {
        send(&schedule()?, schedule::ListSensors).await
    }

    async fn fire_schedule(&self, name: String) -> RpcResult<SessionId> {
        send(&schedule()?, schedule::OwnerFire { name }).await
    }

    async fn enable_schedule(
        &self,
        name: String,
        enabled: bool,
    ) -> RpcResult<schedule::ScheduleInfo> {
        send(&schedule()?, schedule::SetEnabled { name, enabled }).await
    }

    async fn schedule_history(
        &self,
        name: String,
        limit: u32,
    ) -> RpcResult<Vec<schedule::RunInfo>> {
        send(&schedule()?, schedule::History { name, limit }).await
    }

    async fn get_schedule(&self, name: String) -> RpcResult<schedule::file::ScheduleFile> {
        send(&schedule()?, schedule::Get { name }).await
    }

    async fn put_schedule(
        &self,
        file: schedule::file::ScheduleFile,
    ) -> RpcResult<schedule::ScheduleInfo> {
        send(&schedule()?, schedule::Put(file)).await
    }

    async fn delete_schedule(&self, name: String) -> RpcResult<()> {
        send(&schedule()?, schedule::Delete { name }).await
    }

    async fn test_schedule(&self, name: String) -> RpcResult<schedule::Verdict> {
        send(&schedule()?, schedule::TestSchedule { name }).await
    }

    async fn test_schedule_file(
        &self,
        file: schedule::file::ScheduleFile,
    ) -> RpcResult<schedule::Verdict> {
        send(&schedule()?, schedule::TestFile(file)).await
    }

    async fn preflight_schedule(&self, name: String) -> RpcResult<schedule::PreflightResult> {
        send(&schedule()?, schedule::PreflightSchedule { name }).await
    }

    async fn pin_schedule(
        &self,
        name: String,
        engine: Option<String>,
    ) -> RpcResult<schedule::ScheduleInfo> {
        send(&schedule()?, schedule::PinSchedule { name, engine }).await
    }
}

/// Build this domain's RPC module.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(RoutinesApiServer::into_rpc(server), rpc_descriptors())
        .expect("schedule RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openrpc_fixture_matches_schedule_descriptors() {
        let generated = rpc_core::Discovery {
            descriptors: rpc_descriptors(),
            events: Vec::new(),
            plugins: Vec::new(),
        }
        .document()
        .expect("schedule OpenRPC document");

        let fixture_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../theuth/tests/fixtures/wire");
        let openrpc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixture_dir.join("openrpc-v1.json")).unwrap())
                .unwrap();

        let gen_schemas = generated["components"]["schemas"].as_object().unwrap();
        let fix_schemas = openrpc["components"]["schemas"].as_object().unwrap();
        for (key, gen_val) in gen_schemas {
            let fix_val = fix_schemas.get(key).unwrap_or_else(|| {
                panic!(
                    "missing schema {key} in openrpc-v1.json:\n{}",
                    serde_json::to_string_pretty(gen_val).unwrap()
                )
            });
            assert_eq!(
                fix_val,
                gen_val,
                "schema {key} drifted from generated:\n{}",
                serde_json::to_string_pretty(gen_val).unwrap()
            );
        }

        let fix_methods = openrpc["methods"].as_array().unwrap();
        for gen_method in generated["methods"].as_array().unwrap() {
            let name = gen_method["name"].as_str().unwrap();
            let fix_method = fix_methods
                .iter()
                .find(|m| m["name"].as_str() == Some(name))
                .unwrap_or_else(|| {
                    panic!(
                        "missing method {name} in openrpc-v1.json:\n{}",
                        serde_json::to_string_pretty(gen_method).unwrap()
                    )
                });
            assert_eq!(
                fix_method,
                gen_method,
                "method {name} drifted from generated:\n{}",
                serde_json::to_string_pretty(gen_method).unwrap()
            );
        }

        let methods_list: Vec<String> =
            serde_json::from_slice(&std::fs::read(fixture_dir.join("methods.json")).unwrap())
                .unwrap();
        assert!(
            methods_list.iter().any(|m| m == "preflight_schedule"),
            "methods.json must contain preflight_schedule"
        );
        assert!(
            methods_list.iter().any(|m| m == "pin_schedule"),
            "methods.json must contain pin_schedule"
        );

        // Verify the Verdict.checks, ScheduleInfo.unpinned, preflight_schedule, and
        // pin_schedule additions are purely additive.
        let mut before = openrpc.clone();
        before["methods"].as_array_mut().unwrap().retain(|m| {
            !matches!(
                m["name"].as_str(),
                Some("preflight_schedule" | "pin_schedule")
            )
        });
        for key in [
            "method.schedule.output.Verdict",
            "method.schedule.receiver.Verdict",
        ] {
            let v = before["components"]["schemas"][key]
                .as_object_mut()
                .unwrap();
            v["properties"].as_object_mut().unwrap().remove("checks");
            v["required"]
                .as_array_mut()
                .unwrap()
                .retain(|r| r.as_str() != Some("checks"));
        }
        for key in [
            "method.schedule.output.ScheduleInfo",
            "method.schedule.receiver.ScheduleInfo",
        ] {
            let v = before["components"]["schemas"][key]
                .as_object_mut()
                .unwrap();
            v["properties"].as_object_mut().unwrap().remove("unpinned");
            if let Some(req) = v.get_mut("required").and_then(|r| r.as_array_mut()) {
                req.retain(|r| r.as_str() != Some("unpinned"));
            }
        }
        let report = rpc_core::compatibility::classify(&before, &openrpc);
        assert!(
            !report.fails(),
            "OpenRPC diff must be purely additive:\n{report:#?}"
        );
        assert!(
            report
                .changes
                .iter()
                .all(|c| c.class == rpc_core::compatibility::ChangeClass::Additive),
            "expected only Additive changes:\n{report:#?}"
        );
    }
}
