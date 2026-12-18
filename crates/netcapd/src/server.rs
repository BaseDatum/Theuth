//! The request loop (251 C4): read [`Request`]s, dispatch them to the [`CaptureBackend`], answer every one with
//! a [`Response`] of the same id. Backends stream frames, records and events through the [`Sink`]. When the
//! client goes away every capture is stopped.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use netcap_proto::{
    Backend, Control, Hello, Iface, MAX_CAPTURES, Message, Op, PROTO_VERSION, ProtoError, Request,
    Response, Start, Status, read_message, write_message,
};
use serde_json::{Value, json};

/// Where a backend sends [`Message::Frame`], [`Message::Record`] and [`Message::Control`] events; shared with
/// the request loop's responses (one message at a time).
#[derive(Clone)]
pub struct Sink(Arc<Mutex<Box<dyn Write + Send>>>);

impl Sink {
    /// A sink writing to `w`.
    pub fn new(w: impl Write + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Box::new(w))))
    }

    /// Write one message.
    pub fn send(&self, msg: &Message) -> Result<(), ProtoError> {
        let mut w = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_message(&mut *w, msg)
    }
}

/// One OS's capture implementation.
pub trait CaptureBackend: Send {
    /// Backends this helper can run (the `hello` result's `backends`).
    fn hello_backends(&self) -> Vec<Backend>;
    /// Interfaces that can be captured on.
    fn list_ifaces(&mut self) -> Result<Vec<Iface>, String>;
    /// Start `req`, streaming into `sink` from the backend's own thread; the server already checked
    /// [`MAX_CAPTURES`].
    fn start(&mut self, req: &Start, sink: Sink) -> Result<(), String>;
    /// Stop a capture (sends its `stopped` event).
    fn stop(&mut self, capture_id: u32) -> Result<(), String>;
    /// Running captures.
    fn status(&self) -> Status;
}

/// No capture on this OS (yet): no backends, no interfaces, every start refused.
#[derive(Debug, Default)]
pub struct NullBackend;

impl CaptureBackend for NullBackend {
    fn hello_backends(&self) -> Vec<Backend> {
        Vec::new()
    }

    fn list_ifaces(&mut self) -> Result<Vec<Iface>, String> {
        Ok(Vec::new())
    }

    fn start(&mut self, _req: &Start, _sink: Sink) -> Result<(), String> {
        Err(format!(
            "no capture backend on {} in this helper build",
            std::env::consts::OS
        ))
    }

    fn stop(&mut self, capture_id: u32) -> Result<(), String> {
        Err(format!("no capture {capture_id}"))
    }

    fn status(&self) -> Status {
        Status::default()
    }
}

/// Serve one client until it disconnects, then stop its captures. A transport or framing error ends the
/// session (and is returned).
pub fn serve(
    mut reader: impl Read,
    writer: impl Write + Send + 'static,
    backend: &mut dyn CaptureBackend,
) -> Result<(), ProtoError> {
    let sink = Sink::new(writer);
    let result = (|| {
        while let Some(msg) = read_message(&mut reader)? {
            let Message::Control(Control::Request(req)) = msg else {
                eprintln!("theuth-netcapd: ignoring a message that is not a request");
                continue;
            };
            let resp = handle(req, backend, &sink);
            sink.send(&Message::Control(Control::Response(resp)))?;
        }
        Ok(())
    })();
    for c in backend.status().captures {
        let _ = backend.stop(c.capture_id);
    }
    result
}

