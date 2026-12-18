//! Owner-wide synced UI settings (`ui_settings`, migration 0097).
//!
//! Each setting occupies one row under a fixed key (e.g. [`TIMEZONES_KEY`] = `"ui.timezones"`),
//! never keyed by anything an individual engine creates itself. The table rides the stage-1
//! record replica ([`Store::replicate_records`]) with per-column LWW, so an update on one engine
//! replicates cleanly to every peer without touching `SESSIONS_WIRE_SCHEMA`.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use chrono_tz::Tz;

use super::Store;

/// Replicated record table attached by [`Store::replicate_records`].
pub const UI_SETTINGS_TABLES: [&str; 1] = ["ui_settings"];

/// Fixed row key for the user's preferred IANA time zones.
pub const TIMEZONES_KEY: &str = "ui.timezones";

/// Fixed row key for `oauth_in_tile`: harness-started OAuth sign-ins open in theuth's browser tile
/// instead of the system browser. Lives in the `ui.browser.*` group with the other browser-handling
/// settings; a missing row is `false`.
pub const OAUTH_IN_TILE_KEY: &str = "ui.browser.oauth_in_tile";

/// Fixed row key for "open clicked links in theuth's web tile" (JSON `true`/`false`; unset is
/// [`DEFAULT_OPEN_LINKS_IN_TILE`]).
pub const OPEN_LINKS_IN_TILE_KEY: &str = "ui.open_links_in_tile";

/// Default for [`OPEN_LINKS_IN_TILE_KEY`]: clicked links open in the system browser.
pub const DEFAULT_OPEN_LINKS_IN_TILE: bool = false;

/// Fixed row key for design 246 Q1 opt-in "strict offline" mode for MCP Apps:
/// when `true`, declared `_meta.ui.csp` external domains are stripped so views run with zero egress.
pub const MCP_APPS_STRICT_OFFLINE_KEY: &str = "ui.mcp_apps_strict_offline";

/// Default for [`MCP_APPS_STRICT_OFFLINE_KEY`]: honor declared valid CSP domains for connected servers.
pub const DEFAULT_MCP_APPS_STRICT_OFFLINE: bool = false;

/// Maximum number of preferred time zones stored in [`TIMEZONES_KEY`].
pub const MAX_TIMEZONES: usize = 6;

/// Default time zone returned when [`TIMEZONES_KEY`] is unset or all entries are invalid.
pub const DEFAULT_TIMEZONE: &str = "UTC";

/// Default preferred time zone list (`["UTC"]`).
#[must_use]
pub fn default_timezones() -> Vec<String> {
    vec![DEFAULT_TIMEZONE.to_owned()]
}

/// Clean a candidate time zone list: drop names `chrono-tz` cannot parse, dedupe keeping the
/// first occurrence, and truncate to [`MAX_TIMEZONES`]. An empty or all-invalid list becomes
/// `["UTC"]`.
#[must_use]
pub fn clean_timezones(zones: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(zones.len().min(MAX_TIMEZONES));
    for raw in zones {
        let name = raw.trim();
        if name.parse::<Tz>().is_err() {
            continue;
        }
        if out.iter().any(|existing| existing == name) {
            continue;
        }
        out.push(name.to_owned());
        if out.len() >= MAX_TIMEZONES {
            break;
        }
    }
    if out.is_empty() {
        default_timezones()
    } else {
        out
    }
}

/// The last `oauth_in_tile` this process read or wrote: 0 none yet, 1 off, 2 on. What
/// [`Store::oauth_in_tile_within`] answers when the read pool does not answer in time.
static OAUTH_IN_TILE_SEEN: AtomicU8 = AtomicU8::new(0);

