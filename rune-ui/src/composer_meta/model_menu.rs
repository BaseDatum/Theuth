//! Port of `crates/desktop/ui/src/components/chat/ModelMenu.tsx`.
//!
//! Renders `ComposerModel` on the composer toolbar: quiet `"Model · effort ⌄"` label that
//! shortens in steps (`Full` -> `Short` -> `Family` -> `Sparkles` icon) as room narrows, opening
//! the anchored popover above the composer with `ModelCommand` (Models + Advisor + Knowledge
//! harvester levels) or `HarnessPicker` for external ACP harnesses.
//!
//! New-chat stability (`Composer.new-chat-model.test.ts`): on `Route::NewChat`, picking a model
//! or effort updates `s.meta.draft_pick` locally (never calling `set_model`/`set_effort` on the
//! engine's global defaults) and remains visible without flashing back while `create_session`,
//! `send_input`, and `navigate` are in flight.

use std::collections::HashMap;
use std::rc::Rc;

use rune::{Align, Color, Cx, El, Side, TextStyle, Tx, col, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::theme::tok;
use crate::ui::{self, ButtonSize, ButtonVariant};
use crate::wire::methods;
use crate::wire::types::{AdvisorState, ConfigOption, ModelInfo};

use super::model_label::{ModelStep, RESUME_ROOM, model_labels, step_for_room};
use super::model_picker::{
    EffortProps, ModelPickerProps, lead_row_button, model_picker, quiet_model_trigger, stub_model,
};
use super::model_search::{harness_current, harness_groups, is_harness_session};
use super::{ModelMenuLevel, ModelPickerState};

/// Props for `composer_model`.
#[derive(Clone, Debug, Default)]
pub struct ComposerModelProps {
    /// Explicit session id; if `None`, derived from `s.route`.
    pub session: Option<String>,
    /// Measured slot width in logical points; if `None`, read from `cx.layout_size("composer-meta/model-slot")`.
    pub room: Option<f32>,
}

const POPOVER_KEY: &str = "composer-meta/model-popover";
const TRIGGER_KEY: &str = "composer-meta/model-trigger";

fn knowledge_harvester_default_name(
    fallback: Option<&ModelInfo>,
    models: &[ModelInfo],
) -> String {
    match fallback {
        Some(f) => models
            .iter()
            .find(|x| x.id == f.id)
            .map(|x| x.name.clone())
            .unwrap_or_else(|| {
                if f.name.is_empty() {
                    f.id.clone()
                } else {
                    f.name.clone()
                }
            }),
        None => "chat model".to_owned(),
    }
}

/// Apply a model pick: draft-only on `NewChat`, or `set_model` RPC on `Session(id)`.
fn select_model(s: &mut State, session: Option<String>, id: String, tx: &mut Tx) {
    match session {
        None => {
            // An effort the new model does not offer would reject create_session: fall back to default.
            let keep_effort = s.meta.draft_pick.effort.as_ref().and_then(|eff| {
                s.meta
                    .models
                    .iter()
                    .find(|m| m.id == id)
                    .is_some_and(|m| m.efforts.iter().any(|e| e == eff))
                    .then(|| eff.clone())
            });
            s.meta.draft_pick.model = Some(id);
            s.meta.draft_pick.effort = keep_effort;
            tx.instant();
        }
        Some(sid) => {
            let sid_cb = sid.clone();
            let id_cb = id.clone();
            s.rpc.call::<methods::SetModel>(
                (Some(sid), id, Some(true)),
                move |s, res, tx| match res {
                    Ok(info) => {
                        let chosen = if info.id.is_empty() { id_cb } else { info.id };
                        s.meta.sessions.entry(sid_cb).or_default().model = Some(chosen);
                        tx.instant();
                    }
                    Err(e) => {
                        s.meta.last_notice = Some(e.to_string());
                    }
                },
            );
        }
    }
}

/// Apply an effort pick: draft-only on `NewChat`, or `set_effort` RPC on `Session(id)`.
fn select_effort(s: &mut State, session: Option<String>, level: Option<String>, tx: &mut Tx) {
    match session {
        None => {
            s.meta.draft_pick.effort = level;
            tx.instant();
        }
        Some(sid) => {
            let sid_cb = sid.clone();
            let lvl_cb = level.clone();
            s.rpc.call::<methods::SetEffort>(
                (Some(sid), level, Some(true)),
                move |s, res, tx| match res {
                    Ok(()) => {
                        s.meta.sessions.entry(sid_cb).or_default().effort = lvl_cb;
                        tx.instant();
                    }
                    Err(e) => {
                        s.meta.last_notice = Some(e.to_string());
                    }
                },
            );
        }
    }
}

/// Toggle engine-wide favorite star (`set_model_favorite`).
fn toggle_favorite(s: &mut State, id: String, _tx: &mut Tx) {
    let next_fav = !s.meta.favorite_models.iter().any(|f| f == &id);
    s.rpc.call::<methods::SetModelFavorite>(
        (id, next_fav),
        |s, res, tx| match res {
            Ok(models) => {
                s.meta.favorite_models = models;
                tx.instant();
            }
            Err(e) => {
                s.meta.last_notice = Some(e.to_string());
            }
        },
    );
}

/// Apply an ACP harness config option (`set_harness_option` or draft cache).
fn select_harness_option(
    s: &mut State,
    session: Option<String>,
    agent: Option<String>,
    config_id: String,
    value: String,
    tx: &mut Tx,
) {
    match session {
        None => {
            let Some(agent_key) = agent.as_deref().map(str::trim) else {
                return;
            };
            let Some(cached) = s.meta.harness_options_cache.get(agent_key) else {
                return;
            };
            let (model_opt, effort_opt) = harness_groups(cached);
            if model_opt.is_some_and(|o| o.id == config_id) {
                let keep_eff = s.meta.draft_pick.effort.as_ref().and_then(|e| {
                    effort_opt
                        .is_some_and(|eo| eo.options.iter().any(|v| v.value == *e))
                        .then(|| e.clone())
                });
                s.meta.draft_pick.model = Some(value);
                s.meta.draft_pick.effort = keep_eff;
            } else if effort_opt.is_some_and(|o| o.id == config_id) {
                s.meta.draft_pick.effort = Some(value);
            }
            tx.instant();
        }
        Some(sid) => {
            let sid_cb = sid.clone();
            let cfg_cb = config_id.clone();
            let val_cb = value.clone();
            s.rpc.call::<methods::SetHarnessOption>(
                (sid, config_id, value),
                move |s, res, tx| match res {
                    Ok(r) => {
                        let entry = s.meta.sessions.entry(sid_cb).or_default();
                        if let Some(ag) = entry.agent.clone() {
                            if !r.options.is_empty() {
                                s.meta.harness_options_cache.insert(ag, r.options.clone());
                            }
                        }
                        entry.harness_options = Some(r.options);
                        if r.pending {
                            entry.pending_harness.insert(cfg_cb.clone(), val_cb.clone());
                            s.meta.last_notice = Some(format!("{cfg_cb} → {val_cb} after this turn"));
                        }
                        tx.instant();
                    }
                    Err(e) => {
                        s.meta.last_notice = Some(e.to_string());
                    }
                },
            );
        }
    }
}

/// Restart an idle ACP harness child (`resume_child`).
fn resume_harness(s: &mut State, session: String) {
    let sid_cb = session.clone();
    s.rpc.call::<methods::ResumeChild>((session,), move |s, res, tx| match res {
        Ok(outcome) => {
            let sid_opt = sid_cb.clone();
            s.rpc.call::<methods::HarnessOptions>((sid_opt.clone(),), move |s, res, tx| {
                let entry = s.meta.sessions.entry(sid_opt).or_default();
                if let Ok(opts) = res {
                    entry.harness_options = Some(opts);
                    entry.harness_options_error = false;
                    tx.instant();
                }
            });
            let msg = match serde_json::to_value(&outcome).ok().and_then(|v| v.as_str().map(str::to_owned)).as_deref() {
                Some("prompted") => "resuming the interrupted task",
                _ => "reconnected; the harness was idle, nothing to continue",
            };
            s.meta.last_notice = Some(msg.to_owned());
            tx.instant();
        }
        Err(e) => {
            s.meta.last_notice = Some(e.to_string());
        }
    });
}

fn harness_label(
    agent: &str,
    options: Option<&[ConfigOption]>,
    pending: &HashMap<String, String>,
    harness_model: Option<&str>,
) -> String {
    let current = options
        .and_then(|opts| {
            let (m_opt, _) = harness_groups(opts);
            let pend = m_opt.and_then(|o| pending.get(&o.id).map(String::as_str));
            harness_current(m_opt, pend)
        })
        .or_else(|| harness_model.map(str::to_owned));
    match current {
        Some(c) if !c.is_empty() => format!("{agent} · {c}"),
        _ => agent.to_owned(),
    }
}

fn advisor_command(s: &State, cx: &mut Cx<State>, session: Option<&str>) -> El {
    let t = tok(cx);
    let session_owned = session.map(str::to_owned);
    let (adv_model, adv_effort) = match session {
        Some(sid) => {
            let st = s.meta.sessions.get(sid).and_then(|sm| sm.advisor.as_ref());
            let m = st.and_then(|a| {
                if matches!(a.state, AdvisorState::Off) {
                    None
                } else {
                    a.model.clone()
                }
            });
            let e = st.and_then(|a| a.effort.clone());
            (m, e)
        }
        None => match &s.meta.draft_advisor {
            Some((m, e)) => (Some(m.clone()), e.clone()),
            None => (None, None),
        },
    };

    let current = adv_model
        .as_deref()
        .and_then(|id| s.meta.models.iter().find(|m| m.id == id));
    let extra = match (&adv_model, current) {
        (Some(id), None) => vec![id.clone()],
        _ => Vec::new(),
    };

    let pick_advisor = Rc::new({
        let sess = session_owned.clone();
        move |s: &mut State, model: Option<String>, effort: Option<String>, tx: &mut Tx| {
            match &sess {
                None => {
                    s.meta.draft_advisor = model.map(|m| (m, effort));
                    tx.instant();
                }
                Some(sid) => {
                    let sid_cb = sid.clone();
                    s.rpc.call::<methods::SetAdvisor>(
                        (sid.clone(), model, effort),
                        move |s, res, tx| match res {
                            Ok(status) => {
                                s.meta.sessions.entry(sid_cb).or_default().advisor = Some(status);
                                tx.instant();
                            }
                            Err(e) => s.meta.last_notice = Some(e.to_string()),
                        },
                    );
                }
            }
        }
    });

    let effort_props = current.filter(|c| !c.efforts.is_empty()).map(|c| {
        let pick_cb = pick_advisor.clone();
        let cur_m = adv_model.clone();
        EffortProps {
            levels: c.efforts.clone(),
            current: adv_effort.clone(),
            labels: HashMap::new(),
            required: false,
            on_select: Rc::new(move |s, lvl, tx| pick_cb(s, cur_m.clone(), lvl, tx)),
        }
    });

    let back_row = lead_row_button(
        cx,
        "composer-meta/advisor-back",
        false,
        true,
        false,
        icons::chevron_left(16.0, t.fg_primary.alpha(0.7)),
        "Back".to_owned(),
        Some(
            text("Advisor")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary),
        ),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.meta.model_menu_level = ModelMenuLevel::Model;
        s.meta.model_picker.reset();
    });

    let adv_model_sel = adv_model.clone();
    let adv_effort_sel = adv_effort.clone();
    let pick_for_sel = pick_advisor.clone();
    let picker = model_picker(
        s,
        cx,
        ModelPickerProps {
            key_prefix: "composer-meta/advisor-picker".to_owned(),
            models: s.meta.models.clone(),
            model: adv_model,
            none: Some(("off".to_owned(), "Off".to_owned())),
            extra,
            favorites: s.meta.favorite_models.clone(),
            effort: effort_props,
            max_list_height: 384.0,
            loading: s.meta.models_loading,
            error: s.meta.models_error.clone(),
            picker_lens: Rc::new(|s: &mut State| -> &mut ModelPickerState {
                &mut s.meta.model_picker
            }),
            picker_ref: Rc::new(|s: &State| -> &ModelPickerState { &s.meta.model_picker }),
            on_select: Rc::new(move |s, id, tx| {
                let next_model = if id == "off" { None } else { Some(id.clone()) };
                let next_eff = if adv_model_sel.as_deref() == Some(id.as_str()) {
                    adv_effort_sel.clone()
                } else {
                    None
                };
                pick_for_sel(s, next_model, next_eff, tx);
            }),
            on_close: Rc::new(|s, _tx| s.meta.close_model_menu()),
            on_toggle_favorite: Some(Rc::new(toggle_favorite)),
        },
    );

    col().w_full().min_h(0.0).shrink().child(back_row).child(picker)
}

