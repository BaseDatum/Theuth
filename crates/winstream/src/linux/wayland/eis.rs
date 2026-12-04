//! Pure-Rust `reis 0.7` (`libei`) sender client speaking over `RemoteDesktop.ConnectToEIS()` FD
//! with region `mapping_id` routing and `xkbcommon` keymap translation (design 240 §2.0, §5).

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use reis::ei;
use reis::ei::button::ButtonState;
use reis::ei::keyboard::KeyState;
use reis::event::{Device, DeviceCapability, EiEvent, EiEventConverter, Region};
use xkbcommon::xkb::{self, CONTEXT_NO_FLAGS, Context, KEYMAP_COMPILE_NO_FLAGS, Keymap};

use crate::host::{
    HostError, HostPlatform, KeyModifiers, WindowInputEvent, WindowInputReply, check_input_allowed,
};
use crate::linux::x11::input::{
    EVDEV_KEY_LEFTALT, EVDEV_KEY_LEFTCTRL, EVDEV_KEY_LEFTMETA, EVDEV_KEY_LEFTSHIFT, XkbReverseMap,
    dom_code_to_evdev, mouse_button_to_evdev, parse_chord,
};

enum EisCommand {
    Input {
        event: WindowInputEvent,
        reply: std_mpsc::Sender<Result<WindowInputReply, HostError>>,
    },
    Shutdown,
}

/// Active `libei` sender session backed by a dedicated polling thread.
pub struct EisInputClient {
    cmd_tx: std_mpsc::Sender<EisCommand>,
    thread: Option<JoinHandle<()>>,
}

impl EisInputClient {
    /// Complete the `libei` sender handshake over `eis_fd` and spawn the input dispatch thread.
    ///
    /// `mapping_id` links pointer coordinates to the PipeWire stream's EIS region when advertised.
    pub fn connect(eis_fd: OwnedFd, mapping_id: Option<String>) -> Result<Self, HostError> {
        let stream = UnixStream::from(eis_fd);
        let context = ei::Context::new(stream)
            .map_err(|e| HostError::Unavailable(format!("reis ei::Context::new: {e}")))?;
        let resp = reis::handshake::ei_handshake_blocking(
            &context,
            "theuth-winstream",
            ei::handshake::ContextType::Sender,
        )
        .map_err(|e| HostError::Unavailable(format!("reis handshake failed: {e:?}")))?;

        let (cmd_tx, cmd_rx) = std_mpsc::channel::<EisCommand>();
        let thread = thread::Builder::new()
            .name("winstream-eis".to_owned())
            .spawn(move || {
                run_eis_loop(context, resp, mapping_id, cmd_rx);
            })
            .map_err(|e| HostError::Other(format!("spawn EIS thread: {e}")))?;

        Ok(Self {
            cmd_tx,
            thread: Some(thread),
        })
    }

