//! Offline/in-flight Yjs update queue with merge, 48 KiB batching, state-vector coverage checks,
//! and exponential retry backoff (`crates/desktop/ui/src/lib/doc/queue.ts` and `provider.ts`).
//!
//! Owned by lane `doc-sync`.

use base64::Engine as _;
use yrs::updates::decoder::Decode;
use yrs::{StateVector, Update};

/// Maximum base64 length of one `doc_update` payload over the engine RPC (`59 §4.7`;
/// `document::MAX_UPDATE_B64` / `provider.ts` `MAX_UPDATE_B64`).
pub const MAX_UPDATE_B64: usize = 48 * 1024;

/// Maximum bytes of acked-but-unconfirmed updates retained in memory for state-vector resend
/// (`provider.ts` `MAX_UNCONFIRMED`).
pub const MAX_UNCONFIRMED_BYTES: usize = 1024 * 1024;

/// Outbound coalescing debounce window before flushing queued local edits via `doc_update`.
pub const FLUSH_DEBOUNCE_MS: f64 = 40.0;

/// Initial retry delay (ms) after a failed sync while the socket remains open (`provider.ts`).
pub const SYNC_RETRY_BASE_MS: f64 = 1_000.0;

/// Fast retry attempts before stepping up to slow jittered retries (`provider.ts` `SYNC_RETRY_FAST`).
pub const SYNC_RETRY_FAST_ATTEMPTS: u32 = 10;

/// Slow retry floor (ms) after `SYNC_RETRY_FAST_ATTEMPTS` consecutive failures.
pub const SYNC_RETRY_SLOW_MIN_MS: f64 = 5_000.0;

/// Maximum retry backoff cap (ms).
pub const SYNC_RETRY_MAX_MS: f64 = 10_000.0;

#[derive(Clone, Debug)]
pub struct PendingUpdate {
    pub seq: u64,
    pub bytes: Vec<u8>,
    pub queued_at_ms: f64,
}

/// Standard base64 encoded length (with `=` padding) for `raw_len` bytes.
#[inline]
pub fn encoded_b64_len(raw_len: usize) -> usize {
    raw_len.div_ceil(3) * 4
}

/// Returns `true` when `bytes` represents an empty Yjs v1 update (`[]` or `[0, 0]`).
#[inline]
pub fn is_empty_v1_update(bytes: &[u8]) -> bool {
    bytes.is_empty() || bytes == Update::EMPTY_V1
}

/// Merge queued Yjs V1 updates into a single update via `yrs::merge_updates_v1`.
///
/// Never panics on malformed entries: if merging all entries fails, falls back to merging only
/// valid decodable entries so one corrupt frame cannot discard unrelated edits.
pub fn merge_pending(updates: &[PendingUpdate]) -> Option<Vec<u8>> {
    match updates.len() {
        0 => None,
        1 => Some(updates[0].bytes.clone()),
        _ => {
            if let Ok(merged) = yrs::merge_updates_v1(updates.iter().map(|u| u.bytes.as_slice())) {
                return Some(merged);
            }
            let valid: Vec<&[u8]> = updates
                .iter()
                .map(|u| u.bytes.as_slice())
                .filter(|b| Update::decode_v1(b).is_ok())
                .collect();
            match valid.len() {
                0 => None,
                1 => Some(valid[0].to_vec()),
                _ => yrs::merge_updates_v1(valid).ok(),
            }
        }
    }
}

/// Encode raw Yjs update bytes to standard base64 for `methods::DocUpdate`.
pub fn encode_update_b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decode base64 Yjs update payload from `doc_open` / `doc_subscribe`.
pub fn decode_update_b64(b64: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid base64 payload: {e}"))
}

/// Take the longest non-empty prefix of `pending` whose merged Yjs v1 update fits within
/// `max_b64_bytes` (base64-encoded), matching `provider.ts` `#batch()`.
///
/// Always takes at least the first entry when `pending` is non-empty (if a single edit itself
/// exceeds the server cap, the engine's `UpdateTooLarge` refusal handles it cleanly).
pub fn take_batch(
    pending: &mut Vec<PendingUpdate>,
    max_b64_bytes: usize,
) -> Option<(Vec<PendingUpdate>, Vec<u8>)> {
    if pending.is_empty() {
        return None;
    }

    let mut count = 1usize;
    let mut merged = pending[0].bytes.clone();

    for next in pending.iter().skip(1) {
        match yrs::merge_updates_v1([merged.as_slice(), next.bytes.as_slice()]) {
            Ok(candidate) => {
                if encoded_b64_len(candidate.len()) > max_b64_bytes {
                    break;
                }
                merged = candidate;
                count += 1;
            }
            Err(_) => {
                // Stop batching before a malformed update so valid preceding edits still flush.
                break;
            }
        }
    }

    let batch: Vec<PendingUpdate> = pending.drain(0..count).collect();
    Some((batch, merged))
}

