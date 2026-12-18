//! Call-me entry (`open_with`) for `needs_you` notifications.
//!
//! When `talk_start` is called with `open_with: Some(TalkOpenWith::NeedsYou { attention })`, the
//! engine speaks first with a short spoken summary of the pending question or approval and routes
//! the user's spoken reply to the underlying ask or approval:
//! - Pending question (`ask_user`): resolves the ask via `agent::answer_ask` (matching option
//!   labels/ordinals when clear, otherwise sending the spoken words as a freeform `Answer::Text`).
//! - Pending approval: approves ONLY after a clear spoken yes AND a repeat-back confirmation
//!   (`"Just to confirm: approve <summary>?"`); denies on a clear spoken no; forwards anything
//!   unclear to the session as a regular user message without approving.
//!
//! When `open_with` is `None`, none of this module runs and live calls behave identically to
//! before.

use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::approval_summary;

/// Optional opening parameter on `talk_start` / [`crate::StartTalk`].
///
/// Only activates the speak-first / need-routing flow when present; omitting it keeps existing
/// live-call behavior unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TalkOpenWith {
    /// Start a call for a `needs_you` notification (pending question or tool approval).
    NeedsYou {
        /// Attention item identifier from the push notification (`theuth.attention`), e.g.
        /// `"ask:<uuid>"`, `"approval:<uuid>"`, or a raw UUID.
        attention: String,
    },
}

/// Resolved pending need tracked on a live talk that started with [`TalkOpenWith::NeedsYou`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingNeed {
    /// Pending `ask_user` prompt waiting on an answer.
    Ask {
        id: tools::AskId,
        questions: Vec<tools::Question>,
    },
    /// Pending tool approval waiting on allow/deny (with mandatory confirm-before-approve).
    Approval {
        id: tools::ApprovalId,
        tool: String,
        summary: String,
        awaiting_confirm: bool,
    },
    /// The referenced attention item is no longer pending (or is not a pending ask/approval).
    Fallback,
}

/// Classification of a spoken response to an approval prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpokenIntent {
    /// Unambiguous affirmative (`"yes"`, `"approve"`, `"go ahead"`, ...).
    ClearYes,
    /// Unambiguous negative (`"no"`, `"deny"`, `"cancel"`, ...).
    ClearNo,
    /// Anything hedged, mixed, or conversational; never approves.
    Unclear,
}

/// Action to take when the user finishes speaking while a [`PendingNeed`] is active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpokenRoute {
    /// Resolve a pending `ask_user` request.
    AnswerAsk {
        id: tools::AskId,
        answers: Vec<tools::Answer>,
    },
    /// Ask the user to repeat-back confirm before approving a tool call.
    ConfirmApproval { prompt: String },
    /// Resolve a pending tool approval (`Allow` only after confirmation, `Deny` on clear no).
    ResolveApproval {
        id: tools::ApprovalId,
        decision: tools::Decision,
        announcement: String,
    },
    /// Pass the spoken words through to the session as a normal user message.
    ForwardAsMessage,
}

/// Strip an optional `"ask:"` or `"approval:"` prefix and parse a UUID if present.
fn parse_attention_uuid(attention: &str, prefix: &str) -> Option<Uuid> {
    let trimmed = attention.trim();
    if let Some(rest) = trimmed.strip_prefix(prefix) {
        return Uuid::parse_str(rest.trim()).ok();
    }
    if !trimmed.contains(':') {
        return Uuid::parse_str(trimmed).ok();
    }
    None
}

