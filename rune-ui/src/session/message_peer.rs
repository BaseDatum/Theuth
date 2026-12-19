//! Peer & guest messages (`MessagePeer`, `GuestMessage`, `PeerGroup`) with sender provenance & identity colours.
//! Lane: `session-peers-harness`. React source: `crates/desktop/ui/src/components/chat/{MessagePeer,PeerGroup,peer-identity}.*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::session::{CardCtx, Entry};

pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    todo!("session-peers-harness: render MessagePeer / GuestMessage with identity badge and files")
}
