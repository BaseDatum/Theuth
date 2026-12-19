//! Agent question card (`AskCard` & `AnsweredAskCard`) + `ask-drafts` draft state helpers.
//!
//! Draft answers are persisted directly in `s.session.asks[id].draft_answers` so unrelated
//! transcript streaming events never wipe in-progress user selections or typed text.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/AskCard.tsx`
//! - `crates/desktop/ui/src/components/chat/ask-drafts.ts`

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use rune::{Cursor, Cx, El, Key, KeyEvent, Tx, col, el, row, text};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, PendingAsk};
use crate::theme::{radius, sp, text_px, text_xs, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods;
use crate::wire::types::Answer;

// ---------------------------------------------------------------------------
// `ask-drafts.ts` types & pure helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedOption {
    pub label: String,
    pub description: Option<String>,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedQuestion {
    pub id: String,
    pub prompt: String,
    pub options: Vec<ParsedOption>,
    pub multi_select: bool,
    pub allow_other: bool,
    pub placeholder: Option<String>,
}

/// Draft for a single question (`Draft` in `ask-drafts.ts`).
/// Note: `own` text is preserved independently of `selected` so toggling an option and back
/// never loses what the user typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    /// Selected single-choice index (`None` when using `own`, `multi`, or unanswered).
    pub choice: Option<usize>,
    /// Selected multi-choice indices when `question.multi_select` is true.
    pub multi: BTreeSet<usize>,
    /// Free-text / custom "Other" text buffer.
    pub own: String,
    /// Whether the user explicitly chose the free-text / "Other" input mode.
    pub using_own: bool,
    /// Whether the user marked this question as skipped.
    pub skipped: bool,
}

