//! EWMH window enumeration, focus, move/resize, un-minimize, and RandR mode
//! expansion for X11 desktops, `Xvfb`, and `Xtigervnc :1` sandbox VMs (design 240 §2.0, §5).

use std::time::Duration;

use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ModeFlag, ModeInfo, Rotation};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask, InputFocus,
    MapState, StackMode, Window,
};

use crate::host::{HostError, WindowBounds, WindowId, WindowInfo, WindowResizeResult};

#[allow(missing_docs)]
mod atoms {
    use x11rb::atom_manager;

    atom_manager! {
        /// Interned EWMH and ICCCM atoms used across X11 window management.
        pub Atoms: AtomsCookie {
            _NET_CLIENT_LIST,
            _NET_CLIENT_LIST_STACKING,
            _NET_ACTIVE_WINDOW,
            _NET_WM_PID,
            _NET_WM_NAME,
            UTF8_STRING,
            WM_NAME,
            WM_CLASS,
            _NET_WM_STATE,
            _NET_WM_STATE_HIDDEN,
            _NET_WM_STATE_MAXIMIZED_VERT,
            _NET_WM_STATE_MAXIMIZED_HORZ,
            _NET_WM_WINDOW_TYPE,
            _NET_WM_WINDOW_TYPE_DESKTOP,
            _NET_WM_WINDOW_TYPE_DOCK,
            _NET_WM_WINDOW_TYPE_SPLASH,
            _NET_WM_WINDOW_TYPE_NOTIFICATION,
            _NET_WM_WINDOW_TYPE_MENU,
            _NET_WM_WINDOW_TYPE_TOOLTIP,
            _NET_MOVERESIZE_WINDOW,
            _NET_FRAME_EXTENTS,
            WM_STATE,
            WM_CHANGE_STATE,
            RESOURCE_MANAGER,
        }
    }
}

pub use atoms::{Atoms, AtomsCookie};

/// Root window of `screen_num`.
#[must_use]
pub fn root_window<C: Connection>(conn: &C, screen_num: usize) -> Window {
    conn.setup().roots[screen_num].root
}

/// Detect the X11 backing scale factor from `GDK_SCALE`, `QT_SCALE_FACTOR`, or `Xft.dpi`.
#[must_use]
pub fn detect_display_scale<C: Connection>(conn: &C, screen_num: usize, atoms: &Atoms) -> f32 {
    if let Ok(val) = std::env::var("GDK_SCALE")
        && let Ok(n) = val.trim().parse::<f32>()
        && (1.0..=4.0).contains(&n)
    {
        return n;
    }
    if let Ok(val) = std::env::var("QT_SCALE_FACTOR")
        && let Ok(n) = val.trim().parse::<f32>()
        && (1.0..=4.0).contains(&n)
    {
        return n;
    }
    let root = root_window(conn, screen_num);
    if let Ok(cookie) = conn.get_property(
        false,
        root,
        atoms.RESOURCE_MANAGER,
        AtomEnum::STRING,
        0,
        65_536,
    ) && let Ok(reply) = cookie.reply()
        && let Ok(text) = std::str::from_utf8(&reply.value)
    {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Xft.dpi:")
                && let Ok(dpi) = rest.trim().parse::<f32>()
                && dpi >= 96.0
            {
                return (dpi / 96.0).clamp(1.0, 4.0);
            }
        }
    }
    1.0
}

fn read_u32_property<C: Connection>(
    conn: &C,
    win: Window,
    prop: u32,
    type_: u32,
    long_len: u32,
) -> Vec<u32> {
    let Ok(cookie) = conn.get_property(false, win, prop, type_, 0, long_len) else {
        return Vec::new();
    };
    let Ok(reply) = cookie.reply() else {
        return Vec::new();
    };
    reply.value32().map(Iterator::collect).unwrap_or_default()
}

fn read_window_title<C: Connection>(conn: &C, win: Window, atoms: &Atoms) -> String {
    if let Ok(cookie) =
        conn.get_property(false, win, atoms._NET_WM_NAME, atoms.UTF8_STRING, 0, 4096)
        && let Ok(reply) = cookie.reply()
        && !reply.value.is_empty()
    {
        return String::from_utf8_lossy(&reply.value).into_owned();
    }
    if let Ok(cookie) = conn.get_property(false, win, atoms.WM_NAME, AtomEnum::ANY, 0, 4096)
        && let Ok(reply) = cookie.reply()
        && !reply.value.is_empty()
    {
        return String::from_utf8_lossy(&reply.value).into_owned();
    }
    String::new()
}

