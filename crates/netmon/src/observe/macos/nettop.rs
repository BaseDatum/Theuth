//! Per-process bytes for every process from a supervised `nettop` sampler.
//!
//! `nettop -P -L 1 -x -J bytes_in,bytes_out` prints one header `,bytes_in,bytes_out,` and one
//! `<name>.<pid>,<in>,<out>,` line per process with cumulative counters, root daemons included, names cut to
//! 15 bytes, then exits. Measured on 333 (macOS 26.7.3, ~1,300 sockets): a one-shot run takes 5 s wall and
//! 0.04 s CPU, while a continuous `nettop -L 0 -s 1` (with or without a pty, any `-s`) burns 0.7–0.9 of a core
//! for as long as it runs. So the sampler runs one-shot children back to back (a sample about every 5 s), not
//! a long-lived child. A child that outlives [`MAX_CHILD_WALL`] or uses more than [`MAX_CHILD_CPU`] is killed
//! by the watchdog (nettop's known spin failure); failed runs restart with exponential backoff; the child is
//! killed when the source drops.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::now_ms;
use super::proc::{self, ProcCache};
use crate::observe::ProcBytesSource;
use crate::types::{ProcBytes, ProcRef};

/// The sampler command.
pub(super) const NETTOP: &str = "/usr/bin/nettop";
/// Its arguments: per process, one sample, no name resolution (without `-n` nettop itself floods the resolver with
/// reverse lookups, measured as ~770 queries a minute), raw numbers, two columns.
pub(super) const NETTOP_ARGS: [&str; 7] = ["-P", "-L", "1", "-n", "-x", "-J", "bytes_in,bytes_out"];
/// Shortest time between two sample starts.
pub(super) const SAMPLE_EVERY: Duration = Duration::from_secs(5);
/// A one-shot child still running after this long is stuck and killed.
pub(super) const MAX_CHILD_WALL: Duration = Duration::from_secs(20);
/// A one-shot child that used more CPU than this is spinning and killed (a healthy run uses ≈ 0.04 s).
pub(super) const MAX_CHILD_CPU: Duration = Duration::from_secs(2);
/// Longest restart backoff.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// One `<name>.<pid>` row of a sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NettopRow {
    /// Name as nettop prints it (≤ 15 bytes).
    pub name: String,
    /// Process id.
    pub pid: u32,
    /// Cumulative bytes received.
    pub bytes_in: u64,
    /// Cumulative bytes sent.
    pub bytes_out: u64,
}

/// Incremental parser of nettop's CSV log: feed lines, get each sample when the next header (or [`flush`]) ends it.
///
/// [`flush`]: NettopParser::flush
#[derive(Debug, Default)]
pub(super) struct NettopParser {
    /// Column indexes of `bytes_in` / `bytes_out` after the process column, and the column count, from the header.
    cols: Option<(usize, usize, usize)>,
    cur: Vec<NettopRow>,
}

impl NettopParser {
    /// Feed one line (with or without `\r\n`); returns the previous sample when this line is a header.
    pub(super) fn line(&mut self, line: &str) -> Option<Vec<NettopRow>> {
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = line.strip_prefix(',') {
            // Header: `,bytes_in,bytes_out,`.
            let names: Vec<&str> = rest.trim_end_matches(',').split(',').collect();
            let i = names.iter().position(|n| *n == "bytes_in");
            let o = names.iter().position(|n| *n == "bytes_out");
            self.cols = i.zip(o).map(|(i, o)| (i, o, names.len()));
            return self.flush();
        }
        let (i, o, n) = self.cols?;
        if let Some(row) = parse_row(line, i, o, n) {
            self.cur.push(row);
        }
        None
    }

    /// End the current sample (end of stream); `None` when it is empty.
    pub(super) fn flush(&mut self) -> Option<Vec<NettopRow>> {
        (!self.cur.is_empty()).then(|| std::mem::take(&mut self.cur))
    }
}

