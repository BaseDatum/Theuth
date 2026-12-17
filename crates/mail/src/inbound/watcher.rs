//! The inbound service: a supervisor that keeps one watcher task per watched account in step
//! with the live account list, and the per-account check (changes → new messages → `mail.new`
//! events and `on: event` routines). Inbound mail never raises Inbox (Attention) items.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use runtime::Runtime;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::preview::clean;
use super::state::{self, Store};
use super::{WatchConfig, push};
use crate::backend::{MailError, MailResult, MailboxInfo};
use crate::config::AccountConfig;
use crate::registry::{MailRegistry, SecretSource, VaultSecrets};
use crate::wire::MailNew;

/// How often the supervisor re-reads the account list (live `mail_account_put` / `delete`).
const RECONCILE: Duration = Duration::from_secs(15);
/// A wake-up waits this long for more before checking (push often fires per message).
const SETTLE: Duration = Duration::from_millis(1500);
/// Messages received longer ago than this are old mail moved or copied in, not new mail.
const STALE_MS: u64 = 3 * 24 * 3600 * 1000;
/// `changes` pages followed in one check before the rest waits for the next.
const MAX_PAGES: usize = 20;

/// Where inbound output goes. The engine's ([`EngineSink`]) publishes on the bus and dispatches to
/// the schedule actor; tests record.
#[async_trait::async_trait]
pub trait Sink: Send + Sync + 'static {
    /// Publish `mail.new`.
    async fn publish(&self, ev: MailNew);
    /// Run matching `on: event` routines.
    async fn routines(&self, ev: &MailNew);
}

/// The engine's [`Sink`].
pub struct EngineSink(pub Runtime);

#[async_trait::async_trait]
impl Sink for EngineSink {
    async fn publish(&self, ev: MailNew) {
        self.0.publish(ev).await;
    }

    async fn routines(&self, ev: &MailNew) {
        match super::routines::dispatch(ev, false).await {
            Ok(m) => {
                for m in m.iter().filter(|m| m.outcome != "no_match") {
                    tracing::info!(target: "mail", routine = %m.routine, outcome = %m.outcome, "mail.new routine");
                }
            }
            Err(e) => tracing::debug!(target: "mail", "mail.new routines: {e}"),
        }
    }
}

/// The inbound service (one per engine).
pub struct Inbound {
    registry: Arc<MailRegistry>,
    store: Mutex<Store>,
    sink: Arc<dyn Sink>,
    /// Push channels resolve the password themselves; `None` = poll only (tests).
    secrets: Option<Arc<dyn SecretSource>>,
}

/// Start the engine's inbound service: load the state (stripping any legacy pending Attention
/// items left over from older versions) and keep a watcher per watched account until shutdown.
/// Called once by the mail plugin.
pub fn start(rt: &Runtime, registry: Arc<MailRegistry>) {
    let store = Store::load(Some(rt.data_dir.join("mail").join("inbound.json")));
    if store.had_legacy_items() {
        Inbound::save(&store);
    }
    let inbound = Arc::new(Inbound::new(
        registry,
        store,
        Arc::new(EngineSink(rt.clone())),
        Some(Arc::new(VaultSecrets(rt.clone()))),
    ));
    if super::INBOUND.set(inbound.clone()).is_err() {
        return;
    }
    tokio::spawn(inbound.supervise(rt.shutdown.clone()));
}

/// The watched mailbox `mailbox_ids` falls in, as its label (role, else path).
fn watched_label(
    mailbox_ids: &[String],
    boxes: &[MailboxInfo],
    watched: &[String],
) -> Option<String> {
    watched.iter().find_map(|w| {
        let b = resolve(boxes, w)?;
        mailbox_ids
            .contains(&b.id)
            .then(|| b.role.clone().unwrap_or_else(|| b.path.clone()))
    })
}

/// CONTRACT §2 mailbox resolution: id, then path, name, role (case-insensitive).
fn resolve<'a>(boxes: &'a [MailboxInfo], m: &str) -> Option<&'a MailboxInfo> {
    let m = m.trim();
    boxes
        .iter()
        .find(|b| b.id == m)
        .or_else(|| boxes.iter().find(|b| b.path.eq_ignore_ascii_case(m)))
        .or_else(|| boxes.iter().find(|b| b.name.eq_ignore_ascii_case(m)))
        .or_else(|| {
            boxes
                .iter()
                .find(|b| b.role.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(m)))
        })
}

