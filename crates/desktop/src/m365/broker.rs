//! The token cache and its waits (ported from opencalendarcompanion `OwaTokenProvider`'s `Captured`,
//! `Usable`, `Answers` and `SignInWaits`). Pure state: the webview, timers and logging live in `mod.rs`.
//!
//! Two numbers order everything. `epoch` counts page loads: a token from a load that is no longer the
//! current one is never handed out (its account may not be signed in any more). `seq` counts stored
//! tokens: a wait records `seq` when it begins and only a token stored after that answers it, so a token
//! already in the cache (say a photo token OWA sent before the wait) never answers a fresh wait.

use std::collections::HashMap;

use tokio::sync::oneshot;

use super::claims::{Claims, same_tenant};
use super::origins::{AudienceMatch, Cloud};
use super::{Resource, Site};

/// A cached token stops being handed out this long before its own expiry.
pub(crate) const STALE_SECS: i64 = 5 * 60;
/// Expiry assumed for a token whose `exp` cannot be read.
pub(crate) const UNKNOWN_EXPIRY_SECS: i64 = 45 * 60;

/// Why a wait ended without a token; `mod.rs` maps these onto the engine's error kinds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The user has to sign in (or finish signing in); the text says how.
    NotSignedIn(String),
    /// Outlook on the web signed in but never sent a token for this resource.
    Unavailable(Resource),
    Other(String),
}

impl Failure {
    /// The sentence the engine passes on (`failed.message`) and Settings shows.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotSignedIn(m) | Self::Other(m) => m.clone(),
            Self::Unavailable(r) => format!(
                "Signed in to Microsoft 365, but {} never called {} for this account, so theuth has no token for it.",
                if r.site() == Site::Teams {
                    "Teams on the web"
                } else {
                    "Outlook on the web"
                },
                match r {
                    Resource::Graph => "Microsoft Graph",
                    Resource::Outlook => "the Outlook REST API",
                    Resource::Presence => "Teams presence",
                    Resource::Teams => "Substrate (Teams search and meeting files)",
                }
            ),
        }
    }
}

pub(crate) type Reply = Result<Captured, Failure>;

/// One stored token: the bearer value (no `Bearer ` prefix), its expiry (Unix seconds), the origin it
/// was sent to, the page load that produced it and its place among everything stored this session.
#[derive(Clone)]
pub(crate) struct Captured {
    pub token: String,
    pub expires: i64,
    pub origin: String,
    /// `tid:oid` of the token's account, when readable.
    pub account: Option<String>,
    /// Its scopes carry `SubstrateSearch` (the Teams token to keep, [`Capture::KeptPreferred`]).
    pub preferred: bool,
    pub epoch: u64,
    pub seq: u64,
}

impl std::fmt::Debug for Captured {
    /// Never prints the token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Captured")
            .field("expires", &self.expires)
            .field("origin", &self.origin)
            .field("account", &self.account)
            .field("epoch", &self.epoch)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

/// May `c` be handed out at `now` while load `epoch` is current?
pub(crate) fn usable(c: &Captured, epoch: u64, now: i64) -> bool {
    c.epoch == epoch && now < c.expires - STALE_SECS
}

/// Does a token stored as `captured_seq` answer a wait that began at `since_seq`?
pub(crate) fn answers(captured_seq: u64, since_seq: u64) -> bool {
    captured_seq > since_seq
}

struct Wait {
    since: u64,
    senders: Vec<oneshot::Sender<Reply>>,
}

/// What [`Broker::request`] decided.
pub(crate) enum Request {
    /// A cached, usable token.
    Ready(Captured),
    /// Wait on the receiver; `load` is true when nothing else was waiting, so the caller (re)loads OWA.
    Wait {
        rx: oneshot::Receiver<Reply>,
        load: bool,
    },
    Failed(Failure),
}

/// What [`Broker::capture`] did with a token, for the log.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Capture {
    /// Stored as `seq`; `answered` waits were settled with it; `new_user`: its account differs from the last.
    Stored {
        seq: u64,
        answered: usize,
        new_user: bool,
    },
    /// The very token already cached for this load: nothing changes.
    Duplicate,
    /// Issued for another tenant than the session's.
    OtherTenant { pinned: String, tenant: String },
    /// Issued for another user (`oid`) of the session's tenant.
    OtherAccount,
    /// Not a JWT (personal Microsoft accounts send opaque tokens): nothing the engine can use.
    Opaque,
    /// Its audience names another one of our resources.
    WrongAudience,
    /// The very token Microsoft rejected (401) for this resource: never handed out again.
    Rejected,
    /// A Teams token without the `SubstrateSearch` scope while one with it is cached for this load.
    KeptPreferred,
}

