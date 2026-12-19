//! Port of `crates/desktop/ui/src/components/chat/ModelPicker.tsx`.
//!
//! Shared cmdk-style model picker: providers level -> a provider's models, with word search over
//! every model whenever the query is non-empty, Favorites group first, inline effort chips under
//! the active model row, star toggle (`Alt+Enter` or star button), and `QuietModelTrigger`.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{
    Color, Cursor, Cx, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col,
    el, row, spacer, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, tok};
use crate::wire::types::ModelInfo;

use super::ModelPickerState;
use super::model_search::{
    builtin_provider_label, models_of_provider, providers_of, rank_models, search_terms,
};

/// The provider row that lists `extra` ids (on-file values missing from the catalog).
pub const OTHER: &str = "other";

/// A bare catalog row for an id the catalog does not describe (`extra` ids, a harness's model options).
pub fn stub_model(id: impl Into<String>, name: impl Into<String>, provider: impl Into<String>) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        name: name.into(),
        provider: provider.into(),
        context: 0,
        reasoning: false,
        image: false,
        efforts: Vec::new(),
        budget_min: None,
        budget_max: None,
        local: false,
    }
}

/// `extra` ids as catalog rows under the `other` provider, appended after `models` (catalog order).
pub fn with_extra(models: &[ModelInfo], extra: &[String]) -> Vec<ModelInfo> {
    let add: Vec<&String> = extra
        .iter()
        .filter(|id| !models.iter().any(|m| m.id == **id))
        .collect();
    if add.is_empty() {
        return models.to_vec();
    }
    let mut out = Vec::with_capacity(models.len() + add.len());
    out.extend_from_slice(models);
    for id in add {
        out.push(stub_model(id.clone(), id.clone(), OTHER));
    }
    out
}

/// 177 U4: the providers that serve `local` models.
pub fn local_providers(models: &[ModelInfo]) -> HashSet<String> {
    models
        .iter()
        .filter(|m| m.local)
        .map(|m| m.provider.clone())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerMode {
    Providers,
    Models,
    Search,
}

#[derive(Clone, Debug)]
pub enum Row {
    Current {
        value: String,
        id: String,
        name: String,
        provider: Option<String>,
    },
    NoneRow {
        label: String,
        current: bool,
    },
    Back,
    Favorite {
        value: String,
        model: ModelInfo,
        current: bool,
    },
    Provider {
        value: String,
        id: String,
        count: usize,
        current: bool,
    },
    Model {
        value: String,
        model: ModelInfo,
        current: bool,
        favorite: bool,
    },
    Empty,
}

#[derive(Clone, Debug)]
pub struct PickerView {
    pub mode: PickerMode,
    pub provider: Option<String>,
    pub rows: Vec<Row>,
}

/// Pure: the rows of one picker state (§3.1–§3.3, §3.5, 127 favorites).
pub fn view_for(
    models: &[ModelInfo],
    current_model: Option<&str>,
    selected_provider: Option<&str>,
    query: &str,
    none_label: Option<&str>,
    extra: &[String],
    favorites: &[String],
) -> PickerView {
    let all_models = with_extra(models, extra);
    let providers = providers_of(&all_models);
    let current = current_model.and_then(|id| all_models.iter().find(|m| m.id == id));
    let current_row: Option<Row> = current_model.map(|id| Row::Current {
        value: format!("current:{id}"),
        id: id.to_owned(),
        name: current.map_or_else(|| id.to_owned(), |m| m.name.clone()),
        provider: current.map(|m| m.provider.clone()),
    });
    let make_model_row = |m: ModelInfo, is_cur: bool| -> Row {
        let fav = favorites.iter().any(|f| f == &m.id);
        Row::Model {
            value: format!("model:{}", m.id),
            model: m,
            current: is_cur,
            favorite: fav,
        }
    };

    if !search_terms(query).is_empty() {
        let ranked: Vec<ModelInfo> = rank_models(&all_models, query)
            .into_iter()
            .filter(|m| current_model != Some(m.id.as_str()))
            .collect();
        let mut rows = Vec::new();
        if let Some(cr) = current_row {
            rows.push(cr);
        }
        if ranked.is_empty() {
            rows.push(Row::Empty);
        } else {
            for m in ranked {
                rows.push(make_model_row(m, false));
            }
        }
        return PickerView {
            mode: PickerMode::Search,
            provider: selected_provider.map(str::to_owned),
            rows,
        };
    }

    let provider = selected_provider.map(str::to_owned).or_else(|| {
        if providers.len() == 1 {
            Some(providers[0].0.clone())
        } else {
            None
        }
    });

    if let Some(prov) = provider {
        let mut rows = Vec::new();
        if providers.len() > 1 {
            rows.push(Row::Back);
        }
        for m in models_of_provider(&all_models, &prov) {
            let is_cur = current_model == Some(m.id.as_str());
            rows.push(make_model_row(m, is_cur));
        }
        return PickerView {
            mode: PickerMode::Models,
            provider: Some(prov),
            rows,
        };
    }

    // 127: favorites first (only those in the catalog, starred order); Current row only when not among them.
    let mut fav_rows = Vec::new();
    let mut current_in_favs = false;
    for id in favorites {
        if let Some(m) = all_models.iter().find(|x| x.id == *id) {
            let is_cur = current_model == Some(id.as_str());
            if is_cur {
                current_in_favs = true;
            }
            fav_rows.push(Row::Favorite {
                value: format!("fav:{id}"),
                model: m.clone(),
                current: is_cur,
            });
        }
    }

    let mut rows = fav_rows;
    if !current_in_favs {
        if let Some(cr) = current_row {
            rows.push(cr);
        }
    }
    if let Some(label) = none_label {
        rows.push(Row::NoneRow {
            label: label.to_owned(),
            current: current_model.is_none(),
        });
    }
    for (id, count) in providers {
        let is_cur = current.is_some_and(|c| c.provider == id);
        rows.push(Row::Provider {
            value: format!("provider:{id}"),
            id,
            count,
            current: is_cur,
        });
    }
    PickerView {
        mode: PickerMode::Providers,
        provider: None,
        rows,
    }
}

/// The model id a highlighted cmdk value names (`model:` / `fav:` rows), else `None` (`Alt+Enter`).
pub fn favorite_target(value: &str) -> Option<&str> {
    value
        .strip_prefix("model:")
        .or_else(|| value.strip_prefix("fav:"))
}

/// `200k` for a context window; empty when unknown (0).
pub fn context_label(context: u32) -> String {
    if context > 0 {
        format!("{}k", ((context as f64) / 1000.0).round() as u32)
    } else {
        String::new()
    }
}

/// The selected model's effort levels: the chip row under its row.
pub struct EffortProps {
    pub levels: Vec<String>,
    pub current: Option<String>,
    pub labels: HashMap<String, String>,
    pub required: bool,
    pub on_select: Rc<dyn Fn(&mut State, Option<String>, &mut Tx)>,
}

/// Props for `model_picker`.
pub struct ModelPickerProps {
    pub key_prefix: String,
    pub models: Vec<ModelInfo>,
    pub model: Option<String>,
    pub none: Option<(String, String)>,
    pub extra: Vec<String>,
    pub favorites: Vec<String>,
    pub effort: Option<EffortProps>,
    pub max_list_height: f32,
    pub loading: bool,
    pub error: Option<String>,
    pub picker_lens: Rc<dyn for<'a> Fn(&'a mut State) -> &'a mut ModelPickerState>,
    pub picker_ref: Rc<dyn for<'a> Fn(&'a State) -> &'a ModelPickerState>,
    pub on_select: Rc<dyn Fn(&mut State, String, &mut Tx)>,
    pub on_close: Rc<dyn Fn(&mut State, &mut Tx)>,
    pub on_toggle_favorite: Option<Rc<dyn Fn(&mut State, String, &mut Tx)>>,
}