fn knowledge_harvester_command(s: &State, cx: &mut Cx<State>, session: Option<&str>) -> El {
    let t = tok(cx);
    let session_owned = session.map(str::to_owned);
    let (kh_model, kh_effort) = match session {
        Some(sid) => {
            let own = s
                .meta
                .sessions
                .get(sid)
                .and_then(|sm| sm.knowledge_harvester.as_ref());
            (
                own.and_then(|o| o.model.clone()),
                own.and_then(|o| o.effort.clone()),
            )
        }
        None => match &s.meta.draft_knowledge_harvester {
            Some((m, e)) => (Some(m.clone()), e.clone()),
            None => (None, None),
        },
    };
    let default_name = knowledge_harvester_default_name(
        s.meta.knowledge_harvester_default.as_ref(),
        &s.meta.models,
    );
    let current = kh_model
        .as_deref()
        .and_then(|id| s.meta.models.iter().find(|m| m.id == id));
    let extra = match (&kh_model, current) {
        (Some(id), None) => vec![id.clone()],
        _ => Vec::new(),
    };

    let pick_kh = Rc::new({
        let sess = session_owned.clone();
        move |s: &mut State, model: Option<String>, effort: Option<String>, tx: &mut Tx| {
            match &sess {
                None => {
                    s.meta.draft_knowledge_harvester = model.map(|m| (m, effort));
                    tx.instant();
                }
                Some(sid) => {
                    let sid_cb = sid.clone();
                    s.rpc.call::<methods::SetSessionKnowledgeHarvester>(
                        (sid.clone(), model, effort),
                        move |s, res, tx| match res {
                            Ok(kh) => {
                                s.meta
                                    .sessions
                                    .entry(sid_cb)
                                    .or_default()
                                    .knowledge_harvester = Some(kh);
                                tx.instant();
                            }
                            Err(e) => s.meta.last_notice = Some(e.to_string()),
                        },
                    );
                }
            }
        }
    });

    let effort_props = current.filter(|c| !c.efforts.is_empty()).map(|c| {
        let pick_cb = pick_kh.clone();
        let cur_m = kh_model.clone();
        EffortProps {
            levels: c.efforts.clone(),
            current: kh_effort.clone(),
            labels: HashMap::new(),
            required: false,
            on_select: Rc::new(move |s, lvl, tx| pick_cb(s, cur_m.clone(), lvl, tx)),
        }
    });

    let back_row = lead_row_button(
        cx,
        "composer-meta/kh-back",
        false,
        true,
        false,
        icons::chevron_left(16.0, t.fg_primary.alpha(0.7)),
        "Back".to_owned(),
        Some(
            text("Knowledge harvester")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary),
        ),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.meta.model_menu_level = ModelMenuLevel::Model;
        s.meta.model_picker.reset();
    });

    let kh_model_sel = kh_model.clone();
    let kh_effort_sel = kh_effort.clone();
    let pick_for_sel = pick_kh.clone();
    let picker = model_picker(
        s,
        cx,
        ModelPickerProps {
            key_prefix: "composer-meta/kh-picker".to_owned(),
            models: s.meta.models.clone(),
            model: kh_model,
            none: Some(("default".to_owned(), format!("Default · {default_name}"))),
            extra,
            favorites: s.meta.favorite_models.clone(),
            effort: effort_props,
            max_list_height: 384.0,
            loading: s.meta.models_loading,
            error: s.meta.models_error.clone(),
            picker_lens: Rc::new(|s: &mut State| -> &mut ModelPickerState {
                &mut s.meta.model_picker
            }),
            picker_ref: Rc::new(|s: &State| -> &ModelPickerState { &s.meta.model_picker }),
            on_select: Rc::new(move |s, id, tx| {
                let next_model = if id == "default" {
                    None
                } else {
                    Some(id.clone())
                };
                let next_eff = if kh_model_sel.as_deref() == Some(id.as_str()) {
                    kh_effort_sel.clone()
                } else {
                    None
                };
                pick_for_sel(s, next_model, next_eff, tx);
            }),
            on_close: Rc::new(|s, _tx| s.meta.close_model_menu()),
            on_toggle_favorite: Some(Rc::new(toggle_favorite)),
        },
    );

    col().w_full().min_h(0.0).shrink().child(back_row).child(picker)
}

