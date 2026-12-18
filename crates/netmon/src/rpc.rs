//! `netmon_call` (251 C5 `engine`, L13): the RPC another engine of the owner's mesh calls to run a `net_*`
//! tool here. It is owner-only (a guest never reaches it) and dispatched for mesh-forwarded requests as the
//! internal peer, exactly like `engine_logs`; the forwarded call is never forwarded again (the `engine`
//! argument is dropped before the tool runs).

use std::sync::{Arc, OnceLock};

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::failed;

use crate::tools::{NetmonCtx, TOOL_NAMES};

/// The method name.
pub const METHOD: &str = "netmon_call";

#[rpc_core_macros::rpc_descriptors(owner = "netmon", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server)]
pub trait NetmonApi {
    /// Run the `net_*` tool `tool` with `args` on this engine for another engine of the owner's mesh (the
    /// `engine` argument of every `net_*` tool). `engine` inside `args` is ignored: a forwarded call runs here.
    /// Owner only. Errors when `tool` is not a `net_*` tool or netmon is not running here.
    #[method(name = "netmon_call", with_extensions)]
    async fn netmon_call(
        &self,
        tool: String,
        args: serde_json::Value,
    ) -> RpcResult<::tools::ToolOutput>;
}

/// The tool context the plugin publishes on its runtime for [`NetmonApiServer::netmon_call`].
#[derive(Clone, Default)]
pub struct Published(pub Arc<OnceLock<Arc<NetmonCtx>>>);

#[async_trait]
impl NetmonApiServer for rpc_core::Server {
    async fn netmon_call(
        &self,
        ext: &Extensions,
        tool: String,
        args: serde_json::Value,
    ) -> RpcResult<::tools::ToolOutput> {
        rpc_core::owner(ext)?;
        let ctx = self
            .rt
            .extension(Published::default)
            .0
            .get()
            .cloned()
            .ok_or_else(|| failed("netmon is not running on this engine"))?;
        call_here(ctx, &tool, args)
            .await
            .map_err(|e| failed(format!("{e:#}")))
    }
}

/// Run `tool` here with `args` minus `engine`.
pub async fn call_here(
    ctx: Arc<NetmonCtx>,
    tool: &str,
    mut args: serde_json::Value,
) -> anyhow::Result<::tools::ToolOutput> {
    anyhow::ensure!(TOOL_NAMES.contains(&tool), "`{tool}` is not a net_* tool");
    if let Some(o) = args.as_object_mut() {
        o.remove("engine");
    }
    let dir = ctx.data_dir.clone();
    let t = crate::tools::local(ctx)
        .into_iter()
        .find(|t| t.spec().name == tool)
        .ok_or_else(|| anyhow::anyhow!("`{tool}` is not registered"))?;
    let cx = ::tools::ToolCx {
        session: runtime::SessionId::new(),
        call_id: format!("netmon-forwarded-{tool}"),
        quiet: true,
        resources: ::tools::SessionResources::durable_arc(&dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };
    ::tools::ErasedTool::call(&*t, args, cx).await
}

/// This domain's RPC module (composed into the engine's API next to the others).
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(NetmonApiServer::into_rpc(server), rpc_descriptors())
        .expect("netmon RPC descriptors")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    use replica::{ByteStream, PeerEvent, PeerId, Transport};
    use tokio::sync::{broadcast, mpsc};

    use super::*;

    type Inbound = (PeerId, Box<dyn ByteStream>);

    /// Two engines on an in-memory mesh: `open` hands the other end of a duplex to the peer's `accept`.
    struct Mesh {
        me: PeerId,
        inboxes: Arc<Mutex<HashMap<PeerId, mpsc::UnboundedSender<Inbound>>>>,
        rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>,
        events: broadcast::Sender<PeerEvent>,
    }

    impl Mesh {
        fn node(
            name: &str,
            inboxes: &Arc<Mutex<HashMap<PeerId, mpsc::UnboundedSender<Inbound>>>>,
        ) -> Arc<Self> {
            let (tx, rx) = mpsc::unbounded_channel();
            inboxes.lock().unwrap().insert(PeerId(name.into()), tx);
            Arc::new(Self {
                me: PeerId(name.into()),
                inboxes: inboxes.clone(),
                rx: tokio::sync::Mutex::new(rx),
                events: broadcast::channel(4).0,
            })
        }
    }

    #[async_trait]
    impl Transport for Mesh {
        fn peers(&self) -> Vec<PeerId> {
            self.inboxes
                .lock()
                .unwrap()
                .keys()
                .filter(|p| **p != self.me)
                .cloned()
                .collect()
        }
        async fn open(&self, peer: &PeerId, _alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
            let (mine, theirs) = tokio::io::duplex(1 << 20);
            let tx = self
                .inboxes
                .lock()
                .unwrap()
                .get(peer)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no peer"))?;
            tx.send((self.me.clone(), Box::new(theirs)))
                .map_err(|_| anyhow::anyhow!("peer gone"))?;
            Ok(Box::new(mine))
        }
        async fn accept(&self, _alpn: &str) -> anyhow::Result<(PeerId, Box<dyn ByteStream>)> {
            self.rx
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("closed"))
        }
        fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
            self.events.subscribe()
        }
    }

    async fn ask(
        from: &Mesh,
        tool: &str,
        args: serde_json::Value,
    ) -> Result<::tools::ToolOutput, Result<String, jsonrpsee::types::ErrorObjectOwned>> {
        let params = serde_json::value::to_raw_value(&(tool, args)).unwrap();
        let raw = agent::rpc_forward::forward_within(
            from,
            &PeerId("b".into()),
            METHOD,
            &params,
            Duration::from_secs(10),
        )
        .await?;
        Ok(serde_json::from_str(raw.get()).unwrap())
    }

    /// A net_* call forwarded over `theuth/rpc/1` runs on the other engine through `netmon_call`, as the
    /// internal (owner) peer, and an `engine` inside the forwarded args is not followed again.
    #[tokio::test]
    async fn netmon_call_runs_on_the_peer_over_the_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let inboxes = Arc::new(Mutex::new(HashMap::new()));
        let a = Mesh::node("a", &inboxes);
        let b = Mesh::node("b", &inboxes);
        let methods: jsonrpsee::Methods =
            rpc_module(rpc_core::Server::new(rt.clone())).module.into();
        tokio::spawn(agent::rpc_forward::serve(rt.clone(), b, methods));

        // Before the plugin publishes its context the peer says so.
        let err = ask(&a, "net_status", serde_json::json!({}))
            .await
            .unwrap_err()
            .unwrap_err();
        assert!(err.message().contains("not running"), "{err:?}");

        rt.extension(Published::default)
            .0
            .set(Arc::new(NetmonCtx::offline(dir.path().to_path_buf())))
            .unwrap();
        let out = ask(&a, "net_status", serde_json::json!({"engine": "c"}))
            .await
            .unwrap();
        let v = out.structured.unwrap();
        if cfg!(target_os = "ios") {
            assert_eq!(v["reason"], "not available on iOS");
        } else {
            assert_eq!(v["available"], true, "{v}");
            assert!(v["tiers"].is_array(), "{v}");
        }

        let err = ask(&a, "shell", serde_json::json!({}))
            .await
            .unwrap_err()
            .unwrap_err();
        assert!(err.message().contains("not a net_* tool"), "{err:?}");
        rt.shutdown.cancel();
    }
}
