//! `<data_dir>/link.sqlite` (69 decision 3): `devices` and `pending` as
//! replicated records. The roster store's shape (WAL, 4 conns, busy 5 s,
//! `sqlx::migrate!`). Reads are async; the in-memory registries in
//! [`crate::devices`] answer conn tasks synchronously and hand every mutation
//! to one ordered writer task ([`Store::write`]), so a rename queued after an
//! insert lands after it. `hlc` is left NULL: the replica stamps it at capture.

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::Row as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use tokio::sync::mpsc;

use crate::devices::{PushReg, Row, WidgetPushReg};
use crate::identity::{b64, unb64};

/// Sqlite file under `data_dir`.
pub const DB: &str = "link.sqlite";

/// The tables `replica::attach` takes.
pub const TABLES: &[&str] = &["devices", "pending"];

/// One `pending` row as stored (the PSK sealed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRow {
    /// base64url of 16 random bytes.
    pub id: String,
    /// `nonce ‖ XChaCha20-Poly1305(mesh key, aad = id, psk)`.
    pub psk_sealed: Vec<u8>,
    /// The harness name the QR shows.
    pub name: String,
    /// Unix ms.
    pub created_ms: u64,
    /// Unix ms; live while `now < expires_ms`.
    pub expires_ms: u64,
}

/// One queued mutation.
#[derive(Clone, Debug)]
pub enum Op {
    /// Upsert a device row (including optional PQ keys and confirmation timestamps).
    PutDevice(Box<Row>),
    /// Set `v2_confirmed_ms = at_ms` if not already set (first v2 session completed).
    ConfirmV2 {
        /// `Device.id`.
        id: String,
        /// Unix ms.
        at_ms: u64,
    },
    /// Atomically confirm `theuth-link-3`: pins `mldsa_pub` if currently NULL, sets
    /// `v3_confirmed_ms = at_ms` if NULL, and sets `v2_confirmed_ms = at_ms` if NULL.
    ConfirmV3 {
        /// `Device.id`.
        id: String,
        /// Device ML-DSA-65 verifying key (base64url) learned on TOFU upgrade, if any.
        mldsa_pub: Option<String>,
        /// Unix ms.
        at_ms: u64,
    },
    /// `revoked_ms = at_ms`: refused by every hub, the row stays.
    Revoke {
        /// `Device.id`.
        id: String,
        /// Unix ms.
        at_ms: u64,
    },
    /// `name = name`.
    Rename {
        /// `Device.id`.
        id: String,
        /// New display name.
        name: String,
    },
    /// `last_seen_ms = at_ms` (session close).
    TouchLastSeen {
        /// `Device.id`.
        id: String,
        /// Unix ms.
        at_ms: u64,
    },
    /// Set (`Some`) or clear (`None`) push notification registration columns (42 §5.2).
    SetPush {
        /// `Device.id`.
        id: String,
        /// Registration payload, or `None` to clear push columns (resetting `push_turns` to 1).
        push: Option<PushReg>,
    },
    /// Set (`Some`) or clear (`None`) WidgetKit APNs push registration columns (T-822).
    SetWidgetPush {
        /// `Device.id`.
        id: String,
        /// WidgetKit push registration, or `None` to clear widget push columns.
        widget_push: Option<WidgetPushReg>,
    },
    /// Insert a pending row.
    PutPending(PendingRow),
    /// Consumed or expired.
    DeletePending(String),
    /// Delete a device row (replicated as a row delete). [`crate::devices::Devices::delete`]
    /// revokes first, so a delete that loses to a newer column write leaves the row revoked.
    DeleteDevice(String),
    /// Housekeeping at `now_ms`: delete `pending` rows past `expires_ms` (whatever mesh key
    /// sealed them) and devices revoked [`crate::devices::REVOKED_TTL_MS`] ago or longer.
    Purge {
        /// Unix ms.
        now_ms: u64,
    },
}

/// Handle to `<data_dir>/link.sqlite`. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    writer: mpsc::UnboundedSender<Op>,
}

impl Store {
    /// Open or create the file, run the migrations, start the writer task.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .pragma("auto_vacuum", "INCREMENTAL")
            .pragma("temp_store", "MEMORY")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        platform::startup::migrate::run("link", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run migrations")?;
        if let Err(e) = platform::startup::ensure_incremental_auto_vacuum(&pool, path, "link").await
        {
            tracing::warn!("link: auto_vacuum migration failed: {e:#}; continuing");
        }
        let (writer, mut rx) = mpsc::unbounded_channel::<Op>();
        let p = pool.clone();
        tokio::spawn(async move {
            while let Some(op) = rx.recv().await {
                if let Err(e) = apply(&p, &op).await {
                    tracing::warn!("link.sqlite: {op:?}: {e:#}");
                }
            }
        });
        Ok(Self { pool, writer })
    }

