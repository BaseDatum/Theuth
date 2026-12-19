//! Lingering finished-root tracking (keeps completed chats in `Active` at 70% opacity for 8s).
//!
//! Owned by the `sidebar-store` lane.

use std::collections::BTreeMap;

/// Legacy fallback duration constant (frozen seam in `CONTRACT.md`).
pub const LINGER_MS: u64 = 8_000;

/// Default hours a recently finished chat stays in the `Active` section (`LINGER_DEFAULT_HOURS` in `lib/sidebar-linger.ts`).
pub const LINGER_DEFAULT_HOURS: f64 = 4.0;

/// Upper bound for the linger setting: one week (`LINGER_MAX_HOURS` in `lib/sidebar-linger.ts`).
pub const LINGER_MAX_HOURS: f64 = 168.0;

const HOUR_MS: f64 = 3_600_000.0;

/// Clamp a linger duration in hours to `0.0..=LINGER_MAX_HOURS`, defaulting on NaN/negative/infinite.
pub fn clamp_linger_hours(hours: f64) -> f64 {
    if hours.is_finite() && hours >= 0.0 {
        hours.min(LINGER_MAX_HOURS)
    } else {
        LINGER_DEFAULT_HOURS
    }
}

/// Convert a linger duration in hours (`0.0` = disabled) to milliseconds.
pub fn linger_window_ms(hours: f64) -> u64 {
    let clamped = clamp_linger_hours(hours);
    if clamped <= 0.0 {
        0
    } else {
        (clamped * HOUR_MS).round() as u64
    }
}

/// Remove entries whose `expires_at_ms <= now_ms`. Returns `true` if any entry was removed.
pub fn prune_lingering(lingering: &mut BTreeMap<String, u64>, now_ms: u64) -> bool {
    let before = lingering.len();
    lingering.retain(|_, expires_at| *expires_at > now_ms);
    lingering.len() != before
}
