//! 32-byte binary wire frame codec and JSON control payloads shared across
//! loopback WebSocket, iroh `ALPN_WINDOW`, Link Noise Mode 4, and Unix UDS
//! (design 240 §3.4–§3.5).

use bytes::{BufMut, Bytes, BytesMut};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::host::{ControlMode, WindowCapabilities, WindowInputEvent, WindowOpenReply};

/// Binary frame header wire format version (`1`).
pub const WIRE_VERSION: u8 = 1;
/// Fixed binary header size in bytes.
pub const HEADER_LEN: usize = 32;
/// Maximum permitted frame payload length (`8 MiB`).
pub const MAX_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
/// Maximum queued outbound video frames per subscriber before delta-drop backpressure (§3.6).
pub const MAX_QUEUED_FRAMES: usize = 3;

/// Standard close reason when the target native window was closed.
pub const REASON_WINDOW_CLOSED: &str = "window_closed";
/// Standard close reason when the owning application terminated.
pub const REASON_APP_QUIT: &str = "app_quit";
/// Standard close reason when the platform driver process exited unexpectedly.
pub const REASON_DRIVER_EXITED: &str = "driver_exited";
/// Standard close reason when access/policy was revoked.
pub const REASON_REVOKED: &str = "revoked";
/// Standard machine-readable error/state code when the host desktop session is locked
/// (e.g. Windows Winlogon lock screen or UAC Secure Desktop). Streaming resumes automatically
/// when the session is unlocked.
pub const ERROR_CODE_SESSION_LOCKED: &str = "session_locked";

/// Negotiated wire video codec (§3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum CodecKind {
    /// H.264 / AVC in 4-byte length-prefixed AVCC framing (`avc1`).
    Avc1,
    /// H.265 / HEVC in 4-byte length-prefixed HVCC framing (`hvc1`).
    Hvc1,
    /// Binary JPEG frames (`jpeg`).
    Jpeg,
}

/// Binary frame type discriminant (`header[1]`, §3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameType {
    /// `[codec_str_len: u8][codec_str: UTF-8][extradata: avcC/hvcC]` (`0x01`).
    VideoConfig = 0x01,
    /// IDR keyframe access unit in AVCC/HVCC framing (`0x02`).
    VideoKey = 0x02,
    /// P-frame access unit (IP-only, 0 B-frames) (`0x03`).
    VideoDelta = 0x03,
    /// Raw JPEG bytes fallback (`0x04`).
    JpegFrame = 0x04,
    /// UTF-8 JSON [`GeometryPayload`] (`0x05`).
    Geometry = 0x05,
    /// UTF-8 JSON [`ClosedPayload`] (`0x06`).
    Closed = 0x06,
    /// UTF-8 JSON [`ErrorPayload`] (`0x07`).
    Error = 0x07,
    /// UTF-8 JSON [`ClientControlMsg`] from client to server (`0x10`).
    ClientControl = 0x10,
}

impl FrameType {
    /// Raw wire byte discriminant.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// True for delta frames that may be dropped under sender backpressure.
    #[must_use]
    pub const fn is_video_delta(self) -> bool {
        matches!(self, Self::VideoDelta)
    }

    /// True for metadata/lifecycle frames that must not be dropped on queue overflow.
    #[must_use]
    pub const fn is_non_droppable(self) -> bool {
        matches!(
            self,
            Self::VideoConfig | Self::Geometry | Self::Closed | Self::Error | Self::ClientControl
        )
    }
}

impl TryFrom<u8> for FrameType {
    type Error = FrameError;

    fn try_from(value: u8) -> Result<Self, FrameError> {
        match value {
            0x01 => Ok(Self::VideoConfig),
            0x02 => Ok(Self::VideoKey),
            0x03 => Ok(Self::VideoDelta),
            0x04 => Ok(Self::JpegFrame),
            0x05 => Ok(Self::Geometry),
            0x06 => Ok(Self::Closed),
            0x07 => Ok(Self::Error),
            0x10 => Ok(Self::ClientControl),
            other => Err(FrameError::UnknownFrameType(other)),
        }
    }
}

