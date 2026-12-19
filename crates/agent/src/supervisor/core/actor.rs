impl Agents {
    /// Resolve a config/row id; on failure keep it raw and carry the message
    /// for the session's next round to surface.
    fn resolve_model(&self, id: &str) -> (Resolved, Option<String>) {
        match self.catalog.resolve(id, &*self.configured) {
            Ok(r) => (r, None),
            Err(e) => (
                Resolved {
                    id: id.to_owned(),
                    genai: id.to_owned(),
                    provider: None,
                    model: None,
                },
                Some(e),
            ),
        }
    }

}

impl Agents {
    /// Make `id`'s persisted lineage known to the policy (50 §2.1: ancestry
    /// checks use stored topology, so a lazily resumed or freshly created
    /// row never routes with a dangling link). Idempotent; a row that cannot
    /// be read stays unknown and every route for it fails closed.
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    pub(crate) fn mirror(&mut self, id: SessionId) -> futures::future::BoxFuture<'_, ()> {
        Box::pin(async move {
            let root = self.communication.0.read().root_of(id);
            match root {
                Err(_) => {
                    let lineage = self.store.lineage(id).await;
                    self.apply_lineage(id, lineage);
                }
                Ok(root) => self.refresh_root(root).await,
            }
            self.sync_opt_out(id).await;
        })
    }

    /// 183 §6.6: a known root owned by another engine changed its scope or alias there (a
    /// replicated row): the live policy follows, so a scope flipped on B reaches A's routes.
    /// A root of ours is the policy's own (`SetPeerScope` writes both); one whose row agrees
    /// is left alone.
    async fn refresh_root(&mut self, root: SessionId) {
        if self.remote_owner(root).await.is_none() {
            return;
        }
        let Ok(Some((scope, alias))) = self.store.root_scope(root).await else {
            return;
        };
        let changed = {
            let p = self.communication.0.read();
            match p.state(Some(root)) {
                Ok(s) if s.scope == scope && s.alias == alias => return,
                Ok(s) => s.scope != scope,
                Err(_) => return,
            }
        };
        let _ = self
            .revoking(|p| p.set_scope(root, scope, Some(alias.unwrap_or_default())))
            .await;
        if changed {
            self.expire_waits("scope changed", |w| !w.generation.live());
            // Boxed: the revoke path can reach `mirror` again (an intake spawning an actor).
            Box::pin(self.network_revoked(Some(root), "scope changed")).await;
        }
        self.communication_changed(Some(root)).await;
    }

}

impl Agents {
    /// A session-scoped failure outside any turn: recorded behind the last
    /// visible message (history replaces live rows on reload), then published.
    /// A closed private id has no row anywhere and gets none (51 §4.4).
    async fn error(&self, session: SessionId, message: String) {
        if !self.closing.contains(&session)
            && let Err(e) = self
                .store_for(session)
                .record_error(session, &message)
                .await
        {
            tracing::warn!(session = %session, "record_error: {e:#}");
        }
        self.rt
            .publish(AgentEvent::Error {
                session,
                turn: None,
                message,
            })
            .await;
    }

    /// The live (or resumed) actor for `session`, with the lookup error as the
    /// caller's `Err` string. `pub(crate)` for `notebook_context::WakeSession` (144 §4.3).
    pub(crate) async fn actor(&mut self, session: SessionId) -> Result<LiveActor, String> {
        self.session(Some(session), None, None, (None, None))
            .await
            .map(|(_, actor)| actor)
            .map_err(|e| format!("{e:#}"))
    }

    /// The live actor for `session`, if any; a session with no actor has nothing queued.
    fn live(&self, session: SessionId) -> Option<&LiveActor> {
        self.sessions
            .get(&session)
            .filter(|l| l.actor.is_alive())
            .map(|l| &l.actor)
    }

    /// Wall deadline of one peer-triggered request scope (50 §8).
    pub(crate) fn request_deadline(&self) -> Duration {
        Duration::from_secs(self.cfg.subagents.max_runtime_secs)
    }

    /// Known vault values become placeholders (50 §9) before any peer
    /// persistence, event or transport; unknown literals cannot be detected.
    pub(crate) fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self.auth.vault() {
            Some(v) => Cow::Owned(v.redact(text).into_owned()),
            None => Cow::Borrowed(text),
        }
    }

}

