//! Port of `crates/desktop/ui/src/components/chat/approvals-level.ts`, `approvalsOff` from
//! `crates/desktop/ui/src/lib/header.ts`, and `alwaysAskEntries`/`alwaysAskSummary`/
//! `alwaysAskWhere` from `crates/desktop/ui/src/lib/always-ask.ts`.

use std::collections::{BTreeSet, HashMap};

use crate::wire::types::{AlwaysAskState, ApprovalsState};

/// A session's approval level: its own pin (`On` / `Off`), or none (`Default`: inherit an
/// ancestor's pin, else the owner machine's `tools.approvals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalLevel {
    On,
    Off,
    Default,
}

impl ApprovalLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Default => "default",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalOption {
    pub value: ApprovalLevel,
    pub label: String,
    pub long: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalsChoice {
    pub value: Option<ApprovalLevel>,
    pub options: Vec<ApprovalOption>,
    pub disabled: bool,
    pub note: Option<String>,
}

/// The shield's state: a pending approval of this chat outranks the level; else off or on (asks).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShieldState {
    On,
    Off,
    Waiting,
}

impl ShieldState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Waiting => "waiting",
        }
    }
}

/// The shield's state: a pending approval of this chat outranks the level; else off or on (asks).
pub const fn shield_state(waiting: usize, off: bool) -> ShieldState {
    if waiting > 0 {
        ShieldState::Waiting
    } else if off {
        ShieldState::Off
    } else {
        ShieldState::On
    }
}

/// Whether approvals are off for the session (the composer's shield).
pub fn approvals_off(
    effective: Option<&ApprovalsState>,
    own: Option<&ApprovalsState>,
) -> bool {
    match effective {
        Some(e) => !e.session,
        None => own.is_some_and(|o| !o.global || !o.session),
    }
}

/// The levels to offer and the current one.
pub fn approvals_choice(
    owner: Option<&str>,
    offline: bool,
    approvals: Option<&ApprovalsState>,
    old_owner: bool,
) -> ApprovalsChoice {
    let off = offline && owner.is_some();
    let inherited = approvals.map(|a| {
        if a.pin.is_none() {
            a.session
        } else {
            a.global
        }
    });
    let machine = match inherited {
        Some(true) => " (on)",
        Some(false) => " (off)",
        None => "",
    };
    let owner_label = owner.unwrap_or("Machine");
    let def = format!("{owner_label} default{machine}");
    let value = approvals.map(|a| match a.pin {
        None => ApprovalLevel::Default,
        Some(true) => ApprovalLevel::On,
        Some(false) => ApprovalLevel::Off,
    });
    let note = if old_owner {
        owner.map(|o| format!("{o} needs an update"))
    } else {
        None
    };
    ApprovalsChoice {
        value,
        options: vec![
            ApprovalOption {
                value: ApprovalLevel::On,
                label: "On".to_owned(),
                long: "Ask before risky tools".to_owned(),
            },
            ApprovalOption {
                value: ApprovalLevel::Off,
                label: "Off".to_owned(),
                long: "Never ask (off)".to_owned(),
            },
            ApprovalOption {
                value: ApprovalLevel::Default,
                label: def.clone(),
                long: def,
            },
        ],
        disabled: off || approvals.is_none() || old_owner,
        note,
    }
}

/// Where an always-ask entry is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlwaysAskScope {
    EveryChat,
    ThisChat,
    ParentChat,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlwaysAskEntry {
    pub entry: String,
    pub scope: AlwaysAskScope,
}

/// Every entry that applies, once, with where it is set (harness-wide wins over the chat's own).
pub fn always_ask_entries(state: Option<&AlwaysAskState>) -> Vec<AlwaysAskEntry> {
    let Some(state) = state else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (list, scope) in [
        (&state.global, AlwaysAskScope::EveryChat),
        (&state.session, AlwaysAskScope::ThisChat),
        (&state.inherited, AlwaysAskScope::ParentChat),
    ] {
        for entry in list {
            if seen.insert(entry.clone()) {
                out.push(AlwaysAskEntry {
                    entry: entry.clone(),
                    scope,
                });
            }
        }
    }
    out
}

/// Where the entries are set, for a line under their summary:
/// `Set for every chat (Settings › Approvals), …`.
pub fn always_ask_where(entries: &[AlwaysAskEntry]) -> String {
    let mut seen = Vec::new();
    for e in entries {
        if !seen.contains(&e.scope) {
            seen.push(e.scope);
        }
    }
    let parts: Vec<&'static str> = seen
        .into_iter()
        .map(|s| match s {
            AlwaysAskScope::EveryChat => "every chat (Settings › Approvals)",
            AlwaysAskScope::ThisChat => "this chat (its Tools)",
            AlwaysAskScope::ParentChat => "a parent chat",
        })
        .collect();
    format!("Set for {}", parts.join(", "))
}

const DIRECTION_ORDER: [&str; 4] = ["read", "write", "send", "delete"];

fn backend_label(backend: &str) -> &str {
    match backend {
        "bw" | "bitwarden" => "Bitwarden",
        "aws" => "AWS",
        "1p" | "onepassword" => "1Password",
        other => other,
    }
}

/// Parse a `secret:<backend>:<conn>:<dir>` key if present.
fn parse_ask_key(entry: &str) -> Option<(&str, &str, &str)> {
    let rest = entry.strip_prefix("secret:")?;
    let mut parts = rest.splitn(3, ':');
    let backend = parts.next()?;
    let conn = parts.next()?;
    let dir = parts.next()?;
    if backend.is_empty() || conn.is_empty() || dir.is_empty() {
        return None;
    }
    Some((backend, conn, dir))
}

/// The entries as one readable line: `vw (Bitwarden): read, write, send, delete; secret_delete`.
pub fn always_ask_summary(entries: &[AlwaysAskEntry]) -> String {
    let mut dirs: HashMap<String, Vec<String>> = HashMap::new();
    let mut items: Vec<String> = Vec::new();
    for e in entries {
        if let Some((backend, conn, dir)) = parse_ask_key(&e.entry) {
            let label = format!("{conn} ({})", backend_label(backend));
            if !dirs.contains_key(&label) {
                dirs.insert(label.clone(), Vec::new());
                items.push(label.clone());
            }
            if let Some(list) = dirs.get_mut(&label) {
                list.push(dir.to_owned());
            }
        } else if let Some(srv) = e.entry.strip_prefix("mcp:") {
            items.push(format!("MCP server {srv}"));
        } else {
            items.push(e.entry.clone());
        }
    }
    items
        .into_iter()
        .map(|item| {
            if let Some(mut d) = dirs.remove(&item) {
                d.sort_by_key(|x| {
                    DIRECTION_ORDER
                        .iter()
                        .position(|&o| o == x.as_str())
                        .unwrap_or(DIRECTION_ORDER.len())
                });
                format!("{item}: {}", d.join(", "))
            } else {
                item
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}