/// Bitflags carried in `header[2..4]` (`u16 BE`, §3.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameFlags(pub u16);

impl FrameFlags {
    /// Empty flags (`0`).
    pub const NONE: Self = Self(0);
    /// `0x0001`: `hvc1` HEVC stream (`0` = `avc1`; ignored on `JpegFrame`).
    pub const CODEC_HEVC: u16 = 0x0001;
    /// `0x0002`: backing display scale > 1.0 (HiDPI).
    pub const HIDPI_2X: u16 = 0x0002;
    /// `0x0004`: streaming in-place without a virtual display.
    pub const DEGRADED_INPLACE: u16 = 0x0004;
    /// `0x0008`: currently in HID ("Take control") input mode.
    pub const CONTROL_HID: u16 = 0x0008;

    /// Construct from raw wire bits.
    #[must_use]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// Raw wire bits.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Test whether all bits in `mask` are set.
    #[must_use]
    pub const fn contains(self, mask: u16) -> bool {
        (self.0 & mask) == mask
    }

    /// Return a new [`FrameFlags`] with `mask` bits OR'd in.
    #[must_use]
    pub const fn with(self, mask: u16) -> Self {
        Self(self.0 | mask)
    }

    /// True when [`Self::CODEC_HEVC`] is set.
    #[must_use]
    pub const fn is_hevc(self) -> bool {
        self.contains(Self::CODEC_HEVC)
    }

    /// True when [`Self::HIDPI_2X`] is set.
    #[must_use]
    pub const fn is_hidpi_2x(self) -> bool {
        self.contains(Self::HIDPI_2X)
    }

    /// True when [`Self::DEGRADED_INPLACE`] is set.
    #[must_use]
    pub const fn is_degraded_inplace(self) -> bool {
        self.contains(Self::DEGRADED_INPLACE)
    }

    /// True when [`Self::CONTROL_HID`] is set.
    #[must_use]
    pub const fn is_control_hid(self) -> bool {
        self.contains(Self::CONTROL_HID)
    }
}

/// Errors returned while encoding or decoding binary wire frames.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// Input buffer shorter than the 32-byte header.
    #[error("truncated frame header: expected at least {HEADER_LEN} bytes, got {0}")]
    TruncatedHeader(usize),
    /// Unsupported wire version byte.
    #[error("unsupported frame wire version {0} (expected {WIRE_VERSION})")]
    UnsupportedVersion(u8),
    /// Unrecognized `frame_type` byte.
    #[error("unknown frame_type 0x{0:02x}")]
    UnknownFrameType(u8),
    /// Payload exceeds [`MAX_PAYLOAD_BYTES`] (`8 MiB`).
    #[error("frame payload length {0} exceeds maximum {MAX_PAYLOAD_BYTES}")]
    PayloadTooLarge(usize),
    /// Input buffer length does not match `HEADER_LEN + payload_len`.
    #[error("frame length mismatch: header declares {declared} payload bytes, buffer has {actual}")]
    PayloadLengthMismatch {
        /// Declared `payload_len` in the 32-byte header.
        declared: usize,
        /// Actual remaining payload bytes in the buffer.
        actual: usize,
    },
    /// Malformed `VideoConfig` binary payload.
    #[error("malformed VideoConfig payload: {0}")]
    InvalidVideoConfig(&'static str),
    /// JSON payload serialization or deserialization error.
    #[error("invalid JSON frame payload: {0}")]
    Json(#[from] serde_json::Error),
}

/// 32-byte fixed big-endian wire header (§3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Wire protocol version (always [`WIRE_VERSION`] = `1`).
    pub version: u8,
    /// Discriminant identifying the payload kind.
    pub frame_type: FrameType,
    /// Bitflags (`CODEC_HEVC`, `HIDPI_2X`, `DEGRADED_INPLACE`, `CONTROL_HID`).
    pub flags: FrameFlags,
    /// Monotonic GOP identifier (incremented on every IDR / stream reset).
    pub gop_id: u32,
    /// Monotonic frame sequence number.
    pub seq: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Encoded frame width in physical pixels.
    pub width_px: u16,
    /// Encoded frame height in physical pixels.
    pub height_px: u16,
    /// Window width in logical points.
    pub logical_w: u16,
    /// Window height in logical points.
    pub logical_h: u16,
    /// Byte length of the immediately following payload (`<= MAX_PAYLOAD_BYTES`).
    pub payload_len: u32,
}

