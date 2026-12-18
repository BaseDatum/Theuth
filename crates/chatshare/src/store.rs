//! `chatshare.sqlite` (251 §1): `chat_shares` and the `chat_share_guests` audit. Local, never
//! replicated. The token and key are stored as hashes only.

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::Row as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};

use crate::model::{ChatShareCreatedBy, ChatShareEndedBy, ChatShareMode};

/// One `chat_shares` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// UUIDv7.
    pub id: String,
    /// `SessionId` as text.
    pub session: String,
    /// `sha256(token)`.
    pub token_hash: Vec<u8>,
    /// Observe or interact.
    pub mode: ChatShareMode,
    /// Guest-turn ceiling; `None` iff observe.
    pub ceiling: Option<tools::Risk>,
    /// argon2id PHC of the key; `None` = key off.
    pub key_phc: Option<String>,
    /// The owner's note.
    pub label: Option<String>,
    /// Unix ms.
    pub created_ms: u64,
    /// Unix ms.
    pub expires_ms: u64,
    /// Unix ms, once ended.
    pub ended_ms: Option<u64>,
    /// Why it ended.
    pub ended_by: Option<ChatShareEndedBy>,
    /// App or agent.
    pub created_by: ChatShareCreatedBy,
    /// Tool call id when an agent created it.
    pub call_id: Option<String>,
    /// The consent's approval id.
    pub approval_id: String,
    /// Global wrong-key count.
    pub bad_tries: u32,
    /// Set when `bad_tries` hit the global cap.
    pub locked_ms: Option<u64>,
}

fn risk_str(r: tools::Risk) -> &'static str {
    r.as_str()
}

fn risk_parse(s: &str) -> Option<tools::Risk> {
    match s {
        "read_only" => Some(tools::Risk::ReadOnly),
        "mutating" => Some(tools::Risk::Mutating),
        "destructive" => Some(tools::Risk::Destructive),
        _ => None,
    }
}

fn ms(v: Option<i64>) -> Option<u64> {
    v.map(|v| v.max(0) as u64)
}

impl Row {
    fn from_sql(r: &SqliteRow) -> anyhow::Result<Self> {
        let mode: String = r.try_get("mode")?;
        let created_by: String = r.try_get("created_by")?;
        let ceiling: Option<String> = r.try_get("ceiling")?;
        let ended_by: Option<String> = r.try_get("ended_by")?;
        Ok(Self {
            id: r.try_get("id")?,
            session: r.try_get("session")?,
            token_hash: r.try_get("token_hash")?,
            mode: ChatShareMode::parse(&mode).context("chat_shares.mode")?,
            ceiling: ceiling.as_deref().and_then(risk_parse),
            key_phc: r.try_get("key_phc")?,
            label: r.try_get("label")?,
            created_ms: r.try_get::<i64, _>("created_ms")?.max(0) as u64,
            expires_ms: r.try_get::<i64, _>("expires_ms")?.max(0) as u64,
            ended_ms: ms(r.try_get("ended_ms")?),
            ended_by: ended_by.as_deref().and_then(ChatShareEndedBy::parse),
            created_by: ChatShareCreatedBy::parse(&created_by).context("chat_shares.created_by")?,
            call_id: r.try_get("call_id")?,
            approval_id: r.try_get("approval_id")?,
            bad_tries: r.try_get::<i64, _>("bad_tries")?.max(0) as u32,
            locked_ms: ms(r.try_get("locked_ms")?),
        })
    }

    /// Open to guests at `now`: not ended, not expired, not locked.
    pub fn is_live(&self, now_ms: u64) -> bool {
        self.ended_ms.is_none() && self.locked_ms.is_none() && now_ms < self.expires_ms
    }
}

