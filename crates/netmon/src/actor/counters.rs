//! Cumulative counters → per-poll deltas.
//!
//! Sources report cumulative byte (and packet) counters per process, socket or interface. [`Counters`] keeps
//! the last value per key and turns each poll into deltas:
//! - the first non-empty poll only primes the baseline (those bytes happened before monitoring started);
//! - a key seen for the first time after that counts in full (a new process or socket started since the
//!   last poll);
//! - a counter that went down counts nothing for that poll and is the new baseline: per-process sources sum
//!   the counters of the sockets open now (macOS `nettop`), so a closed socket lowers the sum; a real reset
//!   (interface reset, pid reused by a same-named process) loses at most one poll's bytes this way, where
//!   counting the whole new value would report every closed socket's lifetime traffic again;
//! - keys not reported for `ttl_ms` are forgotten (process exit, closed socket), and at most `cap` keys are
//!   kept (oldest dropped first).
//!
//! Callers put the process name into process keys, so a pid reused by another program is a new key.

use std::collections::HashMap;
use std::hash::Hash;

#[derive(Debug, Clone, Copy)]
struct Last<const N: usize> {
    values: [u64; N],
    seen: i64,
}

/// Last cumulative values per key; see the module docs.
#[derive(Debug, Clone)]
pub struct Counters<K, const N: usize> {
    last: HashMap<K, Last<N>>,
    primed: bool,
    ttl_ms: i64,
    cap: usize,
}

impl<K: Hash + Eq + Clone, const N: usize> Counters<K, N> {
    /// Forget keys unseen for `ttl_ms`; keep at most `cap` keys.
    pub fn new(ttl_ms: i64, cap: usize) -> Self {
        Self {
            last: HashMap::new(),
            primed: false,
            ttl_ms,
            cap,
        }
    }

    /// Keys tracked.
    pub fn len(&self) -> usize {
        self.last.len()
    }

    /// Whether no key is tracked.
    pub fn is_empty(&self) -> bool {
        self.last.is_empty()
    }

    /// One poll at `now` (unix ms): the non-zero deltas per key, in input order.
    pub fn poll(
        &mut self,
        now: i64,
        samples: impl IntoIterator<Item = (K, [u64; N])>,
    ) -> Vec<(K, [u64; N])> {
        let mut out = Vec::new();
        let mut any = false;
        for (key, values) in samples {
            any = true;
            let delta = match self.last.get(&key) {
                Some(l) => std::array::from_fn(|i| values[i].saturating_sub(l.values[i])),
                None if self.primed => values,
                None => [0; N],
            };
            self.last.insert(key.clone(), Last { values, seen: now });
            if delta.iter().any(|&d| d > 0) {
                out.push((key, delta));
            }
        }
        if any {
            self.primed = true;
        }
        let horizon = now - self.ttl_ms;
        self.last.retain(|_, l| l.seen >= horizon);
        if self.last.len() > self.cap {
            let mut seen: Vec<i64> = self.last.values().map(|l| l.seen).collect();
            seen.sort_unstable();
            let cut = seen[self.last.len() - self.cap];
            let mut excess = self.last.len() - self.cap;
            self.last.retain(|_, l| {
                if excess > 0 && l.seen < cut {
                    excess -= 1;
                    false
                } else {
                    true
                }
            });
            if self.last.len() > self.cap {
                // Ties at the cut: drop arbitrary ones of the oldest age.
                let mut excess = self.last.len() - self.cap;
                self.last.retain(|_, l| {
                    if excess > 0 && l.seen <= cut {
                        excess -= 1;
                        false
                    } else {
                        true
                    }
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type C = Counters<(u32, &'static str), 2>;

    #[test]
    fn first_poll_primes_then_deltas() {
        let mut c = C::new(60_000, 100);
        assert!(c.poll(0, []).is_empty(), "an empty poll does not prime");
        assert!(c.poll(1_000, [((1, "curl"), [500, 100])]).is_empty());
        assert_eq!(
            c.poll(2_000, [((1, "curl"), [800, 150])]),
            vec![((1, "curl"), [300, 50])]
        );
        // No change → no row.
        assert!(c.poll(3_000, [((1, "curl"), [800, 150])]).is_empty());
        // A process that appears after priming counts in full.
        assert_eq!(
            c.poll(4_000, [((2, "ssh"), [10, 20])]),
            vec![((2, "ssh"), [10, 20])]
        );
    }

    #[test]
    fn counter_going_down_is_the_new_baseline() {
        let mut c = C::new(60_000, 100);
        c.poll(0, [((1, "curl"), [1_000, 1_000])]);
        // A socket of the process closed (its bytes left the sum): nothing new in, 1000 new out.
        assert_eq!(
            c.poll(1_000, [((1, "curl"), [40, 2_000])]),
            vec![((1, "curl"), [0, 1_000])]
        );
        assert_eq!(
            c.poll(2_000, [((1, "curl"), [50, 2_010])]),
            vec![((1, "curl"), [10, 10])]
        );
    }

    #[test]
    fn pid_reuse_and_exit() {
        let mut c = C::new(5_000, 100);
        c.poll(0, [((7, "curl"), [100, 100])]);
        // pid 7 now belongs to another program: a new key, counted in full; the old key ages out.
        assert_eq!(
            c.poll(1_000, [((7, "python"), [30, 0])]),
            vec![((7, "python"), [30, 0])]
        );
        assert_eq!(c.len(), 2);
        c.poll(6_500, [((7, "python"), [30, 0])]);
        assert_eq!(c.len(), 1, "curl exited and was forgotten after the ttl");
        // Same name, same pid, a smaller counter: the new baseline; only the counter that grew counts.
        assert_eq!(
            c.poll(7_000, [((7, "python"), [5, 1])]),
            vec![((7, "python"), [0, 1])]
        );
    }

    #[test]
    fn cap_keeps_the_newest_keys() {
        let mut c = Counters::<u32, 1>::new(1_000_000, 3);
        for i in 0..5u32 {
            c.poll(i64::from(i), [(i, [1])]);
        }
        assert_eq!(c.len(), 3);
        // The two oldest were dropped, so they count in full again when they come back.
        assert_eq!(c.poll(10, [(0, [1]), (4, [1])]), vec![(0, [1])]);
    }
}