/// `<name>.<pid>,<c0>,…,<cn-1>,` → row. Names may hold dots, spaces and commas: columns are split from the right.
fn parse_row(line: &str, i: usize, o: usize, n: usize) -> Option<NettopRow> {
    let line = line.strip_suffix(',').unwrap_or(line);
    let mut parts: Vec<&str> = line.rsplitn(n + 1, ',').collect();
    if parts.len() != n + 1 {
        return None;
    }
    parts.reverse();
    let (name, pid) = parts[0].rsplit_once('.')?;
    let num = |k: usize| parts[1 + k].trim().parse::<u64>().ok();
    Some(NettopRow {
        name: name.to_owned(),
        pid: pid.parse().ok()?,
        bytes_in: num(i)?,
        bytes_out: num(o)?,
    })
}

/// State shared between the source and its supervisor thread.
#[derive(Default)]
struct Shared {
    /// The newest complete sample and its time.
    latest: Mutex<Option<(i64, Vec<NettopRow>)>>,
    /// The running child's pid and start; taken (under the lock) before the child is reaped, so a kill never
    /// hits a reused pid.
    child: Mutex<Option<(u32, Instant)>>,
    stop: AtomicBool,
    /// Children started so far.
    starts: AtomicU32,
    /// Children the watchdog killed.
    killed: AtomicU32,
    /// Why the last run failed, if it did.
    error: Mutex<Option<String>>,
}

impl Shared {
    fn kill_child(&self) {
        if let Some((pid, _)) = *self.child.lock().unwrap_or_else(|e| e.into_inner()) {
            // SAFETY: plain signal to our own unreaped child.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }

    /// Kill the child when it is stuck (wall) or spinning (CPU).
    fn watchdog(&self) {
        let child = *self.child.lock().unwrap_or_else(|e| e.into_inner());
        let Some((pid, started)) = child else { return };
        let cpu = proc::cpu_ns(pid as i32)
            .map(Duration::from_nanos)
            .unwrap_or_default();
        if started.elapsed() > MAX_CHILD_WALL || cpu > MAX_CHILD_CPU {
            tracing::warn!(pid, ?cpu, wall = ?started.elapsed(), "netmon: nettop stuck or spinning; killing it");
            self.killed.fetch_add(1, Ordering::SeqCst);
            self.kill_child();
        }
    }
}

/// `nettop` per-process bytes (`nettop`).
#[derive(Default)]
pub(super) struct NettopSource {
    run: Option<(Arc<Shared>, JoinHandle<()>)>,
    names: ProcCache,
}

impl NettopSource {
    fn start(&mut self) -> anyhow::Result<()> {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let join = std::thread::Builder::new()
            .name("netmon-nettop".into())
            .spawn(move || supervise(&s))?;
        self.run = Some((shared, join));
        Ok(())
    }
}

impl ProcBytesSource for NettopSource {
    fn name(&self) -> &'static str {
        "nettop"
    }

    fn poll(&mut self) -> anyhow::Result<Vec<ProcBytes>> {
        if self.run.is_none() {
            self.start()?;
        }
        let Some((shared, _)) = &self.run else {
            return Ok(Vec::new());
        };
        shared.watchdog();
        let latest = shared
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some((ts, rows)) = latest else {
            if let Some(e) = shared
                .error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                anyhow::bail!("nettop: {e}");
            }
            return Ok(Vec::new());
        };
        let alive: std::collections::HashSet<u32> = rows.iter().map(|r| r.pid).collect();
        self.names.retain(|p| alive.contains(&p));
        Ok(to_proc_bytes(ts, &rows, |pid, name| {
            self.names.get(pid, Some(name))
        }))
    }

    fn blind_spots(&self) -> Vec<String> {
        let mut v = vec![
            "bytes per remote host (nettop counts per process; per-host bytes need a capture)"
                .to_owned(),
            "processes that started and exited between two nettop samples (one every ~5 s)"
                .to_owned(),
        ];
        let killed = self
            .run
            .as_ref()
            .map_or(0, |(s, _)| s.killed.load(Ordering::SeqCst));
        if killed > 0 {
            v.push(format!(
                "gaps while nettop was restarted ({killed} watchdog kills)"
            ));
        }
        v
    }
}

