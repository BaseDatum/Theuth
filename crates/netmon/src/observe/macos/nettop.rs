//! Per-process bytes for every process from a supervised `nettop` child.
//!
//! `nettop -P -L 0 -x -J bytes_in,bytes_out -s 1` prints, every second, a header `,bytes_in,bytes_out,` then one
//! `<name>.<pid>,<in>,<out>,` line per process with cumulative counters (measured on macOS 26.7: root daemons
//! included, names cut to 15 bytes). On a pipe nettop block-buffers (≈10 samples per flush, measured), so the
//! child writes to a pty. The child is started on the first poll, restarted with exponential backoff when it
//! exits, killed by a CPU watchdog when it spins (a known nettop failure mode), and killed when the source drops.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::fd::{FromRawFd, OwnedFd};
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
/// Its arguments: per process, unlimited samples, raw numbers, two columns, one second apart.
pub(super) const NETTOP_ARGS: [&str; 8] = ["-P", "-L", "0", "-x", "-J", "bytes_in,bytes_out", "-s", "1"];
/// CPU share of one core over [`WATCHDOG_WINDOW`] above which the child is killed and restarted.
pub(super) const WATCHDOG_MAX_CPU: f64 = 0.5;
/// Watchdog measurement window.
pub(super) const WATCHDOG_WINDOW: Duration = Duration::from_secs(10);
/// Longest restart backoff.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A child that ran this long resets the backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(30);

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
    /// Column indexes of `bytes_in` / `bytes_out` after the process column, from the header.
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
    Some(NettopRow { name: name.to_owned(), pid: pid.parse().ok()?, bytes_in: num(i)?, bytes_out: num(o)? })
}

/// State shared between the source and its supervisor thread.
#[derive(Default)]
struct Shared {
    /// The newest complete sample and its time.
    latest: Mutex<Option<(i64, Vec<NettopRow>)>>,
    /// The running child's pid; taken (under the lock) before the child is reaped, so a kill never hits a reused pid.
    child: Mutex<Option<u32>>,
    stop: AtomicBool,
    /// Children started so far.
    starts: AtomicU32,
    /// Why the last child could not start, if it could not.
    error: Mutex<Option<String>>,
}

