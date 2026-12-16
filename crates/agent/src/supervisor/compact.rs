//! Compaction, endless/memory settings, epochs and the log index.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

impl Message<Compact> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<u32, String>>;

    async fn handle(&mut self, m: Compact, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            tx.send(Err(runtime::PAUSED_ERROR.into()));
            return reply;
        }
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        // Manual compaction rewrites the context: old candidates are stale.
        // Its busy window is reported by the loop (`TurnEntered { turn: None }`).
        self.ledger.bump(m.session);
        // Off the mailbox: `compact_now` asks us for the `Roster`, so awaiting
        // here would deadlock. `SendError::HandlerError` displays as the inner `String`.
        tokio::spawn(async move {
            tx.send(
                actor
                    .ask(CompactNow {
                        style: m.style,
                        head: m.head,
                    })
                    .await
                    .map_err(|e| e.to_string()),
            );
        });
        reply
    }
}

impl Message<SetCompactStyle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetCompactStyle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.style == CompactStyle::Clear {
            return Err("clear is `/clear`, not a compaction default".into());
        }
        *self
            .compact_style
            .write()
            .unwrap_or_else(|p| p.into_inner()) = m.style;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "compact_style", &m.style.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<SetCompaction> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetCompaction,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.actor(m.session)
            .await?
            .native()?
            .tell(SetCompactionOverride(CompactionOverride {
                at_tokens: m.at_tokens,
                hint: m.hint,
                head: m.head,
            }))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<crate::SetBudget> for Agents {
    type Reply = Result<(), String>;

    /// 136 §2.2: a session's money cap. `since` is stamped here (the cap is
    /// per night, R-1) and the cap is persisted on the session row so a
    /// durability-resumed turn is still metered (R-22).
    async fn handle(
        &mut self,
        m: crate::SetBudget,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let budget = m.nanos.map(|nanos| crate::Budget {
            nanos,
            currency: m.currency,
            since: chrono::Utc::now().to_rfc3339(),
        });
        let actor = self.actor(m.session).await?.native()?.clone();
        self.store
            .set_budget(m.session, budget.as_ref())
            .await
            .map_err(|e| format!("{e:#}"))?;
        actor
            .tell(SetBudgetNow(budget))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<crate::LedgerSince> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::Ledger, String>>;

    /// 136 §2.2: the day ledger — the durable store's read-only aggregates
    /// (`Store::ledger_since`; private trees live in their own stores and
    /// are never in it) plus knowledge `Stats` for the ids the window's
    /// `<knowledge>` notes showed. Knowledge off → `hints` empty. The scan
    /// takes seconds on a large store, so it runs off the mailbox (R-21).
    async fn handle(
        &mut self,
        m: crate::LedgerSince,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let store = self.store.clone();
        let auth = self.auth.clone();
        tokio::spawn(async move {
            let redact = move |text: &str| -> String {
                auth.vault()
                    .as_deref()
                    .map_or_else(|| text.to_owned(), |v| v.redact(text).into_owned())
            };
            let (mut ledger, hinted) = match store.ledger_since(&m, &redact).await {
                Ok(r) => r,
                Err(e) => {
                    tx.send(Err(format!("ledger: {e:#}")));
                    return;
                }
            };
            if !hinted.is_empty()
                && let Ok(Some(k)) =
                    ActorRef::<knowledge::KnowledgeActor>::lookup(knowledge::KNOWLEDGE_ACTOR)
            {
                match k.ask(knowledge::Stats { ids: hinted }).await {
                    Ok(uses) => {
                        ledger.hints = uses
                            .into_iter()
                            .map(|u| crate::LedgerHintUse {
                                id: u.id,
                                shown: u.shown,
                                opened: u.opened,
                            })
                            .collect();
                    }
                    Err(e) => tracing::warn!("ledger: knowledge stats: {e}"),
                }
            }
            tx.send(Ok(ledger));
        });
        reply
    }
}

impl Message<ResetRuntime> for Agents {
    type Reply = Result<repl::ResetReport, String>;

    async fn handle(
        &mut self,
        m: ResetRuntime,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<repl::ResetReport, String> {
        self.actor(m.session)
            .await?
            .native()?
            .ask(ResetRuntimeNow)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<GetCompactStyle> for Agents {
    type Reply = CompactStyle;

    async fn handle(
        &mut self,
        _: GetCompactStyle,
        _: &mut Context<Self, Self::Reply>,
    ) -> CompactStyle {
        *self.compact_style.read().unwrap_or_else(|p| p.into_inner())
    }
}

impl Message<ContextItems> for Agents {
    type Reply = Result<ContextSnapshot, String>;

    async fn handle(&mut self, m: ContextItems, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let row = self.stored(m.session).await?;
        let live = self.live(m.session).and_then(|a| a.native().ok());
        match (row.agent.is_some(), live) {
            // The theuth loop owns admission: busy shows as `editable: false` with its reason.
            (false, Some(a)) => a.ask(ContextItemsNow).await.map_err(|e| e.to_string()),
            (external, None) | (external @ true, Some(_)) => {
                let mut s = self
                    .store_for(m.session)
                    .context_items(m.session)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                // An external harness owns its real context (48 §0.7); a
                // native session with no actor is idle, and a removal resumes one.
                s.editable = !external;
                s.reason = external.then(|| NOT_NATIVE.to_owned());
                Ok(s)
            }
        }
    }
}

impl Message<SessionContextBreakdown> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<ContextBreakdown, String>>;

    /// 176 E1: the store reads and the session actor's ask run off the mailbox.
    async fn handle(
        &mut self,
        m: SessionContextBreakdown,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session).clone();
        let live = self.live(m.session).and_then(|a| a.native().ok()).cloned();
        let endless = self.endless.clone();
        ctx.spawn(async move {
            store
                .session(m.session)
                .await
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| "unknown session".to_owned())?;
            if let Some(a) = live
                && let Ok(Some(b)) = a.ask(ContextBreakdownNow).await
            {
                return Ok(b);
            }
            // An active endless session's frame is its view (the live actor
            // answered above once an endless turn ran), counted with the
            // system share as the loop counts it.
            if let Some(view) = endless_view_tokens(&endless, m.session).await {
                return Ok(ContextBreakdown::build(
                    view,
                    None,
                    std::iter::empty::<&ChatMessage>(),
                    None,
                    None,
                ));
            }
            // Busy or not running: the stored frame, without the live turn's
            // system prompt, calibration and provider bill.
            let (_, head, tail) = store.frame(m.session).await.map_err(|e| format!("{e:#}"))?;
            Ok(ContextBreakdown::build(
                0,
                head.as_ref(),
                tail.iter().map(|(_, m)| m),
                None,
                None,
            ))
        })
    }
}

impl Message<SessionMemoryQuery> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SessionMemory, String>>;

    /// 137 §11.2 / 235 §9: a store read for any session this engine knows —
    /// `mode: epochs` and an empty view when epochs; in log mode, renders
    /// persisted markers into `view` (`level > 0` for coarsened markers) and
    /// fills `generation` (= trims) and `tail_bytes` from the live session
    /// actor (or persisted state when idle/cold).
    async fn handle(
        &mut self,
        m: SessionMemoryQuery,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if let Err(e) = self.stored(m.session).await {
            tx.send(Err(e));
            return reply;
        }
        let endless = self.endless.clone();
        let log_index = self.log_index.clone();
        let store = self.store_for(m.session).clone();
        let live = self.live(m.session).and_then(|a| a.native().ok()).cloned();
        tokio::spawn(async move {
            let res = async {
                let mut out = endless
                    .memory(m.session)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                if out.mode == MemoryMode::Log {
                    let snap = match live {
                        Some(a) => a.ask(crate::loop_::LogMemoryNow).await.ok().flatten(),
                        None => None,
                    };
                    crate::loop_::populate_log_memory(
                        &mut out,
                        &log_index,
                        &store,
                        m.session,
                        snap.as_ref(),
                    )
                    .await;
                }
                Ok(out)
            }
            .await;
            tx.send(res);
        });
        reply
    }
}

