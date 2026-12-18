//! Result types of the [`super::NetmonHandle`] API (lane `core`; kept here rather than in `types.rs`, which is
//! frozen) and the pure `net_usage` arithmetic: samples → top talkers, shares, rates and a binned series.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::tools::usage::{Direction, UsageGroup};
use crate::types::ListHit;

/// Most chart bins in a usage series.
pub const MAX_BINS: usize = 60;
/// Series lines in a usage report (the top talkers).
pub const SERIES_LINES: usize = 5;

/// The rollup kind / group name of a [`UsageGroup`].
pub fn group_kind(g: UsageGroup) -> &'static str {
    match g {
        UsageGroup::Process => "process",
        UsageGroup::Host => "host",
        UsageGroup::Domain => "domain",
        UsageGroup::Country => "country",
        UsageGroup::Asn => "asn",
        UsageGroup::Service => "service",
        UsageGroup::Interface => "interface",
    }
}

/// `in` / `out` / `both`.
pub fn direction_name(d: Direction) -> &'static str {
    match d {
        Direction::In => "in",
        Direction::Out => "out",
        Direction::Both => "both",
    }
}

fn pick(d: Direction, i: u64, o: u64) -> u64 {
    match d {
        Direction::In => i,
        Direction::Out => o,
        Direction::Both => i + o,
    }
}

/// One group's bytes in a window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRow {
    /// Group key (process name, host, domain, country, `AS<n> <name>`, service, interface).
    pub key: String,
    /// Bytes received.
    pub bytes_in: u64,
    /// Bytes sent.
    pub bytes_out: u64,
    /// Share of the window's total in the asked direction, 0–1.
    pub share: f64,
    /// Average rate over the covered part of the window in the asked direction, bytes/s.
    pub rate_bps: f64,
}

/// One line of the series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesLine {
    /// Group key.
    pub name: String,
    /// Bytes per bin in the asked direction.
    pub values: Vec<f64>,
}

/// Bytes per bin for the top groups.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSeries {
    /// Bin width, seconds.
    pub bin_secs: u64,
    /// Bin labels, relative to now (`-5m`, `-4m30s`, …, `-30s`), oldest first.
    pub labels: Vec<String>,
    /// One line per top group.
    pub series: Vec<SeriesLine>,
}

/// `net_usage`'s answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageReport {
    /// Asked window, seconds.
    pub window_secs: u64,
    /// Part of the window monitoring actually covers, seconds.
    pub covered_secs: u64,
    /// `1s` (in-memory buckets) or `1m` (stored rollups).
    pub resolution: String,
    /// Group kind.
    pub group_by: String,
    /// `in`, `out` or `both`.
    pub direction: String,
    /// Bytes received in the window (all groups).
    pub total_in: u64,
    /// Bytes sent in the window (all groups).
    pub total_out: u64,
    /// Top groups, largest first.
    pub rows: Vec<UsageRow>,
    /// Groups beyond `top`, summed (`key` is `other (N)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub others: Option<UsageRow>,
    /// Binned series of the top groups.
    pub series: UsageSeries,
}

/// Something seen for the first time (`net_new`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewThing {
    /// `ip`, `domain`, `process`, `country` or `asn`.
    pub kind: String,
    /// The IP, domain, process name, country code or `AS<n> <name>`.
    pub key: String,
    /// First seen, unix ms.
    pub first_seen: i64,
    /// Last seen, unix ms.
    pub last_seen: i64,
    /// The process that first contacted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_process: Option<String>,
    /// Bytes received since first seen (stored minutes).
    pub bytes_in: u64,
    /// Bytes sent since first seen (stored minutes).
    pub bytes_out: u64,
    /// Enabled-list hits.
    #[serde(default)]
    pub list_hits: Vec<ListHit>,
}

/// One timestamped group sample.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Bucket/minute start, unix ms.
    pub ts: i64,
    /// Group key.
    pub key: String,
    /// Bytes received.
    pub bytes_in: u64,
    /// Bytes sent.
    pub bytes_out: u64,
}

