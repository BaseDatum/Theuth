//! Windows backend (`L3-netcapd-helper`): dynamic Npcap (`wpcap.dll`) when installed +
//! in-box `pktmon` (`Pktmonapi.dll` / `pktmon.exe` fallback), served by the `TheuthNetcap`
//! service on `\\.\pipe\theuth-netcapd`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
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

/// This OS's capture backend; `None` if neither Npcap nor `pktmon` is present.
pub fn backend() -> Option<Box<dyn CaptureBackend>> {
    let pcap = PcapLib::load().ok();
    let has_pktmon = pktmon_available();
    if pcap.is_none() && !has_pktmon {
        return None;
    }
    Some(Box::new(WindowsBackend::new(pcap, has_pktmon)))
}

fn system32_dir() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    PathBuf::from(root).join("System32")
}

fn pktmon_exe_path() -> PathBuf {
    system32_dir().join("pktmon.exe")
}

fn pktmon_available() -> bool {
    let dir = system32_dir();
    dir.join("Pktmonapi.dll").is_file() || dir.join("pktmon.exe").is_file()
}

enum StopHandle {
    Pcap(PcapBreaker),
    Pktmon,
}

struct RunningCap {
    backend: String,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    packets: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    drops: Arc<AtomicU64>,
    stopper: StopHandle,
    thread: Option<JoinHandle<()>>,
}

/// Windows capture backend supporting dynamic Npcap (`wpcap.dll`) and `pktmon.exe` fallback.
pub struct WindowsBackend {
    pcap: Option<PcapLib>,
    has_pktmon: bool,
    captures: HashMap<u32, RunningCap>,
}

impl WindowsBackend {
    /// Construct a Windows capture backend from detected Npcap and `pktmon` capabilities.
    pub fn new(pcap: Option<PcapLib>, has_pktmon: bool) -> Self {
        Self {
            pcap,
            has_pktmon,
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
            if let Some(mut cap) = self.captures.remove(&id)
                && let Some(t) = cap.thread.take()
            {
                let _ = t.join();
            }
        }
    }

    fn start_npcap(&mut self, req: &Start, sink: Sink) -> Result<(), String> {
        let lib = self
            .pcap
            .as_ref()
            .ok_or_else(|| "npcap (wpcap.dll) is not available on this host".to_string())?;

        let iface = match req
            .iface
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "auto")
        {
            Some(name) => name.to_string(),
            None => {
                let ifaces = lib.list_ifaces()?;
                ifaces
                    .iter()
                    .find(|i| i.up)
                    .or_else(|| ifaces.first())
                    .map(|i| i.name.clone())
                    .ok_or_else(|| "no Npcap capture interfaces found".to_string())?
            }
        };

        let mut handle = lib.open_live(&iface, req.snaplen, req.bpf.as_deref())?;
        let linktype = handle.datalink();
        let breaker = handle.breaker();
        let capture_id = req.capture_id;
        let backend_name = "npcap".to_string();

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
            .name(format!("netcap-npcap-{capture_id}"))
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
            .map_err(|e| format!("failed to spawn npcap thread: {e}"))?;

