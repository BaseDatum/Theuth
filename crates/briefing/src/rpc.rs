//! `briefing_*` RPCs (contract §4): owner-only, each one actor message.

use crate as briefing;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use kameo::actor::ActorRef;
use rpc_core::{NOT_RUNNING, Server, lookup, send};

#[rpc_core_macros::rpc_descriptors(owner = "briefing", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait BriefingApi {
    /// Start a spoken briefing of the attention queue (248 §5), or resume a paused one younger
    /// than `briefing.resume_ms` when `resume` (default). Replies with what to say first.
    #[method(name = "briefing_start")]
    async fn briefing_start(
        &self,
        start: briefing::BriefingStart,
    ) -> RpcResult<briefing::BriefingStep>;
    /// What to say next (the current item, the boundary, or the recap).
    #[method(name = "briefing_next")]
    async fn briefing_next(&self, id: briefing::BriefingId) -> RpcResult<briefing::BriefingStep>;
    /// The owner's answer to the current item (or `answer.item`): mapped, maybe acted on.
    #[method(name = "briefing_answer")]
    async fn briefing_answer(
        &self,
        answer: briefing::BriefingAnswer,
    ) -> RpcResult<briefing::BriefingStep>;
    /// Revert the held action (within `briefing.undo_ms`).
    #[method(name = "briefing_undo")]
    async fn briefing_undo(&self, id: briefing::BriefingId) -> RpcResult<briefing::BriefingStep>;
    /// Pause; the cursor is kept for `briefing.resume_ms`.
    #[method(name = "briefing_stop")]
    async fn briefing_stop(&self, id: briefing::BriefingId) -> RpcResult<briefing::BriefingState>;
    /// One briefing, or the newest running / paused one when `id` is null.
    #[method(name = "briefing_state")]
    async fn briefing_state(
        &self,
        id: Option<briefing::BriefingId>,
    ) -> RpcResult<Option<briefing::BriefingState>>;
    /// The client finished playing utterance `seq` (echo guard, undo clock).
    #[method(name = "briefing_heard")]
    async fn briefing_heard(&self, id: briefing::BriefingId, seq: u32) -> RpcResult<()>;
    /// Every scripted sentence of a briefing with its refs, model and validator verdict.
    #[method(name = "briefing_log")]
    async fn briefing_log(
        &self,
        id: briefing::BriefingId,
    ) -> RpcResult<Vec<briefing::BriefingLogRow>>;
}

fn actor() -> RpcResult<ActorRef<briefing::Briefing>> {
    lookup::<briefing::Briefing>(briefing::BRIEFING_ACTOR).map_err(|e| match e.code() {
        NOT_RUNNING => ErrorObjectOwned::owned(NOT_RUNNING, "briefing is disabled", None::<()>),
        _ => e,
    })
}

#[async_trait]
impl BriefingApiServer for Server {
    async fn briefing_start(
        &self,
        start: briefing::BriefingStart,
    ) -> RpcResult<briefing::BriefingStep> {
        send(&actor()?, briefing::Start(start)).await
    }

    async fn briefing_next(&self, id: briefing::BriefingId) -> RpcResult<briefing::BriefingStep> {
        send(&actor()?, briefing::Next { id }).await
    }

    async fn briefing_answer(
        &self,
        answer: briefing::BriefingAnswer,
    ) -> RpcResult<briefing::BriefingStep> {
        send(&actor()?, briefing::Answer(answer)).await
    }

    async fn briefing_undo(&self, id: briefing::BriefingId) -> RpcResult<briefing::BriefingStep> {
        send(&actor()?, briefing::Undo { id }).await
    }

    async fn briefing_stop(&self, id: briefing::BriefingId) -> RpcResult<briefing::BriefingState> {
        send(&actor()?, briefing::Stop { id }).await
    }

    async fn briefing_state(
        &self,
        id: Option<briefing::BriefingId>,
    ) -> RpcResult<Option<briefing::BriefingState>> {
        send(&actor()?, briefing::State { id }).await
    }

    async fn briefing_heard(&self, id: briefing::BriefingId, seq: u32) -> RpcResult<()> {
        send(&actor()?, briefing::Heard { id, seq }).await
    }

    async fn briefing_log(
        &self,
        id: briefing::BriefingId,
    ) -> RpcResult<Vec<briefing::BriefingLogRow>> {
        send(&actor()?, briefing::Log { id }).await
    }
}

/// Build this domain's RPC module.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(BriefingApiServer::into_rpc(server), rpc_descriptors())
        .expect("briefing RPC descriptors")
}
