impl Agents {
    /// The store `id`'s tree lives in: a private member's in-memory store,
    /// else the durable one (51 §4.5).
    pub(crate) fn store_for(&self, id: SessionId) -> &Store {
        self.private_member
            .get(&id)
            .and_then(|root| self.private.get(root))
            .map_or(&self.store, |p| &p.store)
    }

    /// The file capability `id`'s tree runs under.
    fn resources_for(&self, id: SessionId) -> Arc<SessionResources> {
        self.private_member
            .get(&id)
            .and_then(|root| self.private.get(root))
            .map_or_else(|| self.durable_resources.clone(), |p| p.resources.clone())
    }

    fn retention_of(&self, id: SessionId) -> Retention {
        if self.private_member.contains_key(&id) {
            Retention::Private
        } else {
            Retention::Durable
        }
    }

    /// The tool registry, which owns the lifecycle barrier (51 §8.2).
    /// `Ok(None)` only under `cfg(test)`, where no registry runs and the
    /// barrier itself is the tools crate's to test; in a binary a missing
    /// registry makes private mode unavailable.
    fn registry() -> Result<Option<ActorRef<ToolRegistry>>, String> {
        // A name can outlive its actor (another test's registry, or a crashed
        // one); a dead ref would fail every ask with "actor not running".
        match ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
            Ok(Some(reg)) if reg.is_alive() => Ok(Some(reg)),
            _ if cfg!(test) => Ok(None),
            _ => Err("private mode unavailable: tool registry".into()),
        }
    }

    /// Tell the registry (and through it every owner) the current member
    /// set of a private tree; idempotent superset (51 §8.2).
    async fn open_tree(&self, root: SessionId) {
        let Some(p) = self.private.get(&root) else {
            return;
        };
        if let Ok(Some(reg)) = Self::registry() {
            let _ = reg
                .tell(OpenTree(TreeOpened {
                    root,
                    sessions: p.members.clone(),
                    resources: p.resources.clone(),
                }))
                .await;
        }
    }

    /// A fresh private tree around `store` (51 §4.1): scratch dir, next
    /// generation, owner record, registry announcement and the owner watcher.
    /// The root row must already exist in `store`.
    async fn open_private(
        &mut self,
        root: SessionId,
        store: Arc<Store>,
        owner: (String, u64, CancellationToken, String),
        me: ActorRef<Agents>,
    ) -> Result<(), String> {
        let (view, peer, peer_closed, secret) = owner;
        let scratch = Scratch::create().map_err(|e| format!("private scratch: {e}"))?;
        self.generation += 1;
        let generation = self.generation;
        let resources = Arc::new(SessionResources {
            root: scratch.root.clone(),
            retention: Retention::Private,
            generation,
        });
        self.private.insert(
            root,
            PrivateRoot {
                store,
                scratch: Some(scratch),
                owner: PrivateOwner {
                    view,
                    peer,
                    peer_closed,
                    generation,
                    secret,
                },
                resources,
                members: vec![root],
                cancel: CancellationToken::new(),
                closing: false,
            },
        );
        self.private_member.insert(root, root);
        self.open_tree(root).await;
        self.watch_owner(root, me);
        Ok(())
    }

    /// Watch the owner's connection: gone for [`Self::private_grace`] →
    /// [`PrivateExpired`]. The root's `cancel` token ends the watch (rebind,
    /// close), so a stale watcher never fires for a new owner.
    fn watch_owner(&self, root: SessionId, me: ActorRef<Agents>) {
        let Some(p) = self.private.get(&root) else {
            return;
        };
        let (peer, generation) = (p.owner.peer, p.owner.generation);
        let peer_closed = p.owner.peer_closed.clone();
        let watcher = p.cancel.clone();
        let grace = self.private_grace;
        tokio::spawn(async move {
            tokio::select! {
                _ = watcher.cancelled() => return,
                _ = peer_closed.cancelled() => {}
            }
            tokio::select! {
                _ = watcher.cancelled() => return,
                _ = tokio::time::sleep(grace) => {}
            }
            let _ = me
                .tell(PrivateExpired {
                    root,
                    peer,
                    generation,
                })
                .await;
        });
    }

    /// Fork a private member into a new private root for the same owner
    /// (51 §4.1): the copy is made inside the tree's in-memory store, which
    /// the new root then shares; the store closes with its last tree.
    async fn fork_private(
        &mut self,
        root: SessionId,
        m: ForkSession,
        me: ActorRef<Agents>,
    ) -> Result<SessionId, String> {
        let p = self.private.get(&root).ok_or("no such session")?;
        if p.closing {
            return Err("session closing".into());
        }
        let store = p.store.clone();
        let owner = (
            p.owner.view.clone(),
            p.owner.peer,
            p.owner.peer_closed.clone(),
            // Same holder, same lease: the owner already presents this secret.
            p.owner.secret.clone(),
        );
        let id = store
            .fork(m.session, m.through, m.reply)
            .await
            .map_err(|e| e.to_string())?;
        self.open_private(id, store, owner, me).await?;
        Ok(id)
    }

    /// Close a private tree (51 §4.4), linearised in this mailbox: every
    /// member is marked closed and stopped, the generation bumps and
    /// `SessionClosing` goes out; the owners' barrier, the store and the
    /// scratch dir are torn down off-mailbox, answered by [`PrivateClosed`].
    async fn close_private(&mut self, root: SessionId, me: ActorRef<Agents>) {
        let Some(p) = self.private.get_mut(&root) else {
            return;
        };
        if p.closing {
            return;
        }
        p.closing = true;
        p.cancel.cancel();
        self.generation += 1;
        let generation = self.generation;
        let members = p.members.clone();
        let store = p.store.clone();
        let scratch = p.scratch.take();
        let suppressed_ancestors: Vec<SessionId> = if self.has_suppressed_candidates() {
            self.ancestor_chain(root)
                .into_iter()
                .filter(|s| !members.contains(s))
                .collect()
        } else {
            Vec::new()
        };
        for &id in &members {
            self.closing.insert(id);
            self.private_member.remove(&id);
            // Stop control (47 §4.3), then forget: nothing of this tree continues.
            self.ledger.bump(id);
            self.drop_queued(id).await;
            self.ledger.forget(id);
            self.display_activity.forget_session(id);
            self.running.remove(&id);
            self.running_turn_seq.remove(&id);
            self.approvals.remove(&id);
            self.last_stop.remove(&id);
            self.last_input.remove(&id);
            self.owned_children.remove(&id);
            self.caps.remove(&id);
            self.requested_models.remove(&id);
            self.child_delivery.remove(&id);
            self.remote_parent.remove(&id);
            self.attached_terminals.remove(&id);
            self.bound.retain(|(s, _), _| *s != id);
            self.delivered.retain(|(s, _), _| *s != id);
            self.turn_text.retain(|(s, _), _| *s != id);
            if let Some(timer) = self.child_turns.remove(&id).and_then(|ct| ct.timer) {
                timer.abort();
            }
            if let Some(live) = self.sessions.remove(&id) {
                live.actor.tell_cancel(None).await;
                live.actor.kill().await;
            }
            self.endless.detach(id);
            crate::env_hooks::notify_session_ended(id).await;
        }
        if !suppressed_ancestors.is_empty() {
            self.recheck_suppressed_candidates(&suppressed_ancestors)
                .await;
        }
        self.expire_waits("session closed", |w| members.contains(&w.session));
        self.rt
            .publish(AgentEvent::SessionClosing {
                session: root,
                generation,
            })
            .await;
        let registry = Self::registry();
        tokio::spawn(async move {
            let (mut ok, mut detail) = (true, None);
            match registry {
                Ok(Some(reg)) => {
                    let cancel = CancellationToken::new();
                    let barrier = reg.ask(CloseTreeAll(CloseTree {
                        subtree: members.clone(),
                        generation,
                        cancel: cancel.clone(),
                    }));
                    match tokio::time::timeout(CLOSE_TIMEOUT, barrier).await {
                        Ok(Ok(acks)) => {
                            let failed: Vec<String> = acks
                                .iter()
                                .filter(|a| !a.ok)
                                .map(|a| match &a.detail {
                                    Some(d) => format!("{}: {d}", a.owner),
                                    None => a.owner.clone(),
                                })
                                .collect();
                            if !failed.is_empty() {
                                ok = false;
                                detail = Some(failed.join("; "));
                            }
                        }
                        Ok(Err(e)) => {
                            ok = false;
                            detail = Some(format!("close barrier: {e}"));
                        }
                        Err(_) => {
                            cancel.cancel();
                            ok = false;
                            detail = Some("close barrier: timeout".into());
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    ok = false;
                    detail = Some(e);
                }
            }
            // This tree's rows go even when a fork still shares the store;
            // the last tree out closes the pool.
            if let Err(e) = store.delete_session(root).await {
                tracing::warn!(session = %root, "private rows: {e:#}");
            }
            if let Ok(store) = Arc::try_unwrap(store) {
                store.close().await;
            }
            if let Some(scratch) = scratch
                && let Err(e) = scratch.remove()
            {
                ok = false;
                detail = Some(format!("scratch: {e}"));
            }
            let _ = me.tell(PrivateClosed { root, ok, detail }).await;
        });
    }
}

/// Longest `Agents` waits for the owners' close acks before it gives up on
/// them; the registry already times out each participant at 30 s.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(60);