/// Read `WM_CLASS`, returning `(app_display_name, app_id)`.
fn read_wm_class<C: Connection>(conn: &C, win: Window, atoms: &Atoms) -> (String, Option<String>) {
    if let Ok(cookie) = conn.get_property(false, win, atoms.WM_CLASS, AtomEnum::STRING, 0, 1024)
        && let Ok(reply) = cookie.reply()
        && !reply.value.is_empty()
    {
        let parts: Vec<&str> = reply
            .value
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| std::str::from_utf8(s).unwrap_or(""))
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(&class_name) = parts.get(1).or_else(|| parts.first()) {
            let instance = parts.first().copied().unwrap_or(class_name);
            return (class_name.to_owned(), Some(instance.to_owned()));
        }
    }
    (String::new(), None)
}

fn is_ignored_window_type<C: Connection>(conn: &C, win: Window, atoms: &Atoms) -> bool {
    let types = read_u32_property(
        conn,
        win,
        atoms._NET_WM_WINDOW_TYPE,
        AtomEnum::ATOM.into(),
        16,
    );
    types.iter().any(|&t| {
        t == atoms._NET_WM_WINDOW_TYPE_DESKTOP
            || t == atoms._NET_WM_WINDOW_TYPE_DOCK
            || t == atoms._NET_WM_WINDOW_TYPE_SPLASH
            || t == atoms._NET_WM_WINDOW_TYPE_NOTIFICATION
            || t == atoms._NET_WM_WINDOW_TYPE_MENU
            || t == atoms._NET_WM_WINDOW_TYPE_TOOLTIP
    })
}

/// Check whether `win` is currently minimized/iconified (`_NET_WM_STATE_HIDDEN` or ICCCM `IconicState`).
pub fn is_window_minimized<C: Connection>(conn: &C, win: Window, atoms: &Atoms) -> bool {
    let states = read_u32_property(conn, win, atoms._NET_WM_STATE, AtomEnum::ATOM.into(), 32);
    if states.contains(&atoms._NET_WM_STATE_HIDDEN) {
        return true;
    }
    let wm_state = read_u32_property(conn, win, atoms.WM_STATE, atoms.WM_STATE, 2);
    // ICCCM IconicState == 3
    if wm_state.first().copied() == Some(3) {
        return true;
    }
    if let Ok(cookie) = conn.get_window_attributes(win)
        && let Ok(attrs) = cookie.reply()
    {
        return attrs.map_state != MapState::VIEWABLE;
    }
    false
}

/// Query absolute root-relative geometry of `win`.
pub fn get_window_bounds<C: Connection>(
    conn: &C,
    screen_num: usize,
    win: Window,
) -> Result<WindowBounds, HostError> {
    let root = root_window(conn, screen_num);
    let geom = conn
        .get_geometry(win)
        .map_err(|e| HostError::Other(format!("X11 get_geometry({win}): {e}")))?
        .reply()
        .map_err(|_| HostError::WindowNotFound(format!("x11-{win}")))?;

    let (abs_x, abs_y) = match conn.translate_coordinates(win, root, 0, 0) {
        Ok(cookie) => match cookie.reply() {
            Ok(pos) => (f64::from(pos.dst_x), f64::from(pos.dst_y)),
            Err(_) => (f64::from(geom.x), f64::from(geom.y)),
        },
        Err(_) => (f64::from(geom.x), f64::from(geom.y)),
    };

    Ok(WindowBounds {
        x: abs_x,
        y: abs_y,
        width: f64::from(geom.width),
        height: f64::from(geom.height),
    })
}

/// Query full [`WindowInfo`] for a single X11 window `xid`.
pub fn get_window_info<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    xid: Window,
) -> Result<WindowInfo, HostError> {
    let root = root_window(conn, screen_num);
    let bounds = get_window_bounds(conn, screen_num, xid)?;
    let active = read_u32_property(
        conn,
        root,
        atoms._NET_ACTIVE_WINDOW,
        AtomEnum::WINDOW.into(),
        1,
    )
    .first()
    .copied()
    .unwrap_or(0);
    let title = read_window_title(conn, xid, atoms);
    let (mut app, app_id) = read_wm_class(conn, xid, atoms);
    if app.is_empty() {
        app = if title.is_empty() {
            format!("x11-{xid}")
        } else {
            title.clone()
        };
    }
    let pid = read_u32_property(conn, xid, atoms._NET_WM_PID, AtomEnum::CARDINAL.into(), 1)
        .first()
        .copied()
        .unwrap_or(0);
    let minimized = is_window_minimized(conn, xid, atoms);
    // X11 exposes raw X11 pixel coordinates across GetGeometry, XComposite, EWMH move/resize,
    // and XTest input; report scale = 1.0 so logical and physical coordinates stay consistent.
    let scale = 1.0;

    Ok(WindowInfo {
        window_id: WindowId::X11(xid),
        title,
        app,
        pid,
        bounds: Some(bounds),
        focused: active == xid,
        minimized,
        app_id,
        display_id: Some(u64::from(root)),
        scale,
    })
}

