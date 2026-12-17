//! Channel replies to a briefing (248 §5.4, written by lane 4): a voice-note transcript
//! or a text like "one allow two later three tell it to use release" split into one
//! numbered clause per item, so the classifier only ever sees one item's answer.
//!
//! Numbers are digits ("1", "#2", "2."), words ("one" … "twenty") and ordinals
//! ("first", "2nd"), optionally after "number" / "item". A number starts a clause at the
//! start of the reply, after punctuation or "and" / "then", or — with no separator at
//! all, as speech arrives — when the clause before it already has words, the number
//! is on the list and unused, and the word before it does not take a number ("use 2
//! threads" stays one clause). "allow all" is refused: answers go one by one.
//!
//! The second half is the channel driver every channel crate shares: [`Briefer`] (the
//! engine behind a trait so channel tests run on a fake), the numbered list, one
//! `briefing::Answer { item: Some(id of n) }` per clause, read-back buttons and the
//! confirmation lines.

use crate::{
    AnswerOutcome, AnswerSource, BriefingAnswer, BriefingId, BriefingListEntry, BriefingStart,
    BriefingState, BriefingStatus, BriefingStep, BriefingUtterance, ItemBriefState, UtteranceKind,
};

/// One numbered answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clause {
    /// The list number (1-based) as said; may be past the list (the caller says so).
    pub n: u32,
    /// The answer, original casing, without the number and separators.
    pub text: String,
}

/// What a channel reply asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// "brief me": start (or resume) a briefing.
    BriefMe,
    /// "undo": revert the last action inside its undo window.
    Undo,
    /// "stop" / "pause": pause the briefing.
    Stop,
    /// One answer per numbered item, in the order said.
    Clauses(Vec<Clause>),
    /// "allow all", "deny everything": refused politely, one by one.
    All,
    /// Nothing numbered.
    Unclear,
}

/// The polite refusal of [`Reply::All`].
pub const ONE_BY_ONE: &str =
    "I take those one by one, so nothing is approved by accident. Reply like \u{201c}1 allow, 2 later\u{201d}.";

/// The hint for [`Reply::Unclear`] and empty clauses.
pub const HINT: &str = "Reply with the numbers, e.g. \u{201c}1 allow, 2 later, 3 tell it to use release\u{201d} \u{2014} text or a voice note.";

const ONES: [&str; 20] = [
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
];

const ORDINALS: [&str; 12] = [
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
    "eleventh", "twelfth",
];

/// Words dropped before a number that starts a clause.
const LEAD: [&str; 6] = ["number", "item", "no", "nr", "the", "num"];

/// Words that join clauses ("one allow and two deny").
const JOIN: [&str; 5] = ["and", "then", "also", "plus", "next"];

/// Filler before the first number ("ok so one allow").
const FILLER: [&str; 12] = [
    "ok", "okay", "so", "um", "uh", "right", "well", "alright", "and", "then", "hmm", "er",
];

/// Words after which a number is part of the answer, not a new clause.
const TAKES_NUMBER: [&str; 28] = [
    "use", "to", "at", "in", "for", "of", "by", "with", "the", "a", "than", "about", "x", "top",
    "last", "first", "only", "limit", "budget", "retry", "wait", "give", "set", "keep", "until",
    "after", "before", "max",
];

/// The cap on a number said at a hard boundary (past the list is reported, not merged).
const MAX_SAID: u32 = 99;

