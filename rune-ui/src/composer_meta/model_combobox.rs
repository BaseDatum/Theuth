//! Port of `crates/desktop/ui/src/components/chat/ModelCombobox.tsx`.
//!
//! Reusable form field over the model catalog: `QuietModelTrigger` + trigger-anchored popover
//! hosting the shared `ModelPicker`, with optional `none` ("Engine default" / "Off") row and
//! stale-value preservation under the `other` provider.

use std::rc::Rc;

use rune::{Align, Cx, El, Side, Tx, col, row};

use crate::app::State;
use crate::theme::tok;
use crate::wire::methods;
use crate::wire::types::ModelInfo;

use super::ModelPickerState;
use super::model_picker::{EffortProps, ModelPickerProps, model_picker, quiet_model_trigger};

const NONE_VALUE: &str = "__none__";

/// The trigger's name: the model's (else its id, else `none`'s label); effort shows beside it.
pub fn trigger_name(
    current: Option<&ModelInfo>,
    value: Option<&str>,
    none_label: Option<&str>,
) -> String {
    current
        .map(|m| m.name.clone())
        .or_else(|| value.map(str::to_owned))
        .or_else(|| none_label.map(str::to_owned))
        .unwrap_or_else(|| "Model".to_owned())
}

pub struct ModelComboboxProps {
    pub id: String,
    pub models: Vec<ModelInfo>,
    pub value: Option<String>,
    pub effort: Option<EffortProps>,
    pub none_label: Option<String>,
    pub disabled: bool,
    pub small: bool,
    pub aria_label: Option<String>,
    pub on_change: Rc<dyn Fn(&mut State, Option<String>, &mut Tx)>,
}

/// Port of `ModelCombobox` (`ModelCombobox.tsx`).
pub fn model_combobox(s: &State, cx: &mut Cx<State>, props: ModelComboboxProps) -> El {
    let t = tok(cx);
    let combo_id = props.id.clone();
    let trigger_key = format!("composer-meta/combobox-trigger-{combo_id}");
    let popover_key = format!("composer-meta/combobox-popover-{combo_id}");
    let open = s.meta.combobox_open.as_deref() == Some(combo_id.as_str());

    let current = props
        .value
        .as_deref()
        .and_then(|v| props.models.iter().find(|m| m.id == v));
    let name = trigger_name(current, props.value.as_deref(), props.none_label.as_deref());
    let effort_cur = props.effort.as_ref().and_then(|e| e.current.as_deref());
    let local = current.is_some_and(|m| m.local);

    let toggle_id = combo_id.clone();
    let trigger = quiet_model_trigger(
        cx,
        trigger_key.clone(),
        &name,
        effort_cur,
        local,
        props.small,
        open,
        props.disabled,
        None,
        props.aria_label.as_deref(),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        if s.meta.combobox_open.as_deref() == Some(toggle_id.as_str()) {
            s.meta.combobox_open = None;
        } else {
            s.meta
                .combobox_pickers
                .entry(toggle_id.clone())
                .or_default()
                .reset();
            s.meta.combobox_open = Some(toggle_id.clone());
        }
    });

    let mut host = row()
        .key(format!("composer-meta/combobox-{combo_id}"))
        .items_center()
        .child(trigger);

    if open {
        let extra = match (&props.value, current) {
            (Some(v), None) => vec![v.clone()],
            _ => Vec::new(),
        };
        let lens_id = combo_id.clone();
        let ref_id = combo_id.clone();
        let on_change_cb = props.on_change.clone();
        // Ensure a stable read reference even before first mutation.
        let has_entry = s.meta.combobox_pickers.contains_key(&ref_id);
        let picker_ref: Rc<dyn for<'a> Fn(&'a State) -> &'a ModelPickerState> = if has_entry {
            Rc::new(move |s: &State| -> &ModelPickerState {
                s.meta.combobox_pickers.get(&ref_id).expect("checked")
            })
        } else {
            Rc::new(|s: &State| -> &ModelPickerState { &s.meta.model_picker })
        };

        let picker = model_picker(
            s,
            cx,
            ModelPickerProps {
                key_prefix: format!("composer-meta/combobox-picker-{combo_id}"),
                models: props.models,
                model: props.value,
                none: props
                    .none_label
                    .map(|lbl| (NONE_VALUE.to_owned(), lbl)),
                extra,
                favorites: s.meta.favorite_models.clone(),
                effort: props.effort,
                max_list_height: 384.0,
                loading: s.meta.models_loading,
                error: s.meta.models_error.clone(),
                picker_lens: Rc::new(move |s: &mut State| -> &mut ModelPickerState {
                    s.meta.combobox_pickers.entry(lens_id.clone()).or_default()
                }),
                picker_ref,
                on_select: Rc::new(move |s, id, tx| {
                    let next = if id == NONE_VALUE { None } else { Some(id) };
                    on_change_cb(s, next, tx);
                }),
                on_close: Rc::new(|s, _tx| {
                    s.meta.combobox_open = None;
                }),
                on_toggle_favorite: Some(Rc::new(|s, id, _tx| {
                    let next_fav = !s.meta.favorite_models.iter().any(|f| f == &id);
                    s.rpc.call::<methods::SetModelFavorite>(
                        (id, next_fav),
                        |s, res, tx| {
                            if let Ok(models) = res {
                                s.meta.favorite_models = models;
                                tx.instant();
                            }
                        },
                    );
                })),
            },
        );

        let popover = col()
            .key(popover_key)
            .role("dialog")
            .label("Model")
            .w(320.0) // `w-80`
            .max_w_full()
            .radius(t.radius - 2.0)
            .fill(t.popover)
            .border(1.0, t.border)
            .shadow(4.0, 16.0, t.fg_primary.alpha(0.14))
            .anchored_fit(trigger_key.clone(), Side::Bottom, Align::Start, 4.0)
            .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
                s.meta.combobox_open = None;
            })
            .on_escape(|s: &mut State, _tx: &mut Tx| {
                s.meta.combobox_open = None;
            })
            .focus_return(trigger_key)
            .child(picker);

        host = host.child(popover);
    }

    host
}