fn handle(req: Request, backend: &mut dyn CaptureBackend, sink: &Sink) -> Response {
    let answer = |r: Result<Value, String>| match r {
        Ok(result) => Response {
            id: req.id,
            ok: true,
            result,
            error: None,
        },
        Err(e) => Response {
            id: req.id,
            ok: false,
            result: Value::Null,
            error: Some(e),
        },
    };
    match req.op {
        Op::Hello { proto, client } => {
            eprintln!("theuth-netcapd: hello from {client} (proto {proto})");
            let hello = Hello {
                proto: PROTO_VERSION,
                version: env!("CARGO_PKG_VERSION").to_owned(),
                os: std::env::consts::OS.to_owned(),
                backends: backend.hello_backends(),
            };
            let result = serde_json::to_value(hello).unwrap_or_default();
            if proto == PROTO_VERSION {
                Response {
                    id: req.id,
                    ok: true,
                    result,
                    error: None,
                }
            } else {
                let error = Some(format!(
                    "protocol mismatch: client {proto}, helper {PROTO_VERSION}"
                ));
                Response {
                    id: req.id,
                    ok: false,
                    result,
                    error,
                }
            }
        }
        Op::ListIfaces => answer(
            backend
                .list_ifaces()
                .map(|v| serde_json::to_value(v).unwrap_or_default()),
        ),
        Op::Start(s) => {
            let running = backend.status().captures;
            if running.len() >= MAX_CAPTURES {
                answer(Err(format!("{MAX_CAPTURES} captures already running")))
            } else if running.iter().any(|c| c.capture_id == s.capture_id) {
                answer(Err(format!("capture {} already running", s.capture_id)))
            } else {
                answer(backend.start(&s, sink.clone()).map(|()| json!({})))
            }
        }
        Op::Stop { capture_id } => answer(backend.stop(capture_id).map(|()| json!({}))),
        Op::Status => answer(Ok(
            serde_json::to_value(backend.status()).unwrap_or_default()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use netcap_proto::{Stream, decode, encode};

    use super::*;

    /// A `Write` whose bytes the test reads afterwards.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn req(id: u64, op: Op) -> Vec<u8> {
        encode(&Message::Control(Control::Request(Request { id, op }))).unwrap()
    }

    fn responses(out: &Shared) -> Vec<Response> {
        let buf = out.0.lock().unwrap().clone();
        let mut at = 0;
        let mut v = Vec::new();
        while let Some((m, used)) = decode(&buf[at..]).unwrap() {
            at += used;
            let Message::Control(Control::Response(r)) = m else {
                panic!("not a response: {m:?}")
            };
            v.push(r);
        }
        assert_eq!(at, buf.len());
        v
    }

    #[test]
    fn hello_list_ifaces_status_over_an_in_memory_pipe() {
        let mut input = req(
            1,
            Op::Hello {
                proto: PROTO_VERSION,
                client: "test".into(),
            },
        );
        input.extend(req(2, Op::ListIfaces));
        input.extend(req(3, Op::Status));
        input.extend(req(
            4,
            Op::Start(Start {
                capture_id: 1,
                stream: Stream::Packets,
                iface: None,
                bpf: None,
                snaplen: 65535,
                want_pid: false,
                backend: None,
            }),
        ));
        input.extend(req(5, Op::Stop { capture_id: 1 }));
        input.extend(req(
            6,
            Op::Hello {
                proto: 99,
                client: "future".into(),
            },
        ));
        let out = Shared::default();
        serve(Cursor::new(input), out.clone(), &mut NullBackend).unwrap();
        let r = responses(&out);
        assert_eq!(
            r.iter().map(|r| r.id).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6]
        );
        assert!(r[0].ok);
        let hello: Hello = serde_json::from_value(r[0].result.clone()).unwrap();
        assert_eq!(hello.proto, PROTO_VERSION);
        assert_eq!(hello.os, std::env::consts::OS);
        assert!(hello.backends.is_empty());
        assert!(r[1].ok && r[1].result == json!([]));
        assert!(r[2].ok && r[2].result == json!({"captures": []}));
        assert!(
            !r[3].ok
                && r[3]
                    .error
                    .as_deref()
                    .unwrap()
                    .contains("no capture backend")
        );
        assert!(!r[4].ok, "stop always answers, here with an error");
        assert!(!r[5].ok && r[5].error.as_deref().unwrap().contains("protocol mismatch"));
        assert_eq!(r[5].result["proto"], PROTO_VERSION);
    }

    #[test]
    fn framing_error_ends_the_session_with_an_error() {
        let mut input = req(1, Op::Status);
        input.extend_from_slice(&[0, 0, 0, 0]);
        let out = Shared::default();
        assert!(matches!(
            serve(Cursor::new(input), out.clone(), &mut NullBackend),
            Err(ProtoError::Size(0))
        ));
        assert_eq!(responses(&out).len(), 1);
    }
}