/// Returns `true` when every struct range inserted by `update_bytes` is already covered by `sv`
/// (`clock + len <= sv.get(client)`), matching `provider.ts` line 484.
///
/// Delete-only updates carry zero insertion ranges and return `true` here; they are repaired by
/// the catch-all state-vector push when `owed` is set.
pub fn update_covered_by_sv(update_bytes: &[u8], sv: &StateVector) -> bool {
    let Ok(update) = Update::decode_v1(update_bytes) else {
        return true;
    };
    for (client, ranges) in update.insertions(true).iter() {
        let server_clock = sv.get(client);
        for range in ranges.iter() {
            if range.end > server_clock {
                return false;
            }
        }
    }
    true
}

/// Advance `sv` over every contiguous struct range carried by `update_bytes`
/// (`provider.ts` line 510: a gap stays uncovered for the catch-all push).
pub fn advance_sv_with_update(sv: &mut StateVector, update_bytes: &[u8]) {
    let Ok(update) = Update::decode_v1(update_bytes) else {
        return;
    };
    for (client, ranges) in update.insertions(true).iter() {
        let mut cur = sv.get(client);
        for range in ranges.iter() {
            if range.start <= cur && range.end > cur {
                cur = range.end;
                sv.set_max(*client, cur);
            }
        }
    }
}

/// Returns `true` when `update_bytes` contains at least one inserted/GC'd struct block
/// (`provider.ts` line 519: `Y.decodeUpdate(rest).structs.length > 0`).
pub fn update_has_structs(update_bytes: &[u8]) -> bool {
    Update::decode_v1(update_bytes)
        .map(|u| !u.insertions(true).is_empty())
        .unwrap_or(false)
}

/// Enforce the 1 MiB cap on acked-but-unconfirmed updates (`provider.ts` lines 363-368),
/// dropping oldest entries while total bytes exceed `max_bytes` and more than one entry remains.
pub fn trim_unconfirmed(unconfirmed: &mut Vec<PendingUpdate>, max_bytes: usize) -> usize {
    let mut total: usize = unconfirmed.iter().map(|p| p.bytes.len()).sum();
    let mut dropped = 0usize;
    while total > max_bytes && unconfirmed.len() > 1 {
        let oldest = unconfirmed.remove(0);
        total = total.saturating_sub(oldest.bytes.len());
        dropped += 1;
    }
    dropped
}

/// Compute the next reconnect/resync backoff delay in milliseconds for `attempt` (1-based).
///
/// Mirrors `provider.ts` (fast ~1–4 s retries during initial warm-up, then 5–10 s jittered)
/// with deterministic per-document jitter so multiple open docs avoid synchronized retries.
pub fn retry_delay_ms(doc_id: &str, attempt: u32) -> f64 {
    let jitter_unit = deterministic_unit(doc_id, attempt);
    if attempt <= SYNC_RETRY_FAST_ATTEMPTS {
        // Exponential ramp from 1 s (attempt 1) up to 4.5 s (attempt 10) with slight jitter.
        let exp = 1.2_f64.powi(attempt.saturating_sub(1).min(8) as i32);
        let base = (SYNC_RETRY_BASE_MS * exp).min(4_500.0);
        let jitter = base * 0.15 * jitter_unit;
        (base + jitter).clamp(SYNC_RETRY_BASE_MS, SYNC_RETRY_SLOW_MIN_MS)
    } else {
        // After 10 consecutive failures: 5 s – 10 s jittered (`5000 + Math.random() * 5000`).
        SYNC_RETRY_SLOW_MIN_MS + jitter_unit * (SYNC_RETRY_MAX_MS - SYNC_RETRY_SLOW_MIN_MS)
    }
}

fn deterministic_unit(doc_id: &str, attempt: u32) -> f64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in doc_id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= u64::from(attempt).wrapping_mul(0x9e3779b97f4a7c15);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51afd7ed558ccd);
    hash ^= hash >> 33;
    (hash % 10_000) as f64 / 10_000.0
}
