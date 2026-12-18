//! `<data_dir>/netmon/netmon.sqlite` (lane `core`, 251 C2/C7): `rollups_1m` (1-minute byte rollups per group,
//! 30 days), `seen` (first/last time a domain, IP, ASN, country, process or process→domain was seen, 90 days),
//! `findings` (DNS/traffic findings, 90 days) and `dns_log` (resolver events, 7 days and at most
//! [`MAX_DNS_LOG_ROWS`] rows). The schema is versioned with `PRAGMA user_version` ([`MIGRATIONS`]); retention is
//! applied by [`Store::prune`], which the actor calls hourly.
//!
//! The store is synchronous (rusqlite): the actor writes from its own thread, tools read through
//! `spawn_blocking`. Everything here is local; nothing is uploaded.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::types::{DnsEvent, Finding};

/// File name of the store under `<data_dir>/netmon/`.
pub const DB_FILE: &str = "netmon.sqlite";

/// Path of the store for `data_dir`.
pub fn db_path(data_dir: &Path) -> PathBuf {
    crate::netmon_dir(data_dir).join(DB_FILE)
}

const DAY_MS: i64 = 86_400_000;
/// Rollups are kept this long.
pub const ROLLUP_RETENTION_MS: i64 = 30 * DAY_MS;
/// Seen-set entries not seen again for this long are forgotten.
pub const SEEN_RETENTION_MS: i64 = 90 * DAY_MS;
/// Findings not seen again for this long are dropped.
pub const FINDING_RETENTION_MS: i64 = 90 * DAY_MS;
/// DNS log rows are kept this long ...
pub const DNS_LOG_RETENTION_MS: i64 = 7 * DAY_MS;
/// ... and at most this many (newest kept).
pub const MAX_DNS_LOG_ROWS: i64 = 200_000;

/// Schema migrations, applied in order; `PRAGMA user_version` is the number applied.
pub const MIGRATIONS: &[&str] = &[
    // 1: the phase-1 schema.
    "CREATE TABLE rollups_1m (
        ts INTEGER NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL,
        bytes_in INTEGER NOT NULL, bytes_out INTEGER NOT NULL, packets INTEGER,
        PRIMARY KEY (kind, ts, key)) WITHOUT ROWID;
     CREATE INDEX rollups_1m_ts ON rollups_1m (ts);
     CREATE TABLE seen (
        kind TEXT NOT NULL, key TEXT NOT NULL, first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL,
        first_process TEXT, PRIMARY KEY (kind, key)) WITHOUT ROWID;
     CREATE INDEX seen_first ON seen (kind, first_seen);
     CREATE INDEX seen_last ON seen (last_seen);
     CREATE TABLE findings (
        id TEXT PRIMARY KEY, kind TEXT NOT NULL, severity TEXT NOT NULL,
        first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL, json TEXT NOT NULL);
     CREATE INDEX findings_last ON findings (last_seen);
     CREATE TABLE dns_log (id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, json TEXT NOT NULL);
     CREATE INDEX dns_log_ts ON dns_log (ts);",
];

/// What a `seen` row is about. The key formats match the `rollups_1m` keys of the same kind so `net_new` can
/// join bytes: an IP as text, a registrable domain, a process name, an ISO country code, `AS<n> <name>`, and
/// `<process> → <domain>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeenKind {
    /// Registrable domain.
    Domain,
    /// Remote IP.
    Ip,
    /// Autonomous system.
    Asn,
    /// Country code.
    Country,
    /// Process that went online.
    Process,
    /// A process contacting a registrable domain.
    ProcessDomain,
}

impl SeenKind {
    /// The `kind` column value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::Ip => "ip",
            Self::Asn => "asn",
            Self::Country => "country",
            Self::Process => "process",
            Self::ProcessDomain => "process_domain",
        }
    }
}

/// One `rollups_1m` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollup {
    /// Minute start, unix ms.
    pub ts: i64,
    /// Group kind (`process`, `interface`, `ip`, `host`, `domain`, `country`, `asn`, `service`).
    pub kind: String,
    /// Group key.
    pub key: String,
    /// Bytes received in the minute.
    pub bytes_in: u64,
    /// Bytes sent in the minute.
    pub bytes_out: u64,
    /// Packets (interfaces only).
    pub packets: Option<u64>,
}

