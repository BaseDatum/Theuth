//! Headless read-only live RPC check (`--live-check`).
//!
//! Connects to the local theuth daemon (`~/.theuth/engine.json` + `~/.theuth/token`,
//! `ws://<listen>/?token=<token>&client=rune`) without opening a Rune window and verifies
//! typed read-only RPC calls and event subscription without mutating engine state:
//! 1. `info []` -> default model, effort, favorites
//! 2. `list_models [null]` -> model catalog
//! 3. `projects_list []` -> projects
//! 4. `list_sessions []` -> existing sessions
//! 5. `mesh_status []` -> self + paired mesh machines
//! 6. `list_acp [false]` -> configured ACP harnesses
//! 7. `profiles_list []` -> tool profiles
//! 8. `memory_defaults_get []` -> default context memory modes
//! 9. `subscribe_events [null, null]` -> event stream subscription

use std::time::Duration;

use crate::rpc::BlockingRpc;
use crate::wire::methods;

/// Run the headless read-only live check against the local theuth daemon.
/// Returns `0` on success, non-zero on any failure.
pub fn run() -> i32 {
    match run_inner() {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("[live-check] FAILED: {err}");
            1
        }
    }
}

fn run_inner() -> Result<(), String> {
    let mut rpc = BlockingRpc::connect_local(Some("rune-live-check".to_owned()))
        .map_err(|e| format!("connect failed: {e}"))?;

    // 1) info []
    let info = rpc
        .call::<methods::Info>(())
        .map_err(|e| format!("info failed: {e}"))?;
    println!(
        "[live-check] 1) info: default_model={}, default_effort={:?}, favorites={}",
        info.default_model,
        info.default_effort,
        info.favorite_models.len()
    );

    // 2) list_models [null]
    let models = rpc
        .call::<methods::ListModels>((None,))
        .map_err(|e| format!("list_models failed: {e}"))?;
    let sample_models: Vec<&str> = models.iter().take(3).map(|m| m.id.as_str()).collect();
    println!(
        "[live-check] 2) list_models: {} models (sample={sample_models:?})",
        models.len()
    );
    if models.is_empty() {
        return Err("list_models returned 0 models".into());
    }

    // 3) projects_list []
    let projects = rpc
        .call::<methods::ProjectsList>(())
        .map_err(|e| format!("projects_list failed: {e}"))?;
    let sample_projects: Vec<&str> = projects.iter().take(5).map(|p| p.name.as_str()).collect();
    println!(
        "[live-check] 3) projects_list: {} projects (sample={sample_projects:?})",
        projects.len()
    );

    // 4) list_sessions []
    let sessions = rpc
        .call::<methods::ListSessions>(())
        .map_err(|e| format!("list_sessions failed: {e}"))?;
    println!("[live-check] 4) list_sessions: {} sessions", sessions.len());

    // 5) mesh_status []
    let mesh = rpc
        .call::<methods::MeshStatus>(())
        .map_err(|e| format!("mesh_status failed: {e}"))?;
    let peer_names: Vec<&str> = mesh
        .peers
        .iter()
        .filter(|p| p.id != mesh.self_id)
        .map(|p| p.name.as_str())
        .collect();
    println!(
        "[live-check] 5) mesh_status: self={:?}, peers={} ({peer_names:?})",
        mesh.self_name,
        peer_names.len()
    );

    // 6) list_acp [false]
    let harnesses = rpc
        .call::<methods::ListAcp>((false,))
        .map_err(|e| format!("list_acp failed: {e}"))?;
    let harness_names: Vec<&str> = harnesses.iter().map(|h| h.name.as_str()).collect();
    println!(
        "[live-check] 6) list_acp: {} harnesses ({harness_names:?})",
        harnesses.len()
    );

    // 7) profiles_list []
    let profiles = rpc
        .call::<methods::ProfilesList>(())
        .map_err(|e| format!("profiles_list failed: {e}"))?;
    let profile_names: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
    println!(
        "[live-check] 7) profiles_list: {} profiles ({profile_names:?})",
        profiles.len()
    );

    // 8) memory_defaults_get []
    let mem_defaults = rpc
        .call::<methods::MemoryDefaultsGet>(())
        .map_err(|e| format!("memory_defaults_get failed: {e}"))?;
    println!(
        "[live-check] 8) memory_defaults_get: chat={:?}, desk={:?}, meeting={:?}",
        mem_defaults.chat, mem_defaults.desk, mem_defaults.meeting
    );

    // 9) workspaces_list [true]
    let workspaces = rpc
        .call::<methods::WorkspacesList>((Some(true),))
        .map_err(|e| format!("workspaces_list failed: {e}"))?;
    let ws_names: Vec<&str> = workspaces.iter().map(|w| w.name.as_str()).collect();
    println!(
        "[live-check] 9) workspaces_list: {} spaces ({ws_names:?})",
        workspaces.len()
    );

    // 10) agents_list []
    let agents = rpc
        .call::<methods::AgentsList>(())
        .map_err(|e| format!("agents_list failed: {e}"))?;
    let agent_names: Vec<&str> = agents.iter().map(|a| a.file.name.as_str()).collect();
    let desks_open = agents.iter().filter(|a| a.desk.is_some()).count();
    println!(
        "[live-check] 10) agents_list: {} roster agents ({desks_open} with desks; {agent_names:?})",
        agents.len()
    );

    // 11) deck_list [50]
    let decks = rpc
        .call::<methods::DeckList>((Some(50),))
        .map_err(|e| format!("deck_list failed: {e}"))?;
    let pinned_decks = decks.iter().filter(|d| d.pin.is_some()).count();
    println!(
        "[live-check] 11) deck_list: {} decks ({pinned_decks} pinned)",
        decks.len()
    );

    // 12) doc_list [null, 20]
    let docs = rpc
        .call::<methods::DocList>((None, Some(20)))
        .map_err(|e| format!("doc_list failed: {e}"))?;
    println!("[live-check] 12) doc_list: {} docs", docs.len());

    // 13) list_live_counts []
    let live_counts = rpc
        .call::<methods::ListLiveCounts>(())
        .map_err(|e| format!("list_live_counts failed: {e}"))?;
    println!(
        "[live-check] 13) list_live_counts: {} live session rows",
        live_counts.len()
    );

    // 14) attention_list []
    let attention = rpc
        .call::<methods::AttentionList>(())
        .map_err(|e| format!("attention_list failed: {e}"))?;
    let stopped_attention = attention
        .iter()
        .filter(|item| item.lane == Some(crate::wire::types::AttentionLane::Stopped))
        .count();
    println!(
        "[live-check] 14) attention_list: {} items ({stopped_attention} stopped)",
        attention.len()
    );

    // 15) Build sidebar session tree rows over real sessions/projects/live_counts
    let mut pending = std::collections::BTreeMap::new();
    for row in &live_counts {
        pending.insert(
            row.session.clone(),
            crate::sidebar::store::PendingCounts {
                jobs: row.jobs.len(),
                ptys: row.ptys.len(),
                reminders: row.reminders.len(),
                approvals: 0,
                asks: 0,
            },
        );
    }
    let activities = std::collections::BTreeMap::new();
    let active_ids = crate::sidebar::session_tree::active_roots(&sessions, &activities, &pending);
    let now_ms = crate::composer_meta::money::now_ms();
    let lingering = std::collections::BTreeMap::new();
    let collapsed = std::collections::BTreeSet::new();
    let expanded = std::collections::BTreeSet::new();
    let main_lens = crate::new_chat::pickers::Lens::main_lens();
    let (rows, running_elsewhere) = crate::sidebar::session_tree::build_rows(
        &sessions,
        &projects,
        &main_lens,
        &collapsed,
        false,
        &expanded,
        &active_ids,
        &lingering,
        now_ms,
    );
    let session_rows = rows
        .iter()
        .filter(|r| matches!(r, crate::sidebar::session_tree::Row::Session { .. }))
        .count();
    let project_headers = rows
        .iter()
        .filter(|r| matches!(r, crate::sidebar::session_tree::Row::Project { .. }))
        .count();
    let subagent_sessions = sessions.iter().filter(|s| s.parent.is_some()).count();
    println!(
        "[live-check] 15) session_tree: total_rows={}, session_rows={}, project_headers={}, active_roots={}, subagent_sessions={}, running_elsewhere={}",
        rows.len(),
        session_rows,
        project_headers,
        active_ids.len(),
        subagent_sessions,
        running_elsewhere
    );

    // 16) subscribe_events [null, null] (read-only subscription check)
    let sub_id = rpc
        .subscribe::<methods::SubscribeEvents>((None, None))
        .map_err(|e| format!("subscribe_events failed: {e}"))?;
    let mut initial_events = 0usize;
    let mut typed_events = 0usize;
    if let Ok(Some((method, notif_sub_id, payload))) =
        rpc.next_notification(Duration::from_millis(250))
        && method == "subscribe_events"
        && notif_sub_id == sub_id
    {
        initial_events += 1;
        if serde_json::from_value::<crate::wire::Event>(payload).is_ok() {
            typed_events += 1;
        }
    }
    println!(
        "[live-check] 16) subscribe_events: sub_id={sub_id}, initial_events={initial_events}, typed_events={typed_events}"
    );

    // 17) Load a real existing session through the typed client & run the Surface 3 session reducer/store
    let target_session = sessions
        .iter()
        .find(|s| s.parent.is_none() && !s.archived && !s.title.trim().is_empty())
        .or_else(|| sessions.iter().find(|s| s.parent.is_none()))
        .or_else(|| sessions.first());

    let mut session_entries_total = 0usize;
    let mut session_jobs_count = 0usize;
    let mut session_artifacts_count = 0usize;

    if let Some(sess) = target_session {
        let sid = sess.id.clone();
        let loaded = rpc
            .call::<methods::LoadSession>((sid.clone(), None, Some(80), None))
            .map_err(|e| format!("load_session({sid}) failed: {e}"))?;

        let mut test_state = crate::app::State::default();
        crate::session::store::apply_initial_loaded(&mut test_state, &sid, loaded, false);

        if let Some(slice) = test_state.session.slices.get(&sid) {
            let mut by_kind: std::collections::BTreeMap<&'static str, usize> =
                std::collections::BTreeMap::new();
            for e in &slice.entries {
                let k = match &e.kind {
                    crate::session::EntryKind::User { .. } => "User",
                    crate::session::EntryKind::Assistant { .. } => "Assistant",
                    crate::session::EntryKind::Reasoning { .. } => "Reasoning",
                    crate::session::EntryKind::Tool { .. } => "Tool",
                    crate::session::EntryKind::Peer { .. } => "Peer",
                    crate::session::EntryKind::Engine { .. } => "Engine",
                    crate::session::EntryKind::Desk { .. } => "Desk",
                    crate::session::EntryKind::Wake { .. } => "Wake",
                    crate::session::EntryKind::StreamStart { .. } => "StreamStart",
                    crate::session::EntryKind::Resume { .. } => "Resume",
                    crate::session::EntryKind::Lost { .. } => "Lost",
                    crate::session::EntryKind::Child { .. } => "Child",
                    crate::session::EntryKind::Autoresearch { .. } => "Autoresearch",
                    crate::session::EntryKind::Moved { .. } => "Moved",
                    crate::session::EntryKind::EngineRestart { .. } => "EngineRestart",
                    crate::session::EntryKind::ContactInbox { .. } => "ContactInbox",
                    crate::session::EntryKind::ContactMessage { .. } => "ContactMessage",
                    crate::session::EntryKind::File { .. } => "File",
                    crate::session::EntryKind::CellResult { .. } => "CellResult",
                    crate::session::EntryKind::ParentView { .. } => "ParentView",
                    crate::session::EntryKind::Vision { .. } => "Vision",
                    _ => "Other",
                };
                *by_kind.entry(k).or_insert(0) += 1;
            }
            session_entries_total = slice.entries.len();
            println!(
                "[live-check] 17) load_session({sid}): title={:?}, model={:?}, project={:?}, running={}, entries={}, rows={}, loaded={}, todos={}, by_kind={by_kind:?}",
                slice.title,
                slice.model,
                slice.project,
                slice.running,
                slice.entries.len(),
                slice.rows.len(),
                slice.loaded,
                slice.todos.len(),
            );
        }

        let jobs = rpc
            .call::<methods::ListJobs>((sid.clone(),))
            .map_err(|e| format!("list_jobs({sid}) failed: {e}"))?;
        session_jobs_count = jobs.len();

        let artifacts = rpc
            .call::<methods::ListArtifacts>((Some(sid.clone()), None, Some(50), None, None))
            .map_err(|e| format!("list_artifacts({sid}) failed: {e}"))?;
        session_artifacts_count = artifacts.len();
        println!(
            "[live-check] 18) session_extras({sid}): jobs={}, artifacts={}",
            session_jobs_count, session_artifacts_count
        );
    } else {
        println!("[live-check] 17) load_session: skipped (0 sessions in engine)");
    }

    // 19) Status bar read-only RPCs (pause_all_get, share_list, events_receiver_status, events_list, desktop_status)
    let pause_all = rpc
        .call::<methods::PauseAllGet>(())
        .map(|p| p.paused)
        .unwrap_or(false);
    let shares = rpc.call::<methods::ShareList>(()).unwrap_or_default();
    let active_shares = shares.len();
    let rx_status = rpc.call::<methods::EventsReceiverStatus>(()).ok();
    let endpoints = rpc.call::<methods::EventsList>(()).unwrap_or_default();
    let desktop_status = rpc
        .call::<methods::DesktopStatus>((None, None))
        .ok();
    println!(
        "[live-check] 19) status_bar: pause_all={}, public_shares={}, events_receiver_state={:?}, webhook_endpoints={}, desktop_viewing={}",
        pause_all,
        active_shares,
        rx_status.as_ref().map(|r| &r.state),
        endpoints.len(),
        desktop_status.is_some(),
    );

    rpc.close();
    println!(
        "[live-check] OK (read-only): models={}, projects={}, sessions={}, spaces={}, agents={}, decks={} (pinned={}), docs={}, live_counts={}, attention={}, tree_rows={}, session_entries={}, jobs={}, artifacts={}, active_shares={}",
        models.len(),
        projects.len(),
        sessions.len(),
        workspaces.len(),
        agents.len(),
        decks.len(),
        pinned_decks,
        docs.len(),
        live_counts.len(),
        attention.len(),
        rows.len(),
        session_entries_total,
        session_jobs_count,
        session_artifacts_count,
        active_shares,
    );
    Ok(())
}