        self.captures.insert(
            capture_id,
            RunningCap {
                backend: backend_name,
                stop,
                finished,
                packets,
                bytes,
                drops,
                stopper: StopHandle::Pcap(breaker),
                thread: Some(thread),
            },
        );
        Ok(())
    }

    fn start_pktmon(&mut self, req: &Start, sink: Sink) -> Result<(), String> {
        if !self.has_pktmon {
            return Err("pktmon is not available on this Windows host".into());
        }
        let exe = pktmon_exe_path();
        if !exe.is_file() {
            return Err("pktmon.exe was not found in System32".into());
        }

        let snaplen = if req.snaplen == 0 {
            0
        } else {
            req.snaplen.min(65535)
        };
        let mut child = Command::new(&exe)
            .args([
                "start",
                "--capture",
                "--comp",
                "nics",
                "--pkt-size",
                &snaplen.to_string(),
                "--log-mode",
                "real-time",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to start pktmon.exe: {e}"))?;

        let capture_id = req.capture_id;
        let iface = req
            .iface
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "auto")
            .unwrap_or("nics")
            .to_string();
        let backend_name = "pktmon".to_string();

        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let packets = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let drops = Arc::new(AtomicU64::new(0));

        let stop_t = Arc::clone(&stop);
        let finished_t = Arc::clone(&finished);
        let backend_t = backend_name.clone();

        let thread = thread::Builder::new()
            .name(format!("netcap-pktmon-{capture_id}"))
            .spawn(move || {
                let _ = sink.send(&Message::Control(Control::Event(Event {
                    capture_id,
                    event: EventKind::Started,
                    detail: json!({
                        "backend": backend_t,
                        "iface": iface,
                    }),
                })));

                loop {
                    if stop_t.load(Ordering::Acquire) {
                        let _ = Command::new(&exe)
                            .arg("stop")
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if !status.success() && !stop_t.load(Ordering::Acquire) {
                                let _ = sink.send(&Message::Control(Control::Event(Event {
                                    capture_id,
                                    event: EventKind::Error,
                                    detail: json!({
                                        "error": format!("pktmon.exe exited with {status}"),
                                    }),
                                })));
                            }
                            break;
                        }
                        Ok(None) => thread::sleep(std::time::Duration::from_millis(100)),
                        Err(e) => {
                            if !stop_t.load(Ordering::Acquire) {
                                let _ = sink.send(&Message::Control(Control::Event(Event {
                                    capture_id,
                                    event: EventKind::Error,
                                    detail: json!({ "error": format!("pktmon wait failed: {e}") }),
                                })));
                            }
                            break;
                        }
                    }
                }

                let _ = sink.send(&Message::Control(Control::Event(Event {
                    capture_id,
                    event: EventKind::Stopped,
                    detail: json!({
                        "backend": backend_t,
                        "packets": 0u64,
                        "bytes": 0u64,
                        "drops": 0u64,
                    }),
                })));
                finished_t.store(true, Ordering::Release);
            })
            .map_err(|e| format!("failed to spawn pktmon monitor thread: {e}"))?;

        self.captures.insert(
            capture_id,
            RunningCap {
                backend: backend_name,
                stop,
                finished,
                packets,
                bytes,
                drops,
                stopper: StopHandle::Pktmon,
                thread: Some(thread),
            },
        );
        Ok(())
    }
}

impl Drop for WindowsBackend {
    fn drop(&mut self) {
        let ids: Vec<u32> = self.captures.keys().copied().collect();
        for id in ids {
            let _ = self.stop(id);
        }
    }
}

impl CaptureBackend for WindowsBackend {
    fn hello_backends(&self) -> Vec<Backend> {
        let mut out = Vec::new();
        if self.pcap.is_some() {
            out.push(Backend {
                name: "npcap".into(),
                streams: vec![Stream::Packets],
                pid: PidMode::None,
            });
        }
        if self.has_pktmon {
            out.push(Backend {
                name: "pktmon".into(),
                streams: vec![Stream::Packets],
                pid: PidMode::None,
            });
        }
        out
    }

    fn list_ifaces(&mut self) -> Result<Vec<Iface>, String> {
        if let Some(lib) = self.pcap.as_ref() {
            return lib.list_ifaces();
        }
        if self.has_pktmon {
            return Ok(vec![Iface {
                name: "nics".into(),
                description: Some("All Windows network adapters (pktmon)".into()),
                linktype: 1,
                addrs: Vec::new(),
                up: true,
            }]);
        }
        Ok(Vec::new())
    }

    fn start(&mut self, req: &Start, sink: Sink) -> Result<(), String> {
        self.reap_finished();

        match req.stream {
            Stream::EtwDns => {
                return Err("etw_dns stream is not available in this helper build".into());
            }
            Stream::EtwNet => {
                return Err("etw_net stream is not available in this helper build".into());
            }
            Stream::Packets => {}
        }

        match req.backend.as_deref() {
            Some("npcap") => self.start_npcap(req, sink),
            Some("pktmon") => self.start_pktmon(req, sink),
            Some(other) => Err(format!("unknown windows backend {other:?}")),
            None => {
                if self.pcap.is_some() {
                    self.start_npcap(req, sink)
                } else {
                    self.start_pktmon(req, sink)
                }
            }
        }
    }

    fn stop(&mut self, capture_id: u32) -> Result<(), String> {
        let Some(mut cap) = self.captures.remove(&capture_id) else {
            return Err(format!("no capture {capture_id}"));
        };
        cap.stop.store(true, Ordering::Release);
        match &cap.stopper {
            StopHandle::Pcap(breaker) => breaker.breakloop(),
            StopHandle::Pktmon => {
                let exe = pktmon_exe_path();
                if exe.is_file() {
                    let _ = Command::new(exe)
                        .arg("stop")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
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
    fn hello_backends_exposes_pktmon_and_rejects_etw() {
        let mut backend = WindowsBackend::new(None, true);
        assert_eq!(
            backend.hello_backends(),
            vec![Backend {
                name: "pktmon".into(),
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
        assert!(err.contains("etw_dns"));
    }
}
