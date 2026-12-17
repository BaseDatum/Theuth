//! `on: event` routines for new mail: every [`MailNew`] is dispatched to the schedule actor as
//! an inbound event on the reserved endpoint [`ENDPOINT`] with type [`EVENT_TYPE`] and the event
//! JSON as its body, so a routine like
//!
//! ```yaml
//! on:
//!   event: mail
//!   type: mail.new
//!   match: { account: personal, from: { glob: "*@github.com>" } }
//!   pass: [from, subject, id, account]
//! ```
//!
//! runs with the sender's fields in its untrusted `<event>` block (design doc 231 §3) and reads
//! the message with `mail_read`. Matching, `debounce`, `max_per_hour` and pause-all holding are
//! the schedule crate's.

use kameo::actor::ActorRef;
use schedule::{DispatchEvent, EventMatch, InboundEvent, SCHEDULE_ACTOR, Schedule};

use crate::wire::MailNew;

/// The `on.event` endpoint name mail routines use.
pub const ENDPOINT: &str = "mail";
/// The `on.type` of a new message.
pub const EVENT_TYPE: &str = "mail.new";

/// The schedule event for `ev`. `delivery_id` is `<account>:<message id>`, so a redelivery is
/// recognisable; `event_id` is a short stable hash of it.
#[must_use]
pub fn inbound_event(ev: &MailNew) -> InboundEvent {
    let delivery = format!("{}:{}", ev.account, ev.id);
    let hash = platform::sha256::hex(delivery.as_bytes());
    InboundEvent {
        endpoint: ENDPOINT.to_owned(),
        event_type: EVENT_TYPE.to_owned(),
        event_id: format!("mail_{}", &hash[..hash.len().min(26)]),
        delivery_id: delivery,
        received_ms: u64::try_from(ev.received_at.timestamp_millis()).unwrap_or(0),
        body: serde_json::to_value(ev).unwrap_or_default(),
    }
}

/// Dispatch `ev` to matching routines (`dry_run`: report only). `Err` when the schedule actor
/// is not running.
pub async fn dispatch(ev: &MailNew, dry_run: bool) -> Result<Vec<EventMatch>, String> {
    let Some(sched) = ActorRef::<Schedule>::lookup(SCHEDULE_ACTOR).ok().flatten() else {
        return Err("schedule actor is not running".to_owned());
    };
    sched
        .ask(DispatchEvent {
            event: inbound_event(ev),
            dry_run,
            only: None,
        })
        .send()
        .await
        .map_err(|e| format!("schedule dispatch failed: {e}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schedule::event_match::check;
    use schedule::file::{OnEvent, OnEventConfig, StringOrList};

    use super::*;

    fn ev() -> MailNew {
        MailNew {
            account: "personal".into(),
            mailbox: "inbox".into(),
            id: "M42".into(),
            from: "GitHub <noreply@github.com>".into(),
            subject: "[theuth] PR #12 merged".into(),
            received_at: "2026-12-17T08:00:00Z".parse().unwrap(),
        }
    }

    fn on(yaml_match: serde_json::Value, types: Option<&str>) -> OnEvent {
        let r#match: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(yaml_match).unwrap();
        OnEvent::parse(&OnEventConfig {
            event: ENDPOINT.into(),
            r#type: types.map(|t| StringOrList::One(t.into())),
            r#match,
            pass: vec!["from".into(), "subject".into()],
            debounce: None,
            key: None,
            max_per_hour: None,
        })
        .unwrap()
    }

    #[test]
    fn event_shape() {
        let e = inbound_event(&ev());
        assert_eq!(e.endpoint, "mail");
        assert_eq!(e.event_type, "mail.new");
        assert_eq!(e.delivery_id, "personal:M42");
        assert!(e.event_id.starts_with("mail_") && e.event_id.len() == 31);
        assert_eq!(e.event_id, inbound_event(&ev()).event_id, "stable");
        assert_eq!(e.received_ms, 1_797_494_400_000);
        assert_eq!(e.body["type"], "MailNew", "the wire event's own tag");
        assert_eq!(e.body["subject"], "[theuth] PR #12 merged");
    }

    #[test]
    fn routines_match_on_the_mail_new_payload() {
        let e = inbound_event(&ev());
        let ok = |o: &OnEvent| check(o, &e.event_type, &e.body);
        assert_eq!(ok(&on(serde_json::json!({}), Some("mail.new"))), Ok(()));
        assert_eq!(
            ok(&on(
                serde_json::json!({ "account": "personal", "from": { "glob": "*@github.com>" } }),
                Some("mail.new"),
            )),
            Ok(())
        );
        assert_eq!(
            ok(&on(
                serde_json::json!({ "subject": { "glob": "*merged*" }, "mailbox": ["inbox", "work"] }),
                None
            )),
            Ok(())
        );
        assert!(ok(&on(serde_json::json!({ "account": "work" }), None)).is_err());
        assert!(
            ok(&on(
                serde_json::json!({ "from": { "not": ["GitHub <noreply@github.com>"] } }),
                None
            ))
            .is_err()
        );
        assert!(ok(&on(serde_json::json!({}), Some("mail.sent"))).is_err());
    }
}
