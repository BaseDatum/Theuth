//! Mesh server badge, partition banner, and live awareness peer indicator
//! (`components/notes/ServerChip.tsx` + `components/notes/machine.ts`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`.

use rune::{Cx, El, Side, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_px, text_xs, tok, weight};
use crate::ui::{TooltipOptions, tooltip_with};
use crate::wire::types::MeshStatus;

/// Returns `true` when this engine is paired in a multi-machine mesh.
pub fn in_mesh(mesh: Option<&MeshStatus>) -> bool {
    mesh.is_some_and(|m| !m.peers.is_empty())
}

/// Human-readable machine name for `engine_id` (`components/notes/machine.ts`).
pub fn machine_name(mesh: Option<&MeshStatus>, engine_id: &str) -> String {
    if let Some(m) = mesh {
        if m.self_id == engine_id {
            if !m.self_name.trim().is_empty() {
                return m.self_name.clone();
            }
            return "this machine".to_owned();
        }
        if let Some(peer) = m.peers.iter().find(|p| p.id == engine_id) {
            if !peer.name.trim().is_empty() {
                return peer.name.clone();
            }
        }
    }
    let short: String = engine_id.chars().take(8).collect();
    if short.is_empty() {
        "remote".to_owned()
    } else {
        short
    }
}

/// Resolved server placement state for a note in a mesh (`ServerChip.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerView {
    /// Standalone engine or no server metadata to show.
    Hidden,
    /// Served by its home engine (normal steady state in a mesh).
    Home {
        name: String,
        is_self: bool,
        tooltip: String,
    },
    /// Temporarily served by another engine while home is away/offline.
    Failover {
        server_name: String,
        home_name: String,
        tooltip: String,
    },
    /// Partition: two engines are simultaneously serving the document.
    Dual {
        server_name: String,
        dual_name: String,
        tooltip: String,
    },
}

/// Compute the mesh `ServerView` for `doc_id`.
pub fn resolve_server_view(s: &State, doc_id: &str) -> ServerView {
    let mesh = s.pickers.mesh.as_ref();
    if !in_mesh(mesh) {
        return ServerView::Hidden;
    }
    let Some(ui) = s.viewers.notes.by_id.get(doc_id) else {
        return ServerView::Hidden;
    };
    let Some(server_id) = ui.server_engine.as_deref().filter(|id| !id.is_empty()) else {
        return ServerView::Hidden;
    };

    let server_name = machine_name(mesh, server_id);
    let is_self = mesh.is_some_and(|m| m.self_id == server_id);

    if let Some(dual_id) = ui.dual_engine.as_deref().filter(|id| !id.is_empty()) {
        let dual_name = machine_name(mesh, dual_id);
        let tooltip = format!(
            "Network partition: {server_name} and {dual_name} are both serving this note. Edits will merge automatically when reconnected."
        );
        return ServerView::Dual {
            server_name,
            dual_name,
            tooltip,
        };
    }

    if let Some(home_id) = ui.home_engine.as_deref().filter(|id| !id.is_empty())
        && home_id != server_id
    {
        let home_name = machine_name(mesh, home_id);
        let tooltip = format!(
            "Served by {server_name} while home machine {home_name} is away. Edits sync back automatically."
        );
        return ServerView::Failover {
            server_name,
            home_name,
            tooltip,
        };
    }

    let tooltip = if is_self {
        format!("Stored and served on this machine ({server_name})")
    } else {
        format!("Served by {server_name}")
    };
    ServerView::Home {
        name: server_name,
        is_self,
        tooltip,
    }
}

