//! TrayItems horizontal overflow fitter (`tray_fit`), drag-to-split pills (`tray_drag`), DocsTray, LinksTray, CategoryMark.
//! Lane: `status-tray`. React source: `crates/desktop/ui/src/components/chat/{TrayItems.tsx,tray-drag.ts,tray-fit.ts,DocsTray.tsx,LinksTray.tsx,CategoryMark.tsx}`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    todo!("status-tray: render TrayItems, DocsTray, and LinksTray pills")
}