impl Shared {
    fn kill_child(&self) {
        if let Some(pid) = *self.child.lock().unwrap_or_else(|e| e.into_inner()) {
            // SAFETY: plain signal to our own unreaped child.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
}

/// Watchdog sample: when, and the child's CPU time then.
struct CpuMark {
    pid: u32,
    at: Instant,
    cpu_ns: u64,
}

/// `nettop` per-process bytes (`nettop`).
#[derive(Default)]
pub(super) struct NettopSource {
    run: Option<(Arc<Shared>, JoinHandle<()>)>,
    names: ProcCache,
    mark: Option<CpuMark>,
    /// Children the watchdog killed.
    watchdog_kills: u32,
}

impl NettopSource {
    fn start(&mut self) -> anyhow::Result<()> {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let join = std::thread::Builder::new().name("netmon-nettop".into()).spawn(move || supervise(&s))?;
        self.run = Some((shared, join));
        Ok(())
    }

    /// Kill the child when it used more than [`WATCHDOG_MAX_CPU`] of a core over the last [`WATCHDOG_WINDOW`].
    fn watchdog(&mut self, shared: &Shared) {
        let Some(pid) = *shared.child.lock().unwrap_or_else(|e| e.into_inner()) else {
            self.mark = None;
            return;
        };
        let Some(cpu_ns) = proc::cpu_ns(pid as i32) else { return };
        let now = Instant::now();
        match &self.mark {
            Some(m) if m.pid == pid => {
                let wall = now.duration_since(m.at);
                if wall < WATCHDOG_WINDOW {
                    return;
                }
                let share = cpu_ns.saturating_sub(m.cpu_ns) as f64 / wall.as_nanos().max(1) as f64;
                if share > WATCHDOG_MAX_CPU {
                    tracing::warn!(pid, share, "netmon: nettop is spinning; killing it (restarts with backoff)");
                    self.watchdog_kills += 1;
                    shared.kill_child();
                    self.mark = None;
                    return;
                }
            }
            _ => {}
        }
        self.mark = Some(CpuMark { pid, at: now, cpu_ns });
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
        let shared = match &self.run {
            Some((s, _)) => s.clone(),
            None => return Ok(Vec::new()),
        };
        self.watchdog(&shared);
        let latest = shared.latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some((ts, rows)) = latest else {
            if let Some(e) = shared.error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                anyhow::bail!("nettop: {e}");
            }
            return Ok(Vec::new());
        };
        let alive: std::collections::HashSet<u32> = rows.iter().map(|r| r.pid).collect();
        self.names.retain(|p| alive.contains(&p));
        Ok(to_proc_bytes(ts, &rows, |pid, name| self.names.get(pid, Some(name))))
    }

    fn blind_spots(&self) -> Vec<String> {
        let mut v = vec![
            "bytes per remote host (nettop counts per process; per-host bytes need a capture)".to_owned(),
            "processes that started and exited within one second".to_owned(),
        ];
        if self.watchdog_kills > 0 {
            v.push(format!("gaps while nettop was restarted ({} watchdog restarts)", self.watchdog_kills));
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
        .map(|(pid, (i, o, n))| ProcBytes { ts, proc_: name(pid, n), bytes_in: i, bytes_out: o, iface: None })
        .collect();
    out.sort_by_key(|p| p.proc_.pid);
    out
}

/// Supervisor thread: run nettop, publish samples, restart with backoff until stopped.
fn supervise(shared: &Shared) {
    let mut failures: u32 = 0;
    while !shared.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        match run_once(shared) {
            Ok(()) => *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = None,
            Err(e) => {
                tracing::debug!("netmon: nettop failed: {e:#}");
                *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
            }
        }
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        failures = if started.elapsed() >= HEALTHY_RUN { 0 } else { failures.saturating_add(1) };
        let wait = backoff(failures);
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

/// Restart delay after `failures` quick exits in a row: 1 s, 2 s, 4 s, … up to [`MAX_BACKOFF`].
pub(super) fn backoff(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.saturating_sub(1).min(6)).min(MAX_BACKOFF)
}

/// One child: spawn on a pty, parse until it exits, reap it.
fn run_once(shared: &Shared) -> anyhow::Result<()> {
    let (master, slave) = open_pty()?;
    let mut child = Command::new(NETTOP)
        .args(NETTOP_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null())
        .spawn()?;
    *shared.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child.id());
    shared.starts.fetch_add(1, Ordering::SeqCst);
    if shared.stop.load(Ordering::SeqCst) {
        shared.kill_child();
    }
    // The parent's slave end was moved into the `Command` and is closed by now, so reading the master ends
    // (EIO) when the child exits.
    let mut reader = BufReader::new(File::from(master));
    let mut parser = NettopParser::default();
    let mut buf = Vec::with_capacity(256);
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Some(sample) = parser.line(&String::from_utf8_lossy(&buf)) {
                    *shared.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some((now_ms(), sample));
                }
            }
        }
    }
    let pid = shared.child.lock().unwrap_or_else(|e| e.into_inner()).take();
    if pid.is_some() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    if shared.stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    anyhow::bail!("exited ({status})")
}

/// A pty pair `(master, slave)`, 512 columns wide so no row is cut.
fn open_pty() -> anyhow::Result<(OwnedFd, OwnedFd)> {
    let (mut m, mut s) = (-1, -1);
    let mut ws = libc::winsize { ws_row: 50, ws_col: 512, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: out-pointers to two ints and a valid winsize; no name buffer, default termios.
    let rc = unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: `openpty` returned two fresh descriptors we now own.
    let (m, s) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    for fd in [&m, &s] {
        use std::os::fd::AsRawFd;
        // SAFETY: setting FD_CLOEXEC on a descriptor we own, so other children do not inherit it.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((m, s))
}

#[cfg(test)]
impl NettopSource {
    /// Children started so far (tests).
    pub(super) fn starts(&self) -> u32 {
        self.run.as_ref().map_or(0, |(s, _)| s.starts.load(Ordering::SeqCst))
    }

    /// The running child's pid (tests).
    pub(super) fn child_pid(&self) -> Option<u32> {
        self.run.as_ref().and_then(|(s, _)| *s.child.lock().unwrap())
    }
}
