//! New Meeting start form (`/meetings/new`).
//!
//! Direct port of `crates/desktop/ui/src/routes/meetings.new.tsx` and
//! `crates/desktop/ui/src/components/meeting/StartForm.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, Cursor, Cx, El, LoopSpec, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::model_combobox::{ModelComboboxProps, model_combobox};
use crate::composer_meta::model_picker::EffortProps;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::new_chat::pickers::mode_picker::{
    DisabledModes, ModePickerSize, ModePickerVariant, mode_picker_view,
};
use crate::theme::{radius, text_base, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, InputProps, SelectEntry, SelectOption,
    SelectProps, SelectSize, TextareaProps, button, button_with, input_with, label, select_with,
    textarea_with,
};
use crate::viewers::meetings::{event_switcher, project_chip, store};
use crate::wire::types::{MemoryMode, PermissionState, Support};

const SYSTEM_AUDIO_VAL: &str = "__system__";
const AUTO_TEMPLATE_VAL: &str = "__auto__";

/// Frozen seam signature: renders `/meetings/new` (`StartForm`).
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let host_back = host.clone();
    let host_start = host.clone();

    let header = row()
        .key("meetings/start/header")
        .w_full()
        .items_center()
        .gap(10.0)
        .px(16.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .fill(t.background)
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::chevron_left(14.0, t.foreground),
                    text: "Meetings".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm),
            )
            .key("meetings/start/back")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_back, "/meetings", tx);
            }),
        )
        .child(
            text("New meeting")
                .font(text_sm(weight::SEMIBOLD))
                .color(t.foreground),
        );

    // Unsupported host empty state (`Support::None`).
    if let Support::None { reason } = &m.supported {
        return col()
            .key("meetings/start/unsupported")
            .w_full()
            .h_full()
            .min_h(0.0)
            .fill(t.background)
            .child(header)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .gap(8.0)
                    .padding(24.0)
                    .child(icons::mic_off(24.0, t.muted_foreground))
                    .child(
                        text("Meeting recording unavailable on this host")
                            .font(text_base(weight::SEMIBOLD))
                            .color(t.foreground),
                    )
                    .child(
                        text(reason.clone())
                            .font(text_sm(weight::NORMAL))
                            .color(t.muted_foreground),
                    ),
            );
    }

    let busy = m.start_busy;

    // 1. Audio source selector + Refresh + Mic toggle
    let source_val = m
        .start_process_pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| SYSTEM_AUDIO_VAL.to_owned());
    let mut source_entries: Vec<SelectEntry> = vec![SelectEntry::Option(SelectOption::new(
        SYSTEM_AUDIO_VAL,
        "System audio (all apps)",
    ))];
    if !m.processes.is_empty() {
        source_entries.push(SelectEntry::Separator);
        source_entries.push(SelectEntry::Label("Running apps".to_owned()));
        for p in &m.processes {
            let lbl = if p.active {
                format!("{} \u{00B7} playing", p.name)
            } else {
                p.name.clone()
            };
            source_entries.push(SelectEntry::Option(SelectOption::new(
                p.pid.to_string(),
                lbl,
            )));
        }
    }

    let source_select = select_with(
        s,
        cx,
        "meetings/start/source",
        Some(&source_val),
        source_entries,
        SelectProps {
            size: SelectSize::Default,
            disabled: busy,
            min_popup_width: 260.0,
            a11y_label: Some("Audio source".to_owned()),
            ..SelectProps::default()
        },
        |s: &mut State, val: String, _tx: &mut Tx| {
            if val == SYSTEM_AUDIO_VAL {
                s.viewers.meetings.start_process_pid = None;
            } else {
                s.viewers.meetings.start_process_pid = val.parse().ok();
            }
        },
    );

    let refresh_btn = button_with(
        cx,
        ButtonContent::Icon(
            icons::refresh_cw(14.0, t.muted_foreground).looping_if(
                m.processes_loading,
                LoopSpec::rotation(1.0).essential(true),
            ),
        ),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Icon)
            .disabled(busy || m.processes_loading)
            .a11y_label("Refresh audio apps"),
    )
    .key("meetings/start/refresh-procs")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        store::fetch_processes(s);
        store::fetch_permissions(s);
    });

    let mic_enabled = m.start_mic_enabled;
    let mic_toggle = button_with(
        cx,
        ButtonContent::IconText {
            icon: if mic_enabled {
                icons::mic(13.0, t.foreground)
            } else {
                icons::mic_off(13.0, t.muted_foreground)
            },
            text: if mic_enabled {
                "Mic on".to_owned()
            } else {
                "Mic muted".to_owned()
            },
        },
        ButtonProps::new(
            if mic_enabled {
                ButtonVariant::Outline
            } else {
                ButtonVariant::Secondary
            },
            ButtonSize::Default,
        )
        .disabled(busy),
    )
    .key("meetings/start/mic-toggle")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.viewers.meetings.start_mic_enabled = !s.viewers.meetings.start_mic_enabled;
        s.viewers.meetings.mic_muted = !s.viewers.meetings.start_mic_enabled;
    });

    // 2. Title & Context
    let title_input = input_with(
        cx,
        "meetings/start/title",
        &m.start_title_edit,
        InputProps::default()
            .placeholder("Optional title (auto-generated after summary)")
            .disabled(busy),
    )
    .on_edit(|s: &mut State| &mut s.viewers.meetings.start_title_edit)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        s.viewers.meetings.start_title = s.viewers.meetings.start_title_edit.text.clone();
    });

    let context_area = textarea_with(
        cx,
        "meetings/start/context",
        &m.start_context_edit,
        TextareaProps {
            placeholder: Some(
                "Agenda, attendees, or anything the meeting assistant should know…".to_owned(),
            ),
            min_height: Some(80.0),
            max_height: Some(160.0),
            disabled: busy,
            ..TextareaProps::default()
        },
    )
    .on_edit(|s: &mut State| &mut s.viewers.meetings.start_context_edit);

    // 3. Project chip & Calendar event switcher
    let project_picker = project_chip::view_picker(
        s,
        cx,
        "meetings/start/project",
        m.start_project.as_deref(),
        "Default",
        busy,
        Rc::new(|s, proj, _tx| {
            s.viewers.meetings.start_project = proj;
        }),
        Some(Rc::new(|s, name, _tx| {
            store::create_project_and_assign(s, name, None);
        })),
    );
    let event_picker = event_switcher::view(s, cx);

    // 4. Session model combobox (with effort when supported)
    let selected_model_info = m
        .start_model
        .as_deref()
        .and_then(|id| s.meta.models.iter().find(|mi| mi.id == id));
    let effort_props = selected_model_info.and_then(|mi| {
        if mi.efforts.is_empty() {
            None
        } else {
            Some(EffortProps {
                levels: mi.efforts.clone(),
                current: m.start_effort.clone(),
                labels: HashMap::new(),
                required: false,
                on_select: Rc::new(|s: &mut State, eff: Option<String>, _tx: &mut Tx| {
                    s.viewers.meetings.start_effort = eff;
                }),
            })
        }
    });
    let model_picker = model_combobox(
        s,
        cx,
        ModelComboboxProps {
            id: "meetings-start-model".to_owned(),
            models: s.meta.models.clone(),
            value: m.start_model.clone(),
            effort: effort_props,
            none_label: Some("Default model".to_owned()),
            disabled: busy,
            small: false,
            aria_label: Some("Meeting session model".to_owned()),
            on_change: Rc::new(|s: &mut State, model: Option<String>, _tx: &mut Tx| {
                s.viewers.meetings.start_model = model;
                if s.viewers.meetings.start_model.is_none() {
                    s.viewers.meetings.start_effort = None;
                }
            }),
        },
    );

    // 5. Note template select
    let tpl_val = m
        .start_template
        .clone()
        .unwrap_or_else(|| AUTO_TEMPLATE_VAL.to_owned());
    let mut tpl_entries = vec![SelectEntry::Option(SelectOption::new(
        AUTO_TEMPLATE_VAL,
        "Automatic",
    ))];
    for tpl in &m.templates {
        tpl_entries.push(SelectEntry::Option(SelectOption::new(
            tpl.slug.clone(),
            tpl.name.clone(),
        )));
    }
    let template_select = select_with(
        s,
        cx,
        "meetings/start/template",
        Some(&tpl_val),
        tpl_entries,
        SelectProps {
            size: SelectSize::Sm,
            disabled: busy,
            min_popup_width: 200.0,
            a11y_label: Some("Note template".to_owned()),
            ..SelectProps::default()
        },
        |s: &mut State, val: String, _tx: &mut Tx| {
            if val == AUTO_TEMPLATE_VAL {
                s.viewers.meetings.start_template = None;
            } else {
                s.viewers.meetings.start_template = Some(val);
            }
        },
    );

    // 6. Context mode segmented picker
    let mode_val = m.start_memory.unwrap_or(MemoryMode::Epochs);
    let mode_picker = mode_picker_view(
        cx,
        "meetings/start/mode",
        mode_val,
        busy,
        &DisabledModes::default(),
        "Meeting context mode",
        ModePickerVariant::Segmented,
        ModePickerSize::Default,
        |s: &mut State, mode: MemoryMode, _tx: &mut Tx| {
            s.viewers.meetings.start_memory = Some(mode);
        },
    );

    // 7. Permissions block
    let perms_section = permissions_card(s, cx);

    let mut form = col()
        .w_full()
        .max_w(580.0)
        .gap(16.0)
        .padding(24.0);

    if let Support::Partial { reason } = &m.supported {
        form = form.child(
            row()
                .w_full()
                .items_start()
                .gap(8.0)
                .padding(10.0)
                .radius(radius::MD)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.5))
                .child(icons::alert_triangle(14.0, t.status_warning_fg))
                .child(
                    text(reason.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_warning_fg)
                        .grow(1.0),
                ),
        );
    }

    form = form
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label(cx, "Audio source"))
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(8.0)
                        .child(source_select.grow(1.0))
                        .child(refresh_btn)
                        .child(mic_toggle),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label(cx, "Title"))
                .child(title_input),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label(cx, "Context"))
                .child(context_area),
        )
        .child(
            row()
                .w_full()
                .items_start()
                .flex_wrap()
                .gap(16.0)
                .child(
                    col()
                        .gap(6.0)
                        .child(label(cx, "Project"))
                        .child(project_picker),
                )
                .child(
                    col()
                        .gap(6.0)
                        .child(label(cx, "Calendar event"))
                        .child(event_picker),
                ),
        )
        .child(
            row()
                .w_full()
                .items_start()
                .flex_wrap()
                .gap(16.0)
                .child(
                    col()
                        .gap(6.0)
                        .child(label(cx, "Session model"))
                        .child(model_picker),
                )
                .child(
                    col()
                        .gap(6.0)
                        .child(label(cx, "Note template"))
                        .child(template_select),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(label(cx, "Context mode"))
                .child(mode_picker)
                .child(
                    text(store::meeting_mode_desc(mode_val))
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        )
        .child(perms_section);

    if let Some(err) = &m.start_error {
        form = form.child(
            row()
                .w_full()
                .items_start()
                .gap(8.0)
                .padding(10.0)
                .radius(radius::MD)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.5))
                .child(icons::circle_alert(14.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_danger_fg)
                        .grow(1.0),
                ),
        );
    }

    form = form
        .child(
            text(store::LAWFUL)
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .justify_end()
                .gap(8.0)
                .child(
                    button_with(
                        cx,
                        if busy {
                            ButtonContent::IconText {
                                icon: icons::loader_circle(14.0, t.primary_foreground)
                                    .looping(LoopSpec::rotation(1.0).essential(true)),
                                text: "Starting…".to_owned(),
                            }
                        } else {
                            ButtonContent::IconText {
                                icon: icons::mic(14.0, t.primary_foreground),
                                text: "Start Recording".to_owned(),
                            }
                        },
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Default)
                            .disabled(busy)
                            .default_button(true),
                    )
                    .key("meetings/start/submit")
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::start_meeting_from_form(s, host_start.clone());
                    }),
                ),
        );

    col()
        .key("meetings/start/page")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background)
        .child(header)
        .child(
            col()
                .key("meetings/start/scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec::vertical())
                .child(form),
        )
}

