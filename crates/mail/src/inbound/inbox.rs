//! Pending Attention items of one account: one item per new message, deduped by id; more than
//! [`BURST_MAX`] arrivals within [`BURST_WINDOW_MS`] collapse into one burst item that keeps
//! absorbing arrivals while they keep coming. Items leave after [`ITEM_TTL_MS`], when handed to
//! an agent, or when the account stops being watched.

use std::collections::BTreeMap;

use roster::attention::{AttentionAction, AttentionItem, AttentionKind};

use super::state::{Brief, Pending};

/// More arrivals than this within [`BURST_WINDOW_MS`] collapse into one item.
pub const BURST_MAX: usize = 10;
/// The burst window.
pub const BURST_WINDOW_MS: u64 = 60_000;
/// Messages a burst item lists (it still counts the rest).
pub const BURST_KEEP: usize = 50;
/// How long an item stays in the inbox.
pub const ITEM_TTL_MS: u64 = 3 * 24 * 3600 * 1000;
/// Items kept per account; the oldest fall off.
pub const MAX_ITEMS: usize = 50;

/// The item id of message `id` in `account`.
#[must_use]
pub fn key(account: &str, id: &str) -> String {
    format!("mail:{account}:{id}")
}

fn burst_key(account: &str, start_ms: u64) -> String {
    format!("mail-burst:{account}:{start_ms}")
}

/// What [`add`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    /// Already pending (same message id).
    Duplicate,
    /// A new single-message item.
    Single,
    /// Absorbed into (or started) the burst item with this key.
    Burst(String),
}

/// Add one arrival at `now_ms` to `items` (one account's, oldest first).
pub fn add(items: &mut Vec<Pending>, account: &str, b: Brief, now_ms: u64) -> Added {
    let k = key(account, &b.id);
    if items
        .iter()
        .any(|p| p.key == k || p.messages.iter().any(|m| m.id == b.id))
    {
        return Added::Duplicate;
    }
    let since = now_ms.saturating_sub(BURST_WINDOW_MS);
    // A running burst keeps absorbing while arrivals keep coming within the window.
    if let Some(p) = items
        .iter_mut()
        .rev()
        .find(|p| p.is_burst() && p.at_ms >= since)
    {
        if p.messages.len() < BURST_KEEP {
            p.messages.push(b);
        }
        p.count = p.count.saturating_add(1);
        p.at_ms = now_ms;
        return Added::Burst(p.key.clone());
    }
    let recent = items
        .iter()
        .filter(|p| !p.is_burst() && p.start_ms >= since)
        .count();
    if recent < BURST_MAX {
        items.push(Pending {
            key: k,
            account: account.to_owned(),
            messages: vec![b],
            count: 1,
            start_ms: now_ms,
            at_ms: now_ms,
        });
        cap(items);
        return Added::Single;
    }
    // The (BURST_MAX + 1)th arrival in a minute: fold the window's singles and it into one item.
    let (mut window, rest): (Vec<Pending>, Vec<Pending>) = std::mem::take(items)
        .into_iter()
        .partition(|p| !p.is_burst() && p.start_ms >= since);
    *items = rest;
    window.sort_by_key(|p| p.start_ms);
    let start_ms = window.first().map_or(now_ms, |p| p.start_ms);
    let mut messages: Vec<Brief> = window.into_iter().flat_map(|p| p.messages).collect();
    messages.push(b);
    let count = u32::try_from(messages.len()).unwrap_or(u32::MAX);
    messages.truncate(BURST_KEEP);
    let key = burst_key(account, start_ms);
    items.push(Pending {
        key: key.clone(),
        account: account.to_owned(),
        messages,
        count,
        start_ms,
        at_ms: now_ms,
    });
    cap(items);
    Added::Burst(key)
}

fn cap(items: &mut Vec<Pending>) {
    if items.len() > MAX_ITEMS {
        items.sort_by_key(|p| p.at_ms);
        let drop = items.len() - MAX_ITEMS;
        items.drain(..drop);
    }
}

/// Drop items older than [`ITEM_TTL_MS`]; `true` when any left.
pub fn prune(items: &mut Vec<Pending>, now_ms: u64) -> bool {
    let before = items.len();
    items.retain(|p| p.at_ms.saturating_add(ITEM_TTL_MS) > now_ms);
    before != items.len()
}