/// The plugin's store.
#[derive(Clone, Debug)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Open or create `path` and run the migrations.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .pragma("temp_store", "MEMORY")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        platform::startup::migrate::run("chatshare", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run chatshare migrations")?;
        Ok(Self { pool })
    }

    /// Insert a new share.
    pub async fn insert(&self, r: &Row) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO chat_shares (id, session, token_hash, mode, ceiling, key_phc, label, \
             created_ms, expires_ms, created_by, call_id, approval_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&r.id)
        .bind(&r.session)
        .bind(&r.token_hash)
        .bind(r.mode.as_str())
        .bind(r.ceiling.map(risk_str))
        .bind(&r.key_phc)
        .bind(&r.label)
        .bind(r.created_ms as i64)
        .bind(r.expires_ms as i64)
        .bind(r.created_by.as_str())
        .bind(&r.call_id)
        .bind(&r.approval_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// One share by id.
    pub async fn get(&self, id: &str) -> anyhow::Result<Option<Row>> {
        sqlx::query("SELECT * FROM chat_shares WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(Row::from_sql)
            .transpose()
    }

    /// One share by `sha256(token)`.
    pub async fn by_token_hash(&self, hash: &[u8]) -> anyhow::Result<Option<Row>> {
        sqlx::query("SELECT * FROM chat_shares WHERE token_hash = ?")
            .bind(hash)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(Row::from_sql)
            .transpose()
    }

    /// Shares of `session` (all when `None`), newest first; ended ones only with `include_ended`.
    pub async fn list(
        &self,
        session: Option<&str>,
        include_ended: bool,
    ) -> anyhow::Result<Vec<Row>> {
        let rows = sqlx::query(
            "SELECT * FROM chat_shares WHERE (?1 IS NULL OR session = ?1) \
             AND (?2 OR ended_ms IS NULL) ORDER BY created_ms DESC, id DESC",
        )
        .bind(session)
        .bind(include_ended)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(Row::from_sql).collect()
    }

    /// End a share once; `false` when it had already ended.
    pub async fn end(&self, id: &str, by: ChatShareEndedBy, now_ms: u64) -> anyhow::Result<bool> {
        let done = sqlx::query(
            "UPDATE chat_shares SET ended_ms = ?, ended_by = ? WHERE id = ? AND ended_ms IS NULL",
        )
        .bind(now_ms as i64)
        .bind(by.as_str())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// One more global wrong-key try; sets `locked_ms` when the count reaches `cap`. Answers
    /// the new count and whether this call locked it.
    pub async fn bad_try(&self, id: &str, cap: u32, now_ms: u64) -> anyhow::Result<(u32, bool)> {
        let row = sqlx::query(
            "UPDATE chat_shares SET bad_tries = bad_tries + 1, \
             locked_ms = CASE WHEN locked_ms IS NULL AND bad_tries + 1 >= ?2 THEN ?3 ELSE locked_ms END \
             WHERE id = ?1 RETURNING bad_tries, locked_ms",
        )
        .bind(id)
        .bind(cap as i64)
        .bind(now_ms as i64)
        .fetch_one(&self.pool)
        .await?;
        let tries = row.try_get::<i64, _>("bad_tries")?.max(0) as u32;
        let locked: Option<i64> = row.try_get("locked_ms")?;
        Ok((tries, locked == Some(now_ms as i64) && tries == cap))
    }

    /// New key (or none); clears the lock and the global count.
    pub async fn set_key(&self, id: &str, key_phc: Option<&str>) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE chat_shares SET key_phc = ?, bad_tries = 0, locked_ms = NULL \
             WHERE id = ? AND ended_ms IS NULL",
        )
        .bind(key_phc)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The earliest expiry among live shares.
    pub async fn next_expiry(&self) -> anyhow::Result<Option<u64>> {
        let v: Option<i64> =
            sqlx::query_scalar("SELECT MIN(expires_ms) FROM chat_shares WHERE ended_ms IS NULL")
                .fetch_one(&self.pool)
                .await?;
        Ok(ms(v))
    }

    /// Live shares whose expiry is at or before `now`.
    pub async fn due(&self, now_ms: u64) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM chat_shares WHERE ended_ms IS NULL AND expires_ms <= ?",
        )
        .bind(now_ms as i64)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Record (or refresh) a guest's join for the owner's audit.
    pub async fn guest_seen(
        &self,
        share: &str,
        guest: &str,
        name: &str,
        ip_bucket: &str,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO chat_share_guests (share, guest, name, ip_bucket, first_ms, last_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
             ON CONFLICT(share, guest) DO UPDATE SET name = ?3, last_ms = ?5",
        )
        .bind(share)
        .bind(guest)
        .bind(name)
        .bind(ip_bucket)
        .bind(now_ms as i64)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// One more message sent by a guest.
    pub async fn guest_sent(&self, share: &str, guest: &str, now_ms: u64) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE chat_share_guests SET sent = sent + 1, last_ms = ? WHERE share = ? AND guest = ?",
        )
        .bind(now_ms as i64)
        .bind(share)
        .bind(guest)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, expires_ms: u64) -> Row {
        Row {
            id: id.into(),
            session: "s1".into(),
            token_hash: id.as_bytes().to_vec(),
            mode: ChatShareMode::Interact,
            ceiling: Some(tools::Risk::ReadOnly),
            key_phc: Some("$argon2id$x".into()),
            label: None,
            created_ms: 1,
            expires_ms,
            ended_ms: None,
            ended_by: None,
            created_by: ChatShareCreatedBy::Ui,
            call_id: None,
            approval_id: "a".into(),
            bad_tries: 0,
            locked_ms: None,
        }
    }

    #[tokio::test]
    async fn roundtrip_end_once_lock_and_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("c.sqlite")).await.unwrap();
        s.insert(&row("a", 100)).await.unwrap();
        s.insert(&row("b", 50)).await.unwrap();
        assert_eq!(s.get("a").await.unwrap().unwrap(), row("a", 100));
        assert_eq!(s.by_token_hash(b"b").await.unwrap().unwrap().id, "b");
        assert_eq!(s.next_expiry().await.unwrap(), Some(50));
        assert_eq!(s.due(60).await.unwrap(), vec!["b".to_string()]);

        assert!(s.end("b", ChatShareEndedBy::Expiry, 60).await.unwrap());
        assert!(
            !s.end("b", ChatShareEndedBy::User, 61).await.unwrap(),
            "ended once"
        );
        let b = s.get("b").await.unwrap().unwrap();
        assert_eq!(
            (b.ended_ms, b.ended_by),
            (Some(60), Some(ChatShareEndedBy::Expiry))
        );
        assert_eq!(s.list(Some("s1"), false).await.unwrap().len(), 1);
        assert_eq!(s.list(None, true).await.unwrap().len(), 2);

        assert_eq!(s.bad_try("a", 2, 5).await.unwrap(), (1, false));
        assert_eq!(s.bad_try("a", 2, 6).await.unwrap(), (2, true));
        assert_eq!(
            s.bad_try("a", 2, 7).await.unwrap(),
            (3, false),
            "locks once"
        );
        assert!(!s.get("a").await.unwrap().unwrap().is_live(10));
        s.set_key("a", None).await.unwrap();
        let a = s.get("a").await.unwrap().unwrap();
        assert_eq!(
            (a.bad_tries, a.locked_ms, a.key_phc.clone()),
            (0, None, None)
        );
        assert!(a.is_live(10));
    }
}