#[derive(Default)]
pub(crate) struct Broker {
    tokens: HashMap<Resource, Captured>,
    tenant: Option<String>,
    /// `oid` of the session's account: pinned with the tenant.
    object: Option<String>,
    user: Option<String>,
    /// Page loads per [`Site`].
    epochs: [u64; 2],
    seq: u64,
    /// Per [`Site`]: a token was stored since its current load began.
    captured: [bool; 2],
    waits: HashMap<Resource, Wait>,
    blocked: Option<Failure>,
    /// Per resource, the last token Microsoft rejected.
    rejected: HashMap<Resource, String>,
}

impl Broker {
    pub(crate) fn epoch(&self, site: Site) -> u64 {
        self.epochs[site.idx()]
    }

    fn epoch_of(&self, resource: Resource) -> u64 {
        self.epochs[resource.site().idx()]
    }

    pub(crate) fn tenant(&self) -> Option<&str> {
        self.tenant.as_deref()
    }

    pub(crate) fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    pub(crate) fn captured_since_load(&self, site: Site) -> bool {
        self.captured[site.idx()]
    }

    /// Resources with a token usable now, with their expiry.
    pub(crate) fn usable_tokens(&self, now: i64) -> Vec<(Resource, i64)> {
        let mut v: Vec<_> = self
            .tokens
            .iter()
            .filter(|(r, c)| usable(c, self.epoch_of(**r), now))
            .map(|(r, c)| (*r, c.expires))
            .collect();
        v.sort_by_key(|(r, _)| *r as u8);
        v
    }

    /// Drop waits whose callers have gone (timed out, cancelled).
    fn prune(&mut self) {
        self.waits.retain(|_, w| {
            w.senders.retain(|s| !s.is_closed());
            !w.senders.is_empty()
        });
    }

    /// How many resources of `site` somebody is still waiting for.
    pub(crate) fn pending_on(&mut self, site: Site) -> usize {
        self.prune();
        self.waits.keys().filter(|r| r.site() == site).count()
    }

    /// The resources still waited for, for the log.
    pub(crate) fn pending_resources(&mut self) -> Vec<Resource> {
        self.prune();
        let mut v: Vec<_> = self.waits.keys().copied().collect();
        v.sort_by_key(|r| *r as u8);
        v
    }

    /// A token for `resource`: the cached one when usable, else a wait.
    pub(crate) fn request(&mut self, resource: Resource, now: i64) -> Request {
        if let Some(c) = self.tokens.get(&resource)
            && usable(c, self.epoch_of(resource), now)
        {
            return Request::Ready(c.clone());
        }
        if let Some(why) = &self.blocked {
            return Request::Failed(why.clone());
        }
        let load = self.pending_on(resource.site()) == 0;
        let (tx, rx) = oneshot::channel();
        let since = self.seq;
        self.waits
            .entry(resource)
            .or_insert_with(|| Wait {
                since,
                senders: Vec::new(),
            })
            .senders
            .push(tx);
        Request::Wait { rx, load }
    }

    /// A new page load starts: older tokens stop being usable.
    pub(crate) fn begin_load(&mut self, site: Site) -> u64 {
        self.epochs[site.idx()] += 1;
        self.captured[site.idx()] = false;
        self.epochs[site.idx()]
    }

