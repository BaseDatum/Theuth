-- Design 246: persisted MCP App view snapshots per (session_id, call_id) for
-- chat replay and strict same-server binding on tools/call & resources/read.
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays unchanged.
CREATE TABLE IF NOT EXISTS mcp_app_views (
    session_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    server TEXT NOT NULL,
    remote_tool TEXT NOT NULL,
    resource_uri TEXT NOT NULL,
    html_sha256 TEXT NOT NULL,
    csp_json TEXT NOT NULL,
    prefers_border INTEGER,
    content_json TEXT NOT NULL,
    structured_json TEXT,
    meta_json TEXT,
    is_error INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (session_id, call_id)
);

CREATE INDEX IF NOT EXISTS idx_mcp_app_views_sha ON mcp_app_views (html_sha256);
