//! Who is viewing (251 §1 Presence): in memory only. Sockets join and leave; the owner gets
//! `chatshare.presence` at most once a second per share, guests get `presence` frames.

use std::collections::{BTreeMap, HashMap, HashSet};

use parking_lot::Mutex;

use crate::model::{ChatSharePresence, ChatShareViewer};

#[derive(Default)]
struct Share {
    session: String,
    /// guest → viewer (sockets counted).
    guests: BTreeMap<String, ChatShareViewer>,
}

/// Presence of every live share.
#[derive(Default)]
pub struct Presence {
    shares: Mutex<HashMap<String, Share>>,
    dirty: Mutex<HashSet<String>>,
}

impl Presence {
    /// A socket of `guest` joined `share`.
    pub fn join(&self, share: &str, session: &str, guest: &str, name: &str, now_ms: u64) {
        let mut shares = self.shares.lock();
        let s = shares.entry(share.to_owned()).or_default();
        s.session = session.to_owned();
        let v = s
            .guests
            .entry(guest.to_owned())
            .or_insert_with(|| ChatShareViewer {
                guest: guest.to_owned(),
                name: name.to_owned(),
                since_ms: now_ms,
                sockets: 0,
            });
        v.sockets += 1;
        v.name = name.to_owned();
        self.dirty.lock().insert(share.to_owned());
    }

    /// A guest renamed themself.
    pub fn rename(&self, share: &str, guest: &str, name: &str) {
        if let Some(v) = self
            .shares
            .lock()
            .get_mut(share)
            .and_then(|s| s.guests.get_mut(guest))
        {
            v.name = name.to_owned();
            self.dirty.lock().insert(share.to_owned());
        }
    }

    /// A socket of `guest` left `share`.
    pub fn leave(&self, share: &str, guest: &str) {
        let mut shares = self.shares.lock();
        if let Some(s) = shares.get_mut(share) {
            if let Some(v) = s.guests.get_mut(guest) {
                v.sockets = v.sockets.saturating_sub(1);
                if v.sockets == 0 {
                    s.guests.remove(guest);
                }
            }
            if s.guests.is_empty() {
                shares.remove(share);
            }
            self.dirty.lock().insert(share.to_owned());
        }
    }

    /// Forget a share (ended).
    pub fn drop_share(&self, share: &str) {
        if self.shares.lock().remove(share).is_some() {
            self.dirty.lock().insert(share.to_owned());
        }
    }

    /// Distinct guests with a socket on `share`.
    pub fn viewers(&self, share: &str) -> u32 {
        self.shares
            .lock()
            .get(share)
            .map_or(0, |s| s.guests.len() as u32)
    }

    /// Sockets on `share`.
    pub fn sockets(&self, share: &str) -> u32 {
        self.shares
            .lock()
            .get(share)
            .map_or(0, |s| s.guests.values().map(|v| v.sockets).sum())
    }

    /// The owner's view of `share` (empty when nobody is there).
    pub fn snapshot(&self, share: &str, session: &str) -> ChatSharePresence {
        let shares = self.shares.lock();
        let viewers: Vec<ChatShareViewer> = shares
            .get(share)
            .map(|s| s.guests.values().cloned().collect())
            .unwrap_or_default();
        ChatSharePresence {
            share: share.to_owned(),
            session: shares
                .get(share)
                .map_or_else(|| session.to_owned(), |s| s.session.clone()),
            count: viewers.len() as u32,
            viewers,
        }
    }

    /// Shares whose presence changed since the last call (the 1/s publisher drains this).
    pub fn take_dirty(&self) -> Vec<String> {
        self.dirty.lock().drain().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_distinct_guests_and_sockets() {
        let p = Presence::default();
        p.join("s", "sess", "g_1", "Ana", 1);
        p.join("s", "sess", "g_1", "Ana", 2);
        p.join("s", "sess", "g_2", "Bo", 3);
        assert_eq!((p.viewers("s"), p.sockets("s")), (2, 3));
        assert_eq!(p.take_dirty(), vec!["s".to_string()]);
        assert!(p.take_dirty().is_empty());
        p.leave("s", "g_1");
        assert_eq!(p.viewers("s"), 2);
        p.leave("s", "g_1");
        let snap = p.snapshot("s", "sess");
        assert_eq!(snap.count, 1);
        assert_eq!(snap.viewers[0].name, "Bo");
        p.drop_share("s");
        assert_eq!(p.viewers("s"), 0);
    }
}