impl FrameHeader {
    /// Construct a header with [`WIRE_VERSION`] and zeroed media fields for control/metadata frames.
    #[must_use]
    pub const fn control(frame_type: FrameType, payload_len: u32) -> Self {
        Self {
            version: WIRE_VERSION,
            frame_type,
            flags: FrameFlags::NONE,
            gop_id: 0,
            seq: 0,
            pts_us: 0,
            width_px: 0,
            height_px: 0,
            logical_w: 0,
            logical_h: 0,
            payload_len,
        }
    }

    /// Encode this header into its 32-byte big-endian wire representation.
    #[must_use]
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0] = self.version;
        out[1] = self.frame_type.as_u8();
        out[2..4].copy_from_slice(&self.flags.bits().to_be_bytes());
        out[4..8].copy_from_slice(&self.gop_id.to_be_bytes());
        out[8..12].copy_from_slice(&self.seq.to_be_bytes());
        out[12..20].copy_from_slice(&self.pts_us.to_be_bytes());
        out[20..22].copy_from_slice(&self.width_px.to_be_bytes());
        out[22..24].copy_from_slice(&self.height_px.to_be_bytes());
        out[24..26].copy_from_slice(&self.logical_w.to_be_bytes());
        out[26..28].copy_from_slice(&self.logical_h.to_be_bytes());
        out[28..32].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    /// Decode and validate a 32-byte big-endian header from the start of `bytes`.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() < HEADER_LEN {
            return Err(FrameError::TruncatedHeader(bytes.len()));
        }
        let version = bytes[0];
        if version != WIRE_VERSION {
            return Err(FrameError::UnsupportedVersion(version));
        }
        let frame_type = FrameType::try_from(bytes[1])?;
        let flags = FrameFlags::from_bits(u16::from_be_bytes([bytes[2], bytes[3]]));
        let gop_id = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let seq = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let pts_us = u64::from_be_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19],
        ]);
        let width_px = u16::from_be_bytes([bytes[20], bytes[21]]);
        let height_px = u16::from_be_bytes([bytes[22], bytes[23]]);
        let logical_w = u16::from_be_bytes([bytes[24], bytes[25]]);
        let logical_h = u16::from_be_bytes([bytes[26], bytes[27]]);
        let payload_len = u32::from_be_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
        if (payload_len as usize) > MAX_PAYLOAD_BYTES {
            return Err(FrameError::PayloadTooLarge(payload_len as usize));
        }
        Ok(Self {
            version,
            frame_type,
            flags,
            gop_id,
            seq,
            pts_us,
            width_px,
            height_px,
            logical_w,
            logical_h,
            payload_len,
        })
    }
}

/// Complete binary wire frame: validated [`FrameHeader`] plus ref-counted payload [`Bytes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// 32-byte header (its `payload_len` always equals `payload.len()`).
    pub header: FrameHeader,
    /// Raw payload bytes (`<= MAX_PAYLOAD_BYTES`).
    pub payload: Bytes,
}

