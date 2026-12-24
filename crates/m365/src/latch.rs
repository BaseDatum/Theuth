//! The sign-in latch (fix plan F5/F6), backend-neutral: after a failed sign-in no backend starts
//! another acquisition until a cooldown passes (60 s, doubling per consecutive failure, at most
//! 15 minutes) or the user signs in explicitly. While latched, [`Latch::check`] answers
//! [`TokenError::SigninFailed`] at once, so a retrying agent publishes nothing: no desktop
//! request, no window, no browser, no refresh. A success resets it.
//!
//! One latch per engine ([`shared`]): Graph, Outlook and presence come from one Outlook sign-in,
//! Teams shares its data store, and the direct backend has one refresh token for all of them.
//! Callers follow one pattern: `check()?` before an acquisition (again after taking their
//! single-flight lock), then `record(result)`.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::token::TokenError;

/// Cooldown after the first failure.
pub const FIRST_COOLDOWN: Duration = Duration::from_secs(60);
/// Longest cooldown (the doubling stops here).
pub const MAX_COOLDOWN: Duration = Duration::from_secs(15 * 60);

/// The latched failure, for `m365_status` and Settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LatchInfo {
    /// What failed, for the user (never a token).
    pub reason: String,
    /// When it failed, ms since the epoch.
    pub since_ms: i64,
    /// When the cooldown ends, ms since the epoch (in the past: the next call may try again);
    /// `None`: only an explicit sign-in lifts it.
    pub retry_after_ms: Option<i64>,
}

/// What every tool says after a latched sign-in failure (fix plan F6): final, names Settings.
#[must_use]
pub fn signin_failed_message(reason: &str) -> String {
    format!(
        "Microsoft 365 sign-in failed: {reason}. Do not call Microsoft 365 tools again now. Ask \
         the user to open theuth Settings › Integrations › Microsoft 365 and press Sign in; then \
         try once."
    )
}

struct Failure {
    reason: String,
    since_ms: i64,
    /// `None`: until an explicit sign-in.
    until: Option<(tokio::time::Instant, i64)>,
}

#[derive(Default)]
struct State {
    failure: Option<Failure>,
    /// Consecutive failures since the last success or clear.
    streak: u32,
}

/// The engine's sign-in latch.
#[derive(Default)]
pub struct Latch {
    state: Mutex<State>,
}

/// The engine-wide latch of `rt` (a [`runtime::Runtime`] extension).
pub fn shared(rt: &runtime::Runtime) -> Arc<Latch> {
    rt.extension(|| Arc::new(Latch::default()))
}

