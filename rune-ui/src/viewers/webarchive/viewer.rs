//! Web Archive viewer (Reader, Rendered HTML via crate::web, Screenshot, Links, Metadata, Raw).
//!
//! Owned by lane `viewer-webarchive`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _archive_id: &str,
    _snapshot_id: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane viewer-webarchive: WebArchiveViewer")
}
