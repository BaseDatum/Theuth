//! Session slice store, history pagination (`load_session`), freshness guards, and pinning.
//! Lane: `session-store`. React source: `crates/desktop/ui/src/store/sessions.ts`.

#![allow(dead_code, unused_variables)]

use crate::app::State;
use crate::session::SessionSlice;

pub fn ensure_loaded(s: &mut State, session_id: &str) {
    todo!("session-store: load initial page via LoadSession RPC if not yet loaded")
}

pub fn load_earlier(s: &mut State, session_id: &str) {
    todo!("session-store: fetch older page before first_seq with freshness guard")
}

pub fn slice_mut<'a>(s: &'a mut State, session_id: &str) -> &'a mut SessionSlice {
    s.session
        .slices
        .entry(session_id.to_owned())
        .or_insert_with(|| SessionSlice {
            id: session_id.to_owned(),
            ..SessionSlice::default()
        })
}

pub fn toggle_expanded(s: &mut State, session_id: &str, key: &str) {
    todo!("session-store: toggle collapsed/expanded state for row/card key")
}