impl Message<EndlessRetry> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137F: any session this engine knows, like [`SessionMemoryQuery`].
    async fn handle(&mut self, m: EndlessRetry, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .retry(m.session)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<EndlessFold> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SessionMemory, String>>;

    /// 137G: any session this engine knows, like [`EndlessRetry`]. 201 (P5):
    /// a chat on the endless frame takes a trim now through its actor
    /// ([`CompactNow`]: at once when idle, at the next turn boundary when a
    /// turn runs); a meeting-filtered tree keeps the 137G fold.
    async fn handle(
        &mut self,
        m: EndlessFold,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            tx.send(Err(runtime::PAUSED_ERROR.into()));
            return reply;
        }
        if let Err(e) = self.stored(m.session).await {
            tx.send(Err(e));
            return reply;
        }
        let endless = self.endless.clone();
        if endless.active(m.session) && !endless.meeting(m.session) {
            let actor = match self
                .actor(m.session)
                .await
                .and_then(|a| a.native().cloned())
            {
                Ok(actor) => actor,
                Err(e) => {
                    tx.send(Err(e));
                    return reply;
                }
            };
            // Off the mailbox, as [`Compact`]: the actor may ask us back.
            tokio::spawn(async move {
                let r = match actor
                    .ask(CompactNow {
                        style: None,
                        head: None,
                    })
                    .await
                {
                    Ok(_) => endless
                        .memory(m.session)
                        .await
                        .map_err(|e| format!("{e:#}")),
                    Err(e) => Err(e.to_string()),
                };
                tx.send(r);
            });
            return reply;
        }
        tx.send(endless.fold(m.session).await.map_err(|e| format!("{e:#}")));
        reply
    }
}