fn ms(t: chrono::DateTime<chrono::Utc>) -> u64 {
    u64::try_from(t.timestamp_millis()).unwrap_or(0)
}

impl Inbound {
    /// A service over `registry` with `store`; `secrets` enables push channels.
    pub fn new(
        registry: Arc<MailRegistry>,
        store: Store,
        sink: Arc<dyn Sink>,
        secrets: Option<Arc<dyn SecretSource>>,
    ) -> Self {
        Self {
            registry,
            store: Mutex::new(store),
            sink,
            secrets,
        }
    }

    fn save(store: &Store) {
        if let Err(e) = store.save() {
            tracing::warn!(target: "mail", "inbound state not saved: {e}");
        }
    }

    /// Keep one watcher per watched account until `stop`.
    async fn supervise(self: Arc<Self>, stop: CancellationToken) {
        let mut running: HashMap<String, (AccountConfig, CancellationToken)> = HashMap::new();
        loop {
            let accounts = self.registry.accounts();
            {
                let names: Vec<String> = accounts.iter().map(|a| a.name.clone()).collect();
                let mut store = self.store.lock();
                if store.retain_accounts(&names) {
                    Self::save(&store);
                }
            }
            running.retain(|name, (cfg, token)| {
                let keep = accounts.iter().any(|a| a == cfg) && WatchConfig::of(cfg).enabled;
                if !keep {
                    tracing::info!(target: "mail", account = %name, "inbound watcher stopped");
                    token.cancel();
                }
                keep
            });
            for a in accounts {
                if running.contains_key(&a.name)
                    || !WatchConfig::of(&a).enabled
                    || a.validate().is_err()
                {
                    continue;
                }
                let token = stop.child_token();
                tracing::info!(target: "mail", account = %a.name, "inbound watcher started");
                tokio::spawn(self.clone().watch(a.clone(), token.clone()));
                running.insert(a.name.clone(), (a, token));
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(RECONCILE) => {}
            }
        }
    }

