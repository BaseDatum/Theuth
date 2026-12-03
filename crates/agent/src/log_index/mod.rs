//! Design 232: the log index — `log.sqlite`, a derived, local, rebuildable index of
//! sessions.sqlite `messages` (see docs/design/232-log-mode-contract.md). Lane A.

pub mod config;
pub mod extract;
pub mod guard;
pub mod markers;
pub mod read;
pub mod schema;
pub mod search;
pub mod writer;