/// One `seen` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// Kind.
    pub kind: SeenKind,
    /// Key.
    pub key: String,
    /// First seen, unix ms.
    pub first_seen: i64,
    /// Last seen, unix ms.
    pub last_seen: i64,
    /// The process that first contacted it, when known.
    pub first_process: Option<String>,
}

/// What the store knows about one destination (`net_lookup`'s "seen here").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenSummary {
    /// First seen on this engine, unix ms.
    pub first_seen: i64,
    /// Last seen on this engine, unix ms.
    pub last_seen: i64,
    /// The process that first contacted it, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_process: Option<String>,
    /// Processes seen contacting it (registrable domains only; at most [`MAX_SUMMARY_PROCESSES`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<String>,
}

/// Most processes in a [`SeenSummary`].
pub const MAX_SUMMARY_PROCESSES: usize = 20;

/// What [`Store::prune`] removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pruned {
    /// Rollup rows.
    pub rollups: usize,
    /// Seen rows.
    pub seen: usize,
    /// Finding rows.
    pub findings: usize,
    /// DNS log rows.
    pub dns_log: usize,
}

/// The netmon SQLite store.
pub struct Store {
    conn: Connection,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Open (creating and migrating) `<data_dir>/netmon/netmon.sqlite`.
    pub fn open_in(data_dir: &Path) -> anyhow::Result<Self> {
        Self::open(&db_path(data_dir))
    }