impl Message<EndlessPause> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137G: any session this engine knows, like [`EndlessRetry`].
    async fn handle(&mut self, m: EndlessPause, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .pause(m.session, m.paused)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<SetSessionCompactorModel> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137G: any session this engine knows, like [`EndlessRetry`].
    async fn handle(
        &mut self,
        m: SetSessionCompactorModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .set_model(m.session, m.model)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<SetSessionCompactorEffort> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 194: any session this engine knows, like [`SetSessionCompactorModel`].
    async fn handle(
        &mut self,
        m: SetSessionCompactorEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .set_effort(m.session, m.effort)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<SetAgentCompactorModel> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137G: the roster's desk default, like [`SetSessionCompactorModel`].
    async fn handle(
        &mut self,
        m: SetAgentCompactorModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .set_agent_model(m.session, m.model, m.effort)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<EndlessZoom> for Agents {
    type Reply = Result<Vec<ViewLine>, String>;

    async fn handle(&mut self, m: EndlessZoom, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless.zoom(m.session, m.id, m.n).await
    }
}

impl Message<EndlessRecall> for Agents {
    type Reply = Result<Vec<ViewLine>, String>;

    async fn handle(
        &mut self,
        m: EndlessRecall,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.endless
            .recall(m.session, m.query.trim(), m.limit.unwrap_or(8).max(1))
            .await
    }
}

impl Message<SetSessionMemory> for Agents {
    type Reply = kameo::reply::DelegatedReply<anyhow::Result<SetMode>>;

    /// 137 §8.6 / R1-D6: the switch runs on the session's actor as a
    /// mini-turn ([`SetMemoryNow`]) so `off` can install the view head the way
    /// a compaction does; the actor refuses with `busy` while a turn runs.
    async fn handle(
        &mut self,
        m: SetSessionMemory,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.running.contains(&m.session) {
            tx.send(Err(anyhow::anyhow!("busy")));
            return reply;
        }
        // 235 B3: private `:memory:` stores never get an on-disk log index.
        if !m.restore_previous
            && m.mode == MemoryMode::Log
            && self.private_member.contains_key(&m.session)
        {
            tx.send(Err(anyhow::anyhow!(
                "log mode needs the on-disk index; private sessions cannot use it"
            )));
            return reply;
        }
        // 235 §8: log mode cannot be selected while `agent.log.index` is off.
        if !m.restore_previous && m.mode == MemoryMode::Log && !self.cfg.log.index {
            tx.send(Err(anyhow::anyhow!("log index is off")));
            return reply;
        }
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(anyhow::anyhow!(e)));
                return reply;
            }
        };
        // `off` rewrites the context (a new epoch): old candidates are stale.
        self.ledger.bump(m.session);
        tokio::spawn(async move {
            tx.send(
                actor
                    .ask(SetMemoryNow {
                        mode: m.mode,
                        filter: m.filter,
                        restore_previous: m.restore_previous,
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}")),
            );
        });
        reply
    }
}

impl Message<RenderMemoryView> for Agents {
    type Reply = anyhow::Result<Vec<ViewLine>>;

    /// 137 R1-D6: the view folded to `bytes` for a meeting head, as lines
    /// (W1's `render_with_budget` directly); empty for a non-endless session.
    /// Any session this engine knows.
    async fn handle(
        &mut self,
        m: RenderMemoryView,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        crate::endless_ext::render_with_budget(&self.endless, m.session, m.bytes).await
    }
}

impl Message<SetSessionViewBytes> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 137 R1-D2b: idle or running — it only takes effect at the next turn boundary.
    async fn handle(
        &mut self,
        m: SetSessionViewBytes,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        crate::endless_ext::set_view_bytes(&self.endless, m.session, m.bytes).await
    }
}

impl Message<SetSessionAgentTail> for Agents {
    type Reply = ();

    /// 201 §4.2: the desk agent's tail keys, read at the session's next trim.
    async fn handle(
        &mut self,
        m: SetSessionAgentTail,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.endless.set_agent_tail(m.session, m.tail);
    }
}

impl Message<SetSessionTail> for Agents {
    type Reply = Result<SessionMemory, String>;

    /// 201 §4.2: idle or running — phase P2 reads it at the next trim.
    async fn handle(
        &mut self,
        m: SetSessionTail,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        crate::endless_ext::set_tail(&self.endless, m.session, m.tail).await
    }
}

impl Message<GetEndlessSettings> for Agents {
    type Reply = Result<EndlessConfig, String>;

    /// The live section (`Endless::config`); `Result` because a bare config struct is no kameo `Reply`.
    async fn handle(
        &mut self,
        _: GetEndlessSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut c = self.endless.config();
        c.keep_warm_pings_default = Some(crate::backend::default_keep_warm_for_auth(
            &self.catalog,
            &*self.configured,
            Some(self.cfg.model.as_str()),
            &self.auth,
        ));
        Ok(c)
    }
}

impl Message<SetEndlessSettings> for Agents {
    type Reply = Result<EndlessConfig, String>;

    /// 137 §11.3: the Settings → Memory writer. Ranges as §11.1 documents
    /// them; one `write_nested_config_value` per key (the writer is a scalar
    /// writer); the live config is replaced so new sessions, every pump,
    /// the roster and the meeting plugin see it.
    async fn handle(
        &mut self,
        m: SetEndlessSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut c = m.config;
        // 201 §12.1: the new keys' ranges and the two high-above-low pairs.
        c.validate_201()?;
        if !(16_000..=256_000).contains(&c.view_bytes) {
            return Err(format!(
                "view_bytes {} out of range 16000..=256000",
                c.view_bytes
            ));
        }
        if !(0.0..=0.5).contains(&c.slack) {
            return Err(format!("slack {} out of range 0.0..=0.5", c.slack));
        }
        if !(128..=4_096).contains(&c.node_bytes) {
            return Err(format!(
                "node_bytes {} out of range 128..=4096",
                c.node_bytes
            ));
        }
        if c.jobs == 0 || c.tries == 0 {
            return Err("jobs and tries must be at least 1".into());
        }
        if let Some(id) = c.model.as_deref()
            && let Err(e) = self.catalog.resolve(id, &*self.configured)
        {
            return Err(format!("model: {e}"));
        }
        // 194 D4b–d: the effort follows `model` — cleared with it, dropped
        // when a changed model does not take it, refused otherwise.
        c.effort = c
            .effort
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty());
        if c.model.is_none() {
            c.effort = None;
        } else if let Some(e) = c.effort.clone()
            && let Err(why) = self.check_effort(c.model.as_deref(), &e)
        {
            if c.model != self.endless.config().model {
                c.effort = None;
            } else {
                return Err(format!("effort: {why}"));
            }
        }
        let path = self.rt.data_dir.join("config.yaml");
        if !(16_000..=256_000).contains(&c.meeting_view_bytes) {
            return Err(format!(
                "meeting_view_bytes {} out of range 16000..=256000",
                c.meeting_view_bytes
            ));
        }
        // 137F E6/E8/E9.
        for (key, v, lo, hi) in [
            ("attempt_secs", c.attempt_secs, 10, 3_600),
            ("local_attempt_secs", c.local_attempt_secs, 30, 7_200),
            ("local_ctx_bytes", c.local_ctx_bytes, 4_000, 256_000),
            ("local_jobs", u32::from(c.local_jobs), 1, 16),
            // 137G G2/G3/G6.
            ("raw_bytes", c.raw_bytes, 4_000, 128_000),
            ("compactor_ctx_bytes", c.compactor_ctx_bytes, 8_000, 256_000),
            ("batch_units", u32::from(c.batch_units), 1, 64),
        ] {
            if !(lo..=hi).contains(&v) {
                return Err(format!("{key} {v} out of range {lo}..={hi}"));
            }
        }
        // 137G G11.
        if !(0.001..=10.0).contains(&c.max_usd_per_call) {
            return Err(format!(
                "max_usd_per_call {} out of range 0.001..=10",
                c.max_usd_per_call
            ));
        }
        if !(0.0..=1_000.0).contains(&c.max_usd_per_session_day) {
            return Err(format!(
                "max_usd_per_session_day {} out of range 0..=1000",
                c.max_usd_per_session_day
            ));
        }
        // Read-only UI hint; never stored in live config or persisted to config.yaml.
        c.keep_warm_pings_default = None;
        let keys: [(&str, String); 40] = [
            ("default_chat", c.default_chat.to_string()),
            ("default_desk", c.default_desk.to_string()),
            ("default_meeting", c.default_meeting.to_string()),
            ("view_bytes", c.view_bytes.to_string()),
            ("meeting_view_bytes", c.meeting_view_bytes.to_string()),
            ("backfill_max_units", c.backfill_max_units.to_string()),
            ("node_bytes", c.node_bytes.to_string()),
            ("slack", c.slack.to_string()),
            ("settle_secs", c.settle_secs.to_string()),
            ("jobs", c.jobs.to_string()),
            ("tries", c.tries.to_string()),
            ("retry_secs", c.retry_secs.to_string()),
            ("cap_chars", c.cap_chars.to_string()),
            ("attempt_secs", c.attempt_secs.to_string()),
            ("local_attempt_secs", c.local_attempt_secs.to_string()),
            ("local_ctx_bytes", c.local_ctx_bytes.to_string()),
            ("local_jobs", c.local_jobs.to_string()),
            ("raw_bytes", c.raw_bytes.to_string()),
            ("compactor_ctx_bytes", c.compactor_ctx_bytes.to_string()),
            ("batch_units", c.batch_units.to_string()),
            ("max_usd_per_call", c.max_usd_per_call.to_string()),
            (
                "max_usd_per_session_day",
                c.max_usd_per_session_day.to_string(),
            ),
            // 201 §12.1.
            ("tail_mode", c.tail_mode.as_str().to_owned()),
            ("tail_low_bytes", c.tail_low_bytes.to_string()),
            ("tail_high_bytes", c.tail_high_bytes.to_string()),
            ("tail_low_share", c.tail_low_share.to_string()),
            ("tail_high_share", c.tail_high_share.to_string()),
            ("cold_after_secs", c.cold_after_secs.to_string()),
            ("tail_cache_ttl", c.tail_cache_ttl.as_str().to_owned()),
            (
                "keep_warm_pings",
                c.keep_warm_pings
                    .map_or_else(|| "null".to_owned(), |b| b.to_string()),
            ),
            ("profile", c.profile.as_str().to_owned()),
            ("merge_at", c.merge_at.to_string()),
            ("ledger", c.ledger.to_string()),
            ("ledger_bytes", c.ledger_bytes.to_string()),
            ("ledger_suggestions", c.ledger_suggestions.to_string()),
            ("prefetch_bytes", c.prefetch_bytes.to_string()),
            ("age_by_use", c.age_by_use.to_string()),
            ("describe_images", c.describe_images.as_str().to_owned()),
            (
                "model",
                c.model.clone().unwrap_or_else(|| "null".to_owned()),
            ),
            // Quoted so a bare budget (`"8000"`) stays a YAML string.
            (
                "effort",
                c.effort
                    .as_ref()
                    .map_or_else(|| "null".to_owned(), |e| format!("\"{e}\"")),
            ),
        ];
        let prev = self.endless.config();
        for (key, value) in &keys {
            runtime::write_nested_config_value(&path, "agent", "endless", key, value)
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        // Mirror changed legacy booleans from older clients into `agent.memory_default.*`;
        // never clobber an unchanged `Log` default when saving unrelated endless settings.
        let mut defaults_changed = false;
        let mut new_md = self.cfg.memory_default;
        for (key, new_val, old_val, slot) in [
            ("chat", c.default_chat, prev.default_chat, &mut new_md.chat),
            ("desk", c.default_desk, prev.default_desk, &mut new_md.desk),
            (
                "meeting",
                c.default_meeting,
                prev.default_meeting,
                &mut new_md.meeting,
            ),
        ] {
            if new_val != old_val {
                let mode = if new_val {
                    MemoryMode::Endless
                } else {
                    MemoryMode::Epochs
                };
                runtime::write_nested_config_value(
                    &path,
                    "agent",
                    "memory_default",
                    key,
                    mode.as_str(),
                )
                .map_err(|e| format!("config.yaml: {e}"))?;
                *slot = Some(mode);
                defaults_changed = true;
            }
        }
        {
            let cfg = Arc::make_mut(&mut self.cfg);
            cfg.endless = c.clone();
            if defaults_changed {
                cfg.memory_default = new_md;
            }
        }
        // Live (closer): the service's shared config, then the roster and the
        // meeting plugin over the bus.
        self.endless.set_config(c.clone());
        self.rt.publish(EndlessConfigChanged(c.clone())).await;
        if defaults_changed {
            let resolved = self.memory_defaults();
            self.rt.publish(MemoryDefaultsChanged(resolved)).await;
        }
        tracing::info!(default_chat = c.default_chat, default_desk = c.default_desk, default_meeting = c.default_meeting, view_bytes = c.view_bytes, model = ?c.model, effort = ?c.effort, "endless settings written");
        let mut out = c;
        out.keep_warm_pings_default = Some(crate::backend::default_keep_warm_for_auth(
            &self.catalog,
            &*self.configured,
            Some(self.cfg.model.as_str()),
            &self.auth,
        ));
        Ok(out)
    }
}

impl Message<GetMemoryDefaults> for Agents {
    type Reply = Result<MemoryDefaults, String>;

    async fn handle(
        &mut self,
        _: GetMemoryDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.memory_defaults())
    }
}

