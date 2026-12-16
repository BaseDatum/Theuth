//! X11 window pixel capture via `x11rb` `XComposite` (`RedirectAutomatic` + `NameWindowPixmap`),
//! `XDamage`, and `MIT-SHM` with automatic `GetImage` fallback (design 240 §2.0, §5).

use std::ptr;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{self, Redirect};
use x11rb::protocol::damage::{self, Damage, ReportLevel};
use x11rb::protocol::shm::{self, Seg};
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, Pixmap, Window};
use x11rb::rust_connection::RustConnection;

use crate::host::HostError;
use crate::linux::encoder::{PixelFormat, RawFrame};

/// Result of a single capture poll tick.
#[derive(Debug)]
pub enum CaptureTick {
    /// Fresh frame pixels captured from the window backing pixmap.
    Frame(RawFrame),
    /// Window had no damage since the last capture (idle).
    Unchanged,
    /// Target window was closed or destroyed.
    WindowClosed,
}

struct ShmBuffer {
    seg: Seg,
    ptr: *mut u8,
    size: usize,
    width: u16,
    height: u16,
}

// SAFETY: `ShmBuffer` owns an attached SysV shared-memory mapping exclusively used by its
// owning capture thread and detached in `Drop`.
unsafe impl Send for ShmBuffer {}

impl ShmBuffer {
    fn allocate(conn: &RustConnection, width: u16, height: u16) -> Option<Self> {
        let size = (usize::from(width))
            .checked_mul(usize::from(height))?
            .checked_mul(4)?;
        if size == 0 {
            return None;
        }
        // SAFETY: POSIX SysV shared memory creation for MIT-SHM X11 transport.
        let shmid = unsafe {
            libc::shmget(
                libc::IPC_PRIVATE,
                size,
                libc::IPC_CREAT | libc::IPC_EXCL | 0o600,
            )
        };
        if shmid < 0 {
            return None;
        }
        // SAFETY: attaching the newly created SysV segment.
        let ptr = unsafe { libc::shmat(shmid, ptr::null(), 0) };
        if ptr == (-1isize) as *mut libc::c_void || ptr.is_null() {
            // SAFETY: removing unused SysV segment after failed attach.
            unsafe {
                libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
            }
            return None;
        }

        let Ok(seg) = conn.generate_id() else {
            // SAFETY: detach + remove segment on XID generation failure.
            unsafe {
                libc::shmdt(ptr);
                libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
            }
            return None;
        };

        let attach_ok = shm::attach(conn, seg, shmid as u32, false)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some();

        // Immediately mark IPC_RMID so the kernel frees the segment even if this process is SIGKILLed.
        // SAFETY: IPC_RMID marks the segment for removal once all processes detach.
        unsafe {
            libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
        }

        if !attach_ok {
            // SAFETY: detach after failed X server attach.
            unsafe {
                libc::shmdt(ptr);
            }
            return None;
        }

        Some(Self {
            seg,
            ptr: ptr.cast::<u8>(),
            size,
            width,
            height,
        })
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to a valid attached mapping of `self.size` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }

    fn release(self, conn: &RustConnection) {
        let _ = shm::detach(conn, self.seg);
        let _ = conn.flush();
        // SAFETY: `self.ptr` was returned by `shmat`.
        unsafe {
            libc::shmdt(self.ptr.cast::<libc::c_void>());
        }
    }
}

/// Stateful per-window or whole-display X11 capturer running on its own dedicated `RustConnection`.
pub struct X11Capturer {
    conn: RustConnection,
    window: Window,
    is_root: bool,
    crop: Option<(i16, i16, u16, u16)>,
    has_composite: bool,
    has_damage: bool,
    has_shm: bool,
    pixmap: Option<Pixmap>,
    damage: Option<Damage>,
    shm: Option<ShmBuffer>,
    width: u16,
    height: u16,
    damaged: bool,
}

