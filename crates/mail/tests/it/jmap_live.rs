//! Live JMAP round trip against a throwaway Stalwart (`tests/live/README.md`). Ignored by
//! default: `cargo test -p mail -- --ignored jmap_live`. `MAIL_LIVE_JMAP_URL` overrides the
//! server (default `http://127.0.0.1:18481`).
//!
//! Stalwart advertises its API as `https://<defaultHostname>/jmap/` whatever listener served the
//! session, so the test talks to it through a loopback proxy that rewrites those URLs to itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use mail::config::JmapConfig;
use mail::tools::{self, ComposeArgs, ReadArgs, ReplyArgs, SearchArgs};
use mail::{AccountConfig, AccountKind, AuthKind, Filter, MailRegistry, Page, StaticSecrets};

fn upstream() -> String {
    std::env::var("MAIL_LIVE_JMAP_URL").unwrap_or_else(|_| "http://127.0.0.1:18481".into())
}

/// The name Stalwart puts in its session URLs (`defaultHostname` from the provisioning script).
const ADVERTISED: &str = "https://mail.example.test";

/// Start the rewriting proxy; its base URL.
async fn proxy() -> String {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, Response};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let me = base.clone();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let client = client.clone();
        let me = me.clone();
        async move {
            let (parts, body) = req.into_parts();
            let body = to_bytes(body, usize::MAX).await.unwrap();
            let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str());
            let mut rb = client.request(parts.method, format!("{}{pq}", upstream()));
            for (k, v) in &parts.headers {
                if k != "host" {
                    rb = rb.header(k, v);
                }
            }
            let up = rb.body(body).send().await.unwrap();
            let mut out = Response::builder().status(up.status());
            for (k, v) in up.headers() {
                if k != "content-length" && k != "transfer-encoding" {
                    out = out.header(k, v);
                }
            }
            let bytes = up.bytes().await.unwrap();
            let body = match std::str::from_utf8(&bytes) {
                Ok(t) if t.contains(ADVERTISED) => Body::from(t.replace(ADVERTISED, &me)),
                _ => Body::from(bytes),
            };
            out.body(body).unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn account(url: &str, user: &str) -> AccountConfig {
    AccountConfig {
        name: user.into(),
        address: format!("{user}@example.test"),
        display_name: Some(format!("{user} test")),
        kind: AccountKind::Jmap,
        jmap: Some(JmapConfig {
            session_url: Some(url.to_owned()),
            accept_invalid_certs: false,
        }),
        imap: None,
        smtp: None,
        tls: None,
        username: None,
        password: format!("{{{{secret:{user}_pw}}}}"),
        auth: AuthKind::Basic,
        watch: None,
    }
}

fn registry(url: &str) -> MailRegistry {
    let secrets: HashMap<String, String> = ["alice", "bob"]
        .iter()
        .map(|u| (format!("{u}_pw"), format!("{u}-Tangerine-Quokka-47")))
        .collect();
    MailRegistry::new(
        vec![account(url, "alice"), account(url, "bob")],
        Arc::new(StaticSecrets(secrets)),
        None,
    )
}

