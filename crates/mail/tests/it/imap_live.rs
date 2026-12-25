//! Live IMAP/SMTP round trip against a real server with two accounts (a throwaway Stalwart,
//! CONTRACT.md §8). Ignored by default:
//!
//! ```sh
//! MAIL_LIVE_HOST=127.0.0.1 MAIL_LIVE_IMAP_PORT=143 MAIL_LIVE_SMTP_PORT=587 MAIL_LIVE_TLS=starttls \
//! MAIL_LIVE_A=a@example.org MAIL_LIVE_A_PASSWORD=... MAIL_LIVE_B=b@example.org MAIL_LIVE_B_PASSWORD=... \
//! cargo test -p mail --test it -- --ignored imap_live::
//! ```
//!
//! `MAIL_LIVE_TLS` is `tls`, `starttls` or `none` (default `starttls`); self-signed certificates
//! are accepted because the host must be loopback. `MAIL_LIVE_A_LOGIN` / `MAIL_LIVE_B_LOGIN`
//! override the login names (default: the addresses). With the Stalwart of
//! `tests/live/README.md`: `MAIL_LIVE_IMAP_PORT=18143 MAIL_LIVE_SMTP_PORT=18587 MAIL_LIVE_TLS=none`,
//! `MAIL_LIVE_A=alice@example.test`, `MAIL_LIVE_B=bob@example.test` and the passwords listed there.

use std::time::Duration;

use mail::config::{ImapConfig, SmtpConfig};
use mail::imap::ImapBackend;
use mail::{
    AccountConfig, AccountKind, Address, AuthKind, Draft, Filter, MailBackend, Page, TlsMode,
};

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("set {k} (see the header of tests/imap_live.rs)"))
}

fn account(name: &str, address: String, login: Option<String>) -> AccountConfig {
    let host = std::env::var("MAIL_LIVE_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let tls = match std::env::var("MAIL_LIVE_TLS").as_deref() {
        Ok("tls") => TlsMode::Tls,
        Ok("none") => TlsMode::None,
        _ => TlsMode::Starttls,
    };
    AccountConfig {
        name: name.into(),
        address,
        display_name: Some(format!("Live {name}")),
        kind: AccountKind::Imap,
        jmap: None,
        imap: Some(ImapConfig {
            host: host.clone(),
            port: env("MAIL_LIVE_IMAP_PORT").parse().unwrap(),
            tls,
            accept_invalid_certs: tls != TlsMode::None,
        }),
        smtp: Some(SmtpConfig {
            host,
            port: env("MAIL_LIVE_SMTP_PORT").parse().unwrap(),
            tls,
            accept_invalid_certs: tls != TlsMode::None,
        }),
        tls: None,
        username: login,
        password: format!("{{{{secret:live_{name}}}}}"),
        auth: AuthKind::Basic,
        watch: None,
    }
}

#[tokio::test]
#[ignore = "needs a live IMAP/SMTP server; see the file header"]
async fn imap_live() {
    let a_cfg = account(
        "a",
        env("MAIL_LIVE_A"),
        std::env::var("MAIL_LIVE_A_LOGIN").ok(),
    );
    let b_cfg = account(
        "b",
        env("MAIL_LIVE_B"),
        std::env::var("MAIL_LIVE_B_LOGIN").ok(),
    );
    a_cfg.validate().unwrap();
    let a = ImapBackend::connect(&a_cfg, &env("MAIL_LIVE_A_PASSWORD"))
        .await
        .unwrap();
    let b = ImapBackend::connect(&b_cfg, &env("MAIL_LIVE_B_PASSWORD"))
        .await
        .unwrap();
    let health = a.test().await;
    assert!(health.ok, "{health:?}");

    let base = b.changes(None).await.unwrap();
    let subject = format!("imap live {}", uuid::Uuid::new_v4().simple());
    let sent_id = a
        .send(&Draft {
            to: vec![Address::new(b_cfg.address.clone())],
            subject: subject.clone(),
            text: "Hello from the IMAP lane.".into(),
            ..Draft::default()
        })
        .await
        .unwrap();
    let copy = a.get(&sent_id).await.unwrap();
    assert_eq!(copy.summary.subject, subject, "Sent copy");

    // Delivery is asynchronous: poll B's inbox.
    let mut id = None;
    for _ in 0..30 {
        let l = b
            .list(
                "inbox",
                &Filter::default(),
                &Page {
                    limit: 20,
                    cursor: None,
                },
            )
            .await
            .unwrap();
        if let Some(s) = l.items.iter().find(|s| s.subject == subject) {
            id = Some(s.id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let id = id.expect("the message never reached B's inbox");
    let ch = b.changes(Some(&base.new_state)).await.unwrap();
    assert!(ch.created.contains(&id), "changes since baseline: {ch:?}");

    let m = b.get(&id).await.unwrap();
    assert_eq!(
        m.text.as_deref().map(str::trim),
        Some("Hello from the IMAP lane.")
    );
    assert!(!m.summary.seen, "get must not mark read");
    assert_eq!(m.summary.from[0].email, a_cfg.address);

    let found = b
        .search(
            &subject,
            &Page {
                limit: 5,
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert!(found.items.iter().any(|s| s.id == id), "search: {found:?}");

    b.set_flags(std::slice::from_ref(&id), Some(true), Some(true))
        .await
        .unwrap();
    let m = b.get(&id).await.unwrap();
    assert!(m.summary.seen && m.summary.flagged);

    // Move to Junk (every server has one) and find it there.
    b.move_to(std::slice::from_ref(&id), "junk").await.unwrap();
    let junk = b
        .list(
            "junk",
            &Filter::default(),
            &Page {
                limit: 20,
                cursor: None,
            },
        )
        .await
        .unwrap();
    let moved = junk
        .items
        .iter()
        .find(|s| s.subject == subject)
        .expect("moved to junk")
        .id
        .clone();

    b.delete(std::slice::from_ref(&moved)).await.unwrap();
    let trash = b
        .list(
            "trash",
            &Filter::default(),
            &Page {
                limit: 20,
                cursor: None,
            },
        )
        .await
        .unwrap();
    assert!(
        trash.items.iter().any(|s| s.subject == subject),
        "deleted to trash"
    );
}
