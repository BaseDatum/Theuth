//! The engine ⇄ `theuth-netcapd` protocol (design 251 C4).
//!
//! Every message is `u32 LE length` (of the rest, 1..=[`MAX_MESSAGE`]) + `u8 kind` + payload:
//! - kind [`KIND_CONTROL`] (1): UTF-8 JSON [`Control`] — a client [`Request`], a helper [`Response`] or [`Event`];
//! - kind [`KIND_FRAME`] (2): a captured [`Frame`], binary little-endian header then the frame bytes;
//! - kind [`KIND_RECORD`] (3): a Windows ETW [`Record`], UTF-8 JSON.
//!
//! JSON enums are internally tagged by `"type"` in `snake_case`: a request is
//! `{"type":"request","id":1,"op":{"type":"hello","proto":1,"client":"t 2.49"}}`.
//! Decoding never trusts a length: oversize, truncated and malformed input is an error, never a panic.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Protocol version spoken by this crate (`hello.proto`).
pub const PROTO_VERSION: u32 = 1;
/// Largest `length` (kind byte + payload): 4 MiB.
pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;
/// Most concurrent captures a helper runs.
pub const MAX_CAPTURES: usize = 4;
/// Kind byte of a [`Control`] message.
pub const KIND_CONTROL: u8 = 1;
/// Kind byte of a [`Frame`].
pub const KIND_FRAME: u8 = 2;
/// Kind byte of a [`Record`].
pub const KIND_RECORD: u8 = 3;
/// Link type of macOS PKTAP frames (per-packet pid and command name).
pub const DLT_PKTAP: u16 = 258;
/// Fixed part of a frame header: ts u64, capture_id u32, linktype u16, iface_idx u16, orig_len u32, pid i32,
/// comm_len u8.
pub const FRAME_HEADER: usize = 8 + 4 + 2 + 2 + 4 + 4 + 1;

/// A protocol error.
#[derive(Debug)]
pub enum ProtoError {
    /// The transport failed.
    Io(io::Error),
    /// `length` is 0 or over [`MAX_MESSAGE`], or a message to encode would be.
    Size(usize),
    /// The message ended before its declared content.
    Truncated(&'static str),
    /// An unknown kind byte.
    Kind(u8),
    /// A JSON payload did not parse as the expected type.
    Json(serde_json::Error),
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "netcap transport: {e}"),
            Self::Size(n) => write!(f, "netcap message of {n} bytes outside 1..={MAX_MESSAGE}"),
            Self::Truncated(what) => write!(f, "netcap message truncated in {what}"),
            Self::Kind(k) => write!(f, "netcap message kind {k} unknown"),
            Self::Json(e) => write!(f, "netcap JSON payload: {e}"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<io::Error> for ProtoError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<serde_json::Error> for ProtoError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

/// One message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// Kind 1.
    Control(Control),
    /// Kind 2.
    Frame(Frame),
    /// Kind 3.
    Record(Record),
}

/// A kind-1 JSON message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// Client → helper.
    Request(Request),
    /// Helper → client, one per request (same `id`).
    Response(Response),
    /// Helper → client, unsolicited.
    Event(Event),
}

/// Client → helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Echoed in the response.
    pub id: u64,
    /// What to do.
    pub op: Op,
}

/// A request's operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Op {
    /// First request; result [`Hello`].
    Hello {
        /// Client's [`PROTO_VERSION`].
        proto: u32,
        /// Client name and version, for the helper's log.
        client: String,
    },
    /// Result `Vec<`[`Iface`]`>`.
    ListIfaces,
    /// Start a capture; result `{}`, then an [`EventKind::Started`] event and frames/records.
    Start(Start),
    /// Stop a capture; always answered.
    Stop {
        /// The capture.
        capture_id: u32,
    },
    /// Result [`Status`].
    Status,
}

/// `start` parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Start {
    /// Client-chosen id, unique per connection.
    pub capture_id: u32,
    /// What to stream.
    pub stream: Stream,
    /// Interface name; `None` = the backend's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iface: Option<String>,
    /// BPF filter (packet streams).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpf: Option<String>,
    /// Bytes kept per packet.
    pub snaplen: u32,
    /// Attribute packets to processes where the backend can (macOS: stream PKTAP frames).
    pub want_pid: bool,
    /// Backend name from [`Hello::backends`]; `None` = the helper's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