/// Enumerate top-level X11 windows via EWMH `_NET_CLIENT_LIST` (with `query_tree` fallback).
pub fn list_windows<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    app_filter: Option<&str>,
) -> Result<Vec<WindowInfo>, HostError> {
    let root = root_window(conn, screen_num);
    let mut clients = read_u32_property(
        conn,
        root,
        atoms._NET_CLIENT_LIST,
        AtomEnum::WINDOW.into(),
        4096,
    );
    if clients.is_empty() {
        clients = read_u32_property(
            conn,
            root,
            atoms._NET_CLIENT_LIST_STACKING,
            AtomEnum::WINDOW.into(),
            4096,
        );
    }
    if clients.is_empty()
        && let Ok(cookie) = conn.query_tree(root)
        && let Ok(tree) = cookie.reply()
    {
        for child in tree.children {
            if let Ok(attr_c) = conn.get_window_attributes(child)
                && let Ok(attr) = attr_c.reply()
                && !attr.override_redirect
                && attr.map_state == MapState::VIEWABLE
            {
                clients.push(child);
            }
        }
    }

    let filter_lower = app_filter.map(str::to_ascii_lowercase);
    let active = read_u32_property(
        conn,
        root,
        atoms._NET_ACTIVE_WINDOW,
        AtomEnum::WINDOW.into(),
        1,
    )
    .first()
    .copied()
    .unwrap_or(0);
    // Report scale = 1.0 consistently with raw X11 pixel bounds/resize/input coordinates.
    let scale = 1.0;

    let mut out = Vec::new();
    for xid in clients {
        if is_ignored_window_type(conn, xid, atoms) {
            continue;
        }
        let Ok(bounds) = get_window_bounds(conn, screen_num, xid) else {
            continue;
        };
        if bounds.width < 16.0 || bounds.height < 16.0 {
            continue;
        }
        let title = read_window_title(conn, xid, atoms);
        let (mut app, app_id) = read_wm_class(conn, xid, atoms);
        if app.is_empty() {
            app = title.clone();
        }
        if let Some(ref f) = filter_lower {
            let matches_app = app.to_ascii_lowercase().contains(f);
            let matches_id = app_id
                .as_deref()
                .is_some_and(|id| id.to_ascii_lowercase().contains(f));
            let matches_title = title.to_ascii_lowercase().contains(f);
            if !matches_app && !matches_id && !matches_title {
                continue;
            }
        }
        let pid = read_u32_property(conn, xid, atoms._NET_WM_PID, AtomEnum::CARDINAL.into(), 1)
            .first()
            .copied()
            .unwrap_or(0);
        let minimized = is_window_minimized(conn, xid, atoms);
        out.push(WindowInfo {
            window_id: WindowId::X11(xid),
            title,
            app,
            pid,
            bounds: Some(bounds),
            focused: active == xid,
            minimized,
            app_id,
            display_id: Some(u64::from(root)),
            scale,
        });
    }
    Ok(out)
}

fn send_root_client_message<C: Connection>(
    conn: &C,
    root: Window,
    target: Window,
    msg_type: u32,
    data: [u32; 5],
) -> Result<(), HostError> {
    let ev = ClientMessageEvent::new(32, target, msg_type, data);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    conn.send_event(false, root, mask, ev)
        .map_err(|e| HostError::Other(format!("X11 send_event: {e}")))?;
    conn.flush()
        .map_err(|e| HostError::Other(format!("X11 flush: {e}")))?;
    Ok(())
}

