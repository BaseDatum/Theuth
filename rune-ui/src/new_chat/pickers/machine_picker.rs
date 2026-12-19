//! New-chat machine/node picker and target folder picker (`MachineBar` + `NewChatOnMenu`).
//!
//! Direct port of `MachineRow`, `CLASS`, `machineRows`, `syncingTargetNote`, `vanishedTarget`,
//! `pickMachine`, `MachineBar`, and `NewChatOnMenu` in
//! `crates/desktop/ui/src/components/chat/NewChatPane.tsx` (lines 715–788, 1009–1148, 1291–1320).

use std::collections::BTreeMap;

use rune::{Cx, El, LoopSpec, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::browse_dialog::browse_dialog;
use crate::new_chat::pickers::defaults::{
    BOOTSTRAPPING_HINT, age, bootstrapping_label, is_peer_bootstrapping, peer_sync_by_id, tilde,
};
use crate::new_chat::pickers::icon_picker_menu::{
    IconPickerMenuProps, icon_picker_menu, picker_item, picker_label, picker_separator,
};
use crate::theme;
use crate::ui;
use crate::wire::types::{EngineClass, MeshStatus, PeerPath, PeerSync};

pub const NODE_MENU_KEY: &str = "new-chat/machine-picker";
pub const FOLDER_MENU_KEY: &str = "new-chat/folder-picker";

/// One machine a new chat can start on; `id: None` is this machine (the default) (`MachineRow`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineRow {
    pub id: Option<String>,
    pub name: String,
    pub detail: String,
    pub status: String,
    pub online: bool,
    pub syncing: bool,
    pub repos: Vec<String>,
}

/// Machine class display words (`CLASS` in `NewChatPane.tsx`).
pub const CLASS: [(EngineClass, &str); 5] = [
    (EngineClass::Laptop, "laptop"),
    (EngineClass::Desktop, "desktop"),
    (EngineClass::Server, "server"),
    (EngineClass::Container, "container"),
    (EngineClass::Vm, "VM"),
];

pub fn class_word(class: EngineClass) -> &'static str {
    match class {
        EngineClass::Laptop => "laptop",
        EngineClass::Desktop => "desktop",
        EngineClass::Server => "server",
        EngineClass::Container => "container",
        EngineClass::Vm => "VM",
    }
}

/// Build machine picker rows: this machine first, then every paired engine (`machineRows`).
///
/// No peers, no rows: a lone engine shows no picker. Offline peers cannot be picked; a peer
/// still applying its bootstrap snapshot is marked `syncing: true` and `online: false`.
pub fn machine_rows(
    mesh: Option<&MeshStatus>,
    now_ms: u64,
    peer_sync: &BTreeMap<&str, &PeerSync>,
) -> Vec<MachineRow> {
    let Some(mesh) = mesh else {
        return Vec::new();
    };
    if !mesh.peers.iter().any(|p| p.id != mesh.self_id) {
        return Vec::new();
    }

    let facts = |id: &str| -> (String, Vec<String>) {
        match mesh.stats.iter().find(|x| x.id == id) {
            Some(st) => {
                let mut parts = Vec::with_capacity(2);
                if !st.os_name.is_empty() {
                    parts.push(st.os_name.as_str());
                }
                let cls = class_word(st.class);
                if !cls.is_empty() {
                    parts.push(cls);
                }
                (parts.join(" · "), st.repos.clone())
            }
            None => (String::new(), Vec::new()),
        }
    };

    let mut rows = Vec::with_capacity(mesh.peers.len() + 1);
    let (self_detail, self_repos) = facts(&mesh.self_id);
    rows.push(MachineRow {
        id: None,
        name: if mesh.self_name.is_empty() {
            "This machine".to_string()
        } else {
            mesh.self_name.clone()
        },
        detail: self_detail,
        status: "this machine".to_string(),
        online: true,
        syncing: false,
        repos: self_repos,
    });

    for p in mesh.peers.iter().filter(|p| p.id != mesh.self_id) {
        let sync = if p.reachable {
            peer_sync.get(p.id.as_str()).copied()
        } else {
            None
        };
        let syncing = is_peer_bootstrapping(sync);
        let status = if syncing {
            bootstrapping_label(sync).to_string()
        } else if !p.reachable {
            if p.last_seen_ms > 0 {
                format!("offline {}", age(p.last_seen_ms, now_ms))
            } else {
                "offline".to_string()
            }
        } else {
            match p.path {
                PeerPath::Relay => "via relay".to_string(),
                PeerPath::Lan => "LAN".to_string(),
                PeerPath::Offline => String::new(),
            }
        };
        let (detail, repos) = facts(&p.id);
        let fallback_name = p.id.chars().take(8).collect::<String>();
        rows.push(MachineRow {
            id: Some(p.id.clone()),
            name: if p.name.is_empty() {
                fallback_name
            } else {
                p.name.clone()
            },
            detail,
            status,
            online: if syncing { false } else { p.reachable },
            syncing,
            repos,
        });
    }

    rows
}

