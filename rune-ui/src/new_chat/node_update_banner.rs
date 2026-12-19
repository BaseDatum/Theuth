//! Port of `NodeUpdateBanner` from `crates/desktop/ui/src/components/link/NodeUpdateBanner.tsx`.

use rune::{Color, Cursor, Cx, El, LiveRegion, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::theme::tok;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeUpdateKind {
    Updating,
    Restarting,
    Rejoined,
    Failed,
    Timeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeUpdateStep {
    Downloading,
    Installing,
    Restarting,
    Rejoining,
}

impl NodeUpdateStep {
    const ALL: [Self; 4] = [
        Self::Downloading,
        Self::Installing,
        Self::Restarting,
        Self::Rejoining,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Downloading => "Downloading",
            Self::Installing => "Installing",
            Self::Restarting => "Restarting",
            Self::Rejoining => "Rejoining",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Downloading => 0,
            Self::Installing => 1,
            Self::Restarting => 2,
            Self::Rejoining => 3,
        }
    }
}

/// Active node-update banner state for the engine this window talks to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeUpdateBannerState {
    pub node_name: String,
    pub kind: NodeUpdateKind,
    pub step: Option<NodeUpdateStep>,
    pub version: Option<String>,
    pub note: Option<String>,
}

impl NodeUpdateBannerState {
    fn headline(&self) -> String {
        let name = if self.node_name.is_empty() {
            "this node"
        } else {
            self.node_name.as_str()
        };
        match self.kind {
            NodeUpdateKind::Updating | NodeUpdateKind::Restarting => {
                let stage = self
                    .step
                    .unwrap_or(NodeUpdateStep::Restarting)
                    .label()
                    .to_ascii_lowercase();
                format!("Updating {name} ({stage})… This device will reconnect automatically.")
            }
            NodeUpdateKind::Rejoined => match &self.version {
                Some(v) if !v.is_empty() => {
                    let vee = if v.starts_with('v') {
                        v.clone()
                    } else {
                        format!("v{v}")
                    };
                    format!("Updated {name} to {vee}.")
                }
                _ => format!("Updated {name}."),
            },
            NodeUpdateKind::Failed => match &self.note {
                Some(note) if !note.is_empty() => {
                    format!("The update of {name} did not finish. {note}")
                }
                _ => format!("The update of {name} did not finish."),
            },
            NodeUpdateKind::Timeout => match &self.note {
                Some(note) if !note.is_empty() => format!("No word from {name} yet. {note}"),
                _ => format!("No word from {name} yet."),
            },
        }
    }
}

fn stepper(step: NodeUpdateStep, active: bool, cx: &Cx<State>) -> El {
    let t = tok(cx);
    let current = step.index();
    let mut strip = row()
        .key("new-chat/node-update-stepper")
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(8.0)
        .mt(6.0);

    for s in NodeUpdateStep::ALL {
        let idx = s.index();
        let is_done = idx < current;
        let is_cur = idx == current;
        let dot_color = if is_done || (is_cur && active) {
            t.status_info_fg
        } else {
            t.fg_tertiary.alpha(0.45)
        };
        let label_color = if is_cur {
            t.foreground
        } else if is_done {
            t.fg_secondary
        } else {
            t.fg_tertiary
        };
        let weight = if is_cur { 500.0 } else { 400.0 };

        strip = strip.child(
            row()
                .key(format!("new-chat/node-update-step-{idx}"))
                .items_center()
                .gap(4.0)
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color).a11y_hidden())
                .child(
                    text(s.label())
                        .font(TextStyle::new(12.0, weight).lh(16.0))
                        .color(label_color),
                ),
        );
    }
    strip
}

/// Renders the node-update banner when the active engine is updating, restarting, rejoined,
/// failed, or timed out. Mirrors `NodeUpdateBanner.tsx`.
pub fn node_update_banner(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let u = s.new_chat.node_update.as_ref()?;
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let done = u.kind == NodeUpdateKind::Rejoined;
    let progress = matches!(u.kind, NodeUpdateKind::Updating | NodeUpdateKind::Restarting);

    let mut card = col()
        .key("new-chat/node-update-banner")
        .role("status")
        .live_region(LiveRegion::Polite)
        .w_full()
        .min_w(0.0)
        .radius(t.radius)
        .border(1.0, t.status_info_border.alpha(0.4))
        .fill(t.status_info_bg)
        .px(12.0)
        .py(8.0)
        .child(
            text(u.headline())
                .font(TextStyle::new(13.0, 400.0).lh(18.0))
                .color(t.foreground)
                .w_full()
                .wrap(),
        );

    if let Some(step) = u.step
        && !done
    {
        card = card.child(stepper(step, progress, cx));
    }

    if matches!(u.kind, NodeUpdateKind::Failed | NodeUpdateKind::Timeout) {
        let mut actions = row().mt(8.0).flex_wrap().items_center().gap(8.0);
        if u.kind == NodeUpdateKind::Timeout {
            actions = actions.child(
                el().key("new-chat/node-update-keep-waiting")
                    .role("button")
                    .label("Keep waiting")
                    .focusable(true)
                    .focus_on_press()
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .h(32.0)
                    .px(12.0)
                    .center()
                    .radius(t.radius - 2.0)
                    .fill(t.background)
                    .border(1.0, t.border)
                    .hover_fill(hover_bg)
                    .press_fill(t.accent)
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        if let Some(u) = &mut s.new_chat.node_update {
                            u.kind = NodeUpdateKind::Restarting;
                        }
                    })
                    .child(
                        text("Keep waiting")
                            .font(TextStyle::new(14.0, 500.0).lh(20.0))
                            .color(t.foreground),
                    ),
            );
        }
        actions = actions.child(
            el().key("new-chat/node-update-dismiss")
                .role("button")
                .label("Dismiss")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .h(32.0)
                .px(12.0)
                .center()
                .radius(t.radius - 2.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(hover_bg)
                .press_fill(t.accent)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.node_update = None;
                })
                .child(
                    text("Dismiss")
                        .font(TextStyle::new(14.0, 500.0).lh(20.0))
                        .color(t.foreground),
                ),
        );
        card = card.child(actions);
    }

    Some(
        col()
            .key("new-chat/node-update-wrap")
            .w_full()
            .max_w(768.0)
            .px(16.0)
            .py(4.0)
            .child(card),
    )
}