/// Un-minimize a hidden/iconified window so `XCompositeNameWindowPixmap` has a valid backing pixmap.
pub fn unminimize_window<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    xid: Window,
) -> Result<(), HostError> {
    let root = root_window(conn, screen_num);
    // Remove _NET_WM_STATE_HIDDEN (action = 0 = _NET_WM_STATE_REMOVE).
    let _ = send_root_client_message(
        conn,
        root,
        xid,
        atoms._NET_WM_STATE,
        [0, atoms._NET_WM_STATE_HIDDEN, 0, 2, 0],
    );
    let _ = conn.map_window(xid);
    let _ = conn.flush();
    Ok(())
}

/// Re-minimize (iconify) a window via ICCCM `WM_CHANGE_STATE` (`IconicState = 3`).
pub fn minimize_window<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    xid: Window,
) -> Result<(), HostError> {
    let root = root_window(conn, screen_num);
    send_root_client_message(conn, root, xid, atoms.WM_CHANGE_STATE, [3, 0, 0, 0, 0])
}

/// Activate and raise an X11 window via `_NET_ACTIVE_WINDOW` + `ConfigureWindow(Above)`.
pub fn focus_window<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    xid: Window,
) -> Result<(), HostError> {
    if is_window_minimized(conn, xid, atoms) {
        let _ = unminimize_window(conn, screen_num, atoms, xid);
    }
    let root = root_window(conn, screen_num);
    // Source indication = 2 (pager / window manager helper).
    let _ = send_root_client_message(
        conn,
        root,
        xid,
        atoms._NET_ACTIVE_WINDOW,
        [2, CURRENT_TIME, 0, 0, 0],
    );
    let _ = conn.configure_window(xid, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
    let _ = conn.set_input_focus(InputFocus::POINTER_ROOT, xid, CURRENT_TIME);
    conn.flush()
        .map_err(|e| HostError::Other(format!("X11 flush: {e}")))?;
    Ok(())
}

/// Expand the X11 virtual screen via RandR when running inside `Xtigervnc` / `Xvfb` and the
/// requested window dimensions exceed the current screen bounds (§2.0, §5).
///
/// No-ops safely on physical monitors or if RandR rejects dynamic mode creation.
pub fn maybe_expand_randr_for_xvnc<C: Connection>(
    conn: &C,
    screen_num: usize,
    needed_w: u16,
    needed_h: u16,
) {
    let screen = &conn.setup().roots[screen_num];
    let cur_w = screen.width_in_pixels;
    let cur_h = screen.height_in_pixels;
    if needed_w <= cur_w && needed_h <= cur_h {
        return;
    }

    let root = screen.root;
    let Ok(ver_c) = randr::query_version(conn, 1, 5) else {
        return;
    };
    let Ok(ver) = ver_c.reply() else {
        return;
    };
    if ver.major_version < 1 || (ver.major_version == 1 && ver.minor_version < 2) {
        return;
    }

    let Ok(range_c) = randr::get_screen_size_range(conn, root) else {
        return;
    };
    let Ok(range) = range_c.reply() else {
        return;
    };

    let target_w = needed_w.max(cur_w).clamp(range.min_width, range.max_width);
    let target_h = needed_h
        .max(cur_h)
        .clamp(range.min_height, range.max_height);
    if target_w <= cur_w && target_h <= cur_h {
        return;
    }

    let Ok(res_c) = randr::get_screen_resources_current(conn, root) else {
        return;
    };
    let Ok(res) = res_c.reply() else {
        return;
    };

    // Only auto-expand on virtual/VNC outputs (e.g. VNC-0, screen, dummy) so we never disrupt a real monitor.
    let mut vnc_output = None;
    for &output in &res.outputs {
        if let Ok(info_c) = randr::get_output_info(conn, output, res.config_timestamp)
            && let Ok(info) = info_c.reply()
        {
            let name = String::from_utf8_lossy(&info.name);
            let is_virtual = name.starts_with("VNC")
                || name.starts_with("DUMMY")
                || name.starts_with("Virtual")
                || name.eq_ignore_ascii_case("screen");
            if is_virtual && info.crtc != 0 {
                vnc_output = Some((output, info.crtc));
                break;
            }
        }
    }

    let Some((output, crtc)) = vnc_output else {
        return;
    };

    // Look for an existing mode matching target_w x target_h, otherwise synthesize a CVT-like mode.
    let existing_mode = res
        .modes
        .iter()
        .find(|m| m.width == target_w && m.height == target_h)
        .map(|m| m.id);

    let mode_id = match existing_mode {
        Some(id) => id,
        None => {
            let mode_name = format!("{target_w}x{target_h}");
            let htotal = target_w.saturating_add(160);
            let vtotal = target_h.saturating_add(36);
            let dot_clock = u32::from(htotal) * u32::from(vtotal) * 60;
            let info = ModeInfo {
                id: 0,
                width: target_w,
                height: target_h,
                dot_clock,
                hsync_start: target_w.saturating_add(48),
                hsync_end: target_w.saturating_add(80),
                htotal,
                hskew: 0,
                vsync_start: target_h.saturating_add(3),
                vsync_end: target_h.saturating_add(10),
                vtotal,
                name_len: mode_name.len() as u16,
                mode_flags: ModeFlag::HSYNC_POSITIVE | ModeFlag::VSYNC_NEGATIVE,
            };
            let Ok(cm_c) = randr::create_mode(conn, root, info, mode_name.as_bytes()) else {
                return;
            };
            let Ok(cm) = cm_c.reply() else {
                return;
            };
            if let Ok(c) = randr::add_output_mode(conn, output, cm.mode) {
                let _ = c.check();
            }
            cm.mode
        }
    };

    // Resize screen & switch CRTC onto the expanded mode.
    let mm_w = (u32::from(target_w) * 254) / 960;
    let mm_h = (u32::from(target_h) * 254) / 960;
    let _ = randr::set_screen_size(conn, root, target_w, target_h, mm_w.max(1), mm_h.max(1));
    if let Ok(crtc_c) = randr::set_crtc_config(
        conn,
        crtc,
        CURRENT_TIME,
        res.config_timestamp,
        0,
        0,
        mode_id,
        Rotation::ROTATE0,
        &[output],
    ) {
        let _ = crtc_c.reply();
    }
    let _ = conn.flush();
    tracing::info!(
        old_w = cur_w,
        old_h = cur_h,
        target_w,
        target_h,
        "expanded X11 virtual RandR screen mode"
    );
}

/// Resize (and optionally move) an X11 window via EWMH `_NET_MOVERESIZE_WINDOW` + `ConfigureWindow`,
/// with RandR expansion for `Xtigervnc` and geometry readback.
pub fn move_resize_window<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    xid: Window,
    pos: Option<(i32, i32)>,
    width: f64,
    height: f64,
) -> Result<WindowResizeResult, HostError> {
    let req_w = width.round().clamp(32.0, 16_384.0) as u32;
    let req_h = height.round().clamp(32.0, 16_384.0) as u32;

    maybe_expand_randr_for_xvnc(
        conn,
        screen_num,
        (req_w.min(u32::from(u16::MAX)) as u16).saturating_add(64),
        (req_h.min(u32::from(u16::MAX)) as u16).saturating_add(96),
    );

    let root = root_window(conn, screen_num);

    // Clear maximized state so the WM honors the explicit geometry request.
    let _ = send_root_client_message(
        conn,
        root,
        xid,
        atoms._NET_WM_STATE,
        [
            0,
            atoms._NET_WM_STATE_MAXIMIZED_VERT,
            atoms._NET_WM_STATE_MAXIMIZED_HORZ,
            2,
            0,
        ],
    );

    // EWMH _NET_MOVERESIZE_WINDOW flags:
    // bits 0..7 = gravity (1 = NorthWest, 0 = default),
    // bit 8 = x, bit 9 = y, bit 10 = width, bit 11 = height,
    // bits 12..15 = source indication (2 = pager).
    let mut flags: u32 = (2 << 12) | (1 << 10) | (1 << 11) | 1;
    let mut aux = ConfigureWindowAux::new().width(req_w).height(req_h);
    let (data_x, data_y) = if let Some((px, py)) = pos {
        flags |= (1 << 8) | (1 << 9);
        aux = aux.x(px).y(py);
        (px as u32, py as u32)
    } else {
        (0, 0)
    };

    let _ = send_root_client_message(
        conn,
        root,
        xid,
        atoms._NET_MOVERESIZE_WINDOW,
        [flags, data_x, data_y, req_w, req_h],
    );
    let _ = conn.configure_window(xid, &aux);
    conn.flush()
        .map_err(|e| HostError::Other(format!("X11 flush: {e}")))?;

    // Brief settle for the WM to apply the resize before readback.
    std::thread::sleep(Duration::from_millis(25));

    let actual = get_window_bounds(conn, screen_num, xid)?;
    let clamped = (actual.width - width).abs() > 2.0 || (actual.height - height).abs() > 2.0;

    Ok(WindowResizeResult {
        requested_w: width,
        requested_h: height,
        actual_w: actual.width,
        actual_h: actual.height,
        clamped,
    })
}