    /// The underlying pool (`replica::attach` takes it).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Queue one mutation; applied in order by the writer task.
    pub fn write(&self, op: Op) {
        let _ = self.writer.send(op);
    }

    /// Apply one mutation now (the writer task's path; tests and the import).
    pub async fn apply(&self, op: &Op) -> anyhow::Result<()> {
        apply(&self.pool, op).await
    }

    /// Every device row, revoked included, in pairing order.
    pub async fn devices(&self) -> anyhow::Result<Vec<Row>> {
        let rows = sqlx::query(
            "SELECT id, name, platform, static_pub, paired_ms, last_seen_ms, revoked_ms,
                    push_family, push_token, push_app, push_flags, push_keys, push_via, push_at_ms, push_turns,
                    widget_push_token, widget_push_app, widget_push_flags, widget_push_via, widget_push_at_ms,
                    mlkem_pub, v2_confirmed_ms, mldsa_pub, v3_confirmed_ms
             FROM devices
             ORDER BY paired_ms, id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let Some(key) = unb64(&r.get::<Option<String>, _>("static_pub").unwrap_or_default())
                .and_then(|v| <[u8; 32]>::try_from(v).ok())
            else {
                tracing::warn!(
                    "link.sqlite: devices.{}: bad static_pub; skipped",
                    r.get::<String, _>("id")
                );
                continue;
            };
            let push = match (
                r.get::<Option<i64>, _>("push_family")
                    .and_then(|v| u8::try_from(v).ok()),
                r.get::<Option<String>, _>("push_token"),
                r.get::<Option<String>, _>("push_app"),
                r.get::<Option<String>, _>("push_via"),
            ) {
                (Some(family), Some(token), Some(app), Some(via)) => Some(PushReg {
                    family,
                    token,
                    app,
                    flags: r
                        .get::<Option<i64>, _>("push_flags")
                        .and_then(|v| u8::try_from(v).ok())
                        .unwrap_or(0),
                    keys: r.get::<Option<String>, _>("push_keys"),
                    via,
                    at_ms: r.get::<Option<i64>, _>("push_at_ms").unwrap_or_default() as u64,
                    turns: r.get::<Option<i64>, _>("push_turns").unwrap_or(1) != 0,
                }),
                _ => None,
            };
            let widget_push = match (
                r.get::<Option<String>, _>("widget_push_token"),
                r.get::<Option<String>, _>("widget_push_app"),
                r.get::<Option<String>, _>("widget_push_via"),
            ) {
                (Some(token), Some(app), Some(via)) => Some(WidgetPushReg {
                    token,
                    app,
                    flags: r
                        .get::<Option<i64>, _>("widget_push_flags")
                        .and_then(|v| u8::try_from(v).ok())
                        .unwrap_or(0),
                    via,
                    at_ms: r
                        .get::<Option<i64>, _>("widget_push_at_ms")
                        .unwrap_or_default() as u64,
                }),
                _ => None,
            };
            out.push(Row {
                id: r.get("id"),
                key,
                name: r.get::<Option<String>, _>("name").unwrap_or_default(),
                platform: r.get::<Option<String>, _>("platform").unwrap_or_default(),
                paired_at_ms: r.get::<Option<i64>, _>("paired_ms").unwrap_or_default() as u64,
                last_seen_ms: r.get::<Option<i64>, _>("last_seen_ms").unwrap_or_default() as u64,
                revoked_ms: r.get::<Option<i64>, _>("revoked_ms").map(|v| v as u64),
                push,
                widget_push,
                mlkem_pub: r.get("mlkem_pub"),
                v2_confirmed_ms: r.get::<Option<i64>, _>("v2_confirmed_ms").map(|v| v as u64),
                mldsa_pub: r.get("mldsa_pub"),
                v3_confirmed_ms: r.get::<Option<i64>, _>("v3_confirmed_ms").map(|v| v as u64),
            });
        }
        Ok(out)
    }

