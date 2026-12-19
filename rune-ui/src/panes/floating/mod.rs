//! Port of `crates/desktop/ui/src/components/chat/floating/*` (1 Rust file per React file).
//! Owned by lane `panes-adapter-tiles`.

pub mod floating_composer_dock;
pub mod open_session;
pub mod reply_bubble;
pub mod session_chip;
pub mod use_close_on_canvas;
pub mod use_turn_reply;

pub use floating_composer_dock::view as view_dock;
pub use open_session::open_floating_session_in_pane;
pub use use_close_on_canvas::close_on_canvas_press;
pub use use_turn_reply::sync_turn_reply;
