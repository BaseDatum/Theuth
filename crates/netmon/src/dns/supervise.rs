//! A supervised long-running child (`log stream`, `resolvectl monitor`) whose stdout lines the owning DNS source
//! drains every tick: restart with exponential backoff, a CPU watchdog that kills a spinning child, and a kill
//! when the source is dropped (251 C3).

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Lines buffered between two drains; more are dropped (and counted) rather than growing without bound.
pub const MAX_BUFFERED_LINES: usize = 100_000;
/// First restart delay after the child exits.
pub const BACKOFF_START: Duration = Duration::from_secs(1);
/// Longest restart delay.
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A child that ran at least this long resets the backoff.
pub const HEALTHY_RUN: Duration = Duration::from_secs(60);
/// How often the CPU watchdog samples the child.
pub const WATCHDOG_EVERY: Duration = Duration::from_secs(30);
/// CPU share (cores) above which a watchdog sample counts as spinning.
pub const WATCHDOG_MAX_CORES: f64 = 0.5;
/// Consecutive spinning samples before the watchdog kills the child.
pub const WATCHDOG_STRIKES: u32 = 2;

/// State shared with the supervisor thread.
#[derive(Default)]
struct Shared {
    child: Mutex<Option<Child>>,
    last_stderr: Mutex<Option<String>>,
    exits: AtomicU64,
    dropped: AtomicU64,
    stop: AtomicBool,
    /// Set when the child failed and the spawn's `give_up` rule (or a failed spawn) said not to restart it.
    gave_up: AtomicBool,
}

/// A supervised child process streaming lines.
pub struct Supervised {
    rx: Receiver<String>,
    shared: Arc<Shared>,
    watchdog: Watchdog,
}

#[derive(Default)]
struct Watchdog {
    last: Option<(Instant, f64, u32)>,
    strikes: u32,
}

impl Supervised {
    /// Start `program args…` now and keep it running. `give_up(stderr)` decides, after an exit, whether the
    /// failure is permanent (e.g. "Permission denied"); then the child is not restarted.
    pub fn spawn(
        program: &str,
        args: &[&str],
        give_up: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = sync_channel(MAX_BUFFERED_LINES);
        let shared = Arc::new(Shared::default());
        let give_up: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(give_up);
        let program = program.to_owned();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let s = shared.clone();
        std::thread::Builder::new()
            .name(format!("netmon-{program}"))
            .spawn(move || supervise(&program, &args, &tx, &s, &*give_up))?;
        Ok(Self {
            rx,
            shared,
            watchdog: Watchdog::default(),
        })
    }

    /// Every line received since the last drain (also runs the CPU watchdog).
    pub fn drain(&mut self) -> Vec<String> {
        self.watch_cpu();
        self.rx.try_iter().collect()
    }

    /// The child's last stderr line, if it wrote any.
    pub fn last_stderr(&self) -> Option<String> {
        self.shared.last_stderr.lock().ok().and_then(|g| g.clone())
    }

    /// Whether the child failed permanently (see `give_up` in [`Supervised::spawn`]).
    pub fn gave_up(&self) -> bool {
        self.shared.gave_up.load(Ordering::Relaxed)
    }

    /// Times the child exited so far.
    pub fn exits(&self) -> u64 {
        self.shared.exits.load(Ordering::Relaxed)
    }

    /// Lines dropped because nobody drained them in time.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    fn watch_cpu(&mut self) {
        let Some(pid) = self
            .shared
            .child
            .lock()
            .ok()
            .and_then(|c| c.as_ref().map(Child::id))
        else {
            return;
        };
        let now = Instant::now();
        if self
            .watchdog
            .last
            .is_some_and(|(t, _, _)| now.duration_since(t) < WATCHDOG_EVERY)
        {
            return;
        }
        let Some(cpu) = cpu_seconds(pid) else { return };
        if let Some((t, prev, prev_pid)) = self.watchdog.last
            && prev_pid == pid
        {
            let cores = (cpu - prev) / now.duration_since(t).as_secs_f64().max(1.0);
            self.watchdog.strikes = if cores > WATCHDOG_MAX_CORES {
                self.watchdog.strikes + 1
            } else {
                0
            };
            if self.watchdog.strikes >= WATCHDOG_STRIKES {
                tracing::warn!(
                    pid,
                    cores,
                    "netmon: killing a spinning DNS log child; it restarts with backoff"
                );
                if let Ok(mut c) = self.shared.child.lock()
                    && let Some(c) = c.as_mut()
                {
                    let _ = c.kill();
                }
                self.watchdog.strikes = 0;
            }
        }
        self.watchdog.last = Some((now, cpu, pid));
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Ok(mut c) = self.shared.child.lock()
            && let Some(c) = c.as_mut()
        {
            let _ = c.kill();
        }
    }
}

