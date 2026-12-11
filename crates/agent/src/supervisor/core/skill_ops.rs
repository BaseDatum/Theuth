impl Agents {
    async fn handle_use_skill(
        &mut self,
        m: UseSkill,
        origin: InputOrigin,
    ) -> Result<SessionId, String> {
        // Routed, never a waiter's answer: a skill body is not a reply. The
        // id makes the queue/inject lifecycle visible to UIs (they did not type it).
        // The user asked for it: a fresh request (47 §4.5).
        let sid = m.session.unwrap_or_default();
        self.check_session_project_active(sid).await?;
        let (args, announced_terminals) = self.prepare_attached_terminals(sid, &m.args);
        let text = skills::use_text(&self.skills_dir(), &m.names, &args)?;
        // A routing failure is an `AgentEvent::Error` on `sid`, as before.
        if self
            .input(
                sid,
                Some(InputId::new()),
                text,
                m.files,
                None,
                origin,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await
            .is_ok()
            && !announced_terminals.is_empty()
        {
            self.commit_announced_terminals(sid, &announced_terminals);
        }
        Ok(sid)
    }
}

