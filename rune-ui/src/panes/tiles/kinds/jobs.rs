//! Port of `crates/desktop/ui/src/components/tiles/kinds/jobs.tsx`:
//! renders either the session `JobsSheet` (`crate::session::sheets::view_jobs_sheet`) or, when
//! opened for a specific background job log (`props.jobId` / `props.ansi`), the live ANSI job
//! log viewer (`crate::session::view_cards::view_job_log`) with a Stop action (`CancelJob`).

use rune::{Cx, El, Tx, col, text};

use crate::app::State;
use crate::icons;
use crate::panes::lib_panes::is_draft;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, header_icon_button};
use crate::panes::TileRecord;
use crate::theme::{text_sm, tok, weight};
use crate::wire::methods::CancelJob;

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let tile_id = tile.id.clone();
    let host_session = host::host_session_of(s, tile);

    let job_id = tile
        .props
        .get("jobId")
        .or_else(|| tile.props.get("job_id"))
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty());

    if let Some(jid) = job_id {
        let ansi = tile
            .props
            .get("ansi")
            .or_else(|| tile.props.get("output"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let running = tile
            .props
            .get("running")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let mut actions = Vec::new();
        if running && let Some(sess) = host_session.map(str::to_owned) {
            let cancel_jid = jid.to_string();
            let cancel_tid = tile_id.clone();
            actions.push(header_icon_button(
                cx,
                format!("tile/{tile_id}/job-cancel"),
                "Stop job",
                icons::square(14.0, t.status_danger_fg),
                false,
                move |s: &mut State, _tx: &mut Tx| {
                    let tid = cancel_tid.clone();
                    s.rpc.call::<CancelJob>(
                        (sess.clone(), cancel_jid.clone()),
                        move |s, res, _tx| {
                            if res.is_ok()
                                && let Some(rec) = s.panes.tiles.get_mut(&tid)
                                && let Some(obj) = rec.props.as_object_mut()
                            {
                                obj.insert(
                                    "running".to_string(),
                                    serde_json::Value::Bool(false),
                                );
                            }
                        },
                    );
                },
            ));
        }

        let copy_ansi = ansi.to_string();
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/job-copy"),
            "Copy output",
            icons::copy(15.0, t.fg_secondary).group_color(t.foreground),
            copy_ansi.is_empty(),
            move |_s: &mut State, tx: &mut Tx| {
                tx.copy(copy_ansi.clone());
            },
        ));

        let log_key = format!("tile/{tile_id}/job-log");
        let body = crate::session::view_cards::view_job_log(s, cx, &log_key, ansi, running);
        return tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, actions, body);
    }

    let body = match host_session {
        Some(session_id) if !session_id.is_empty() && !is_draft(session_id) => {
            crate::session::sheets::view_jobs_sheet(s, cx, session_id)
        }
        _ => col()
            .key(format!("tile/{tile_id}/jobs-empty"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No background jobs for this session yet.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
    };

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