impl Draft {
    pub fn from_json(val: Option<&Value>, has_options: bool, multi_select: bool) -> Self {
        let Some(val) = val else {
            return Self {
                using_own: !has_options,
                ..Self::default()
            };
        };
        if let Some(obj) = val.as_object() {
            let choice = obj
                .get("choice")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let mut multi = BTreeSet::new();
            if let Some(arr) = obj.get("multi").and_then(Value::as_array) {
                for item in arr {
                    if let Some(idx) = item.as_u64() {
                        multi.insert(idx as usize);
                    }
                }
            }
            let own = obj
                .get("own")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let using_own = obj
                .get("using_own")
                .and_then(Value::as_bool)
                .unwrap_or(!has_options || (!own.is_empty() && choice.is_none() && multi.is_empty()));
            let skipped = obj
                .get("skipped")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            return Self {
                choice,
                multi,
                own,
                using_own,
                skipped,
            };
        }
        if let Some(s) = val.as_str() {
            return Self {
                own: s.to_owned(),
                using_own: true,
                ..Self::default()
            };
        }
        if let Some(idx) = val.as_u64() {
            let mut d = Self::default();
            if multi_select {
                d.multi.insert(idx as usize);
            } else {
                d.choice = Some(idx as usize);
            }
            return d;
        }
        Self {
            using_own: !has_options,
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        let multi: Vec<usize> = self.multi.iter().copied().collect();
        json!({
            "choice": self.choice,
            "multi": multi,
            "own": self.own,
            "using_own": self.using_own,
            "skipped": self.skipped,
        })
    }

    /// Whether this question has a valid answer or is skipped.
    pub fn is_answered(&self, q: &ParsedQuestion) -> bool {
        if self.skipped {
            return true;
        }
        if q.multi_select {
            !self.multi.is_empty() || (self.using_own && !self.own.trim().is_empty())
        } else if q.options.is_empty() || self.using_own {
            !self.own.trim().is_empty()
        } else {
            self.choice.is_some()
        }
    }

    /// Convert this draft to a wire [`Answer`] (`toAnswer` in `ask-drafts.ts`).
    pub fn to_answer(&self, q: &ParsedQuestion) -> Answer {
        if self.skipped {
            return Answer::Skipped;
        }
        if q.multi_select {
            let mut labels: Vec<String> = self
                .multi
                .iter()
                .filter_map(|&idx| q.options.get(idx).map(|o| o.label.clone()))
                .collect();
            if self.using_own && !self.own.trim().is_empty() {
                labels.push(self.own.trim().to_owned());
            }
            if labels.is_empty() {
                Answer::Skipped
            } else if labels.len() == 1 && !self.using_own {
                if let Some(&only_idx) = self.multi.iter().next() {
                    return Answer::Choice {
                        index: only_idx as u64,
                    };
                }
                Answer::Text {
                    text: labels.join(", "),
                }
            } else {
                Answer::Text {
                    text: labels.join(", "),
                }
            }
        } else if !self.using_own {
            if let Some(idx) = self.choice {
                Answer::Choice { index: idx as u64 }
            } else if !self.own.trim().is_empty() {
                Answer::Text {
                    text: self.own.trim().to_owned(),
                }
            } else {
                Answer::Skipped
            }
        } else {
            let trimmed = self.own.trim();
            if trimmed.is_empty() {
                Answer::Skipped
            } else {
                Answer::Text {
                    text: trimmed.to_owned(),
                }
            }
        }
    }
}

/// Parse one raw JSON question into a normalized [`ParsedQuestion`].
pub fn parse_question(raw: &Value, idx: usize) -> ParsedQuestion {
    let id = raw
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("q{idx}"));
    let prompt = raw
        .get("prompt")
        .or_else(|| raw.get("question"))
        .or_else(|| raw.get("text"))
        .or_else(|| raw.get("label"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let multi_select = raw
        .get("multi_select")
        .or_else(|| raw.get("is_multi_select"))
        .or_else(|| raw.get("multiple"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_other = raw
        .get("allow_other")
        .or_else(|| raw.get("allow_custom"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let placeholder = raw
        .get("placeholder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut options = Vec::new();
    if let Some(arr) = raw.get("options").and_then(Value::as_array) {
        for opt in arr {
            if let Some(s) = opt.as_str() {
                let (clean, rec) = strip_recommended_prefix(s);
                options.push(ParsedOption {
                    label: clean,
                    description: None,
                    recommended: rec,
                });
            } else if let Some(obj) = opt.as_object() {
                let raw_label = obj
                    .get("label")
                    .or_else(|| obj.get("text"))
                    .or_else(|| obj.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let (clean, prefix_rec) = strip_recommended_prefix(raw_label);
                let rec = obj
                    .get("recommended")
                    .and_then(Value::as_bool)
                    .unwrap_or(prefix_rec);
                let description = obj
                    .get("description")
                    .or_else(|| obj.get("detail"))
                    .or_else(|| obj.get("note"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                options.push(ParsedOption {
                    label: clean,
                    description,
                    recommended: rec,
                });
            }
        }
    }

    ParsedQuestion {
        id,
        prompt,
        options,
        multi_select,
        allow_other,
        placeholder,
    }
}

/// Detect & strip a leading `(Recommended)` tag (`recommendedLabel` in `ask-drafts.ts`).
pub fn strip_recommended_prefix(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    for prefix in ["(Recommended)", "(recommended)", "[Recommended]"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return (rest.trim().to_owned(), true);
        }
    }
    if let Some(rest) = trimmed.strip_suffix("(Recommended)").or_else(|| trimmed.strip_suffix("(recommended)")) {
        return (rest.trim().to_owned(), true);
    }
    (trimmed.to_owned(), false)
}

/// Read drafts for all questions of a [`PendingAsk`] without mutating state (`draftsFor`).
pub fn drafts_for(ask: &PendingAsk, questions: &[ParsedQuestion]) -> Vec<Draft> {
    questions
        .iter()
        .map(|q| {
            Draft::from_json(
                ask.draft_answers.get(&q.id),
                !q.options.is_empty(),
                q.multi_select,
            )
        })
        .collect()
}

/// True when every question has an answer or is marked skipped (`allAnswered`).
pub fn all_answered(questions: &[ParsedQuestion], drafts: &[Draft]) -> bool {
    !questions.is_empty()
        && questions
            .iter()
            .zip(drafts.iter())
            .all(|(q, d)| d.is_answered(q))
}

/// Parse `ask_user` tool output text (`id: value` lines) for `AnsweredAskCard` (`parseAnswers`).
pub fn parse_answers(output: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(output) = output else {
        return map;
    };
    if let Some(obj) = output.as_object() {
        if let Some(ans) = obj.get("answers").and_then(Value::as_object) {
            for (k, v) in ans {
                let s = v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string());
                map.insert(k.clone(), s);
            }
            if !map.is_empty() {
                return map;
            }
        }
        if let Some(text_out) = obj
            .get("text")
            .or_else(|| obj.get("content"))
            .and_then(Value::as_str)
        {
            parse_answer_lines(text_out, &mut map);
            return map;
        }
    }
    if let Some(raw) = output.as_str() {
        parse_answer_lines(raw, &mut map);
    }
    map
}

fn parse_answer_lines(raw: &str, out: &mut BTreeMap<String, String>) {
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                out.insert(key.to_owned(), val.to_owned());
            }
        }
    }
}

/// Extract questions from an `ask_user` tool entry input (`askQuestions`).
pub fn ask_questions(input: &Value) -> Vec<ParsedQuestion> {
    input
        .get("questions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(idx, q)| parse_question(q, idx))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Local transient status (busy / sent / error) — draft text lives in `State`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct AskSubmitState {
    busy: bool,
    sent: bool,
    dismissed: bool,
    error: Option<String>,
}

thread_local! {
    static ASK_SUBMIT: RefCell<BTreeMap<String, AskSubmitState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn read_submit(id: &str) -> AskSubmitState {
    ASK_SUBMIT.with(|m| m.borrow().get(id).cloned().unwrap_or_default())
}

fn update_submit(id: &str, f: impl FnOnce(&mut AskSubmitState)) {
    ASK_SUBMIT.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(id.to_owned()).or_default();
        f(entry);
    });
}

fn mutate_draft(
    s: &mut State,
    ask_id: &str,
    q: &ParsedQuestion,
    f: impl FnOnce(&mut Draft),
) {
    if let Some(ask) = s.session.asks.get_mut(ask_id) {
        let mut draft = Draft::from_json(
            ask.draft_answers.get(&q.id),
            !q.options.is_empty(),
            q.multi_select,
        );
        f(&mut draft);
        ask.draft_answers.insert(q.id.clone(), draft.to_json());
    }
}

fn send_answers(s: &mut State, tx: &mut Tx, ask_id: String) {
    let Some(ask) = s.session.asks.get(&ask_id) else {
        return;
    };
    let questions: Vec<ParsedQuestion> = ask
        .questions
        .iter()
        .enumerate()
        .map(|(i, q)| parse_question(q, i))
        .collect();
    let drafts = drafts_for(ask, &questions);
    if !all_answered(&questions, &drafts) {
        return;
    }
    let wire_answers: Vec<Answer> = questions
        .iter()
        .zip(drafts.iter())
        .map(|(q, d)| d.to_answer(q))
        .collect();

    update_submit(&ask_id, |st| {
        st.busy = true;
        st.error = None;
    });
    tx.instant();

    let id_cb = ask_id.clone();
    s.rpc
        .call::<methods::AnswerAsk>((ask_id, Some(wire_answers)), move |s, res, tx| {
            match res {
                Ok(_) => {
                    s.session.asks.remove(&id_cb);
                    update_submit(&id_cb, |st| {
                        st.busy = false;
                        st.sent = true;
                        st.error = None;
                    });
                }
                Err(err) => {
                    update_submit(&id_cb, |st| {
                        st.busy = false;
                        st.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        });
}

fn dismiss_ask(s: &mut State, tx: &mut Tx, ask_id: String) {
    update_submit(&ask_id, |st| {
        st.busy = true;
        st.error = None;
    });
    tx.instant();

    let id_cb = ask_id.clone();
    s.rpc
        .call::<methods::AnswerAsk>((ask_id, None), move |s, res, tx| {
            match res {
                Ok(_) => {
                    s.session.asks.remove(&id_cb);
                    update_submit(&id_cb, |st| {
                        st.busy = false;
                        st.dismissed = true;
                        st.error = None;
                    });
                }
                Err(err) => {
                    update_submit(&id_cb, |st| {
                        st.busy = false;
                        st.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        });
}

// ---------------------------------------------------------------------------
// Frozen seam 1: `view_pending`
// ---------------------------------------------------------------------------

/// Frozen seam: render a pending `AskCard` (or compact `RelayCard` for `decision:*` packets).
pub fn view_pending(
    _s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    ask: &PendingAsk,
    from: Option<&str>,
) -> El {
    let t = tok(cx);
    let submit = read_submit(&ask.id);
    let card_key = format!("ask:{}", ask.id);
    let questions: Vec<ParsedQuestion> = ask
        .questions
        .iter()
        .enumerate()
        .map(|(idx, q)| parse_question(q, idx))
        .collect();
    let drafts = drafts_for(ask, &questions);
    let ready_to_send = all_answered(&questions, &drafts);
    let locked = ctx.read_only || submit.busy || submit.sent || submit.dismissed;
    let is_relay = ask.id.starts_with("decision:");

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if submit.sent || submit.dismissed {
                t.border_subtle
            } else {
                t.status_info_border.alpha(0.55)
            },
        )
        .clip_rounded(radius::MD);

    // Header
    let mut header_left = row()
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .min_w(0.0)
        .grow(1.0)
        .child(
            text(if is_relay {
                "Decision requested"
            } else if questions.len() > 1 {
                "Questions"
            } else {
                "Question"
            })
            .font(text_px(13.0, 18.0, weight::SEMIBOLD))
            .color(t.fg_primary),
        );

    if let Some(origin) = from.filter(|f| !f.trim().is_empty()) {
        header_left = header_left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(icons::users(11.0, t.fg_tertiary))
                .child(
                    text(format!("from {origin}"))
                        .font(text_px(10.5, 14.0, weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    let status_pill = if submit.sent {
        el()
            .px(6.0)
            .py(1.5)
            .radius(radius::FULL)
            .fill(t.status_success_bg)
            .child(
                text("Sent")
                    .font(text_px(10.5, 14.0, weight::MEDIUM))
                    .color(t.status_success_fg),
            )
    } else if submit.dismissed {
        el()
            .px(6.0)
            .py(1.5)
            .radius(radius::FULL)
            .fill(t.bg_layer_2)
            .child(
                text("Dismissed")
                    .font(text_px(10.5, 14.0, weight::MEDIUM))
                    .color(t.fg_tertiary),
            )
    } else if questions.len() > 1 {
        let answered_n = questions
            .iter()
            .zip(drafts.iter())
            .filter(|(q, d)| d.is_answered(q))
            .count();
        el()
            .px(6.0)
            .py(1.5)
            .radius(radius::FULL)
            .fill(t.bg_layer_2)
            .child(
                text(format!("{answered_n}/{}", questions.len()))
                    .font(text_px(10.5, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            )
    } else {
        el().size(0.0, 0.0)
    };

    card = card.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(sp(3.5))
            .py(sp(2.5))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(header_left)
            .child(status_pill.shrink_by(0.0)),
    );

    // Questions body
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(3.0))
        .gap(14.0);

    let single_q = questions.len() == 1;
    for (q_idx, (q, draft)) in questions.iter().zip(drafts.iter()).enumerate() {
        body = body.child(render_question_block(
            cx,
            &card_key,
            &ask.id,
            q_idx,
            q,
            draft,
            locked,
            single_q,
        ));
    }

    if let Some(ref err_msg) = submit.error {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .child(icons::alert_circle(13.0, t.status_danger_fg).shrink_by(0.0))
                .child(
                    text(err_msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(body);

    // Footer actions (hidden once locked/sent/dismissed).
    if !submit.sent && !submit.dismissed {
        let id_send = ask.id.clone();
        let id_dismiss = ask.id.clone();
        let send_disabled = locked || !ready_to_send;

        let send_btn = button_with(
            cx,
            if submit.busy {
                "Sending…"
            } else if questions.len() > 1 {
                "Send answers"
            } else {
                "Send answer"
            },
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("{card_key}/send"))
                .disabled(send_disabled)
                .default_button(!send_disabled),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            send_answers(s, tx, id_send.clone());
        });

        let dismiss_btn = button_with(
            cx,
            "Dismiss",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("{card_key}/dismiss"))
                .disabled(locked),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            dismiss_ask(s, tx, id_dismiss.clone());
        });

        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_end()
                .gap(8.0)
                .px(sp(3.5))
                .py(sp(2.5))
                .fill(t.bg_page.alpha(0.35))
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(dismiss_btn)
                .child(send_btn),
        );
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn render_question_block(
    cx: &Cx<State>,
    card_key: &str,
    ask_id: &str,
    q_idx: usize,
    q: &ParsedQuestion,
    draft: &Draft,
    locked: bool,
    submit_on_enter: bool,
) -> El {
    let t = tok(cx);
    let q_key = format!("{card_key}/q/{q_idx}/{}", q.id);

    // Question prompt + Skip toggle button.
    let aid_skip = ask_id.to_owned();
    let q_skip = q.clone();
    let skip_btn = button_with(
        cx,
        if draft.skipped { "Skipped" } else { "Skip" },
        ButtonProps::new(
            if draft.skipped {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            },
            ButtonSize::Xs,
        )
        .key(format!("{q_key}/skip"))
        .disabled(locked),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        mutate_draft(s, &aid_skip, &q_skip, |d| d.skipped = !d.skipped);
        tx.instant();
    });

    let mut q_col = col()
        .key(q_key.clone())
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_start()
                .justify_between()
                .gap(8.0)
                .child(
                    text(q.prompt.clone())
                        .font(text_px(13.0, 18.0, weight::MEDIUM))
                        .color(if draft.skipped {
                            t.fg_tertiary
                        } else {
                            t.fg_primary
                        })
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                )
                .child(skip_btn.shrink_by(0.0)),
        );

    if draft.skipped {
        return q_col;
    }

    // Options list (radio for single-select, checkboxes for multi-select).
    if !q.options.is_empty() {
        let mut opts_col = col().w_full().min_w(0.0).gap(4.0);
        for (opt_idx, opt) in q.options.iter().enumerate() {
            let is_selected = if q.multi_select {
                draft.multi.contains(&opt_idx)
            } else {
                !draft.using_own && draft.choice == Some(opt_idx)
            };

            let indicator = if q.multi_select {
                el()
                    .mt(2.0)
                    .size(15.0, 15.0)
                    .radius(4.0)
                    .fill(if is_selected { t.primary } else { t.bg_page })
                    .border(
                        1.0,
                        if is_selected {
                            t.primary
                        } else {
                            t.border_strong
                        },
                    )
                    .items_center()
                    .justify_center()
                    .shrink_by(0.0)
                    .child(if is_selected {
                        icons::check(11.0, t.primary_foreground)
                    } else {
                        el().size(0.0, 0.0)
                    })
            } else {
                el()
                    .mt(2.0)
                    .size(15.0, 15.0)
                    .radius(radius::FULL)
                    .fill(t.bg_page)
                    .border(
                        if is_selected { 4.5 } else { 1.5 },
                        if is_selected {
                            t.fg_accent
                        } else {
                            t.border_strong
                        },
                    )
                    .shrink_by(0.0)
            };

            let mut label_row = row().items_center().gap(6.0).flex_wrap().min_w(0.0).child(
                text(opt.label.clone())
                    .font(text_xs(if is_selected {
                        weight::SEMIBOLD
                    } else {
                        weight::NORMAL
                    }))
                    .color(t.fg_primary)
                    .wrap(),
            );
            if opt.recommended {
                label_row = label_row.child(
                    el()
                        .px(5.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(t.status_info_bg)
                        .child(
                            text("recommended")
                                .font(text_px(10.0, 13.0, weight::MEDIUM))
                                .color(t.status_info_fg),
                        ),
                );
            }

            let mut text_col = col().min_w(0.0).grow(1.0).gap(2.0).child(label_row);
            if let Some(ref desc) = opt.description {
                text_col = text_col.child(
                    text(desc.clone())
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                );
            }

            let aid_opt = ask_id.to_owned();
            let q_opt = q.clone();
            let mut opt_row = row()
                .key(format!("{q_key}/opt/{opt_idx}"))
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(if is_selected {
                    t.bg_layer_2.alpha(0.75)
                } else {
                    t.bg_page.alpha(0.5)
                })
                .border(
                    1.0,
                    if is_selected {
                        t.fg_accent.alpha(0.65)
                    } else {
                        t.border_subtle
                    },
                )
                .hover_fill(t.bg_layer_2.alpha(0.65))
                .cursor(if locked {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .focusable(!locked)
                .press_on_return()
                .label(opt.label.clone())
                .child(indicator)
                .child(text_col);

            if !locked {
                opt_row = opt_row.on_press(move |s: &mut State, tx: &mut Tx| {
                    mutate_draft(s, &aid_opt, &q_opt, |d| {
                        d.skipped = false;
                        if q_opt.multi_select {
                            if !d.multi.remove(&opt_idx) {
                                d.multi.insert(opt_idx);
                            }
                        } else {
                            d.choice = Some(opt_idx);
                            d.using_own = false;
                        }
                    });
                    tx.instant();
                });
            }

            opts_col = opts_col.child(opt_row);
        }
        q_col = q_col.child(opts_col);
    }

    // Free-text / custom "Other" input.
    if q.options.is_empty() || q.allow_other {
        let input_key = format!("{q_key}/own-input");
        let is_own_active = q.options.is_empty() || draft.using_own;
        let ph = q
            .placeholder
            .clone()
            .unwrap_or_else(|| {
                if q.options.is_empty() {
                    "Type your answer…".to_owned()
                } else {
                    "Type your own…".to_owned()
                }
            });
        let empty = draft.own.is_empty();
        let shown_text = if empty { ph } else { draft.own.clone() };

        let aid_press = ask_id.to_owned();
        let q_press = q.clone();
        let ik_press = input_key.clone();
        let aid_paste = ask_id.to_owned();
        let q_paste = q.clone();
        let aid_key = ask_id.to_owned();
        let q_key_clone = q.clone();

        let mut input_box = row()
            .key(input_key)
            .w_full()
            .min_w(0.0)
            .min_h(32.0)
            .items_center()
            .px(10.0)
            .py(6.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(
                1.0,
                if is_own_active && !empty {
                    t.fg_accent.alpha(0.65)
                } else {
                    t.border_default
                },
            )
            .focus_border(t.fg_accent)
            .focus_ring(2.0, 0.0, t.fg_accent.alpha(0.3))
            .focus_ring_always()
            .focusable(!locked)
            .cursor(if locked {
                Cursor::Default
            } else {
                Cursor::Text
            })
            .label(format!("Answer for {}", q.prompt))
            .child(
                text(shown_text)
                    .font(text_xs(weight::NORMAL))
                    .color(if empty { t.fg_tertiary } else { t.fg_primary })
                    .w_full()
                    .wrap(),
            );

        if !locked {
            input_box = input_box
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    mutate_draft(s, &aid_press, &q_press, |d| {
                        d.using_own = true;
                        d.skipped = false;
                    });
                    tx.focus(ik_press.clone(), true);
                    tx.instant();
                })
                .on_paste(move |s: &mut State, pasted: &str, tx: &mut Tx| {
                    let clean = pasted.replace(['\r', '\n'], " ");
                    mutate_draft(s, &aid_paste, &q_paste, |d| {
                        d.using_own = true;
                        d.skipped = false;
                        d.own.push_str(&clean);
                    });
                    tx.instant();
                })
                .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                    match &ev.key {
                        Key::Enter if !ev.mods.shift && submit_on_enter => {
                            send_answers(s, tx, aid_key.clone());
                            true
                        }
                        Key::Backspace => {
                            mutate_draft(s, &aid_key, &q_key_clone, |d| {
                                d.using_own = true;
                                if ev.mods.cmd {
                                    d.own.clear();
                                } else {
                                    d.own.pop();
                                }
                            });
                            tx.instant();
                            true
                        }
                        Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                            mutate_draft(s, &aid_key, &q_key_clone, |d| {
                                d.using_own = true;
                                d.skipped = false;
                                d.own.push_str(ch);
                            });
                            tx.instant();
                            true
                        }
                        _ => false,
                    }
                });
        }

        q_col = q_col.child(input_box);
    }

    q_col
}

// ---------------------------------------------------------------------------
// Frozen seam 2: `view_answered` (`AnsweredAskCard`)
// ---------------------------------------------------------------------------

/// Frozen seam: render a compact Q&A summary card for a completed `ask_user` tool entry.
pub fn view_answered(_s: &State, cx: &mut Cx<State>, _ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let card_key = format!("ask-answered:{}", entry.id);

    let (questions, answers) = match &entry.kind {
        EntryKind::Tool { input, output, .. } => {
            (ask_questions(input), parse_answers(output.as_ref()))
        }
        _ => (Vec::new(), BTreeMap::new()),
    };

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_rounded(radius::MD)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(sp(3.0))
                .py(sp(2.0))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(icons::check_circle_2(13.0, t.status_success_fg).shrink_by(0.0))
                .child(
                    text("Answered")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                ),
        );

    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.0))
        .py(sp(2.0))
        .gap(8.0);

    if !questions.is_empty() {
        for (idx, q) in questions.iter().enumerate() {
            let ans = answers
                .get(&q.id)
                .or_else(|| answers.get(&q.prompt))
                .cloned()
                .unwrap_or_else(|| "(no answer)".to_owned());
            let is_skipped = ans.eq_ignore_ascii_case("(skipped)")
                || ans.eq_ignore_ascii_case("skipped");

            body = body.child(
                col()
                    .key(format!("{card_key}/qa/{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        text(q.prompt.clone())
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary)
                            .w_full()
                            .wrap(),
                    )
                    .child(
                        text(ans)
                            .font(text_xs(if is_skipped {
                                weight::NORMAL
                            } else {
                                weight::MEDIUM
                            }))
                            .color(if is_skipped {
                                t.fg_tertiary
                            } else {
                                t.fg_primary
                            })
                            .w_full()
                            .wrap(),
                    ),
            );
        }
    } else if !answers.is_empty() {
        for (k, v) in &answers {
            body = body.child(
                row()
                    .key(format!("{card_key}/kv/{k}"))
                    .w_full()
                    .min_w(0.0)
                    .items_start()
                    .gap(6.0)
                    .child(
                        text(format!("{k}:"))
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary)
                            .shrink_by(0.0),
                    )
                    .child(
                        text(v.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_primary)
                            .min_w(0.0)
                            .grow(1.0)
                            .wrap(),
                    ),
            );
        }
    } else {
        body = body.child(
            text("Questions answered.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    card.child(body)
}
