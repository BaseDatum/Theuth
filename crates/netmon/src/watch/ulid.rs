//! Zero-dependency Crockford Base32 ULID generator for [`crate::types::WatchEvent::id`]
//! (design 251 C6, Part C D2-6, lane `L4-watch-sensor`).
//!
//! Frozen contract: lane `L4-watch-sensor` owns this file.

use std::sync::atomic::{AtomicU64, Ordering};

/// Crockford Base32 alphabet (32 uppercase ASCII characters, strictly ordered).
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Mask for the 48-bit millisecond timestamp component.
const TS_MASK: u64 = (1u64 << 48) - 1;

/// Mask for the 80-bit low component.
const LOW80_MASK: u128 = (1u128 << 80) - 1;

/// Process-wide strictly monotonic sequence counter ensuring same-millisecond ULIDs
/// order lexicographically (`a < b`).
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a 26-character Crockford Base32 ULID for `ts_ms` (48-bit unix ms timestamp + 80-bit
/// monotonic/entropy suffix), strictly lexicographically ordered by `(ts_ms, seq)`.
pub fn generate(ts_ms: i64) -> String {
    let ts = u64::try_from(ts_ms.max(0)).unwrap_or(0) & TS_MASK;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u128::from(std::process::id());
    let salt = (pid ^ u128::from(ts)) & 0xffff;
    let low80 = (u128::from(seq) << 16) | salt;
    encode(ts, low80)
}

/// Deterministic variant for tests: encode exact `(ts_ms, low80)` into 26 Crockford Base32 characters.
pub fn encode(ts_ms: u64, low80: u128) -> String {
    let ts = ts_ms & TS_MASK;
    let lo = low80 & LOW80_MASK;
    let mut out = [0u8; 26];

    for (i, slot) in out[..10].iter_mut().enumerate() {
        let shift = (9 - i) * 5;
        let idx = ((ts >> shift) & 0x1f) as usize;
        *slot = ALPHABET[idx];
    }

    for (j, slot) in out[10..].iter_mut().enumerate() {
        let shift = (15 - j) * 5;
        let idx = ((lo >> shift) & 0x1f) as usize;
        *slot = ALPHABET[idx];
    }

    // SAFETY: every byte comes from ASCII `ALPHABET`.
    // Avoid `unsafe` entirely: `String::from_utf8` is infallible here.
    String::from_utf8(out.to_vec()).unwrap_or_default()
}
