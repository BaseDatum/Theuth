-- Sessions whose current model was explicitly picked (/model, set_harness_option
-- model, or spawn model:), so usage-limit fallback never replaces it across
-- restarts. Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays 96.
CREATE TABLE IF NOT EXISTS session_model_explicit (
    session_id TEXT PRIMARY KEY
);
