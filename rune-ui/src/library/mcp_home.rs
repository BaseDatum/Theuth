//! Pure MCP home-machine resolution & row action helpers (`components/library/mcp-home.ts`).
//!
//! Computes an MCP server's home machine display name, chip label, local state text,
//! and available home-control actions (`Run everywhere`, `Only on <home>`, `Move home here`,
//! `Turn on here`, `Turn off here`) without issuing RPCs.
//!
//! Owned by lane `library-tools`.

use crate::wire::types::{McpHomeAction, McpServer, McpState, MeshStatus};

/// Fallback display label for a paired peer whose name has not been reported yet
/// (`components/tasks/home.ts#UNNAMED_MACHINE`).
pub const UNNAMED_MACHINE: &str = "another machine";

/// One home-machine action button rendered on an MCP server row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeActionItem {
    pub action: McpHomeAction,
    pub label: String,
    pub pressed: bool,
}

/// Convert `s.pickers.mesh` into the `(engine_id, display_name, is_here)` tuple list expected by
/// [`home_chip`], [`state_text`], and [`home_actions`], mirroring `components/tasks/home.ts#engines`.
///
/// Returns `None` while the mesh query has not yet answered (`!mesh_loaded`), so callers suppress
/// home chips and actions rather than flickering `"on this machine"` before the real name arrives.
pub fn engines_from_mesh(
    mesh: Option<&MeshStatus>,
    mesh_loaded: bool,
) -> Option<Vec<(String, String, bool)>> {
    if !mesh_loaded && mesh.is_none() {
        return None;
    }
    let Some(mesh) = mesh else {
        return Some(Vec::new());
    };
    let mut out = Vec::with_capacity(1 + mesh.peers.len());
    out.push((mesh.self_id.clone(), mesh.self_name.clone(), true));
    for peer in &mesh.peers {
        if peer.id == mesh.self_id {
            continue;
        }
        let name = if peer.name.is_empty() {
            UNNAMED_MACHINE.to_owned()
        } else {
            peer.name.clone()
        };
        out.push((peer.id.clone(), name, false));
    }
    Some(out)
}

/// The home's display name: the mesh's current name, else the stamped `home_name`,
/// or `None` while no machine has claimed the server.
pub fn home_name(server: &McpServer, engines: &[(String, String, bool)]) -> Option<String> {
    if server.home_here {
        return Some(
            engines
                .iter()
                .find(|(_, _, here)| *here)
                .map(|(_, name, _)| name.clone())
                .unwrap_or_else(|| "this machine".to_owned()),
        );
    }
    let home_id = server.home.as_deref().filter(|id| !id.is_empty())?;
    if let Some((_, name, _)) = engines.iter().find(|(id, _, _)| id == home_id) {
        return Some(name.clone());
    }
    if let Some(stamped) = server.home_name.as_deref().filter(|n| !n.is_empty()) {
        return Some(stamped.to_owned());
    }
    Some(UNNAMED_MACHINE.to_owned())
}

/// The row's chip: `on <machine>`, or `"home not claimed yet"`.
pub fn home_chip(server: &McpServer, engines: &[(String, String, bool)]) -> String {
    match home_name(server, engines) {
        Some(name) => format!("on {name}"),
        None => "home not claimed yet".to_owned(),
    }
}

/// The server's state on this machine, in words.
pub fn state_text(server: &McpServer, engines: &[(String, String, bool)]) -> String {
    match server.state {
        McpState::Running => "running".to_owned(),
        McpState::Connecting => "starting…".to_owned(),
        McpState::Elsewhere => {
            let home = home_name(server, engines).unwrap_or_else(|| "not claimed yet".to_owned());
            format!("not running here (home is {home})")
        }
        McpState::OffHere => "turned off here".to_owned(),
        McpState::Off => "off".to_owned(),
        McpState::UnavailableHere => "not installed here".to_owned(),
        McpState::Error => "error".to_owned(),
    }
}

/// Compute the home-control buttons a server row offers on this machine:
/// - Alone in the mesh (`engines.len() <= 1`): only `Move home here`, and only when the server
///   is homed on a machine the mesh does not know (unpaired or reset identity).
/// - Multi-engine mesh: `Run everywhere` toggle (pressed when `everywhere`), `Only on <home>`
///   when `everywhere`, `Move home here` when `!home_here`, and `Turn on here` / `Turn off here`
///   based on local `state`.
pub fn home_actions(server: &McpServer, engines: &[(String, String, bool)]) -> Vec<HomeActionItem> {
    let home = home_name(server, engines);
    let move_here = HomeActionItem {
        action: McpHomeAction::MoveHere,
        label: "Move home here".to_owned(),
        pressed: false,
    };

    if engines.len() <= 1 {
        let known_home = server
            .home
            .as_deref()
            .is_some_and(|h| engines.iter().any(|(id, _, _)| id == h));
        return if !server.home_here && !known_home {
            vec![move_here]
        } else {
            Vec::new()
        };
    }

    let mut out = vec![HomeActionItem {
        action: if server.everywhere {
            McpHomeAction::OnlyHome
        } else {
            McpHomeAction::RunEverywhere
        },
        label: "Run everywhere".to_owned(),
        pressed: server.everywhere,
    }];

    if server.everywhere {
        out.push(HomeActionItem {
            action: McpHomeAction::OnlyHome,
            label: match &home {
                Some(h) => format!("Only on {h}"),
                None => "Only at home".to_owned(),
            },
            pressed: false,
        });
    }

    if !server.home_here {
        out.push(move_here);
    }

    if server.state == McpState::OffHere {
        out.push(HomeActionItem {
            action: McpHomeAction::OnHere,
            label: "Turn on here".to_owned(),
            pressed: false,
        });
    } else if matches!(
        server.state,
        McpState::Running | McpState::Connecting | McpState::UnavailableHere | McpState::Error
    ) {
        out.push(HomeActionItem {
            action: McpHomeAction::OffHere,
            label: "Turn off here".to_owned(),
            pressed: false,
        });
    }

    out
}
