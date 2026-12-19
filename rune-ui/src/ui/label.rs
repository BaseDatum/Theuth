//! Shadcn `Label` primitive ported from `crates/desktop/ui/src/components/ui/label.tsx`.
//!
//! # Public API
//!
//! - `pub struct LabelProps` (builder with `.key`, `.html_for`, `.disabled`)
//! - `pub fn label(cx: &Cx<State>, content: impl Into<String>) -> El`
//! - `pub fn label_for(cx: &Cx<State>, content: impl Into<String>, html_for: impl Into<String>) -> El`
//! - `pub fn label_with(cx: &Cx<State>, content: impl Into<String>, props: LabelProps) -> El`

use rune::{Cursor, Cx, El, Tx, row, text};

use crate::app::State;
use crate::theme::tok;
use crate::ui::text_sm_leading_none_medium;

/// Configuration for [`label_with`].
#[derive(Clone, Debug, Default)]
pub struct LabelProps {
    pub key: Option<String>,
    /// Key of the associated form control; pressing the label focuses it (HTML `<label for>`).
    pub html_for: Option<String>,
    /// Mirrors `group-data-[disabled=true]:opacity-50 peer-disabled:opacity-50`.
    pub disabled: bool,
}

impl LabelProps {
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn html_for(mut self, target_key: impl Into<String>) -> Self {
        self.html_for = Some(target_key.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Renders a shadcn `Label` (`flex items-center gap-2 text-sm leading-none font-medium select-none`).
pub fn label(cx: &Cx<State>, content: impl Into<String>) -> El {
    label_with(cx, content, LabelProps::default())
}

/// Renders a shadcn `Label` associated with the form control keyed `html_for`.
pub fn label_for(
    cx: &Cx<State>,
    content: impl Into<String>,
    html_for: impl Into<String>,
) -> El {
    label_with(cx, content, LabelProps::default().html_for(html_for))
}

/// Renders a shadcn `Label` with full [`LabelProps`].
pub fn label_with(cx: &Cx<State>, content: impl Into<String>, props: LabelProps) -> El {
    let t = tok(cx);
    let mut e = row()
        .items_center()
        .gap(8.0)
        .unselectable()
        .child(
            text(content.into())
                .font(text_sm_leading_none_medium())
                .color(t.foreground),
        );

    if let Some(key) = props.key {
        e = e.key(key);
    }

    if props.disabled {
        e = e.cursor(Cursor::NotAllowed).dim(0.5);
    } else if let Some(target) = props.html_for {
        e = e.on_background_press(move |_s: &mut State, tx: &mut Tx| {
            tx.focus(target.clone(), false);
        });
    }

    e
}
