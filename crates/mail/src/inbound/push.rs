//! Push wakers: the server says "something changed" and the watcher checks
//! [`crate::MailBackend::changes`] at once instead of at the next poll. JMAP uses the session's
//! EventSource (RFC 8620 §7.3, `types=Email`), IMAP uses IDLE ([`super::idle`]) when the server
//! advertises it. A waker only ever sends a wake-up; every message still comes through the
//! backend, so a broken push channel costs latency, never mail.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use jmap_client::client::{Client, Credentials};
use jmap_client::event_source::PushNotification;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::backend::{MailError, MailResult};
use crate::config::{AccountConfig, AccountKind, AuthKind};
use crate::registry::SecretSource;

/// Keep-alive the JMAP server is asked to send (keeps NAT and proxies from dropping the stream).
const PING_SECS: u32 = 60;
/// `jmap_client` swallows pings, so a half-dead connection is only noticed by silence: reconnect
/// after this long without a state change (a reconnect costs one session fetch and one check).
const RECONNECT_SILENT: Duration = Duration::from_secs(25 * 60);

/// Delay before reconnecting after the `attempt`th failure in a row: 5 s doubling to 10 min.
pub(crate) fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((5u64 << attempt.min(7)).min(600))
}

/// Run the account's push channel until `stop`, sending on `wake` whenever the server reports
/// a change. Returns early (poll only) when the account has no usable push channel.
pub(crate) async fn run(
    account: AccountConfig,
    secrets: Arc<dyn SecretSource>,
    wake: mpsc::Sender<()>,
    stop: CancellationToken,
) {
    let mut attempt = 0u32;
    loop {
        let session = async {
            let secret = account
                .secret_name()
                .ok_or_else(|| MailError::Config("password is not a vault reference".into()))?;
            let password = secrets.secret(secret).await?;
            match account.kind {
                AccountKind::Jmap => jmap(&account, &password, &wake, &mut attempt, &stop).await,
                AccountKind::Imap => {
                    super::idle::run(&account, &password, &wake, &mut attempt, &stop).await
                }
            }
        };
        let r = tokio::select! {
            () = stop.cancelled() => return,
            r = session => r,
        };
        match r {
            Ok(()) => {}
            Err(MailError::Unsupported(why)) => {
                tracing::info!(target: "mail", account = %account.name, "no push channel, polling only: {why}");
                return;
            }
            Err(e) => {
                tracing::debug!(target: "mail", account = %account.name, "push channel down: {}", e.user_message());
            }
        }
        let delay = backoff(attempt);
        attempt = attempt.saturating_add(1);
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

fn wake_up(wake: &mpsc::Sender<()>) {
    // A full channel already holds a wake-up; the watcher reads everything new either way.
    let _ = wake.try_send(());
}

/// One EventSource connection: returns when the stream ends, errs or goes silent.
async fn jmap(
    account: &AccountConfig,
    password: &str,
    wake: &mpsc::Sender<()>,
    attempt: &mut u32,
    stop: &CancellationToken,
) -> MailResult<()> {
    // Same session discovery and redirect trust as the JMAP backend (`jmap::JmapBackend::connect`):
    // `jmap_client` appends `/.well-known/jmap` to the base itself.
    let base = account.jmap_session_base();
    let host = url::Url::parse(&base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let mut trusted = vec![host.clone()];
    let domain = account.domain().to_ascii_lowercase();
    if !domain.is_empty() {
        trusted.extend(["api", "jmap", "mail", "www"].map(|s| format!("{s}.{domain}")));
        trusted.push(domain);
    }
    let credentials = match account.auth {
        AuthKind::Basic => Credentials::basic(account.login(), password),
        AuthKind::Bearer => Credentials::bearer(password),
    };
    let accept_invalid = account
        .jmap
        .as_ref()
        .is_some_and(|j| j.accept_invalid_certs)
        && crate::config::is_loopback(&host);
    let client = Client::new()
        .credentials(credentials)
        .accept_invalid_certs(accept_invalid)
        .follow_redirects(trusted)
        .timeout(Duration::from_secs(30))
        .connect(&base)
        .await
        .map_err(|e| MailError::Network(format!("JMAP session: {e}")))?;
    if client.session().event_source_url().is_empty() {
        return Err(MailError::Unsupported(
            "the JMAP server has no eventSourceUrl".into(),
        ));
    }
    let mut events = client
        .event_source(
            Some([jmap_client::DataType::Email]),
            false,
            Some(PING_SECS),
            None,
        )
        .await
        .map_err(|e| MailError::Network(format!("JMAP EventSource: {e}")))?;
    tracing::debug!(target: "mail", account = %account.name, "JMAP push connected");
    *attempt = 0;
    // Connected: catch up on whatever arrived while the channel was down.
    wake_up(wake);
    loop {
        let next = tokio::select! {
            () = stop.cancelled() => return Ok(()),
            n = tokio::time::timeout(RECONNECT_SILENT, events.next()) => n,
        };
        match next {
            Ok(Some(Ok(PushNotification::StateChange(_)))) => {
                *attempt = 0;
                wake_up(wake);
            }
            Ok(Some(Ok(_))) => *attempt = 0,
            Ok(Some(Err(e))) => return Err(MailError::Network(format!("JMAP EventSource: {e}"))),
            Ok(None) | Err(_) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(0), Duration::from_secs(5));
        assert_eq!(backoff(1), Duration::from_secs(10));
        assert_eq!(backoff(6), Duration::from_secs(320));
        assert_eq!(backoff(7), Duration::from_secs(600));
        assert_eq!(backoff(40), Duration::from_secs(600));
    }
}
