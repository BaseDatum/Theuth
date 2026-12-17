//! T-25 (contact drops): the `contact_mail` table. A contact's post to this machine's
//! built-in `~inbox` is one row; its files are `contact_files` `in` rows whose exchange is
//! [`mail_exchange`]`(id)`, downloaded by the 199 file service once the mail is open (a
//! held mail fetches nothing). Node-local; the Attention Inbox lists the open rows.

use sqlx::FromRow;

use super::Store;
use super::contact_files::FileRow;

/// How long a mail and its received files are kept after arrival (its own retention: an
/// item-only inbox has no chat whose deletion would take them).
pub const MAIL_KEEP_MS: i64 = 30 * 24 * 3600 * 1000;

/// The `contact_files.exchange` of mail `id`'s files.
pub fn mail_exchange(id: &str) -> String {
    format!("mail:{id}")
}

/// `true` for a mail's files ([`mail_exchange`]).
pub fn is_mail_exchange(exchange: &str) -> bool {
    exchange.starts_with("mail:")
}

/// One `contact_mail` row as stored.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Eq, FromRow)]
pub struct MailRow {
    pub id: String,
    pub contact_id: String,
    pub alias: String,
    pub machine: String,
    pub message_id: String,
    pub text: String,
    /// JSON array of the file reference parts as received.
    pub parts: String,
    /// `held` (first contact, waits for the owner) · `open` (in the Inbox) · `done`
    /// (dismissed) · `refused` (the owner blocked the contact).
    pub state: String,
    pub created_ms: i64,
}

const COLS: &str =
    "id, contact_id, alias, machine, message_id, text, parts, state, created_ms";

impl Store {
    /// Insert `row` once per `(contact_id, message_id)`: the stored row and whether this
    /// call inserted it (a retry answers from the first).
    pub async fn mail_insert(&self, row: &MailRow) -> anyhow::Result<(MailRow, bool)> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query(
            "INSERT OR IGNORE INTO contact_mail \
             (id, contact_id, alias, machine, message_id, text, parts, state, created_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.id)
        .bind(&row.contact_id)
        .bind(&row.alias)
        .bind(&row.machine)
        .bind(&row.message_id)
        .bind(&row.text)
        .bind(&row.parts)
        .bind(&row.state)
        .bind(row.created_ms)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let stored: MailRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM contact_mail WHERE contact_id = ? AND message_id = ?"
        )))
        .bind(&row.contact_id)
        .bind(&row.message_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((stored, n == 1))
    }

    /// Mail `id`.
    pub async fn mail(&self, id: &str) -> anyhow::Result<Option<MailRow>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM contact_mail WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.read)
        .await?)
    }

    /// Every mail in `state`, oldest first.
    pub async fn mail_in(&self, state: &str) -> anyhow::Result<Vec<MailRow>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM contact_mail WHERE state = ? ORDER BY created_ms, id"
        )))
        .bind(state)
        .fetch_all(&self.read)
        .await?)
    }

    /// Move mail `id` from `from` to `to`; `false` when it was not in `from`.
    pub async fn mail_to(&self, id: &str, from: &str, to: &str) -> anyhow::Result<bool> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query("UPDATE contact_mail SET state = ? WHERE id = ? AND state = ?")
            .bind(to)
            .bind(id)
            .bind(from)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(n == 1)
    }

    /// Retention: every mail that arrived before `before_ms` goes, with its file rows; the
    /// rows are returned so the caller removes their saved files and partials.
    pub async fn mail_expire(&self, before_ms: i64) -> anyhow::Result<Vec<FileRow>> {
        // A read first: the file service runs this every pass, and nothing is due mostly.
        let due: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM contact_mail WHERE created_ms < ?)")
                .bind(before_ms)
                .fetch_one(&self.read)
                .await?;
        if !due {
            return Ok(Vec::new());
        }
        let mut tx = self.begin_write().await?;
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM contact_mail WHERE created_ms < ?")
                .bind(before_ms)
                .fetch_all(&mut *tx)
                .await?;
        let mut files = Vec::new();
        for id in &ids {
            let ex = mail_exchange(id);
            let rows: Vec<FileRow> = sqlx::query_as(
                "SELECT id, direction, session, exchange, seq, contact_id, name, media_type, \
                 size, blake3, source, clone, dev, inode, path, done, state, error, notice, \
                 notice_state, created_ms, deadline_ms FROM contact_files WHERE exchange = ?",
            )
            .bind(&ex)
            .fetch_all(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM contact_files WHERE exchange = ?")
                .bind(&ex)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM contact_mail WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            files.extend(rows);
        }
        tx.commit().await?;
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, message: &str, at: i64) -> MailRow {
        MailRow {
            id: id.into(),
            contact_id: "c1".into(),
            alias: "maya".into(),
            message_id: message.into(),
            text: "hello".into(),
            parts: "[]".into(),
            state: "held".into(),
            created_ms: at,
            ..MailRow::default()
        }
    }

    /// A retry of the same message answers from the first row; a held mail opens once;
    /// retention takes the old mail with its file rows and keeps the young one.
    #[tokio::test]
    async fn a_retry_is_one_mail_and_retention_takes_its_files() {
        let d = crate::test_dir("mail");
        let store = Store::open(&d.path().join("s.sqlite"), None).await.unwrap();
        let (first, new) = store.mail_insert(&row("a", "m1", 10)).await.unwrap();
        assert!(new);
        let (again, new) = store.mail_insert(&row("b", "m1", 11)).await.unwrap();
        assert!(!new);
        assert_eq!(again, first);
        assert!(store.mail_to("a", "held", "open").await.unwrap());
        assert!(!store.mail_to("a", "held", "open").await.unwrap());
        store.mail_insert(&row("c", "m2", 1_000)).await.unwrap();
        store
            .insert_contact_files(&[FileRow {
                id: "f".into(),
                direction: "in".into(),
                exchange: mail_exchange("a"),
                contact_id: "c1".into(),
                name: "x.pdf".into(),
                media_type: "application/pdf".into(),
                source: "iroh://ab/a2a/files/0".into(),
                state: "queued".into(),
                ..FileRow::default()
            }])
            .await
            .unwrap();
        let gone = store.mail_expire(500).await.unwrap();
        assert_eq!(gone.len(), 1);
        assert!(store.mail("a").await.unwrap().is_none());
        assert!(store.contact_file("f").await.unwrap().is_none());
        assert_eq!(store.mail_in("held").await.unwrap().len(), 1);
    }
}
