impl Agents {
    /// Register an exact waiter for message `id` (50 §5.3), bounded per
    /// session and harness.
    pub(crate) fn wait(
        &mut self,
        session: SessionId,
        to: String,
        id: Uuid,
        generation: Generation,
    ) -> Result<oneshot::Receiver<PeerReceipt>, String> {
        if self.waits.len() >= WAITS_PER_HARNESS {
            return Err(format!("busy: {WAITS_PER_HARNESS} replies already awaited"));
        }
        if self.waits.values().filter(|w| w.session == session).count() >= WAITS_PER_SESSION {
            return Err(format!(
                "busy: this session already awaits {WAITS_PER_SESSION} replies"
            ));
        }
        let (tx, rx) = oneshot::channel();
        self.waits.insert(
            id,
            Wait {
                session,
                to,
                tx,
                generation,
                since_ms: Utc::now().timestamp_millis().max(0) as u64,
            },
        );
        Ok(rx)
    }

    /// [`Self::wait`] plus emitting [`AgentEvent::SessionActivityChanged`] on registration.
    async fn wait_and_emit(
        &mut self,
        session: SessionId,
        to: String,
        id: Uuid,
        generation: Generation,
    ) -> Result<oneshot::Receiver<PeerReceipt>, String> {
        let rx = self.wait(session, to, id, generation)?;
        self.emit_activity_changed(session).await;
        Ok(rx)
    }

    /// Hand the answer to the waiter of `original.id` (the awaited message,
    /// already `replied` in the store with the text). `false` when no live
    /// waiter exists: deliver the reply as ordinary input instead.
    pub(crate) fn settle_wait(&mut self, original: &PeerReceipt) -> bool {
        let Some(w) = self.waits.remove(&original.id) else {
            return false;
        };
        self.bound.retain(|_, id| *id != original.id);
        w.tx.send(original.clone()).is_ok()
    }

    /// [`Self::settle_wait`] plus emitting [`AgentEvent::SessionActivityChanged`] for the waiter.
    async fn settle_wait_and_emit(&mut self, original: &PeerReceipt) -> bool {
        let Some(w) = self.waits.remove(&original.id) else {
            return false;
        };
        let session = w.session;
        self.bound.retain(|_, id| *id != original.id);
        let ok = w.tx.send(original.clone()).is_ok();
        self.emit_activity_changed(session).await;
        ok
    }

    /// Expire every wait `pred` selects with a terminal receipt naming
    /// `reason` (never a fake reply or a normal timeout). Returns the sessions
    /// whose waits were expired so async callers can emit activity updates.
    fn expire_waits(&mut self, reason: &str, pred: impl Fn(&Wait) -> bool) -> Vec<SessionId> {
        let gone: Vec<Uuid> = self
            .waits
            .iter()
            .filter(|(_, w)| pred(w))
            .map(|(id, _)| *id)
            .collect();
        let mut sessions = Vec::with_capacity(gone.len());
        for id in gone {
            let w = self.waits.remove(&id).expect("just listed");
            sessions.push(w.session);
            self.bound.retain(|_, b| *b != id);
            let _ = w.tx.send(PeerReceipt {
                id,
                to: w.to,
                state: PeerMessageState::Failed,
                reply_to: None,
                reply: None,
                task_id: None,
                error: Some(reason.to_owned()),
                answered_by: None,
            });
        }
        sessions
    }

}

impl Agents {
    /// Live-waiter derived pending sets for `session` (50 §5.3):
    /// `(awaiting_answer, awaiting_reply)` = received requests whose sender
    /// is blocked on `session`, and `session`'s own sent requests it is
    /// blocked on. Never abandoned oneshots.
    fn pending_requests(&self, session: SessionId) -> (Vec<Uuid>, Vec<Uuid>) {
        let me = format!("session:{session}");
        let mut received = Vec::new();
        let mut sent = Vec::new();
        for (id, w) in &self.waits {
            if w.to == me {
                received.push(*id);
            }
            if w.session == session {
                sent.push(*id);
            }
        }
        (received, sent)
    }
}

