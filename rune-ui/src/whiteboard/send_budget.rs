//! Selection payload token & byte budget estimator for Whiteboard Send-to-Chat.
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Copy, Debug, Default)]
pub struct SendBudget {
    pub estimated_tokens: usize,
    pub max_tokens: usize,
    pub skipped_count: usize,
}