/// Inline waiting note when the draft's target machine is still applying its initial mesh snapshot
/// (`syncingTargetNote` in `NewChatPane.tsx`).
pub fn syncing_target_note(
    rows: &[MachineRow],
    engine: Option<&str>,
    priv_on: bool,
) -> Option<String> {
    if priv_on {
        return None;
    }
    let engine = engine?;
    let target = rows
        .iter()
        .find(|r| r.id.as_deref() == Some(engine) && r.syncing)?;
    Some(format!(
        "Waiting for {} to finish syncing mesh history…",
        target.name
    ))
}

/// Whether the draft's target machine is no longer in the (loaded) mesh roster (`vanishedTarget`).
pub fn vanished_target(rows: &[MachineRow], loaded: bool, engine: Option<&str>) -> bool {
    let Some(engine) = engine else {
        return false;
    };
    loaded && !rows.iter().any(|r| r.id.as_deref() == Some(engine))
}

/// Pick the new chat's target machine (`pickMachine` in `NewChatPane.tsx`).
///
/// Changing machine clears harness, profiles, and folder (`cwd`), and refreshes ACP harnesses
/// for the newly selected engine.
pub fn pick_machine(s: &mut State, engine: Option<String>) {
    let changed = s.pickers.engine != engine;
    if changed {
        s.pickers.harness = None;
        s.pickers.profiles.clear();
        s.pickers.stacked_measure.clear();
        s.meta.draft_pick = Default::default();
    }
    s.pickers.engine = engine.clone();
    s.pickers.cwd = None;
    s.meta
        .sync_draft_target(s.pickers.normalized_harness(), engine.clone(), s.pickers.effective_private());
    if changed {
        crate::composer_meta::fetch_for_engine(s, engine.clone());
    }
    crate::new_chat::pickers::refresh_acp_for_engine(s, engine);
}

