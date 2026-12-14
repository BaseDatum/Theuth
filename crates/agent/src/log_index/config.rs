//! `agent.log` settings (235 §8). Lane A.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Allowed inclusive range for [`LogConfig::index_cap_chars`].
pub const INDEX_CAP_CHARS_RANGE: (u32, u32) = (4_096, 1_048_576);
/// Allowed inclusive range for [`LogConfig::marker_turns`].
pub const MARKER_TURNS_RANGE: (u32, u32) = (1, 64);
/// Allowed inclusive range for [`LogConfig::marker_bytes`].
pub const MARKER_BYTES_RANGE: (u32, u32) = (120, 1_000);
/// Allowed inclusive range for [`LogConfig::view_bytes`].
pub const VIEW_BYTES_RANGE: (u32, u32) = (4_000, 64_000);
/// Allowed inclusive range for [`LogConfig::prefetch_bytes`].
pub const PREFETCH_BYTES_RANGE: (u32, u32) = (0, 8_000);
/// Allowed inclusive range for [`LogConfig::query_ms`].
pub const QUERY_MS_RANGE: (u32, u32) = (200, 10_000);
/// Allowed inclusive range for [`LogConfig::query_rows`].
pub const QUERY_ROWS_RANGE: (u32, u32) = (10, 2_000);
/// Allowed inclusive range for [`LogConfig::query_bytes`].
pub const QUERY_BYTES_RANGE: (u32, u32) = (2_000, 64_000);

/// Settings under `agent.log` (235 §8). All optional in `config.yaml`, applied live.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct LogConfig {
    /// Build and keep `log.sqlite` for every session. Off: log mode cannot be selected.
    pub index: bool,
    /// Maintain `events_tri` trigram FTS5 table for substring search.
    pub trigram: bool,
    /// Per-part cap (in characters) of indexed text (4,096..=1,048,576).
    pub index_cap_chars: u32,
    /// Turns covered by one trim marker (1..=64).
    pub marker_turns: u32,
    /// Byte ceiling for a single rendered marker (120..=1,000; default 500).
    pub marker_bytes: u32,
    /// Marker view budget before coarsening (4,000..=64,000).
    pub view_bytes: u32,
    /// Per-turn prefetch budget; 0 disables prefetch (0..=8,000).
    pub prefetch_bytes: u32,
    /// `log_query` execution timeout in milliseconds (200..=10,000).
    pub query_ms: u32,
    /// Maximum rows returned by `log_query` (10..=2,000).
    pub query_rows: u32,
    /// Maximum bytes returned by a single log tool call (2,000..=64,000).
    pub query_bytes: u32,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            index: true,
            trigram: true,
            index_cap_chars: 65_536,
            marker_turns: 8,
            marker_bytes: 500,
            view_bytes: 16_000,
            prefetch_bytes: 2_000,
            query_ms: 2_000,
            query_rows: 200,
            query_bytes: 16_000,
        }
    }
}

impl LogConfig {
    /// Validate every numeric key against its documented range.
    /// Error messages name the key, offending value, and allowed range.
    pub fn validate(&self) -> Result<(), String> {
        let check = |key: &str, v: u32, (lo, hi): (u32, u32)| {
            if (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{key} {v} out of range {lo}..={hi}"))
            }
        };
        check(
            "index_cap_chars",
            self.index_cap_chars,
            INDEX_CAP_CHARS_RANGE,
        )?;
        check("marker_turns", self.marker_turns, MARKER_TURNS_RANGE)?;
        check("marker_bytes", self.marker_bytes, MARKER_BYTES_RANGE)?;
        check("view_bytes", self.view_bytes, VIEW_BYTES_RANGE)?;
        check("prefetch_bytes", self.prefetch_bytes, PREFETCH_BYTES_RANGE)?;
        check("query_ms", self.query_ms, QUERY_MS_RANGE)?;
        check("query_rows", self.query_rows, QUERY_ROWS_RANGE)?;
        check("query_bytes", self.query_bytes, QUERY_BYTES_RANGE)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_match_contract() {
        let cfg = LogConfig::default();
        assert!(cfg.index);
        assert!(cfg.trigram);
        assert_eq!(cfg.index_cap_chars, 65_536);
        assert_eq!(cfg.marker_turns, 8);
        assert_eq!(cfg.marker_bytes, 500);
        assert_eq!(cfg.view_bytes, 16_000);
        assert_eq!(cfg.prefetch_bytes, 2_000);
        assert_eq!(cfg.query_ms, 2_000);
        assert_eq!(cfg.query_rows, 200);
        assert_eq!(cfg.query_bytes, 16_000);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn empty_json_deserializes_to_defaults() {
        let cfg: LogConfig = serde_json::from_str("{}").expect("deserialize default");
        assert_eq!(cfg, LogConfig::default());
    }

    #[test]
    fn validate_reports_key_value_and_range() {
        let cases: Vec<(&str, LogConfig)> = vec![
            (
                "index_cap_chars",
                LogConfig {
                    index_cap_chars: 1_000,
                    ..Default::default()
                },
            ),
            (
                "marker_turns",
                LogConfig {
                    marker_turns: 0,
                    ..Default::default()
                },
            ),
            (
                "marker_bytes",
                LogConfig {
                    marker_bytes: 1_001,
                    ..Default::default()
                },
            ),
            (
                "view_bytes",
                LogConfig {
                    view_bytes: 3_999,
                    ..Default::default()
                },
            ),
            (
                "prefetch_bytes",
                LogConfig {
                    prefetch_bytes: 8_001,
                    ..Default::default()
                },
            ),
            (
                "query_ms",
                LogConfig {
                    query_ms: 199,
                    ..Default::default()
                },
            ),
            (
                "query_rows",
                LogConfig {
                    query_rows: 9,
                    ..Default::default()
                },
            ),
            (
                "query_bytes",
                LogConfig {
                    query_bytes: 64_001,
                    ..Default::default()
                },
            ),
        ];

        for (key, cfg) in cases {
            let err = cfg.validate().expect_err("expected validation failure");
            assert!(err.contains(key), "error `{err}` missing key `{key}`");
            assert!(
                err.contains("..="),
                "error `{err}` missing range for `{key}`"
            );
        }
    }
}