impl X11Capturer {
    /// Open a dedicated X11 connection and prepare `XComposite` + `XDamage` + `MIT-SHM` for `window`.
    pub fn open(window: Window) -> Result<Self, HostError> {
        let (conn, _screen_num) = x11rb::connect(None)
            .map_err(|e| HostError::Unavailable(format!("X11 connect failed: {e}")))?;

        let has_composite = composite::query_version(&conn, 0, 4)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.major_version > 0 || r.minor_version >= 2);
        let has_damage = damage::query_version(&conn, 1, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let has_shm = shm::query_version(&conn)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        if has_composite
            && let Ok(cookie) = composite::redirect_window(&conn, window, Redirect::AUTOMATIC)
        {
            let _ = cookie.check();
        }

        let damage = if has_damage {
            match conn.generate_id() {
                Ok(id) => {
                    if damage::create(&conn, id, window, ReportLevel::NON_EMPTY)
                        .ok()
                        .and_then(|c| c.check().ok())
                        .is_some()
                    {
                        Some(id)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let mut capturer = Self {
            conn,
            window,
            is_root: false,
            crop: None,
            has_composite,
            has_damage: damage.is_some(),
            has_shm,
            pixmap: None,
            damage,
            shm: None,
            width: 0,
            height: 0,
            damaged: true,
        };
        capturer.refresh_geometry_and_pixmap()?;
        Ok(capturer)
    }

    /// Open a dedicated X11 connection capturing the root window (optionally cropped to a single
    /// RandR monitor `(x, y, width, height)`).
    pub fn open_display(crop: Option<(i16, i16, u16, u16)>) -> Result<Self, HostError> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| HostError::Unavailable(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;

        let has_damage = damage::query_version(&conn, 1, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let has_shm = shm::query_version(&conn)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        let damage = if has_damage {
            match conn.generate_id() {
                Ok(id) => {
                    if damage::create(&conn, id, root, ReportLevel::NON_EMPTY)
                        .ok()
                        .and_then(|c| c.check().ok())
                        .is_some()
                    {
                        Some(id)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let mut capturer = Self {
            conn,
            window: root,
            is_root: true,
            crop,
            has_composite: false,
            has_damage: damage.is_some(),
            has_shm,
            pixmap: None,
            damage,
            shm: None,
            width: 0,
            height: 0,
            damaged: true,
        };
        capturer.refresh_geometry_and_pixmap()?;
        Ok(capturer)
    }

    /// Current captured window dimensions `(width, height)` in pixels.
    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width as u32, self.height as u32)
    }

    fn refresh_geometry_and_pixmap(&mut self) -> Result<bool, HostError> {
        let (target_w, target_h) = if let Some((_, _, cw, ch)) = self.crop {
            (cw, ch)
        } else {
            let geom = self
                .conn
                .get_geometry(self.window)
                .map_err(|e| HostError::Other(format!("X11 get_geometry: {e}")))?
                .reply()
                .map_err(|_| HostError::WindowNotFound(format!("x11-{}", self.window)))?;
            (geom.width, geom.height)
        };

        if target_w == 0 || target_h == 0 {
            return Ok(false);
        }

        let resized = target_w != self.width || target_h != self.height;
        if resized || (self.has_composite && self.pixmap.is_none()) {
            self.width = target_w;
            self.height = target_h;
            self.damaged = true;

            if let Some(old_pm) = self.pixmap.take() {
                let _ = self.conn.free_pixmap(old_pm);
            }
            if self.has_composite
                && let Ok(pm) = self.conn.generate_id()
            {
                if composite::name_window_pixmap(&self.conn, self.window, pm)
                    .ok()
                    .and_then(|c| c.check().ok())
                    .is_some()
                {
                    self.pixmap = Some(pm);
                } else {
                    let _ = self.conn.free_pixmap(pm);
                }
            }

            if self.has_shm {
                if let Some(old_shm) = self.shm.take() {
                    old_shm.release(&self.conn);
                }
                self.shm = ShmBuffer::allocate(&self.conn, self.width, self.height);
            }
        }

        Ok(resized)
    }

    fn drain_damage_events(&mut self) {
        while let Ok(Some(ev)) = self.conn.poll_for_event() {
            match ev {
                Event::DamageNotify(_) => {
                    self.damaged = true;
                }
                Event::ConfigureNotify(cfg) if cfg.window == self.window => {
                    self.damaged = true;
                }
                _ => {}
            }
        }
        if self.damaged
            && let Some(dmg) = self.damage
        {
            let _ = damage::subtract(&self.conn, dmg, 0u32, 0u32);
        }
    }

    /// Capture one frame if damaged or if `force_capture` is true (e.g. IDR or keepalive).
    pub fn capture(&mut self, pts_us: u64, force_capture: bool) -> CaptureTick {
        self.drain_damage_events();

        let resized = match self.refresh_geometry_and_pixmap() {
            Ok(r) => r,
            Err(HostError::WindowNotFound(_)) => return CaptureTick::WindowClosed,
            Err(_) => return CaptureTick::Unchanged,
        };

        if self.width == 0 || self.height == 0 {
            return CaptureTick::Unchanged;
        }

        if self.has_damage && !self.damaged && !force_capture && !resized {
            return CaptureTick::Unchanged;
        }

        let drawable = self.pixmap.unwrap_or(self.window);
        let (src_x, src_y) = self.crop.map_or((0i16, 0i16), |(x, y, _, _)| (x, y));
        let w = self.width;
        let h = self.height;

        // Primary fast path: MIT-SHM GetImage from the offscreen composite pixmap or root window.
        if let Some(shm_buf) = &self.shm
            && shm_buf.width == w
            && shm_buf.height == h
            && let Ok(cookie) = shm::get_image(
                &self.conn,
                drawable,
                src_x,
                src_y,
                w,
                h,
                !0u32,
                ImageFormat::Z_PIXMAP.into(),
                shm_buf.seg,
                0,
            )
            && cookie.reply().is_ok()
        {
            self.damaged = false;
            return CaptureTick::Frame(RawFrame {
                width: u32::from(w),
                height: u32::from(h),
                stride: u32::from(w) * 4,
                format: PixelFormat::Bgra,
                data: shm_buf.as_slice().to_vec(),
                pts_us,
                logical_w: f64::from(w),
                logical_h: f64::from(h),
            });
        }

        // Fallback path: core X11 GetImage (works over remote DISPLAY or when SHM is unavailable).
        match self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, drawable, src_x, src_y, w, h, !0u32)
        {
            Ok(cookie) => match cookie.reply() {
                Ok(reply) => {
                    let expected = usize::from(w) * usize::from(h) * 4;
                    if reply.data.len() >= expected {
                        self.damaged = false;
                        CaptureTick::Frame(RawFrame {
                            width: u32::from(w),
                            height: u32::from(h),
                            stride: u32::from(w) * 4,
                            format: PixelFormat::Bgra,
                            data: reply.data,
                            pts_us,
                            logical_w: f64::from(w),
                            logical_h: f64::from(h),
                        })
                    } else {
                        CaptureTick::Unchanged
                    }
                }
                Err(_) => {
                    // Verify whether the window itself disappeared vs transient BadMatch on unmap.
                    if self
                        .conn
                        .get_geometry(self.window)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .is_none()
                    {
                        CaptureTick::WindowClosed
                    } else {
                        // Invalidate pixmap so next tick re-binds NameWindowPixmap.
                        if let Some(old) = self.pixmap.take() {
                            let _ = self.conn.free_pixmap(old);
                        }
                        CaptureTick::Unchanged
                    }
                }
            },
            Err(_) => CaptureTick::WindowClosed,
        }
    }
}

impl Drop for X11Capturer {
    fn drop(&mut self) {
        if let Some(shm_buf) = self.shm.take() {
            shm_buf.release(&self.conn);
        }
        if let Some(pm) = self.pixmap.take() {
            let _ = self.conn.free_pixmap(pm);
        }
        if let Some(dmg) = self.damage.take() {
            let _ = damage::destroy(&self.conn, dmg);
        }
        if self.has_composite && !self.is_root {
            let _ = composite::unredirect_window(&self.conn, self.window, Redirect::AUTOMATIC);
        }
        let _ = self.conn.flush();
    }
}