fn supervise(
    program: &str,
    args: &[String],
    tx: &SyncSender<String>,
    s: &Shared,
    give_up: &dyn Fn(&str) -> bool,
) {
    let mut backoff = BACKOFF_START;
    while !s.stop.load(Ordering::Relaxed) {
        let started = Instant::now();
        let spawned = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let (stdout, stderr) = match spawned {
            Ok(mut c) => {
                let out = c.stdout.take();
                let err = c.stderr.take();
                if let Ok(mut g) = s.child.lock() {
                    *g = Some(c);
                }
                (out, err)
            }
            Err(e) => {
                if let Ok(mut g) = s.last_stderr.lock() {
                    *g = Some(format!("{program}: {e}"));
                }
                s.gave_up.store(true, Ordering::Relaxed);
                return;
            }
        };
        let err_thread = stderr.map(|e| {
            std::thread::spawn(move || {
                let mut buf = String::new();
                let _ = BufReader::new(e).take(64 * 1024).read_to_string(&mut buf);
                buf.lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map(str::to_owned)
            })
        });
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                match tx.try_send(line) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        s.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            }
        }
        if let Ok(mut g) = s.child.lock()
            && let Some(mut c) = g.take()
        {
            let _ = c.kill();
            let _ = c.wait();
        }
        s.exits.fetch_add(1, Ordering::Relaxed);
        let last = err_thread.and_then(|t| t.join().ok().flatten());
        let permanent = last.as_deref().is_some_and(give_up);
        if let Ok(mut g) = s.last_stderr.lock() {
            *g = last;
        }
        if permanent {
            s.gave_up.store(true, Ordering::Relaxed);
            return;
        }
        if started.elapsed() >= HEALTHY_RUN {
            backoff = BACKOFF_START;
        }
        let until = Instant::now() + backoff;
        while Instant::now() < until && !s.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// CPU seconds `pid` used so far, from `ps -o time=` (`[[DD-]HH:]MM:SS[.ss]`).
fn cpu_seconds(pid: u32) -> Option<f64> {
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    parse_cpu_time(String::from_utf8_lossy(&out.stdout).trim())
}

/// `[[DD-]HH:]MM:SS[.ss]` → seconds.
pub fn parse_cpu_time(s: &str) -> Option<f64> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r),
        None => (0.0, s),
    };
    let mut total = 0.0;
    for part in rest.split(':') {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + total)
}

/// Run `program args…` to completion with a deadline, returning stdout (killed and cut at the deadline; the
/// bool says whether it was cut).
pub fn run_bounded(
    program: &str,
    args: &[&str],
    deadline: Duration,
) -> std::io::Result<(String, bool)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("no stdout"))?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = out.read_to_string(&mut buf);
        buf
    });
    let start = Instant::now();
    let mut cut = false;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            cut = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let text = reader
        .join()
        .map_err(|_| std::io::Error::other("reader panicked"))?;
    Ok((text, cut))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_times_parse() {
        assert_eq!(parse_cpu_time("0:01.50"), Some(1.5));
        assert_eq!(parse_cpu_time("01:02:03"), Some(3723.0));
        assert_eq!(parse_cpu_time("1-00:00:01"), Some(86_401.0));
        assert_eq!(parse_cpu_time("x"), None);
    }

    #[cfg(unix)]
    #[test]
    fn lines_stream_and_permanent_failures_stop_restarts() {
        let mut s = Supervised::spawn("sh", &["-c", "echo one; echo two"], |_| false).unwrap();
        let mut got = Vec::new();
        for _ in 0..50 {
            got.extend(s.drain());
            if got.len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(got[..2], ["one".to_owned(), "two".to_owned()]);
        let f = Supervised::spawn("sh", &["-c", "echo 'Permission denied' >&2; exit 1"], |e| {
            e.contains("denied")
        })
        .unwrap();
        for _ in 0..100 {
            if f.gave_up() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(f.gave_up());
        assert_eq!(f.last_stderr().as_deref(), Some("Permission denied"));
        assert_eq!(f.exits(), 1);
        assert!(Supervised::spawn("/nonexistent/netmon-x", &[], |_| false).is_ok());
    }
}
