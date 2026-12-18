//! The in-memory rolling window: one bucket per second for [`MEM_SPAN_MS`] (10 minutes), each holding byte
//! deltas per [`Key`]. Minutes that end are aggregated ([`Windows::minute`]) and written to `rollups_1m`.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;

use crate::types::Proto;

/// How far back the 1 s buckets reach.
pub const MEM_SPAN_MS: i64 = 10 * 60_000;
/// Most buckets kept (one per second of [`MEM_SPAN_MS`]).
pub const MAX_BUCKETS: usize = (MEM_SPAN_MS / 1_000) as usize;
/// Most distinct keys in one bucket; more go to the bucket's `overflow` (still in the totals).
pub const MAX_BUCKET_KEYS: usize = 4_096;

/// A remote endpoint bytes were exchanged with.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Endpoint {
    /// Remote address.
    pub ip: IpAddr,
    /// Remote port.
    pub port: u16,
    /// Transport.
    pub proto: Proto,
}

/// What a byte delta is attributed to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// A process, by name.
    Process(String),
    /// A network interface.
    Iface(String),
    /// A remote endpoint (per-socket counters).
    Remote(Endpoint),
}

/// One second of deltas.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bucket {
    /// Second start, unix ms.
    pub ts: i64,
    /// `(in, out)` bytes per key.
    pub bytes: HashMap<Key, (u64, u64)>,
    /// Packets per interface.
    pub packets: HashMap<String, u64>,
    /// `(in, out)` bytes of keys beyond [`MAX_BUCKET_KEYS`].
    pub overflow: (u64, u64),
}

/// The rolling 1 s buckets, oldest first.
#[derive(Debug, Clone, Default)]
pub struct Windows {
    buckets: VecDeque<Bucket>,
}

fn second(ts: i64) -> i64 {
    ts - ts.rem_euclid(1_000)
}

/// Start of the minute holding `ts`.
pub fn minute(ts: i64) -> i64 {
    ts - ts.rem_euclid(60_000)
}

impl Windows {
    /// Buckets held.
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    /// Whether no bucket is held.
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    /// Start of the oldest bucket.
    pub fn first_ts(&self) -> Option<i64> {
        self.buckets.front().map(|b| b.ts)
    }

    fn bucket(&mut self, ts: i64) -> &mut Bucket {
        let s = second(ts);
        let i = match self.buckets.iter().rposition(|b| b.ts <= s) {
            Some(i) if self.buckets[i].ts == s => i,
            Some(i) => {
                self.buckets.insert(
                    i + 1,
                    Bucket {
                        ts: s,
                        ..Bucket::default()
                    },
                );
                i + 1
            }
            None => {
                self.buckets.push_front(Bucket {
                    ts: s,
                    ..Bucket::default()
                });
                0
            }
        };
        &mut self.buckets[i]
    }

    /// Add `(bytes_in, bytes_out)` for `key` at `ts`.
    pub fn add(&mut self, ts: i64, key: Key, bytes_in: u64, bytes_out: u64) {
        let b = self.bucket(ts);
        if b.bytes.len() >= MAX_BUCKET_KEYS && !b.bytes.contains_key(&key) {
            b.overflow.0 += bytes_in;
            b.overflow.1 += bytes_out;
            return;
        }
        let e = b.bytes.entry(key).or_default();
        e.0 += bytes_in;
        e.1 += bytes_out;
    }

    /// Add `packets` for interface `iface` at `ts`.
    pub fn add_packets(&mut self, ts: i64, iface: &str, packets: u64) {
        *self.bucket(ts).packets.entry(iface.to_owned()).or_default() += packets;
    }

    /// Drop buckets older than [`MEM_SPAN_MS`] before `now`, and any beyond [`MAX_BUCKETS`].
    pub fn evict(&mut self, now: i64) {
        let horizon = second(now) - MEM_SPAN_MS;
        while self.buckets.front().is_some_and(|b| b.ts < horizon)
            || self.buckets.len() > MAX_BUCKETS
        {
            self.buckets.pop_front();
        }
    }

    /// Buckets with `ts >= since`, oldest first.
    pub fn since(&self, since: i64) -> impl Iterator<Item = &Bucket> {
        self.buckets.iter().filter(move |b| b.ts >= since)
    }

    /// Sum of the buckets of the minute starting at `start`: bytes per key, packets per interface.
    pub fn minute(&self, start: i64) -> (HashMap<Key, (u64, u64)>, HashMap<String, u64>) {
        let mut bytes: HashMap<Key, (u64, u64)> = HashMap::new();
        let mut packets: HashMap<String, u64> = HashMap::new();
        for b in self
            .buckets
            .iter()
            .filter(|b| b.ts >= start && b.ts < start + 60_000)
        {
            for (k, (i, o)) in &b.bytes {
                let e = bytes.entry(k.clone()).or_default();
                e.0 += i;
                e.1 += o;
            }
            for (k, n) in &b.packets {
                *packets.entry(k.clone()).or_default() += n;
            }
        }
        (bytes, packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> Key {
        Key::Process(name.into())
    }

    #[test]
    fn deltas_land_in_their_second() {
        let mut w = Windows::default();
        w.add(1_000, p("a"), 1, 2);
        w.add(1_999, p("a"), 1, 0);
        w.add(2_000, p("a"), 5, 5);
        // Late sample for an earlier second goes into that second, in order.
        w.add(500, p("b"), 7, 0);
        let ts: Vec<i64> = w.since(i64::MIN).map(|b| b.ts).collect();
        assert_eq!(ts, [0, 1_000, 2_000]);
        let b: Vec<&Bucket> = w.since(1_000).collect();
        assert_eq!(b[0].bytes[&p("a")], (2, 2));
        assert_eq!(b[1].bytes[&p("a")], (5, 5));
    }

    #[test]
    fn window_keeps_ten_minutes() {
        let mut w = Windows::default();
        for s in 0..700i64 {
            w.add(s * 1_000, p("a"), 1, 1);
        }
        w.evict(699_000);
        // The 600 buckets of the last 10 minutes: 100 s … 699 s.
        assert_eq!(w.len(), 600);
        assert_eq!(w.first_ts(), Some(100_000));
        assert!(w.len() <= MAX_BUCKETS);
    }

    #[test]
    fn bucket_key_cap_overflows_into_totals() {
        let mut w = Windows::default();
        for i in 0..MAX_BUCKET_KEYS + 10 {
            w.add(0, p(&i.to_string()), 1, 2);
        }
        let b = w.since(0).next().unwrap();
        assert_eq!(b.bytes.len(), MAX_BUCKET_KEYS);
        assert_eq!(b.overflow, (10, 20));
        // A key already present keeps counting.
        w.add(0, p("0"), 1, 1);
        assert_eq!(w.since(0).next().unwrap().bytes[&p("0")], (2, 3));
    }

    #[test]
    fn minute_aggregates_its_seconds_only() {
        let mut w = Windows::default();
        w.add(59_999, p("a"), 1, 1);
        w.add(60_000, p("a"), 2, 2);
        w.add(119_999, p("a"), 3, 3);
        w.add(120_000, p("a"), 100, 100);
        w.add_packets(60_500, "en0", 4);
        let (bytes, packets) = w.minute(60_000);
        assert_eq!(bytes[&p("a")], (5, 5));
        assert_eq!(packets["en0"], 4);
        assert_eq!(minute(119_999), 60_000);
        assert_eq!(minute(-1), -60_000);
    }
}