/// What a capture streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Kind-2 frames.
    Packets,
    /// Kind-3 records from `Microsoft-Windows-DNS-Client`.
    EtwDns,
    /// Kind-3 records from `Microsoft-Windows-Kernel-Network`.
    EtwNet,
}

/// How a backend attributes packets to processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PidMode {
    /// Every frame carries its pid.
    PerPacket,
    /// Per flow.
    PerFlow,
    /// Not at all.
    None,
}

/// Helper → client, answering one [`Request`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// The request's id.
    pub id: u64,
    /// Whether the op succeeded.
    pub ok: bool,
    /// The op's result (`null` on failure, except a `hello` version mismatch, which still carries [`Hello`]).
    #[serde(default)]
    pub result: Value,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `hello` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    /// Helper's [`PROTO_VERSION`]; a mismatch means "helper needs update".
    pub proto: u32,
    /// Helper version.
    pub version: String,
    /// `macos` | `windows` | `linux`.
    pub os: String,
    /// Capture backends available.
    pub backends: Vec<Backend>,
}

/// One capture backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backend {
    /// `bpf`, `pktap`, `af_packet`, `pktmon`, `npcap`, `windivert`, `etw`.
    pub name: String,
    /// Streams it can produce.
    pub streams: Vec<Stream>,
    /// Process attribution.
    pub pid: PidMode,
}

/// `list_ifaces` item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Iface {
    /// OS name (`en0`, `eth0`, `\Device\NPF_{…}`).
    pub name: String,
    /// Friendly description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// DLT link type.
    pub linktype: u16,
    /// Addresses as text.
    #[serde(default)]
    pub addrs: Vec<String>,
    /// Up.
    pub up: bool,
}

/// `status` result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// Running captures.
    pub captures: Vec<CaptureStatus>,
}

/// One running capture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureStatus {
    /// The capture.
    pub capture_id: u32,
    /// Packets delivered.
    pub packets: u64,
    /// Bytes delivered.
    pub bytes: u64,
    /// Packets dropped (kernel + helper).
    pub drops: u64,
    /// Backend name.
    pub backend: String,
}

/// Helper → client, unsolicited.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The capture.
    pub capture_id: u32,
    /// What happened.
    pub event: EventKind,
    /// Details (backend, iface, counts, error text).
    #[serde(default)]
    pub detail: Value,
}

/// [`Event::event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Capture running.
    Started,
    /// Capture ended (stop, duration, client gone, error).
    Stopped,
    /// Packets were dropped since the last such event.
    Dropped,
    /// The backend failed.
    Error,
}

/// A captured frame (kind 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Capture time, unix ns.
    pub ts_unix_ns: u64,
    /// The capture.
    pub capture_id: u32,
    /// DLT link type of `data` ([`DLT_PKTAP`] on macOS with `want_pid`).
    pub linktype: u16,
    /// Index into the capture's interfaces.
    pub iface_idx: u16,
    /// Length on the wire (≥ `data.len()` when truncated by snaplen).
    pub orig_len: u32,
    /// Process id, when the backend knows it (`-1` on the wire otherwise).
    pub pid: Option<u32>,
    /// Process command name, ≤ 255 bytes (empty when unknown).
    pub comm: String,
    /// The frame bytes.
    pub data: Vec<u8>,
}

/// A Windows ETW record (kind 3): TDH properties decoded to strings/numbers, interpreted by the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The capture (`etw_dns` / `etw_net` stream).
    pub capture_id: u32,
    /// Provider name.
    pub provider: String,
    /// Event id.
    pub event_id: u16,
    /// Event time, unix ns.
    pub ts_unix_ns: u64,
    /// Process id from the event header.
    pub pid: u32,
    /// Properties by name.
    #[serde(default)]
    pub props: BTreeMap<String, PropValue>,
}

/// A decoded ETW property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PropValue {
    /// Unsigned integer.
    UInt(u64),
    /// Signed integer.
    Int(i64),
    /// Floating point.
    Float(f64),
    /// Text (addresses, names, GUIDs).
    Str(String),
}