    /// Dispatch a single [`WindowInputEvent`] through the `libei` sender session.
    pub fn send_input(&self, event: WindowInputEvent) -> Result<WindowInputReply, HostError> {
        check_input_allowed(&event, HostPlatform::LinuxWayland)?;
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.cmd_tx
            .send(EisCommand::Input {
                event,
                reply: reply_tx,
            })
            .map_err(|_| HostError::Unavailable("EIS input worker disconnected".to_owned()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| HostError::Unavailable("EIS input dispatch timed out".to_owned()))?
    }

    /// Shut down the EIS input worker thread cleanly.
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(EisCommand::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for EisInputClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct EisState {
    context: ei::Context,
    converter: EiEventConverter,
    mapping_id: Option<String>,
    pointer_device: Option<Device>,
    keyboard_device: Option<Device>,
    text_device: Option<Device>,
    emulating_pointer: bool,
    emulating_keyboard: bool,
    sequence: u32,
    last_serial: u32,
    xkb_map: XkbReverseMap,
    start: Instant,
}

impl EisState {
    fn new(
        context: ei::Context,
        resp: reis::handshake::HandshakeResp,
        mapping_id: Option<String>,
    ) -> Self {
        let converter = EiEventConverter::new(&context, resp);
        Self {
            context,
            converter,
            mapping_id,
            pointer_device: None,
            keyboard_device: None,
            text_device: None,
            emulating_pointer: false,
            emulating_keyboard: false,
            sequence: 1,
            last_serial: 0,
            xkb_map: XkbReverseMap::from_default_keymap(),
            start: Instant::now(),
        }
    }

    fn poll_server_events(&mut self, timeout_ms: i32) {
        let mut pfd = libc::pollfd {
            fd: self.context.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: valid single-element pollfd struct.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            return;
        }
        let _ = self.context.read();
        while let Some(res) = self.context.pending_event() {
            let reis::PendingRequestResult::Request(raw_ev) = res else {
                continue;
            };
            if self.converter.handle_event(raw_ev).is_err() {
                continue;
            }
            while let Some(ev) = self.converter.next_event() {
                self.handle_ei_event(ev);
            }
        }
        let _ = self.context.flush();
    }

    fn handle_ei_event(&mut self, ev: EiEvent) {
        match ev {
            EiEvent::SeatAdded(evt) => {
                evt.seat.bind_capabilities(
                    DeviceCapability::Pointer
                        | DeviceCapability::PointerAbsolute
                        | DeviceCapability::Keyboard
                        | DeviceCapability::Scroll
                        | DeviceCapability::Button
                        | DeviceCapability::Text,
                );
                let _ = self.context.flush();
            }
            EiEvent::DeviceAdded(evt) => {
                let dev = evt.device;
                if dev.has_capability(DeviceCapability::PointerAbsolute)
                    || dev.has_capability(DeviceCapability::Pointer)
                    || dev.has_capability(DeviceCapability::Button)
                {
                    let prefer_this = self.mapping_id.as_deref().is_some_and(|want| {
                        dev.regions()
                            .iter()
                            .any(|r| r.mapping_id.as_deref() == Some(want))
                    });
                    if self.pointer_device.is_none() || prefer_this {
                        self.pointer_device = Some(dev.clone());
                        self.emulating_pointer = false;
                    }
                }
                if dev.has_capability(DeviceCapability::Keyboard) {
                    if let Some(km) = dev.keymap()
                        && let Some(parsed) = parse_eis_keymap(km)
                    {
                        self.xkb_map = parsed;
                    }
                    self.keyboard_device = Some(dev.clone());
                    self.emulating_keyboard = false;
                }
                if dev.has_capability(DeviceCapability::Text) {
                    self.text_device = Some(dev);
                }
            }
            EiEvent::DeviceResumed(evt) => {
                self.last_serial = evt.serial;
                if self.pointer_device.as_ref() == Some(&evt.device) && !self.emulating_pointer {
                    evt.device
                        .device()
                        .start_emulating(self.last_serial, self.sequence);
                    self.sequence = self.sequence.wrapping_add(1);
                    self.emulating_pointer = true;
                }
                if self.keyboard_device.as_ref() == Some(&evt.device) && !self.emulating_keyboard {
                    evt.device
                        .device()
                        .start_emulating(self.last_serial, self.sequence);
                    self.sequence = self.sequence.wrapping_add(1);
                    self.emulating_keyboard = true;
                }
                let _ = self.context.flush();
            }
            EiEvent::DevicePaused(evt) => {
                self.last_serial = evt.serial;
                if self.pointer_device.as_ref() == Some(&evt.device) {
                    self.emulating_pointer = false;
                }
                if self.keyboard_device.as_ref() == Some(&evt.device) {
                    self.emulating_keyboard = false;
                }
            }
            EiEvent::DeviceRemoved(evt) => {
                if self.pointer_device.as_ref() == Some(&evt.device) {
                    self.pointer_device = None;
                    self.emulating_pointer = false;
                }
                if self.keyboard_device.as_ref() == Some(&evt.device) {
                    self.keyboard_device = None;
                    self.emulating_keyboard = false;
                }
                if self.text_device.as_ref() == Some(&evt.device) {
                    self.text_device = None;
                }
            }
            _ => {}
        }
    }

    fn timestamp_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    fn map_to_region<'a>(&self, dev: &'a Device, wx: f64, wy: f64) -> (f32, f32) {
        let chosen: Option<&'a Region> = self
            .mapping_id
            .as_deref()
            .and_then(|want| {
                dev.regions()
                    .iter()
                    .find(|r| r.mapping_id.as_deref() == Some(want))
            })
            .or_else(|| dev.regions().first());

        if let Some(r) = chosen {
            let x = (f64::from(r.x) + wx).clamp(f64::from(r.x), f64::from(r.x + r.width));
            let y = (f64::from(r.y) + wy).clamp(f64::from(r.y), f64::from(r.y + r.height));
            (x as f32, y as f32)
        } else {
            (wx as f32, wy as f32)
        }
    }

    fn ensure_pointer_emulating(&mut self) -> Option<Device> {
        let dev = self.pointer_device.clone()?;
        if !self.emulating_pointer {
            let serial = self.last_serial.max(self.converter.connection().serial());
            dev.device().start_emulating(serial, self.sequence);
            self.sequence = self.sequence.wrapping_add(1);
            self.emulating_pointer = true;
        }
        Some(dev)
    }

    fn ensure_keyboard_emulating(&mut self) -> Option<Device> {
        let dev = self.keyboard_device.clone()?;
        if !self.emulating_keyboard {
            let serial = self.last_serial.max(self.converter.connection().serial());
            dev.device().start_emulating(serial, self.sequence);
            self.sequence = self.sequence.wrapping_add(1);
            self.emulating_keyboard = true;
        }
        Some(dev)
    }

    fn send_frame(&self, dev: &Device) {
        let serial = self.last_serial.max(self.converter.connection().serial());
        dev.device().frame(serial, self.timestamp_us());
        let _ = self.context.flush();
    }

    fn send_key(&mut self, evdev: u32, pressed: bool) -> Result<(), HostError> {
        let dev = self
            .ensure_keyboard_emulating()
            .ok_or_else(|| HostError::Unavailable("no EIS keyboard device available".to_owned()))?;
        let kb = dev
            .interface::<ei::Keyboard>()
            .ok_or_else(|| HostError::Unavailable("EIS device lacks ei_keyboard".to_owned()))?;
        let state = if pressed {
            KeyState::Press
        } else {
            KeyState::Released
        };
        kb.key(evdev, state);
        self.send_frame(&dev);
        Ok(())
    }

    fn with_modifiers<F>(&mut self, mods: KeyModifiers, f: F) -> Result<(), HostError>
    where
        F: FnOnce(&mut Self) -> Result<(), HostError>,
    {
        let mod_keys = [
            (mods.ctrl, EVDEV_KEY_LEFTCTRL),
            (mods.alt, EVDEV_KEY_LEFTALT),
            (mods.meta, EVDEV_KEY_LEFTMETA),
            (mods.shift, EVDEV_KEY_LEFTSHIFT),
        ];
        for &(active, code) in &mod_keys {
            if active {
                let _ = self.send_key(code, true);
            }
        }
        let res = f(self);
        for &(active, code) in mod_keys.iter().rev() {
            if active {
                let _ = self.send_key(code, false);
            }
        }
        res
    }

    fn dispatch(&mut self, event: WindowInputEvent) -> Result<WindowInputReply, HostError> {
        // Drain any pending server events before emitting.
        self.poll_server_events(0);

        match event {
            WindowInputEvent::Move { x, y } => {
                if let Some(dev) = self.ensure_pointer_emulating()
                    && let Some(ptr_abs) = dev.interface::<ei::PointerAbsolute>()
                {
                    let (rx, ry) = self.map_to_region(&dev, x, y);
                    ptr_abs.motion_absolute(rx, ry);
                    self.send_frame(&dev);
                }
            }
            WindowInputEvent::MouseDown {
                x,
                y,
                button,
                click_count: _,
                modifiers,
            } => {
                let btn_code = mouse_button_to_evdev(button);
                self.with_modifiers(modifiers, |this| {
                    if let Some(dev) = this.ensure_pointer_emulating() {
                        if let Some(ptr_abs) = dev.interface::<ei::PointerAbsolute>() {
                            let (rx, ry) = this.map_to_region(&dev, x, y);
                            ptr_abs.motion_absolute(rx, ry);
                        }
                        if let Some(btn) = dev.interface::<ei::Button>() {
                            btn.button(btn_code, ButtonState::Press);
                        }
                        this.send_frame(&dev);
                    }
                    Ok(())
                })?;
            }
            WindowInputEvent::MouseUp {
                x,
                y,
                button,
                click_count: _,
                modifiers,
            } => {
                let btn_code = mouse_button_to_evdev(button);
                self.with_modifiers(modifiers, |this| {
                    if let Some(dev) = this.ensure_pointer_emulating() {
                        if let Some(ptr_abs) = dev.interface::<ei::PointerAbsolute>() {
                            let (rx, ry) = this.map_to_region(&dev, x, y);
                            ptr_abs.motion_absolute(rx, ry);
                        }
                        if let Some(btn) = dev.interface::<ei::Button>() {
                            btn.button(btn_code, ButtonState::Released);
                        }
                        this.send_frame(&dev);
                    }
                    Ok(())
                })?;
            }
            WindowInputEvent::Scroll {
                x,
                y,
                dx,
                dy,
                pixel_delta,
                modifiers,
            } => {
                self.with_modifiers(modifiers, |this| {
                    if let Some(dev) = this.ensure_pointer_emulating() {
                        if let Some(ptr_abs) = dev.interface::<ei::PointerAbsolute>() {
                            let (rx, ry) = this.map_to_region(&dev, x, y);
                            ptr_abs.motion_absolute(rx, ry);
                        }
                        if let Some(scroll) = dev.interface::<ei::Scroll>() {
                            if pixel_delta {
                                scroll.scroll(dx as f32, dy as f32);
                            } else {
                                // EIS discrete scroll uses 120 units per wheel detent.
                                scroll.scroll_discrete(
                                    (dx * 120.0).round() as i32,
                                    (dy * 120.0).round() as i32,
                                );
                            }
                        }
                        this.send_frame(&dev);
                    }
                    Ok(())
                })?;
            }
            WindowInputEvent::KeyDown {
                dom_code,
                text,
                modifiers: _,
                repeat: _,
            } => {
                if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                    self.send_key(evdev, true)?;
                } else if let Some(txt) = text {
                    self.type_text(&txt)?;
                }
            }
            WindowInputEvent::KeyUp {
                dom_code,
                modifiers: _,
            } => {
                if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                    self.send_key(evdev, false)?;
                }
            }
            WindowInputEvent::TypeText { text } => {
                self.type_text(&text)?;
            }
            WindowInputEvent::Chord { chord } => {
                if let Some((mods, key_tok)) = parse_chord(&chord)
                    && let Some((evdev, needs_shift)) = self.xkb_map.lookup_chord_key(&key_tok)
                {
                    let mut effective_mods = mods;
                    if needs_shift {
                        effective_mods.shift = true;
                    }
                    self.with_modifiers(effective_mods, |this| {
                        this.send_key(evdev, true)?;
                        this.send_key(evdev, false)
                    })?;
                }
            }
        }

        Ok(WindowInputReply {
            ok: true,
            occluded_by_self: None,
        })
    }

