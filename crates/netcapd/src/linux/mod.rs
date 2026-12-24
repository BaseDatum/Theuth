//! Linux backend (`L3-netcapd-helper`): AF_PACKET capture via dynamic `libpcap.so` under
//! `cap_net_raw,cap_net_admin+ep`, spawned by the engine with `--stdio`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use netcap_proto::{
    Backend, CaptureStatus, Control, Event, EventKind, Frame, Iface, Message, PidMode, Start,
    Status, Stream,
};
use serde_json::json;

use crate::pcap_sys::{PcapBreaker, PcapLib};
use crate::server::{CaptureBackend, Sink};

/// This OS's capture backend; `None` if `libpcap` could not be loaded dynamically.
pub fn backend() -> Option<Box<dyn CaptureBackend>> {
    let lib = PcapLib::load().ok()?;
    Some(Box::new(LinuxBackend::new(lib)))
}

struct RunningCap {
    backend: String,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    packets: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    drops: Arc<AtomicU64>,
    breaker: PcapBreaker,
    thread: Option<JoinHandle<()>>,
}

/// Linux `af_packet` capture backend backed by dynamic `libpcap.so`.
pub struct LinuxBackend {
    lib: Option<PcapLib>,
    captures: HashMap<u32, RunningCap>,
}

impl LinuxBackend {
    /// Construct a Linux capture backend using a dynamically loaded `PcapLib`.
    pub fn new(lib: PcapLib) -> Self {
        Self {
            lib: Some(lib),
            captures: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn without_lib() -> Self {
        Self {
            lib: None,
            captures: HashMap::new(),
        }
    }

    fn reap_finished(&mut self) {
        let done_ids: Vec<u32> = self
            .captures
            .iter()
            .filter(|(_, c)| c.finished.load(Ordering::Acquire))
            .map(|(&id, _)| id)
            .collect();
        for id in done_ids {
            if let Some(mut cap) = self.captures.remove(&id) {
                if let Some(t) = cap.thread.take() {
                    let _ = t.join();
                }
            }
        }
    }
}

impl Drop for LinuxBackend {
    fn drop(&mut self) {
        let ids: Vec<u32> = self.captures.keys().copied().collect();
        for id in ids {
            let _ = self.stop(id);
        }
    }
}

impl CaptureBackend for LinuxBackend {
    fn hello_backends(&self) -> Vec<Backend> {
        vec![Backend {
            name: "af_packet".into(),
            streams: vec![Stream::Packets],
            pid: PidMode::None,
        }]
    }

    fn list_ifaces(&mut self) -> Result<Vec<Iface>, String> {
        let lib = self
            .lib
            .as_ref()
            .ok_or_else(|| "libpcap is not loaded".to_string())?;
        lib.list_ifaces()
    }

    fn start(&mut self, req: &Start, sink: Sink) -> Result<(), String> {
        self.reap_finished();

        if req.stream != Stream::Packets {
            return Err("linux helper only supports packets stream".into());
        }
        if let Some(name) = req.backend.as_deref() {
            if name != "af_packet" {
                return Err(format!("unknown linux backend {name:?}"));
            }
        }

        let lib = self
            .lib
            .as_ref()
            .ok_or_else(|| "libpcap is not loaded".to_string())?;

        let iface = req
            .iface
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "auto")
            .unwrap_or("any")
            .to_string();

        let mut handle = lib.open_live(&iface, req.snaplen, req.bpf.as_deref())?;
        let linktype = handle.datalink();
        let breaker = handle.breaker();
        let capture_id = req.capture_id;
        let backend_name = "af_packet".to_string();

        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let packets = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let drops = Arc::new(AtomicU64::new(0));

        let stop_t = Arc::clone(&stop);
        let finished_t = Arc::clone(&finished);
        let packets_t = Arc::clone(&packets);
        let bytes_t = Arc::clone(&bytes);
        let drops_t = Arc::clone(&drops);
        let backend_t = backend_name.clone();

        let thread = thread::Builder::new()
            .name(format!("netcap-linux-{capture_id}"))
            .spawn(move || {
                let _ = sink.send(&Message::Control(Control::Event(Event {
                    capture_id,
                    event: EventKind::Started,
                    detail: json!({
                        "backend": backend_t,
                        "iface": iface,
                        "linktype": linktype,
                    }),
                })));

                let mut pkt_since_stats: u64 = 0;
                while !stop_t.load(Ordering::Acquire) {
                    match handle.next_packet() {
                        Ok(Some(pkt)) => {
                            let len = pkt.data.len() as u64;
                            packets_t.fetch_add(1, Ordering::Relaxed);
                            bytes_t.fetch_add(len, Ordering::Relaxed);
                            pkt_since_stats += 1;
                            if pkt_since_stats >= 64 {
                                let st = handle.stats();
                                drops_t.store(st.drop.saturating_add(st.ifdrop), Ordering::Relaxed);
                                pkt_since_stats = 0;
                            }
                            let frame = Frame {
                                ts_unix_ns: pkt.ts_ns,
                                capture_id,
                                linktype,
                                iface_idx: 0,
                                orig_len: pkt.orig_len,
                                pid: None,
                                comm: String::new(),
                                data: pkt.data,
                            };
                            if sink.send(&Message::Frame(frame)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let st = handle.stats();
                            drops_t.store(st.drop.saturating_add(st.ifdrop), Ordering::Relaxed);
                        }
                        Err(err) => {
                            if !stop_t.load(Ordering::Acquire) {
                                let _ = sink.send(&Message::Control(Control::Event(Event {
                                    capture_id,
                                    event: EventKind::Error,
                                    detail: json!({ "error": err }),
                                })));
                            }
                            break;
                        }
                    }
                }

                let st = handle.stats();
                let final_drops = st.drop.saturating_add(st.ifdrop);
                drops_t.store(final_drops, Ordering::Relaxed);
                let _ = sink.send(&Message::Control(Control::Event(Event {
                    capture_id,
                    event: EventKind::Stopped,
                    detail: json!({
                        "backend": backend_t,
                        "packets": packets_t.load(Ordering::Relaxed),
                        "bytes": bytes_t.load(Ordering::Relaxed),
                        "drops": final_drops,
                    }),
                })));
                finished_t.store(true, Ordering::Release);
            })
            .map_err(|e| format!("failed to spawn capture thread: {e}"))?;

        self.captures.insert(
            capture_id,
            RunningCap {
                backend: backend_name,
                stop,
                finished,
                packets,
                bytes,
                drops,
                breaker,
                thread: Some(thread),
            },
        );
        Ok(())
    }

    fn stop(&mut self, capture_id: u32) -> Result<(), String> {
        let Some(mut cap) = self.captures.remove(&capture_id) else {
            return Err(format!("no capture {capture_id}"));
        };
        cap.stop.store(true, Ordering::Release);
        cap.breaker.breakloop();
        if let Some(t) = cap.thread.take() {
            let _ = t.join();
        }
        Ok(())
    }

    fn status(&self) -> Status {
        let mut captures: Vec<CaptureStatus> = self
            .captures
            .iter()
            .filter(|(_, c)| !c.finished.load(Ordering::Acquire))
            .map(|(&capture_id, c)| CaptureStatus {
                capture_id,
                packets: c.packets.load(Ordering::Relaxed),
                bytes: c.bytes.load(Ordering::Relaxed),
                drops: c.drops.load(Ordering::Relaxed),
                backend: c.backend.clone(),
            })
            .collect();
        captures.sort_by_key(|c| c.capture_id);
        Status { captures }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_backends_advertises_af_packet() {
        let mut backend = LinuxBackend::without_lib();
        assert_eq!(
            backend.hello_backends(),
            vec![Backend {
                name: "af_packet".into(),
                streams: vec![Stream::Packets],
                pid: PidMode::None,
            }]
        );
        let sink = Sink::new(std::io::sink());
        let err = backend
            .start(
                &Start {
                    capture_id: 1,
                    stream: Stream::EtwDns,
                    iface: None,
                    bpf: None,
                    snaplen: 65535,
                    want_pid: false,
                    backend: None,
                },
                sink,
            )
            .unwrap_err();
        assert_eq!(err, "linux helper only supports packets stream");
    }
}
