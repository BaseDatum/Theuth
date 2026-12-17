//! T-25 contact drops on loopback: two live engines paired as contacts with no export
//! granted either way, each with its file service. A's owner drops a file from the contact
//! card (`contact_send`, no session), B's first-contact hold takes the first `~inbox` post,
//! B's owner allows it, the post becomes an Inbox item whose file saves through the holder's
//! export; then A's agent drops another with `send_message(to: "peer:<B>/~inbox", files)`
//! and reads `consumed`. No chat session appears on B.

use agent::PeerMessageState;
use agent::communication::files::{self as cf, notices::AdmitNotice, service::FileService};
use agent::communication::network::mail::INBOX_ROUTE;
use kameo::actor::ActorRef;
use runtime::SessionId;

use super::*;
use crate::contacts::drops::ContactSend;

/// The notice door of a test engine (drops send none; 199's service needs one).
struct Door(ActorRef<agent::Agents>);

#[async_trait::async_trait]
impl cf::notices::NoticeDoor for Door {
    async fn notice(
        &self,
        session: SessionId,
        id: uuid::Uuid,
        contact: &str,
        text: &str,
    ) -> Result<cf::NoticeAdmission, String> {
        self.0
            .ask(AdmitNotice {
                session,
                id,
                contact: contact.into(),
                text: text.into(),
            })
            .await
            .map_err(|e| e.to_string())
    }

    async fn status(&self, _: SessionId, _: uuid::Uuid) -> Result<cf::NoticeStatus, String> {
        Ok(cf::NoticeStatus::Unknown)
    }
}

async fn service(e: &Engine) -> (Arc<FileService>, tokio_util::sync::CancellationToken) {
    let agents = e.ctx.agents().unwrap();
    let store = agents.ask(agent::DurableStore).await.unwrap();
    let mut svc = FileService::new(
        store,
        e.ctx.rt.data_dir.clone(),
        Some(e.ctx.rt.clone()),
        Arc::new(Door(agents)),
    );
    Arc::get_mut(&mut svc).unwrap().backoff = Duration::from_millis(50);
    let stop = tokio_util::sync::CancellationToken::new();
    svc.start(stop.clone());
    (svc, stop)
}