/// Encode `msg` as one length-prefixed message.
pub fn encode(msg: &Message) -> Result<Vec<u8>, ProtoError> {
    let mut out = vec![0u8; 4];
    match msg {
        Message::Control(c) => {
            out.push(KIND_CONTROL);
            serde_json::to_writer(&mut out, c)?;
        }
        Message::Record(r) => {
            out.push(KIND_RECORD);
            serde_json::to_writer(&mut out, r)?;
        }
        Message::Frame(f) => {
            out.push(KIND_FRAME);
            let mut comm = f.comm.as_bytes();
            if comm.len() > 255 {
                let mut end = 255;
                while !f.comm.is_char_boundary(end) {
                    end -= 1;
                }
                comm = &comm[..end];
            }
            out.extend_from_slice(&f.ts_unix_ns.to_le_bytes());
            out.extend_from_slice(&f.capture_id.to_le_bytes());
            out.extend_from_slice(&f.linktype.to_le_bytes());
            out.extend_from_slice(&f.iface_idx.to_le_bytes());
            out.extend_from_slice(&f.orig_len.to_le_bytes());
            let pid = f.pid.and_then(|p| i32::try_from(p).ok()).unwrap_or(-1);
            out.extend_from_slice(&pid.to_le_bytes());
            out.push(comm.len() as u8);
            out.extend_from_slice(comm);
            out.extend_from_slice(&f.data);
        }
    }
    let len = out.len() - 4;
    if len > MAX_MESSAGE {
        return Err(ProtoError::Size(len));
    }
    out[..4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(out)
}

/// Decode the first message of `buf`: `Ok(None)` when `buf` does not yet hold all of it, else the message and
/// the bytes it used. A bad length is an error as soon as the 4 length bytes are in.
pub fn decode(buf: &[u8]) -> Result<Option<(Message, usize)>, ProtoError> {
    let Some(len) = buf.get(..4) else {
        return Ok(None);
    };
    let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
    if len == 0 || len > MAX_MESSAGE {
        return Err(ProtoError::Size(len));
    }
    let Some(body) = buf.get(4..4 + len) else {
        return Ok(None);
    };
    Ok(Some((decode_body(body)?, 4 + len)))
}

/// Decode one message body (kind byte + payload, the `length` already stripped).
pub fn decode_body(body: &[u8]) -> Result<Message, ProtoError> {
    let (&kind, payload) = body.split_first().ok_or(ProtoError::Truncated("kind"))?;
    match kind {
        KIND_CONTROL => Ok(Message::Control(serde_json::from_slice(payload)?)),
        KIND_RECORD => Ok(Message::Record(serde_json::from_slice(payload)?)),
        KIND_FRAME => decode_frame(payload).map(Message::Frame),
        k => Err(ProtoError::Kind(k)),
    }
}

fn decode_frame(p: &[u8]) -> Result<Frame, ProtoError> {
    if p.len() < FRAME_HEADER {
        return Err(ProtoError::Truncated("frame header"));
    }
    let u16_at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
    let mut ts = [0u8; 8];
    ts.copy_from_slice(&p[..8]);
    let pid = i32::from_le_bytes([p[20], p[21], p[22], p[23]]);
    let comm_len = p[24] as usize;
    let comm = p
        .get(FRAME_HEADER..FRAME_HEADER + comm_len)
        .ok_or(ProtoError::Truncated("frame comm"))?;
    Ok(Frame {
        ts_unix_ns: u64::from_le_bytes(ts),
        capture_id: u32_at(8),
        linktype: u16_at(12),
        iface_idx: u16_at(14),
        orig_len: u32_at(16),
        pid: u32::try_from(pid).ok(),
        comm: String::from_utf8_lossy(comm).into_owned(),
        data: p[FRAME_HEADER + comm_len..].to_vec(),
    })
}

/// Write one message.
pub fn write_message(w: &mut impl Write, msg: &Message) -> Result<(), ProtoError> {
    w.write_all(&encode(msg)?)?;
    w.flush()?;
    Ok(())
}

/// Read one message: `Ok(None)` on a clean end of stream before a message starts.
pub fn read_message(r: &mut impl Read) -> Result<Option<Message>, ProtoError> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(ProtoError::Truncated("length")),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_MESSAGE {
        return Err(ProtoError::Size(len));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtoError::Truncated("body"),
        _ => ProtoError::Io(e),
    })?;
    decode_body(&body).map(Some)
}

#[cfg(test)]
mod tests;