/// Frozen seam (`CONTRACT.md`): renders the server location chip (in a mesh) and any active
/// remote collaborator/agent awareness indicator for `doc_id`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let server = resolve_server_view(s, doc_id);

    let peers: Vec<(String, String)> = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| {
            ch.awareness
                .peers
                .values()
                .map(|p| {
                    let name = if p.name.trim().is_empty() {
                        "Peer".to_owned()
                    } else {
                        p.name.clone()
                    };
                    let color = p.color.clone().unwrap_or_default();
                    (name, color)
                })
                .collect()
        })
        .unwrap_or_default();

    let mut chips: Vec<El> = Vec::new();

    match server {
        ServerView::Hidden => {}
        ServerView::Home {
            name,
            is_self,
            tooltip,
        } => {
            let icon = if is_self {
                icons::laptop(12.0, t.fg_tertiary)
            } else {
                icons::server(12.0, t.fg_tertiary)
            };
            let pill = row()
                .key(format!("notes/{doc_id}/server-chip"))
                .items_center()
                .gap(4.0)
                .h(22.0)
                .px(7.0)
                .radius(radius::FULL)
                .fill(t.muted.alpha(0.55))
                .border(1.0, t.border_subtle)
                .child(icon)
                .child(
                    text(name)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                );
            chips.push(tooltip_with(
                pill,
                tooltip,
                TooltipOptions::default().side(Side::Bottom),
            ));
        }
        ServerView::Failover {
            server_name,
            tooltip,
            ..
        } => {
            let pill = row()
                .key(format!("notes/{doc_id}/server-chip"))
                .items_center()
                .gap(4.0)
                .h(22.0)
                .px(7.0)
                .radius(radius::FULL)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.45))
                .child(icons::server(12.0, t.status_warning_fg))
                .child(
                    text(server_name)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_warning_fg),
                );
            chips.push(tooltip_with(
                pill,
                tooltip,
                TooltipOptions::default().side(Side::Bottom),
            ));
        }
        ServerView::Dual {
            server_name,
            dual_name,
            tooltip,
        } => {
            let pill = row()
                .key(format!("notes/{doc_id}/server-chip"))
                .items_center()
                .gap(4.0)
                .h(22.0)
                .px(7.0)
                .radius(radius::FULL)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.5))
                .child(icons::alert_circle(12.0, t.status_danger_fg))
                .child(
                    text(format!("{server_name} / {dual_name}"))
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                );
            chips.push(tooltip_with(
                pill,
                tooltip,
                TooltipOptions::default().side(Side::Bottom),
            ));
        }
    }

    if !peers.is_empty() {
        let names_list: String = peers
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let label = if peers.len() == 1 {
            peers[0].0.clone()
        } else {
            format!("{} active", peers.len())
        };
        let tip = format!("Connected now: {names_list}");

        let mut dots = row().items_center().gap(3.0);
        for (idx, (_, _hex)) in peers.iter().take(3).enumerate() {
            let dot_color = match idx % 4 {
                0 => t.status_success_fg,
                1 => t.fg_accent,
                2 => t.chart_3,
                _ => t.chart_5,
            };
            dots = dots.child(
                el().key(format!("notes/{doc_id}/peer-dot/{idx}"))
                    .w(6.0)
                    .h(6.0)
                    .radius(radius::FULL)
                    .fill(dot_color),
            );
        }

        let peer_pill = row()
            .key(format!("notes/{doc_id}/peers-chip"))
            .items_center()
            .gap(5.0)
            .h(22.0)
            .px(7.0)
            .radius(radius::FULL)
            .fill(t.status_success_bg)
            .border(1.0, t.status_success_border.alpha(0.4))
            .child(dots)
            .child(
                text(label)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.status_success_fg),
            );
        chips.push(tooltip_with(
            peer_pill,
            tip,
            TooltipOptions::default().side(Side::Bottom),
        ));
    }

    if chips.is_empty() {
        return el().key(format!("notes/{doc_id}/server-chip-empty"));
    }

    let mut strip = row()
        .key(format!("notes/{doc_id}/server-strip"))
        .items_center()
        .gap(6.0);
    for c in chips {
        strip = strip.child(c);
    }
    strip
}

/// Optional warning banner mounted under the note header during mesh failover or partition
/// (`ServerChip.tsx:ServerBanner`).
pub fn view_banner(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let t = tok(cx);
    match resolve_server_view(s, doc_id) {
        ServerView::Hidden | ServerView::Home { .. } => None,
        ServerView::Failover {
            server_name,
            home_name,
            ..
        } => Some(
            row()
                .key(format!("notes/{doc_id}/server-banner"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(16.0)
                .py(6.0)
                .fill(t.status_warning_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_warning_border.alpha(0.35))
                .child(icons::server(13.0, t.status_warning_fg))
                .child(
                    text(format!(
                        "Served by {server_name} while {home_name} is away — changes will sync back automatically."
                    ))
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_warning_fg)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
                ),
        ),
        ServerView::Dual {
            server_name,
            dual_name,
            ..
        } => Some(
            row()
                .key(format!("notes/{doc_id}/server-banner"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(16.0)
                .py(6.0)
                .fill(t.status_danger_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border.alpha(0.4))
                .child(icons::alert_circle(13.0, t.status_danger_fg))
                .child(
                    text(format!(
                        "Split mesh: both {server_name} and {dual_name} are serving this note. Changes will merge when connectivity returns."
                    ))
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
                ),
        ),
    }
}