/// The sessions `agents` lists (a drop must add none on the receiving side).
async fn sessions(agents: &ActorRef<agent::Agents>) -> usize {
    agents
        .ask(agent::ListSessions)
        .await
        .map(|l| l.len())
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drop_with_a_file_is_held_first_then_lands_in_the_inbox_and_the_agent_path_reads_consumed()
 {
    let lan = Lan::default();
    let a = engine_as("a", &lan, true, cfg(600), true).await;
    let b = engine_as("b", &lan, true, cfg(600), true).await;
    let (a_alias, b_alias) = paired(&a, &b).await;
    let (a_agents, b_agents) = (a.ctx.agents().unwrap(), b.ctx.agents().unwrap());
    a.ctx.refresh_offers(&b.eid()).await;
    b.ctx.refresh_offers(&a.eid()).await;
    let takes = |e: &Engine, other: &Engine| {
        e.ctx
            .offers
            .lock()
            .get(&other.eid())
            .is_some_and(|c| c.files)
            .then_some(())
    };
    until("A read B's card (files)", || takes(&a, &b)).await;
    let services = [service(&a).await, service(&b).await];
    let dir = tempfile::tempdir().unwrap();
    let before = sessions(&b_agents).await;

    // The owner's compose on B's card: a file and a line, no session. No export is granted
    // either way, and B never answered for `~inbox`: the first post is held.
    let pdf = dir.path().join("plan.pdf");
    let mut bytes = b"%PDF-1.4\n".to_vec();
    bytes.extend(b"T25-DROP".iter().cycle().take(50_000));
    std::fs::write(&pdf, &bytes).unwrap();
    let sent = a
        .ctx
        .contact_send(ContactSend {
            contact: a_alias.clone(),
            text: "the plan, as promised".into(),
            files: vec![pdf.clone()],
        })
        .await
        .unwrap();
    assert_eq!(sent.state, "held", "{sent:?}");
    assert_eq!(sent.files.len(), 1);
    assert!(
        b.ctx.mail_list(false).await.is_empty(),
        "nothing in the Inbox yet"
    );
    assert_eq!(b.ctx.mail_list(true).await.len(), 1, "one held post");
    let waiting = b.ctx.first_waiting().await;
    assert!(
        waiting
            .iter()
            .any(|w| w.contact == b_alias && w.export == INBOX_ROUTE),
        "{waiting:?}"
    );
    let items = FirstContactItems(Arc::downgrade(&b.ctx)).items().await;
    let hold = items
        .iter()
        .find(|i| i.id == format!("contact_first:{b_alias}:{INBOX_ROUTE}"))
        .expect("the hold is an Inbox item");
    assert_eq!(hold.session, None, "a held post names no chat");

    // B's owner presses Always: the post opens, its file downloads, and later posts from A
    // are no longer held.
    b.ctx
        .first_answer(ContactFirstAnswer {
            contact: b_alias.clone(),
            export: INBOX_ROUTE.into(),
            answer: FirstContact::Allow,
        })
        .await
        .unwrap();
    let mail = eventually("B's post received its file", || {
        let b = b.ctx.clone();
        async move {
            let m = b.mail_list(false).await.into_iter().next()?;
            (m.files.len() == 1 && m.files[0].state == cf::FileState::In(cf::InState::Received))
                .then_some(m)
        }
    })
    .await;
    assert_eq!(mail.text, "the plan, as promised");
    assert_eq!(mail.contact, b_alias);
    let items = FirstContactItems(Arc::downgrade(&b.ctx)).items().await;
    let item = items
        .iter()
        .find(|i| i.id == format!("contact_mail:{b_alias}:{}", mail.id))
        .expect("an Inbox item for the post");
    assert_eq!(item.kind, roster::attention::AttentionKind::ContactMail);
    assert_eq!(
        item.detail.as_deref(),
        Some("the plan, as promised · plan.pdf")
    );

    // Save: the holder's no-clobber export.
    let store = b_agents.ask(agent::DurableStore).await.unwrap();
    let r = cf::holder::render(&store).await;
    let dest = dir.path().join("saved-plan.pdf");
    cf::holder::export(&store, &r, &mail.files[0].id, dest.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    // A's offer reads sent once B's receipt arrived.
    let a_store = a_agents.ask(agent::DurableStore).await.unwrap();
    let offer = sent.files[0].id.clone();
    eventually("A's offer sent", || {
        let s = a_store.clone();
        let id = offer.clone();
        async move {
            s.contact_file(&id)
                .await
                .ok()?
                .filter(|f| f.state == "sent")
        }
    })
    .await;

    // The agent path: `send_message(to: "peer:<B>/~inbox", files)` from one of A's chats. A's
    // outbound outcomes reach the supervisor registered as `AGENT_ACTOR`: A's.
    let _name = supervise(&a_agents).await;
    let chat = a_agents
        .ask(agent::CreateSession {
            options: agent::CreateSessionOptions::default(),
            peer: None,
        })
        .await
        .unwrap()
        .session;
    let to = format!("peer:{a_alias}/{INBOX_ROUTE}");
    let note = dir.path().join("note.txt");
    std::fs::write(&note, b"T25 from the agent").unwrap();
    let staged = cf::send::stage(
        &a_agents,
        chat,
        std::slice::from_ref(&to),
        &[note],
        None,
        "for your inbox",
    )
    .await
    .unwrap();
    let delivered = a_agents
        .ask(agent::supervisor::Deliver {
            from: chat,
            to: to.clone(),
            text: "for your inbox".into(),
            await_reply: false,
            reply_to: None,
            request_id: Some(staged.request_ids[0].clone()),
            admitted: tokio_util::sync::CancellationToken::new(),
        })
        .await
        .unwrap();
    staged.finish().await;
    let mut last = None;
    for _ in 0..600 {
        let r = a_agents
            .ask(agent::GetPeerMessage {
                session: chat,
                id: delivered.receipt.id,
            })
            .await
            .ok();
        let done = r
            .as_ref()
            .is_some_and(|r| r.receipt.state == PeerMessageState::Consumed);
        last = r;
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let last = last.expect("the agent's drop is recorded");
    assert_eq!(
        last.receipt.state,
        PeerMessageState::Consumed,
        "{:?}; held on B: {:?}",
        last.receipt,
        b.ctx.mail_list(true).await
    );
    let second = eventually("B's second post received its file", || {
        let b = b.ctx.clone();
        async move {
            b.mail_list(false).await.into_iter().find(|m| {
                m.text == "for your inbox"
                    && m.files.len() == 1
                    && m.files[0].state == cf::FileState::In(cf::InState::Received)
            })
        }
    })
    .await;
    assert_eq!(second.files[0].name, "note.txt");
    assert_eq!(sessions(&b_agents).await, before, "no chat session on B");

    // Dismiss: the item leaves the Inbox.
    b.ctx
        .ask(
            &b_agents,
            agent::communication::network::mail::MailDismiss(mail.id.clone()),
        )
        .await
        .unwrap();
    assert!(
        b.ctx.mail_list(false).await.iter().all(|m| m.id != mail.id),
        "dismissed"
    );
    for (_, stop) in services {
        stop.cancel();
    }
}
