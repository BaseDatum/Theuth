//! Shared sidebar chrome primitives: nav row, `SidebarRowActions`, `SidebarPopoutButton`,
//! `SearchTrigger` (sidebar/rail), and `NewChatOnMenu`.
//!
//! Ports `SidebarRowActions.tsx`, `SidebarPopoutButton.tsx`, `SearchTrigger.tsx`, and
//! `NewChatOnMenu` from `AppSidebar.tsx`.
//! Owned by the `sidebar-shell` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::theme::Tok;

/// Standard `h-9` (36 pt) expanded sidebar navigation row (`rounded-[10px]`, `px-2.5`, `gap-2`).
pub fn sidebar_nav_row(
    cx: &Cx<State>,
    key: &str,
    icon: El,
    label: &str,
    active: bool,
    trailing: Option<El>,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    todo!("sidebar-shell: sidebar_nav_row")
}

/// Hover-revealed split-pane (`columns_2`) and pop-out (`app_window`) buttons on nav rows.
pub fn sidebar_row_actions(
    cx: &Cx<State>,
    key: &str,
    path: &'static str,
    title: &'static str,
) -> El {
    todo!("sidebar-shell: sidebar_row_actions")
}

/// Hover-revealed pop-out button rendered on `SessionItem` rows inside `El::virtual_rows`.
pub fn sidebar_popout_button(t: Tok, key: &str, session_id: String) -> El {
    todo!("sidebar-shell: sidebar_popout_button")
}

/// Search icon button (`36×36` ghost) rendered in the expanded header and collapsed rail.
pub fn sidebar_search_trigger(s: &State, cx: &mut Cx<State>, key: &str, rail: bool) -> El {
    todo!("sidebar-shell: sidebar_search_trigger")
}

/// Chevron dropdown on the Chat row allowing "New chat on <machine>" when mesh peers exist.
pub fn new_chat_on_menu(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-shell: new_chat_on_menu")
}