impl Frame {
    /// Create a validated frame, setting `header.version = WIRE_VERSION` and `header.payload_len`.
    pub fn new(mut header: FrameHeader, payload: impl Into<Bytes>) -> Result<Self, FrameError> {
        let payload = payload.into();
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(FrameError::PayloadTooLarge(payload.len()));
        }
        header.version = WIRE_VERSION;
        header.payload_len = payload.len() as u32;
        Ok(Self { header, payload })
    }

    /// Encode header + payload into a contiguous [`Bytes`] buffer.
    #[must_use]
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(HEADER_LEN + self.payload.len());
        self.encode_into(&mut buf);
        buf.freeze()
    }

    /// Append encoded header + payload into `dst`.
    pub fn encode_into(&self, dst: &mut BytesMut) {
        let mut hdr = self.header;
        hdr.payload_len = self.payload.len() as u32;
        dst.put_slice(&hdr.encode());
        dst.put_slice(&self.payload);
    }

    /// Decode a complete frame from a byte slice (exact length check).
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        let header = FrameHeader::decode(bytes)?;
        let actual = bytes.len() - HEADER_LEN;
        let declared = header.payload_len as usize;
        if actual != declared {
            return Err(FrameError::PayloadLengthMismatch { declared, actual });
        }
        Ok(Self {
            header,
            payload: Bytes::copy_from_slice(&bytes[HEADER_LEN..]),
        })
    }

    /// Zero-copy decode of a complete frame from [`Bytes`].
    pub fn decode_bytes(bytes: Bytes) -> Result<Self, FrameError> {
        let header = FrameHeader::decode(&bytes)?;
        let actual = bytes.len() - HEADER_LEN;
        let declared = header.payload_len as usize;
        if actual != declared {
            return Err(FrameError::PayloadLengthMismatch { declared, actual });
        }
        Ok(Self {
            header,
            payload: bytes.slice(HEADER_LEN..),
        })
    }

    /// Construct a `VideoConfig (0x01)` frame.
    pub fn video_config(
        mut header: FrameHeader,
        cfg: &VideoConfigPayload,
    ) -> Result<Self, FrameError> {
        header.frame_type = FrameType::VideoConfig;
        Self::new(header, cfg.encode()?)
    }

    /// Construct a `Geometry (0x05)` frame.
    pub fn geometry(payload: &GeometryPayload) -> Result<Self, FrameError> {
        let bytes = serde_json::to_vec(payload)?;
        let mut header = FrameHeader::control(FrameType::Geometry, bytes.len() as u32);
        header.logical_w = payload.logical_w.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        header.logical_h = payload.logical_h.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        if payload.scale > 1.0 {
            header.flags = header.flags.with(FrameFlags::HIDPI_2X);
        }
        if payload.degraded_inplace {
            header.flags = header.flags.with(FrameFlags::DEGRADED_INPLACE);
        }
        if payload.control_mode == ControlMode::Hid {
            header.flags = header.flags.with(FrameFlags::CONTROL_HID);
        }
        Self::new(header, bytes)
    }

    /// Construct a `Closed (0x06)` frame.
    pub fn closed(reason: impl Into<String>) -> Result<Self, FrameError> {
        let bytes = serde_json::to_vec(&ClosedPayload {
            reason: reason.into(),
        })?;
        Self::new(
            FrameHeader::control(FrameType::Closed, bytes.len() as u32),
            bytes,
        )
    }

    /// Construct an `Error (0x07)` frame.
    pub fn error(message: impl Into<String>, recoverable: bool) -> Result<Self, FrameError> {
        Self::error_with_code(message, recoverable, None::<String>)
    }

    /// Construct an `Error (0x07)` frame carrying an optional machine-readable `code`.
    pub fn error_with_code(
        message: impl Into<String>,
        recoverable: bool,
        code: Option<impl Into<String>>,
    ) -> Result<Self, FrameError> {
        Self::from_error_payload(&ErrorPayload {
            message: message.into(),
            recoverable,
            code: code.map(Into::into),
        })
    }

    /// Construct an `Error (0x07)` frame from an existing [`ErrorPayload`].
    pub fn from_error_payload(payload: &ErrorPayload) -> Result<Self, FrameError> {
        let bytes = serde_json::to_vec(payload)?;
        Self::new(
            FrameHeader::control(FrameType::Error, bytes.len() as u32),
            bytes,
        )
    }

    /// Construct a recoverable `Error (0x07)` frame signalling that the host session is locked
    /// (`code = "session_locked"`) and streaming will resume automatically on unlock.
    pub fn session_locked(message: impl Into<String>) -> Result<Self, FrameError> {
        Self::error_with_code(message, true, Some(ERROR_CODE_SESSION_LOCKED))
    }

    /// Construct a `ClientControl (0x10)` frame.
    pub fn client_control(msg: &ClientControlMsg) -> Result<Self, FrameError> {
        let bytes = serde_json::to_vec(msg)?;
        Self::new(
            FrameHeader::control(FrameType::ClientControl, bytes.len() as u32),
            bytes,
        )
    }
}