fn harness_picker_view(
    s: &State,
    cx: &mut Cx<State>,
    session: Option<&str>,
    agent: &str,
    options: &[ConfigOption],
    pending: &HashMap<String, String>,
    harness_model: Option<&str>,
    can_resume: bool,
    resume_row: bool,
) -> El {
    let t = tok(cx);
    let (model_opt, effort_opt) = harness_groups(options);
    let levels: Vec<String> = effort_opt
        .map(|eo| eo.options.iter().map(|v| v.value.clone()).collect())
        .unwrap_or_default();

    let named = |opt: &ConfigOption, val: &str, display: &str| -> String {
        if pending.get(&opt.id).map(String::as_str) == Some(val) {
            format!("{display} · after this turn")
        } else {
            display.to_owned()
        }
    };

    let models: Vec<ModelInfo> = match model_opt {
        Some(mo) => mo
            .options
            .iter()
            .map(|v| {
                let prov = v
                    .value
                    .split_once('/')
                    .map_or(agent, |(p, _)| p)
                    .to_owned();
                let mut m = stub_model(v.value.clone(), named(mo, &v.value, &v.name), prov);
                m.efforts = levels.clone();
                m
            })
            .collect(),
        None => {
            let mut m = stub_model(
                agent.to_owned(),
                harness_model.unwrap_or(agent).to_owned(),
                agent.to_owned(),
            );
            m.efforts = levels.clone();
            vec![m]
        }
    };

    let current_model = match model_opt {
        Some(mo) => Some(
            pending
                .get(&mo.id)
                .cloned()
                .unwrap_or_else(|| mo.current.clone()),
        ),
        None => Some(agent.to_owned()),
    };

    let sess_owned = session.map(str::to_owned);
    let agent_owned = Some(agent.to_owned());
    let model_cfg_id = model_opt.map(|o| o.id.clone());

    let effort_props = effort_opt.map(|eo| {
        let mut labels = HashMap::new();
        for v in &eo.options {
            labels.insert(v.value.clone(), named(eo, &v.value, &v.name));
        }
        let eo_id = eo.id.clone();
        let sess = sess_owned.clone();
        let ag = agent_owned.clone();
        EffortProps {
            levels: levels.clone(),
            current: Some(eo.current.clone()),
            labels,
            required: true,
            on_select: Rc::new(move |s, lvl, tx| {
                if let Some(v) = lvl {
                    select_harness_option(s, sess.clone(), ag.clone(), eo_id.clone(), v, tx);
                }
            }),
        }
    });

    let picker = model_picker(
        s,
        cx,
        ModelPickerProps {
            key_prefix: "composer-meta/harness-picker".to_owned(),
            models,
            model: current_model,
            none: None,
            extra: Vec::new(),
            favorites: Vec::new(),
            effort: effort_props,
            max_list_height: 384.0,
            loading: false,
            error: None,
            picker_lens: Rc::new(|s: &mut State| -> &mut ModelPickerState {
                &mut s.meta.model_picker
            }),
            picker_ref: Rc::new(|s: &State| -> &ModelPickerState { &s.meta.model_picker }),
            on_select: Rc::new(move |s, v, tx| {
                if let Some(cfg_id) = &model_cfg_id {
                    select_harness_option(
                        s,
                        sess_owned.clone(),
                        agent_owned.clone(),
                        cfg_id.clone(),
                        v,
                        tx,
                    );
                }
            }),
            on_close: Rc::new(|s, _tx| s.meta.close_model_menu()),
            on_toggle_favorite: None,
        },
    );

    if !(resume_row && can_resume) {
        return picker;
    }

    let Some(sid) = session.map(str::to_owned) else {
        return picker;
    };
    let resume_footer = lead_row_button(
        cx,
        "composer-meta/harness-resume-row",
        true,
        false,
        false,
        icons::rotate_ccw(16.0, t.fg_tertiary.alpha(0.7)),
        "Resume".to_owned(),
        None,
    )
    .help("restart the harness process in this session's stored context (session/load)")
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        resume_harness(s, sid.clone());
    });

    col().w_full().min_h(0.0).shrink().child(picker).child(resume_footer)
}

