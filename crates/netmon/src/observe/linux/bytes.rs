//! Per-process cumulative bytes from per-socket TCP counters sampled each poll.
//!
//! A socket's `tcp_info` counters cover its whole life and vanish when it closes, so the sum over a process's
//! open sockets is not monotonic. The accumulator adds each socket's growth since the previous poll to its
//! process's total: the first poll is the baseline (bytes before the source started are not counted), a socket
//! first seen later counts from zero, a counter that went down (inode reused) counts as a new socket.

use std::collections::HashMap;

use crate::types::{ProcBytes, ProcRef};

/// Running per-process totals.
#[derive(Default)]
pub(super) struct ByteAccum {
    /// inode → `(received, acked)` at the last poll.
    last: HashMap<u64, (u64, u64)>,
    /// pid → process and cumulative `(in, out)` since the first poll.
    totals: HashMap<u32, (ProcRef, u64, u64)>,
    primed: bool,
}

impl ByteAccum {
    /// Add one poll of `counters` (inode → `(received, acked)`); `owner` maps an inode to its process (sockets
    /// without a visible process are skipped). Returns every process's cumulative totals, by pid.
    pub(super) fn update(
        &mut self,
        counters: &HashMap<u64, (u64, u64)>,
        owner: impl Fn(u64) -> Option<ProcRef>,
        ts: i64,
    ) -> Vec<ProcBytes> {
        for (&inode, &(rx, tx)) in counters {
            let Some(p) = owner(inode) else { continue };
            let (din, dout) = match (self.primed, self.last.get(&inode)) {
                (false, _) => (0, 0),
                (true, Some(&(prx, ptx))) if rx >= prx && tx >= ptx => (rx - prx, tx - ptx),
                (true, _) => (rx, tx),
            };
            let e = self
                .totals
                .entry(p.pid)
                .or_insert_with(|| (p.clone(), 0, 0));
            if e.0.name != p.name {
                // pid reused by another program: start over.
                *e = (p, 0, 0);
            }
            e.1 = e.1.saturating_add(din);
            e.2 = e.2.saturating_add(dout);
        }
        self.last.clone_from(counters);
        self.primed = true;
        let mut out: Vec<ProcBytes> = self
            .totals
            .values()
            .map(|(p, i, o)| ProcBytes {
                ts,
                proc_: p.clone(),
                bytes_in: *i,
                bytes_out: *o,
                iface: None,
            })
            .collect();
        out.sort_by_key(|p| p.proc_.pid);
        out
    }
}
