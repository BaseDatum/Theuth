//! Port of `Unavailable` from `crates/desktop/ui/src/rpc/capabilities.tsx`.

use rune::{Align, Cx, El, TextStyle, col, text};

use crate::app::State;
use crate::theme::tok;

/// Centered status message shown in place of a feature when the connected engine lacks support.
/// Mirrors `<div role="status" className="m-auto p-6 text-sm text-fg-tertiary">…</div>`.
pub fn unavailable(cx: &Cx<State>) -> El {
    let t = tok(cx);
    col()
        .key("new-chat/unavailable")
        .role("status")
        .w_full()
        .max_w(768.0)
        .center()
        .padding(24.0)
        .child(
            text("Unavailable on this engine. Connect to an engine that supports this feature.")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_tertiary)
                .align(Align::Center)
                .w_full()
                .wrap(),
        )
}