    /// Every pending row (the caller filters expiry and opens the PSK).
    pub async fn pending(&self) -> anyhow::Result<Vec<PendingRow>> {
        let rows = sqlx::query(
            "SELECT id, psk_sealed, name, created_ms, expires_ms FROM pending ORDER BY created_ms",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| PendingRow {
                id: r.get("id"),
                psk_sealed: unb64(&r.get::<Option<String>, _>("psk_sealed").unwrap_or_default())
                    .unwrap_or_default(),
                name: r.get::<Option<String>, _>("name").unwrap_or_default(),
                created_ms: r.get::<Option<i64>, _>("created_ms").unwrap_or_default() as u64,
                expires_ms: r.get::<Option<i64>, _>("expires_ms").unwrap_or_default() as u64,
            })
            .collect())
    }
}

async fn apply(pool: &SqlitePool, op: &Op) -> anyhow::Result<()> {
    match op {
        Op::PutDevice(d) => {
            sqlx::query(
                "INSERT INTO devices (id, name, platform, static_pub, paired_ms, last_seen_ms, revoked_ms,
                                      push_family, push_token, push_app, push_flags, push_keys, push_via, push_at_ms, push_turns,
                                      widget_push_token, widget_push_app, widget_push_flags, widget_push_via, widget_push_at_ms,
                                      mlkem_pub, v2_confirmed_ms, mldsa_pub, v3_confirmed_ms)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, platform = excluded.platform,
                 static_pub = excluded.static_pub, paired_ms = excluded.paired_ms,
                 last_seen_ms = excluded.last_seen_ms, revoked_ms = excluded.revoked_ms,
                 push_family = excluded.push_family, push_token = excluded.push_token,
                 push_app = excluded.push_app, push_flags = excluded.push_flags,
                 push_keys = excluded.push_keys, push_via = excluded.push_via,
                 push_at_ms = excluded.push_at_ms, push_turns = excluded.push_turns,
                 widget_push_token = excluded.widget_push_token, widget_push_app = excluded.widget_push_app,
                 widget_push_flags = excluded.widget_push_flags, widget_push_via = excluded.widget_push_via,
                 widget_push_at_ms = excluded.widget_push_at_ms,
                 mlkem_pub = excluded.mlkem_pub, v2_confirmed_ms = excluded.v2_confirmed_ms,
                 mldsa_pub = excluded.mldsa_pub, v3_confirmed_ms = excluded.v3_confirmed_ms",
            )
            .bind(&d.id)
            .bind(&d.name)
            .bind(&d.platform)
            .bind(b64(&d.key))
            .bind(d.paired_at_ms as i64)
            .bind(d.last_seen_ms as i64)
            .bind(d.revoked_ms.map(|v| v as i64))
            .bind(d.push.as_ref().map(|p| i64::from(p.family)))
            .bind(d.push.as_ref().map(|p| p.token.as_str()))
            .bind(d.push.as_ref().map(|p| p.app.as_str()))
            .bind(d.push.as_ref().map(|p| i64::from(p.flags)))
            .bind(d.push.as_ref().and_then(|p| p.keys.as_deref()))
            .bind(d.push.as_ref().map(|p| p.via.as_str()))
            .bind(d.push.as_ref().map(|p| p.at_ms as i64))
            .bind(i64::from(d.push.as_ref().is_none_or(|p| p.turns)))
            .bind(d.widget_push.as_ref().map(|w| w.token.as_str()))
            .bind(d.widget_push.as_ref().map(|w| w.app.as_str()))
            .bind(d.widget_push.as_ref().map(|w| i64::from(w.flags)))
            .bind(d.widget_push.as_ref().map(|w| w.via.as_str()))
            .bind(d.widget_push.as_ref().map(|w| w.at_ms as i64))
            .bind(d.mlkem_pub.as_deref())
            .bind(d.v2_confirmed_ms.map(|v| v as i64))
            .bind(d.mldsa_pub.as_deref())
            .bind(d.v3_confirmed_ms.map(|v| v as i64))
            .execute(pool)
            .await?;
        }
        Op::ConfirmV2 { id, at_ms } => {
            sqlx::query(
                "UPDATE devices SET v2_confirmed_ms = ? WHERE id = ? AND v2_confirmed_ms IS NULL",
            )
            .bind(*at_ms as i64)
            .bind(id)
            .execute(pool)
            .await?;
        }
        Op::ConfirmV3 {
            id,
            mldsa_pub,
            at_ms,
        } => {
            sqlx::query(
                "UPDATE devices
                 SET mldsa_pub = COALESCE(mldsa_pub, ?),
                     v2_confirmed_ms = COALESCE(v2_confirmed_ms, ?),
                     v3_confirmed_ms = COALESCE(v3_confirmed_ms, ?)
                 WHERE id = ?",
            )
            .bind(mldsa_pub.as_deref())
            .bind(*at_ms as i64)
            .bind(*at_ms as i64)
            .bind(id)
            .execute(pool)
            .await?;
        }
        Op::Revoke { id, at_ms } => {
            sqlx::query(
                "UPDATE devices SET revoked_ms = ?, push_family = NULL, push_token = NULL,
                 push_app = NULL, push_flags = NULL, push_keys = NULL, push_via = NULL,
                 push_at_ms = NULL, push_turns = 1,
                 widget_push_token = NULL, widget_push_app = NULL, widget_push_flags = NULL,
                 widget_push_via = NULL, widget_push_at_ms = NULL WHERE id = ?",
            )
            .bind(*at_ms as i64)
            .bind(id)
            .execute(pool)
            .await?;
        }
        Op::Rename { id, name } => {
            sqlx::query("UPDATE devices SET name = ? WHERE id = ?")
                .bind(name)
                .bind(id)
                .execute(pool)
                .await?;
        }
        Op::TouchLastSeen { id, at_ms } => {
            sqlx::query("UPDATE devices SET last_seen_ms = ? WHERE id = ?")
                .bind(*at_ms as i64)
                .bind(id)
                .execute(pool)
                .await?;
        }
        Op::SetPush { id, push } => match push {
            Some(p) => {
                sqlx::query(
                    "UPDATE devices SET push_family = ?, push_token = ?, push_app = ?,
                     push_flags = ?, push_keys = ?, push_via = ?, push_at_ms = ?, push_turns = ? WHERE id = ?",
                )
                .bind(i64::from(p.family))
                .bind(&p.token)
                .bind(&p.app)
                .bind(i64::from(p.flags))
                .bind(&p.keys)
                .bind(&p.via)
                .bind(p.at_ms as i64)
                .bind(i64::from(p.turns))
                .bind(id)
                .execute(pool)
                .await?;
            }
            None => {
                sqlx::query(
                    "UPDATE devices SET push_family = NULL, push_token = NULL, push_app = NULL,
                     push_flags = NULL, push_keys = NULL, push_via = NULL, push_at_ms = NULL,
                     push_turns = 1 WHERE id = ?",
                )
                .bind(id)
                .execute(pool)
                .await?;
            }
        },
        Op::SetWidgetPush { id, widget_push } => match widget_push {
            Some(w) => {
                sqlx::query(
                    "UPDATE devices SET widget_push_token = ?, widget_push_app = ?,
                     widget_push_flags = ?, widget_push_via = ?, widget_push_at_ms = ? WHERE id = ?",
                )
                .bind(&w.token)
                .bind(&w.app)
                .bind(i64::from(w.flags))
                .bind(&w.via)
                .bind(w.at_ms as i64)
                .bind(id)
                .execute(pool)
                .await?;
            }
            None => {
                sqlx::query(
                    "UPDATE devices SET widget_push_token = NULL, widget_push_app = NULL,
                     widget_push_flags = NULL, widget_push_via = NULL, widget_push_at_ms = NULL WHERE id = ?",
                )
                .bind(id)
                .execute(pool)
                .await?;
            }
        },
        Op::PutPending(p) => {
            sqlx::query(
                "INSERT INTO pending (id, psk_sealed, name, created_ms, expires_ms) VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET psk_sealed = excluded.psk_sealed, name = excluded.name,
                 created_ms = excluded.created_ms, expires_ms = excluded.expires_ms",
            )
            .bind(&p.id)
            .bind(b64(&p.psk_sealed))
            .bind(&p.name)
            .bind(p.created_ms as i64)
            .bind(p.expires_ms as i64)
            .execute(pool)
            .await?;
        }
        Op::DeletePending(id) => {
            sqlx::query("DELETE FROM pending WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await?;
        }
        Op::DeleteDevice(id) => {
            sqlx::query("DELETE FROM devices WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await?;
        }
        Op::Purge { now_ms } => {
            sqlx::query("DELETE FROM pending WHERE expires_ms <= ?")
                .bind(*now_ms as i64)
                .execute(pool)
                .await?;
            let cutoff = now_ms.saturating_sub(crate::devices::REVOKED_TTL_MS);
            sqlx::query("DELETE FROM devices WHERE revoked_ms IS NOT NULL AND revoked_ms <= ?")
                .bind(cutoff as i64)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::device_id;

    /// Both tables satisfy `replica::attach`; a device round-trips with its
    /// key; revoke keeps the row; pending rows delete.
    #[tokio::test]
    async fn tables_attach_and_rows_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join(DB)).await.unwrap();
        let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        engine.attach(store.pool(), TABLES).await.unwrap();

        let key = [9u8; 32];
        let row = Row {
            id: device_id(&key),
            key,
            name: "iPhone".into(),
            platform: "ios".into(),
            paired_at_ms: 10,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub: None,
            v2_confirmed_ms: None,
            mldsa_pub: None,
            v3_confirmed_ms: None,
        };
        store
            .apply(&Op::PutDevice(Box::new(row.clone())))
            .await
            .unwrap();
        assert_eq!(store.devices().await.unwrap(), std::slice::from_ref(&row));
        store
            .apply(&Op::Rename {
                id: row.id.clone(),
                name: "Phone".into(),
            })
            .await
            .unwrap();
        store
            .apply(&Op::TouchLastSeen {
                id: row.id.clone(),
                at_ms: 20,
            })
            .await
            .unwrap();
        store
            .apply(&Op::Revoke {
                id: row.id.clone(),
                at_ms: 30,
            })
            .await
            .unwrap();
        let got = store.devices().await.unwrap();
        assert_eq!(
            (got[0].name.as_str(), got[0].last_seen_ms, got[0].revoked_ms),
            ("Phone", 20, Some(30))
        );

        let p = PendingRow {
            id: "p1".into(),
            psk_sealed: vec![1, 2, 3],
            name: "Mac".into(),
            created_ms: 1,
            expires_ms: 2,
        };
        store.apply(&Op::PutPending(p.clone())).await.unwrap();
        assert_eq!(store.pending().await.unwrap(), std::slice::from_ref(&p));
        store.apply(&Op::DeletePending(p.id.clone())).await.unwrap();
        assert!(store.pending().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn set_push_round_trips_and_revoke_clears_push_columns() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join(DB)).await.unwrap();
        let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        engine.attach(store.pool(), TABLES).await.unwrap();

        let key = [0x11u8; 32];
        let row = Row {
            id: device_id(&key),
            key,
            name: "Phone".into(),
            platform: "ios".into(),
            paired_at_ms: 10,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub: None,
            v2_confirmed_ms: None,
            mldsa_pub: None,
            v3_confirmed_ms: None,
        };
        store
            .apply(&Op::PutDevice(Box::new(row.clone())))
            .await
            .unwrap();

        let reg = PushReg {
            family: 1,
            token: "ab".repeat(32),
            app: "io.theuth.ios".into(),
            flags: 1,
            keys: None,
            via: "mesh-1".into(),
            at_ms: 42,
            turns: false,
        };
        store
            .apply(&Op::SetPush {
                id: row.id.clone(),
                push: Some(reg.clone()),
            })
            .await
            .unwrap();
        let got = store.devices().await.unwrap();
        assert_eq!(got[0].push, Some(reg));
        assert!(got[0].info().push);
        assert!(got[0].device(false).push);

        // Revoke clears all push_* columns to NULL and resets push_turns to 1.
        store
            .apply(&Op::Revoke {
                id: row.id.clone(),
                at_ms: 100,
            })
            .await
            .unwrap();
        let got = store.devices().await.unwrap();
        assert_eq!(got[0].revoked_ms, Some(100));
        assert_eq!(got[0].push, None);
        assert!(!got[0].info().push);

        // Clearing via SetPush { push: None } also clears push columns and resets push_turns to 1.
        let reg2 = PushReg {
            family: 2,
            token: "fcm-fid-xyz".into(),
            app: "io.theuth.android".into(),
            flags: 0,
            keys: None,
            via: "eng-1".into(),
            at_ms: 200,
            turns: true,
        };
        store
            .apply(&Op::PutDevice(Box::new(Row {
                revoked_ms: None,
                push: Some(reg2.clone()),
                ..row.clone()
            })))
            .await
            .unwrap();
        assert_eq!(store.devices().await.unwrap()[0].push, Some(reg2));
        store
            .apply(&Op::SetPush {
                id: row.id.clone(),
                push: None,
            })
            .await
            .unwrap();
        assert_eq!(store.devices().await.unwrap()[0].push, None);
    }

    #[tokio::test]
    async fn migration_0003_upgrades_0002_db_with_default_turns_1_and_loads_on_startup() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(DB);

        // Build a pre-0003 database by running only migrations 0001 and 0002.
        let opts = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::migrate!("./migrations")
            .run_to(2, &pool)
            .await
            .unwrap();

        let key_pushed = [0x21u8; 32];
        let id_pushed = device_id(&key_pushed);
        let key_plain = [0x22u8; 32];
        let id_plain = device_id(&key_plain);
        sqlx::query(
            "INSERT INTO devices (id, name, platform, static_pub, paired_ms, last_seen_ms, revoked_ms,
                                  push_family, push_token, push_app, push_flags, push_keys, push_via, push_at_ms)
             VALUES (?, 'iPhone', 'ios', ?, 10, 0, NULL, 1, ?, 'io.theuth.ios', 0, NULL, 'mesh-1', 55)",
        )
        .bind(&id_pushed)
        .bind(b64(&key_pushed))
        .bind("ef".repeat(32))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO devices (id, name, platform, static_pub, paired_ms, last_seen_ms, revoked_ms)
             VALUES (?, 'iPad', 'ios', ?, 20, 0, NULL)",
        )
        .bind(&id_plain)
        .bind(b64(&key_plain))
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        // Open with Store::open — runs 0003_device_push_turns.sql and loads rows.
        let store = Store::open(&db_path).await.unwrap();
        let raw_turns: Vec<(String, i64)> =
            sqlx::query_as("SELECT id, push_turns FROM devices ORDER BY paired_ms")
                .fetch_all(store.pool())
                .await
                .unwrap();
        assert_eq!(
            raw_turns,
            vec![(id_pushed.clone(), 1), (id_plain.clone(), 1)]
        );

        // Startup Devices::open loads push_turns = true for the upgraded row.
        let devices = crate::devices::Devices::open(store.clone()).await;
        let pushed_row = devices.by_id(&id_pushed).expect("upgraded pushed device");
        assert!(
            pushed_row.push.as_ref().expect("push reg present").turns,
            "0003 migration defaults existing rows to push_turns = 1 (true)"
        );
        assert!(
            devices
                .by_id(&id_plain)
                .expect("plain device")
                .push
                .is_none()
        );

        // Persisting turns = false survives a fresh Store::open + Devices::open startup load.
        let mut flipped = pushed_row.push.clone().unwrap();
        flipped.turns = false;
        store
            .apply(&Op::SetPush {
                id: id_pushed.clone(),
                push: Some(flipped),
            })
            .await
            .unwrap();
        let reloaded_store = Store::open(&db_path).await.unwrap();
        let reloaded_devices = crate::devices::Devices::open(reloaded_store).await;
        assert!(
            !reloaded_devices
                .by_id(&id_pushed)
                .unwrap()
                .push
                .as_ref()
                .unwrap()
                .turns,
            "push_turns = 0 persisted and loaded on startup"
        );
    }

    #[tokio::test]
    async fn set_widget_push_round_trips_and_revoke_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join(DB)).await.unwrap();
        let key = [0x42u8; 32];
        let row = Row {
            id: device_id(&key),
            key,
            name: "Sky iPhone".into(),
            platform: "ios".into(),
            paired_at_ms: 10,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub: None,
            v2_confirmed_ms: None,
            mldsa_pub: None,
            v3_confirmed_ms: None,
        };
        store
            .apply(&Op::PutDevice(Box::new(row.clone())))
            .await
            .unwrap();

        let wreg = WidgetPushReg {
            token: "ab".repeat(64),
            app: "io.theuth.ios".into(),
            flags: 1,
            via: "mesh-1".into(),
            at_ms: 99,
        };
        store
            .apply(&Op::SetWidgetPush {
                id: row.id.clone(),
                widget_push: Some(wreg.clone()),
            })
            .await
            .unwrap();
        let got = store.devices().await.unwrap();
        assert_eq!(got[0].widget_push, Some(wreg));
        assert!(got[0].widget_push.as_ref().unwrap().sandbox());

        // Revoking device clears widget_push columns as well as alert push columns.
        store
            .apply(&Op::Revoke {
                id: row.id.clone(),
                at_ms: 200,
            })
            .await
            .unwrap();
        let got = store.devices().await.unwrap();
        assert_eq!(got[0].widget_push, None);
    }
}