    fn type_text(&mut self, text: &str) -> Result<(), HostError> {
        if let Some(dev) = self.text_device.clone()
            && let Some(ei_text) = dev.interface::<ei::Text>()
        {
            let serial = self.last_serial.max(self.converter.connection().serial());
            dev.device().start_emulating(serial, self.sequence);
            self.sequence = self.sequence.wrapping_add(1);
            ei_text.utf8(text);
            dev.device().frame(serial, self.timestamp_us());
            dev.device().stop_emulating(serial);
            let _ = self.context.flush();
            return Ok(());
        }

        let pairs: Vec<(u32, bool)> = text
            .chars()
            .filter_map(|ch| self.xkb_map.lookup_char(ch))
            .collect();
        for (evdev, needs_shift) in pairs {
            if needs_shift {
                let _ = self.send_key(EVDEV_KEY_LEFTSHIFT, true);
            }
            self.send_key(evdev, true)?;
            self.send_key(evdev, false)?;
            if needs_shift {
                let _ = self.send_key(EVDEV_KEY_LEFTSHIFT, false);
            }
        }
        Ok(())
    }
}

fn parse_eis_keymap(km: &reis::event::Keymap) -> Option<XkbReverseMap> {
    let dup = km.fd.try_clone().ok()?;
    let ctx = Context::new(CONTEXT_NO_FLAGS);
    // SAFETY: `dup` is a valid keymap memfd provided by the EIS server with length `km.size`.
    let parsed = unsafe {
        Keymap::new_from_fd(
            &ctx,
            dup,
            km.size as usize,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            KEYMAP_COMPILE_NO_FLAGS,
        )
    }
    .ok()??;
    Some(XkbReverseMap::from_keymap(&parsed))
}

fn run_eis_loop(
    context: ei::Context,
    resp: reis::handshake::HandshakeResp,
    mapping_id: Option<String>,
    cmd_rx: std_mpsc::Receiver<EisCommand>,
) {
    let mut state = EisState::new(context, resp, mapping_id);
    // Perform initial server discovery so SeatAdded / DeviceAdded / DeviceResumed arrive quickly.
    for _ in 0..10 {
        state.poll_server_events(25);
        if state.pointer_device.is_some() && state.keyboard_device.is_some() {
            break;
        }
    }

    loop {
        state.poll_server_events(10);
        match cmd_rx.recv_timeout(Duration::from_millis(10)) {
            Ok(EisCommand::Input { event, reply }) => {
                let res = state.dispatch(event);
                let _ = reply.send(res);
            }
            Ok(EisCommand::Shutdown) | Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
        }
    }

    let serial = state.last_serial.max(state.converter.connection().serial());
    if state.emulating_pointer
        && let Some(dev) = &state.pointer_device
    {
        dev.device().stop_emulating(serial);
    }
    if state.emulating_keyboard
        && let Some(dev) = &state.keyboard_device
    {
        dev.device().stop_emulating(serial);
    }
    let _ = state.context.flush();
}