/// Match `attention` against the currently pending asks and approvals for `session`.
///
/// Safety: if `attention` names a specific ask or approval UUID that is no longer pending, returns
/// [`PendingNeed::Fallback`] rather than silently binding to a different pending approval.
pub(crate) fn resolve_need(
    attention: &str,
    session: SessionId,
    asks: &[tools::AskRequested],
    approvals: &[tools::ApprovalRequested],
) -> PendingNeed {
    let trimmed = attention.trim();

    if let Some(want_id) = parse_attention_uuid(trimmed, "ask:")
        && let Some(ask) = asks.iter().find(|a| a.id.0 == want_id)
    {
        return PendingNeed::Ask {
            id: ask.id,
            questions: ask.questions.clone(),
        };
    }

    if let Some(want_id) = parse_attention_uuid(trimmed, "approval:")
        && let Some(app) = approvals.iter().find(|a| a.id.0 == want_id)
    {
        return PendingNeed::Approval {
            id: app.id,
            tool: app.tool.clone(),
            summary: approval_summary(&app.tool, &app.args),
            awaiting_confirm: false,
        };
    }

    // If the attention id explicitly targeted a specific ask/approval UUID that wasn't found,
    // do NOT fall back to a different pending item (prevents approving the wrong tool call).
    if trimmed.starts_with("ask:")
        || trimmed.starts_with("approval:")
        || Uuid::parse_str(trimmed).is_ok()
    {
        return PendingNeed::Fallback;
    }

    // Non-UUID / empty attention key: pick a sole pending item on this session if unambiguous.
    let session_asks: Vec<&tools::AskRequested> =
        asks.iter().filter(|a| a.session == session).collect();
    let session_approvals: Vec<&tools::ApprovalRequested> = approvals
        .iter()
        .filter(|a| a.session == session || a.root_session == Some(session))
        .collect();
    if session_asks.len() == 1 && session_approvals.is_empty() {
        let ask = session_asks[0];
        return PendingNeed::Ask {
            id: ask.id,
            questions: ask.questions.clone(),
        };
    }
    if session_approvals.len() == 1 && session_asks.is_empty() {
        let app = session_approvals[0];
        return PendingNeed::Approval {
            id: app.id,
            tool: app.tool.clone(),
            summary: approval_summary(&app.tool, &app.args),
            awaiting_confirm: false,
        };
    }

    PendingNeed::Fallback
}

/// Format the concise opening sentence the agent speaks first when the call connects.
pub(crate) fn opening_prompt(need: &PendingNeed) -> String {
    match need {
        PendingNeed::Ask { questions, .. } => {
            let Some(first) = questions.first() else {
                return "I have a question for you in this session. How should I proceed?".into();
            };
            let q = clean_sentence(&first.question);
            let mut out = if questions.len() > 1 {
                format!("I have {} questions. First: {q}", questions.len())
            } else {
                q
            };
            if !first.options.is_empty() {
                let labels: Vec<String> = first
                    .options
                    .iter()
                    .take(5)
                    .map(|c| c.label.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !labels.is_empty() {
                    let joined = join_spoken_list(&labels);
                    if !out.ends_with(['.', '?', '!']) {
                        out.push('.');
                    }
                    out.push_str(&format!(" Your options are {joined}."));
                }
            }
            out
        }
        PendingNeed::Approval { summary, .. } => {
            format!(
                "I need your approval to run {summary}. Say yes to approve, no to deny, or tell me what you'd like instead."
            )
        }
        PendingNeed::Fallback => {
            "That request is no longer waiting on you. How can I help?".into()
        }
    }
}

/// Build the repeat-back confirmation prompt spoken before approving a tool call.
pub(crate) fn confirm_approval_prompt(summary: &str) -> String {
    format!("Just to confirm: approve {summary}? Say yes to approve or no to deny.")
}

/// Strip the `[spoken, ...]` marker prefix prepended by `Policy::submit`.
pub(crate) fn strip_spoken_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("[spoken")
        && let Some(end) = rest.find(']')
    {
        return rest[end + 1..].trim();
    }
    trimmed
}