    /// One account's loop: check, then wait for push, the poll interval or `stop`.
    async fn watch(self: Arc<Self>, account: AccountConfig, stop: CancellationToken) {
        let watch = WatchConfig::of(&account);
        let interval = Duration::from_secs(watch.interval_secs);
        let (wake_tx, mut wake_rx) = mpsc::channel::<()>(1);
        if let Some(secrets) = &self.secrets {
            tokio::spawn(push::run(
                account.clone(),
                secrets.clone(),
                wake_tx,
                stop.clone(),
            ));
        } else {
            drop(wake_tx);
        }
        let mut failures = 0u32;
        loop {
            match self.check(&account, &watch, platform::time::now_ms()).await {
                Ok(_) => failures = 0,
                Err(e) => {
                    if failures == 0 || failures.is_power_of_two() {
                        tracing::warn!(target: "mail", account = %account.name, "inbound check failed: {}", e.user_message());
                    }
                    failures = failures.saturating_add(1);
                    if matches!(e, MailError::Auth(_) | MailError::Network(_)) {
                        self.registry.forget(&account.name).await;
                    }
                }
            }
            let wait = if failures == 0 {
                interval
            } else {
                push::backoff(failures).min(interval)
            };
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
                Some(()) = wake_rx.recv() => {
                    tokio::select! {
                        () = stop.cancelled() => return,
                        () = tokio::time::sleep(SETTLE) => {}
                    }
                }
            }
        }
    }

    /// Read what is new for `account` since its saved state and deliver it; the number of new
    /// messages. The first check (no state) only records the baseline.
    pub async fn check(
        &self,
        account: &AccountConfig,
        watch: &WatchConfig,
        now_ms: u64,
    ) -> MailResult<usize> {
        let name = account.name.as_str();
        let (_, backend) = self.registry.backend(Some(name)).await?;
        let since = self
            .store
            .lock()
            .resume_state(name, &state::identity(account));
        let Some(mut since) = since else {
            let base = backend.changes(None).await?;
            let mut store = self.store.lock();
            store.account(name).state = Some(base.new_state);
            Self::save(&store);
            tracing::info!(target: "mail", account = %name, "inbound baseline recorded");
            return Ok(0);
        };
        let mut created = Vec::new();
        for _ in 0..MAX_PAGES {
            let c = match backend.changes(Some(&since)).await {
                Ok(c) => c,
                Err(MailError::Protocol(m)) if m.contains("cannotCalculateChanges") => {
                    // Too old for the server: start over from now; what arrived meanwhile is
                    // not announced (better than replaying a mailbox).
                    let base = backend.changes(None).await?;
                    let mut store = self.store.lock();
                    store.account(name).state = Some(base.new_state);
                    Self::save(&store);
                    tracing::warn!(target: "mail", account = %name, "inbound state expired on the server; re-baselined");
                    return Ok(0);
                }
                Err(e) => return Err(e),
            };
            created.extend(c.created);
            since = c.new_state;
            if !c.has_more {
                break;
            }
        }
        let mut boxes: Option<Vec<MailboxInfo>> = None;
        let mut fresh = Vec::new();
        let mut skipped = Vec::new();
        for id in created {
            if self.store.lock().account(name).seen.contains(&id) {
                continue;
            }
            let msg = match backend.get(&id).await {
                Ok(m) => m,
                // Gone already (deleted, or moved by a filter on a server whose ids are per
                // mailbox): nothing to announce.
                Err(MailError::NotFound(_)) => {
                    skipped.push(id);
                    continue;
                }
                Err(e) => return Err(e),
            };
            if boxes.is_none() {
                boxes = Some(backend.mailboxes().await?);
            }
            let s = &msg.summary;
            let label = watched_label(
                &s.mailbox_ids,
                boxes.as_deref().unwrap_or_default(),
                &watch.mailboxes,
            );
            let received_ms = ms(s.received_at);
            let (Some(label), false) = (label, received_ms.saturating_add(STALE_MS) < now_ms)
            else {
                skipped.push(id);
                continue;
            };
            let from = s
                .from
                .first()
                .map(crate::Address::display)
                .unwrap_or_default();
            fresh.push(MailNew {
                account: name.to_owned(),
                mailbox: label,
                id: s.id.clone(),
                from: clean(&from, 320),
                subject: clean(&s.subject, 500),
                received_at: s.received_at,
            });
        }
        let delivered = {
            let mut store = self.store.lock();
            let a = store.account(name);
            for id in &skipped {
                a.first_sight(id);
            }
            let mut out = Vec::with_capacity(fresh.len());
            for ev in fresh {
                if !a.first_sight(&ev.id) {
                    continue;
                }
                out.push(ev);
            }
            a.state = Some(since);
            Self::save(&store);
            out
        };
        for ev in &delivered {
            tracing::info!(target: "mail", account = %name, "new mail");
            self.sink.routines(ev).await;
            self.sink.publish(ev.clone()).await;
        }
        Ok(delivered.len())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use chrono::{DateTime, Utc};
    use schedule::event_match::check as match_routine;
    use schedule::file::{OnEvent, OnEventConfig, StringOrList};

    use super::*;
    use crate::backend::{
        AccountHealth, Changes, Draft, Filter, Listing, MailBackend, Message, Page, Summary,
    };
    use crate::config::AccountKind;
    use crate::inbound::routines::{ENDPOINT, inbound_event};
    use crate::{Address, StaticSecrets};

    /// A mailbox whose change log the test appends to.
    #[derive(Default)]
    struct FakeMail {
        log: Mutex<Vec<String>>, // created ids, in order; state = log length
        messages: Mutex<BTreeMap<String, Message>>,
        expire_before: Mutex<usize>,
    }

    impl FakeMail {
        fn deliver(
            &self,
            id: &str,
            mailbox: &str,
            from: &str,
            subject: &str,
            at: DateTime<Utc>,
            seen: bool,
        ) {
            let summary = Summary {
                id: id.into(),
                thread_id: None,
                mailbox_ids: vec![mailbox.into()],
                from: vec![Address::parse(from).unwrap()],
                to: vec![],
                subject: subject.into(),
                received_at: at,
                preview: format!("Hi,\n\tbody of {id}\u{202E} "),
                seen,
                flagged: false,
                has_attachment: false,
                size: 10,
            };
            self.messages.lock().insert(
                id.into(),
                Message {
                    summary,
                    cc: vec![],
                    bcc: vec![],
                    reply_to: vec![],
                    message_id: vec![],
                    in_reply_to: vec![],
                    references: vec![],
                    sent_at: None,
                    headers: vec![],
                    text: None,
                    html_as_text: None,
                    attachments: vec![],
                },
            );
            self.log.lock().push(id.into());
        }
    }

    #[async_trait::async_trait]
    impl MailBackend for FakeMail {
        fn kind(&self) -> AccountKind {
            AccountKind::Jmap
        }
        async fn mailboxes(&self) -> MailResult<Vec<MailboxInfo>> {
            let b = |id: &str, name: &str, role: Option<&str>| MailboxInfo {
                id: id.into(),
                name: name.into(),
                path: name.into(),
                role: role.map(Into::into),
                total: None,
                unread: None,
            };
            Ok(vec![
                b("mb-in", "Inbox", Some("inbox")),
                b("mb-sent", "Sent", Some("sent")),
                b("mb-news", "News", None),
            ])
        }
        async fn list(&self, _: &str, _: &Filter, _: &Page) -> MailResult<Listing> {
            unimplemented!()
        }
        async fn search(&self, _: &str, _: &Page) -> MailResult<Listing> {
            unimplemented!()
        }
        async fn get(&self, id: &str) -> MailResult<Message> {
            self.messages
                .lock()
                .get(id)
                .cloned()
                .ok_or_else(|| MailError::NotFound(id.into()))
        }
        async fn attachment(&self, _: &str, _: &str) -> MailResult<Vec<u8>> {
            unimplemented!()
        }
        async fn send(&self, _: &Draft) -> MailResult<String> {
            unimplemented!()
        }
        async fn save_draft(&self, _: &Draft) -> MailResult<String> {
            unimplemented!()
        }
        async fn move_to(&self, _: &[String], _: &str) -> MailResult<()> {
            unimplemented!()
        }
        async fn set_flags(
            &self,
            _: &[String],
            _: Option<bool>,
            _: Option<bool>,
        ) -> MailResult<()> {
            unimplemented!()
        }
        async fn delete(&self, _: &[String]) -> MailResult<()> {
            unimplemented!()
        }
        async fn changes(&self, since: Option<&str>) -> MailResult<Changes> {
            let log = self.log.lock();
            let Some(since) = since else {
                return Ok(Changes {
                    new_state: log.len().to_string(),
                    ..Changes::default()
                });
            };
            let from: usize = since.parse().unwrap();
            if from < *self.expire_before.lock() {
                return Err(MailError::Protocol(
                    "cannotCalculateChanges: too old".into(),
                ));
            }
            // Two per page, to exercise has_more.
            let to = (from + 2).min(log.len());
            Ok(Changes {
                created: log[from..to].to_vec(),
                updated: vec![],
                destroyed: vec![],
                new_state: to.to_string(),
                has_more: to < log.len(),
            })
        }
        async fn test(&self) -> AccountHealth {
            unimplemented!()
        }
    }

    #[derive(Default)]
    struct Recorder {
        published: Mutex<Vec<MailNew>>,
        routed: Mutex<Vec<MailNew>>,
    }

    #[async_trait::async_trait]
    impl Sink for Recorder {
        async fn publish(&self, ev: MailNew) {
            self.published.lock().push(ev);
        }
        async fn routines(&self, ev: &MailNew) {
            self.routed.lock().push(ev.clone());
        }
    }

    fn account() -> AccountConfig {
        serde_yaml::from_str("name: me\naddress: me@example.com\npassword: \"{{secret:me}}\"\n")
            .unwrap()
    }

    fn setup(path: Option<std::path::PathBuf>, mail: Arc<FakeMail>) -> (Inbound, Arc<Recorder>) {
        let backend: Arc<dyn MailBackend> = mail;
        let registry = MailRegistry::new(
            vec![account()],
            Arc::new(StaticSecrets(HashMap::from([("me".into(), "pw".into())]))),
            None,
        )
        .with_connector(Arc::new(move |_, _| {
            let b = backend.clone();
            Box::pin(async move { Ok(b) })
        }));
        let rec = Arc::new(Recorder::default());
        let sink: Arc<dyn Sink> = rec.clone();
        (
            Inbound::new(Arc::new(registry), Store::load(path), sink, None),
            rec,
        )
    }

    fn now() -> (DateTime<Utc>, u64) {
        let t = Utc::now();
        (t, ms(t))
    }

    #[tokio::test]
    async fn unread_mail_creates_no_attention_item_but_publishes_and_dispatches_routine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        let mail = Arc::new(FakeMail::default());
        let (t, now) = now();
        let (inb, rec) = setup(Some(path.clone()), mail.clone());
        let w = WatchConfig::of(&account());
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 0);

        mail.deliver("m1", "mb-in", "Ann <ann@x.y>", "Lunch?", t, false);
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 1);

        let published = rec.published.lock().clone();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].id, "m1");
        assert_eq!(published[0].account, "me");
        assert_eq!(published[0].mailbox, "inbox");
        assert_eq!(published[0].from, "Ann <ann@x.y>");
        assert_eq!(published[0].subject, "Lunch?");

        let routed = rec.routed.lock().clone();
        assert_eq!(routed, published);
        let ev = inbound_event(&routed[0]);
        let r#match: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({ "from": { "glob": "*@x.y>" } })).unwrap();
        let on = OnEvent::parse(&OnEventConfig {
            event: ENDPOINT.into(),
            r#type: Some(StringOrList::One("mail.new".into())),
            r#match,
            pass: vec!["from".into(), "subject".into()],
            debounce: None,
            key: None,
            max_per_hour: None,
        })
        .unwrap();
        assert_eq!(match_routine(&on, &ev.event_type, &ev.body), Ok(()));

        // No pending Attention items persisted in inbound.json.
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved["accounts"]["me"].get("items").is_none());
        assert!(!saved.to_string().contains("mail:me:m1"));
    }

    #[tokio::test]
    async fn baseline_then_only_new_inbox_mail_is_announced_once() {
        let mail = Arc::new(FakeMail::default());
        let (t, now) = now();
        mail.deliver("old", "mb-in", "A <a@x.y>", "backlog", t, false);
        let (inb, rec) = setup(None, mail.clone());
        let w = WatchConfig::of(&account());
        assert_eq!(
            inb.check(&account(), &w, now).await.unwrap(),
            0,
            "baseline never emits the backlog"
        );
        assert!(rec.published.lock().is_empty());

        mail.deliver("m1", "mb-in", "Ann <ann@x.y>", "Lunch?", t, false);
        mail.deliver("m2", "mb-sent", "Me <me@example.com>", "sent copy", t, true);
        mail.deliver("m3", "mb-news", "N <n@x.y>", "newsletter", t, false);
        mail.deliver(
            "m4",
            "mb-in",
            "Old <o@x.y>",
            "moved in",
            t - chrono::Duration::days(30),
            false,
        );
        mail.deliver("m5", "mb-in", "me@example.com", "note to self", t, false);
        mail.deliver("m6", "mb-in", "R <r@x.y>", "read elsewhere", t, true);
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 3);
        let published: Vec<String> = rec.published.lock().iter().map(|e| e.id.clone()).collect();
        assert_eq!(published, ["m1", "m5", "m6"]);
        assert_eq!(
            *rec.routed.lock(),
            *rec.published.lock(),
            "every mail.new also goes to routines"
        );
        let e = rec.published.lock()[0].clone();
        assert_eq!(
            (
                e.account.as_str(),
                e.mailbox.as_str(),
                e.from.as_str(),
                e.subject.as_str()
            ),
            ("me", "inbox", "Ann <ann@x.y>", "Lunch?")
        );

        // Nothing new: nothing again.
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 0);
        assert_eq!(rec.published.lock().len(), 3);
    }

    #[tokio::test]
    async fn restart_resumes_from_saved_state_without_replaying() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        let mail = Arc::new(FakeMail::default());
        let (t, now) = now();
        let w = WatchConfig::of(&account());
        {
            let (inb, _) = setup(Some(path.clone()), mail.clone());
            inb.check(&account(), &w, now).await.unwrap();
            mail.deliver("m1", "mb-in", "A <a@x.y>", "one", t, false);
            assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 1);
        }
        mail.deliver("m2", "mb-in", "B <b@x.y>", "two", t, false);
        let (inb, rec) = setup(Some(path.clone()), mail.clone());
        assert_eq!(
            inb.check(&account(), &w, now).await.unwrap(),
            1,
            "mail that arrived while down is new"
        );
        assert_eq!(rec.published.lock()[0].id, "m2");

        // A server that replays an id (re-baseline, duplicate push) does not re-emit.
        mail.log.lock().push("m2".into());
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn old_inbound_json_with_pending_items_loads_and_resumes_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mail = Arc::new(FakeMail::default());
        let (t, now) = now();
        mail.deliver("m1", "mb-in", "A <a@x.y>", "old unread", t, false);
        let legacy = serde_json::json!({
            "accounts": {
                "me": {
                    "identity": state::identity(&account()),
                    "state": "1",
                    "seen": ["m1"],
                    "items": [{
                        "key": "mail:me:m1",
                        "account": "me",
                        "messages": [],
                        "count": 1,
                        "start_ms": 1,
                        "at_ms": 1
                    }]
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        mail.deliver("m2", "mb-in", "B <b@x.y>", "fresh", t, false);
        let (inb, rec) = setup(Some(path.clone()), mail.clone());
        let w = WatchConfig::of(&account());
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 1);
        assert_eq!(rec.published.lock()[0].id, "m2");
        assert_eq!(rec.routed.lock()[0].id, "m2");
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved["accounts"]["me"].get("items").is_none());
    }

    #[tokio::test]
    async fn expired_state_rebaselines_quietly() {
        let mail = Arc::new(FakeMail::default());
        let (t, now) = now();
        let (inb, rec) = setup(None, mail.clone());
        let w = WatchConfig::of(&account());
        inb.check(&account(), &w, now).await.unwrap();
        mail.deliver("m1", "mb-in", "A <a@x.y>", "lost", t, false);
        *mail.expire_before.lock() = 1;
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 0);
        mail.deliver("m2", "mb-in", "A <a@x.y>", "after", t, false);
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 1);
        assert_eq!(rec.published.lock()[0].id, "m2");
    }

    #[tokio::test]
    async fn a_burst_of_more_than_ten_creates_no_attention_item_and_publishes_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        let mail = Arc::new(FakeMail::default());
        let (t, now) = now();
        let (inb, rec) = setup(Some(path.clone()), mail.clone());
        let mut w = WatchConfig::of(&account());
        w.mailboxes = vec!["inbox".into(), "News".into()];
        inb.check(&account(), &w, now).await.unwrap();
        for i in 0..12 {
            mail.deliver(
                &format!("m{i}"),
                if i % 2 == 0 { "mb-in" } else { "mb-news" },
                "A <a@x.y>",
                "s",
                t,
                false,
            );
        }
        assert_eq!(inb.check(&account(), &w, now).await.unwrap(), 12);
        assert_eq!(rec.published.lock().len(), 12);
        assert_eq!(rec.routed.lock().len(), 12);
        assert_eq!(
            rec.published.lock()[1].mailbox,
            "News",
            "a mailbox without a role is labelled by path"
        );
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved["accounts"]["me"].get("items").is_none());
        assert!(!saved.to_string().contains("mail-burst:"));
    }

    #[test]
    fn mailbox_resolution_follows_the_contract_order() {
        let b = |id: &str, path: &str, role: Option<&str>| MailboxInfo {
            id: id.into(),
            name: path.rsplit('/').next().unwrap().into(),
            path: path.into(),
            role: role.map(Into::into),
            total: None,
            unread: None,
        };
        let boxes = [
            b("1", "INBOX", Some("inbox")),
            b("2", "Work/Inbox", None),
            b("3", "Archive", Some("archive")),
        ];
        assert_eq!(resolve(&boxes, "2").unwrap().id, "2");
        assert_eq!(
            resolve(&boxes, "inbox").unwrap().id,
            "1",
            "path before name"
        );
        assert_eq!(resolve(&boxes, "work/inbox").unwrap().id, "2");
        assert_eq!(resolve(&boxes, "ARCHIVE").unwrap().id, "3");
        assert!(resolve(&boxes, "nope").is_none());
        let watched = vec!["Work/Inbox".to_owned()];
        assert_eq!(
            watched_label(&["2".into()], &boxes, &watched).as_deref(),
            Some("Work/Inbox")
        );
        assert_eq!(watched_label(&["1".into()], &boxes, &watched), None);
    }

    /// Stalwart advertises `https://mail.example.test` in its session (API and EventSource
    /// URLs); this loopback proxy rewrites that to itself and streams `text/event-stream`
    /// bodies through unbuffered so push works (`tests/jmap_live.rs` buffers, which SSE can't).
    async fn live_proxy(upstream: String) -> String {
        use axum::body::{Body, to_bytes};
        use axum::http::{Request, Response};
        const ADVERTISED: &str = "https://mail.example.test";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let me = base.clone();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let app = axum::Router::new().fallback(move |req: Request<Body>| {
            let (client, me, upstream) = (client.clone(), me.clone(), upstream.clone());
            async move {
                let (parts, body) = req.into_parts();
                let body = to_bytes(body, usize::MAX).await.unwrap();
                let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str());
                let mut rb = client.request(parts.method, format!("{upstream}{pq}"));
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
                let sse = up
                    .headers()
                    .get("content-type")
                    .is_some_and(|c| c.as_bytes().starts_with(b"text/event-stream"));
                if sse {
                    return out.body(Body::from_stream(up.bytes_stream())).unwrap();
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

    /// Live, against the throwaway Stalwart of `tests/live/README.md` (alice sends, bob is
    /// watched with push and a 60 s poll fallback): `mail.new` must publish well before the poll
    /// would. `cargo test -p mail -- --ignored inbound_live`;
    /// `MAIL_LIVE_JMAP_URL` overrides `http://127.0.0.1:18481`.
    #[tokio::test]
    #[ignore = "needs a local Stalwart: see tests/live/README.md"]
    async fn inbound_live_send_then_event_publishes() {
        let upstream = std::env::var("MAIL_LIVE_JMAP_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:18481".into());
        let url = live_proxy(upstream).await;
        let jmap_account = |name: &str| -> AccountConfig {
            serde_yaml::from_str(&format!(
                "name: {name}\naddress: {name}@example.test\nkind: jmap\njmap: {{ session_url: \"{url}\" }}\n\
                 password: \"{{{{secret:{name}}}}}\"\nwatch: {{ enabled: true, interval_secs: 60 }}\n"
            ))
            .unwrap()
        };
        let receiver = "bob@example.test".to_owned();
        let secrets: Arc<dyn SecretSource> = Arc::new(StaticSecrets(HashMap::from([
            ("bob".into(), "bob-Tangerine-Quokka-47".into()),
            ("alice".into(), "alice-Tangerine-Quokka-47".into()),
        ])));
        let registry = Arc::new(MailRegistry::new(
            vec![jmap_account("bob"), jmap_account("alice")],
            secrets.clone(),
            None,
        ));
        let rec = Arc::new(Recorder::default());
        let sink: Arc<dyn Sink> = rec.clone();
        let inb = Arc::new(Inbound::new(
            registry.clone(),
            Store::load(None),
            sink,
            Some(secrets),
        ));
        let bob = registry.account(Some("bob")).unwrap();
        let w = WatchConfig::of(&bob);
        assert_eq!(
            inb.check(&bob, &w, platform::time::now_ms()).await.unwrap(),
            0,
            "baseline"
        );
        let stop = CancellationToken::new();
        tokio::spawn(inb.clone().watch(bob.clone(), stop.clone()));
        tokio::time::sleep(Duration::from_secs(3)).await; // let the push channel connect

        let subject = format!("inbound live {}", platform::time::now_ms());
        let (_, alice) = registry.backend(Some("alice")).await.unwrap();
        alice
            .send(&Draft {
                to: vec![Address::new(receiver.clone())],
                subject: subject.clone(),
                text: "Hello from the inbound live test.".into(),
                ..Draft::default()
            })
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
        let ev = loop {
            if let Some(e) = rec
                .published
                .lock()
                .iter()
                .find(|e| e.subject == subject && e.mailbox == "inbox")
                .cloned()
            {
                break e;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no mail.new event within 40 s (push not working?)"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        stop.cancel();
        assert_eq!(ev.account, "bob");
    }
}