    /// Offer a token OWA sent for `resource` (already classified by origin). `now` in Unix seconds.
    pub(crate) fn capture(
        &mut self,
        cloud: &Cloud,
        resource: Resource,
        origin: &str,
        token: &str,
        claims: Option<&Claims>,
        now: i64,
    ) -> Capture {
        let Some(claims) = claims else {
            return Capture::Opaque;
        };
        let claims = Some(claims);
        let tenant = claims.and_then(|c| c.tenant.as_deref());
        if !same_tenant(self.tenant.as_deref(), tenant) {
            return Capture::OtherTenant {
                pinned: self.tenant.clone().unwrap_or_default(),
                tenant: tenant.unwrap_or_default().to_owned(),
            };
        }
        if claims.is_some_and(|c| {
            cloud.audience_for(resource, &c.audiences) == AudienceMatch::Contradicts
        }) {
            return Capture::WrongAudience;
        }
        if self.rejected.get(&resource).is_some_and(|r| r == token) {
            return Capture::Rejected;
        }
        let object = claims.and_then(|c| c.object.as_deref());
        if !same_tenant(self.object.as_deref(), object) {
            return Capture::OtherAccount;
        }
        if self.tenant.is_none() {
            self.tenant = tenant.map(str::to_owned);
        }
        if self.object.is_none() {
            self.object = object.map(str::to_owned);
        }
        let mut new_user = false;
        if let Some(user) = claims.and_then(|c| c.user.as_deref())
            && self.user.as_deref() != Some(user)
        {
            self.user = Some(user.to_owned());
            new_user = true;
        }
        let epoch = self.epoch_of(resource);
        if self
            .tokens
            .get(&resource)
            .is_some_and(|c| c.epoch == epoch && c.token == token)
        {
            return Capture::Duplicate;
        }
        // Teams: Substrate serves several APIs; the transcript route wants the `SubstrateSearch` scope.
        if resource == Resource::Teams
            && !claims.is_some_and(Claims::substrate_search)
            && self
                .tokens
                .get(&resource)
                .is_some_and(|c| c.epoch == epoch && c.preferred && usable(c, epoch, now))
        {
            return Capture::KeptPreferred;
        }
        self.seq += 1;
        let seq = self.seq;
        let expires = claims
            .and_then(|c| c.expires)
            .unwrap_or(now + UNKNOWN_EXPIRY_SECS);
        let captured = Captured {
            token: token.to_owned(),
            expires,
            origin: origin.to_owned(),
            account: claims.and_then(Claims::account),
            preferred: claims.is_some_and(Claims::substrate_search),
            epoch,
            seq,
        };
        self.tokens.insert(resource, captured.clone());
        self.captured[resource.site().idx()] = true;
        let mut answered = 0;
        if self
            .waits
            .get(&resource)
            .is_some_and(|w| answers(seq, w.since))
            && let Some(w) = self.waits.remove(&resource)
        {
            for s in w.senders {
                if s.send(Ok(captured.clone())).is_ok() {
                    answered += 1;
                }
            }
        }
        Capture::Stored {
            seq,
            answered,
            new_user,
        }
    }

    /// Drop the cached token for `resource` (the engine got a 401 with it) and refuse that same token
    /// from now on.
    pub(crate) fn invalidate(&mut self, resource: Resource) -> bool {
        match self.tokens.remove(&resource) {
            Some(c) => {
                self.rejected.insert(resource, c.token);
                true
            }
            None => false,
        }
    }

    /// End every wait for a resource of `site` with `failure`.
    pub(crate) fn fail_site(&mut self, site: Site, failure: &Failure) {
        let ours: Vec<Resource> = self
            .waits
            .keys()
            .copied()
            .filter(|r| r.site() == site)
            .collect();
        for r in ours {
            if let Some(w) = self.waits.remove(&r) {
                for s in w.senders {
                    let _ = s.send(Err(failure.clone()));
                }
            }
        }
    }

    /// End every wait with `failure`.
    pub(crate) fn fail_all(&mut self, failure: &Failure) {
        for (_, w) in self.waits.drain() {
            for s in w.senders {
                let _ = s.send(Err(failure.clone()));
            }
        }
    }

    /// `site` signed in but never sent these: end each of its waits with [`Failure::Unavailable`].
    pub(crate) fn give_up(&mut self, site: Site) -> Vec<Resource> {
        let mut gone = Vec::new();
        let ours: Vec<Resource> = self
            .waits
            .keys()
            .copied()
            .filter(|r| r.site() == site)
            .collect();
        for r in ours {
            let Some(w) = self.waits.remove(&r) else {
                continue;
            };
            gone.push(r);
            for s in w.senders {
                let _ = s.send(Err(Failure::Unavailable(r)));
            }
        }
        gone.sort_by_key(|r| *r as u8);
        gone
    }