/// Cross-lane entry point placed by `crate::new_chat` inside the new-chat options row.
///
/// Renders `Node [machine ▾]` and `Folder [cwd ▾]` (plus `BrowseDialog` when open).
/// Returns a hidden placeholder when this engine has no paired mesh peers.
pub fn machine_picker(s: &State, cx: &mut Cx<State>) -> El {
    let t = theme::tok(cx);
    let by_peer = peer_sync_by_id(&s.pickers.peer_sync);
    let rows = machine_rows(s.pickers.mesh.as_ref(), s.pickers.now_ms, &by_peer);
    let chosen = rows
        .iter()
        .find(|r| r.id == s.pickers.engine)
        .or_else(|| rows.first());

    let Some(chosen) = chosen else {
        return el().hidden(true);
    };

    let priv_on = s.pickers.effective_private();
    let cwd = s.pickers.cwd.as_deref();

    let node_tooltip = if priv_on {
        format!("Node: {} — A private chat runs on this machine", chosen.name)
    } else if chosen.syncing {
        format!("Node: {} — {BOOTSTRAPPING_HINT}", chosen.name)
    } else {
        format!("Node: {}", chosen.name)
    };

    let node_active = chosen.id.is_some();
    let node_open = s.ui.is_open(NODE_MENU_KEY);
    let node_icon_color = if node_active || node_open {
        t.foreground
    } else {
        t.fg_secondary
    };

    let mut node_trigger = row()
        .items_center()
        .gap(4.0)
        .child(icons::box_icon(16.0, node_icon_color).group_color(t.foreground));
    if chosen.syncing {
        node_trigger = node_trigger.child(
            icons::loader_2(12.0, t.status_warning_fg)
                .looping(LoopSpec::rotation(1.0).essential(true)),
        );
    }

    let mut node_items = Vec::with_capacity(rows.len() + 1);
    node_items.push(picker_label(cx, "Node"));

    for r in &rows {
        let row_id = r.id.clone();
        let is_chosen = r.id == chosen.id;

        let leading = if r.syncing {
            el().mt(4.0).child(
                icons::loader_2(12.0, t.status_warning_fg)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
            )
        } else if r.online {
            el().a11y_hidden()
                .mt(6.0)
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.status_success_fg)
        } else {
            el().a11y_hidden()
                .mt(6.0)
                .size(6.0, 6.0)
                .radius(3.0)
                .border(1.0, t.fg_tertiary)
        };

        let mut text_col = col().grow(1.0).min_w(0.0).child(
            text(r.name.clone())
                .font(TextStyle::new(14.0, 500.0).lh(20.0))
                .color(t.popover_foreground)
                .truncate(),
        );
        if !r.detail.is_empty() {
            text_col = text_col.child(
                text(r.detail.clone())
                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                    .color(t.fg_secondary)
                    .truncate(),
            );
        }

        let status_color = if r.syncing {
            t.status_warning_fg
        } else {
            t.fg_tertiary
        };
        let mut status_badge = row().items_center().gap(4.0);
        if !r.status.is_empty() {
            let mut label_el = text(r.status.clone())
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(status_color);
            if r.status == "via relay" {
                label_el = el()
                    .px(8.0)
                    .radius(999.0)
                    .border(1.0, t.border)
                    .child(label_el);
            }
            status_badge = status_badge.child(label_el);
        }
        if is_chosen {
            status_badge = status_badge.child(icons::check(14.0, status_color));
        }

        let item_key = format!(
            "new-chat/machine-picker/item/{}",
            r.id.as_deref().unwrap_or("self")
        );
        let mut item = picker_item(
            cx,
            item_key.clone(),
            NODE_MENU_KEY,
            !r.online,
            false,
            true,
            10.0,
            move |s: &mut State, _tx: &mut Tx| {
                pick_machine(s, row_id.clone());
            },
            vec![leading, text_col, status_badge],
        );

        if r.syncing {
            item = ui::tooltip(item, BOOTSTRAPPING_HINT);
        }

        node_items.push(item);
    }

    let node_menu = icon_picker_menu(
        s,
        cx,
        IconPickerMenuProps {
            key: NODE_MENU_KEY,
            aria_label: format!("Node: {}", chosen.name),
            tooltip: node_tooltip,
            active: node_active,
            disabled: priv_on,
            // `w-[min(21rem,calc(100vw-2rem))]` -> 336px
            content_width: 336.0,
            content_padding: 4.0,
            trigger: node_trigger,
            header: None,
            footer: None,
            items: node_items,
        },
    );

    // Folder menu (`Folder on <chosen.name>`)
    let folder_label = match cwd {
        Some(path) => format!("Folder: {}", tilde(path)),
        None => "Folder: default folder".to_string(),
    };
    let folder_active = cwd.is_some();
    let folder_open = s.ui.is_open(FOLDER_MENU_KEY);
    let folder_icon_color = if folder_active || folder_open {
        t.foreground
    } else {
        t.fg_secondary
    };
    let custom_cwd = cwd.filter(|c| !chosen.repos.iter().any(|r| r == c));

    let mut folder_items = Vec::with_capacity(chosen.repos.len() + 5);
    folder_items.push(picker_label(cx, &format!("Folder on {}", chosen.name)));

    // Default folder
    let mut def_children = vec![
        text("Default folder")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(t.popover_foreground)
            .grow(1.0)
            .min_w(0.0),
    ];
    if cwd.is_none() {
        def_children.push(icons::check(14.0, t.popover_foreground));
    }
    folder_items.push(picker_item(
        cx,
        "new-chat/folder-picker/default",
        FOLDER_MENU_KEY,
        false,
        false,
        false,
        8.0,
        |s: &mut State, _tx: &mut Tx| {
            s.pickers.cwd = None;
        },
        def_children,
    ));

    // Custom cwd if outside `chosen.repos`
    if let Some(custom) = custom_cwd {
        let custom_owned = custom.to_string();
        folder_items.push(picker_item(
            cx,
            "new-chat/folder-picker/custom",
            FOLDER_MENU_KEY,
            false,
            false,
            false,
            8.0,
            move |s: &mut State, _tx: &mut Tx| {
                s.pickers.cwd = Some(custom_owned.clone());
            },
            vec![
                icons::folder(16.0, t.fg_secondary),
                text(tilde(custom))
                    .font(TextStyle::new(13.0, 400.0).mono().lh(18.0))
                    .color(t.popover_foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
                icons::check(14.0, t.popover_foreground),
            ],
        ));
    }

    // Known repo paths on the target machine
    for repo in &chosen.repos {
        let repo_owned = repo.clone();
        let is_selected = cwd == Some(repo.as_str());
        let mut children = vec![
            icons::folder(16.0, t.fg_secondary),
            text(tilde(repo))
                .font(TextStyle::new(13.0, 400.0).mono().lh(18.0))
                .color(t.popover_foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        ];
        if is_selected {
            children.push(icons::check(14.0, t.popover_foreground));
        }
        folder_items.push(picker_item(
            cx,
            format!("new-chat/folder-picker/repo/{repo}"),
            FOLDER_MENU_KEY,
            false,
            false,
            false,
            8.0,
            move |s: &mut State, _tx: &mut Tx| {
                s.pickers.cwd = Some(repo_owned.clone());
            },
            children,
        ));
    }

    folder_items.push(picker_separator(cx));

    let chosen_id_for_browse = chosen.id.clone();
    folder_items.push(picker_item(
        cx,
        "new-chat/folder-picker/browse",
        FOLDER_MENU_KEY,
        false,
        false,
        false,
        8.0,
        move |s: &mut State, _tx: &mut Tx| {
            s.pickers.open_browse_dialog();
            crate::new_chat::pickers::request_path_complete(s, chosen_id_for_browse.clone());
        },
        vec![
            text(format!("Browse {}…", chosen.name))
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_secondary),
        ],
    ));

    let folder_menu = icon_picker_menu(
        s,
        cx,
        IconPickerMenuProps {
            key: FOLDER_MENU_KEY,
            aria_label: folder_label.clone(),
            tooltip: folder_label,
            active: folder_active,
            disabled: false,
            content_width: 336.0,
            content_padding: 4.0,
            trigger: icons::folder(16.0, folder_icon_color).group_color(t.foreground),
            header: None,
            footer: None,
            items: folder_items,
        },
    );

    let mut bar = row()
        .key("new-chat/machine-bar")
        .items_center()
        .gap(4.0)
        .child(node_menu)
        .child(folder_menu);

    if s.pickers.browse_open {
        bar = bar.child(browse_dialog(s, cx, chosen));
    }

    bar
}
