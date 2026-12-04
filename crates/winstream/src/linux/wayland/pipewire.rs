//! PipeWire capture thread (`pipewire 0.10` + `pipewire::spa`) consuming
//! `SPA_DATA_MemFd` / `SPA_DATA_MemPtr` / `SPA_DATA_DmaBuf` buffers from Wayland
//! `ScreenCast` portal or Mutter `RecordVirtual` node IDs (design 240 §2.0, §5).

use std::io::Cursor;
use std::os::fd::{OwnedFd, RawFd};
use std::ptr;
use std::sync::Once;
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
use pipewire::spa::pod::{Object, Pod, Property, PropertyFlags, Value};
use pipewire::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};

use crate::host::HostError;
use crate::linux::encoder::{PixelFormat, RawFrame};

/// Linear (untiled) DRM format modifier (`DRM_FORMAT_MOD_LINEAR = 0`).
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
/// `SPA_VIDEO_FLAG_MODIFIER` (`1 << 2`), set when `VideoInfoRaw::modifier()` is active.
const SPA_VIDEO_FLAG_MODIFIER: u32 = 1 << 2;
/// `SPA_PARAM_BUFFERS_dataType` property key in `SPA_TYPE_OBJECT_ParamBuffers`.
const SPA_PARAM_BUFFERS_DATA_TYPE: u32 = 6;

/// Linux `DMA_BUF_IOCTL_SYNC` (`_IOW('b', 0, struct dma_buf_sync)`).
const DMA_BUF_IOCTL_SYNC: u32 = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_START: u64 = 0 << 2;
const DMA_BUF_SYNC_END: u64 = 1 << 2;

static PW_INIT: Once = Once::new();

fn ensure_pw_init() {
    PW_INIT.call_once(|| {
        pw::init();
    });
}

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

fn dma_buf_sync(fd: RawFd, flags: u64) -> bool {
    if fd < 0 {
        return false;
    }
    let sync = DmaBufSync { flags };
    // SAFETY: `DMA_BUF_IOCTL_SYNC` expects a pointer to `struct dma_buf_sync`.
    unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as libc::Ioctl, &sync) == 0 }
}

/// True when a `DataType::DmaBuf` frame can be read linearly on the CPU.
#[must_use]
const fn is_cpu_readable_dmabuf(has_modifier: bool, modifier: u64) -> bool {
    !has_modifier || modifier == DRM_FORMAT_MOD_LINEAR
}

/// Serialize a `ParamType::Buffers` SPA pod restricting PipeWire buffer data types.
fn build_buffers_param_pod(allow_linear_dmabuf: bool) -> Option<Vec<u8>> {
    let mut mask = (1i32 << DataType::MemFd.as_raw()) | (1i32 << DataType::MemPtr.as_raw());
    if allow_linear_dmabuf {
        mask |= 1i32 << DataType::DmaBuf.as_raw();
    }
    let obj = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![Property::new(SPA_PARAM_BUFFERS_DATA_TYPE, Value::Int(mask))],
    };
    let serialized = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj)).ok()?;
    Some(serialized.0.into_inner())
}