fn model_command(s: &State, cx: &mut Cx<State>, session: Option<&str>) -> El {
    match s.meta.model_menu_level {
        ModelMenuLevel::Advisor => return advisor_command(s, cx, session),
        ModelMenuLevel::KnowledgeHarvester => {
            return knowledge_harvester_command(s, cx, session);
        }
        ModelMenuLevel::Model => {}
    }

    let t = tok(cx);
    let session_owned = session.map(str::to_owned);
    let model_id = s.meta.effective_model(session).map(str::to_owned);
    let effort_val = s.meta.effective_effort(session).map(str::to_owned);
    let current = model_id
        .as_deref()
        .and_then(|id| s.meta.models.iter().find(|m| m.id == id));

    let effort_props = current.filter(|c| !c.efforts.is_empty()).map(|c| {
        let sess = session_owned.clone();
        EffortProps {
            levels: c.efforts.clone(),
            current: effort_val.clone(),
            labels: HashMap::new(),
            required: false,
            on_select: Rc::new(move |s, lvl, tx| select_effort(s, sess.clone(), lvl, tx)),
        }
    });

    let sess_for_sel = session_owned.clone();
    let picker = model_picker(
        s,
        cx,
        ModelPickerProps {
            key_prefix: "composer-meta/model-picker".to_owned(),
            models: s.meta.models.clone(),
            model: model_id,
            none: None,
            extra: Vec::new(),
            favorites: s.meta.favorite_models.clone(),
            effort: effort_props,
            max_list_height: 384.0,
            loading: s.meta.models_loading,
            error: s.meta.models_error.clone(),
            picker_lens: Rc::new(|s: &mut State| -> &mut ModelPickerState {
                &mut s.meta.model_picker
            }),
            picker_ref: Rc::new(|s: &State| -> &ModelPickerState { &s.meta.model_picker }),
            on_select: Rc::new(move |s, id, tx| select_model(s, sess_for_sel.clone(), id, tx)),
            on_close: Rc::new(|s, _tx| s.meta.close_model_menu()),
            on_toggle_favorite: Some(Rc::new(toggle_favorite)),
        },
    );

    let mut content = col().w_full().min_h(0.0).shrink().child(picker);

    // Advisor footer row (`Advisor · <model | Off> ›`)
    let show_advisor = match session {
        Some(sid) => s
            .meta
            .sessions
            .get(sid)
            .and_then(|sm| sm.advisor.as_ref())
            .is_some(),
        None => !is_harness_session(s.meta.draft_harness.as_deref()),
    };
    if show_advisor {
        let adv_model = match session {
            Some(sid) => s
                .meta
                .sessions
                .get(sid)
                .and_then(|sm| sm.advisor.as_ref())
                .and_then(|a| {
                    if matches!(a.state, AdvisorState::Off) {
                        None
                    } else {
                        a.model.as_deref()
                    }
                }),
            None => s.meta.draft_advisor.as_ref().map(|(m, _)| m.as_str()),
        };
        let adv_name = match adv_model {
            Some(mid) => s
                .meta
                .models
                .iter()
                .find(|x| x.id == mid)
                .map_or(mid, |x| x.name.as_str())
                .to_owned(),
            None => "Off".to_owned(),
        };
        let locked = session.is_none() && (s.meta.draft_opening || s.meta.draft_private);
        let adv_row = lead_row_button(
            cx,
            "composer-meta/advisor-row",
            true,
            false,
            locked,
            icons::eye(16.0, t.fg_primary.alpha(0.7)),
            format!("Advisor · {adv_name}"),
            Some(icons::chevron_right(16.0, t.fg_primary.alpha(0.7))),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.meta.model_menu_level = ModelMenuLevel::Advisor;
            s.meta.model_picker.reset();
        });
        content = content.child(adv_row);
    }

    // Knowledge harvester footer row (`Knowledge harvester · <name> [default] ›`)
    let show_kh = match session {
        Some(sid) => s
            .meta
            .sessions
            .get(sid)
            .and_then(|sm| sm.knowledge_harvester.as_ref())
            .is_some(),
        None => true,
    };
    if show_kh {
        let kh_model = match session {
            Some(sid) => s
                .meta
                .sessions
                .get(sid)
                .and_then(|sm| sm.knowledge_harvester.as_ref())
                .and_then(|o| o.model.as_deref()),
            None => s
                .meta
                .draft_knowledge_harvester
                .as_ref()
                .map(|(m, _)| m.as_str()),
        };
        let kh_name = match kh_model {
            Some(mid) => s
                .meta
                .models
                .iter()
                .find(|x| x.id == mid)
                .map_or(mid, |x| x.name.as_str())
                .to_owned(),
            None => knowledge_harvester_default_name(
                s.meta.knowledge_harvester_default.as_ref(),
                &s.meta.models,
            ),
        };
        let trailing = if kh_model.is_none() {
            row()
                .items_center()
                .gap(8.0)
                .child(
                    text("default")
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                )
                .child(icons::chevron_right(16.0, t.fg_primary.alpha(0.7)))
        } else {
            icons::chevron_right(16.0, t.fg_primary.alpha(0.7))
        };
        let kh_row = lead_row_button(
            cx,
            "composer-meta/kh-row",
            true,
            false,
            false,
            icons::brain(16.0, t.fg_primary.alpha(0.7)),
            format!("Knowledge harvester · {kh_name}"),
            Some(trailing),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.meta.model_menu_level = ModelMenuLevel::KnowledgeHarvester;
            s.meta.model_picker.reset();
        });
        content = content.child(kh_row);
    }

    content
}

