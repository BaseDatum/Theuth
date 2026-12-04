//! PipeWire capture thread (`pipewire 0.10` + `pipewire::spa`) consuming
//! `SPA_DATA_MemFd` / `SPA_DATA_MemPtr` / `SPA_DATA_DmaBuf` buffers from Wayland
//! `ScreenCast` portal or Mutter `RecordVirtual` node IDs (design 240 §2.0, §5).

use std::io::Cursor;
use std::os::fd::{OwnedFd, RawFd};
use std::ptr;
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use pipewire as pw;
use pipewire::properties::properties;
use pipewire::spa;
use pipewire::spa::buffer::DataType;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::format_utils;
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Pod, Value};
use pipewire::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};

use crate::host::HostError;
use crate::linux::encoder::{PixelFormat, RawFrame};

enum PwControl {
    Quit,
}

/// Handle to a running PipeWire capture thread.
pub struct PipeWireCapture {
    ctrl_tx: pw::channel::Sender<PwControl>,
    /// Channel delivering captured [`RawFrame`]s (bounded so slow encoders drop stale frames).
    pub frames_rx: std_mpsc::Receiver<RawFrame>,
    thread: Option<JoinHandle<()>>,
}

impl PipeWireCapture {
    /// Start a dedicated PipeWire `MainLoopRc` thread connected to `pw_fd` (from
    /// `ScreenCast.OpenPipeWireRemote`) or the default session PipeWire daemon (`None`),
    /// targeting PipeWire `node_id`.
    pub fn start(pw_fd: Option<OwnedFd>, node_id: u32, fps: u32) -> Result<Self, HostError> {
        let (ctrl_tx, ctrl_rx) = pw::channel::channel::<PwControl>();
        let (frames_tx, frames_rx) = std_mpsc::sync_channel::<RawFrame>(2);
        let (init_tx, init_rx) = std_mpsc::channel::<Result<(), String>>();

        let thread = thread::Builder::new()
            .name(format!("winstream-pw-{node_id}"))
            .spawn(move || {
                run_pipewire_loop(pw_fd, node_id, fps, ctrl_rx, frames_tx, init_tx);
            })
            .map_err(|e| HostError::Other(format!("spawn PipeWire thread: {e}")))?;

        match init_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                ctrl_tx,
                frames_rx,
                thread: Some(thread),
            }),
            Ok(Err(msg)) => {
                let _ = thread.join();
                Err(HostError::Unavailable(format!(
                    "PipeWire stream init failed: {msg}"
                )))
            }
            Err(_) => {
                let _ = ctrl_tx.send(PwControl::Quit);
                let _ = thread.join();
                Err(HostError::Unavailable(
                    "timed out initializing PipeWire capture stream".to_owned(),
                ))
            }
        }
    }

    /// Stop the PipeWire main loop and join its thread.
    pub fn stop(&mut self) {
        let _ = self.ctrl_tx.send(PwControl::Quit);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for PipeWireCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct StreamUserData {
    format: VideoInfoRaw,
    has_format: bool,
    start: Instant,
    frames_tx: std_mpsc::SyncSender<RawFrame>,
}

fn run_pipewire_loop(
    pw_fd: Option<OwnedFd>,
    node_id: u32,
    fps: u32,
    ctrl_rx: pw::channel::Receiver<PwControl>,
    frames_tx: std_mpsc::SyncSender<RawFrame>,
    init_tx: std_mpsc::Sender<Result<(), String>>,
) {
    pw::init();

    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(m) => m,
        Err(e) => {
            let _ = init_tx.send(Err(format!("MainLoopRc::new: {e}")));
            return;
        }
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(c) => c,
        Err(e) => {
            let _ = init_tx.send(Err(format!("ContextRc::new: {e}")));
            return;
        }
    };
    let core = match pw_fd {
        Some(fd) => context.connect_fd_rc(fd, None),
        None => context.connect_rc(None),
    };
    let core = match core {
        Ok(c) => c,
        Err(e) => {
            let _ = init_tx.send(Err(format!("PipeWire connect: {e}")));
            return;
        }
    };

    let mainloop_quit = mainloop.clone();
    let _ctrl_attached = ctrl_rx.attach(mainloop.loop_(), move |msg| match msg {
        PwControl::Quit => mainloop_quit.quit(),
    });

    let stream = match pw::stream::StreamBox::new(
        &core,
        "theuth-window-capture",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    ) {
        Ok(s) => s,
        Err(e) => {
            let _ = init_tx.send(Err(format!("StreamBox::new: {e}")));
            return;
        }
    };

    let user_data = StreamUserData {
        format: VideoInfoRaw::default(),
        has_format: false,
        start: Instant::now(),
        frames_tx,
    };

    let mainloop_on_err = mainloop.clone();
    let listener = stream
        .add_local_listener_with_user_data(user_data)
        .state_changed(move |_, _, _old, new| {
            if matches!(new, pw::stream::StreamState::Error(_)) {
                mainloop_on_err.quit();
            }
        })
        .param_changed(|_, data, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
                return;
            };
            if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
                return;
            }
            if data.format.parse(param).is_ok() {
                data.has_format = true;
            }
        })
        .process(|stream, data| {
            if !data.has_format {
                let _ = stream.dequeue_buffer();
                return;
            }
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let width = data.format.size().width;
            let height = data.format.size().height;
            if width == 0 || height == 0 {
                return;
            }

            let pixel_fmt = match data.format.format() {
                VideoFormat::RGBx | VideoFormat::RGBA => PixelFormat::Rgba,
                _ => PixelFormat::Bgra,
            };

            let d = &mut datas[0];
            let chunk_size = d.chunk().size() as usize;
            let chunk_offset = d.chunk().offset() as usize;
            let raw_stride = d.chunk().stride();
            let stride = if raw_stride > 0 {
                raw_stride as u32
            } else {
                width * 4
            };
            if chunk_size == 0 {
                return;
            }

            let data_type = d.type_();
            let fd = d.fd();
            let pixels = if let Some(slice) = d.data() {
                let end = chunk_offset.saturating_add(chunk_size).min(slice.len());
                if chunk_offset < end {
                    Some(slice[chunk_offset..end].to_vec())
                } else {
                    None
                }
            } else if data_type == DataType::MemFd || data_type == DataType::DmaBuf {
                mmap_read_fd(fd, chunk_offset, chunk_size)
            } else {
                None
            };

            if let Some(bytes) = pixels {
                let frame = RawFrame {
                    width,
                    height,
                    stride,
                    format: pixel_fmt,
                    data: bytes,
                    pts_us: data.start.elapsed().as_micros() as u64,
                    logical_w: f64::from(width),
                    logical_h: f64::from(height),
                };
                // Non-blocking send: drop if encoder thread is busy so PipeWire never stalls.
                let _ = data.frames_tx.try_send(frame);
            }
        })
        .register();

    let _listener = match listener {
        Ok(l) => l,
        Err(e) => {
            let _ = init_tx.send(Err(format!("stream listener register: {e}")));
            return;
        }
    };

    let target_fps = fps.clamp(1, 120);
    let format_obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1280,
                height: 720,
            },
            Rectangle {
                width: 1,
                height: 1,
            },
            Rectangle {
                width: 4096,
                height: 4096,
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction {
                num: target_fps,
                denom: 1,
            },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 120, denom: 1 }
        ),
    );

    let Ok(values) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(format_obj))
    else {
        let _ = init_tx.send(Err("failed to serialize SPA EnumFormat pod".to_owned()));
        return;
    };
    let pod_bytes = values.0.into_inner();
    let Some(pod) = Pod::from_bytes(&pod_bytes) else {
        let _ = init_tx.send(Err("invalid SPA EnumFormat pod".to_owned()));
        return;
    };
    let mut params = [pod];

    if let Err(e) = stream.connect(
        Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    ) {
        let _ = init_tx.send(Err(format!("stream.connect(node={node_id}): {e}")));
        return;
    }

    let _ = init_tx.send(Ok(()));
    mainloop.run();
}

/// Safely `mmap` a PipeWire `MemFd` or CPU-mappable linear `DmaBuf` fd when `MAP_BUFFERS` did not
/// pre-map it, copy `[offset..offset+size]`, and `munmap`.
fn mmap_read_fd(fd: RawFd, offset: usize, size: usize) -> Option<Vec<u8>> {
    if fd < 0 || size == 0 {
        return None;
    }
    let map_len = offset.checked_add(size)?;
    // SAFETY: read-only private mapping of the PipeWire buffer fd; unmapped immediately after copy.
    let mapped = unsafe {
        libc::mmap(
            ptr::null_mut(),
            map_len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if mapped == libc::MAP_FAILED || mapped.is_null() {
        return None;
    }
    // SAFETY: `mapped` covers `map_len >= offset + size` readable bytes.
    let out = unsafe {
        let base = mapped.cast::<u8>().add(offset);
        std::slice::from_raw_parts(base, size).to_vec()
    };
    // SAFETY: matching `munmap` for the mapping created above.
    unsafe {
        libc::munmap(mapped, map_len);
    }
    Some(out)
}
