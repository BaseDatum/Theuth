//! Session-level parallel stream lifecycle on [`Agents`] (design doc 238, generalized to any
//! log-mode session).
//!
//! Both Roster desk streams and ordinary log-mode chat streams share the same fork core,
//! stream registry (`crate::streams::StreamRegistry`), notice formatting, sibling-note fan-out,
//! and stream-end archival / shared-ledger / `<stream sN done>` delivery.

use super::*;

impl Agents {
    /// Direct session USD spend for computing stream-end cost deltas.
    pub(crate) async fn session_cost_usd_direct(&self, session: SessionId) -> f64 {
        let Ok(Some(cost)) = self.store_for(session).session_cost(session).await else {
            return 0.0;
        };
        let usd = |v: &[crate::cost::Money]| -> u64 {
            v.iter()
                .filter(|m| m.currency.eq_ignore_ascii_case("USD"))
                .map(|m| m.nanos)
                .sum()
        };
        (usd(&cost.direct.returned) + usd(&cost.direct.estimated_for_unavailable)) as f64
            / crate::cost::NANOS_PER_UNIT as f64
    }

    /// Append one item directly to the shared ledger keyed by `m.desk`.
    pub(crate) async fn append_desk_ledger_inner(
        &self,
        m: AppendDeskLedger,
    ) -> Result<String, String> {
        let gen_ = self
            .store
            .endless_generation(m.desk)
            .await
            .ok()
            .flatten()
            .map_or(1, |g| g.n);
        let entry = self
            .store
            .ledger_add(
                m.desk,
                m.section,
                &m.text,
                gen_,
                m.stream.as_deref(),
                m.closed,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(entry.id)
    }

    /// Core stream fork shared by [`ForkStream`] and [`ForkStreamSend`].
    /// Returns `(stream_id, desk_agent_name)`.
    pub(crate) async fn fork_stream_core(
        &mut self,
        root: SessionId,
        label: &str,
    ) -> Result<(SessionId, Option<String>), String> {
        if self.private_member.contains_key(&root) {
            return Err("cannot fork stream from private session".into());
        }
        let before_seq = self.running_turn_seq.get(&root).copied();
        let (id, last_seq) = self
            .store
            .fork_stream_before(root, label, before_seq)
            .await
            .map_err(|e| e.to_string())?;
        self.stream_owners.insert(id, root);
        self.sync_child_defaults();
        if let Some(max_seq) = last_seq
            && let Err(e) = self.log_index.copy_for_fork(root, id, max_seq).await
        {
            tracing::warn!(
                desk = %root,
                stream = %id,
                "fork_stream log_index copy_for_fork: {e:#}"
            );
        }
        // 238 D2/D6: register the stream as a communication child of `root`
        // (NOT `record_fork`) so stream 0 and all streams share one communication
        // root and discover/message each other via `discover_peers` / `send_message`.
        self.mirror(root).await;
        if let Err(e) = self.communication.0.write().record_child(id, root) {
            tracing::error!(session = %id, desk = %root, "fork_stream record_child: {e}");
        }
        // Ensure a live stream 0 tags its ledger writes as `"s0"` even on a non-desk chat.
        if let Some(LiveActor::Native(root_actor)) = self.live(root) {
            let _ = root_actor
                .tell(crate::loop_::SetStreamLabel(Some("s0".to_owned())))
                .await;
        }
        self.search.invalidate();
        let root_row = self.store.session(root).await.ok().flatten();
        let desk_agent = root_row.as_ref().and_then(|r| r.desk.clone());
        let model = match root_row.as_ref() {
            Some(row) => view::effective_model(row, self.requested_models.get(&root)),
            None => String::new(),
        };
        self.rt
            .publish(AgentEvent::StreamForked {
                desk: root,
                stream: id,
                label: label.to_owned(),
                fork_seq: last_seq,
                model,
            })
            .await;
        Ok((id, desk_agent))
    }

    /// Collect live DB streams of `root` as `(label, session_id)` for sibling notices.
    async fn extra_db_live_streams(&self, root: SessionId) -> Vec<(String, SessionId)> {
        self.store
            .live_streams_of_desk(root)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(sid, lbl)| (lbl, sid))
            .collect()
    }

    /// End a parallel stream: remove it from `self.streams` (if registered), compute its USD spend
    /// delta, archive the session row (emitting `SessionMetadataChanged`), append a closed summary
    /// line to the shared ledger, and deliver `<stream sN done> …` to stream 0.
    pub(crate) async fn end_stream_inner(
        &mut self,
        stream: SessionId,
        root: SessionId,
        label: &str,
        summary: &str,
        turns: u32,
        start_cost_usd: f64,
    ) -> crate::StreamEndReport {
        self.streams.unregister_stream(stream);
        let cost_usd = (self.session_cost_usd_direct(stream).await - start_cost_usd).max(0.0);
        if self.archive_session(stream, true).await.is_ok() {
            let project = self
                .store_for(stream)
                .session(stream)
                .await
                .ok()
                .flatten()
                .and_then(|row| row.project);
            self.rt
                .publish(AgentEvent::SessionMetadataChanged {
                    session: stream,
                    project,
                })
                .await;
        }
        let out = crate::streams::build_stream_close_output(root, label, summary, turns, cost_usd);
        let ledger_entry = AppendDeskLedger {
            desk: root,
            section: crate::endless::ledger::Section::Goals,
            text: out.ledger_text,
            stream: Some(label.to_owned()),
            closed: true,
        };
        if let Err(e) = self.append_desk_ledger_inner(ledger_entry.clone()).await {
            tracing::debug!(%root, %stream, %label, "238: stream ledger summary not appended: {e}");
        }
        if let Err(e) = self.deliver_note(root, out.done_note.clone()).await {
            tracing::debug!(%root, %stream, %label, "238: stream done note dropped: {e:?}");
        }
        crate::StreamEndReport {
            cost_usd: out.cost_usd,
            ledger_entry,
            done_note: out.done_note,
        }
    }