/// What [`usage`] is asked.
#[derive(Debug, Clone, Copy)]
pub struct UsageQuery {
    /// Now, unix ms.
    pub now: i64,
    /// Window length, ms.
    pub window_ms: i64,
    /// Covered part of the window, ms.
    pub covered_ms: i64,
    /// Sample resolution, ms (1 000 or 60 000).
    pub resolution_ms: i64,
    /// Group kind.
    pub group: UsageGroup,
    /// Direction ranked and charted.
    pub direction: Direction,
    /// Rows to list.
    pub top: usize,
}

/// `-5m`, `-1h30m`, `-45s`.
pub fn ago(ms: i64) -> String {
    let s = (ms / 1_000).max(0);
    if s == 0 {
        return "now".into();
    }
    let (d, h, m, sec) = (s / 86_400, s % 86_400 / 3_600, s % 3_600 / 60, s % 60);
    let mut out = String::from("-");
    for (v, u) in [(d, "d"), (h, "h"), (m, "m"), (sec, "s")] {
        if v > 0 {
            out.push_str(&format!("{v}{u}"));
        }
    }
    out
}

/// Top talkers, shares, rates and the binned series of `samples` (each inside `[now - window, now)`).
pub fn usage(q: UsageQuery, samples: &[Sample]) -> UsageReport {
    let start = q.now - q.window_ms;
    let mut per: HashMap<&str, (u64, u64)> = HashMap::new();
    let (mut total_in, mut total_out) = (0u64, 0u64);
    for s in samples.iter().filter(|s| s.ts >= start) {
        let e = per.entry(&s.key).or_default();
        e.0 += s.bytes_in;
        e.1 += s.bytes_out;
        total_in += s.bytes_in;
        total_out += s.bytes_out;
    }
    let total = pick(q.direction, total_in, total_out);
    let secs = (q.covered_ms.max(1_000) as f64) / 1_000.0;
    let row = |key: String, i: u64, o: u64| {
        let v = pick(q.direction, i, o);
        UsageRow {
            key,
            bytes_in: i,
            bytes_out: o,
            share: if total > 0 {
                v as f64 / total as f64
            } else {
                0.0
            },
            rate_bps: v as f64 / secs,
        }
    };
    let mut ranked: Vec<(&str, (u64, u64))> = per
        .into_iter()
        .filter(|(_, (i, o))| pick(q.direction, *i, *o) > 0)
        .collect();
    ranked.sort_by(|a, b| {
        pick(q.direction, b.1.0, b.1.1)
            .cmp(&pick(q.direction, a.1.0, a.1.1))
            .then(a.0.cmp(b.0))
    });
    let rest = ranked.split_off(ranked.len().min(q.top));
    let rows: Vec<UsageRow> = ranked
        .iter()
        .map(|(k, (i, o))| row((*k).to_owned(), *i, *o))
        .collect();
    let others = (!rest.is_empty()).then(|| {
        let (i, o) = rest
            .iter()
            .fold((0, 0), |(a, b), (_, (i, o))| (a + i, b + o));
        row(format!("other ({})", rest.len()), i, o)
    });

    // Bins: at least the resolution, at most MAX_BINS of them across the window.
    let (window, res) = (q.window_ms.max(1) as u64, q.resolution_ms.max(1) as u64);
    let bin = window.div_ceil(MAX_BINS as u64).max(res).div_ceil(res) * res;
    let n = window.div_ceil(bin).max(1) as usize;
    let bin = bin as i64;
    let first = q.now - n as i64 * bin;
    let labels: Vec<String> = (0..n)
        .map(|i| ago(q.now - (first + i as i64 * bin)))
        .collect();
    let lines: Vec<String> = rows
        .iter()
        .take(SERIES_LINES)
        .map(|r| r.key.clone())
        .collect();
    let mut values = vec![vec![0f64; n]; lines.len()];
    for s in samples.iter().filter(|s| s.ts >= start) {
        if let Some(li) = lines.iter().position(|l| *l == s.key) {
            let bi = (((s.ts - first) / bin).max(0) as usize).min(n - 1);
            values[li][bi] += pick(q.direction, s.bytes_in, s.bytes_out) as f64;
        }
    }
    UsageReport {
        window_secs: (q.window_ms / 1_000) as u64,
        covered_secs: (q.covered_ms.clamp(0, q.window_ms) / 1_000) as u64,
        resolution: if q.resolution_ms >= 60_000 {
            "1m"
        } else {
            "1s"
        }
        .into(),
        group_by: group_kind(q.group).into(),
        direction: direction_name(q.direction).into(),
        total_in,
        total_out,
        rows,
        others,
        series: UsageSeries {
            bin_secs: (bin / 1_000) as u64,
            labels,
            series: lines
                .into_iter()
                .zip(values)
                .map(|(name, values)| SeriesLine { name, values })
                .collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(ts: i64, key: &str, i: u64, o: u64) -> Sample {
        Sample {
            ts,
            key: key.into(),
            bytes_in: i,
            bytes_out: o,
        }
    }

    fn q(window_ms: i64, direction: Direction, top: usize) -> UsageQuery {
        UsageQuery {
            now: 600_000,
            window_ms,
            covered_ms: window_ms,
            resolution_ms: 1_000,
            group: UsageGroup::Process,
            direction,
            top,
        }
    }

    #[test]
    fn rollup_math_shares_rates_and_others() {
        let samples = [
            s(300_000, "Dropbox", 600, 0),
            s(301_000, "Dropbox", 600, 100),
            s(302_000, "Safari", 300, 50),
            s(303_000, "curl", 100, 0),
            s(304_000, "ssh", 0, 400),
            // Before the window: ignored.
            s(299_999, "Dropbox", 1_000_000, 0),
        ];
        let r = usage(q(300_000, Direction::In, 2), &samples);
        assert_eq!((r.total_in, r.total_out), (1_600, 550));
        assert_eq!(
            r.rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["Dropbox", "Safari"]
        );
        assert_eq!((r.rows[0].bytes_in, r.rows[0].bytes_out), (1_200, 100));
        assert!((r.rows[0].share - 0.75).abs() < 1e-9);
        assert!((r.rows[0].rate_bps - 4.0).abs() < 1e-9, "1200 B over 300 s");
        // ssh sent but received nothing: not a talker for `in`.
        let o = r.others.unwrap();
        assert_eq!((o.key.as_str(), o.bytes_in), ("other (1)", 100));
        let r = usage(q(300_000, Direction::Out, 10), &samples);
        assert_eq!(r.rows[0].key, "ssh");
        let r = usage(q(300_000, Direction::Both, 10), &samples);
        assert_eq!(
            r.rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["Dropbox", "ssh", "Safari", "curl"]
        );
        assert!(r.others.is_none());
    }

    #[test]
    fn series_bins_cover_the_window() {
        let samples = [
            s(300_000, "a", 10, 0),
            s(599_000, "a", 5, 0),
            s(450_000, "b", 1, 0),
        ];
        let r = usage(q(300_000, Direction::In, 10), &samples);
        assert_eq!(r.series.bin_secs, 5);
        assert_eq!(r.series.labels.len(), 60);
        assert_eq!(r.series.labels[0], "-5m");
        assert_eq!(r.series.labels[59], "-5s");
        let a = &r.series.series[0];
        assert_eq!(
            (a.name.as_str(), a.values[0], a.values[59]),
            ("a", 10.0, 5.0)
        );
        assert_eq!(a.values.iter().sum::<f64>(), 15.0);
        // A 1-minute window at 1 s resolution: 60 bins of 1 s.
        let r = usage(q(60_000, Direction::In, 10), &[]);
        assert_eq!((r.series.bin_secs, r.series.labels.len()), (1, 60));
        // 30 days at 1 min resolution: bins are whole minutes.
        let mut big = q(30 * 86_400_000, Direction::In, 10);
        big.resolution_ms = 60_000;
        big.now = 40 * 86_400_000;
        let r = usage(big, &[]);
        assert_eq!(r.series.bin_secs, 43_200);
        assert_eq!(r.resolution, "1m");
    }

    #[test]
    fn rate_uses_the_covered_part_only() {
        let mut query = q(3_600_000, Direction::In, 10);
        query.covered_ms = 60_000;
        let r = usage(query, &[s(590_000, "a", 6_000, 0)]);
        assert!((r.rows[0].rate_bps - 100.0).abs() < 1e-9);
        assert_eq!((r.window_secs, r.covered_secs), (3_600, 60));
        assert_eq!(ago(90_000), "-1m30s");
        assert_eq!(ago(0), "now");
    }
}