/// Classify a spoken utterance as a clear yes, clear no, or unclear.
///
/// Conservative by design: hedged, multi-clause, or conversational replies always classify as
/// [`SpokenIntent::Unclear`] so we never accidentally approve a tool call.
pub(crate) fn classify_yes_no(utterance: &str) -> SpokenIntent {
    let norm = normalize_phrase(utterance);
    if norm.is_empty() {
        return SpokenIntent::Unclear;
    }
    match norm.as_str() {
        "yes"
        | "yeah"
        | "yep"
        | "yup"
        | "sure"
        | "ok"
        | "okay"
        | "approve"
        | "approved"
        | "approve it"
        | "go ahead"
        | "do it"
        | "confirm"
        | "confirmed"
        | "yes approve"
        | "yes approve it"
        | "yes please"
        | "yes go ahead"
        | "yes do it"
        | "yes confirm"
        | "yes confirmed"
        | "yeah approve"
        | "yeah approve it"
        | "yeah go ahead"
        | "yeah do it"
        | "sure approve"
        | "sure go ahead" => SpokenIntent::ClearYes,
        "no"
        | "nope"
        | "nah"
        | "deny"
        | "denied"
        | "deny it"
        | "reject"
        | "reject it"
        | "cancel"
        | "stop"
        | "dont"
        | "don't"
        | "do not"
        | "no deny"
        | "no deny it"
        | "no thanks"
        | "no stop"
        | "no cancel"
        | "no dont"
        | "no don't"
        | "no do not"
        | "don't do it"
        | "dont do it"
        | "no don't do it"
        | "no dont do it"
        | "don't do that"
        | "dont do that"
        | "no don't do that"
        | "no dont do that"
        | "don't run that"
        | "dont run that"
        | "no don't run that"
        | "no dont run that"
        | "nah deny" => SpokenIntent::ClearNo,
        _ => SpokenIntent::Unclear,
    }
}

/// Convert a spoken utterance into answers for `questions`.
///
/// Matches clear option selections (exact label or ordinal like `"option 1"` / `"first"`) on the
/// first question, otherwise delivers the spoken words as [`tools::Answer::Text`].
pub(crate) fn match_ask_answers(
    questions: &[tools::Question],
    utterance: &str,
) -> Vec<tools::Answer> {
    let clean = utterance.trim();
    if questions.is_empty() {
        return Vec::new();
    }
    let first_answer = match_single_question(&questions[0], clean);
    let mut answers = Vec::with_capacity(questions.len());
    answers.push(first_answer);
    for _ in 1..questions.len() {
        answers.push(tools::Answer::Skipped);
    }
    answers
}

fn match_single_question(q: &tools::Question, utterance: &str) -> tools::Answer {
    if !q.options.is_empty() {
        let norm = normalize_phrase(utterance);
        // 1. Exact option label match (case/punctuation-insensitive).
        if let Some(idx) = q
            .options
            .iter()
            .position(|c| normalize_phrase(&c.label) == norm && !norm.is_empty())
        {
            return tools::Answer::Choice { index: idx };
        }
        // 2. Ordinal match ("1", "option 1", "number 1", "first", "the first one", ...).
        if let Some(idx) = parse_ordinal(&norm)
            && idx < q.options.len()
        {
            return tools::Answer::Choice { index: idx };
        }
        // 3. Unique option label contained as a whole phrase (e.g. "let's go with staging").
        let hits: Vec<usize> = q
            .options
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let lbl = normalize_phrase(&c.label);
                (!lbl.is_empty() && contains_phrase(&norm, &lbl)).then_some(i)
            })
            .collect();
        if hits.len() == 1 {
            return tools::Answer::Choice { index: hits[0] };
        }
    }
    tools::Answer::Text {
        text: utterance.to_owned(),
    }
}