    /// True if `parent` has a running or queued non-stream direct child.
    fn has_live_non_stream_child(&self, parent: SessionId) -> bool {
        let is_direct_child = |sid: &SessionId| {
            self.sessions.get(sid).is_some_and(|l| {
                l.kind != SessionKind::Stream
                    && l.parent.as_ref().is_some_and(|(p, _)| *p == parent)
            })
        };
        self.running.iter().any(is_direct_child) || self.queued.keys().any(is_direct_child)
    }

    /// Called from [`Self::turn_finished`] for every session: flushes sibling notes for any
    /// `Agents`-managed stream group and auto-closes finished non-desk / `fork_stream_send`
    /// streams once they have no live children.
    pub(crate) async fn on_stream_turn_finished(
        &mut self,
        session: SessionId,
        stop_reason: &str,
        turn_reply: Option<&str>,
    ) {
        if self.streams.active_root_for(session).is_some() {
            let notes = self.streams.take_sibling_notes(session);
            for (target, text) in notes {
                if let Err(e) = self.deliver_note(target, text).await {
                    tracing::debug!(from = %session, %target, "238: sibling note dropped: {e:?}");
                }
            }
        }
        if !self.streams.is_auto_end_stream(session) {
            return;
        }
        let turns = self.streams.record_turn_finished(session).unwrap_or(1);
        if self.has_live_non_stream_child(session) {
            return;
        }
        let Some((root, label, start_cost_usd)) = self
            .streams
            .get_stream(session)
            .map(|st| (st.root, st.label.clone(), st.start_cost_usd))
        else {
            return;
        };
        let summary = stream_chat_close_summary(stop_reason, turn_reply);
        self.end_stream_inner(session, root, &label, &summary, turns, start_cost_usd)
            .await;
    }

    /// Fork a log-mode session into a new auto-labelled parallel stream, prepend the `<stream>`
    /// notice, and send `m.text` (+ `m.files`) in one call without interrupting the parent's turn.
    pub(crate) async fn fork_stream_send_inner(
        &mut self,
        m: crate::ForkStreamSend,
        origin: InputOrigin,
    ) -> Result<SessionId, String> {
        if self.private_member.contains_key(&m.session) {
            return Err("cannot fork stream from private session".into());
        }
        let db_max = self
            .store
            .max_stream_num(m.session)
            .await
            .unwrap_or(0);
        let label = self
            .streams
            .next_label(m.session, db_max.saturating_add(1));
        let (stream_id, desk_agent) = self.fork_stream_core(m.session, &label).await?;
        let start_cost_usd = self.session_cost_usd_direct(stream_id).await;
        self.streams.register_stream(
            stream_id,
            m.session,
            &label,
            desk_agent,
            start_cost_usd,
            true,
        );
        let extra = self.extra_db_live_streams(m.session).await;
        let notice = self
            .streams
            .notice_for(stream_id, &extra)
            .unwrap_or_else(|| {
                crate::streams::stream_notice(None, &label, m.session, &[])
            });
        let stream_text = format!("{notice}\n\n{}", m.text);
        if let Err(e) = self
            .human_input_with_origin(
                Some(stream_id),
                None,
                stream_text,
                m.files,
                None,
                Delivery::default(),
                origin,
                Some(crate::InputOrigin::User),
            )
            .await
        {
            self.streams.unregister_stream(stream_id);
            let _ = self.archive_session(stream_id, true).await;
            return Err(e);
        }
        Ok(stream_id)
    }
}

/// Build a concise single-line summary for a chat stream's `<stream sN done>` note.
fn stream_chat_close_summary(stop_reason: &str, turn_reply: Option<&str>) -> String {
    if stop_reason == "cancelled" {
        return "cancelled".to_owned();
    }
    if !stop_reason.is_empty() && !matches!(stop_reason, "end_turn" | "stop") {
        return format!("ended ({stop_reason})");
    }
    if let Some(reply) = turn_reply {
        if let Some(first_line) = reply.lines().map(str::trim).find(|l| !l.is_empty()) {
            return crate::streams::cap_chars(first_line, 120);
        }
    }
    "done".to_owned()
}

impl Message<crate::EndStream> for Agents {
    type Reply = crate::StreamEndReport;

    async fn handle(
        &mut self,
        m: crate::EndStream,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.end_stream_inner(
            m.stream,
            m.root,
            &m.label,
            &m.summary,
            m.turns,
            m.start_cost_usd,
        )
        .await
    }
}

impl Message<crate::StreamNoticeQuery> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        m: crate::StreamNoticeQuery,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let root = self.streams.get_stream(m.0)?.root;
        let extra = self.extra_db_live_streams(root).await;
        self.streams.notice_for(m.0, &extra)
    }
}

impl Message<crate::ForkStreamSend> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: crate::ForkStreamSend,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        self.fork_stream_send_inner(m, InputOrigin::External).await
    }
}

impl Message<crate::OwnerForkStreamSend> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        crate::OwnerForkStreamSend(m): crate::OwnerForkStreamSend,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        self.fork_stream_send_inner(m, InputOrigin::Owner).await
    }
}