async fn wait_for(reg: &MailRegistry, user: &str, subject: &str) -> String {
    for _ in 0..60 {
        let r = tools::search(
            reg,
            SearchArgs {
                account: Some(user.into()),
                query: subject.into(),
                ..SearchArgs::default()
            },
        )
        .await
        .unwrap();
        if let Some(id) = r.1["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["subject"].as_str().is_some_and(|s| s.contains(subject)))
            .and_then(|i| i["id"].as_str())
        {
            return id.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{user} never received `{subject}`");
}

#[tokio::test]
#[ignore = "needs a local Stalwart: see tests/live/README.md"]
async fn jmap_live_send_read_reply_and_file() {
    let reg = registry(&proxy().await);
    for u in ["alice", "bob"] {
        let h = reg.test(u).await;
        assert!(h.ok, "{u}: {h:?}");
    }
    let (_, bob) = reg.backend(Some("bob")).await.unwrap();
    let base = bob.changes(None).await.unwrap();

    let tag = uuid::Uuid::new_v4().simple().to_string();
    let subject = format!("live {tag}");
    let dir = tempfile::tempdir().unwrap();
    // Binary, so it is base64 on the wire and must come back byte for byte (text parts get CRLF).
    let file = dir.path().join("blob.bin");
    let payload: Vec<u8> = (0..=255u8).chain(tag.bytes()).collect();
    std::fs::write(&file, &payload).unwrap();
    let sent = tools::send(
        &reg,
        ComposeArgs {
            account: Some("alice".into()),
            to: vec!["Bob <bob@example.test>".into()],
            subject: subject.clone(),
            text: format!("Hello Bob, token {tag}."),
            html: Some(format!("<p>Hello <b>Bob</b>, token {tag}.</p>")),
            attachments: vec![file.display().to_string()],
            ..ComposeArgs::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(sent["from"], "alice@example.test");

    // Alice's copy is in Sent, not Drafts.
    let (_, alice) = reg.backend(Some("alice")).await.unwrap();
    let alice_sent = alice
        .list("sent", &Filter::default(), &Page::default())
        .await
        .unwrap();
    assert!(
        alice_sent.items.iter().any(|m| m.subject == subject),
        "copy in Sent"
    );

    let id = wait_for(&reg, "bob", &subject).await;
    let read = tools::read(
        &reg,
        ReadArgs {
            account: Some("bob".into()),
            id: id.clone(),
            ..ReadArgs::default()
        },
    )
    .await
    .unwrap();
    assert!(read.0.contains(&format!("token {tag}")), "{}", read.0);
    assert!(read.0.contains("alice test <alice@example.test>"));
    let part = read.1["attachments"][0]["part"]
        .as_str()
        .unwrap()
        .to_owned();
    let saved = tools::attachment(
        &reg,
        tools::AttachmentArgs {
            account: Some("bob".into()),
            id: id.clone(),
            part,
        },
        dir.path(),
    )
    .await
    .unwrap();
    let bytes = std::fs::read(saved["path"].as_str().unwrap()).unwrap();
    assert_eq!(bytes, payload);
    assert_eq!(saved["name"], "blob.bin");

    let ch = bob.changes(Some(&base.new_state)).await.unwrap();
    assert!(ch.created.contains(&id), "changes() sees the new message");

    // Bob replies; Alice gets a threaded answer.
    tools::reply(
        &reg,
        ReplyArgs {
            account: Some("bob".into()),
            id: id.clone(),
            text: "Thanks Alice".into(),
            ..ReplyArgs::default()
        },
    )
    .await
    .unwrap();
    let reply_id = wait_for(&reg, "alice", &format!("Re: {subject}")).await;
    let reply = alice.get(&reply_id).await.unwrap();
    assert!(!reply.in_reply_to.is_empty(), "threaded: {reply:?}");
    assert!(reply.text.unwrap().contains("> Hello Bob"));

    // Flags, move, delete on Bob's copy.
    bob.set_flags(std::slice::from_ref(&id), Some(true), Some(true))
        .await
        .unwrap();
    let m = bob.get(&id).await.unwrap();
    assert!(m.summary.seen && m.summary.flagged);
    bob.set_flags(std::slice::from_ref(&id), None, Some(false))
        .await
        .unwrap();
    assert!(!bob.get(&id).await.unwrap().summary.flagged);
    let archive = bob
        .mailboxes()
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.role.as_deref() == Some("archive"));
    if let Some(a) = archive {
        bob.move_to(std::slice::from_ref(&id), &a.id).await.unwrap();
        assert_eq!(bob.get(&id).await.unwrap().summary.mailbox_ids, vec![a.id]);
    }
    bob.delete(std::slice::from_ref(&id)).await.unwrap();
    let trash = bob
        .list("trash", &Filter::default(), &Page::default())
        .await
        .unwrap();
    assert!(trash.items.iter().any(|m| m.id == id), "in Trash");

    let draft = tools::draft(
        &reg,
        ComposeArgs {
            account: Some("bob".into()),
            subject: format!("draft {tag}"),
            text: "unsent".into(),
            ..ComposeArgs::default()
        },
    )
    .await
    .unwrap();
    let drafts = bob
        .list("drafts", &Filter::default(), &Page::default())
        .await
        .unwrap();
    assert!(
        drafts
            .items
            .iter()
            .any(|m| Some(m.id.as_str()) == draft["draft_id"].as_str())
    );
}
