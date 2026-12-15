//! Design 246: persisted MCP App view snapshots (`mcp_app_views` table) and
//! content-addressed HTML blob cache under `<data_dir>/mcp/app-cache/<sha256>.html`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use runtime::SessionId;
use sqlx::{FromRow, SqliteConnection};
use tools::McpAppCsp;

use super::Store;
use crate::McpAppRef;

/// Persisted snapshot of one MCP App tool call in `mcp_app_views`.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct McpAppViewRow {
    /// Owning session id.
    pub session_id: String,
    /// Tool call id (`ToolCallFinished.call_id`).
    pub call_id: String,
    /// Connected MCP server name (authoritative binding for `tools/call` and `resources/read`).
    pub server: String,
    /// Remote MCP tool name.
    pub remote_tool: String,
    /// Validated `ui://` resource URI.
    pub resource_uri: String,
    /// Lowercase hex SHA-256 of the cached HTML blob.
    pub html_sha256: String,
    /// Serialized [`McpAppCsp`] JSON.
    pub csp_json: String,
    /// Optional `_meta.ui.prefersBorder` (`0` = false, `1` = true).
    pub prefers_border: Option<i64>,
    /// Serialized `CallToolResult.content` JSON (vault-redacted).
    pub content_json: String,
    /// Optional serialized `CallToolResult.structuredContent` JSON (vault-redacted).
    pub structured_json: Option<String>,
    /// Optional serialized `CallToolResult._meta` JSON (vault-redacted).
    pub meta_json: Option<String>,
    /// `CallToolResult.isError` (`0` or `1`).
    pub is_error: i64,
}

impl McpAppViewRow {
    /// Parse the stored CSP JSON (failing closed to empty CSP on corruption).
    pub fn csp(&self) -> McpAppCsp {
        serde_json::from_str::<McpAppCsp>(&self.csp_json)
            .map(|c| tools::sanitize_mcp_app_csp(&c))
            .unwrap_or_default()
    }

    /// Build the lightweight wire [`McpAppRef`] attached to `ToolCallFinished` / `HistoryEntry::Tool`.
    pub fn to_ref(&self) -> McpAppRef {
        let csp = self.csp();
        McpAppRef {
            server: self.server.clone(),
            resource_uri: self.resource_uri.clone(),
            html_sha256: self.html_sha256.clone(),
            prefers_border: self.prefers_border.map(|v| v != 0),
            csp_domains_count: csp.domain_count() as u32,
            unavailable_reason: None,
        }
    }
}

/// Validate that `sha256` is strictly 64 lowercase ASCII hex digits (prevents path traversal).
fn is_valid_sha256(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Path of `<data_dir>/mcp/app-cache/<sha256>.html`, returning an error on invalid digest.
pub fn app_blob_path(data_dir: &Path, sha256: &str) -> anyhow::Result<PathBuf> {
    if !is_valid_sha256(sha256) {
        anyhow::bail!("invalid mcp app html sha256: {sha256:?}");
    }
    Ok(data_dir
        .join("mcp")
        .join("app-cache")
        .join(format!("{sha256}.html")))
}

/// Write an HTML blob content-addressed under `<data_dir>/mcp/app-cache/<sha256>.html`.
/// Idempotent: if the blob already exists on disk, no rewrite occurs.
pub fn write_app_html(data_dir: &Path, sha256: &str, html: &str) -> anyhow::Result<PathBuf> {
    let path = app_blob_path(data_dir, sha256)?;
    if path.exists() {
        return Ok(path);
    }
    let dir = path
        .parent()
        .context("mcp app blob path has no parent directory")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{sha256}.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, html.as_bytes())?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.exists() {
            return Err(err.into());
        }
    }
    Ok(path)
}

/// Read an HTML blob from `<data_dir>/mcp/app-cache/<sha256>.html`.
pub fn read_app_html(data_dir: &Path, sha256: &str) -> anyhow::Result<String> {
    let path = app_blob_path(data_dir, sha256)?;
    let bytes = std::fs::read(&path)
        .with_context(|| format!("missing cached MCP App HTML {}", path.display()))?;
    String::from_utf8(bytes).context("cached MCP App HTML is not valid UTF-8")
}