/// Binary payload for `FrameType::VideoConfig (0x01)` (§3.4).
///
/// Wire layout: `[codec_str_len: u8][codec_str: UTF-8][extradata: avcC or hvcC bytes]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoConfigPayload {
    /// RFC 6381 codec string (e.g. `"avc1.640028"`, `"avc1.42E028"`, `"hvc1.1.6.L123.B0"`).
    pub codec: String,
    /// Raw ISO/IEC 14496-15 `avcC` or `hvcC` decoder configuration record bytes.
    pub extradata: Vec<u8>,
}

impl VideoConfigPayload {
    /// Encode to the wire binary representation.
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        if self.codec.is_empty() {
            return Err(FrameError::InvalidVideoConfig("empty codec string"));
        }
        let codec_len = u8::try_from(self.codec.len())
            .map_err(|_| FrameError::InvalidVideoConfig("codec string longer than 255 bytes"))?;
        let mut out = Vec::with_capacity(1 + self.codec.len() + self.extradata.len());
        out.push(codec_len);
        out.extend_from_slice(self.codec.as_bytes());
        out.extend_from_slice(&self.extradata);
        Ok(out)
    }

    /// Decode from the wire binary representation.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.is_empty() {
            return Err(FrameError::InvalidVideoConfig("empty payload"));
        }
        let codec_len = usize::from(bytes[0]);
        if codec_len == 0 {
            return Err(FrameError::InvalidVideoConfig("zero-length codec string"));
        }
        if bytes.len() < 1 + codec_len {
            return Err(FrameError::InvalidVideoConfig("truncated codec string"));
        }
        let codec = std::str::from_utf8(&bytes[1..1 + codec_len])
            .map_err(|_| FrameError::InvalidVideoConfig("non-UTF-8 codec string"))?
            .to_owned();
        let extradata = bytes[1 + codec_len..].to_vec();
        Ok(Self { codec, extradata })
    }
}

/// JSON payload for `FrameType::Geometry (0x05)` (§3.4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GeometryPayload {
    /// Current logical window width.
    pub logical_w: f64,
    /// Current logical window height.
    pub logical_h: f64,
    /// Window left origin in display logical coordinates.
    pub window_x: f64,
    /// Window top origin in display logical coordinates.
    pub window_y: f64,
    /// Display backing scale factor.
    pub scale: f32,
    /// True if the last resize was clamped by the OS or app.
    pub clamped: bool,
    /// Current window title.
    pub title: String,
    /// Whether the window is currently focused.
    pub focused: bool,
    /// Active input control mode.
    pub control_mode: ControlMode,
    /// True when streaming in-place without a virtual display.
    pub degraded_inplace: bool,
    /// Current unified capabilities.
    pub capabilities: WindowCapabilities,
}

/// JSON payload for `FrameType::Closed (0x06)` (§3.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ClosedPayload {
    /// Machine-readable close reason (`"window_closed"`, `"app_quit"`, `"driver_exited"`, `"revoked"`).
    pub reason: String,
}

/// JSON payload for `FrameType::Error (0x07)` (§3.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ErrorPayload {
    /// Human-readable error message.
    pub message: String,
    /// True when the stream may recover automatically (e.g. screen unlock / UAC dismissal).
    pub recoverable: bool,
    /// Optional machine-readable error/state code (e.g. [`ERROR_CODE_SESSION_LOCKED`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Point inside a window, as fractions of its bounds (origin top-left), where the host should
/// warp the real pointer after a [`ClientControlMsg::Focus`].
///
/// Values outside `0.0..=1.0` are clamped by the host; NaN falls back to `0.5`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PointerTarget {
    /// Horizontal fraction of the window width (`0.0` = left edge).
    pub x: f64,
    /// Vertical fraction of the window height (`0.0` = top edge).
    pub y: f64,
}

