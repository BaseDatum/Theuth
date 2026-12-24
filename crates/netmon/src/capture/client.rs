//! Client for `theuth-netcapd` over `netcap-proto` (design 251 C4, Part C FC2, lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(any(not(target_os = "ios"), test))]
use netcap_proto::PROTO_VERSION;
use netcap_proto::{
    Control, Hello, Iface, Message, Op, ProtoError, Request, Start, Status, read_message,
    write_message,
};

use crate::types::HelperState;

/// Result of polling the helper stream for the next unsolicited message.
pub(crate) enum HelperPoll {
    /// Received one protocol message.
    Message(Message),
    /// Read timed out without data; caller should re-check stop flags.
    Timeout,
    /// Helper closed the stream cleanly.
    Eof,
}

/// Thread-safe handle for sending `Op::Stop` to a running helper capture from another thread.
#[derive(Clone)]
pub(crate) struct HelperStopper {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    next_id: Arc<AtomicU64>,
}

impl HelperStopper {
    /// Send a best-effort `Op::Stop` request for `capture_id`.
    pub(crate) fn send_stop(&self, capture_id: u32) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = Message::Control(Control::Request(Request {
            id,
            op: Op::Stop { capture_id },
        }));
        let mut guard = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        let _ = write_message(&mut *guard, &msg);
    }
}

/// Connected client speaking `netcap-proto` to `theuth-netcapd`.
pub struct HelperClient {
    reader: Box<dyn Read + Send>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    next_id: Arc<AtomicU64>,
    pending: VecDeque<Message>,
    #[cfg(target_os = "linux")]
    child: Option<std::process::Child>,
}

#[cfg(target_os = "linux")]
impl Drop for HelperClient {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "macos")]
fn wish_is_enabled(data_dir: &Path) -> bool {
    let path = crate::netmon_dir(data_dir).join(super::HELPER_WISH_FILE);
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| v.get("desired")?.as_str().map(str::to_owned))
        .is_some_and(|d| d == "enabled")
}

/// Probe `theuth-netcapd` on this machine (checks socket/pipe/binary presence, connects, sends `Op::Hello`,
/// checks `PROTO_VERSION`). Never panics; returns `HelperState::NotInstalled` when absent.
pub fn probe_helper(data_dir: &Path) -> HelperState {
    #[cfg(target_os = "ios")]
    {
        let _ = data_dir;
        HelperState::NotInstalled
    }

    #[cfg(not(target_os = "ios"))]
    {
        let _ = data_dir;
        match HelperClient::connect() {
            Ok((_, hello)) => {
                if hello.proto == PROTO_VERSION {
                    HelperState::Running
                } else {
                    HelperState::Outdated
                }
            }
            Err(err) => {
                if err.contains("protocol mismatch") {
                    return HelperState::Outdated;
                }
                #[cfg(target_os = "macos")]
                {
                    if Path::new(super::MACOS_SOCKET_PATH).exists() {
                        HelperState::Enabled
                    } else if wish_is_enabled(data_dir) {
                        HelperState::RequiresApproval
                    } else {
                        HelperState::NotInstalled
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    if Path::new(super::LINUX_HELPER_PATH).exists() {
                        HelperState::Enabled
                    } else {
                        HelperState::NotInstalled
                    }
                }
                #[cfg(target_os = "windows")]
                {
                    if Path::new(super::WINDOWS_PIPE_PATH).exists() {
                        HelperState::Enabled
                    } else {
                        HelperState::NotInstalled
                    }
                }
                #[cfg(not(any(
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "windows"
                )))]
                {
                    HelperState::NotInstalled
                }
            }
        }
    }
}

impl HelperClient {
    /// Connect to a Unix domain socket at `path` and complete the `hello` handshake.
    #[cfg(all(unix, test))]
    pub(crate) fn connect_unix_path(path: &Path) -> Result<(Self, Hello), String> {
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let stream = UnixStream::connect(path)
            .map_err(|e| format!("failed to connect to {}: {e}", path.display()))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let writer = stream
            .try_clone()
            .map_err(|e| format!("failed to clone helper unix stream: {e}"))?;
        let (client, hello) = Self::handshake(Box::new(stream), Box::new(writer))?;
        Ok((client, hello))
    }