/// 177 U4: the small tag of a model (or provider) served by a local model server.
/// `shrink-0 rounded-sm border border-fg-tertiary/40 px-1 text-[10px] leading-4 text-fg-secondary`
pub fn local_tag(cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    row()
        .items_center()
        .px(4.0)
        .radius(t.radius - 4.0)
        .border(1.0, t.fg_tertiary.alpha(0.4))
        .child(
            text("local")
                .font(TextStyle::new(10.0, 400.0).lh(16.0))
                .color(t.fg_secondary),
        )
}

/// 215 C1/C4: the quiet model label every model trigger shares (`ComposerModel` and `ModelCombobox`).
///
/// Ghost button, no border, muted text tinted on hover and while open. The name truncates first;
/// then `· effort`, the local tag and the chevron never shrink.
#[allow(clippy::too_many_arguments)]
pub fn quiet_model_trigger(
    cx: &mut Cx<State>,
    key: impl Into<String>,
    name: &str,
    effort: Option<&str>,
    local: bool,
    small: bool,
    open: bool,
    disabled: bool,
    tooltip: Option<&str>,
    aria_label: Option<&str>,
) -> El {
    let t = tok(cx);
    let fg = if open { t.fg_secondary } else { t.fg_tertiary };
    let bg = if open { t.bg_layer_2 } else { Color::TRANSPARENT };
    let height = if small { 32.0 } else { 36.0 };

    let mut trigger = row()
        .key(key.into())
        .role("button")
        .focusable(!disabled)
        .disabled(disabled)
        .press_on_return()
        .expanded(open)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .h(height)
        .min_w(0.0)
        .max_w_full()
        .shrink()
        .items_center()
        .justify_start()
        .gap(4.0)
        .px(8.0)
        .radius(t.radius - 2.0)
        .clip_x()
        .fill(bg)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_2)
        .opacity(if disabled { 0.5 } else { 1.0 })
        .child(
            text(name.to_owned())
                .font(TextStyle::new(13.0, 400.0).lh(18.0))
                .color(fg)
                .truncate()
                .shrink()
                .min_w(0.0),
        );

    if let Some(eff) = effort {
        if !eff.is_empty() {
            trigger = trigger.child(
                text(format!("· {eff}"))
                    .font(TextStyle::new(13.0, 400.0).lh(18.0))
                    .color(fg),
            );
        }
    }
    if local {
        trigger = trigger.child(local_tag(cx));
    }
    trigger = trigger.child(icons::chevron_down(14.0, fg.alpha(0.6)));

    if let Some(lbl) = aria_label {
        trigger = trigger.label(lbl.to_owned());
    }
    if let Some(tip) = tooltip {
        trigger = trigger.help(tip.to_owned());
    }
    trigger
}

#[derive(Clone)]
enum SelectableAction {
    Provider(String),
    Model { id: String, value: String, has_efforts: bool },
}

