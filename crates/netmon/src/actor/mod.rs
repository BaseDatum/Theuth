//! The netmon actor (lane `core`): one tick a second polls every observer, keeps the rolling windows within the
//! hard caps, writes rollups to the store and evaluates watch rules.
//!
//! Phase 0 skeleton: it owns the [`Observers`], polls them on a dedicated thread and keeps the latest socket
//! snapshot; nothing reads it yet.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::observe::{MAX_SOCKETS, Observers};
use crate::types::SocketRow;

/// Tick period.
pub const TICK: Duration = Duration::from_secs(1);

/// The engine-side monitor: observers plus what the last ticks saw.
pub struct NetmonActor {
    observers: Observers,
    ticks: u64,
    sockets: Vec<SocketRow>,
}

impl NetmonActor {
    /// An actor over `observers`; nothing runs until [`NetmonActor::spawn`] or [`NetmonActor::tick`].
    pub fn new(observers: Observers) -> Self {
        Self { observers, ticks: 0, sockets: Vec::new() }
    }

    /// Ticks run so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// The latest socket snapshot (capped at [`MAX_SOCKETS`]).
    pub fn sockets(&self) -> &[SocketRow] {
        &self.sockets
    }

    /// One tick: poll every source once. A failing source is logged and skipped.
    pub fn tick(&mut self) {
        self.ticks += 1;
        let mut sockets = Vec::new();
        for s in &mut self.observers.sockets {
            match s.snapshot() {
                Ok(rows) => sockets.extend(rows),
                Err(e) => tracing::debug!(source = s.name(), "netmon socket source failed: {e:#}"),
            }
        }
        sockets.truncate(MAX_SOCKETS);
        self.sockets = sockets;
        for s in &mut self.observers.proc_bytes {
            if let Err(e) = s.poll() {
                tracing::debug!(source = s.name(), "netmon byte source failed: {e:#}");
            }
        }
        for s in &mut self.observers.ifaces {
            if let Err(e) = s.poll() {
                tracing::debug!("netmon interface source failed: {e:#}");
            }
        }
        for s in &mut self.observers.dns {
            if let Err(e) = s.poll() {
                tracing::debug!(source = s.name(), "netmon dns source failed: {e:#}");
            }
        }
    }

    /// Run [`NetmonActor::tick`] every [`TICK`] on a dedicated thread (sources may block) until the handle stops.
    pub fn spawn(mut self) -> std::io::Result<ActorHandle> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let join = std::thread::Builder::new().name("netmon".into()).spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                self.tick();
                std::thread::park_timeout(TICK);
            }
        })?;
        Ok(ActorHandle { stop, join: Some(join) })
    }
}

/// Stops the actor thread when told to; dropping it leaves the thread running for the process lifetime.
pub struct ActorHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl ActorHandle {
    /// Stop the thread and wait for its current tick to end.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            j.thread().unpark();
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::SocketSource;
    use crate::types::Proto;

    struct One;
    impl SocketSource for One {
        fn name(&self) -> &'static str {
            "one"
        }
        fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
            Ok(vec![SocketRow {
                proto: Proto::Udp,
                local: "127.0.0.1:53".parse()?,
                remote: None,
                state: None,
                proc_: None,
                bytes_in: None,
                bytes_out: None,
            }])
        }
        fn blind_spots(&self) -> Vec<String> {
            Vec::new()
        }
    }

    #[test]
    fn tick_polls_sources_and_spawned_actor_stops() {
        let mut o = Observers::default();
        o.sockets.push(Box::new(One));
        let mut a = NetmonActor::new(o);
        a.tick();
        assert_eq!(a.ticks(), 1);
        assert_eq!(a.sockets().len(), 1);
        NetmonActor::new(Observers::default()).spawn().unwrap().stop();
    }
}
