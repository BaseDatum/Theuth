//! Headless Rust tests pinning ALL 9 theuth Trellis test suites:
//! 1. `crates/desktop/ui/src/lib/tiles.test.ts`
//! 2. `crates/desktop/ui/src/lib/tile-groups.test.ts`
//! 3. `crates/desktop/ui/src/lib/chat-tabs.test.ts`
//! 4. `crates/desktop/ui/src/lib/space-tabs.test.ts`
//! 5. `crates/desktop/ui/src/lib/layout-agent.test.ts`
//! 6. `crates/desktop/ui/src/lib/panes.testing.ts` (shared test harness `tiling` / `untile`)
//! 7. `crates/desktop/ui/src/components/chat/Panes.test.ts`
//! 8. `crates/desktop/ui/src/components/chat/PanesTabClose.test.ts`
//! 9. `crates/desktop/ui/src/components/sidebar/sidebar-tabs.test.ts`
//! Owned by lane `panes-adapter-core`.

use crate::app::State;
use crate::panes::*;

// --- panes.testing.ts harness ---
fn tiling(_leaves: &[&str]) -> State {
    todo!("panes-adapter-core: test harness tiling")
}

// --- tiles.test.ts ---
#[test]
fn tiles_deterministic_id_and_reuse_semantics() {
    todo!("panes-adapter-core: pin lib/tiles.test.ts")
}

// --- tile-groups.test.ts ---
#[test]
fn tile_groups_same_kind_joins_most_recent_panel_and_different_kinds_split() {
    todo!("panes-adapter-core: pin lib/tile-groups.test.ts")
}

#[test]
fn tile_groups_same_key_reuse_beats_grouping_and_roundtrips_saved_layout() {
    todo!("panes-adapter-core: pin lib/tile-groups.test.ts round-trip")
}

// --- chat-tabs.test.ts ---
#[test]
fn chat_tabs_drop_center_tabs_and_edge_splits_and_closing_active_focuses_neighbor() {
    todo!("panes-adapter-core: pin lib/chat-tabs.test.ts")
}

#[test]
fn chat_tabs_agent_surfaces_group_by_kind_only_and_never_join_chats_only_panel() {
    todo!("panes-adapter-core: pin lib/chat-tabs.test.ts grouping")
}

// --- space-tabs.test.ts ---
#[test]
fn space_tabs_memory_restores_panes_tabs_active_tab_and_focus_across_restart() {
    todo!("panes-adapter-core: pin lib/space-tabs.test.ts")
}

#[test]
fn space_tabs_open_tab_in_active_pane_deduplicates_without_replacing() {
    todo!("panes-adapter-core: pin lib/space-tabs.test.ts openTabInActivePane")
}

// --- layout-agent.test.ts ---
#[test]
fn layout_agent_serialize_open_view_close_focus_move_resize_and_validation() {
    todo!("panes-adapter-core: pin lib/layout-agent.test.ts")
}

// --- Panes.test.ts ---
#[test]
fn panes_press_selects_tile_without_stealing_chat_focus_and_corrupt_storage_safety() {
    todo!("panes-adapter-core: pin components/chat/Panes.test.ts")
}

// --- PanesTabClose.test.ts ---
#[test]
fn panes_tab_close_clicking_inactive_tab_close_closes_without_reordering_or_stranding_focus() {
    todo!("panes-adapter-core: pin components/chat/PanesTabClose.test.ts")
}

// --- sidebar-tabs.test.ts ---
#[test]
fn sidebar_tabs_pick_adds_tab_in_active_pane_deduplicates_and_falls_back_when_empty() {
    todo!("panes-adapter-core: pin components/sidebar/sidebar-tabs.test.ts")
}
