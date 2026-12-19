//! Live `subscribe_events` reducer updating `SessionSlice` entries, streaming deltas,
//! tools, jobs, artifacts, todos, compaction, context-removal tombstones, and next steps.
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/store/reduce.ts`.

#![allow(dead_code, unused_variables)]

use rune::Tx;
use serde_json::{Value, json};

use crate::app::State;
use crate::session::describe::{
    JOB_LINES, classify_injected, injected_to_entry_kind, parse_rfc3339_ms, parse_stream_note,
    push_job_chunk, split_time,
};
use crate::session::{
    AttachmentRef, Entry, EntryKind, SessionActivity, SessionSlice, ToolStatus, TurnUsage,
};
use crate::wire::Event;
use crate::wire::types::{
    Advisory, AdvisoryVariant, AgentContextTarget, AgentEvent, ChannelOrigin, ChannelVia,
    ContactFile, ContactFileVariant, ContextEntry, HistoryEntry, JobExit, QueuedInput,
    SandboxEvent, SessionActivityState, StreamControl, ToolsJobEvent, VisionStage,
};

// ---------------------------------------------------------------------------
// Live Event Reducer (frozen signature)
// ---------------------------------------------------------------------------

/// Reduce any incoming `wire::Event` into `SessionSlice` entries and rebuild rows cleanly.
///
/// Key invariants:
/// - Tail `TextDelta` / `ReasoningDelta` merge IN-PLACE into the trailing streaming entry
///   without incrementing `prefix_version` (only `rows_version` increments).
/// - Tail appends increment `rows_version` without incrementing `prefix_version`.
/// - Compaction and `ContextChanged` bump `freshness` so in-flight `load_earlier` pages drop.
/// - `Entry::removed` tombstones stay in `slice.entries` so row indices remain stable.
///
/// Frozen seam signature.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    let _ = tx;
    let now_ms = crate::composer_meta::money::now_ms();

    match ev {
        Event::AgentEvents(ae) => reduce_agent_event(s, ae, now_ms),

        Event::AgentPeerDelivered(pd) => {
            if !s.session.slices.contains_key(&pd.session) {
                return;
            }
            let sender = pd
                .origin
                .guest
                .as_ref()
                .map(|g| g.name.clone())
                .unwrap_or_else(|| pd.origin.from.clone());
            let sender_kind = if pd.origin.guest.is_some() {
                "guest".to_owned()
            } else if pd.origin.contact_mode.is_some() {
                "contact".to_owned()
            } else {
                "peer".to_owned()
            };
            let files: Vec<String> = pd.files.iter().map(|f| f.name.clone()).collect();
            let entry = Entry {
                id: format!("seq-{}", pd.seq),
                seq: Some(pd.seq),
                ts_ms: now_ms,
                removed: false,
                kind: EntryKind::Peer {
                    origin_id: pd.origin.id.clone(),
                    sender,
                    sender_kind,
                    text: pd.text.clone(),
                    guest: pd.origin.guest.is_some(),
                    files,
                },
            };
            append_live_entry(s, &pd.session, entry, now_ms);
        }

        Event::ToolsJobs(je) => reduce_job_event(s, je, now_ms),

        Event::ArtifactShown(art) => {
            if s.session.slices.contains_key(&art.session) {
                crate::session::store::attach_artifact(
                    s,
                    &art.session,
                    &art.call_id,
                    art.artifact.clone(),
                );
            }
        }

        Event::WebScrapeProgress(sp) => {
            if let Some(slice) = s.session.slices.get_mut(&sp.session) {
                if update_tool_meta(
                    &mut slice.entries,
                    &sp.call_id,
                    "scrape_progress",
                    json!({
                        "done": sp.done,
                        "inflight": sp.inflight,
                        "limit": sp.limit,
                    }),
                ) {
                    slice.rows_version = slice.rows_version.wrapping_add(1);
                }
            }
        }

        Event::SandboxEvents(SandboxEvent::Progress {
            session: Some(session),
            call_id: Some(call_id),
            name,
            step,
            line,
            pct,
        }) => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                if update_tool_meta(
                    &mut slice.entries,
                    call_id,
                    "sandbox_progress",
                    json!({
                        "name": name,
                        "step": step,
                        "line": line,
                        "pct": pct,
                    }),
                ) {
                    slice.rows_version = slice.rows_version.wrapping_add(1);
                }
            }
        }

        Event::AppCalls(ac) => {
            if let Some(slice) = s.session.slices.get_mut(&ac.session) {
                if update_tool_meta(
                    &mut slice.entries,
                    &ac.record_call_id,
                    "app_call",
                    json!({
                        "request_id": ac.request_id,
                        "statement_id": ac.statement_id,
                        "tool": ac.tool,
                        "status": ac.status,
                        "ms": ac.ms,
                    }),
                ) {
                    slice.rows_version = slice.rows_version.wrapping_add(1);
                }
            }
        }

        Event::SessionsyncFollowState(fs) => {
            if let Some(slice) = s.session.slices.get_mut(&fs.session) {
                slice.unreachable = !fs.live;
            }
        }

        Event::ChatsharePresence(cp) => {
            if let Some(slice) = s.session.slices.get_mut(&cp.session) {
                slice.shared_guests = cp.count as usize;
            }
        }

        Event::RpcStream(StreamControl::Lagged(_)) => {
            // Event ring dropped frames: reload every currently loaded session so nothing stays stale.
            let loaded_ids: Vec<String> = s
                .session
                .slices
                .iter()
                .filter(|(_, sl)| sl.loaded)
                .map(|(id, _)| id.clone())
                .collect();
            for sid in loaded_ids {
                crate::session::store::reload_session(s, &sid, false);
            }
        }

        _ => {}
    }

    refresh_open_sheet_on_event(s, ev);
}

fn refresh_open_sheet_on_event(s: &mut State, ev: &Event) {
    let Some((open_sid, kind)) = s.session.open_sheet.clone() else {
        return;
    };
    use crate::session::OpenSheet;
    match kind {
        OpenSheet::Jobs => {
            if matches!(ev, Event::ToolsJobs(_)) {
                crate::session::sheets::fetch_jobs(s, &open_sid, true);
            }
        }
        OpenSheet::Tools => {
            if matches!(
                ev,
                Event::ToolsApprovalsChanged(_)
                    | Event::AgentEvents(AgentEvent::ToolCallFinished { .. } | AgentEvent::TurnFinished { .. })
            ) {
                crate::session::sheets::fetch_tools(s, &open_sid, true);
            }
        }
        OpenSheet::Messaging => {
            if matches!(ev, Event::AgentCommunication(_) | Event::AgentPeerMessage(_)) {
                crate::session::sheets::fetch_messaging(s, &open_sid, true);
            }
        }
        OpenSheet::Memory => {
            if matches!(
                ev,
                Event::AgentEndlessProgress(_)
                    | Event::AgentEvents(AgentEvent::TurnFinished { .. } | AgentEvent::Compacted { .. })
            ) {
                crate::session::memory_panel::fetch_memory(s, &open_sid, true);
            }
        }
        OpenSheet::Loadout => {
            if matches!(
                ev,
                Event::AgentEvents(AgentEvent::TurnFinished { .. } | AgentEvent::ModelChanged { .. })
                    | Event::EnvironmentsChanged(_)
            ) {
                crate::session::loadout::fetch_loadout(s, &open_sid, true);
            }
        }
        OpenSheet::ContextView => {
            if matches!(
                ev,
                Event::AgentEvents(
                    AgentEvent::TurnFinished { .. }
                        | AgentEvent::Compacted { .. }
                        | AgentEvent::ContextChanged { .. }
                )
            ) {
                crate::session::context_view::fetch_context(s, &open_sid, true);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// `AgentEvent` Reducer
// ---------------------------------------------------------------------------

fn reduce_agent_event(s: &mut State, ae: &AgentEvent, now_ms: u64) {
    match ae {
        AgentEvent::TurnStarted {
            session,
            turn,
            turn_seq,
            model,
            text,
            channel,
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            crate::session::store::with_meta_mut(session, |meta| {
                meta.live_turn = Some(turn.clone());
            });

            let consumed_echo = crate::session::store::consume_sent(session, text);
            {
                let slice = crate::session::store::slice_mut(s, session);
                close_tail(&mut slice.entries);
                slice.running = true;
                slice.activity = SessionActivity::Thinking;
                slice.model = Some(model.clone());
                slice.next_steps.clear();
                slice.status_text = None;

                if consumed_echo {
                    // Stamp `seq` on the matching optimistic trailing user entry.
                    for e in slice.entries.iter_mut().rev().take(4) {
                        if e.seq.is_none() {
                            if let EntryKind::User { text: t, .. } = &e.kind {
                                if t == text {
                                    e.seq = Some(*turn_seq);
                                    e.id = format!("seq-{turn_seq}");
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    let already_present = slice.entries.iter().any(|e| e.seq == Some(*turn_seq));
                    if !already_present {
                        let injected = classify_injected(text);
                        let ch_label = channel.as_ref().map(channel_label);
                        let kind = injected_to_entry_kind(injected, Vec::new(), ch_label);
                        slice.entries.push(Entry {
                            id: format!("seq-{turn_seq}"),
                            seq: Some(*turn_seq),
                            ts_ms: now_ms,
                            removed: false,
                            kind,
                        });
                    }
                }
            }
            crate::session::store::rebuild_rows(s, session, false);
            if let Some(slice) = s.session.slices.get_mut(session) {
                crate::session::scroll::note_live_rows(slice, now_ms);
            }
        }

        AgentEvent::TextDelta { session, text, .. } => {
            if !s.session.slices.contains_key(session) || text.is_empty() {
                return;
            }
            let appended_new_entry = {
                let slice = crate::session::store::slice_mut(s, session);
                slice.running = true;
                slice.activity = SessionActivity::Streaming;

                // Fast path: merge into trailing streaming `Assistant` IN-PLACE (no prefix_version bump!).
                let merged = if let Some(last) = slice.entries.last_mut() {
                    if let EntryKind::Assistant {
                        text: ref mut existing,
                        streaming: true,
                        ..
                    } = last.kind
                    {
                        existing.push_str(text);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if merged {
                    // Only bump `rows_version`; NEVER bump `prefix_version` for tail streaming deltas.
                    slice.rows_version = slice.rows_version.wrapping_add(1);
                    false
                } else {
                    // Close any open streaming reasoning entry before starting assistant prose.
                    close_streaming_reasoning(&mut slice.entries);
                    let model = slice.model.clone();
                    slice.entries.push(Entry {
                        id: crate::session::store::next_entry_id("asst"),
                        seq: None,
                        ts_ms: now_ms,
                        removed: false,
                        kind: EntryKind::Assistant {
                            text: text.clone(),
                            streaming: true,
                            model,
                            stop_reason: None,
                            usage: None,
                            stamp: None,
                        },
                    });
                    true
                }
            };

            if appended_new_entry {
                crate::session::store::rebuild_rows(s, session, false);
                if let Some(slice) = s.session.slices.get_mut(session) {
                    crate::session::scroll::note_live_rows(slice, now_ms);
                }
            }
        }

        AgentEvent::ReasoningDelta { session, text, .. } => {
            if !s.session.slices.contains_key(session) || text.is_empty() {
                return;
            }
            let appended_new_entry = {
                let slice = crate::session::store::slice_mut(s, session);
                slice.running = true;
                slice.activity = SessionActivity::Thinking;

                // Fast path: merge into trailing streaming `Reasoning` IN-PLACE (no prefix_version bump!).
                let merged = if let Some(last) = slice.entries.last_mut() {
                    if let EntryKind::Reasoning {
                        text: ref mut existing,
                        streaming: true,
                        ..
                    } = last.kind
                    {
                        existing.push_str(text);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if merged {
                    slice.rows_version = slice.rows_version.wrapping_add(1);
                    false
                } else {
                    close_streaming_assistant(&mut slice.entries);
                    slice.entries.push(Entry {
                        id: crate::session::store::next_entry_id("reason"),
                        seq: None,
                        ts_ms: now_ms,
                        removed: false,
                        kind: EntryKind::Reasoning {
                            text: text.clone(),
                            streaming: true,
                            duration_ms: None,
                        },
                    });
                    true
                }
            };

            if appended_new_entry {
                crate::session::store::rebuild_rows(s, session, false);
                if let Some(slice) = s.session.slices.get_mut(session) {
                    crate::session::scroll::note_live_rows(slice, now_ms);
                }
            }
        }

        AgentEvent::ReasoningDone { session, ms, .. } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                for e in slice.entries.iter_mut().rev() {
                    if let EntryKind::Reasoning {
                        ref mut streaming,
                        ref mut duration_ms,
                        ..
                    } = e.kind
                    {
                        *streaming = false;
                        *duration_ms = Some(*ms);
                        slice.rows_version = slice.rows_version.wrapping_add(1);
                        break;
                    }
                }
            }
        }

        AgentEvent::ToolCallPending {
            session,
            call_id,
            name,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            let inserted = {
                let slice = crate::session::store::slice_mut(s, session);
                close_tail(&mut slice.entries);
                slice.running = true;
                slice.activity = SessionActivity::ToolRunning;

                let exists = find_tool_index(&slice.entries, call_id).is_some();
                if !exists {
                    slice.entries.push(Entry {
                        id: format!("tool-{call_id}"),
                        seq: None,
                        ts_ms: now_ms,
                        removed: false,
                        kind: EntryKind::Tool {
                            call_id: call_id.clone(),
                            name: name.clone(),
                            input: Value::Null,
                            output: None,
                            status: ToolStatus::Running,
                            started_ms: now_ms,
                            ended_ms: None,
                            meta: json!({ "pending": true }),
                        },
                    });
                    true
                } else {
                    false
                }
            };
            if inserted {
                crate::session::store::rebuild_rows(s, session, false);
                if let Some(slice) = s.session.slices.get_mut(session) {
                    crate::session::scroll::note_live_rows(slice, now_ms);
                }
            }
        }

        AgentEvent::ToolCallProgress {
            session,
            call_id,
            args,
            ..
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                if let Some(idx) = find_tool_index(&slice.entries, call_id) {
                    if let EntryKind::Tool {
                        ref mut input,
                        ref mut meta,
                        ..
                    } = slice.entries[idx].kind
                    {
                        if let Ok(parsed) = serde_json::from_str::<Value>(args) {
                            *input = parsed;
                        }
                        if !meta.is_object() {
                            *meta = Value::Object(serde_json::Map::new());
                        }
                        if let Some(obj) = meta.as_object_mut() {
                            obj.insert("partial_args".to_owned(), Value::String(args.clone()));
                        }
                        slice.rows_version = slice.rows_version.wrapping_add(1);
                    }
                }
            }
        }

        AgentEvent::ToolCallStarted {
            session,
            call_id,
            name,
            args,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            {
                let slice = crate::session::store::slice_mut(s, session);
                close_tail(&mut slice.entries);
                slice.running = true;
                slice.activity = SessionActivity::ToolRunning;

                if let Some(idx) = find_tool_index(&slice.entries, call_id) {
                    if let EntryKind::Tool {
                        name: ref mut n,
                        ref mut input,
                        ref mut status,
                        ref mut meta,
                        ..
                    } = slice.entries[idx].kind
                    {
                        *n = name.clone();
                        *input = args.clone();
                        *status = ToolStatus::Running;
                        if let Some(obj) = meta.as_object_mut() {
                            obj.remove("pending");
                            obj.remove("partial_args");
                        }
                    }
                } else {
                    slice.entries.push(Entry {
                        id: format!("tool-{call_id}"),
                        seq: None,
                        ts_ms: now_ms,
                        removed: false,
                        kind: EntryKind::Tool {
                            call_id: call_id.clone(),
                            name: name.clone(),
                            input: args.clone(),
                            output: None,
                            status: ToolStatus::Running,
                            started_ms: now_ms,
                            ended_ms: None,
                            meta: Value::Object(serde_json::Map::new()),
                        },
                    });
                }
            }
            crate::session::store::rebuild_rows(s, session, false);
            if let Some(slice) = s.session.slices.get_mut(session) {
                crate::session::scroll::note_live_rows(slice, now_ms);
            }
        }

        AgentEvent::ToolCallFinished {
            session,
            call_id,
            output,
            is_error,
            files,
            mcp_app,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            let mut needs_rebuild = false;
            if let Some(slice) = s.session.slices.get_mut(session) {
                if let Some(idx) = find_tool_index(&slice.entries, call_id) {
                    if let EntryKind::Tool {
                        output: ref mut out_slot,
                        ref mut status,
                        ref mut ended_ms,
                        ref mut meta,
                        ..
                    } = slice.entries[idx].kind
                    {
                        *out_slot = Some(json!({
                            "output": output,
                            "is_error": is_error,
                        }));
                        *status = if *is_error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Done
                        };
                        *ended_ms = Some(now_ms);
                        if !meta.is_object() {
                            *meta = Value::Object(serde_json::Map::new());
                        }
                        if let Some(obj) = meta.as_object_mut() {
                            obj.remove("pending");
                            obj.remove("partial_args");
                            if !files.is_empty() {
                                obj.insert("files".to_owned(), json!(files));
                                needs_rebuild = true;
                            }
                            if let Some(app_ref) = mcp_app {
                                if let Ok(v) = serde_json::to_value(app_ref) {
                                    obj.insert("mcp_app".to_owned(), v);
                                    needs_rebuild = true;
                                }
                            }
                        }
                        slice.rows_version = slice.rows_version.wrapping_add(1);
                    }
                }
            }
            if needs_rebuild {
                crate::session::store::rebuild_rows(s, session, false);
            }
        }

        AgentEvent::TurnFinished {
            session,
            context,
            stop_reason,
            usage,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            crate::session::store::with_meta_mut(session, |meta| {
                meta.live_turn = None;
                meta.context_estimate = Some(*context);
            });

            let turn_usage = TurnUsage {
                input_tokens: u64::from(usage.prompt),
                output_tokens: u64::from(usage.completion),
                cache_read_tokens: u64::from(usage.cached),
                cost_usd: 0.0,
            };

            let mut structurally_changed = false;
            {
                let slice = crate::session::store::slice_mut(s, session);
                close_tail(&mut slice.entries);

                // Stamp usage & stop_reason on the most recent assistant entry of this turn.
                for e in slice.entries.iter_mut().rev() {
                    if let EntryKind::Assistant {
                        stop_reason: ref mut sr,
                        usage: ref mut u,
                        ..
                    } = e.kind
                    {
                        *sr = Some(stop_reason.clone());
                        *u = Some(turn_usage);
                        break;
                    }
                    if matches!(e.kind, EntryKind::User { .. }) {
                        break;
                    }
                }

                if stop_reason == "cancelled" {
                    interrupt_dangling(&mut slice.entries);
                    let already_interrupted = matches!(
                        slice.entries.last().map(|e| &e.kind),
                        Some(EntryKind::Interrupted { .. })
                    );
                    if !already_interrupted {
                        slice.entries.push(Entry {
                            id: crate::session::store::next_entry_id("int"),
                            seq: None,
                            ts_ms: now_ms,
                            removed: false,
                            kind: EntryKind::Interrupted { reason: None },
                        });
                        structurally_changed = true;
                    }
                }

                slice.running = false;
                slice.activity = SessionActivity::Idle;
                slice.status_text = None;
                slice.rows_version = slice.rows_version.wrapping_add(1);
            }

            if structurally_changed {
                crate::session::store::rebuild_rows(s, session, false);
            }
        }

        AgentEvent::Error {
            session, message, ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            if let Some(slice) = s.session.slices.get_mut(session) {
                close_tail(&mut slice.entries);
            }
            let entry = Entry {
                id: crate::session::store::next_entry_id("err"),
                seq: None,
                ts_ms: now_ms,
                removed: false,
                kind: EntryKind::Error {
                    message: message.clone(),
                    code: None,
                    retryable: false,
                    message_file: None,
                },
            };
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::InputQueued {
            session,
            id,
            text,
            channel,
            ..
        } => {
            crate::session::store::with_meta_mut(session, |meta| {
                if !meta.queued.iter().any(|q| q.id == *id) {
                    meta.queued.push(QueuedInput {
                        channel: channel.clone(),
                        files: None,
                        held: None,
                        id: id.clone(),
                        text: text.clone(),
                    });
                }
            });
        }

        AgentEvent::InputInjected { session, id, .. }
        | AgentEvent::InputWithdrawn { session, id } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.queued.retain(|q| q.id != *id);
            });
        }

        AgentEvent::QueueHeld { session, ids } => {
            crate::session::store::with_meta_mut(session, |meta| {
                for q in &mut meta.queued {
                    if ids.contains(&q.id) {
                        q.held = Some(true);
                    }
                }
            });
        }

        AgentEvent::QueueReleased { session, ids } => {
            crate::session::store::with_meta_mut(session, |meta| {
                for q in &mut meta.queued {
                    if ids.contains(&q.id) {
                        q.held = Some(false);
                    }
                }
            });
        }

        AgentEvent::InputsParked { session, count } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.inputs_parked = *count;
            });
        }

        AgentEvent::SubagentSpawned {
            parent,
            child,
            name,
            ..
        } => {
            if s.session.slices.contains_key(parent) {
                let entry = Entry {
                    id: crate::session::store::next_entry_id("child"),
                    seq: None,
                    ts_ms: now_ms,
                    removed: false,
                    kind: EntryKind::Child {
                        child_id: child.clone(),
                        title: name.clone(),
                        status: "running".to_owned(),
                        summary: None,
                    },
                };
                append_live_entry(s, parent, entry, now_ms);
            }
        }

        AgentEvent::MessageDelivered {
            session,
            from,
            text,
            contact,
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            let kind = if *contact {
                EntryKind::ContactMessage {
                    from: from.clone(),
                    text: text.clone(),
                    direction: "in".to_owned(),
                    files: Vec::new(),
                }
            } else {
                let sender_kind = crate::session::rows::peer_label_kind(from)
                    .unwrap_or(if from == "parent" { "parent" } else { "peer" })
                    .to_owned();
                EntryKind::Peer {
                    origin_id: String::new(),
                    sender: from.clone(),
                    sender_kind,
                    text: text.clone(),
                    guest: false,
                    files: Vec::new(),
                }
            };
            let entry = Entry {
                id: crate::session::store::next_entry_id("msg"),
                seq: None,
                ts_ms: now_ms,
                removed: false,
                kind,
            };
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::ModelChanged { session, model } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.model = Some(model.clone());
            }
        }

        AgentEvent::HarnessModelChanged { session, model } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.harness_model = Some(model.clone());
            });
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.model = Some(model.clone());
            }
        }

        AgentEvent::EffortChanged { session, effort } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.effort = effort.clone();
            });
        }

        AgentEvent::Compacting { session, .. } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.compacting = true;
            });
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.activity = SessionActivity::Compacting;
            }
        }

        AgentEvent::Compacted {
            session,
            before,
            after,
            epoch,
            folded,
            ..
        } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.compacting = false;
                meta.context_estimate = Some(*after);
            });
            if !s.session.slices.contains_key(session) {
                return;
            }
            {
                let slice = crate::session::store::slice_mut(s, session);
                // Freshness guard: drop any in-flight `load_earlier` pages predating compaction.
                crate::session::store::bump_freshness(slice);
                slice.activity = if slice.running {
                    SessionActivity::Thinking
                } else {
                    SessionActivity::Idle
                };
            }
            let entry = Entry {
                id: format!("compact-epoch-{epoch}"),
                seq: None,
                ts_ms: now_ms,
                removed: false,
                kind: EntryKind::Compacted {
                    before_tokens: u64::from(*before),
                    after_tokens: u64::from(*after),
                    summary: Some(format!("Folded {folded} messages (epoch {epoch})")),
                },
            };
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::Harvesting { session } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.harvesting = true;
            });
        }

        AgentEvent::Harvested { session, .. } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.harvesting = false;
            });
        }

        AgentEvent::SkillsChanged { session, skills } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.skills = skills.clone();
            });
        }

        AgentEvent::TitleChanged { session, title, .. } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.title = title.clone();
            }
        }

        AgentEvent::Suggestions { session, items, .. } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.next_steps = items.clone();
            }
        }

        AgentEvent::SessionDeleted { session } => {
            crate::session::store::unload_session(s, session);
        }

        AgentEvent::SessionOwnerChanged {
            session,
            owner,
            here,
            moved_from,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.owner_offline = if *here { None } else { Some(owner.clone()) };
            }
            if let Some(from) = moved_from {
                let entry = Entry {
                    id: crate::session::store::next_entry_id("moved"),
                    seq: None,
                    ts_ms: now_ms,
                    removed: false,
                    kind: EntryKind::Moved {
                        from_host: from.clone(),
                        to_host: owner.clone(),
                    },
                };
                append_live_entry(s, session, entry, now_ms);
            }
        }

        AgentEvent::ContextChanged {
            session,
            reason,
            revision,
        } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.context_revision = revision.clone();
            });
            let is_loaded = s
                .session
                .slices
                .get(session)
                .is_some_and(|sl| sl.loaded);
            if is_loaded {
                // Reload bumps `freshness` + `prefix_version`, preserving removed tombstones from history.
                crate::session::store::reload_session(s, session, reason == "settled");
            }
        }

        AgentEvent::TodoChanged { session, snapshot } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                crate::session::store::apply_todo_snapshot(slice, session, snapshot.clone());
            }
        }

        AgentEvent::VisionProgress {
            session,
            model,
            seq,
            stage,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            match stage {
                VisionStage::Questioning => {
                    if let Some(slice) = s.session.slices.get_mut(session) {
                        slice.status_text = Some(format!("Preparing vision question ({model})…"));
                    }
                }
                VisionStage::Inspecting => {
                    if let Some(slice) = s.session.slices.get_mut(session) {
                        slice.status_text = Some(format!("Inspecting images ({model})…"));
                    }
                }
                VisionStage::Completed | VisionStage::Failed => {
                    if let Some(slice) = s.session.slices.get_mut(session) {
                        slice.status_text = None;
                    }
                    if let Some(row_seq) = seq {
                        let caption = if *stage == VisionStage::Completed {
                            format!("Vision inspection completed ({model})")
                        } else {
                            format!("Vision inspection failed ({model})")
                        };
                        let entry = Entry {
                            id: format!("seq-{row_seq}"),
                            seq: Some(*row_seq),
                            ts_ms: now_ms,
                            removed: false,
                            kind: EntryKind::Vision {
                                caption,
                                image_path: None,
                                mime: None,
                            },
                        };
                        append_live_entry(s, session, entry, now_ms);
                    }
                }
            }
        }

        AgentEvent::StatusChanged {
            session,
            status,
            title,
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.status_text = if status.is_empty() {
                    None
                } else {
                    Some(status.clone())
                };
                if let Some(t) = title {
                    if !t.is_empty() {
                        slice.title = t.clone();
                    }
                }
            }
        }

        AgentEvent::SessionMetadataChanged { session, project } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.project = project.clone();
            }
        }

        AgentEvent::ContextUsed {
            session,
            context,
            size,
            ..
        } => {
            crate::session::store::with_meta_mut(session, |meta| {
                meta.context_estimate = Some(*context);
                if size.is_some() {
                    meta.context_size = *size;
                }
            });
        }

        AgentEvent::TurnResumed {
            session,
            turn,
            kind,
            ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.running = true;
                slice.resume_available = false;
                slice.activity = SessionActivity::Thinking;
            }
            let entry = Entry {
                id: crate::session::store::next_entry_id("resume"),
                seq: None,
                ts_ms: now_ms,
                removed: false,
                kind: EntryKind::Resume {
                    reason: format!("{kind:?}").to_lowercase(),
                    turn_id: Some(turn.clone()),
                },
            };
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::ResumePending { session, .. } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                slice.resume_available = true;
            }
        }

        AgentEvent::ResumeReport {
            session,
            interrupted,
            ..
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                for (cid, _) in interrupted {
                    if let Some(idx) = find_tool_index(&slice.entries, cid) {
                        if let EntryKind::Tool { ref mut status, .. } = slice.entries[idx].kind {
                            *status = ToolStatus::Interrupted;
                        }
                    }
                }
                slice.rows_version = slice.rows_version.wrapping_add(1);
            }
        }

        AgentEvent::TurnSuspended {
            session, reason, ..
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            if let Some(slice) = s.session.slices.get_mut(session) {
                close_tail(&mut slice.entries);
                slice.running = false;
                slice.activity = SessionActivity::Idle;
            }
            let entry = Entry {
                id: crate::session::store::next_entry_id("susp"),
                seq: None,
                ts_ms: now_ms,
                removed: false,
                kind: EntryKind::Interrupted {
                    reason: Some(reason.clone()),
                },
            };
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::PartialDropped { session, .. } => {
            let dropped = if let Some(slice) = s.session.slices.get_mut(session) {
                let drop_last = slice.entries.last().is_some_and(|e| {
                    e.seq.is_none()
                        && matches!(e.kind, EntryKind::Assistant { streaming: true, .. })
                });
                if drop_last {
                    slice.entries.pop();
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if dropped {
                crate::session::store::rebuild_rows(s, session, false);
            }
        }

        AgentEvent::AdvisoryAdded {
            session,
            advisory,
            seq,
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            let entry = advisory_to_entry(advisory, Some(*seq), false, now_ms);
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::ContactFileChanged { session, file } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            upsert_contact_file(s, session, file, now_ms);
        }

        AgentEvent::StreamForked {
            desk,
            stream,
            label,
            fork_seq,
            model,
        } => {
            if let Some(stream_slice) = s.session.slices.get_mut(stream) {
                stream_slice.fork_seq = *fork_seq;
            }
            if s.session.slices.contains_key(desk) {
                let entry = Entry {
                    id: format!("stream-start-{stream}"),
                    seq: None,
                    ts_ms: now_ms,
                    removed: false,
                    kind: EntryKind::StreamStart {
                        stream_id: stream.clone(),
                        label: label.clone(),
                        model: Some(model.clone()),
                    },
                };
                append_live_entry(s, desk, entry, now_ms);
            }
        }

        AgentEvent::StreamNote { session, seq, text } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            let kind = match parse_stream_note(text) {
                Some(inj) => injected_to_entry_kind(inj, Vec::new(), None),
                None => EntryKind::Info {
                    text: text.clone(),
                    subtle: true,
                },
            };
            let entry = Entry {
                id: format!("seq-{seq}"),
                seq: Some(*seq),
                ts_ms: now_ms,
                removed: false,
                kind,
            };
            append_live_entry(s, session, entry, now_ms);
        }

        AgentEvent::SessionActivityChanged {
            session, activity, ..
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                match activity {
                    SessionActivityState::Running => {
                        slice.running = true;
                        if slice.activity == SessionActivity::Idle {
                            slice.activity = SessionActivity::Thinking;
                        }
                    }
                    SessionActivityState::Idle | SessionActivityState::Waiting => {
                        slice.running = false;
                        if !matches!(
                            slice.activity,
                            SessionActivity::WaitingApproval | SessionActivity::WaitingAsk
                        ) {
                            slice.activity = SessionActivity::Idle;
                        }
                    }
                }
            }
        }

        _ => {}
    }
}

// ---------------------------------------------------------------------------
// `ToolsJobEvent` Reducer
// ---------------------------------------------------------------------------

fn reduce_job_event(s: &mut State, je: &ToolsJobEvent, now_ms: u64) {
    let _ = now_ms;
    match je {
        ToolsJobEvent::JobStarted {
            session,
            id,
            call_id,
            command,
            kind,
            log,
            name,
            pty,
        } => {
            if !s.session.slices.contains_key(session) {
                return;
            }
            let updated = if let Some(slice) = s.session.slices.get_mut(session) {
                update_tool_meta(
                    &mut slice.entries,
                    call_id,
                    "job",
                    json!({
                        "id": id,
                        "command": command,
                        "kind": kind,
                        "log": log,
                        "name": name,
                        "pty": pty,
                        "status": "running",
                        "lines": [],
                    }),
                )
            } else {
                false
            };
            // Attaching `meta["job"]` makes this tool a standalone `JobCard`: rebuild rows.
            if updated {
                crate::session::store::rebuild_rows(s, session, false);
            }
        }

        ToolsJobEvent::JobOutput { session, id, chunk } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                if let Some(idx) = find_job_entry_index(&slice.entries, id) {
                    if let EntryKind::Tool { ref mut meta, .. } = slice.entries[idx].kind {
                        if let Some(job) = meta.get_mut("job").and_then(|v| v.as_object_mut()) {
                            let mut lines: Vec<String> = job
                                .get("lines")
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|v| v.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default();
                            push_job_chunk(&mut lines, chunk, JOB_LINES);
                            job.insert("lines".to_owned(), json!(lines));
                            slice.rows_version = slice.rows_version.wrapping_add(1);
                        }
                    }
                }
            }
        }

        ToolsJobEvent::JobScreen {
            session,
            id,
            rows,
            cursor,
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                if let Some(idx) = find_job_entry_index(&slice.entries, id) {
                    if let EntryKind::Tool { ref mut meta, .. } = slice.entries[idx].kind {
                        if let Some(job) = meta.get_mut("job").and_then(|v| v.as_object_mut()) {
                            job.insert("screen".to_owned(), json!(rows));
                            job.insert("cursor".to_owned(), json!([cursor.0, cursor.1]));
                            slice.rows_version = slice.rows_version.wrapping_add(1);
                        }
                    }
                }
            }
        }

        ToolsJobEvent::JobFinished {
            session,
            id,
            exit,
            output,
            secs,
            ..
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                if let Some(idx) = find_job_entry_index(&slice.entries, id) {
                    if let EntryKind::Tool { ref mut meta, .. } = slice.entries[idx].kind {
                        if let Some(job) = meta.get_mut("job").and_then(|v| v.as_object_mut()) {
                            let status = match exit {
                                JobExit::Exited(0) => "done",
                                JobExit::Exited(_) => "error",
                                JobExit::Timeout => "timeout",
                                JobExit::Killed => "killed",
                                JobExit::Lost => "lost",
                            };
                            job.insert("status".to_owned(), Value::String(status.to_owned()));
                            job.insert("exit".to_owned(), json!(exit));
                            job.insert("secs".to_owned(), json!(secs));
                            job.insert("output".to_owned(), Value::String(output.clone()));
                            slice.rows_version = slice.rows_version.wrapping_add(1);
                        }
                    }
                }
            }
        }

        ToolsJobEvent::JobIdle {
            session,
            id,
            output,
            quiet_secs,
            ..
        } => {
            if let Some(slice) = s.session.slices.get_mut(session) {
                if let Some(idx) = find_job_entry_index(&slice.entries, id) {
                    if let EntryKind::Tool { ref mut meta, .. } = slice.entries[idx].kind {
                        if let Some(job) = meta.get_mut("job").and_then(|v| v.as_object_mut()) {
                            job.insert("idle_secs".to_owned(), json!(quiet_secs));
                            job.insert("idle_output".to_owned(), Value::String(output.clone()));
                            slice.rows_version = slice.rows_version.wrapping_add(1);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// History Conversion (`reduce.ts` `fromHistory` / `fromHistoryPage`)
// ---------------------------------------------------------------------------

/// Convert a `Loaded.history` page (`Vec<HistoryEntry>`) into transcript `Vec<Entry>`.
pub fn from_history_page(history: &[HistoryEntry]) -> Vec<Entry> {
    let mut out = Vec::with_capacity(history.len());
    for (idx, item) in history.iter().enumerate() {
        out.push(history_entry_to_entry(item, idx));
    }
    out
}

fn history_entry_to_entry(item: &HistoryEntry, fallback_idx: usize) -> Entry {
    match item {
        HistoryEntry::User {
            channel,
            context,
            peer,
            text,
            turn,
            vision,
        } => {
            let seq = context_seq(context.as_ref()).or(*turn);
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let (time_tag, _) = split_time(text);
            let ts_ms = context_ts_ms(context.as_ref())
                .or_else(|| time_tag.as_deref().and_then(parse_rfc3339_ms))
                .unwrap_or(0);
            let id = seq
                .map(|s| format!("seq-{s}"))
                .unwrap_or_else(|| format!("hist-u-{fallback_idx}"));

            let kind = if let Some(v) = vision {
                let first_label = v.observations.first().map(|o| o.source.label.clone());
                EntryKind::Vision {
                    caption: text.clone(),
                    image_path: first_label,
                    mime: None,
                }
            } else if let Some(p) = peer {
                let sender = p
                    .guest
                    .as_ref()
                    .map(|g| g.name.clone())
                    .unwrap_or_else(|| p.from.clone());
                let sender_kind = if p.guest.is_some() {
                    "guest".to_owned()
                } else if p.contact_mode.is_some() {
                    "contact".to_owned()
                } else {
                    "peer".to_owned()
                };
                EntryKind::Peer {
                    origin_id: p.id.clone(),
                    sender,
                    sender_kind,
                    text: text.clone(),
                    guest: p.guest.is_some(),
                    files: Vec::new(),
                }
            } else {
                let attachments = context_attachments(context.as_ref());
                let ch = channel.as_ref().map(channel_label);
                let injected = classify_injected(text);
                injected_to_entry_kind(injected, attachments, ch)
            };

            Entry {
                id,
                seq,
                ts_ms,
                removed,
                kind,
            }
        }

        HistoryEntry::Assistant {
            context,
            text,
            turn,
        } => {
            let seq = context_seq(context.as_ref());
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let ts_ms = context_ts_ms(context.as_ref()).unwrap_or(0);
            let id = seq
                .map(|s| format!("seq-{s}"))
                .unwrap_or_else(|| format!("hist-a-{fallback_idx}"));
            let _ = turn;
            Entry {
                id,
                seq,
                ts_ms,
                removed,
                kind: EntryKind::Assistant {
                    text: text.clone(),
                    streaming: false,
                    model: None,
                    stop_reason: None,
                    usage: None,
                    stamp: context.as_ref().and_then(|c| c.at.clone()),
                },
            }
        }

        HistoryEntry::Reasoning {
            context,
            text,
            thinking_ms,
            turn,
        } => {
            let seq = context_seq(context.as_ref());
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let ts_ms = context_ts_ms(context.as_ref()).unwrap_or(0);
            let id = seq
                .map(|s| format!("seq-{s}-r"))
                .unwrap_or_else(|| format!("hist-r-{fallback_idx}"));
            let _ = turn;
            Entry {
                id,
                seq,
                ts_ms,
                removed,
                kind: EntryKind::Reasoning {
                    text: text.clone(),
                    streaming: false,
                    duration_ms: *thinking_ms,
                },
            }
        }

        HistoryEntry::Tool {
            args,
            call_id,
            context,
            files,
            mcp_app,
            name,
            result,
        } => {
            let seq = context_seq(context.as_ref());
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let ts_ms = context_ts_ms(context.as_ref()).unwrap_or(0);
            let id = if !call_id.is_empty() {
                format!("tool-{call_id}")
            } else {
                format!("hist-t-{fallback_idx}")
            };

            let (output, status) = match result {
                Some((out, is_err)) => (
                    Some(json!({ "output": out, "is_error": is_err })),
                    if *is_err {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Done
                    },
                ),
                None => (None, ToolStatus::Running),
            };

            let mut meta_map = serde_json::Map::new();
            if !files.is_empty() {
                meta_map.insert("files".to_owned(), json!(files));
            }
            if let Some(app_ref) = mcp_app {
                if let Ok(v) = serde_json::to_value(app_ref) {
                    meta_map.insert("mcp_app".to_owned(), v);
                }
            }
            let atts = context_attachments(context.as_ref());
            if !atts.is_empty() {
                if let Ok(v) = serde_json::to_value(&atts) {
                    meta_map.insert("attachments".to_owned(), v);
                }
            }

            Entry {
                id,
                seq,
                ts_ms,
                removed,
                kind: EntryKind::Tool {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    input: args.clone(),
                    output,
                    status,
                    started_ms: ts_ms,
                    ended_ms: if result.is_some() { Some(ts_ms) } else { None },
                    meta: Value::Object(meta_map),
                },
            }
        }

        HistoryEntry::Compacted {
            context,
            epoch,
            style,
            summary,
        } => {
            let seq = context_seq(context.as_ref());
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let ts_ms = context_ts_ms(context.as_ref()).unwrap_or(0);
            let _ = style;
            Entry {
                id: format!("compact-epoch-{epoch}"),
                seq,
                ts_ms,
                removed,
                kind: EntryKind::Compacted {
                    before_tokens: 0,
                    after_tokens: 0,
                    summary: if summary.is_empty() {
                        None
                    } else {
                        Some(summary.clone())
                    },
                },
            }
        }

        HistoryEntry::Error { context, text } => {
            let seq = context_seq(context.as_ref());
            let ts_ms = context_ts_ms(context.as_ref()).unwrap_or(0);
            Entry {
                id: seq
                    .map(|s| format!("seq-{s}-err"))
                    .unwrap_or_else(|| format!("hist-err-{fallback_idx}")),
                seq,
                ts_ms,
                removed: false,
                kind: EntryKind::Error {
                    message: text.clone(),
                    code: None,
                    retryable: false,
                    message_file: None,
                },
            }
        }

        HistoryEntry::Interrupted { at, context, text } => {
            let seq = context_seq(context.as_ref());
            let ts_ms = context_ts_ms(context.as_ref())
                .or_else(|| parse_rfc3339_ms(at))
                .unwrap_or(0);
            Entry {
                id: seq
                    .map(|s| format!("seq-{s}-int"))
                    .unwrap_or_else(|| format!("hist-int-{fallback_idx}")),
                seq,
                ts_ms,
                removed: false,
                kind: EntryKind::Interrupted {
                    reason: if text.is_empty() {
                        None
                    } else {
                        Some(text.clone())
                    },
                },
            }
        }

        HistoryEntry::Advisory { advisory, context } => {
            let seq = context_seq(context.as_ref());
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let ts_ms = context_ts_ms(context.as_ref())
                .unwrap_or_else(|| advisory.at_ms.max(0) as u64);
            advisory_to_entry(advisory, seq, removed, ts_ms)
        }

        HistoryEntry::Moved { context, moved } => {
            let seq = context_seq(context.as_ref());
            let removed = context.as_ref().is_some_and(|c| c.removed);
            let ts_ms = context_ts_ms(context.as_ref())
                .or_else(|| parse_rfc3339_ms(&moved.at))
                .unwrap_or(0);
            Entry {
                id: seq
                    .map(|s| format!("seq-{s}-moved"))
                    .unwrap_or_else(|| format!("hist-moved-{fallback_idx}")),
                seq,
                ts_ms,
                removed,
                kind: EntryKind::Moved {
                    from_host: moved.from.clone(),
                    to_host: moved.to.clone(),
                },
            }
        }
    }
}

/// Fold `cell_output` / `cell_runs` follow-up metadata cleanly after history conversion.
pub fn fold_cells(_entries: &mut Vec<Entry>) {
    // Cell results remain indexed entries so `rows.rs` can adopt them into Python runs cleanly.
}

/// Close any streaming tail entries (`Assistant` / `Reasoning`).
pub fn close_tail(entries: &mut [Entry]) {
    for e in entries.iter_mut().rev().take(6) {
        match &mut e.kind {
            EntryKind::Assistant { streaming, .. } => {
                *streaming = false;
            }
            EntryKind::Reasoning { streaming, .. } => {
                *streaming = false;
            }
            _ => {}
        }
    }
}

/// Mark any still-running tools or streaming entries as interrupted/closed when a session is idle.
pub fn interrupt_dangling(entries: &mut [Entry]) {
    for e in entries.iter_mut() {
        match &mut e.kind {
            EntryKind::Assistant { streaming, .. } => *streaming = false,
            EntryKind::Reasoning { streaming, .. } => *streaming = false,
            EntryKind::Tool { status, .. } if *status == ToolStatus::Running => {
                *status = ToolStatus::Interrupted;
            }
            _ => {}
        }
    }
}

/// Mark specific stored `seq` entries as `removed = true` tombstones in-place without deleting them
/// so row indices stay stable and `Tombstone` cards render in place.
pub fn mark_context_removed(s: &mut State, session_id: &str, target_seqs: &[i64]) {
    if target_seqs.is_empty() {
        return;
    }
    let mut changed = false;
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        crate::session::store::bump_freshness(slice);
        for e in &mut slice.entries {
            if let Some(seq) = e.seq {
                if target_seqs.contains(&seq) && !e.removed {
                    e.removed = true;
                    changed = true;
                }
            }
        }
    }
    if changed {
        crate::session::store::rebuild_rows(s, session_id, true);
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn append_live_entry(s: &mut State, session_id: &str, entry: Entry, now_ms: u64) {
    {
        let slice = crate::session::store::slice_mut(s, session_id);
        if let Some(seq) = entry.seq {
            if slice.entries.iter().any(|e| e.seq == Some(seq)) {
                return;
            }
        }
        slice.entries.push(entry);
    }
    crate::session::store::rebuild_rows(s, session_id, false);
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        crate::session::scroll::note_live_rows(slice, now_ms);
    }
}

fn close_streaming_reasoning(entries: &mut [Entry]) {
    if let Some(last) = entries.last_mut() {
        if let EntryKind::Reasoning { streaming, .. } = &mut last.kind {
            *streaming = false;
        }
    }
}

fn close_streaming_assistant(entries: &mut [Entry]) {
    if let Some(last) = entries.last_mut() {
        if let EntryKind::Assistant { streaming, .. } = &mut last.kind {
            *streaming = false;
        }
    }
}

fn find_tool_index(entries: &[Entry], call_id: &str) -> Option<usize> {
    entries.iter().rposition(|e| {
        matches!(&e.kind, EntryKind::Tool { call_id: cid, .. } if cid == call_id)
    })
}

fn find_job_entry_index(entries: &[Entry], job_id: &str) -> Option<usize> {
    entries.iter().rposition(|e| {
        matches!(
            &e.kind,
            EntryKind::Tool { meta, .. }
                if meta.get("job").and_then(|j| j.get("id")).and_then(|v| v.as_str()) == Some(job_id)
        )
    })
}

fn update_tool_meta(entries: &mut [Entry], call_id: &str, key: &str, val: Value) -> bool {
    let Some(idx) = find_tool_index(entries, call_id) else {
        return false;
    };
    if let EntryKind::Tool { ref mut meta, .. } = entries[idx].kind {
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let Some(obj) = meta.as_object_mut() {
            obj.insert(key.to_owned(), val);
            return true;
        }
    }
    false
}

fn upsert_contact_file(s: &mut State, session_id: &str, file: &ContactFile, now_ms: u64) {
    let transfer_id = format!("{}:{}", file.holder, file.id);
    let status = match &file.variant {
        ContactFileVariant::In { state } => format!("{state:?}").to_lowercase(),
        ContactFileVariant::Out { state } => format!("{state:?}").to_lowercase(),
    };
    let mut updated = false;
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        for e in slice.entries.iter_mut().rev() {
            if let EntryKind::File {
                transfer_id: ref tid,
                ref mut size,
                status: ref mut st,
                ..
            } = e.kind
            {
                if tid == &transfer_id {
                    if let Some(sz) = file.size {
                        *size = sz;
                    }
                    *st = status.clone();
                    slice.rows_version = slice.rows_version.wrapping_add(1);
                    updated = true;
                    break;
                }
            }
        }
    }
    if !updated {
        let entry = Entry {
            id: format!("file-{transfer_id}"),
            seq: None,
            ts_ms: now_ms,
            removed: false,
            kind: EntryKind::File {
                transfer_id,
                name: file.name.clone(),
                size: file.size.unwrap_or(0),
                mime: Some(file.media_type.clone()),
                status,
            },
        };
        append_live_entry(s, session_id, entry, now_ms);
    }
}

fn advisory_to_entry(advisory: &Advisory, seq: Option<i64>, removed: bool, ts_ms: u64) -> Entry {
    let text = advisory
        .notes
        .iter()
        .map(|n| n.note.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let kind = match &advisory.variant {
        AdvisoryVariant::Review => "review".to_owned(),
        AdvisoryVariant::Consultation { .. } => "consultation".to_owned(),
    };
    Entry {
        id: seq
            .map(|s| format!("seq-{s}-adv"))
            .unwrap_or_else(|| crate::session::store::next_entry_id("adv")),
        seq,
        ts_ms,
        removed,
        kind: EntryKind::Advisory {
            text,
            model: None,
            kind,
        },
    }
}

fn context_seq(ctx: Option<&ContextEntry>) -> Option<i64> {
    match ctx?.target {
        AgentContextTarget::Message { seq } => Some(seq),
        _ => None,
    }
}

fn context_ts_ms(ctx: Option<&ContextEntry>) -> Option<u64> {
    ctx?.at.as_deref().and_then(parse_rfc3339_ms)
}

fn context_attachments(ctx: Option<&ContextEntry>) -> Vec<AttachmentRef> {
    let Some(c) = ctx else {
        return Vec::new();
    };
    c.attachments
        .iter()
        .filter(|a| !a.removed)
        .map(|a| AttachmentRef {
            name: a.name.clone(),
            path: a.path.clone(),
            mime: Some(a.mime.clone()),
            size: None,
        })
        .collect()
}

fn channel_label(ch: &ChannelOrigin) -> String {
    let via = match ch.via {
        ChannelVia::Slack => "slack",
        ChannelVia::Signal => "signal",
        ChannelVia::Telegram => "telegram",
        ChannelVia::Whatsapp => "whatsapp",
        ChannelVia::Plugin => "plugin",
    };
    match (&ch.title, &ch.from) {
        (Some(t), _) if !t.is_empty() => format!("{via}:{t}"),
        (_, Some(f)) if !f.is_empty() => format!("{via}:{f}"),
        _ => via.to_owned(),
    }
}