/// Serialize an `EnumFormat` SPA pod for raw 32-bit video, optionally constraining
/// `FormatProperties::VideoModifier` to `DRM_FORMAT_MOD_LINEAR`.
fn build_format_param_pod(target_fps: u32, with_linear_modifier: bool) -> Option<Vec<u8>> {
    let mut format_obj = spa::pod::object!(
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
    if with_linear_modifier {
        format_obj.properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY,
            value: Value::Long(DRM_FORMAT_MOD_LINEAR as i64),
        });
    }
    let serialized =
        PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(format_obj)).ok()?;
    Some(serialized.0.into_inner())
}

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
    has_modifier: bool,
    modifier: u64,
    warned_nonlinear: bool,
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
    ensure_pw_init();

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
        has_modifier: false,
        modifier: DRM_FORMAT_MOD_LINEAR,
        warned_nonlinear: false,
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
        .param_changed(|stream, data, id, param| {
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
                data.has_modifier = (data.format.flags().bits() & SPA_VIDEO_FLAG_MODIFIER) != 0;
                data.modifier = data.format.modifier();
                data.warned_nonlinear = false;

                // Advertise ParamType::Buffers restricted to CPU-readable MemFd/MemPtr
                // (allowing DmaBuf only when DRM_FORMAT_MOD_LINEAR was explicitly negotiated).
                let allow_linear_dmabuf =
                    data.has_modifier && data.modifier == DRM_FORMAT_MOD_LINEAR;
                if let Some(buf_bytes) = build_buffers_param_pod(allow_linear_dmabuf)
                    && let Some(buf_pod) = Pod::from_bytes(&buf_bytes)
                {
                    let mut buf_params = [buf_pod];
                    let _ = stream.update_params(&mut buf_params);
                }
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
            let is_dmabuf = data_type == DataType::DmaBuf;
            if is_dmabuf && !is_cpu_readable_dmabuf(data.has_modifier, data.modifier) {
                if !data.warned_nonlinear {
                    data.warned_nonlinear = true;
                    tracing::warn!(
                        modifier = format_args!("{:#x}", data.modifier),
                        "skipping non-linear PipeWire DMA-BUF on CPU capture path"
                    );
                }
                return;
            }

            let fd = d.fd();
            let pixels = if let Some(slice) = d.data() {
                let end = chunk_offset.saturating_add(chunk_size).min(slice.len());
                if chunk_offset < end {
                    if is_dmabuf {
                        if dma_buf_sync(fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ) {
                            let copied = slice[chunk_offset..end].to_vec();
                            let _ = dma_buf_sync(fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
                            Some(copied)
                        } else {
                            None
                        }
                    } else {
                        Some(slice[chunk_offset..end].to_vec())
                    }
                } else {
                    None
                }
            } else if data_type == DataType::MemFd || is_dmabuf {
                mmap_read_fd(fd, chunk_offset, chunk_size, is_dmabuf)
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
    // Prefer SHM (MemFd/MemPtr, no modifier); offer linear-modifier DMA-BUF as secondary fallback.
    let Some(shm_pod_bytes) = build_format_param_pod(target_fps, false) else {
        let _ = init_tx.send(Err("failed to serialize SPA SHM EnumFormat pod".to_owned()));
        return;
    };
    let Some(linear_dmabuf_pod_bytes) = build_format_param_pod(target_fps, true) else {
        let _ = init_tx.send(Err(
            "failed to serialize SPA linear DMA-BUF EnumFormat pod".to_owned()
        ));
        return;
    };
    let (Some(shm_pod), Some(linear_dmabuf_pod)) = (
        Pod::from_bytes(&shm_pod_bytes),
        Pod::from_bytes(&linear_dmabuf_pod_bytes),
    ) else {
        let _ = init_tx.send(Err("invalid SPA EnumFormat pod".to_owned()));
        return;
    };
    let mut params = [shm_pod, linear_dmabuf_pod];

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
/// pre-map it, verifying `fstat(fd).st_size >= offset + size` (preventing `SIGBUS`), bracketing
/// DMA-BUF reads with `DMA_BUF_IOCTL_SYNC`, copying `[offset..offset+size]`, and `munmap`ping.
fn mmap_read_fd(fd: RawFd, offset: usize, size: usize, is_dmabuf: bool) -> Option<Vec<u8>> {
    if fd < 0 || size == 0 {
        return None;
    }
    let map_len = offset.checked_add(size)?;

    // Validate backing fd size before mmap/read so a truncated or non-mappable buffer never SIGBUSes.
    // SAFETY: zero-initialized `libc::stat` filled by `fstat(fd, &mut st)`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd >= 0` checked above and `st` is valid writable memory.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return None;
    }
    let file_size = usize::try_from(st.st_size).ok()?;
    if file_size < map_len {
        return None;
    }

    // SAFETY: read-only mapping of the validated PipeWire buffer fd; unmapped immediately after copy.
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

    if is_dmabuf && !dma_buf_sync(fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ) {
        // SAFETY: matching `munmap` on sync failure.
        unsafe {
            libc::munmap(mapped, map_len);
        }
        return None;
    }

    // SAFETY: `file_size >= map_len == offset + size`, so `mapped[offset..offset+size]` is readable.
    let out = unsafe {
        let base = mapped.cast::<u8>().add(offset);
        std::slice::from_raw_parts(base, size).to_vec()
    };

    if is_dmabuf {
        let _ = dma_buf_sync(fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
    }

    // SAFETY: matching `munmap` for the mapping created above.
    unsafe {
        libc::munmap(mapped, map_len);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;

    use super::*;

    #[test]
    fn mmap_read_fd_validates_fstat_size_and_reads_offset_slice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("buf.bin");
        let mut file = std::fs::File::create(&path).expect("create");
        file.write_all(&[10, 20, 30, 40, 50, 60, 70, 80])
            .expect("write");
        file.sync_all().expect("sync");
        drop(file);

        let ro = std::fs::File::open(&path).expect("open");
        let fd = ro.as_raw_fd();

        // Valid offset + size succeeds.
        assert_eq!(mmap_read_fd(fd, 2, 4, false), Some(vec![30, 40, 50, 60]));
        // Exact EOF boundary succeeds.
        assert_eq!(
            mmap_read_fd(fd, 0, 8, false),
            Some(vec![10, 20, 30, 40, 50, 60, 70, 80])
        );
        // Undersized file (offset + size > st_size) is rejected instead of SIGBUSing.
        assert_eq!(mmap_read_fd(fd, 4, 5, false), None);
        assert_eq!(mmap_read_fd(fd, 0, 9, false), None);
        // Invalid args rejected cleanly.
        assert_eq!(mmap_read_fd(-1, 0, 4, false), None);
        assert_eq!(mmap_read_fd(fd, 0, 0, false), None);
        assert_eq!(mmap_read_fd(fd, usize::MAX, 1, false), None);
    }

    #[test]
    fn cpu_readable_dmabuf_rejects_tiled_modifiers() {
        assert!(is_cpu_readable_dmabuf(false, 0));
        assert!(is_cpu_readable_dmabuf(true, DRM_FORMAT_MOD_LINEAR));
        // Intel X-tiled / AMD DCC / DRM_FORMAT_MOD_INVALID must be rejected on CPU read path.
        assert!(!is_cpu_readable_dmabuf(true, 0x0100_0000_0000_0001));
        assert!(!is_cpu_readable_dmabuf(true, 0x00ff_ffff_ffff_ffff));
    }

    #[test]
    fn buffers_and_format_pods_serialize_cleanly() {
        let shm_bufs = build_buffers_param_pod(false).expect("shm buffers pod");
        assert!(Pod::from_bytes(&shm_bufs).is_some());

        let linear_bufs = build_buffers_param_pod(true).expect("linear dmabuf buffers pod");
        assert!(Pod::from_bytes(&linear_bufs).is_some());

        let fmt_shm = build_format_param_pod(60, false).expect("shm format pod");
        assert!(Pod::from_bytes(&fmt_shm).is_some());

        let fmt_linear = build_format_param_pod(60, true).expect("linear format pod");
        assert!(Pod::from_bytes(&fmt_linear).is_some());
    }
}