/// Client-to-server control message sent inside `FrameType::ClientControl (0x10)`
/// on loopback WS / Link Mode 4 and length-prefixed JSON on iroh `ALPN_WINDOW` (§3.5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientControlMsg {
    /// Deliver a pointer, scroll, or keyboard input event.
    Input {
        /// Input event payload.
        event: WindowInputEvent,
    },
    /// Request a best-effort native window resize in logical points.
    Resize {
        /// Requested logical width.
        width: f64,
        /// Requested logical height.
        height: f64,
    },
    /// Raise/focus the window, optionally popping it back to the primary display.
    Focus {
        /// When true, restore the window onto the main display before focusing.
        #[serde(default)]
        pop_out: bool,
        /// When set, also warp the host's real pointer to this point of the window after the
        /// raise, so the user's next click lands in it. Best-effort; absent means no movement.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warp_to: Option<PointerTarget>,
    },
    /// Switch between background `pid` and hardware-cursor `hid` control modes.
    ControlMode {
        /// Requested control mode.
        mode: ControlMode,
    },
    /// Request an immediate IDR keyframe from the video encoder.
    RequestIdr,
    /// Dynamically adjust stream capture/encode quality targets.
    Quality {
        /// Optional maximum pixel edge.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_edge: Option<u32>,
        /// Optional target frame rate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fps: Option<u32>,
        /// Optional backing scale factor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<u32>,
    },
}

/// Server-to-client control message sent on the iroh `ALPN_WINDOW` bidirectional
/// control stream (§3.7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ServerControlMsg {
    /// Geometry, title, focus, or capability update.
    Geometry(GeometryPayload),
    /// Stream terminated cleanly or because the target window/driver closed.
    Closed(ClosedPayload),
    /// Recoverable or fatal stream error.
    Error(ErrorPayload),
}

/// Handshake acknowledgement returned over Link Mode 4 and mesh `ALPN_WINDOW` (§3.7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(untagged)]
pub enum WindowOpenAck {
    /// Stream opened successfully.
    Ok {
        /// Always `true`.
        ok: bool,
        /// Negotiated stream metadata.
        reply: WindowOpenReply,
    },
    /// Stream open refused or failed.
    Err {
        /// Human-readable error message.
        error: String,
    },
}

impl WindowOpenAck {
    /// Construct a successful open acknowledgement.
    #[must_use]
    pub fn ok(reply: WindowOpenReply) -> Self {
        Self::Ok { ok: true, reply }
    }

    /// Construct a failed open acknowledgement.
    #[must_use]
    pub fn err(error: impl Into<String>) -> Self {
        Self::Err {
            error: error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{EncoderBackend, HostPlatform};

    #[test]
    fn focus_warp_to_round_trips_and_is_omitted_when_absent() {
        let with = ClientControlMsg::Focus {
            pop_out: false,
            warp_to: Some(PointerTarget { x: 0.5, y: 0.25 }),
        };
        let json = serde_json::to_value(&with).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"op":"focus","pop_out":false,"warp_to":{"x":0.5,"y":0.25}})
        );
        assert_eq!(
            serde_json::from_value::<ClientControlMsg>(json).unwrap(),
            with
        );