    /// Open (creating and migrating) the store at `path`.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::init(conn, Some(path.to_path_buf()))
    }

    /// An in-memory store (tests, or when the data dir is not writable).
    pub fn in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(mut conn: Connection, path: Option<PathBuf>) -> anyhow::Result<Self> {
        migrate(&mut conn)?;
        Ok(Self { conn, path })
    }

    /// The schema version (`PRAGMA user_version`).
    pub fn version(&self) -> anyhow::Result<usize> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize)
    }

    /// File path (`None` in memory).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Add `rows` to the rollups (a minute flushed twice adds up).
    pub fn add_rollups(&mut self, rows: &[Rollup]) -> anyhow::Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO rollups_1m (ts, kind, key, bytes_in, bytes_out, packets) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (kind, ts, key) DO UPDATE SET bytes_in = bytes_in + excluded.bytes_in,
                   bytes_out = bytes_out + excluded.bytes_out,
                   packets = CASE WHEN packets IS NULL AND excluded.packets IS NULL THEN NULL
                             ELSE coalesce(packets, 0) + coalesce(excluded.packets, 0) END",
            )?;
            for r in rows {
                st.execute(params![
                    r.ts,
                    r.kind,
                    r.key,
                    r.bytes_in as i64,
                    r.bytes_out as i64,
                    r.packets.map(|p| p as i64)
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Rollups of `kind` with `since <= ts < until`, oldest first.
    pub fn rollups(&self, kind: &str, since: i64, until: i64) -> anyhow::Result<Vec<Rollup>> {
        let mut st = self.conn.prepare_cached(
            "SELECT ts, kind, key, bytes_in, bytes_out, packets FROM rollups_1m
             WHERE kind = ?1 AND ts >= ?2 AND ts < ?3 ORDER BY ts",
        )?;
        let rows = st.query_map(params![kind, since, until], |r| {
            Ok(Rollup {
                ts: r.get(0)?,
                kind: r.get(1)?,
                key: r.get(2)?,
                bytes_in: r.get::<_, i64>(3)? as u64,
                bytes_out: r.get::<_, i64>(4)? as u64,
                packets: r.get::<_, Option<i64>>(5)?.map(|p| p as u64),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Bytes `(in, out)` of one rollup key since `since`.
    pub fn bytes_of(&self, kind: &str, key: &str, since: i64) -> anyhow::Result<(u64, u64)> {
        let (i, o): (i64, i64) = self.conn.query_row(
            "SELECT coalesce(sum(bytes_in), 0), coalesce(sum(bytes_out), 0) FROM rollups_1m
             WHERE kind = ?1 AND key = ?2 AND ts >= ?3",
            params![kind, key, since],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((i as u64, o as u64))
    }

    /// Start of the oldest rollup minute, if any.
    pub fn first_rollup(&self) -> anyhow::Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT min(ts) FROM rollups_1m", [], |r| r.get(0))?)
    }

    /// Record sightings `(kind, key, ts, process)`: a new key gets `first_seen = ts` and `first_process`; a
    /// known one moves `last_seen` forward (and `first_seen` back, keeping the earlier process).
    pub fn see(&mut self, items: &[(SeenKind, String, i64, Option<String>)]) -> anyhow::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO seen (kind, key, first_seen, last_seen, first_process) VALUES (?1, ?2, ?3, ?3, ?4)
                 ON CONFLICT (kind, key) DO UPDATE SET
                   first_process = CASE WHEN excluded.first_seen < first_seen THEN excluded.first_process
                                        ELSE coalesce(first_process, excluded.first_process) END,
                   first_seen = min(first_seen, excluded.first_seen),
                   last_seen = max(last_seen, excluded.last_seen)",
            )?;
            for (kind, key, ts, process) in items {
                st.execute(params![kind.as_str(), key, ts, process])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// First time `key` of `kind` was seen.
    pub fn first_seen(&self, kind: SeenKind, key: &str) -> anyhow::Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT first_seen FROM seen WHERE kind = ?1 AND key = ?2",
                params![kind.as_str(), key],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Keys of `kind` first seen at or after `since`, oldest first, at most `limit`.
    pub fn new_since(&self, kind: SeenKind, since: i64, limit: usize) -> anyhow::Result<Vec<Seen>> {
        let mut st = self.conn.prepare_cached(
            "SELECT key, first_seen, last_seen, first_process FROM seen
             WHERE kind = ?1 AND first_seen >= ?2 ORDER BY first_seen LIMIT ?3",
        )?;
        let rows = st.query_map(params![kind.as_str(), since, limit as i64], |r| {
            Ok(Seen {
                kind,
                key: r.get(0)?,
                first_seen: r.get(1)?,
                last_seen: r.get(2)?,
                first_process: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Count of keys of `kind` first seen at or after `since`.
    pub fn count_new_since(&self, kind: SeenKind, since: i64) -> anyhow::Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT count(*) FROM seen WHERE kind = ?1 AND first_seen >= ?2",
            params![kind.as_str(), since],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Oldest `first_seen` of any seen row (when the history starts).
    pub fn seen_since(&self) -> anyhow::Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT min(first_seen) FROM seen", [], |r| r.get(0))?)
    }

    /// First/last seen of `key` of `kind`, with the processes seen contacting it when `kind` is
    /// [`SeenKind::Domain`].
    pub fn seen_summary(&self, kind: SeenKind, key: &str) -> anyhow::Result<Option<SeenSummary>> {
        let row = self
            .conn
            .query_row(
                "SELECT first_seen, last_seen, first_process FROM seen WHERE kind = ?1 AND key = ?2",
                params![kind.as_str(), key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((first_seen, last_seen, first_process)) = row else {
            return Ok(None);
        };
        let mut processes = Vec::new();
        if kind == SeenKind::Domain {
            let suffix = format!(" → {key}");
            let mut st = self.conn.prepare_cached(
                "SELECT key FROM seen WHERE kind = ?1 AND substr(key, -?2) = ?3 ORDER BY last_seen DESC LIMIT ?4",
            )?;
            let rows = st.query_map(
                params![
                    SeenKind::ProcessDomain.as_str(),
                    suffix.chars().count() as i64,
                    suffix,
                    MAX_SUMMARY_PROCESSES as i64
                ],
                |r| r.get::<_, String>(0),
            )?;
            for k in rows {
                let k = k?;
                processes.push(k[..k.len() - suffix.len()].to_owned());
            }
        }
        Ok(Some(SeenSummary {
            first_seen,
            last_seen,
            first_process,
            processes,
        }))
    }

    /// When registrable domain `registrable` was first seen (the DNS analyzer's [`crate::dns::DomainHistory`]).
    pub fn domain_first_seen(&self, registrable: &str) -> Option<i64> {
        self.first_seen(SeenKind::Domain, registrable)
            .ok()
            .flatten()
    }

    /// Note that registrable domain `registrable` was seen at `ts` (the DNS analyzer's
    /// [`crate::dns::DomainHistory`]).
    pub fn record_domain(&mut self, registrable: &str, ts: i64) {
        if let Err(e) = self.see(&[(SeenKind::Domain, registrable.to_owned(), ts, None)]) {
            tracing::debug!("netmon store: record domain failed: {e:#}");
        }
    }

    /// Insert or update findings by id (first_seen kept, last_seen and the body refreshed).
    pub fn put_findings(&mut self, findings: &[Finding]) -> anyhow::Result<()> {
        if findings.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO findings (id, kind, severity, first_seen, last_seen, json) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (id) DO UPDATE SET last_seen = max(last_seen, excluded.last_seen),
                   first_seen = min(first_seen, excluded.first_seen), severity = excluded.severity,
                   json = excluded.json",
            )?;
            for f in findings {
                let sev = serde_json::to_value(f.severity)?;
                st.execute(params![
                    f.id,
                    f.kind,
                    sev.as_str().unwrap_or_default(),
                    f.first_seen,
                    f.last_seen,
                    serde_json::to_string(f)?
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Findings last seen at or after `since`, newest first, at most `limit` (first_seen from the table).
    pub fn findings(&self, since: i64, limit: usize) -> anyhow::Result<Vec<Finding>> {
        let mut st = self.conn.prepare_cached(
            "SELECT json, first_seen, last_seen FROM findings WHERE last_seen >= ?1 ORDER BY last_seen DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![since, limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (json, first, last) = row?;
            if let Ok(mut f) = serde_json::from_str::<Finding>(&json) {
                f.first_seen = first;
                f.last_seen = last;
                out.push(f);
            }
        }
        Ok(out)
    }

    /// Append DNS events to the log.
    pub fn log_dns(&mut self, events: &[DnsEvent]) -> anyhow::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached("INSERT INTO dns_log (ts, json) VALUES (?1, ?2)")?;
            for e in events {
                st.execute(params![e.ts, serde_json::to_string(e)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Logged DNS events with `ts >= since`, newest first, at most `limit`.
    pub fn dns_log(&self, since: i64, limit: usize) -> anyhow::Result<Vec<DnsEvent>> {
        let mut st = self.conn.prepare_cached(
            "SELECT json FROM dns_log WHERE ts >= ?1 ORDER BY ts DESC, id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![since, limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            if let Ok(e) = serde_json::from_str(&json?) {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// Apply retention as of `now` (unix ms): rollups 30 d, seen 90 d, findings 90 d, DNS log 7 d and
    /// [`MAX_DNS_LOG_ROWS`].
    pub fn prune(&mut self, now: i64) -> anyhow::Result<Pruned> {
        let tx = self.conn.transaction()?;
        let rollups = tx.execute(
            "DELETE FROM rollups_1m WHERE ts < ?1",
            [now - ROLLUP_RETENTION_MS],
        )?;
        let seen = tx.execute(
            "DELETE FROM seen WHERE last_seen < ?1",
            [now - SEEN_RETENTION_MS],
        )?;
        let findings = tx.execute(
            "DELETE FROM findings WHERE last_seen < ?1",
            [now - FINDING_RETENTION_MS],
        )?;
        let mut dns_log = tx.execute(
            "DELETE FROM dns_log WHERE ts < ?1",
            [now - DNS_LOG_RETENTION_MS],
        )?;
        dns_log += tx.execute(
            "DELETE FROM dns_log WHERE id NOT IN (SELECT id FROM dns_log ORDER BY id DESC LIMIT ?1)",
            [MAX_DNS_LOG_ROWS],
        )?;
        tx.commit()?;
        Ok(Pruned {
            rollups,
            seen,
            findings,
            dns_log,
        })
    }

    /// Row counts per table (for `net_status`).
    pub fn counts(&self) -> anyhow::Result<Vec<(&'static str, u64)>> {
        let mut out = Vec::new();
        for t in ["rollups_1m", "seen", "findings", "dns_log"] {
            let n: i64 = self
                .conn
                .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))?;
            out.push((t, n as u64));
        }
        Ok(out)
    }
}

fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let have = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
    anyhow::ensure!(
        have <= MIGRATIONS.len(),
        "netmon.sqlite has schema version {have}, newer than this build's {}",
        MIGRATIONS.len()
    );
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(have) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

/// Bytes used by everything under `<data_dir>/netmon/` (`net_status` "disk used").
pub fn disk_used(data_dir: &Path) -> u64 {
    fn walk(p: &Path) -> u64 {
        let Ok(rd) = std::fs::read_dir(p) else {
            return 0;
        };
        rd.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => 0,
            })
            .sum()
    }
    walk(&crate::netmon_dir(data_dir))
}

#[cfg(test)]
mod tests;