impl Message<SetMemoryDefaults> for Agents {
    type Reply = Result<MemoryDefaults, String>;

    async fn handle(
        &mut self,
        m: SetMemoryDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let d = m.defaults;
        let path = self.rt.data_dir.join("config.yaml");
        for (key, mode) in [("chat", d.chat), ("desk", d.desk), ("meeting", d.meeting)] {
            runtime::write_nested_config_value(
                &path,
                "agent",
                "memory_default",
                key,
                mode.as_str(),
            )
            .map_err(|e| format!("config.yaml: {e}"))?;
        }
        if let Some(subagent) = d.subagent {
            runtime::write_nested_config_value(
                &path,
                "agent",
                "memory_default",
                "subagent",
                subagent.as_str(),
            )
            .map_err(|e| format!("config.yaml: {e}"))?;
        }
        // Mirror legacy booleans so older clients still read something sensible.
        let mut endless = self.endless.config();
        endless.default_chat = d.chat == MemoryMode::Endless;
        endless.default_desk = d.desk == MemoryMode::Endless;
        endless.default_meeting = d.meeting == MemoryMode::Endless;
        for (key, value) in [
            ("default_chat", endless.default_chat),
            ("default_desk", endless.default_desk),
            ("default_meeting", endless.default_meeting),
        ] {
            runtime::write_nested_config_value(&path, "agent", "endless", key, &value.to_string())
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        let next_subagent = d.subagent.or(self.cfg.memory_default.subagent);
        {
            let cfg = Arc::make_mut(&mut self.cfg);
            cfg.memory_default = MemoryDefaultConfig {
                chat: Some(d.chat),
                desk: Some(d.desk),
                meeting: Some(d.meeting),
                subagent: next_subagent,
            };
            cfg.endless = endless.clone();
        }
        let resolved = self.memory_defaults();
        self.endless.set_config(endless.clone());
        self.rt.publish(EndlessConfigChanged(endless)).await;
        self.rt.publish(MemoryDefaultsChanged(resolved)).await;
        tracing::info!(
            chat = %resolved.chat,
            desk = %resolved.desk,
            meeting = %resolved.meeting,
            subagent = ?resolved.subagent,
            "memory defaults written"
        );
        Ok(resolved)
    }
}

impl Message<GetEpochsSettings> for Agents {
    type Reply = Result<EpochsSettings, String>;