        let without = ClientControlMsg::Focus {
            pop_out: true,
            warp_to: None,
        };
        let json = serde_json::to_value(&without).unwrap();
        assert_eq!(json, serde_json::json!({"op":"focus","pop_out":true}));
        assert_eq!(
            serde_json::from_value::<ClientControlMsg>(json).unwrap(),
            without
        );
    }

    #[test]
    fn focus_parses_old_and_future_shapes() {
        let old: ClientControlMsg = serde_json::from_str(r#"{"op":"focus"}"#).unwrap();
        assert_eq!(
            old,
            ClientControlMsg::Focus {
                pop_out: false,
                warp_to: None
            }
        );
        let extra: ClientControlMsg = serde_json::from_str(
            r#"{"op":"focus","pop_out":true,"warp_to":{"x":1.0,"y":0.0},"future":[1,2]}"#,
        )
        .unwrap();
        assert_eq!(
            extra,
            ClientControlMsg::Focus {
                pop_out: true,
                warp_to: Some(PointerTarget { x: 1.0, y: 0.0 })
            }
        );
    }

    #[test]
    fn header_32_byte_big_endian_round_trip() {
        let hdr = FrameHeader {
            version: WIRE_VERSION,
            frame_type: FrameType::VideoKey,
            flags: FrameFlags::NONE
                .with(FrameFlags::CODEC_HEVC)
                .with(FrameFlags::HIDPI_2X)
                .with(FrameFlags::CONTROL_HID),
            gop_id: 0x0102_0304,
            seq: 0x0506_0708,
            pts_us: 0x1122_3344_5566_7788,
            width_px: 2560,
            height_px: 1440,
            logical_w: 1280,
            logical_h: 720,
            payload_len: 123_456,
        };
        let raw = hdr.encode();
        assert_eq!(raw.len(), 32);
        assert_eq!(raw[0], 1);
        assert_eq!(raw[1], 0x02);
        assert_eq!(u16::from_be_bytes([raw[2], raw[3]]), 0x000B);
        assert_eq!(&raw[4..8], &[0x01, 0x02, 0x03, 0x04]);
        assert_eq!(&raw[8..12], &[0x05, 0x06, 0x07, 0x08]);
        assert_eq!(
            &raw[12..20],
            &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]
        );
        assert_eq!(u16::from_be_bytes([raw[20], raw[21]]), 2560);
        assert_eq!(u16::from_be_bytes([raw[22], raw[23]]), 1440);
        assert_eq!(u16::from_be_bytes([raw[24], raw[25]]), 1280);
        assert_eq!(u16::from_be_bytes([raw[26], raw[27]]), 720);
        assert_eq!(
            u32::from_be_bytes([raw[28], raw[29], raw[30], raw[31]]),
            123_456
        );

        let decoded = FrameHeader::decode(&raw).unwrap();
        assert_eq!(decoded, hdr);
        assert!(decoded.flags.is_hevc());
        assert!(decoded.flags.is_hidpi_2x());
        assert!(!decoded.flags.is_degraded_inplace());
        assert!(decoded.flags.is_control_hid());
    }

    #[test]
    fn header_rejects_malformed_and_oversized() {
        assert!(matches!(
            FrameHeader::decode(&[0u8; 31]),
            Err(FrameError::TruncatedHeader(31))
        ));

        let mut bad_ver = FrameHeader::control(FrameType::VideoKey, 0).encode();
        bad_ver[0] = 2;
        assert!(matches!(
            FrameHeader::decode(&bad_ver),
            Err(FrameError::UnsupportedVersion(2))
        ));

        let mut bad_type = FrameHeader::control(FrameType::VideoKey, 0).encode();
        bad_type[1] = 0x99;
        assert!(matches!(
            FrameHeader::decode(&bad_type),
            Err(FrameError::UnknownFrameType(0x99))
        ));

        let mut oversized = FrameHeader::control(FrameType::VideoKey, 0).encode();
        let over = (MAX_PAYLOAD_BYTES as u32) + 1;
        oversized[28..32].copy_from_slice(&over.to_be_bytes());
        assert!(matches!(
            FrameHeader::decode(&oversized),
            Err(FrameError::PayloadTooLarge(_))
        ));

        let big = vec![0u8; MAX_PAYLOAD_BYTES + 1];
        assert!(matches!(
            Frame::new(FrameHeader::control(FrameType::VideoKey, 0), big),
            Err(FrameError::PayloadTooLarge(_))
        ));
    }

    #[test]
    fn frame_encode_decode_and_length_mismatch() {
        let frame = Frame::closed(REASON_WINDOW_CLOSED).unwrap();
        let wire = frame.encode();
        let decoded = Frame::decode_bytes(wire.clone()).unwrap();
        assert_eq!(decoded, frame);
        let closed: ClosedPayload = serde_json::from_slice(&decoded.payload).unwrap();
        assert_eq!(closed.reason, REASON_WINDOW_CLOSED);

        assert!(matches!(
            Frame::decode(&wire[..wire.len() - 1]),
            Err(FrameError::PayloadLengthMismatch { .. })
        ));
    }

    #[test]
    fn video_config_payload_round_trip() {
        let cfg = VideoConfigPayload {
            codec: "avc1.640028".to_owned(),
            extradata: vec![1, 0x64, 0x00, 0x28, 0xFF],
        };
        let raw = cfg.encode().unwrap();
        assert_eq!(raw[0], 11);
        assert_eq!(&raw[1..12], b"avc1.640028");
        let back = VideoConfigPayload::decode(&raw).unwrap();
        assert_eq!(back, cfg);

        assert!(VideoConfigPayload::decode(&[]).is_err());
        assert!(VideoConfigPayload::decode(&[5, b'a', b'b']).is_err());
    }

    #[test]
    fn client_control_and_geometry_json_match_contract() {
        let msg = ClientControlMsg::Resize {
            width: 1024.0,
            height: 768.0,
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "op": "resize", "width": 1024.0, "height": 768.0 })
        );
        assert_eq!(serde_json::from_value::<ClientControlMsg>(v).unwrap(), msg);

        let idr = ClientControlMsg::RequestIdr;
        assert_eq!(
            serde_json::to_value(&idr).unwrap(),
            serde_json::json!({ "op": "request_idr" })
        );

        let geom = GeometryPayload {
            logical_w: 800.0,
            logical_h: 600.0,
            window_x: 100.0,
            window_y: 50.0,
            scale: 2.0,
            clamped: true,
            title: "TextEdit".to_owned(),
            focused: false,
            control_mode: ControlMode::Pid,
            degraded_inplace: false,
            capabilities: WindowCapabilities {
                background_input: true,
                resize: true,
                virtual_display: true,
                take_control: true,
                encoder: EncoderBackend::Videotoolbox,
                platform: HostPlatform::Macos,
            },
        };
        let f = Frame::geometry(&geom).unwrap();
        assert!(f.header.flags.is_hidpi_2x());
        assert!(!f.header.flags.is_control_hid());
        let decoded: GeometryPayload = serde_json::from_slice(&f.payload).unwrap();
        assert_eq!(decoded, geom);
    }

    #[test]
    fn error_payload_code_round_trip_and_legacy_compat() {
        // Legacy error frame omits `"code"` on the wire and deserializes with `code: None`.
        let plain = Frame::error("transient fault", true).unwrap();
        let plain_val: serde_json::Value = serde_json::from_slice(&plain.payload).unwrap();
        assert_eq!(
            plain_val,
            serde_json::json!({ "message": "transient fault", "recoverable": true })
        );
        let decoded_legacy: ErrorPayload =
            serde_json::from_str(r#"{"message":"old host","recoverable":false}"#).unwrap();
        assert_eq!(
            decoded_legacy,
            ErrorPayload {
                message: "old host".to_owned(),
                recoverable: false,
                code: None,
            }
        );

        // Session locked frame sets recoverable=true and code="session_locked".
        let locked = Frame::session_locked(
            "P50 is locked — unlock it to view; the view resumes automatically",
        )
        .unwrap();
        assert_eq!(locked.header.frame_type, FrameType::Error);
        assert!(locked.header.frame_type.is_non_droppable());
        let decoded_locked: ErrorPayload = serde_json::from_slice(&locked.payload).unwrap();
        assert_eq!(
            decoded_locked,
            ErrorPayload {
                message: "P50 is locked — unlock it to view; the view resumes automatically"
                    .to_owned(),
                recoverable: true,
                code: Some(ERROR_CODE_SESSION_LOCKED.to_owned()),
            }
        );
        let reencoded = Frame::from_error_payload(&decoded_locked).unwrap();
        assert_eq!(reencoded.payload, locked.payload);
    }
}