fn permissions_card(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let perms = s.viewers.meetings.permissions.as_ref();
    let mic_state = perms.map(|p| p.microphone);
    let sys_state = perms.map(|p| p.audio_capture);
    let any_denied = mic_state == Some(PermissionState::Denied)
        || sys_state == Some(PermissionState::Denied);

    let mut card = col()
        .w_full()
        .gap(6.0)
        .padding(12.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border)
        .child(
            text("Permissions")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.muted_foreground),
        )
        .child(perm_row(cx, "Microphone", mic_state))
        .child(perm_row(cx, "System audio recording", sys_state));

    if any_denied {
        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_end()
                .mt(4.0)
                .child(
                    button(
                        cx,
                        "Open System Settings",
                        ButtonVariant::Outline,
                        ButtonSize::Xs,
                    )
                    .key("meetings/start/open-settings")
                    .on_press(|_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(
                            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
                        );
                    }),
                ),
        );
    }

    card
}

fn perm_row(cx: &Cx<State>, name: &str, state: Option<PermissionState>) -> El {
    let t = tok(cx);
    let (icon, status_text, color) = match state {
        Some(PermissionState::Granted) => (
            icons::check(13.0, t.status_success_fg),
            "Granted",
            t.status_success_fg,
        ),
        Some(PermissionState::Denied) => (
            icons::x(13.0, t.status_danger_fg),
            "Denied",
            t.status_danger_fg,
        ),
        Some(PermissionState::NotDetermined) => (
            icons::circle_alert(13.0, t.muted_foreground),
            "asked on first start",
            t.muted_foreground,
        ),
        None => (
            icons::loader_circle(13.0, t.muted_foreground)
                .looping(LoopSpec::rotation(1.0).essential(true)),
            "Checking…",
            t.muted_foreground,
        ),
    };
    row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(icon)
        .child(
            text(name.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .grow(1.0),
        )
        .child(text(status_text).font(text_xs(weight::NORMAL)).color(color))
}

trait LoopingIf {
    fn looping_if(self, cond: bool, spec: LoopSpec) -> Self;
}

impl LoopingIf for El {
    fn looping_if(self, cond: bool, spec: LoopSpec) -> Self {
        if cond {
            self.looping(spec)
        } else {
            self
        }
    }
}