/// Route a submitted spoken utterance against the active [`PendingNeed`] (if any).
pub(crate) fn route_spoken_answer(
    need: &mut Option<PendingNeed>,
    submitted_text: &str,
) -> SpokenRoute {
    let utterance = strip_spoken_prefix(submitted_text);
    let Some(current) = need.as_mut() else {
        return SpokenRoute::ForwardAsMessage;
    };
    match current {
        PendingNeed::Fallback => {
            *need = None;
            SpokenRoute::ForwardAsMessage
        }
        PendingNeed::Ask { .. } => {
            let Some(PendingNeed::Ask { id, questions }) = need.take() else {
                unreachable!()
            };
            let answers = match_ask_answers(&questions, utterance);
            SpokenRoute::AnswerAsk { id, answers }
        }
        PendingNeed::Approval {
            id,
            summary,
            awaiting_confirm,
            ..
        } => {
            let id = *id;
            match (classify_yes_no(utterance), *awaiting_confirm) {
                (SpokenIntent::ClearYes, false) => {
                    *awaiting_confirm = true;
                    SpokenRoute::ConfirmApproval {
                        prompt: confirm_approval_prompt(summary),
                    }
                }
                (SpokenIntent::ClearYes, true) => {
                    *need = None;
                    SpokenRoute::ResolveApproval {
                        id,
                        decision: tools::Decision::Allow,
                        announcement: "Approved.".into(),
                    }
                }
                (SpokenIntent::ClearNo, _) => {
                    *need = None;
                    SpokenRoute::ResolveApproval {
                        id,
                        decision: tools::Decision::Deny,
                        announcement: "Denied.".into(),
                    }
                }
                (SpokenIntent::Unclear, _) => {
                    // Never approve on unclear speech; reset any pending confirm and forward words.
                    *awaiting_confirm = false;
                    SpokenRoute::ForwardAsMessage
                }
            }
        }
    }
}

fn clean_sentence(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim().to_owned()
}

fn join_spoken_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} or {b}"),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    }
}

fn normalize_phrase(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    let padded_h = format!(" {haystack} ");
    let padded_n = format!(" {needle} ");
    padded_h.contains(&padded_n)
}