    async fn handle(
        &mut self,
        _: GetEpochsSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(*self.epochs_settings.read())
    }
}

impl Message<SetEpochsSettings> for Agents {
    type Reply = Result<EpochsSettings, String>;

    async fn handle(
        &mut self,
        m: SetEpochsSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut s = m.settings;
        s.validate()?;
        if s.compact_at == 0.0 {
            s.compact_at = 0.0;
        }
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, "agent", "compact_at", &s.compact_at.to_string())
            .map_err(|e| format!("config.yaml: {e}"))?;
        for (key, val) in [
            ("tail_tokens", s.tail_tokens),
            ("image_tokens", s.image_tokens),
            ("target_tokens", s.target_tokens),
        ] {
            runtime::write_nested_config_value(&path, "agent", "compaction", key, &val.to_string())
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        {
            let cfg = Arc::make_mut(&mut self.cfg);
            cfg.compact_at = s.compact_at;
            cfg.compaction = s.compaction();
        }
        *self.epochs_settings.write() = s;
        self.rt.publish(EpochsSettingsChanged(s)).await;
        tracing::info!(
            compact_at = s.compact_at,
            tail_tokens = s.tail_tokens,
            image_tokens = s.image_tokens,
            target_tokens = s.target_tokens,
            "epochs settings written"
        );
        Ok(s)
    }
}

impl Message<GetLogSettings> for Agents {
    type Reply = Result<LogConfig, String>;