/// Lowercase, ASCII punctuation to spaces, whitespace collapsed.
#[must_use]
pub fn normalise(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `text` is the owner asking for a briefing ("brief me", "/brief", "please brief me").
#[must_use]
pub fn is_brief_me(text: &str) -> bool {
    let n = normalise(text);
    let n = strip_words(&n, &["please", "ok", "okay", "hey", "theuth", "now", "again"]);
    matches!(
        n.as_str(),
        "brief me" | "brief" | "briefing" | "start briefing" | "start the briefing" | "start a briefing"
    )
}

fn strip_words(n: &str, drop: &[&str]) -> String {
    n.split(' ')
        .filter(|w| !drop.contains(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses a reply against a list of `max` items.
#[must_use]
pub fn parse(text: &str, max: u32) -> Reply {
    if is_brief_me(text) {
        return Reply::BriefMe;
    }
    let n = normalise(text);
    match strip_words(&n, &["please", "ok", "okay", "that", "it", "last", "the", "now"]).as_str() {
        "undo" => return Reply::Undo,
        "stop" | "pause" | "stop briefing" | "pause briefing" | "end briefing" => {
            return Reply::Stop;
        }
        _ => {}
    }
    let clauses = split(text, max);
    if !clauses.is_empty() {
        return Reply::Clauses(clauses);
    }
    if n
        .split(' ')
        .any(|w| matches!(w, "all" | "everything" | "both" | "every" | "everyone"))
    {
        return Reply::All;
    }
    Reply::Unclear
}

struct Word<'a> {
    raw: &'a str,
    core: String,
    /// Ends in `,` `;` `.` `!` `?` `:` or `)`.
    stop: bool,
}

fn words(text: &str) -> Vec<Word<'_>> {
    text.split_whitespace()
        .map(|raw| {
            let stop = raw.ends_with([',', ';', '.', '!', '?', ':', ')']);
            let core = raw
                .trim_start_matches(['#', '(', '"', '\u{201c}', '\''])
                .trim_end_matches([',', ';', '.', '!', '?', ':', ')', '"', '\u{201d}', '\''])
                .to_lowercase();
            if core.is_empty() && raw.chars().all(|c| !c.is_alphanumeric()) {
                // A lone "-" or ","; a boundary only.
                return Word {
                    raw: "",
                    core: String::new(),
                    stop: true,
                };
            }
            Word { raw, core, stop }
        })
        .collect()
}

/// "2", "two", "second", "2nd" → 2.
fn number(core: &str) -> Option<u32> {
    if let Ok(n) = core.parse::<u32>() {
        return (n > 0).then_some(n);
    }
    let digits = core
        .strip_suffix("st")
        .or_else(|| core.strip_suffix("nd"))
        .or_else(|| core.strip_suffix("rd"))
        .or_else(|| core.strip_suffix("th"));
    if let Some(n) = digits.and_then(|d| d.parse::<u32>().ok()) {
        return (n > 0).then_some(n);
    }
    let pos = |list: &[&str]| list.iter().position(|w| *w == core);
    pos(&ONES)
        .or_else(|| pos(&ORDINALS))
        .and_then(|i| u32::try_from(i + 1).ok())
}

fn split(text: &str, max: u32) -> Vec<Clause> {
    let ws = words(text);
    let mut out: Vec<(u32, Vec<&str>)> = Vec::new();
    // Before the first word, after punctuation: any number starts a clause.
    let mut hard = true;
    // After "and" / "then": a number on the list starts a clause.
    let mut soft = false;
    let mut preamble_filler = true;
    let mut i = 0;
    while i < ws.len() {
        let w = &ws[i];
        if w.raw.is_empty() {
            hard = true;
            i += 1;
            continue;
        }
        // "number 2", "item two": the lead word goes with the number.
        let (at, lead) = if LEAD.contains(&w.core.as_str())
            && ws.get(i + 1).is_some_and(|nx| number(&nx.core).is_some())
            && !w.stop
        {
            (i + 1, true)
        } else {
            (i, false)
        };
        if let Some(n) = number(&ws[at].core) {
            let used = out.iter().any(|(m, _)| *m == n);
            let on_list = n <= max && !used;
            let body_words = out.last().map_or(0, |(_, b)| {
                b.iter().filter(|x| !JOIN.contains(&x.to_lowercase().as_str())).count()
            });
            let prev = i
                .checked_sub(1)
                .and_then(|p| ws.get(p))
                .map(|p| p.core.as_str());
            let head = if out.is_empty() {
                (hard || preamble_filler || lead) && n <= MAX_SAID
            } else if hard {
                n <= MAX_SAID && (on_list || n > max)
            } else if soft || lead {
                on_list
            } else {
                on_list && body_words > 0 && prev.is_none_or(|p| !TAKES_NUMBER.contains(&p))
            };
            if head {
                if let Some((_, body)) = out.last_mut() {
                    while body
                        .last()
                        .is_some_and(|x| JOIN.contains(&x.to_lowercase().trim_end_matches(',')))
                    {
                        body.pop();
                    }
                }
                out.push((n, Vec::new()));
                // "first one allow".
                let mut next = at + 1;
                if ws.get(next).is_some_and(|nx| nx.core == "one" && !ws[at].stop)
                    && ORDINALS.contains(&ws[at].core.as_str())
                {
                    next += 1;
                }
                hard = ws[next - 1].stop;
                soft = false;
                i = next;
                continue;
            }
        }
        match out.last_mut() {
            Some((_, body)) => body.push(w.raw),
            None => {
                if !FILLER.contains(&w.core.as_str()) {
                    preamble_filler = false;
                }
            }
        }
        soft = JOIN.contains(&w.core.as_str());
        hard = w.stop;
        i += 1;
    }
    out.into_iter()
        .map(|(n, body)| Clause {
            n,
            text: body
                .join(" ")
                .trim_end_matches([',', ';', '.', '!', '?', ':', ' '])
                .trim_start_matches([',', ';', ':', '.', ')', '-', ' '])
                .to_owned(),
        })
        .collect()
}

// -- the channel side: one driver every channel crate shares ----------------------

/// What a channel needs from the briefing engine: the actor in production
/// ([`ActorBriefer`]), a fake in channel tests.
#[async_trait::async_trait]
pub trait Briefer: Send + Sync + 'static {
    /// `briefing::Start`.
    async fn start(&self, s: BriefingStart) -> Result<BriefingStep, String>;
    /// `briefing::Answer`.
    async fn answer(&self, a: BriefingAnswer) -> Result<BriefingStep, String>;
    /// `briefing::Undo`.
    async fn undo(&self, id: BriefingId) -> Result<BriefingStep, String>;
    /// `briefing::Stop`.
    async fn stop(&self, id: BriefingId) -> Result<BriefingState, String>;
}

/// One briefing as a channel holds it: the id and the numbered list it sent.
#[derive(Clone, Debug)]
pub struct ChannelBrief {
    /// The briefing.
    pub id: BriefingId,
    /// The list as sent (n → item).
    pub list: Vec<BriefingListEntry>,
}

impl ChannelBrief {
    /// From the step a `Start` returned.
    #[must_use]
    pub fn new(step: &BriefingStep) -> Self {
        Self {
            id: step.state.id.clone(),
            list: step.list.clone(),
        }
    }

    /// The highest list number.
    #[must_use]
    pub fn max(&self) -> u32 {
        self.list.iter().map(|e| e.n).max().unwrap_or(0)
    }

    /// The entry numbered `n`.
    #[must_use]
    pub fn entry(&self, n: u32) -> Option<&BriefingListEntry> {
        self.list.iter().find(|e| e.n == n)
    }
}

fn spoken(u: &BriefingUtterance) -> String {
    u.sentences
        .iter()
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The overview's sentences, in order (the voice note; a channel drops the tail to fit
/// 30 s). Everything in `say` when there is no `Overview` utterance.
#[must_use]
pub fn overview_sentences(step: &BriefingStep) -> Vec<String> {
    let overview: Vec<&BriefingUtterance> = step
        .say
        .iter()
        .filter(|u| u.kind == UtteranceKind::Overview)
        .collect();
    let pick: Vec<&BriefingUtterance> = if overview.is_empty() {
        step.say.iter().collect()
    } else {
        overview
    };
    pick.iter()
        .flat_map(|u| u.sentences.iter())
        .map(|s| s.text.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect()
}

fn needs_screen(step: &BriefingStep, item: &str) -> bool {
    step.state
        .items
        .iter()
        .any(|i| i.item == item && i.state == ItemBriefState::NeedsScreen)
}

/// The numbered list next to the voice note: "1. Build fixer — delete target (allow /
/// deny)", never-by-voice items as "needs your screen", then how to answer.
#[must_use]
pub fn list_text(step: &BriefingStep) -> String {
    if step.list.is_empty() {
        return "Nothing is waiting on you.".to_owned();
    }
    let mut out: Vec<String> = step
        .list
        .iter()
        .map(|e| {
            if needs_screen(step, &e.item) {
                format!("{}. {} \u{2014} needs your screen", e.n, e.line)
            } else if e.labels.is_empty() {
                format!("{}. {}", e.n, e.line)
            } else {
                format!("{}. {} ({})", e.n, e.line, e.labels.join(" / "))
            }
        })
        .collect();
    out.push(String::new());
    out.push(HINT.to_owned());
    out.join("\n")
}

/// The result of one clause.
#[derive(Clone, Debug, PartialEq)]
pub struct ClauseResult {
    /// The list number.
    pub n: u32,
    /// The item, when `n` is on the list.
    pub item: Option<String>,
    /// What the engine did; `None` when nothing was asked of it.
    pub outcome: Option<AnswerOutcome>,
    /// One short line for the confirmation ("Allowed.", "Delete the target — allow, right?").
    pub line: String,
}

impl ClauseResult {
    /// Waiting for an explicit yes / no (a channel shows buttons).
    #[must_use]
    pub fn read_back(&self) -> bool {
        matches!(self.outcome, Some(AnswerOutcome::ReadBack))
    }

    /// The undo deadline of an action that can still be undone.
    #[must_use]
    pub fn undo_until_ms(&self) -> Option<u64> {
        match &self.outcome {
            Some(AnswerOutcome::Acted { undo_until_ms, .. }) if *undo_until_ms > 0 => {
                Some(*undo_until_ms)
            }
            _ => None,
        }
    }
}

/// The newest utterance of `kind` in `say`, spoken.
fn said(step: &BriefingStep, kind: UtteranceKind) -> Option<String> {
    step.say
        .iter()
        .rev()
        .find(|u| u.kind == kind)
        .map(spoken)
        .filter(|t| !t.is_empty())
}

/// The short line for `outcome`, from the engine's own words where it said any.
#[must_use]
pub fn outcome_line(step: &BriefingStep, outcome: &AnswerOutcome) -> String {
    let confirm = || said(step, UtteranceKind::Confirm);
    match outcome {
        AnswerOutcome::Acted { action, .. } => confirm().unwrap_or_else(|| format!("Done: {action}.")),
        AnswerOutcome::ReadBack => {
            said(step, UtteranceKind::ReadBack).unwrap_or_else(|| "Are you sure?".to_owned())
        }
        AnswerOutcome::Forwarded { .. } => confirm().unwrap_or_else(|| "Sent to the agent.".to_owned()),
        AnswerOutcome::Moved => confirm().unwrap_or_else(|| "Moved on.".to_owned()),
        AnswerOutcome::Undone { .. } => confirm().unwrap_or_else(|| "Undone.".to_owned()),
        AnswerOutcome::Paused => "Paused.".to_owned(),
        AnswerOutcome::Ignored { reason } => format!("Not taken ({reason})."),
        AnswerOutcome::NeedsScreen { .. } => "Needs your screen.".to_owned(),
        AnswerOutcome::Failed { error } => format!("Failed: {error}"),
    }
}

/// What the engine made of the answer just sent: the newest `heard` row.
fn last_outcome(step: &BriefingStep) -> AnswerOutcome {
    step.state.heard.last().map_or_else(
        || AnswerOutcome::Failed {
            error: "the briefing did not record the answer".to_owned(),
        },
        |h| h.outcome.clone(),
    )
}

/// Answers `clauses` in order, one `briefing::Answer { item: Some(id of n) }` each. The
/// last step returned is handed back (`None` when nothing reached the engine).
pub async fn answer_clauses(
    b: &dyn Briefer,
    brief: &ChannelBrief,
    clauses: &[Clause],
    source: AnswerSource,
) -> (Vec<ClauseResult>, Option<BriefingStep>) {
    let mut out = Vec::with_capacity(clauses.len());
    let mut last = None;
    for c in clauses {
        let Some(entry) = brief.entry(c.n) else {
            out.push(ClauseResult {
                n: c.n,
                item: None,
                outcome: None,
                line: format!("There is no {} \u{2014} the list stops at {}.", c.n, brief.max()),
            });
            continue;
        };
        if c.text.trim().is_empty() {
            let what = if entry.labels.is_empty() {
                String::new()
            } else {
                format!(" \u{2014} {}?", entry.labels.join(" or "))
            };
            out.push(ClauseResult {
                n: c.n,
                item: Some(entry.item.clone()),
                outcome: None,
                line: format!("What about {}{what}", c.n),
            });
            continue;
        }
        let r = b
            .answer(BriefingAnswer {
                briefing: brief.id.clone(),
                transcript: c.text.clone(),
                source: source.clone(),
                item: Some(entry.item.clone()),
                label: None,
            })
            .await;
        out.push(result(c.n, &entry.item, r, &mut last));
    }
    (out, last)
}

fn result(
    n: u32,
    item: &str,
    r: Result<BriefingStep, String>,
    last: &mut Option<BriefingStep>,
) -> ClauseResult {
    match r {
        Ok(step) => {
            let outcome = last_outcome(&step);
            let line = outcome_line(&step, &outcome);
            *last = Some(step);
            ClauseResult {
                n,
                item: Some(item.to_owned()),
                outcome: Some(outcome),
                line,
            }
        }
        Err(error) => ClauseResult {
            n,
            item: Some(item.to_owned()),
            line: format!("Failed: {error}"),
            outcome: Some(AnswerOutcome::Failed { error }),
        },
    }
}

/// A read-back button: `yes` / `no` for item `n`, `AnswerSource::Button` (skips the classifier).
pub async fn press(
    b: &dyn Briefer,
    brief: &ChannelBrief,
    n: u32,
    yes: bool,
) -> (ClauseResult, Option<BriefingStep>) {
    let label = if yes { "yes" } else { "no" };
    let Some(entry) = brief.entry(n) else {
        return (
            ClauseResult {
                n,
                item: None,
                outcome: None,
                line: format!("There is no {n} on this list."),
            },
            None,
        );
    };
    let r = b
        .answer(BriefingAnswer {
            briefing: brief.id.clone(),
            transcript: label.to_owned(),
            source: AnswerSource::Button,
            item: Some(entry.item.clone()),
            label: Some(label.to_owned()),
        })
        .await;
    let mut last = None;
    (result(n, &entry.item, r, &mut last), last)
}

/// The confirmation text: one line per clause, "1 \u{2014} Allowed.".
#[must_use]
pub fn confirm_text(results: &[ClauseResult]) -> String {
    results
        .iter()
        .map(|r| format!("{} \u{2014} {}", r.n, r.line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The confirmation said back on a voice reply: "1: Allowed. 2: Later." Read-backs are
/// left to the buttons.
#[must_use]
pub fn confirm_spoken(results: &[ClauseResult]) -> String {
    results
        .iter()
        .filter(|r| !r.read_back())
        .map(|r| format!("{}: {}", r.n, r.line))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The recap when `step` ended the briefing.
#[must_use]
pub fn recap(step: &BriefingStep) -> Option<String> {
    (step.state.status == BriefingStatus::Done).then(|| {
        step.state
            .recap
            .as_ref()
            .map(|r| r.text.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "That's everything.".to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(n: u32, text: &str) -> Clause {
        Clause {
            n,
            text: text.to_owned(),
        }
    }

    fn clauses(text: &str, max: u32) -> Vec<Clause> {
        match parse(text, max) {
            Reply::Clauses(c) => c,
            other => panic!("{text:?} → {other:?}"),
        }
    }

    #[test]
    fn spoken_numbers_split_without_separators() {
        assert_eq!(
            clauses("one allow two deny", 3),
            vec![c(1, "allow"), c(2, "deny")]
        );
        assert_eq!(
            clauses("One allow two later", 2),
            vec![c(1, "allow"), c(2, "later")]
        );
    }

    #[test]
    fn digits_and_commas() {
        assert_eq!(
            clauses("1 allow, 2 later today", 2),
            vec![c(1, "allow"), c(2, "later today")]
        );
        assert_eq!(
            clauses("#1 deny; #3: skip", 3),
            vec![c(1, "deny"), c(3, "skip")]
        );
        assert_eq!(
            clauses("1. allow 2) later", 2),
            vec![c(1, "allow"), c(2, "later")]
        );
    }

    #[test]
    fn a_note_keeps_its_words_and_numbers() {
        assert_eq!(
            clauses("three tell it to use the release profile", 3),
            vec![c(3, "tell it to use the release profile")]
        );
        assert_eq!(
            clauses("one allow two tell it to use 2 threads three later", 3),
            vec![
                c(1, "allow"),
                c(2, "tell it to use 2 threads"),
                c(3, "later")
            ]
        );
        // The design's example, verbatim.
        assert_eq!(
            clauses("one allow, two deny, three tell it to use release", 3),
            vec![c(1, "allow"), c(2, "deny"), c(3, "tell it to use release")]
        );
    }

    #[test]
    fn and_then_ordinals_and_lead_words() {
        assert_eq!(
            clauses("ok so first one allow and second deny", 2),
            vec![c(1, "allow"), c(2, "deny")]
        );
        assert_eq!(
            clauses("number two later then number one allow", 2),
            vec![c(2, "later"), c(1, "allow")]
        );
        assert_eq!(
            clauses("1 allow and rerun the tests", 2),
            vec![c(1, "allow and rerun the tests")]
        );
    }

    #[test]
    fn numbers_past_the_list_are_reported_at_a_boundary_and_merged_inside() {
        assert_eq!(
            clauses("1 allow, 7 deny", 2),
            vec![c(1, "allow"), c(7, "deny")]
        );
        assert_eq!(
            clauses("one retry five times", 2),
            vec![c(1, "retry five times")]
        );
        assert_eq!(clauses("two", 2), vec![c(2, "")]);
    }

    #[test]
    fn all_is_refused() {
        assert_eq!(parse("allow all", 3), Reply::All);
        assert_eq!(parse("Deny everything.", 3), Reply::All);
        assert_eq!(parse("approve both", 2), Reply::All);
    }

    #[test]
    fn controls_and_brief_me() {
        assert_eq!(parse("Brief me", 0), Reply::BriefMe);
        assert_eq!(parse("brief me, please.", 0), Reply::BriefMe);
        assert_eq!(parse("/brief", 0), Reply::BriefMe);
        assert!(!is_brief_me("brief me on the vault redesign"));
        assert_eq!(parse("undo", 2), Reply::Undo);
        assert_eq!(parse("Undo that!", 2), Reply::Undo);
        assert_eq!(parse("stop", 2), Reply::Stop);
        assert_eq!(parse("pause briefing", 2), Reply::Stop);
    }

    #[test]
    fn garbage_is_unclear() {
        assert_eq!(parse("", 3), Reply::Unclear);
        assert_eq!(parse("what is the weather like", 3), Reply::Unclear);
        assert_eq!(parse("tell it to use 2 threads", 3), Reply::Unclear);
        assert_eq!(parse("🤷 ???", 3), Reply::Unclear);
        assert_eq!(parse("asdf qwer", 3), Reply::Unclear);
    }
}