fn saw_oauth_in_tile(on: bool) {
    OAUTH_IN_TILE_SEEN.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

impl Store {
    /// Read the owner-wide `oauth_in_tile` (`ui.browser.oauth_in_tile`); `false` when unset or
    /// unreadable.
    pub async fn oauth_in_tile(&self) -> anyhow::Result<bool> {
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = ?")
                .bind(OAUTH_IN_TILE_KEY)
                .fetch_optional(&self.read)
                .await?;
        let on = raw
            .flatten()
            .and_then(|json| serde_json::from_str::<bool>(&json).ok())
            .unwrap_or(false);
        saw_oauth_in_tile(on);
        Ok(on)
    }

    /// [`Self::oauth_in_tile`] for a sign-in starting now: when the read pool does not answer
    /// within `wait` (every connection busy with a long read), the last value this process saw,
    /// else `false` (the system browser). A sign-in never waits on the pool.
    pub async fn oauth_in_tile_within(&self, wait: Duration) -> bool {
        match tokio::time::timeout(wait, self.oauth_in_tile()).await {
            Ok(Ok(on)) => on,
            Ok(Err(e)) => {
                tracing::warn!("oauth_in_tile: {e:#}; using the last value seen");
                OAUTH_IN_TILE_SEEN.load(Ordering::Relaxed) == 2
            }
            Err(_) => {
                tracing::warn!(
                    "oauth_in_tile: no read connection within {wait:?}; using the last value seen"
                );
                OAUTH_IN_TILE_SEEN.load(Ordering::Relaxed) == 2
            }
        }
    }

    /// Store the owner-wide `oauth_in_tile` (mesh-replicated), returning it.
    pub async fn set_oauth_in_tile(&self, on: bool) -> anyhow::Result<bool> {
        sqlx::query(
            "INSERT INTO ui_settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(OAUTH_IN_TILE_KEY)
        .bind(serde_json::to_string(&on)?)
        .execute(&self.write)
        .await?;
        saw_oauth_in_tile(on);
        Ok(on)
    }

    /// Read the owner-wide preferred time zones (`ui.timezones`), defaulting to `["UTC"]` when
    /// unset or unreadable.
    pub async fn timezones(&self) -> anyhow::Result<Vec<String>> {
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = ?")
                .bind(TIMEZONES_KEY)
                .fetch_optional(&self.read)
                .await?;
        let Some(Some(json)) = raw else {
            return Ok(default_timezones());
        };
        let Ok(parsed) = serde_json::from_str::<Vec<String>>(&json) else {
            return Ok(default_timezones());
        };
        Ok(clean_timezones(&parsed))
    }

    /// Clean and store the owner-wide preferred time zones (`ui.timezones`), returning the stored
    /// cleaned list.
    pub async fn set_timezones(&self, zones: &[String]) -> anyhow::Result<Vec<String>> {
        let cleaned = clean_timezones(zones);
        let json = serde_json::to_string(&cleaned)?;
        sqlx::query(
            "INSERT INTO ui_settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(TIMEZONES_KEY)
        .bind(&json)
        .execute(&self.write)
        .await?;
        Ok(cleaned)
    }
}

impl Store {
    /// Read the owner-wide "open links in theuth's browser tile" setting
    /// (`ui.open_links_in_tile`), `false` when unset or unreadable.
    pub async fn open_links_in_tile(&self) -> anyhow::Result<bool> {
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = ?")
                .bind(OPEN_LINKS_IN_TILE_KEY)
                .fetch_optional(&self.read)
                .await?;
        let Some(Some(json)) = raw else {
            return Ok(DEFAULT_OPEN_LINKS_IN_TILE);
        };
        Ok(serde_json::from_str::<bool>(&json).unwrap_or(DEFAULT_OPEN_LINKS_IN_TILE))
    }

    /// Store the owner-wide "open links in theuth's browser tile" setting
    /// (`ui.open_links_in_tile`); it replicates to every engine of the mesh.
    pub async fn set_open_links_in_tile(&self, on: bool) -> anyhow::Result<bool> {
        sqlx::query(
            "INSERT INTO ui_settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(OPEN_LINKS_IN_TILE_KEY)
        .bind(serde_json::to_string(&on)?)
        .execute(&self.write)
        .await?;
        Ok(on)
    }

    /// Read the owner-wide MCP Apps "strict offline" setting (`ui.mcp_apps_strict_offline`),
    /// `false` when unset or unreadable.
    pub async fn mcp_apps_strict_offline(&self) -> anyhow::Result<bool> {
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = ?")
                .bind(MCP_APPS_STRICT_OFFLINE_KEY)
                .fetch_optional(&self.read)
                .await?;
        let Some(Some(json)) = raw else {
            return Ok(DEFAULT_MCP_APPS_STRICT_OFFLINE);
        };
        Ok(serde_json::from_str::<bool>(&json).unwrap_or(DEFAULT_MCP_APPS_STRICT_OFFLINE))
    }

    /// Store the owner-wide MCP Apps "strict offline" setting (`ui.mcp_apps_strict_offline`);
    /// replicates to every engine of the mesh.
    pub async fn set_mcp_apps_strict_offline(&self, on: bool) -> anyhow::Result<bool> {
        sqlx::query(
            "INSERT INTO ui_settings (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(MCP_APPS_STRICT_OFFLINE_KEY)
        .bind(serde_json::to_string(&on)?)
        .execute(&self.write)
        .await?;
        Ok(on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn open_in(dir: &std::path::Path) -> Store {
        Store::open(&dir.join("sessions.sqlite"), None)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn timezones_setting_clean_default_and_reopen() {
        let dir = crate::test_dir("ui-tz-rt");
        let store = open_in(dir.path()).await;

        // Unset -> ["UTC"].
        assert_eq!(store.timezones().await.unwrap(), vec!["UTC"]);

        // Clean: drop bogus, dedupe keeping first, preserve order.
        let stored = store
            .set_timezones(&[
                "Asia/Tokyo".to_owned(),
                "Bogus/Zone".to_owned(),
                "Asia/Tokyo".to_owned(),
                "Europe/Kyiv".to_owned(),
            ])
            .await
            .unwrap();
        assert_eq!(stored, vec!["Asia/Tokyo", "Europe/Kyiv"]);
        assert_eq!(
            store.timezones().await.unwrap(),
            vec!["Asia/Tokyo", "Europe/Kyiv"]
        );

        // Survives store reopen.
        drop(store);
        let reopened = open_in(dir.path()).await;
        assert_eq!(
            reopened.timezones().await.unwrap(),
            vec!["Asia/Tokyo", "Europe/Kyiv"]
        );

        // All-invalid list stores ["UTC"].
        let fallback = reopened
            .set_timezones(&["Bogus/One".to_owned(), "Not/A/Zone".to_owned()])
            .await
            .unwrap();
        assert_eq!(fallback, vec!["UTC"]);
        assert_eq!(reopened.timezones().await.unwrap(), vec!["UTC"]);

        // Truncates to MAX_TIMEZONES (6), keeping first.
        let many: Vec<String> = [
            "UTC",
            "America/New_York",
            "Europe/London",
            "Europe/Kyiv",
            "Asia/Tokyo",
            "Asia/Kolkata",
            "Australia/Sydney",
            "Pacific/Auckland",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let capped = reopened.set_timezones(&many).await.unwrap();
        assert_eq!(capped.len(), MAX_TIMEZONES);
        assert_eq!(
            capped,
            vec![
                "UTC",
                "America/New_York",
                "Europe/London",
                "Europe/Kyiv",
                "Asia/Tokyo",
                "Asia/Kolkata",
            ]
        );
    }

    /// Two peers on the real record replica: `ui.timezones` set on A is read on B, and a later
    /// update on A overwrites B under the fixed `"ui.timezones"` row key.
    #[tokio::test]
    async fn timezones_setting_replicates_across_two_peers() {
        let open_peer = |name: &'static str| async move {
            let dir = crate::test_dir(name);
            let store = open_in(dir.path()).await;
            let engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
                .await
                .unwrap();
            let handle = engine
                .attach(&store.write, &UI_SETTINGS_TABLES)
                .await
                .unwrap();
            (store, engine, handle, dir)
        };

        let (a, ea, ha, _da) = open_peer("ui-tz-rep-a").await;
        let (b, eb, _hb, _db) = open_peer("ui-tz-rep-b").await;
        let mut a_feed = ea.subscribe();
        let drain = |feed: &mut tokio::sync::broadcast::Receiver<replica::ChangeBatch>| {
            let mut out = Vec::new();
            while let Ok(batch) = feed.try_recv() {
                out.push(batch);
            }
            out
        };

        assert_eq!(b.timezones().await.unwrap(), vec!["UTC"]);

        a.set_timezones(&["America/New_York".to_owned(), "Asia/Tokyo".to_owned()])
            .await
            .unwrap();
        ha.flush().await.unwrap();
        for batch in drain(&mut a_feed) {
            eb.apply(&batch).await.unwrap();
        }
        assert_eq!(
            b.timezones().await.unwrap(),
            vec!["America/New_York", "Asia/Tokyo"]
        );

        a.set_timezones(&["Europe/Kyiv".to_owned()]).await.unwrap();
        ha.flush().await.unwrap();
        for batch in drain(&mut a_feed) {
            eb.apply(&batch).await.unwrap();
        }
        assert_eq!(b.timezones().await.unwrap(), vec!["Europe/Kyiv"]);
    }

    /// `ui.open_links_in_tile` is `false` until set, then survives a reopen.
    #[tokio::test]
    async fn open_links_in_tile_defaults_false_and_persists() {
        let dir = crate::test_dir("ui-links-default");
        let store = open_in(dir.path()).await;
        assert!(!store.open_links_in_tile().await.unwrap());

        assert!(store.set_open_links_in_tile(true).await.unwrap());
        assert!(store.open_links_in_tile().await.unwrap());

        drop(store);
        let reopened = open_in(dir.path()).await;
        assert!(reopened.open_links_in_tile().await.unwrap());
        reopened.set_open_links_in_tile(false).await.unwrap();
        assert!(!reopened.open_links_in_tile().await.unwrap());
    }

    /// Two peers on the real record replica: `ui.open_links_in_tile` set on A reads `true` on B,
    /// while B still reads the `false` default before the batch is applied.
    #[tokio::test]
    async fn open_links_in_tile_replicates_across_two_peers() {
        let open_peer = |name: &'static str| async move {
            let dir = crate::test_dir(name);
            let store = open_in(dir.path()).await;
            let engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
                .await
                .unwrap();
            let handle = engine
                .attach(&store.write, &UI_SETTINGS_TABLES)
                .await
                .unwrap();
            (store, engine, handle, dir)
        };

        let (a, ea, ha, _da) = open_peer("ui-links-rep-a").await;
        let (b, eb, _hb, _db) = open_peer("ui-links-rep-b").await;
        let mut a_feed = ea.subscribe();

        assert!(!b.open_links_in_tile().await.unwrap());

        a.set_open_links_in_tile(true).await.unwrap();
        ha.flush().await.unwrap();
        while let Ok(batch) = a_feed.try_recv() {
            eb.apply(&batch).await.unwrap();
        }
        assert!(b.open_links_in_tile().await.unwrap());

        a.set_open_links_in_tile(false).await.unwrap();
        ha.flush().await.unwrap();
        while let Ok(batch) = a_feed.try_recv() {
            eb.apply(&batch).await.unwrap();
        }
        assert!(!b.open_links_in_tile().await.unwrap());
    }

    /// `oauth_in_tile`: false until set, survives a reopen, and `ui.browser.oauth_in_tile` set on
    /// peer A is read on peer B through the record replica.
    #[tokio::test]
    async fn oauth_in_tile_defaults_off_persists_and_replicates() {
        let dir = crate::test_dir("ui-oauth-tile");
        let store = open_in(dir.path()).await;
        assert!(!store.oauth_in_tile().await.unwrap(), "default is off");
        assert!(store.set_oauth_in_tile(true).await.unwrap());
        assert!(store.oauth_in_tile().await.unwrap());
        drop(store);
        let reopened = open_in(dir.path()).await;
        assert!(reopened.oauth_in_tile().await.unwrap(), "survives a reopen");
        assert!(!reopened.set_oauth_in_tile(false).await.unwrap());
        assert!(!reopened.oauth_in_tile().await.unwrap());
        drop(reopened);

        let open_peer = |name: &'static str| async move {
            let dir = crate::test_dir(name);
            let store = open_in(dir.path()).await;
            let engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
                .await
                .unwrap();
            let handle = engine
                .attach(&store.write, &UI_SETTINGS_TABLES)
                .await
                .unwrap();
            (store, engine, handle, dir)
        };
        let (a, ea, ha, _da) = open_peer("ui-oauth-rep-a").await;
        let (b, eb, _hb, _db) = open_peer("ui-oauth-rep-b").await;
        let mut feed = ea.subscribe();
        assert!(!b.oauth_in_tile().await.unwrap());
        a.set_oauth_in_tile(true).await.unwrap();
        ha.flush().await.unwrap();
        while let Ok(batch) = feed.try_recv() {
            eb.apply(&batch).await.unwrap();
        }
        assert!(
            b.oauth_in_tile().await.unwrap(),
            "peer B sees peer A's setting"
        );
    }

    #[test]
    fn ui_settings_does_not_bump_sessions_wire_schema() {
        assert_eq!(crate::store::SESSIONS_WIRE_SCHEMA, 106);
    }
}