    /// 235 §8: the live `agent.log` section.
    async fn handle(
        &mut self,
        _: GetLogSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.cfg.log.clone())
    }
}

impl Message<SetLogSettings> for Agents {
    type Reply = Result<LogConfig, String>;

    /// 235 §8: validate and persist every `agent.log.*` key to `config.yaml`
    /// and apply it live to [`LogIndex`].
    async fn handle(
        &mut self,
        m: SetLogSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let c = m.config;
        c.validate()?;
        let path = self.rt.data_dir.join("config.yaml");
        let keys: [(&str, String); 10] = [
            ("index", c.index.to_string()),
            ("trigram", c.trigram.to_string()),
            ("index_cap_chars", c.index_cap_chars.to_string()),
            ("marker_turns", c.marker_turns.to_string()),
            ("marker_bytes", c.marker_bytes.to_string()),
            ("view_bytes", c.view_bytes.to_string()),
            ("prefetch_bytes", c.prefetch_bytes.to_string()),
            ("query_ms", c.query_ms.to_string()),
            ("query_rows", c.query_rows.to_string()),
            ("query_bytes", c.query_bytes.to_string()),
        ];
        for (key, value) in &keys {
            runtime::write_nested_config_value(&path, "agent", "log", key, value)
                .map_err(|e| format!("config.yaml: {e}"))?;
        }
        Arc::make_mut(&mut self.cfg).log = c.clone();
        self.log_index.set_config(c.clone());
        self.rt.publish(LogConfigChanged(c.clone())).await;
        tracing::info!(
            index = c.index,
            trigram = c.trigram,
            view_bytes = c.view_bytes,
            "log settings written"
        );
        Ok(c)
    }
}

