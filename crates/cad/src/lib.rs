//! Native in-process CAD tools (`cad`) backed by `maiyulao-cad` (`_rust_core`).
//!
//! Registers `cad_inspect`, `cad_query`, `cad_measure`, `cad_render`, `cad_audit`,
//! `cad_diff`, and `cad_annotate` directly on the theuth [`tools::ToolRegistry`] —
//! compiled behind the `cad` Cargo feature so lightweight builds can omit it completely.

pub mod audit;
pub mod config;
pub mod paths;
pub mod tools;

use std::sync::Arc;

use runtime::Runtime;

pub use audit::{AuditFinding, FindingsSummary, enrich_audit_value, extract_audit_findings};
pub use config::CadConfig;
pub use tools::{
    CORE_TOOL_NAMES, CadEnv, CadTool, PROMPT, build_tools, execute_cad_tool, register, register_on,
    risk_for_tool,
};

/// Engine plugin wiring `cad:` config and registering the 7 native CAD tools.
pub struct CadPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for CadPlugin {
    fn name(&self) -> &'static str {
        "cad"
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let cfg: CadConfig = rt.config.extract_inner("cad").unwrap_or_default();
        if !cfg.enabled {
            tracing::info!(target: "cad", "cad disabled by config");
            return Ok(());
        }
        let env = Arc::new(CadEnv::from_config(&cfg, &rt.data_dir));
        let rt = rt.clone();
        tokio::spawn(async move {
            tools::register(&rt, env).await;
        });
        Ok(())
    }
}