/// Shared `ModelPicker` component (`ModelPicker.tsx`).
pub fn model_picker(s: &State, cx: &mut Cx<State>, props: ModelPickerProps) -> El {
    let t = tok(cx);
    let ps = (props.picker_ref)(s);
    let query_str = ps.query.text.clone();
    let active_provider = ps.provider.clone();
    let chosen = ps.chosen.clone();
    let highlighted = ps.highlighted;

    let none_label = props.none.as_ref().map(|(_, lbl)| lbl.as_str());
    let view = view_for(
        &props.models,
        props.model.as_deref(),
        active_provider.as_deref(),
        &query_str,
        none_label,
        &props.extra,
        &props.favorites,
    );
    let local_provs = local_providers(&props.models);
    let can_go_back = view.rows.iter().any(|r| matches!(r, Row::Back));
    let awaiting = chosen.is_some() && chosen.as_deref() != props.model.as_deref();

    // Collect selectable cmdk items in display order so Up/Down/Enter/Alt+Enter match exact DOM order.
    let mut selectable: Vec<SelectableAction> = Vec::new();
    for r in &view.rows {
        match r {
            Row::Favorite { value, model, .. } => {
                selectable.push(SelectableAction::Model {
                    id: model.id.clone(),
                    value: value.clone(),
                    has_efforts: !model.efforts.is_empty(),
                });
            }
            Row::Provider { id, .. } => {
                selectable.push(SelectableAction::Provider(id.clone()));
            }
            Row::Model { value, model, .. } => {
                selectable.push(SelectableAction::Model {
                    id: model.id.clone(),
                    value: value.clone(),
                    has_efforts: !model.efforts.is_empty(),
                });
            }
            _ => {}
        }
    }
    let clamped_hi = if selectable.is_empty() {
        0
    } else {
        highlighted.min(selectable.len() - 1)
    };

    let prefix = props.key_prefix.clone();
    let lens_edit = props.picker_lens.clone();
    let lens_key = props.picker_lens.clone();
    let on_select_key = props.on_select.clone();
    let on_close_key = props.on_close.clone();
    let on_fav_key = props.on_toggle_favorite.clone();
    let selectable_key = selectable.clone();

    let search_input = row()
        .key(format!("{prefix}/search-wrap"))
        .w_full()
        .h(36.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(icons::search(16.0, t.fg_primary.alpha(0.5)))
        .child(
            text_input(&ps.query, TextStyle::new(14.0, 400.0).lh(20.0))
                .key(format!("{prefix}/search-input"))
                .single_line()
                .label("Search models")
                .placeholder("Search models", t.muted_foreground)
                .color(t.fg_primary)
                .autofocus()
                .grow(1.0)
                .min_w(0.0)
                .on_edit(move |s: &mut State| -> &mut TextEdit { &mut (lens_edit)(s).query })
                .on_input_change({
                    let lens = props.picker_lens.clone();
                    move |s: &mut State, _tx: &mut Tx| {
                        (lens)(s).highlighted = 0;
                    }
                })
                .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                    match ev.key {
                        Key::Backspace if (lens_key)(s).query.text.is_empty() && can_go_back => {
                            let ps = (lens_key)(s);
                            ps.provider = None;
                            ps.highlighted = 0;
                            true
                        }
                        Key::Down if !selectable_key.is_empty() => {
                            let ps = (lens_key)(s);
                            ps.highlighted = (ps.highlighted + 1) % selectable_key.len();
                            true
                        }
                        Key::Up if !selectable_key.is_empty() => {
                            let ps = (lens_key)(s);
                            ps.highlighted = if ps.highlighted == 0 {
                                selectable_key.len() - 1
                            } else {
                                ps.highlighted - 1
                            };
                            true
                        }
                        Key::Enter if ev.mods.alt => {
                            if let Some(fav_cb) = &on_fav_key {
                                if let Some(SelectableAction::Model { value, .. }) =
                                    selectable_key.get(clamped_hi)
                                {
                                    if let Some(target) = favorite_target(value) {
                                        fav_cb(s, target.to_owned(), tx);
                                        return true;
                                    }
                                }
                            }
                            false
                        }
                        Key::Enter => {
                            if let Some(action) = selectable_key.get(clamped_hi) {
                                match action {
                                    SelectableAction::Provider(pid) => {
                                        let ps = (lens_key)(s);
                                        ps.provider = Some(pid.clone());
                                        ps.highlighted = 0;
                                    }
                                    SelectableAction::Model { id, has_efforts, .. } => {
                                        on_select_key(s, id.clone(), tx);
                                        if *has_efforts {
                                            (lens_key)(s).chosen = Some(id.clone());
                                        } else {
                                            on_close_key(s, tx);
                                        }
                                    }
                                }
                                return true;
                            }
                            false
                        }
                        _ => false,
                    }
                }),
        );

    // Helper: render effort chips under the active model row.
    let render_chips = |cx: &mut Cx<State>, slot_key: &str| -> Option<El> {
        let effort = props.effort.as_ref()?;
        if effort.levels.is_empty() || awaiting {
            return None;
        }
        let t = tok(cx);
        let mut levels: Vec<Option<String>> = Vec::new();
        if !effort.required {
            levels.push(None);
        }
        for l in &effort.levels {
            levels.push(Some(l.clone()));
        }

        let mut group = row()
            .key(format!("{prefix}/chips-{slot_key}"))
            .role("group")
            .label("Effort")
            .w_full()
            .flex_wrap()
            .gap(4.0)
            .pt(2.0)
            .pr(8.0)
            .pb(6.0)
            .pl(16.0);

        for lvl in levels {
            let on = match &lvl {
                None => effort.current.as_deref().is_none_or(str::is_empty),
                Some(l) => effort.current.as_deref() == Some(l.as_str()),
            };
            let chip_val = match &lvl {
                None => "effort-default".to_owned(),
                Some(l) => format!("effort:{l}"),
            };
            let chip_label = match &lvl {
                None => "Default".to_owned(),
                Some(l) => effort
                    .labels
                    .get(l)
                    .cloned()
                    .unwrap_or_else(|| l.clone()),
            };

            let on_sel = effort.on_select.clone();
            let on_cls = props.on_close.clone();
            let lvl_cb = lvl.clone();

            let mut chip = row()
                .key(format!("{prefix}/chip-{slot_key}-{chip_val}"))
                .role("button")
                .focusable(true)
                .press_on_return()
                .checked(on)
                .cursor(Cursor::Pointer)
                .h(28.0)
                .items_center()
                .gap(4.0)
                .px(10.0)
                .radius(999.0)
                .border(1.0, if on { t.foreground } else { t.border })
                .fill(if on {
                    t.foreground
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(if on {
                    t.foreground.alpha(0.85)
                } else {
                    t.accent
                })
                .press_fill(if on {
                    t.foreground.alpha(0.85)
                } else {
                    t.accent
                })
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_sel(s, lvl_cb.clone(), tx);
                    on_cls(s, tx);
                });

            if on {
                chip = chip.child(icons::check(14.0, t.background));
            }
            chip = chip.child(
                text(chip_label)
                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                    .color(if on { t.background } else { t.fg_primary }),
            );
            group = group.child(chip);
        }
        Some(group)
    };

    // Helper: star toggle button for favorites.
    let render_star = |cx: &mut Cx<State>, id: &str, is_fav: bool, suffix: &str| -> Option<El> {
        let on_fav = props.on_toggle_favorite.as_ref()?.clone();
        let t = tok(cx);
        let id_owned = id.to_owned();
        Some(
            el().key(format!("{prefix}/star-{suffix}-{id}"))
                .role("button")
                .label(if is_fav {
                    "Remove from favorites"
                } else {
                    "Add to favorites"
                })
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .padding(4.0)
                .radius(t.radius - 4.0)
                .hover_fill(t.foreground.alpha(0.10))
                .press_fill(t.foreground.alpha(0.15))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_fav(s, id_owned.clone(), tx);
                })
                .child(icons::star(
                    16.0,
                    if is_fav {
                        t.foreground
                    } else {
                        t.muted_foreground
                    },
                )),
        )
    };

    let use_virtual = !rune::is_headless() && view.rows.len() > 16;
    let mut list_body = col().w_full();

    if !use_virtual {
    // Loading / error feedback when catalog has not arrived yet.
    if props.loading && props.models.is_empty() {
        list_body = list_body.child(
            row()
                .key(format!("{prefix}/loading"))
                .w_full()
                .py(24.0)
                .justify_center()
                .child(
                    text("Loading models…")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(t.fg_tertiary),
                ),
        );
    } else if let Some(err) = &props.error {
        if props.models.is_empty() {
            list_body = list_body.child(
                row()
                    .key(format!("{prefix}/error"))
                    .w_full()
                    .px(12.0)
                    .py(16.0)
                    .justify_center()
                    .child(
                        text(err.clone())
                            .font(TextStyle::new(12.0, 400.0).lh(16.0))
                            .color(t.status_danger_fg)
                            .wrap(),
                    ),
            );
        }
    }

    let mut sel_cursor = 0usize;

    // 1. Favorites group (providers mode only, first cmdk items so highlight starts here).
    if view.mode == PickerMode::Providers {
        let favs: Vec<&Row> = view
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Favorite { .. }))
            .collect();
        if !favs.is_empty() {
            let mut grp = col().w_full().padding(4.0).child(
                row().w_full().px(8.0).py(6.0).child(
                    text("Favorites")
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.muted_foreground),
                ),
            );
            for r in favs {
                if let Row::Favorite {
                    value,
                    model,
                    current,
                } = r
                {
                    let is_hi = sel_cursor == clamped_hi;
                    sel_cursor += 1;
                    let on_sel = props.on_select.clone();
                    let on_cls = props.on_close.clone();
                    let lens = props.picker_lens.clone();
                    let mid = model.id.clone();
                    let has_eff = !model.efforts.is_empty();
                    let ctx_lbl = context_label(model.context);
                    let meta = if ctx_lbl.is_empty() {
                        model.provider.clone()
                    } else {
                        format!("{} · {ctx_lbl}", model.provider)
                    };

                    let mut item_row = row()
                        .key(format!("{prefix}/row-{value}"))
                        .role("option")
                        .focusable(true)
                        .press_on_return()
                        .focus_selected(*current)
                        .cursor(Cursor::Default)
                        .w_full()
                        .items_center()
                        .gap(8.0)
                        .px(8.0)
                        .py(6.0)
                        .radius(t.radius - 4.0)
                        .fill(if is_hi { t.accent } else { Color::TRANSPARENT })
                        .hover_fill(t.accent)
                        .press_fill(t.accent)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            on_sel(s, mid.clone(), tx);
                            if has_eff {
                                (lens)(s).chosen = Some(mid.clone());
                            } else {
                                on_cls(s, tx);
                            }
                        })
                        .child(
                            text(model.name.clone())
                                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                .color(t.fg_primary)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        );

                    if model.local {
                        item_row = item_row.child(local_tag(cx));
                    }
                    item_row = item_row.child(
                        text(meta)
                            .font(TextStyle::new(12.0, 400.0).lh(16.0))
                            .color(t.fg_tertiary),
                    );
                    if *current {
                        item_row = item_row.child(icons::check(16.0, t.fg_primary));
                    }
                    if let Some(star_el) = render_star(cx, &model.id, true, "fav") {
                        item_row = item_row.child(star_el);
                    }

                    grp = grp.child(item_row);
                    if *current {
                        if let Some(chips_el) = render_chips(cx, value) {
                            grp = grp.child(chips_el);
                        }
                    }
                }
            }
            list_body = list_body.child(grp);
        }
    }

    // 2. Lead rows (`current`, `none`, `back`), rendered inside `p-1` if any exist.
    let mut lead_col = col().w_full().padding(4.0);
    let mut has_lead = false;
    for r in &view.rows {
        match r {
            Row::Current {
                value,
                id,
                name,
                provider,
            } => {
                has_lead = true;
                let on_sel = props.on_select.clone();
                let on_cls = props.on_close.clone();
                let lens = props.picker_lens.clone();
                let mid = id.clone();
                let has_eff = props
                    .models
                    .iter()
                    .find(|m| m.id == *id)
                    .is_some_and(|m| !m.efforts.is_empty());

                let mut btn = row()
                    .key(format!("{prefix}/lead-{value}"))
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Default)
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(t.radius - 4.0)
                    .hover_fill(t.accent)
                    .press_fill(t.accent)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        on_sel(s, mid.clone(), tx);
                        if has_eff {
                            (lens)(s).chosen = Some(mid.clone());
                        } else {
                            on_cls(s, tx);
                        }
                    })
                    .child(
                        text(name.clone())
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if let Some(prov) = provider {
                    if local_provs.contains(prov) {
                        btn = btn.child(local_tag(cx));
                    }
                    btn = btn.child(
                        text(prov.clone())
                            .font(TextStyle::new(12.0, 400.0).lh(16.0))
                            .color(t.fg_tertiary),
                    );
                }
                btn = btn.child(icons::check(16.0, t.fg_primary));
                lead_col = lead_col.child(btn);
                if let Some(chips_el) = render_chips(cx, value) {
                    lead_col = lead_col.child(chips_el);
                }
            }
            Row::NoneRow { label, current } => {
                has_lead = true;
                let none_val = props
                    .none
                    .as_ref()
                    .map(|(v, _)| v.clone())
                    .unwrap_or_else(|| "none".to_owned());
                let on_sel = props.on_select.clone();
                let on_cls = props.on_close.clone();

                let mut btn = row()
                    .key(format!("{prefix}/lead-none"))
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Default)
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(t.radius - 4.0)
                    .hover_fill(t.accent)
                    .press_fill(t.accent)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        on_sel(s, none_val.clone(), tx);
                        on_cls(s, tx);
                    })
                    .child(
                        text(label.clone())
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if *current {
                    btn = btn.child(icons::check(16.0, t.fg_primary));
                }
                lead_col = lead_col.child(btn);
                if *current {
                    if let Some(chips_el) = render_chips(cx, "none") {
                        lead_col = lead_col.child(chips_el);
                    }
                }
            }
            Row::Back => {
                has_lead = true;
                let lens = props.picker_lens.clone();
                lead_col = lead_col.child(
                    row()
                        .key(format!("{prefix}/lead-back"))
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Default)
                        .w_full()
                        .items_center()
                        .gap(8.0)
                        .px(8.0)
                        .py(6.0)
                        .radius(t.radius - 4.0)
                        .hover_fill(t.accent)
                        .press_fill(t.accent)
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            let ps = (lens)(s);
                            ps.provider = None;
                            ps.highlighted = 0;
                        })
                        .child(icons::chevron_left(16.0, t.muted_foreground))
                        .child(
                            text("All providers")
                                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                .color(t.fg_primary),
                        ),
                );
            }
            _ => {}
        }
    }
    if has_lead {
        list_body = list_body.child(lead_col);
    }

    // 3. Main group (Providers, Provider's models, or Search results).
    match view.mode {
        PickerMode::Providers => {
            let provs: Vec<&Row> = view
                .rows
                .iter()
                .filter(|r| matches!(r, Row::Provider { .. }))
                .collect();
            if !provs.is_empty() {
                let mut grp = col().w_full().padding(4.0).child(
                    row().w_full().px(8.0).py(6.0).child(
                        text("Providers")
                            .font(TextStyle::new(12.0, 500.0).lh(16.0))
                            .color(t.muted_foreground),
                    ),
                );
                for r in provs {
                    if let Row::Provider {
                        value,
                        id,
                        count,
                        current,
                    } = r
                    {
                        let is_hi = sel_cursor == clamped_hi;
                        sel_cursor += 1;
                        let lens = props.picker_lens.clone();
                        let pid = id.clone();

                        let mut item_row = row()
                            .key(format!("{prefix}/row-{value}"))
                            .role("option")
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Default)
                            .w_full()
                            .items_center()
                            .gap(8.0)
                            .px(8.0)
                            .py(6.0)
                            .radius(t.radius - 4.0)
                            .fill(if is_hi { t.accent } else { Color::TRANSPARENT })
                            .hover_fill(t.accent)
                            .press_fill(t.accent)
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                let ps = (lens)(s);
                                ps.provider = Some(pid.clone());
                                ps.highlighted = 0;
                            })
                            .child(
                                text(builtin_provider_label(id).to_owned())
                                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                    .color(t.fg_primary)
                                    .truncate()
                                    .grow(1.0)
                                    .min_w(0.0),
                            );

                        if local_provs.contains(id) {
                            item_row = item_row.child(local_tag(cx));
                        }
                        item_row = item_row.child(
                            text(format!("{count} models"))
                                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                .color(t.fg_tertiary),
                        );
                        if *current {
                            item_row = item_row.child(icons::check(16.0, t.fg_primary));
                        }
                        item_row = item_row.child(icons::chevron_right(
                            16.0,
                            t.muted_foreground.alpha(0.7),
                        ));
                        grp = grp.child(item_row);
                    }
                }
                list_body = list_body.child(grp);
            }
        }
        PickerMode::Models => {
            let model_rows: Vec<&Row> = view
                .rows
                .iter()
                .filter(|r| matches!(r, Row::Model { .. }))
                .collect();
            if !model_rows.is_empty() {
                let prov_id = view.provider.as_deref().unwrap_or("");
                let heading = format!(
                    "{} · {} models",
                    builtin_provider_label(prov_id),
                    model_rows.len()
                );
                let mut grp = col().w_full().padding(4.0).child(
                    row().w_full().px(8.0).py(6.0).child(
                        text(heading)
                            .font(TextStyle::new(12.0, 500.0).lh(16.0))
                            .color(t.muted_foreground),
                    ),
                );
                for r in model_rows {
                    if let Row::Model {
                        value,
                        model,
                        current,
                        favorite,
                    } = r
                    {
                        let is_hi = sel_cursor == clamped_hi;
                        sel_cursor += 1;
                        let on_sel = props.on_select.clone();
                        let on_cls = props.on_close.clone();
                        let lens = props.picker_lens.clone();
                        let mid = model.id.clone();
                        let has_eff = !model.efforts.is_empty();
                        let mut parts = Vec::new();
                        let cl = context_label(model.context);
                        if !cl.is_empty() {
                            parts.push(cl);
                        }
                        if model.image {
                            parts.push("vision".to_owned());
                        }
                        let meta = parts.join(" · ");

                        let mut item_row = row()
                            .key(format!("{prefix}/row-{value}"))
                            .role("option")
                            .focusable(true)
                            .press_on_return()
                            .focus_selected(*current)
                            .cursor(Cursor::Default)
                            .w_full()
                            .items_center()
                            .gap(8.0)
                            .px(8.0)
                            .py(6.0)
                            .radius(t.radius - 4.0)
                            .fill(if is_hi { t.accent } else { Color::TRANSPARENT })
                            .hover_fill(t.accent)
                            .press_fill(t.accent)
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                on_sel(s, mid.clone(), tx);
                                if has_eff {
                                    (lens)(s).chosen = Some(mid.clone());
                                } else {
                                    on_cls(s, tx);
                                }
                            })
                            .child(
                                text(model.name.clone())
                                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                    .color(t.fg_primary)
                                    .truncate()
                                    .grow(1.0)
                                    .min_w(0.0),
                            );

                        if model.local {
                            item_row = item_row.child(local_tag(cx));
                        }
                        if !meta.is_empty() {
                            item_row = item_row.child(
                                text(meta)
                                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                    .color(t.fg_tertiary),
                            );
                        }
                        if *current {
                            item_row = item_row.child(icons::check(16.0, t.fg_primary));
                        }
                        if let Some(star_el) = render_star(cx, &model.id, *favorite, "model") {
                            item_row = item_row.child(star_el);
                        }

                        grp = grp.child(item_row);
                        if *current {
                            if let Some(chips_el) = render_chips(cx, value) {
                                grp = grp.child(chips_el);
                            }
                        }
                    }
                }
                list_body = list_body.child(grp);
            }
        }
        PickerMode::Search => {
            let mut grp = col().w_full().padding(4.0);
            for r in &view.rows {
                match r {
                    Row::Model {
                        value,
                        model,
                        current,
                        favorite,
                    } => {
                        let is_hi = sel_cursor == clamped_hi;
                        sel_cursor += 1;
                        let on_sel = props.on_select.clone();
                        let on_cls = props.on_close.clone();
                        let lens = props.picker_lens.clone();
                        let mid = model.id.clone();
                        let has_eff = !model.efforts.is_empty();

                        let mut item_row = row()
                            .key(format!("{prefix}/search-{value}"))
                            .role("option")
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Default)
                            .w_full()
                            .items_center()
                            .gap(8.0)
                            .px(8.0)
                            .py(6.0)
                            .radius(t.radius - 4.0)
                            .fill(if is_hi { t.accent } else { Color::TRANSPARENT })
                            .hover_fill(t.accent)
                            .press_fill(t.accent)
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                on_sel(s, mid.clone(), tx);
                                if has_eff {
                                    (lens)(s).chosen = Some(mid.clone());
                                } else {
                                    on_cls(s, tx);
                                }
                            })
                            .child(
                                text(model.name.clone())
                                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                    .color(t.fg_primary)
                                    .truncate()
                                    .grow(1.0)
                                    .min_w(0.0),
                            );

                        if model.local {
                            item_row = item_row.child(local_tag(cx));
                        }
                        item_row = item_row.child(
                            text(model.provider.clone())
                                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                .color(t.fg_tertiary),
                        );
                        if *current {
                            item_row = item_row.child(icons::check(16.0, t.fg_primary));
                        }
                        if let Some(star_el) = render_star(cx, &model.id, *favorite, "search") {
                            item_row = item_row.child(star_el);
                        }
                        grp = grp.child(item_row);
                    }
                    Row::Empty => {
                        grp = grp.child(
                            row()
                                .key(format!("{prefix}/search-empty"))
                                .w_full()
                                .py(24.0)
                                .justify_center()
                                .child(
                                    text("No model matches.")
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_tertiary),
                                ),
                        );
                    }
                    _ => {}
                }
            }
            list_body = list_body.child(grp);
        }
    }
    }

    if use_virtual {
        #[allow(dead_code)]
        enum FlatItem {
            Heading {
                key: String,
                label: String,
            },
            Favorite {
                key: String,
                value: String,
                model: ModelInfo,
                current: bool,
                highlighted: bool,
            },
            Current {
                key: String,
                value: String,
                id: String,
                name: String,
                provider: Option<String>,
                has_efforts: bool,
            },
            NoneRow {
                key: String,
                label: String,
                current: bool,
            },
            Back {
                key: String,
            },
            Provider {
                key: String,
                value: String,
                id: String,
                count: usize,
                current: bool,
                highlighted: bool,
            },
            Model {
                key: String,
                value: String,
                model: ModelInfo,
                current: bool,
                favorite: bool,
                highlighted: bool,
            },
            SearchModel {
                key: String,
                value: String,
                model: ModelInfo,
                current: bool,
                favorite: bool,
                highlighted: bool,
            },
            Chips {
                key: String,
                slot_key: String,
            },
            Empty {
                key: String,
            },
        }

        impl FlatItem {
            fn key(&self) -> &str {
                match self {
                    Self::Heading { key, .. }
                    | Self::Favorite { key, .. }
                    | Self::Current { key, .. }
                    | Self::NoneRow { key, .. }
                    | Self::Back { key }
                    | Self::Provider { key, .. }
                    | Self::Model { key, .. }
                    | Self::SearchModel { key, .. }
                    | Self::Chips { key, .. }
                    | Self::Empty { key } => key.as_str(),
                }
            }
        }

        let has_chips = props
            .effort
            .as_ref()
            .is_some_and(|e| !e.levels.is_empty() && !awaiting);
        let mut flat: Vec<FlatItem> = Vec::with_capacity(view.rows.len() + 4);
        let mut v_cursor = 0usize;

        // 1. Favorites (Providers mode)
        if view.mode == PickerMode::Providers {
            let favs: Vec<&Row> = view
                .rows
                .iter()
                .filter(|r| matches!(r, Row::Favorite { .. }))
                .collect();
            if !favs.is_empty() {
                flat.push(FlatItem::Heading {
                    key: format!("{prefix}/hdr-favorites"),
                    label: "Favorites".to_owned(),
                });
                for r in favs {
                    if let Row::Favorite {
                        value,
                        model,
                        current,
                    } = r
                    {
                        let is_hi = v_cursor == clamped_hi;
                        v_cursor += 1;
                        flat.push(FlatItem::Favorite {
                            key: format!("{prefix}/row-{value}"),
                            value: value.clone(),
                            model: model.clone(),
                            current: *current,
                            highlighted: is_hi,
                        });
                        if *current && has_chips {
                            flat.push(FlatItem::Chips {
                                key: format!("{prefix}/chips-row-{value}"),
                                slot_key: value.clone(),
                            });
                        }
                    }
                }
            }
        }

        // 2. Lead rows
        for r in &view.rows {
            match r {
                Row::Current {
                    value,
                    id,
                    name,
                    provider,
                } => {
                    let has_eff = props
                        .models
                        .iter()
                        .find(|m| m.id == *id)
                        .is_some_and(|m| !m.efforts.is_empty());
                    flat.push(FlatItem::Current {
                        key: format!("{prefix}/lead-{value}"),
                        value: value.clone(),
                        id: id.clone(),
                        name: name.clone(),
                        provider: provider.clone(),
                        has_efforts: has_eff,
                    });
                    if has_chips {
                        flat.push(FlatItem::Chips {
                            key: format!("{prefix}/chips-row-{value}"),
                            slot_key: value.clone(),
                        });
                    }
                }
                Row::NoneRow { label, current } => {
                    flat.push(FlatItem::NoneRow {
                        key: format!("{prefix}/lead-none"),
                        label: label.clone(),
                        current: *current,
                    });
                    if *current && has_chips {
                        flat.push(FlatItem::Chips {
                            key: format!("{prefix}/chips-row-none"),
                            slot_key: "none".to_owned(),
                        });
                    }
                }
                Row::Back => {
                    flat.push(FlatItem::Back {
                        key: format!("{prefix}/lead-back"),
                    });
                }
                _ => {}
            }
        }

        // 3. Main group
        match view.mode {
            PickerMode::Providers => {
                let provs: Vec<&Row> = view
                    .rows
                    .iter()
                    .filter(|r| matches!(r, Row::Provider { .. }))
                    .collect();
                if !provs.is_empty() {
                    flat.push(FlatItem::Heading {
                        key: format!("{prefix}/hdr-providers"),
                        label: "Providers".to_owned(),
                    });
                    for r in provs {
                        if let Row::Provider {
                            value,
                            id,
                            count,
                            current,
                        } = r
                        {
                            let is_hi = v_cursor == clamped_hi;
                            v_cursor += 1;
                            flat.push(FlatItem::Provider {
                                key: format!("{prefix}/row-{value}"),
                                value: value.clone(),
                                id: id.clone(),
                                count: *count,
                                current: *current,
                                highlighted: is_hi,
                            });
                        }
                    }
                }
            }
            PickerMode::Models => {
                let model_rows: Vec<&Row> = view
                    .rows
                    .iter()
                    .filter(|r| matches!(r, Row::Model { .. }))
                    .collect();
                if !model_rows.is_empty() {
                    let prov_id = view.provider.as_deref().unwrap_or("");
                    flat.push(FlatItem::Heading {
                        key: format!("{prefix}/hdr-models-{prov_id}"),
                        label: format!(
                            "{} · {} models",
                            builtin_provider_label(prov_id),
                            model_rows.len()
                        ),
                    });
                    for r in model_rows {
                        if let Row::Model {
                            value,
                            model,
                            current,
                            favorite,
                        } = r
                        {
                            let is_hi = v_cursor == clamped_hi;
                            v_cursor += 1;
                            flat.push(FlatItem::Model {
                                key: format!("{prefix}/row-{value}"),
                                value: value.clone(),
                                model: model.clone(),
                                current: *current,
                                favorite: *favorite,
                                highlighted: is_hi,
                            });
                            if *current && has_chips {
                                flat.push(FlatItem::Chips {
                                    key: format!("{prefix}/chips-row-{value}"),
                                    slot_key: value.clone(),
                                });
                            }
                        }
                    }
                }
            }
            PickerMode::Search => {
                for r in &view.rows {
                    match r {
                        Row::Model {
                            value,
                            model,
                            current,
                            favorite,
                        } => {
                            let is_hi = v_cursor == clamped_hi;
                            v_cursor += 1;
                            flat.push(FlatItem::SearchModel {
                                key: format!("{prefix}/search-{value}"),
                                value: value.clone(),
                                model: model.clone(),
                                current: *current,
                                favorite: *favorite,
                                highlighted: is_hi,
                            });
                        }
                        Row::Empty => {
                            flat.push(FlatItem::Empty {
                                key: format!("{prefix}/search-empty"),
                            });
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut vh = DefaultHasher::new();
        std::mem::discriminant(&view.mode).hash(&mut vh);
        view.provider.hash(&mut vh);
        query_str.hash(&mut vh);
        props.model.hash(&mut vh);
        clamped_hi.hash(&mut vh);
        cx.system_dark().hash(&mut vh);
        props.favorites.len().hash(&mut vh);
        for f in &props.favorites {
            f.hash(&mut vh);
        }
        if let Some(eff) = &props.effort {
            eff.current.hash(&mut vh);
            eff.levels.len().hash(&mut vh);
        }
        flat.len().hash(&mut vh);
        let v_ver = vh.finish();

        let flat_rc = Rc::new(flat);
        let flat_for_key = Rc::clone(&flat_rc);
        let flat_for_build = Rc::clone(&flat_rc);
        let local_provs_rc = Rc::new(local_provs);
        let prefix_rc = Rc::new(prefix.clone());
        let none_val_rc = Rc::new(
            props
                .none
                .as_ref()
                .map(|(v, _)| v.clone())
                .unwrap_or_else(|| "none".to_owned()),
        );
        let effort_rc: Option<Rc<EffortProps>> = props.effort.map(Rc::new);
        let on_sel_rc = props.on_select.clone();
        let on_cls_rc = props.on_close.clone();
        let lens_rc = props.picker_lens.clone();
        let on_fav_rc = props.on_toggle_favorite.clone();
        let row_count = flat_rc.len();

        let make_local_tag = |t: &Tok| -> El {
            row()
                .items_center()
                .px(4.0)
                .radius(t.radius - 4.0)
                .border(1.0, t.fg_tertiary.alpha(0.4))
                .child(
                    text("local")
                        .font(TextStyle::new(10.0, 400.0).lh(16.0))
                        .color(t.fg_secondary),
                )
        };

        let virtual_list = col()
            .key(format!("{prefix}/virtual-rows"))
            .w_full()
            .min_w(0.0)
            .padding(4.0)
            .growth(GrowthSpec::default())
            .virtual_rows::<State>(
                row_count,
                32.0,
                move |_s: &State, i: usize| {
                    flat_for_key
                        .get(i)
                        .map(|it| Cow::Owned(it.key().to_owned()))
                        .unwrap_or_else(|| Cow::Owned(format!("mp-oob-{i}")))
                },
                move |_s: &State, i: usize| {
                    let Some(item) = flat_for_build.get(i) else {
                        return el().h(32.0);
                    };
                    let make_star = |id: &str, is_fav: bool, suffix: &str| -> Option<El> {
                        let on_fav = on_fav_rc.as_ref()?.clone();
                        let id_owned = id.to_owned();
                        Some(
                            el().key(format!("{}/star-{suffix}-{id}", prefix_rc))
                                .role("button")
                                .label(if is_fav {
                                    "Remove from favorites"
                                } else {
                                    "Add to favorites"
                                })
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Pointer)
                                .padding(4.0)
                                .radius(t.radius - 4.0)
                                .hover_fill(t.foreground.alpha(0.10))
                                .press_fill(t.foreground.alpha(0.15))
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    on_fav(s, id_owned.clone(), tx);
                                })
                                .child(icons::star(
                                    16.0,
                                    if is_fav {
                                        t.foreground
                                    } else {
                                        t.muted_foreground
                                    },
                                )),
                        )
                    };
                    match item {
                        FlatItem::Heading { key, label } => row()
                            .key(key.clone())
                            .w_full()
                            .px(8.0)
                            .py(6.0)
                            .child(
                                text(label.clone())
                                    .font(TextStyle::new(12.0, 500.0).lh(16.0))
                                    .color(t.muted_foreground),
                            ),
                        FlatItem::Favorite {
                            key,
                            model,
                            current,
                            highlighted,
                            ..
                        } => {
                            let on_sel = on_sel_rc.clone();
                            let on_cls = on_cls_rc.clone();
                            let lens = lens_rc.clone();
                            let mid = model.id.clone();
                            let has_eff = !model.efforts.is_empty();
                            let ctx_lbl = context_label(model.context);
                            let meta = if ctx_lbl.is_empty() {
                                model.provider.clone()
                            } else {
                                format!("{} · {ctx_lbl}", model.provider)
                            };
                            let mut item_row = row()
                                .key(key.clone())
                                .role("option")
                                .focusable(true)
                                .press_on_return()
                                .focus_selected(*current)
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .fill(if *highlighted { t.accent } else { Color::TRANSPARENT })
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    on_sel(s, mid.clone(), tx);
                                    if has_eff {
                                        (lens)(s).chosen = Some(mid.clone());
                                    } else {
                                        on_cls(s, tx);
                                    }
                                })
                                .child(
                                    text(model.name.clone())
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                );
                            if model.local {
                                item_row = item_row.child(make_local_tag(&t));
                            }
                            item_row = item_row.child(
                                text(meta)
                                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                    .color(t.fg_tertiary),
                            );
                            if *current {
                                item_row = item_row.child(icons::check(16.0, t.fg_primary));
                            }
                            if let Some(star_el) = make_star(&model.id, true, "fav") {
                                item_row = item_row.child(star_el);
                            }
                            item_row
                        }
                        FlatItem::Current {
                            key,
                            id,
                            name,
                            provider,
                            has_efforts,
                            ..
                        } => {
                            let on_sel = on_sel_rc.clone();
                            let on_cls = on_cls_rc.clone();
                            let lens = lens_rc.clone();
                            let mid = id.clone();
                            let has_eff = *has_efforts;
                            let mut btn = row()
                                .key(key.clone())
                                .role("button")
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    on_sel(s, mid.clone(), tx);
                                    if has_eff {
                                        (lens)(s).chosen = Some(mid.clone());
                                    } else {
                                        on_cls(s, tx);
                                    }
                                })
                                .child(
                                    text(name.clone())
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                );
                            if let Some(prov) = provider {
                                if local_provs_rc.contains(prov) {
                                    btn = btn.child(make_local_tag(&t));
                                }
                                btn = btn.child(
                                    text(prov.clone())
                                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                        .color(t.fg_tertiary),
                                );
                            }
                            btn.child(icons::check(16.0, t.fg_primary))
                        }
                        FlatItem::NoneRow {
                            key,
                            label,
                            current,
                        } => {
                            let on_sel = on_sel_rc.clone();
                            let on_cls = on_cls_rc.clone();
                            let nv = (*none_val_rc).clone();
                            let mut btn = row()
                                .key(key.clone())
                                .role("button")
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    on_sel(s, nv.clone(), tx);
                                    on_cls(s, tx);
                                })
                                .child(
                                    text(label.clone())
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                );
                            if *current {
                                btn = btn.child(icons::check(16.0, t.fg_primary));
                            }
                            btn
                        }
                        FlatItem::Back { key } => {
                            let lens = lens_rc.clone();
                            row()
                                .key(key.clone())
                                .role("button")
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    let ps = (lens)(s);
                                    ps.provider = None;
                                    ps.highlighted = 0;
                                })
                                .child(icons::chevron_left(16.0, t.muted_foreground))
                                .child(
                                    text("All providers")
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary),
                                )
                        }
                        FlatItem::Provider {
                            key,
                            id,
                            count,
                            current,
                            highlighted,
                            ..
                        } => {
                            let lens = lens_rc.clone();
                            let pid = id.clone();
                            let mut item_row = row()
                                .key(key.clone())
                                .role("option")
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .fill(if *highlighted { t.accent } else { Color::TRANSPARENT })
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    let ps = (lens)(s);
                                    ps.provider = Some(pid.clone());
                                    ps.highlighted = 0;
                                })
                                .child(
                                    text(builtin_provider_label(id).to_owned())
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                );
                            if local_provs_rc.contains(id) {
                                item_row = item_row.child(make_local_tag(&t));
                            }
                            item_row = item_row.child(
                                text(format!("{count} models"))
                                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                    .color(t.fg_tertiary),
                            );
                            if *current {
                                item_row = item_row.child(icons::check(16.0, t.fg_primary));
                            }
                            item_row.child(icons::chevron_right(
                                16.0,
                                t.muted_foreground.alpha(0.7),
                            ))
                        }
                        FlatItem::Model {
                            key,
                            model,
                            current,
                            favorite,
                            highlighted,
                            ..
                        } => {
                            let on_sel = on_sel_rc.clone();
                            let on_cls = on_cls_rc.clone();
                            let lens = lens_rc.clone();
                            let mid = model.id.clone();
                            let has_eff = !model.efforts.is_empty();
                            let mut parts = Vec::new();
                            let cl = context_label(model.context);
                            if !cl.is_empty() {
                                parts.push(cl);
                            }
                            if model.image {
                                parts.push("vision".to_owned());
                            }
                            let meta = parts.join(" · ");
                            let mut item_row = row()
                                .key(key.clone())
                                .role("option")
                                .focusable(true)
                                .press_on_return()
                                .focus_selected(*current)
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .fill(if *highlighted { t.accent } else { Color::TRANSPARENT })
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    on_sel(s, mid.clone(), tx);
                                    if has_eff {
                                        (lens)(s).chosen = Some(mid.clone());
                                    } else {
                                        on_cls(s, tx);
                                    }
                                })
                                .child(
                                    text(model.name.clone())
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                );
                            if model.local {
                                item_row = item_row.child(make_local_tag(&t));
                            }
                            if !meta.is_empty() {
                                item_row = item_row.child(
                                    text(meta)
                                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                        .color(t.fg_tertiary),
                                );
                            }
                            if *current {
                                item_row = item_row.child(icons::check(16.0, t.fg_primary));
                            }
                            if let Some(star_el) = make_star(&model.id, *favorite, "model") {
                                item_row = item_row.child(star_el);
                            }
                            item_row
                        }
                        FlatItem::SearchModel {
                            key,
                            model,
                            current,
                            favorite,
                            highlighted,
                            ..
                        } => {
                            let on_sel = on_sel_rc.clone();
                            let on_cls = on_cls_rc.clone();
                            let lens = lens_rc.clone();
                            let mid = model.id.clone();
                            let has_eff = !model.efforts.is_empty();
                            let mut item_row = row()
                                .key(key.clone())
                                .role("option")
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Default)
                                .w_full()
                                .items_center()
                                .gap(8.0)
                                .px(8.0)
                                .py(6.0)
                                .radius(t.radius - 4.0)
                                .fill(if *highlighted { t.accent } else { Color::TRANSPARENT })
                                .hover_fill(t.accent)
                                .press_fill(t.accent)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    on_sel(s, mid.clone(), tx);
                                    if has_eff {
                                        (lens)(s).chosen = Some(mid.clone());
                                    } else {
                                        on_cls(s, tx);
                                    }
                                })
                                .child(
                                    text(model.name.clone())
                                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                );
                            if model.local {
                                item_row = item_row.child(make_local_tag(&t));
                            }
                            item_row = item_row.child(
                                text(model.provider.clone())
                                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                    .color(t.fg_tertiary),
                            );
                            if *current {
                                item_row = item_row.child(icons::check(16.0, t.fg_primary));
                            }
                            if let Some(star_el) = make_star(&model.id, *favorite, "search") {
                                item_row = item_row.child(star_el);
                            }
                            item_row
                        }
                        FlatItem::Chips { key, slot_key } => {
                            let Some(effort) = effort_rc.as_ref() else {
                                return el().key(key.clone());
                            };
                            let mut levels: Vec<Option<String>> = Vec::new();
                            if !effort.required {
                                levels.push(None);
                            }
                            for l in &effort.levels {
                                levels.push(Some(l.clone()));
                            }
                            let mut group = row()
                                .key(format!("{}/chips-{slot_key}", prefix_rc))
                                .role("group")
                                .label("Effort")
                                .w_full()
                                .flex_wrap()
                                .gap(4.0)
                                .pt(2.0)
                                .pr(8.0)
                                .pb(6.0)
                                .pl(16.0);
                            for lvl in levels {
                                let on = match &lvl {
                                    None => effort.current.as_deref().is_none_or(str::is_empty),
                                    Some(l) => effort.current.as_deref() == Some(l.as_str()),
                                };
                                let chip_val = match &lvl {
                                    None => "effort-default".to_owned(),
                                    Some(l) => format!("effort:{l}"),
                                };
                                let chip_label = match &lvl {
                                    None => "Default".to_owned(),
                                    Some(l) => effort
                                        .labels
                                        .get(l)
                                        .cloned()
                                        .unwrap_or_else(|| l.clone()),
                                };
                                let on_sel = effort.on_select.clone();
                                let on_cls = on_cls_rc.clone();
                                let lvl_cb = lvl.clone();
                                let mut chip = row()
                                    .key(format!("{}/chip-{slot_key}-{chip_val}", prefix_rc))
                                    .role("button")
                                    .focusable(true)
                                    .press_on_return()
                                    .checked(on)
                                    .cursor(Cursor::Pointer)
                                    .h(28.0)
                                    .items_center()
                                    .gap(4.0)
                                    .px(10.0)
                                    .radius(999.0)
                                    .border(1.0, if on { t.foreground } else { t.border })
                                    .fill(if on {
                                        t.foreground
                                    } else {
                                        Color::TRANSPARENT
                                    })
                                    .hover_fill(if on {
                                        t.foreground.alpha(0.85)
                                    } else {
                                        t.accent
                                    })
                                    .press_fill(if on {
                                        t.foreground.alpha(0.85)
                                    } else {
                                        t.accent
                                    })
                                    .on_press(move |s: &mut State, tx: &mut Tx| {
                                        on_sel(s, lvl_cb.clone(), tx);
                                        on_cls(s, tx);
                                    });
                                if on {
                                    chip = chip.child(icons::check(14.0, t.background));
                                }
                                chip = chip.child(
                                    text(chip_label)
                                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                                        .color(if on { t.background } else { t.fg_primary }),
                                );
                                group = group.child(chip);
                            }
                            group
                        }
                        FlatItem::Empty { key } => row()
                            .key(key.clone())
                            .w_full()
                            .py(24.0)
                            .justify_center()
                            .child(
                                text("No model matches.")
                                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                                    .color(t.fg_tertiary),
                            ),
                    }
                },
            )
            .virtual_rows_version(v_ver)
            .virtual_overscan(0.25, 0.25);

        let scroll_list = col()
            .key(format!("{prefix}/list"))
            .w_full()
            .h(props.max_list_height)
            .min_h(0.0)
            .shrink()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(virtual_list);

        return col()
            .key(format!("{prefix}/command"))
            .w_full()
            .min_h(0.0)
            .shrink()
            .radius(t.radius - 2.0)
            .fill(t.popover)
            .child(search_input)
            .child(scroll_list);
    }

    let scroll_list = col()
        .key(format!("{prefix}/list"))
        .w_full()
        .max_h(props.max_list_height)
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list_body);

    col()
        .key(format!("{prefix}/command"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .radius(t.radius - 2.0)
        .fill(t.popover)
        .child(search_input)
        .child(scroll_list)
}

/// Plain lead row look used outside `ModelPicker`'s own `Command` (Back, Advisor, Knowledge
/// harvester, Resume).
pub fn lead_row_button(
    cx: &mut Cx<State>,
    key: impl Into<String>,
    top_border: bool,
    bottom_border: bool,
    disabled: bool,
    leading: El,
    label_text: String,
    trailing: Option<El>,
) -> El {
    let t = tok(cx);
    let widths = [
        if top_border { 1.0 } else { 0.0 },
        0.0,
        if bottom_border { 1.0 } else { 0.0 },
        0.0,
    ];
    let mut r = row()
        .key(key.into())
        .role("button")
        .focusable(!disabled)
        .disabled(disabled)
        .press_on_return()
        .cursor(Cursor::Default)
        .w_full()
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .border_sides(widths, t.border_subtle)
        .hover_fill(t.accent)
        .press_fill(t.accent)
        .opacity(if disabled { 0.5 } else { 1.0 })
        .child(leading)
        .child(
            text(label_text)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(tr) = trailing {
        r = r.child(spacer()).child(tr);
    }
    r
}