    /// The sign-in went somewhere we cannot follow: fail all waits and refuse new ones until
    /// [`Self::allow_retry`]. False when already blocked.
    pub(crate) fn block(&mut self, why: Failure) -> bool {
        if self.blocked.is_some() {
            return false;
        }
        self.fail_all(&why);
        self.blocked = Some(why);
        true
    }

    /// An explicit sign-in (Settings › Sign in or Switch account, the Inbox action) lifts [`Self::block`];
    /// the automatic prompts never do.
    pub(crate) fn allow_retry(&mut self) {
        self.blocked = None;
    }

    /// The failure that blocks every request, until [`Self::allow_retry`].
    pub(crate) fn blocked(&self) -> Option<&Failure> {
        self.blocked.as_ref()
    }

    /// Sign out / switch account: forget every token, the tenant and the account.
    pub(crate) fn forget(&mut self, why: &str) {
        self.tokens.clear();
        self.rejected.clear();
        self.tenant = None;
        self.object = None;
        self.user = None;
        self.blocked = None;
        self.fail_all(&Failure::NotSignedIn(why.to_owned()));
    }

    /// What this load produced and what is still missing, for the give-up log line (never a token).
    pub(crate) fn why_gave_up(&mut self, site: Site) -> String {
        let epoch = self.epoch(site);
        let mut produced: Vec<String> = self
            .tokens
            .iter()
            .filter(|(r, c)| r.site() == site && c.epoch == epoch)
            .map(|(r, c)| format!("{} #{}", r.name(), c.seq))
            .collect();
        produced.sort();
        let missing: Vec<&str> = self
            .pending_resources()
            .into_iter()
            .filter(|r| r.site() == site && self.tokens.get(r).is_none_or(|c| c.epoch != epoch))
            .map(Resource::name)
            .collect();
        let produced = if produced.is_empty() {
            "no token at all".to_owned()
        } else {
            produced.join(", ")
        };
        let missing = if missing.is_empty() {
            "everything asked for had arrived".to_owned()
        } else {
            format!("nothing yet for {}", missing.join(", "))
        };
        format!("this load produced {produced}; {missing}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m365::claims::tests::jwt;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000;
    const C: &Cloud = &crate::m365::origins::COMMERCIAL;

    fn claims(tid: &str, exp: i64) -> Claims {
        Claims::read(&jwt(
            json!({ "tid": tid, "exp": exp, "upn": "ada@contoso.test" }),
        ))
        .unwrap()
    }

    fn token(epoch: u64, seq: u64, expires: i64) -> Captured {
        Captured {
            token: "t".into(),
            expires,
            origin: String::new(),
            account: None,
            preferred: false,
            epoch,
            seq,
        }
    }

    #[test]
    fn a_token_that_was_already_there_does_not_answer_a_new_wait() {
        assert!(!answers(1, 1));
        assert!(answers(2, 1));
        assert!(answers(1, 0));
    }

    #[test]
    fn a_token_from_a_superseded_load_is_never_handed_out() {
        let c = token(4, 7, NOW + 20 * 60);
        assert!(!usable(&c, 5, NOW));
        assert!(usable(&c, 4, NOW));
    }

    #[test]
    fn a_token_is_stale_five_minutes_before_its_expiry() {
        let c = token(1, 1, NOW + 4 * 60);
        assert!(!usable(&c, 1, NOW));
        assert!(usable(&c, 1, NOW - 10 * 60));
        assert!(!usable(&token(2, 1, NOW - 60), 2, NOW));
    }

    #[tokio::test]
    async fn a_cached_photo_token_does_not_answer_a_calendar_wait_but_the_next_capture_does() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        let c = claims("tenant-a", NOW + 3600);
        // The photo token arrives (Outlook) and is cached, then becomes unusable by expiry.
        assert!(matches!(
            b.capture(
                C,
                Resource::Outlook,
                "https://x.test",
                "photo",
                Some(&claims("tenant-a", NOW + 100)),
                NOW
            ),
            Capture::Stored {
                seq: 1,
                answered: 0,
                ..
            }
        ));
        let Request::Wait { mut rx, load } = b.request(Resource::Outlook, NOW) else {
            panic!("expected a wait")
        };
        assert!(load);
        assert!(rx.try_recv().is_err());
        // A second caller for another resource joins without a second load.
        let Request::Wait { rx: graph_rx, load } = b.request(Resource::Graph, NOW) else {
            panic!()
        };
        assert!(!load);
        assert_eq!(
            b.capture(
                C,
                Resource::Outlook,
                "https://x.test",
                "calendar",
                Some(&c),
                NOW
            ),
            Capture::Stored {
                seq: 2,
                answered: 1,
                new_user: false
            }
        );
        assert_eq!(rx.await.unwrap().unwrap().token, "calendar");
        assert!(
            matches!(b.request(Resource::Outlook, NOW), Request::Ready(t) if t.token == "calendar")
        );
        assert_eq!(b.pending_on(Site::Outlook), 1);
        drop(graph_rx);
        assert_eq!(b.pending_on(Site::Outlook), 0);
    }

    #[tokio::test]
    async fn a_new_load_makes_cached_tokens_unusable_and_the_next_request_loads_again() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        b.capture(
            C,
            Resource::Graph,
            "https://x.test",
            "g1",
            Some(&claims("t", NOW + 3600)),
            NOW,
        );
        assert!(matches!(b.request(Resource::Graph, NOW), Request::Ready(_)));
        b.begin_load(Site::Outlook);
        let Request::Wait { rx, load } = b.request(Resource::Graph, NOW) else {
            panic!()
        };
        assert!(load);
        // The same token arriving under the new load is a new capture and answers the wait.
        assert!(matches!(
            b.capture(
                C,
                Resource::Graph,
                "https://x.test",
                "g1",
                Some(&claims("t", NOW + 3600)),
                NOW
            ),
            Capture::Stored { answered: 1, .. }
        ));
        assert_eq!(rx.await.unwrap().unwrap().token, "g1");
        assert_eq!(
            b.capture(
                C,
                Resource::Graph,
                "https://x.test",
                "g1",
                Some(&claims("t", NOW + 3600)),
                NOW
            ),
            Capture::Duplicate
        );
    }