/// Port of `ComposerModel` (`ModelMenu.tsx`).
pub fn composer_model(s: &State, cx: &mut Cx<State>, props: ComposerModelProps) -> El {
    let t = tok(cx);
    let session: Option<String> = props.session.or_else(|| match &s.route {
        Route::NewChat | Route::View(_) => None,
        Route::Session(id) => Some(id.clone()),
    });
    let sm = session.as_deref().and_then(|id| s.meta.sessions.get(id));

    let watching = sm.is_some_and(|m| m.watching);
    let agent = match session {
        Some(_) => sm.and_then(|m| m.agent.clone()),
        None => s.meta.draft_harness.clone(),
    };
    let harness_model = sm.and_then(|m| m.harness_model.clone());
    let running = sm.is_some_and(|m| m.running);
    let pending_harness = sm.map(|m| &m.pending_harness);

    let draft_acp = session.is_none() && is_harness_session(agent.as_deref());
    let harness_options: Option<Vec<ConfigOption>> = if draft_acp {
        agent.as_deref().and_then(|ag| {
            let cached = s.meta.harness_options_cache.get(ag.trim())?;
            let (m_opt, e_opt) = harness_groups(cached);
            let picked_m = s.meta.draft_pick.model.as_ref().filter(|pm| {
                m_opt.is_some_and(|mo| mo.options.iter().any(|v| v.value == **pm))
            });
            let picked_e = s.meta.draft_pick.effort.as_ref().filter(|pe| {
                e_opt.is_some_and(|eo| eo.options.iter().any(|v| v.value == **pe))
            });
            if picked_m.is_none() && picked_e.is_none() {
                return Some(cached.clone());
            }
            Some(
                cached
                    .iter()
                    .map(|opt| {
                        let mut copy = opt.clone();
                        if let (Some(mo), Some(pm)) = (m_opt, picked_m) {
                            if opt.id == mo.id {
                                copy.current = pm.clone();
                            }
                        }
                        if let (Some(eo), Some(pe)) = (e_opt, picked_e) {
                            if opt.id == eo.id {
                                copy.current = pe.clone();
                            }
                        }
                        copy
                    })
                    .collect(),
            )
        })
    } else {
        sm.and_then(|m| m.harness_options.clone())
    };

    let can_resume = session.is_some()
        && is_harness_session(agent.as_deref())
        && !watching
        && !running
        && sm.is_some_and(|m| m.harness_options_error);

    // Watch-only subagent: plain disabled text.
    if watching {
        return row()
            .key("composer-meta/model-watching")
            .h(32.0)
            .min_w(0.0)
            .max_w_full()
            .items_center()
            .px(8.0)
            .aria_disabled(true)
            .help("the harness runs this subagent; its model is not yours to pick")
            .child(
                text(harness_model.unwrap_or_else(|| "—".to_owned()))
                    .font(TextStyle::new(13.0, 400.0).lh(18.0))
                    .color(t.fg_tertiary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
    }

    // New chat with an external harness whose options haven't been cached yet.
    if draft_acp && harness_options.is_none() {
        let ag = agent.as_deref().unwrap_or("harness");
        let model_text = s
            .meta
            .draft_pick
            .model
            .as_deref()
            .unwrap_or("harness default");
        let label_text = match s.meta.draft_pick.effort.as_deref() {
            Some(e) if !e.is_empty() => format!("{ag} · {model_text} · {e}"),
            _ => format!("{ag} · {model_text}"),
        };
        return row()
            .key(TRIGGER_KEY)
            .h(32.0)
            .min_w(0.0)
            .max_w_full()
            .items_center()
            .gap(4.0)
            .px(8.0)
            .help("Harness default — model and effort options load once the session opens")
            .child(
                text(label_text)
                    .font(TextStyle::new(13.0, 400.0).lh(18.0))
                    .color(t.fg_tertiary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
    }

    // Active ACP harness session whose options failed/haven't loaded.
    let empty_pending = HashMap::new();
    let pend_ref = pending_harness.unwrap_or(&empty_pending);
    if let Some(ag) = agent.as_deref().filter(|a| !a.trim().is_empty()) {
        if harness_options.is_none() {
            let lbl = harness_label(ag, None, pend_ref, harness_model.as_deref());
            let tip = if sm.is_some_and(|m| m.harness_options_error) {
                "harness process not running"
            } else {
                "External harness"
            };
            let mut plain = row()
                .key(TRIGGER_KEY)
                .h(32.0)
                .min_w(0.0)
                .max_w_full()
                .items_center()
                .gap(4.0)
                .px(8.0)
                .help(tip)
                .child(
                    text(lbl)
                        .font(TextStyle::new(13.0, 400.0).lh(18.0))
                        .color(t.fg_tertiary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                );
            if can_resume {
                if let Some(sid) = session.clone() {
                    plain = plain.child(resume_inline_button(cx, sid));
                }
            }
            return plain;
        }
    }

    // Normal interactive picker (native model catalog OR loaded ACP harness options).
    let model_id = s.meta.effective_model(session.as_deref());
    let current_info = model_id.and_then(|id| s.meta.models.iter().find(|m| m.id == id));
    let display_name: String = if let Some(ag) = agent.as_deref().filter(|a| !a.trim().is_empty()) {
        harness_label(ag, harness_options.as_deref(), pend_ref, harness_model.as_deref())
    } else {
        current_info
            .map(|m| m.name.clone())
            .or_else(|| model_id.map(str::to_owned))
            .unwrap_or_else(|| "Model".to_owned())
    };
    let effort_label: Option<String> = if is_harness_session(agent.as_deref()) {
        harness_options.as_deref().and_then(|opts| {
            let (_, e_opt) = harness_groups(opts);
            let pend = e_opt.and_then(|o| pend_ref.get(&o.id).map(String::as_str));
            harness_current(e_opt, pend)
        })
    } else {
        s.meta.effective_effort(session.as_deref()).map(str::to_owned)
    };
    let local = !is_harness_session(agent.as_deref()) && current_info.is_some_and(|m| m.local);
    let labels = model_labels(&display_name, effort_label.as_deref());

    let measured_room = props
        .room
        .or_else(|| cx.layout_size("composer-meta/model-slot").map(|[w, _]| w));
    let effective_room = measured_room.map(|r| if can_resume { r - RESUME_ROOM } else { r });
    let step = step_for_room(effective_room, &labels, local);
    let resume_in_menu = can_resume && step == ModelStep::Icon;

    let open = s.meta.model_menu_open;
    let trigger = match step {
        ModelStep::Icon => {
            let icon_btn = ui::button(
                cx,
                icons::sparkles(16.0, if open { t.fg_secondary } else { t.fg_tertiary }),
                ButtonVariant::Ghost,
                ButtonSize::Icon,
            )
            .key(TRIGGER_KEY)
            .label(labels.full.clone())
            .expanded(open)
            .size(36.0, 36.0)
            .radius(999.0)
            .fill(if open {
                t.bg_layer_2
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.bg_layer_2)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                if s.meta.model_menu_open {
                    s.meta.close_model_menu();
                } else {
                    s.meta.open_model_menu(false);
                }
            });
            ui::tooltip(icon_btn, &labels.full)
        }
        _ => {
            let shown_name = match step {
                ModelStep::Full => display_name.as_str(),
                ModelStep::Short => labels.short.as_str(),
                ModelStep::Family => labels.family.as_str(),
                ModelStep::Icon => unreachable!(),
            };
            quiet_model_trigger(
                cx,
                TRIGGER_KEY,
                shown_name,
                if step == ModelStep::Full {
                    effort_label.as_deref()
                } else {
                    None
                },
                step == ModelStep::Full && local,
                true,
                open,
                false,
                if step == ModelStep::Full {
                    None
                } else {
                    Some(labels.full.as_str())
                },
                Some(labels.full.as_str()),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                if s.meta.model_menu_open {
                    s.meta.close_model_menu();
                } else {
                    s.meta.open_model_menu(false);
                }
            })
        }
    };

    let popover_body = if open {
        let inner = if let (Some(ag), Some(opts)) = (
            agent.as_deref().filter(|a| !a.trim().is_empty()),
            harness_options.as_deref(),
        ) {
            harness_picker_view(
                s,
                cx,
                session.as_deref(),
                ag,
                opts,
                pend_ref,
                harness_model.as_deref(),
                can_resume,
                resume_in_menu,
            )
        } else {
            model_command(s, cx, session.as_deref())
        };

        Some(
            col()
                .key(POPOVER_KEY)
                .role("dialog")
                .label(if is_harness_session(agent.as_deref()) {
                    "Harness"
                } else {
                    "Model"
                })
                .w(320.0) // `w-80`
                .max_w_full()
                .min_h(0.0)
                .radius(t.radius - 2.0)
                .clip_rounded(t.radius - 2.0)
                .fill(t.popover)
                .border(1.0, t.border)
                .shadow(4.0, 16.0, t.fg_primary.alpha(0.14))
                .anchored_fit(TRIGGER_KEY, Side::Top, Align::End, 8.0)
                .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
                    s.meta.close_model_menu();
                })
                .on_escape(|s: &mut State, _tx: &mut Tx| {
                    s.meta.close_model_menu();
                })
                .focus_return(TRIGGER_KEY)
                .child(inner),
        )
    } else {
        None
    };

    let mut slot = row()
        .key("composer-meta/model-slot")
        .items_center()
        .justify_end()
        .gap(4.0)
        .min_w(0.0)
        .grow(1.0)
        .child(trigger);

    if can_resume && !resume_in_menu {
        if let Some(sid) = session {
            slot = slot.child(resume_inline_button(cx, sid));
        }
    }
    if let Some(pop) = popover_body {
        slot = slot.child(pop);
    }
    slot
}

fn resume_inline_button(cx: &mut Cx<State>, session: String) -> El {
    let t = tok(cx);
    let content = row()
        .items_center()
        .gap(4.0)
        .child(icons::rotate_ccw(14.0, t.fg_tertiary))
        .child(
            text("Resume")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary),
        );
    ui::button(cx, content, ButtonVariant::Ghost, ButtonSize::Sm)
        .key("composer-meta/harness-resume-btn")
        .h(28.0)
        .px(8.0)
        .help("restart the harness process in this session's stored context (session/load)")
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            resume_harness(s, session.clone());
        })
}
