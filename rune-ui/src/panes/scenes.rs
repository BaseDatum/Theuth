//! Headless inspection scenes for Part A (Trellis panes, tabs, drag overlay, empty workspace).
//! Lane: `s3-scenes`.

#![allow(dead_code, unused_variables)]

use crate::app::State;

pub fn scene_panes_split_2x2(s: &mut State) {
    todo!("s3-scenes: seed 2x2 Trellis split with tab group, real tiles, and placeholder tile")
}

pub fn scene_panes_split_2x2_dark(s: &mut State) {
    todo!("s3-scenes: dark-mode 2x2 Trellis split")
}

pub fn scene_panes_drag_overlay(s: &mut State) {
    todo!("s3-scenes: active drag with right-edge DropTarget highlight and ghost pill")
}

pub fn scene_panes_empty(s: &mut State) {
    todo!("s3-scenes: EmptyWorkspace with FloatingComposerDock preview")
}