    #[test]
    fn invalidate_drops_the_token_and_never_takes_it_back() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        b.capture(
            C,
            Resource::Outlook,
            "https://x.test",
            "o",
            Some(&Claims::default()),
            NOW,
        );
        assert!(b.invalidate(Resource::Outlook));
        assert!(!b.invalidate(Resource::Outlook));
        let Request::Wait {
            rx: _rx,
            load: true,
        } = b.request(Resource::Outlook, NOW)
        else {
            panic!("expected a wait that loads")
        };
        b.begin_load(Site::Outlook);
        // OWA resending the rejected token does not answer the wait; a fresh one does.
        assert_eq!(
            b.capture(
                C,
                Resource::Outlook,
                "https://x.test",
                "o",
                Some(&Claims::default()),
                NOW
            ),
            Capture::Rejected
        );
        assert!(matches!(
            b.capture(
                C,
                Resource::Outlook,
                "https://x.test",
                "o2",
                Some(&Claims::default()),
                NOW
            ),
            Capture::Stored { answered: 1, .. }
        ));
    }

    #[test]
    fn the_first_tenant_pins_the_session() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        let first = b.capture(
            C,
            Resource::Outlook,
            "https://x.test",
            "a",
            Some(&claims("tenant-a", NOW + 3600)),
            NOW,
        );
        assert_eq!(
            first,
            Capture::Stored {
                seq: 1,
                answered: 0,
                new_user: true
            }
        );
        assert_eq!(b.tenant(), Some("tenant-a"));
        assert_eq!(b.user(), Some("ada@contoso.test"));
        assert_eq!(
            b.capture(
                C,
                Resource::Graph,
                "https://x.test",
                "b",
                Some(&claims("tenant-b", NOW + 3600)),
                NOW
            ),
            Capture::OtherTenant {
                pinned: "tenant-a".into(),
                tenant: "tenant-b".into()
            }
        );
        assert!(matches!(
            b.request(Resource::Graph, NOW),
            Request::Wait { .. }
        ));
        // A token without a readable tenant neither pins nor is refused.
        assert!(matches!(
            b.capture(
                C,
                Resource::Graph,
                "https://x.test",
                "c",
                Some(&Claims::default()),
                NOW
            ),
            Capture::Stored { .. }
        ));
        b.forget("signed out");
        assert_eq!(b.tenant(), None);
        assert!(matches!(
            b.capture(
                C,
                Resource::Graph,
                "https://x.test",
                "b",
                Some(&claims("tenant-b", NOW + 3600)),
                NOW
            ),
            Capture::Stored { .. }
        ));
    }

    #[test]
    fn a_token_whose_audience_names_another_resource_is_refused() {
        let mut b = Broker::default();
        let c = Claims::read(&jwt(json!({ "aud": "https://graph.microsoft.com" }))).unwrap();
        assert_eq!(
            b.capture(C, Resource::Outlook, "https://x.test", "x", Some(&c), NOW),
            Capture::WrongAudience
        );
        assert!(matches!(
            b.capture(C, Resource::Graph, "https://x.test", "x", Some(&c), NOW),
            Capture::Stored { .. }
        ));
    }

    #[test]
    fn a_token_without_exp_ages_out() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        b.capture(
            C,
            Resource::Outlook,
            "https://x.test",
            "o",
            Some(&Claims::default()),
            NOW,
        );
        assert!(matches!(
            b.request(
                Resource::Outlook,
                NOW + UNKNOWN_EXPIRY_SECS - STALE_SECS - 1
            ),
            Request::Ready(_)
        ));
        assert!(matches!(
            b.request(Resource::Outlook, NOW + UNKNOWN_EXPIRY_SECS),
            Request::Wait { .. }
        ));
    }

    #[tokio::test]
    async fn block_fails_every_wait_and_refuses_until_an_explicit_retry() {
        let mut b = Broker::default();
        let Request::Wait { rx: a, .. } = b.request(Resource::Outlook, NOW) else {
            panic!()
        };
        let Request::Wait { rx: g, .. } = b.request(Resource::Graph, NOW) else {
            panic!()
        };
        assert!(b.block(Failure::NotSignedIn("unsupported".into())));
        assert!(!b.block(Failure::NotSignedIn("unsupported".into())));
        assert_eq!(
            a.await.unwrap().unwrap_err(),
            Failure::NotSignedIn("unsupported".into())
        );
        assert_eq!(
            g.await.unwrap().unwrap_err(),
            Failure::NotSignedIn("unsupported".into())
        );
        assert!(matches!(
            b.request(Resource::Graph, NOW),
            Request::Failed(Failure::NotSignedIn(_))
        ));
        b.allow_retry();
        assert!(matches!(
            b.request(Resource::Graph, NOW),
            Request::Wait { load: true, .. }
        ));
    }

    #[tokio::test]
    async fn a_loop_block_fails_every_wait_and_refuses_new_ones() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        b.begin_load(Site::Teams);
        let Request::Wait { rx: o, .. } = b.request(Resource::Outlook, NOW) else {
            panic!()
        };
        let Request::Wait { rx: t, .. } = b.request(Resource::Teams, NOW) else {
            panic!()
        };
        let why = Failure::Other("redirected to sso.contoso.test".into());
        assert!(b.block(why.clone()));
        assert_eq!(b.blocked(), Some(&why));
        assert_eq!(o.await.unwrap().unwrap_err(), why);
        assert_eq!(t.await.unwrap().unwrap_err(), why);
        assert_eq!(b.pending_on(Site::Outlook) + b.pending_on(Site::Teams), 0);
        // Nothing loads again (no new wait) until an explicit sign-in.
        for r in [Resource::Graph, Resource::Presence, Resource::Teams] {
            assert!(matches!(b.request(r, NOW), Request::Failed(f) if f == why));
        }
        // A new page load (an automatic prompt reloading) does not lift it either.
        b.begin_load(Site::Outlook);
        assert!(matches!(
            b.request(Resource::Graph, NOW),
            Request::Failed(_)
        ));
        b.allow_retry();
        assert_eq!(b.blocked(), None);
        assert!(matches!(
            b.request(Resource::Graph, NOW),
            Request::Wait { load: true, .. }
        ));
    }

    #[tokio::test]
    async fn a_cancelled_last_wait_leaves_nothing_pending() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        let Request::Wait { rx: first, load } = b.request(Resource::Outlook, NOW) else {
            panic!()
        };
        assert!(load);
        let Request::Wait { rx: second, .. } = b.request(Resource::Outlook, NOW) else {
            panic!()
        };
        drop(first);
        assert_eq!(b.pending_on(Site::Outlook), 1);
        drop(second);
        assert_eq!(b.pending_on(Site::Outlook), 0);
        assert!(b.pending_resources().is_empty());
        // The next request loads again.
        assert!(matches!(
            b.request(Resource::Outlook, NOW),
            Request::Wait { load: true, .. }
        ));
    }

    #[tokio::test]
    async fn giving_up_names_what_never_arrived() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        let Request::Wait { rx, .. } = b.request(Resource::Presence, NOW) else {
            panic!()
        };
        b.capture(
            C,
            Resource::Outlook,
            "https://x.test",
            "o",
            Some(&Claims::default()),
            NOW,
        );
        assert_eq!(
            b.why_gave_up(Site::Outlook),
            "this load produced outlook #1; nothing yet for presence"
        );
        assert_eq!(b.give_up(Site::Outlook), vec![Resource::Presence]);
        assert_eq!(
            rx.await.unwrap().unwrap_err(),
            Failure::Unavailable(Resource::Presence)
        );
        assert_eq!(b.pending_on(Site::Outlook), 0);
    }

    #[test]
    fn the_first_account_pins_the_session_and_opaque_tokens_are_refused() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        let ada = Claims::read(&jwt(json!({ "tid": "t", "oid": "ada" }))).unwrap();
        let bob = Claims::read(&jwt(json!({ "tid": "t", "oid": "bob" }))).unwrap();
        let Capture::Stored { .. } =
            b.capture(C, Resource::Graph, "https://x.test", "a", Some(&ada), NOW)
        else {
            panic!()
        };
        assert_eq!(
            b.capture(C, Resource::Outlook, "https://x.test", "b", Some(&bob), NOW),
            Capture::OtherAccount
        );
        assert_eq!(
            b.capture(
                C,
                Resource::Outlook,
                "https://x.test",
                "EwBopaque",
                None,
                NOW
            ),
            Capture::Opaque
        );
        let Request::Ready(c) = b.request(Resource::Graph, NOW) else {
            panic!()
        };
        assert_eq!(c.account.as_deref(), Some("t:ada"));
    }

    #[tokio::test]
    async fn sites_load_apart_and_teams_keeps_its_substrate_search_token() {
        let mut b = Broker::default();
        b.begin_load(Site::Outlook);
        b.begin_load(Site::Teams);
        b.capture(
            C,
            Resource::Graph,
            "https://x.test",
            "g",
            Some(&claims("t", NOW + 3600)),
            NOW,
        );
        // A Teams reload leaves the Outlook site's tokens usable.
        let Request::Wait { rx, load } = b.request(Resource::Teams, NOW) else {
            panic!()
        };
        assert!(load);
        b.begin_load(Site::Teams);
        assert!(matches!(b.request(Resource::Graph, NOW), Request::Ready(_)));
        let search = Claims::read(&jwt(
            json!({ "tid": "t", "exp": NOW + 3600, "scp": "SubstrateSearch-Internal.ReadWrite" }),
        ))
        .unwrap();
        let other = Claims::read(&jwt(
            json!({ "tid": "t", "exp": NOW + 3600, "scp": "Substrate.Other" }),
        ))
        .unwrap();
        assert!(matches!(
            b.capture(
                C,
                Resource::Teams,
                "https://substrate.office.com",
                "s",
                Some(&search),
                NOW
            ),
            Capture::Stored { answered: 1, .. }
        ));
        assert_eq!(rx.await.unwrap().unwrap().token, "s");
        assert_eq!(
            b.capture(
                C,
                Resource::Teams,
                "https://substrate.office.com",
                "o",
                Some(&other),
                NOW
            ),
            Capture::KeptPreferred
        );
        assert!(matches!(b.request(Resource::Teams, NOW), Request::Ready(c) if c.token == "s"));
        // A Teams wait does not count as an Outlook wait.
        assert_eq!(b.pending_on(Site::Outlook), 0);
    }
}
