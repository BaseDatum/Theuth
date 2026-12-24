//! Zero-dependency Crockford Base32 ULID generator for [`crate::types::WatchEvent::id`]
//! (design 251 C6, Part C D2-6, lane `L4-watch-sensor`).
//!
//! Frozen contract: lane `L4-watch-sensor` owns this file.

/// Generate a 26-character Crockford Base32 ULID for `ts_ms` (48-bit unix ms timestamp + 80-bit
/// monotonic/entropy suffix), strictly lexicographically ordered by `(ts_ms, seq)`.
pub fn generate(_ts_ms: i64) -> String {
    todo!("lane L4-watch-sensor")
}

/// Deterministic variant for tests: encode exact `(ts_ms, low80)` into 26 Crockford Base32 characters.
pub fn encode(_ts_ms: u64, _low80: u128) -> String {
    todo!("lane L4-watch-sensor")
}
