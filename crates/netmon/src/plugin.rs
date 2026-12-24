//! [`NetmonPlugin`]: starts the [`crate::NetmonActor`] (not on iOS) storing into `<data_dir>/netmon/`, publishes
//! the tool context for `netmon_call` ([`crate::rpc`]) and registers the `net_*` tools and the prompt paragraph
//! on the tool registry, the way `formats_tools::FormatsPlugin` registers `file_*`.

use std::sync::Arc;

use ::tools::{RegisterPrompt, RegisterTool, ToolRegistry};
use runtime::Runtime;

use crate::tools::NetmonCtx;

/// Plugin name (also the literal `RegisterPrompt.plugin`, prompt group `netmon` → builtin category `network`).
pub const PLUGIN: &str = "netmon";

/// The prompt paragraph.
const PROMPT: &str = "Network questions about this machine or another engine (what an app connects to, what uses \
     the bandwidth, anything fishy in DNS, what is new today, is this IP/domain bad) are answered with the net_* \
     tools: net_status first when something is unavailable; net_connections, net_usage, net_dns, net_new, \
     net_lookup for answers; net_capture and net_flows for packet-level detail; net_watch to keep watching. Return \
     a result's `card` inline when it helps. Pass `engine` to ask another machine.";

/// Engine plugin for network monitoring (design 251).
pub struct NetmonPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for NetmonPlugin {
    fn name(&self) -> &'static str {
        PLUGIN
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let mut ctx = NetmonCtx::new(rt.data_dir.clone());
        if !cfg!(target_os = "ios") {
            // On the engine's own runtime the hook is dropped and the actor runs for the process lifetime.
            let actor = crate::NetmonActor::with_data_dir(
                crate::observe::platform(),
                &rt.data_dir,
                ctx.enrich.clone(),
            )
            .with_watch(ctx.watch.clone());
            let handle = actor.spawn()?;
            ctx.handle = Some(handle.handle());
            rt.on_scope_stop(async move { handle.stop() });
        }
        let ctx = Arc::new(ctx);
        // What `netmon_call` runs forwarded calls with.
        let _ = rt
            .extension(crate::rpc::Published::default)
            .0
            .set(ctx.clone());
        let rt = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt
                .lookup_when::<ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            {
                for tool in crate::tools::all(ctx) {
                    let _ = reg.ask(RegisterTool(tool)).await;
                }
                let _ = reg
                    .ask(RegisterPrompt {
                        plugin: "netmon",
                        text: PROMPT.to_owned(),
                    })
                    .await;
            }
        });
        Ok(())
    }
}