    /// Complete the `Op::Hello` handshake over an arbitrary split reader/writer transport.
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        all(unix, test)
    ))]
    fn handshake(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
    ) -> Result<(Self, Hello), String> {
        let mut client = Self {
            reader,
            writer: Arc::new(Mutex::new(writer)),
            next_id: Arc::new(AtomicU64::new(1)),
            pending: VecDeque::new(),
            #[cfg(target_os = "linux")]
            child: None,
        };
        let hello = client.send_hello()?;
        Ok((client, hello))
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        all(unix, test)
    ))]
    fn send_hello(&mut self) -> Result<Hello, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = Message::Control(Control::Request(Request {
            id,
            op: Op::Hello {
                proto: PROTO_VERSION,
                client: format!("netmon {}", env!("CARGO_PKG_VERSION")),
            },
        }));
        {
            let mut guard = self.writer.lock().unwrap_or_else(|p| p.into_inner());
            write_message(&mut *guard, &req)
                .map_err(|e| format!("failed to send hello to helper: {e}"))?;
        }
        loop {
            match read_message(&mut self.reader) {
                Ok(Some(Message::Control(Control::Response(resp)))) if resp.id == id => {
                    if resp.ok {
                        let hello: Hello = serde_json::from_value(resp.result)
                            .map_err(|e| format!("invalid helper hello response: {e}"))?;
                        if hello.proto != PROTO_VERSION {
                            return Err(format!(
                                "protocol mismatch: helper speaks v{}, client speaks v{}",
                                hello.proto, PROTO_VERSION
                            ));
                        }
                        return Ok(hello);
                    }
                    if let Ok(hello) = serde_json::from_value::<Hello>(resp.result)
                        && hello.proto != PROTO_VERSION
                    {
                        return Err(format!(
                            "protocol mismatch: helper speaks v{}, client speaks v{}",
                            hello.proto, PROTO_VERSION
                        ));
                    }
                    return Err(resp
                        .error
                        .unwrap_or_else(|| "helper rejected hello".to_owned()));
                }
                Ok(Some(other)) => self.pending.push_back(other),
                Ok(None) => return Err("helper closed connection during hello".into()),
                Err(e) => return Err(format!("helper hello read failed: {e}")),
            }
        }
    }

    fn request(&mut self, op: Op) -> Result<serde_json::Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = Message::Control(Control::Request(Request { id, op }));
        {
            let mut guard = self.writer.lock().unwrap_or_else(|p| p.into_inner());
            write_message(&mut *guard, &msg)
                .map_err(|e| format!("failed to write helper request: {e}"))?;
        }
        loop {
            match read_message(&mut self.reader) {
                Ok(Some(Message::Control(Control::Response(resp)))) if resp.id == id => {
                    if resp.ok {
                        return Ok(resp.result);
                    }
                    return Err(resp
                        .error
                        .unwrap_or_else(|| "helper request failed".to_owned()));
                }
                Ok(Some(other)) => self.pending.push_back(other),
                Ok(None) => return Err("helper closed connection".into()),
                Err(e) => return Err(format!("helper read failed: {e}")),
            }
        }
    }

    /// Obtain a thread-safe stopper handle to send `Op::Stop` from another thread.
    pub(crate) fn stopper(&self) -> HelperStopper {
        HelperStopper {
            writer: Arc::clone(&self.writer),
            next_id: Arc::clone(&self.next_id),
        }
    }

    /// Connect to this OS's `theuth-netcapd` and complete the `hello` handshake.
    pub fn connect() -> Result<(Self, Hello), String> {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::net::UnixStream;

            let stream = UnixStream::connect(super::MACOS_SOCKET_PATH)
                .map_err(|e| format!("failed to connect to {}: {e}", super::MACOS_SOCKET_PATH))?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let writer = stream
                .try_clone()
                .map_err(|e| format!("failed to clone helper unix stream: {e}"))?;
            let reader_ref = stream
                .try_clone()
                .map_err(|e| format!("failed to clone helper unix stream: {e}"))?;
            let (client, hello) = Self::handshake(Box::new(stream), Box::new(writer))?;
            // Keep a short read timeout during streaming so the capture loop checks stop flags promptly.
            let _ = reader_ref.set_read_timeout(Some(Duration::from_millis(250)));
            Ok((client, hello))
        }

        #[cfg(target_os = "linux")]
        {
            use std::process::{Command, Stdio};

            let mut child = Command::new(super::LINUX_HELPER_PATH)
                .arg("--stdio")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to spawn {}: {e}", super::LINUX_HELPER_PATH))?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| "helper stdin unavailable".to_owned())?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "helper stdout unavailable".to_owned())?;
            match Self::handshake(Box::new(stdout), Box::new(stdin)) {
                Ok((mut client, hello)) => {
                    client.child = Some(child);
                    Ok((client, hello))
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    Err(e)
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            let pipe = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(super::WINDOWS_PIPE_PATH)
                .map_err(|e| format!("failed to open {}: {e}", super::WINDOWS_PIPE_PATH))?;
            let writer = pipe
                .try_clone()
                .map_err(|e| format!("failed to clone helper pipe handle: {e}"))?;
            Self::handshake(Box::new(pipe), Box::new(writer))
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        )))]
        {
            Err("capture helper is not supported on this platform".into())
        }
    }

    /// Request interface list (`Op::ListIfaces`).
    pub fn list_ifaces(&mut self) -> Result<Vec<Iface>, String> {
        let val = self.request(Op::ListIfaces)?;
        serde_json::from_value(val).map_err(|e| format!("invalid list_ifaces response: {e}"))
    }

    /// Start a capture (`Op::Start`).
    pub fn start(&mut self, req: Start) -> Result<(), String> {
        let _ = self.request(Op::Start(req))?;
        Ok(())
    }

    /// Stop a capture (`Op::Stop`).
    pub fn stop(&mut self, capture_id: u32) -> Result<(), String> {
        let _ = self.request(Op::Stop { capture_id })?;
        Ok(())
    }

    /// Query helper capture status (`Op::Status`).
    pub fn status(&mut self) -> Result<Status, String> {
        let val = self.request(Op::Status)?;
        serde_json::from_value(val).map_err(|e| format!("invalid status response: {e}"))
    }

    /// Read the next unsolicited frame, record, or control event.
    pub fn next_message(&mut self) -> Result<Option<Message>, String> {
        if let Some(msg) = self.pending.pop_front() {
            return Ok(Some(msg));
        }
        read_message(&mut self.reader).map_err(|e| format!("helper stream read failed: {e}"))
    }

    /// Poll for the next message, distinguishing read timeouts from fatal errors.
    pub(crate) fn poll_message(&mut self) -> Result<HelperPoll, String> {
        if let Some(msg) = self.pending.pop_front() {
            return Ok(HelperPoll::Message(msg));
        }
        match read_message(&mut self.reader) {
            Ok(Some(msg)) => Ok(HelperPoll::Message(msg)),
            Ok(None) => Ok(HelperPoll::Eof),
            Err(ProtoError::Io(ref e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(HelperPoll::Timeout)
            }
            Err(e) => Err(format!("helper stream read failed: {e}")),
        }
    }
}