/// Action id: show the whole message (`mail_inbound_message`).
pub const ACTION_OPEN: &str = "open";
/// Action id: start a session that drafts a reply (`mail_inbound_handoff`, intent `reply`).
pub const ACTION_REPLY: &str = "reply";
/// Action id: start a session that handles the message(s) (`mail_inbound_handoff`).
pub const ACTION_HAND: &str = "hand";

fn action(id: &str, label: &str, method: &str, params: &[(&str, &str)]) -> AttentionAction {
    AttentionAction {
        id: id.to_owned(),
        label: label.to_owned(),
        method: method.to_owned(),
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    }
}

/// The sender's display name, else the address.
fn sender_name(from: &str) -> &str {
    match from.rsplit_once(" <") {
        Some((name, _)) if !name.trim().is_empty() => name.trim(),
        _ => from.trim_start_matches('<').trim_end_matches('>'),
    }
}

/// The Attention item for `p`. Every text field is already cleaned (untrusted) text.
#[must_use]
pub fn attention_item(p: &Pending) -> AttentionItem {
    let item = |title: String, detail: String| {
        AttentionItem::new(
            p.key.clone(),
            AttentionKind::Mail,
            title,
            Some(detail),
            p.at_ms,
        )
    };
    if p.is_burst() {
        let mut lines: Vec<String> = p
            .messages
            .iter()
            .take(5)
            .map(|m| {
                let subject = if m.subject.is_empty() {
                    "(no subject)"
                } else {
                    &m.subject
                };
                format!("{} — {subject}", sender_name(&m.from))
            })
            .collect();
        let shown = u32::try_from(lines.len()).unwrap_or(0);
        if p.count > shown {
            lines.push(format!("and {} more", p.count - shown));
        }
        let params = [("item", p.key.as_str()), ("intent", "triage")];
        return AttentionItem {
            waiting_since_ms: None,
            expires_ms: Some(p.at_ms.saturating_add(ITEM_TTL_MS)),
            why_here: Some(format!(
                "{} new emails in {} within a minute",
                p.count, p.account
            )),
            actions: vec![action(
                ACTION_HAND,
                "Hand to agent",
                "mail_inbound_handoff",
                &params,
            )],
            ..item(
                format!("{} new emails · {}", p.count, p.account),
                lines.join("\n"),
            )
        };
    }
    let m = &p.messages[0];
    let subject = if m.subject.is_empty() {
        "(no subject)"
    } else {
        &m.subject
    };
    let detail = if m.preview.is_empty() {
        format!("{} · {}", m.from, p.account)
    } else {
        m.preview.clone()
    };
    AttentionItem {
        waiting_since_ms: None,
        expires_ms: Some(p.at_ms.saturating_add(ITEM_TTL_MS)),
        why_here: Some(format!("new email in {} · {}", p.account, m.mailbox)),
        actions: vec![
            action(
                ACTION_OPEN,
                "Open",
                "mail_inbound_message",
                &[("item", &p.key)],
            ),
            action(
                ACTION_REPLY,
                "Reply",
                "mail_inbound_handoff",
                &[("item", &p.key), ("intent", "reply")],
            ),
            action(
                ACTION_HAND,
                "Hand to agent",
                "mail_inbound_handoff",
                &[("item", &p.key), ("intent", "handle")],
            ),
        ],
        ..item(format!("{} · {subject}", sender_name(&m.from)), detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brief(id: &str, at: u64) -> Brief {
        Brief {
            id: id.into(),
            mailbox: "inbox".into(),
            from: format!("Sender {id} <{id}@x.y>"),
            subject: format!("subject {id}"),
            preview: format!("preview {id}"),
            received_ms: at,
            arrived_ms: at,
        }
    }

    #[test]
    fn dedupes_by_message_id() {
        let mut items = Vec::new();
        assert_eq!(
            add(&mut items, "me", brief("m1", 1_000), 1_000),
            Added::Single
        );
        assert_eq!(
            add(&mut items, "me", brief("m1", 2_000), 2_000),
            Added::Duplicate
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, "mail:me:m1");
    }

    #[test]
    fn ten_a_minute_stay_single_the_eleventh_collapses_all() {
        let mut items = Vec::new();
        let t0 = 1_000_000;
        for i in 0..BURST_MAX {
            let r = add(
                &mut items,
                "me",
                brief(&format!("m{i}"), t0),
                t0 + i as u64 * 1000,
            );
            assert_eq!(r, Added::Single);
        }
        assert_eq!(items.len(), BURST_MAX);
        let Added::Burst(k) = add(&mut items, "me", brief("m10", t0), t0 + 30_000) else {
            panic!("the 11th arrival in a minute collapses")
        };
        assert_eq!(k, format!("mail-burst:me:{t0}"));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].count, 11);
        assert_eq!(items[0].messages[0].id, "m0");
        // Arrivals keep landing in it while they come within a minute of the last one.
        assert_eq!(
            add(&mut items, "me", brief("m11", t0), t0 + 85_000),
            Added::Burst(k.clone())
        );
        assert_eq!(
            add(&mut items, "me", brief("m10", t0), t0 + 86_000),
            Added::Duplicate
        );
        assert_eq!(items[0].count, 12);
        // A quiet minute later a message is its own item again.
        assert_eq!(
            add(&mut items, "me", brief("m12", t0), t0 + 200_000),
            Added::Single
        );
        assert_eq!(items.len(), 2);

        let a = attention_item(&items[0]);
        assert_eq!(a.kind, AttentionKind::Mail);
        assert_eq!(a.title, "12 new emails · me");
        let detail = a.detail.unwrap();
        assert!(detail.starts_with("Sender m0 — subject m0\n"), "{detail}");
        assert!(detail.ends_with("and 7 more"), "{detail}");
        assert_eq!(a.actions.len(), 1);
        assert_eq!(a.actions[0].params["intent"], "triage");
    }

    #[test]
    fn spread_out_mail_never_collapses() {
        let mut items = Vec::new();
        for i in 0..30u64 {
            assert_eq!(
                add(&mut items, "me", brief(&format!("m{i}"), 0), i * 7_000),
                Added::Single
            );
        }
        assert_eq!(items.len(), 30);
        assert!(items.iter().all(|p| !p.is_burst()));
    }

    #[test]
    fn bursts_are_per_account_list_and_capped() {
        let mut items = Vec::new();
        for i in 0..(BURST_KEEP as u64 + 20) {
            add(&mut items, "me", brief(&format!("m{i}"), 0), 5_000 + i);
        }
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].count, BURST_KEEP as u32 + 20);
        assert_eq!(items[0].messages.len(), BURST_KEEP);
    }

    #[test]
    fn items_expire_and_are_capped() {
        let mut items = Vec::new();
        for i in 0..(MAX_ITEMS as u64 + 5) {
            add(
                &mut items,
                "me",
                brief(&format!("m{i}"), 0),
                i * BURST_WINDOW_MS,
            );
        }
        assert_eq!(items.len(), MAX_ITEMS);
        assert_eq!(items[0].messages[0].id, "m5");
        let last = items.last().unwrap().at_ms;
        assert!(!prune(&mut items, last + 1));
        assert!(prune(&mut items, last + ITEM_TTL_MS));
        assert!(items.is_empty());
    }

    #[test]
    fn single_item_shape() {
        let mut items = Vec::new();
        add(&mut items, "me", brief("m1", 10), 10);
        let a = attention_item(&items[0]);
        assert_eq!(a.id, "mail:me:m1");
        assert_eq!(a.title, "Sender m1 · subject m1");
        assert_eq!(a.detail.as_deref(), Some("preview m1"));
        assert_eq!(a.expires_ms, Some(10 + ITEM_TTL_MS));
        let ids: Vec<&str> = a.actions.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, [ACTION_OPEN, ACTION_REPLY, ACTION_HAND]);
        assert!(a.actions.iter().all(|x| x.params["item"] == "mail:me:m1"));
        assert_eq!(sender_name("a@b.c"), "a@b.c");
        assert_eq!(sender_name("<a@b.c>"), "a@b.c");
    }
}