impl Message<GetLogIndexStatus> for Agents {
    type Reply = Result<LogIndexStatus, String>;

    /// 235 §9: current state, progress, row/session counts, size and last optimize time.
    async fn handle(
        &mut self,
        _: GetLogIndexStatus,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.log_index.status())
    }
}

impl Message<RebuildLogIndex> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<LogIndexStatus, String>>;

    /// 235 §5.4 / §9: rebuild `log.sqlite` atomically without blocking the supervisor mailbox.
    async fn handle(
        &mut self,
        _: RebuildLogIndex,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let log = self.log_index.clone();
        tokio::spawn(async move {
            let res = match log.rebuild().await {
                Ok(()) => Ok(log.status()),
                Err(e) => Err(format!("{e:#}")),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<DeleteLogIndex> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<LogIndexStatus, String>>;

    /// 235 §5.5 / §9: delete `log.sqlite` without blocking the supervisor mailbox.
    async fn handle(
        &mut self,
        _: DeleteLogIndex,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let log = self.log_index.clone();
        tokio::spawn(async move {
            let res = match log.delete().await {
                Ok(()) => Ok(log.status()),
                Err(e) => Err(format!("{e:#}")),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<RemoveContext> for Agents {
    type Reply = Result<ContextRemoval, String>;

    async fn handle(
        &mut self,
        m: RemoveContext,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.stored(m.session).await?.agent.is_some() {
            return Err(NOT_NATIVE.into());
        }
        // A context edit changes what the model sees: candidates before it are stale.
        self.ledger.bump(m.session);
        // The row exists and is native, so this resumes (never creates) the loop actor.
        self.actor(m.session)
            .await?
            .native()?
            .ask(RemoveContextNow {
                expected_revision: m.expected_revision,
                targets: m.targets,
            })
            .await
            .map_err(|e| e.to_string())
    }
}