impl Latch {
    /// `Ok` when an acquisition may start; [`TokenError::SigninFailed`] while latched.
    pub fn check(&self) -> Result<(), TokenError> {
        let s = self.state.lock();
        let Some(f) = &s.failure else { return Ok(()) };
        let retry_after_s = match f.until {
            None => None,
            Some((until, _)) => {
                let left = until.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return Ok(());
                }
                Some((left.as_millis() as u64).div_ceil(1000))
            }
        };
        tracing::debug!(target: "m365", reason = %f.reason, ?retry_after_s, "sign-in latched; nothing requested");
        Err(TokenError::SigninFailed {
            reason: f.reason.clone(),
            retry_after_s,
        })
    }

    /// A sign-in failed: latch for the next cooldown and return the error to hand the caller.
    pub fn fail(&self, reason: impl Into<String>) -> TokenError {
        let mut s = self.state.lock();
        s.streak = s.streak.saturating_add(1);
        let cooldown = FIRST_COOLDOWN
            .saturating_mul(1u32 << (s.streak - 1).min(10))
            .min(MAX_COOLDOWN);
        let reason = reason.into();
        let since_ms = now_ms();
        tracing::warn!(target: "m365", %reason, streak = s.streak, cooldown_s = cooldown.as_secs(), "Microsoft 365 sign-in failed; latched");
        s.failure = Some(Failure {
            reason: reason.clone(),
            since_ms,
            until: Some((
                tokio::time::Instant::now() + cooldown,
                since_ms.saturating_add(cooldown.as_millis() as i64),
            )),
        });
        TokenError::SigninFailed {
            reason,
            retry_after_s: Some(cooldown.as_secs()),
        }
    }

    /// A sign-in failed in a way only the user can fix (a revoked refresh token): latch with no
    /// cooldown, until [`Self::clear`].
    pub fn fail_until_signin(&self, reason: impl Into<String>) -> TokenError {
        let mut s = self.state.lock();
        s.streak = s.streak.saturating_add(1);
        let reason = reason.into();
        tracing::warn!(target: "m365", %reason, "Microsoft 365 sign-in failed; latched until the user signs in");
        s.failure = Some(Failure {
            reason: reason.clone(),
            since_ms: now_ms(),
            until: None,
        });
        TokenError::SigninFailed {
            reason,
            retry_after_s: None,
        }
    }

    /// An acquisition succeeded: forget every failure.
    pub fn succeed(&self) {
        let mut s = self.state.lock();
        if s.failure.is_some() || s.streak > 0 {
            tracing::info!(target: "m365", "Microsoft 365 sign-in works again; latch reset");
        }
        *s = State::default();
    }

    /// The user signed in explicitly, or switched backend: lift the latch at once.
    pub fn clear(&self, why: &str) {
        let mut s = self.state.lock();
        if s.failure.is_some() {
            tracing::info!(target: "m365", why, "sign-in latch cleared");
        }
        *s = State::default();
    }

    /// The last failure until a success or [`Self::clear`] (also after its cooldown ended).
    #[must_use]
    pub fn info(&self) -> Option<LatchInfo> {
        self.state.lock().failure.as_ref().map(|f| LatchInfo {
            reason: f.reason.clone(),
            since_ms: f.since_ms,
            retry_after_ms: f.until.map(|(_, ms)| ms),
        })
    }

    /// Book the outcome of an acquisition: `Ok` resets; `NotSignedIn` / `Other` (a failed sign-in)
    /// latch and become [`TokenError::SigninFailed`]; `NoHost` (no desktop app), `Unavailable`
    /// (signed in, one resource missing) and `SigninFailed` pass through untouched.
    pub fn record<T>(&self, r: Result<T, TokenError>) -> Result<T, TokenError> {
        match r {
            Ok(v) => {
                self.succeed();
                Ok(v)
            }
            Err(TokenError::NotSignedIn(why) | TokenError::Other(why)) => Err(self.fail(why)),
            Err(e) => Err(e),
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retry_after(e: &TokenError) -> Option<u64> {
        match e {
            TokenError::SigninFailed { retry_after_s, .. } => *retry_after_s,
            other => panic!("not SigninFailed: {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_doubles_per_failure_caps_at_fifteen_minutes_and_success_resets() {
        let l = Latch::default();
        assert!(l.check().is_ok());
        let mut expected = 60;
        for _ in 0..6 {
            let e = l.fail("closed");
            assert_eq!(retry_after(&e), Some(expected));
            assert_eq!(retry_after(&l.check().unwrap_err()), Some(expected));
            tokio::time::advance(Duration::from_secs(expected - 1)).await;
            assert!(l.check().is_err(), "still latched 1 s before {expected} s");
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(l.check().is_ok(), "free after {expected} s");
            expected = (expected * 2).min(900);
        }
        assert_eq!(expected, 900);
        assert_eq!(retry_after(&l.fail("again")), Some(900));
        assert!(l.info().is_some());
        l.succeed();
        assert!(l.info().is_none());
        assert_eq!(
            retry_after(&l.fail("fresh")),
            Some(60),
            "a success resets the doubling"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn until_signin_never_cools_down_and_clear_lifts_it() {
        let l = Latch::default();
        let e = l.fail_until_signin("refresh token revoked");
        assert_eq!(retry_after(&e), None);
        tokio::time::advance(Duration::from_secs(24 * 3600)).await;
        assert!(l.check().is_err());
        let info = l.info().unwrap();
        assert_eq!(info.reason, "refresh token revoked");
        assert_eq!(info.retry_after_ms, None);
        l.clear("user signed in");
        assert!(l.check().is_ok());
        assert!(l.info().is_none());
    }

    #[test]
    fn record_latches_only_failed_signins() {
        let l = Latch::default();
        assert!(matches!(
            l.record::<()>(Err(TokenError::NoHost)),
            Err(TokenError::NoHost)
        ));
        assert!(matches!(
            l.record::<()>(Err(TokenError::Unavailable(crate::Resource::Teams))),
            Err(TokenError::Unavailable(_))
        ));
        assert!(l.check().is_ok(), "no host / unavailable do not latch");
        let e = l
            .record::<()>(Err(TokenError::NotSignedIn("window closed".into())))
            .unwrap_err();
        assert!(
            matches!(&e, TokenError::SigninFailed { reason, retry_after_s: Some(60) } if reason == "window closed"),
            "{e:?}"
        );
        assert!(l.check().is_err());
        assert_eq!(l.record(Ok(7)).unwrap(), 7);
        assert!(l.check().is_ok());
    }

    #[test]
    fn the_message_says_not_to_retry_and_names_settings() {
        let text = TokenError::SigninFailed {
            reason: "tradeweb.okta.com refused the sign-in".into(),
            retry_after_s: Some(60),
        }
        .to_string();
        assert!(
            text.contains("tradeweb.okta.com refused the sign-in"),
            "{text}"
        );
        assert!(
            text.contains("Do not call Microsoft 365 tools again"),
            "{text}"
        );
        assert!(
            text.contains("Settings › Integrations › Microsoft 365"),
            "{text}"
        );
    }
}