fn parse_ordinal(norm: &str) -> Option<usize> {
    match norm {
        "1" | "one" | "first" | "option 1" | "option one" | "number 1" | "number one"
        | "the first" | "the first one" | "first one" => Some(0),
        "2" | "two" | "second" | "option 2" | "option two" | "number 2" | "number two"
        | "the second" | "the second one" | "second one" => Some(1),
        "3" | "three" | "third" | "option 3" | "option three" | "number 3" | "number three"
        | "the third" | "the third one" | "third one" => Some(2),
        "4" | "four" | "fourth" | "option 4" | "option four" | "number 4" | "number four"
        | "the fourth" | "the fourth one" | "fourth one" => Some(3),
        "5" | "five" | "fifth" | "option 5" | "option five" | "number 5" | "number five"
        | "the fifth" | "the fifth one" | "fifth one" => Some(4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ask(session: SessionId) -> tools::AskRequested {
        tools::AskRequested {
            id: tools::AskId(Uuid::new_v4()),
            session,
            questions: vec![tools::Question {
                id: "env".into(),
                question: "Which environment should I deploy to?".into(),
                options: vec![
                    tools::Choice {
                        label: "Staging".into(),
                        description: None,
                    },
                    tools::Choice {
                        label: "Production".into(),
                        description: None,
                    },
                ],
                recommended: Some(0),
                if_yes: None,
                if_no: None,
            }],
        }
    }

    fn sample_approval(session: SessionId) -> tools::ApprovalRequested {
        tools::ApprovalRequested {
            id: tools::ApprovalId(Uuid::new_v4()),
            session,
            tool: "shell".into(),
            args: serde_json::json!({ "command": "git push origin main" }),
            risk: tools::Risk::Mutating,
            human_only: false,
            always_ask: false,
            always_ask_why: None,
            secret_reads: Vec::new(),
            root_session: None,
            deadline_ms: None,
            requested_by: None,
        }
    }

    #[test]
    fn wire_shape_of_open_with_matches_shared_contract() {
        let v = TalkOpenWith::NeedsYou {
            attention: "approval:1234".into(),
        };
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(
            j,
            serde_json::json!({ "kind": "needs_you", "attention": "approval:1234" })
        );
        let back: TalkOpenWith = serde_json::from_value(j).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn resolve_need_matches_exact_id_and_refuses_mismatched_uuid() {
        let session = SessionId::new();
        let ask = sample_ask(session);
        let app = sample_approval(session);

        let r1 = resolve_need(
            &format!("ask:{}", ask.id.0),
            session,
            std::slice::from_ref(&ask),
            std::slice::from_ref(&app),
        );
        assert!(matches!(r1, PendingNeed::Ask { id, .. } if id == ask.id));

        let r2 = resolve_need(
            &format!("approval:{}", app.id.0),
            session,
            std::slice::from_ref(&ask),
            std::slice::from_ref(&app),
        );
        assert!(matches!(r2, PendingNeed::Approval { id, .. } if id == app.id));

        // Raw UUID without prefix also matches.
        let r3 = resolve_need(
            &app.id.0.to_string(),
            session,
            std::slice::from_ref(&ask),
            std::slice::from_ref(&app),
        );
        assert!(matches!(r3, PendingNeed::Approval { id, .. } if id == app.id));

        // Stale/unknown approval UUID must NOT bind to another pending approval.
        let r4 = resolve_need(
            &format!("approval:{}", Uuid::new_v4()),
            session,
            std::slice::from_ref(&ask),
            std::slice::from_ref(&app),
        );
        assert_eq!(r4, PendingNeed::Fallback);
    }

    #[test]
    fn opening_prompt_reads_question_options_and_approval() {
        let session = SessionId::new();
        let ask = sample_ask(session);
        let need_ask = resolve_need(&format!("ask:{}", ask.id.0), session, &[ask], &[]);
        let prompt = opening_prompt(&need_ask);
        assert!(prompt.contains("Which environment should I deploy to?"));
        assert!(prompt.contains("Staging or Production"));

        let app = sample_approval(session);
        let need_app = resolve_need(&format!("approval:{}", app.id.0), session, &[], &[app]);
        let prompt2 = opening_prompt(&need_app);
        assert!(prompt2.contains("shell: git push origin main"));
        assert!(prompt2.contains("Say yes to approve"));
    }

    #[test]
    fn classify_yes_no_is_conservative() {
        assert_eq!(classify_yes_no("Yes."), SpokenIntent::ClearYes);
        assert_eq!(classify_yes_no("yeah, go ahead!"), SpokenIntent::ClearYes);
        assert_eq!(classify_yes_no("approve it"), SpokenIntent::ClearYes);
        assert_eq!(classify_yes_no("No!"), SpokenIntent::ClearNo);
        assert_eq!(classify_yes_no("deny it"), SpokenIntent::ClearNo);
        assert_eq!(classify_yes_no("don't"), SpokenIntent::ClearNo);
        // Hedged / conversational replies must never classify as yes/no.
        assert_eq!(
            classify_yes_no("Yes, wait, what branch is that pushing to?"),
            SpokenIntent::Unclear
        );
        assert_eq!(classify_yes_no("maybe"), SpokenIntent::Unclear);
        assert_eq!(classify_yes_no("not sure"), SpokenIntent::Unclear);
        assert_eq!(
            classify_yes_no("Can you run the tests first?"),
            SpokenIntent::Unclear
        );
    }

    #[test]
    fn approval_requires_repeat_back_confirmation_before_allow() {
        let session = SessionId::new();
        let app = sample_approval(session);
        let mut need = Some(resolve_need(
            &format!("approval:{}", app.id.0),
            session,
            &[],
            std::slice::from_ref(&app),
        ));

        // 1. First "yes" asks for confirmation rather than approving immediately.
        let r1 = route_spoken_answer(&mut need, "[spoken, 1 s] Yes.");
        match r1 {
            SpokenRoute::ConfirmApproval { prompt } => {
                assert!(prompt.contains("approve shell: git push origin main?"));
            }
            other => panic!("expected ConfirmApproval, got {other:?}"),
        }
        assert!(matches!(
            need,
            Some(PendingNeed::Approval {
                awaiting_confirm: true,
                ..
            })
        ));

        // 2. Second clear "yes" resolves with Allow.
        let r2 = route_spoken_answer(&mut need, "[spoken, 1 s] Yes, approve it.");
        assert_eq!(
            r2,
            SpokenRoute::ResolveApproval {
                id: app.id,
                decision: tools::Decision::Allow,
                announcement: "Approved.".into(),
            }
        );
        assert!(need.is_none());
    }

    #[test]
    fn approval_denies_on_clear_no_and_forwards_unclear_without_approving() {
        let session = SessionId::new();
        let app = sample_approval(session);
        let mut need = Some(resolve_need(
            &format!("approval:{}", app.id.0),
            session,
            &[],
            std::slice::from_ref(&app),
        ));

        // Unclear speech forwards as normal message and does NOT approve.
        let r1 = route_spoken_answer(
            &mut need,
            "[spoken, 3 s] Hold on, check the diff before pushing.",
        );
        assert_eq!(r1, SpokenRoute::ForwardAsMessage);
        assert!(matches!(
            need,
            Some(PendingNeed::Approval {
                awaiting_confirm: false,
                ..
            })
        ));

        // Move to awaiting_confirm, then an unclear utterance resets awaiting_confirm & forwards.
        assert!(matches!(
            route_spoken_answer(&mut need, "[spoken, 1 s] Yes."),
            SpokenRoute::ConfirmApproval { .. }
        ));
        assert_eq!(
            route_spoken_answer(&mut need, "[spoken, 2 s] Wait actually explain it first."),
            SpokenRoute::ForwardAsMessage
        );
        assert!(matches!(
            need,
            Some(PendingNeed::Approval {
                awaiting_confirm: false,
                ..
            })
        ));

        // Clear no denies immediately.
        let r_no = route_spoken_answer(&mut need, "[spoken, 1 s] No, cancel.");
        assert_eq!(
            r_no,
            SpokenRoute::ResolveApproval {
                id: app.id,
                decision: tools::Decision::Deny,
                announcement: "Denied.".into(),
            }
        );
        assert!(need.is_none());
    }

    #[test]
    fn ask_routes_choice_ordinal_and_freeform_text() {
        let session = SessionId::new();
        let ask = sample_ask(session);

        let mut need = Some(resolve_need(
            &format!("ask:{}", ask.id.0),
            session,
            std::slice::from_ref(&ask),
            &[],
        ));
        assert_eq!(
            route_spoken_answer(&mut need, "[spoken, 1 s] Staging."),
            SpokenRoute::AnswerAsk {
                id: ask.id,
                answers: vec![tools::Answer::Choice { index: 0 }],
            }
        );

        let mut need2 = Some(resolve_need(
            &format!("ask:{}", ask.id.0),
            session,
            std::slice::from_ref(&ask),
            &[],
        ));
        assert_eq!(
            route_spoken_answer(&mut need2, "[spoken, 1 s] option two"),
            SpokenRoute::AnswerAsk {
                id: ask.id,
                answers: vec![tools::Answer::Choice { index: 1 }],
            }
        );

        let mut need3 = Some(resolve_need(
            &format!("ask:{}", ask.id.0),
            session,
            std::slice::from_ref(&ask),
            &[],
        ));
        assert_eq!(
            route_spoken_answer(&mut need3, "[spoken, 2 s] Wait until tomorrow morning."),
            SpokenRoute::AnswerAsk {
                id: ask.id,
                answers: vec![tools::Answer::Text {
                    text: "Wait until tomorrow morning.".into(),
                }],
            }
        );
    }
}