impl Drop for NettopSource {
    fn drop(&mut self) {
        if let Some((shared, join)) = self.run.take() {
            shared.stop.store(true, Ordering::SeqCst);
            shared.kill_child();
            join.thread().unpark();
            let _ = join.join();
        }
    }
}

/// Sample rows → [`ProcBytes`], one per pid (duplicates summed), names resolved through `name`.
pub(super) fn to_proc_bytes(
    ts: i64,
    rows: &[NettopRow],
    mut name: impl FnMut(u32, &str) -> ProcRef,
) -> Vec<ProcBytes> {
    let mut by_pid: HashMap<u32, (u64, u64, &str)> = HashMap::new();
    for r in rows {
        let e = by_pid.entry(r.pid).or_insert((0, 0, &r.name));
        e.0 = e.0.saturating_add(r.bytes_in);
        e.1 = e.1.saturating_add(r.bytes_out);
    }
    let mut out: Vec<ProcBytes> = by_pid
        .into_iter()
        .map(|(pid, (i, o, n))| ProcBytes {
            ts,
            proc_: name(pid, n),
            bytes_in: i,
            bytes_out: o,
            iface: None,
        })
        .collect();
    out.sort_by_key(|p| p.proc_.pid);
    out
}

/// Supervisor thread: run one-shot samples back to back (at most one per [`SAMPLE_EVERY`]), publish them, back
/// off after failures, until stopped.
fn supervise(shared: &Shared) {
    let mut failures: u32 = 0;
    while !shared.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let wait = match run_once(shared) {
            Ok(sample) => {
                failures = 0;
                *shared.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some((now_ms(), sample));
                *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                SAMPLE_EVERY.saturating_sub(started.elapsed())
            }
            Err(e) => {
                tracing::debug!("netmon: nettop failed: {e:#}");
                *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                failures = failures.saturating_add(1);
                backoff(failures)
            }
        };
        let until = Instant::now() + wait;
        while !shared.stop.load(Ordering::SeqCst) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::park_timeout(left);
        }
    }
}

/// Restart delay after `failures` failed runs in a row: 1 s, 2 s, 4 s, … up to [`MAX_BACKOFF`].
pub(super) fn backoff(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.saturating_sub(1).min(6)).min(MAX_BACKOFF)
}

/// One child: spawn, parse its single sample, reap it.
fn run_once(shared: &Shared) -> anyhow::Result<Vec<NettopRow>> {
    let mut child = Command::new(NETTOP)
        .args(NETTOP_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    *shared.child.lock().unwrap_or_else(|e| e.into_inner()) = Some((child.id(), Instant::now()));
    shared.starts.fetch_add(1, Ordering::SeqCst);
    if shared.stop.load(Ordering::SeqCst) {
        shared.kill_child();
    }
    let mut parser = NettopParser::default();
    let mut sample = None;
    if let Some(out) = child.stdout.take() {
        let mut reader = BufReader::new(out);
        let mut buf = Vec::with_capacity(256);
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Some(s) = parser.line(&String::from_utf8_lossy(&buf)) {
                        sample = Some(s);
                    }
                }
            }
        }
    }
    // Wait for the exit without reaping, so a watchdog kill until now still targets our child, then forget the
    // pid and reap.
    let pid = child.id();
    loop {
        // SAFETY: zeroed siginfo is a valid out-buffer; WNOWAIT leaves the child waitable.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits on our own child pid.
        let rc =
            unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
    shared
        .child
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let status = child.wait()?;
    match parser.flush().or(sample) {
        Some(s) if status.success() => Ok(s),
        _ => anyhow::bail!("no sample ({status})"),
    }
}

#[cfg(test)]
impl NettopSource {
    /// Children started so far (tests).
    pub(super) fn starts(&self) -> u32 {
        self.run
            .as_ref()
            .map_or(0, |(s, _)| s.starts.load(Ordering::SeqCst))
    }

    /// The running child's pid (tests).
    pub(super) fn child_pid(&self) -> Option<u32> {
        self.run
            .as_ref()
            .and_then(|(s, _)| s.child.lock().unwrap().map(|c| c.0))
    }
}