/// Delete `mcp_app_views` rows for `sid` inside a `delete_session` transaction and return
/// the removed rows' `html_sha256` digests for post-commit blob garbage collection.
pub(super) async fn delete_views_in(
    tx: &mut SqliteConnection,
    sid: &str,
) -> anyhow::Result<Vec<String>> {
    let shas: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT html_sha256 FROM mcp_app_views WHERE session_id = ?")
            .bind(sid)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM mcp_app_views WHERE session_id = ?")
        .bind(sid)
        .execute(&mut *tx)
        .await?;
    Ok(shas)
}

impl Store {
    /// Persist one MCP App view snapshot and its content-addressed HTML blob.
    pub async fn save_mcp_app_view(
        &self,
        data_dir: &Path,
        row: &McpAppViewRow,
        html: &str,
    ) -> anyhow::Result<()> {
        write_app_html(data_dir, &row.html_sha256, html)?;
        sqlx::query(
            "INSERT INTO mcp_app_views (
                 session_id, call_id, server, remote_tool, resource_uri,
                 html_sha256, csp_json, prefers_border,
                 content_json, structured_json, meta_json, is_error
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(session_id, call_id) DO UPDATE SET
                 server = excluded.server,
                 remote_tool = excluded.remote_tool,
                 resource_uri = excluded.resource_uri,
                 html_sha256 = excluded.html_sha256,
                 csp_json = excluded.csp_json,
                 prefers_border = excluded.prefers_border,
                 content_json = excluded.content_json,
                 structured_json = excluded.structured_json,
                 meta_json = excluded.meta_json,
                 is_error = excluded.is_error",
        )
        .bind(&row.session_id)
        .bind(&row.call_id)
        .bind(&row.server)
        .bind(&row.remote_tool)
        .bind(&row.resource_uri)
        .bind(&row.html_sha256)
        .bind(&row.csp_json)
        .bind(row.prefers_border)
        .bind(&row.content_json)
        .bind(&row.structured_json)
        .bind(&row.meta_json)
        .bind(row.is_error)
        .execute(&self.write)
        .await?;
        Ok(())
    }

    /// Look up one persisted MCP App view by `(session, call_id)`.
    pub async fn get_mcp_app_view(
        &self,
        session: SessionId,
        call_id: &str,
    ) -> anyhow::Result<Option<McpAppViewRow>> {
        let row = sqlx::query_as::<_, McpAppViewRow>(
            "SELECT session_id, call_id, server, remote_tool, resource_uri,
                    html_sha256, csp_json, prefers_border,
                    content_json, structured_json, meta_json, is_error
               FROM mcp_app_views
              WHERE session_id = ? AND call_id = ?",
        )
        .bind(session.to_string())
        .bind(call_id)
        .fetch_optional(&self.read)
        .await?;
        Ok(row)
    }

    /// Fetch lightweight [`McpAppRef`] metadata for every persisted MCP App call in `session`.
    pub async fn mcp_app_refs_for_session(
        &self,
        session: SessionId,
    ) -> anyhow::Result<HashMap<String, McpAppRef>> {
        let rows = sqlx::query_as::<_, McpAppViewRow>(
            "SELECT session_id, call_id, server, remote_tool, resource_uri,
                    html_sha256, csp_json, prefers_border,
                    content_json, structured_json, meta_json, is_error
               FROM mcp_app_views
              WHERE session_id = ?",
        )
        .bind(session.to_string())
        .fetch_all(&self.read)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let id = r.call_id.clone();
                (id, r.to_ref())
            })
            .collect())
    }

    /// Garbage-collect content-addressed HTML blobs under `<data_dir>/mcp/app-cache`
    /// that are no longer referenced by any row in `mcp_app_views`.
    pub async fn gc_mcp_app_blobs(&self, data_dir: &Path, candidate_shas: &[String]) {
        let unique: HashSet<&str> = candidate_shas.iter().map(String::as_str).collect();
        for sha in unique {
            if !is_valid_sha256(sha) {
                continue;
            }
            let still_used: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM mcp_app_views WHERE html_sha256 = ?)",
            )
            .bind(sha)
            .fetch_one(&self.read)
            .await
            .unwrap_or(1);
            if still_used == 0
                && let Ok(path) = app_blob_path(data_dir, sha)
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}
