impl Agents {
    /// Make `session`'s ancestry known to the ledger from its stored row when
    /// no actor has registered it (an RPC job start on a session with no
    /// actor, work adopted at registration). The store never asks back into
    /// this actor. A row that cannot be read leaves the owner unresolved,
    /// which blocks every decision until the work settles: fail closed, not
    /// a wildcard by design.
    async fn place(&mut self, session: SessionId) {
        if self.ledger.knows(session) {
            return;
        }
        match self.store_for(session).session(session).await {
            Ok(Some(row)) => self.ledger.register(session, row.parent, true),
            // 171 HANDOFF-Z-1: an owner with no row (a note cell kernel's UUIDv5 session)
            // is its own root; left unresolved it would block every session's activity.
            Ok(None) => self.ledger.register(session, None, false),
            Err(e) => tracing::error!(session = %session, "activity owner lookup: {e:#}"),
        }
    }
}

impl Agents {
    /// 62 §3.3 step 1: the rows `targets` names, in selector order, `before`
    /// filled, every resolved row `Skipped{"dry run"}` and an unknown id
    /// `Failed{"unknown session"}`. `Running`/`Roots` never name a child;
    /// `Running` names a root when it or any descendant subagent is active.
    async fn resolve_targets(&self, targets: &BroadcastTargets) -> Vec<BroadcastRow> {
        let view = self.view();
        let rows = view.all_rows().await;
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        let mut activity = view.activity_of_rows(&rows, &view::job_counts(&ids).await);
        let by_id: HashMap<SessionId, &SessionSummary> = rows.iter().map(|r| (r.id, r)).collect();
        let row = |id: SessionId, before: SessionActivity| {
            let s = by_id[&id];
            BroadcastRow {
                session: id,
                title: s.title.clone(),
                parent: s.parent,
                before,
                outcome: BroadcastOutcome::Skipped {
                    reason: "dry run".into(),
                },
            }
        };
        match targets {
            BroadcastTargets::Roots => rows
                .iter()
                .filter(|r| r.parent.is_none())
                .filter_map(|r| {
                    let a = activity.remove(&r.id)?;
                    a.live.then(|| row(r.id, a))
                })
                .collect(),
            BroadcastTargets::Running => {
                let running = running_roots(&rows, &activity);
                rows.iter()
                    .filter(|r| running.contains(&r.id))
                    .filter_map(|r| Some(row(r.id, activity.remove(&r.id)?)))
                    .collect()
            }
            BroadcastTargets::Sessions { ids } => {
                let mut seen = HashSet::with_capacity(ids.len());
                ids.iter()
                    .filter(|id| seen.insert(**id))
                    .map(|&id| match activity.remove(&id) {
                        Some(a) => row(id, a),
                        None => BroadcastRow {
                            session: id,
                            title: String::new(),
                            parent: None,
                            before: SessionActivity::default(),
                            outcome: BroadcastOutcome::Failed {
                                error: "unknown session".into(),
                            },
                        },
                    })
                    .collect()
            }
        }
    }

    /// [`Broadcast`] (62 §3.3 steps 1–5). `Err` only for the target cap; every
    /// per-session outcome is a row, and a row's failure never stops the loop.
    #[cfg_attr(not(test), allow(dead_code))]
    async fn broadcast(&mut self, req: BroadcastRequest) -> Result<BroadcastReceipt, String> {
        self.broadcast_with_origin(req, InputOrigin::External).await
    }

    async fn broadcast_with_origin(
        &mut self,
        req: BroadcastRequest,
        origin: InputOrigin,
    ) -> Result<BroadcastReceipt, String> {
        let mut rows = self.resolve_targets(&req.targets).await;
        let max = self.cfg.broadcast.max_targets;
        let n = rows
            .iter()
            .filter(|r| !matches!(r.outcome, BroadcastOutcome::Failed { .. }))
            .count();
        if n > max {
            return Err(format!("too many targets ({n} > {max})"));
        }
        let id = Uuid::now_v7();
        let at = Utc::now();
        if req.dry_run {
            return Ok(BroadcastReceipt { id, at, rows });
        }
        // Skips are decided before the count in the marker line: `n` is what
        // is actually sent.
        let nodes = node_lines(&self.nodes);
        for r in &mut rows {
            if !matches!(r.outcome, BroadcastOutcome::Skipped { .. }) {
                continue;
            }
            let store_row = self
                .store_for(r.session)
                .session(r.session)
                .await
                .ok()
                .flatten();
            let reason = if store_row
                .as_ref()
                .and_then(|s| s.agent.as_deref())
                .is_some_and(|a| nodes.contains_key(a))
            {
                Some("remote node")
            } else if !r.before.live && r.parent.is_some() {
                Some("no actor and not a root")
            } else {
                None
            };
            if let Some(reason) = reason {
                r.outcome = BroadcastOutcome::Skipped {
                    reason: reason.into(),
                };
            } else {
                // Marks "send this one" for the loop below.
                r.outcome = BroadcastOutcome::Started;
            }
        }
        let n = rows
            .iter()
            .filter(|r| matches!(r.outcome, BroadcastOutcome::Started))
            .count();
        let short = &id.simple().to_string()[..4];
        let text = format!("[broadcast {short} · {n} sessions]\n{}", req.text);
        for r in &mut rows {
            if !matches!(r.outcome, BroadcastOutcome::Started) {
                continue;
            }
            let busy = self.running.contains(&r.session);
            let input_id = InputId::new();
            let sent = self
                .input(
                    r.session,
                    Some(input_id),
                    text.clone(),
                    req.files.clone(),
                    None,
                    origin,
                    req.delivery,
                    Some(crate::InputOrigin::User),
                )
                .await;
            r.outcome = match sent {
                Err(error) => BroadcastOutcome::Failed { error },
                Ok(()) if busy => BroadcastOutcome::Queued {
                    input_id,
                    delivery: req.delivery,
                },
                Ok(()) => BroadcastOutcome::Started,
            };
        }
        Ok(BroadcastReceipt { id, at, rows })
    }
}

