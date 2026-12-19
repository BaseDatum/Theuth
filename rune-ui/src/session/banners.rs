//! Session banners: ResumeBanner, OrphansBanner, PauseAllBanner, OwnerOfflineCard, CommunicationNotice, FallbackNotice, AgentTileBanner, SharedBanner, PrivateStrip, UnreachableCard.
//! Lane: `session-header`. React source: `crates/desktop/ui/src/components/chat/{ResumeBanner,OrphansBanner,PauseAllBanner,OwnerOfflineCard,CommunicationNotice,FallbackNotice,AgentTileBanner}.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_stack(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("session-header: render active session banners stack above Transcript")
}
