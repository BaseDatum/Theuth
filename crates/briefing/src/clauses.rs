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
pub const ONE_BY_ONE: &str = "I take those one by one, so nothing is approved by accident. Reply like \u{201c}1 allow, 2 later\u{201d}.";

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
    let n = strip_words(
        &n,
        &["please", "ok", "okay", "hey", "theuth", "now", "again"],
    );
    matches!(
        n.as_str(),
        "brief me"
            | "brief"
            | "briefing"
            | "start briefing"
            | "start the briefing"
            | "start a briefing"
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
    match strip_words(
        &n,
        &["please", "ok", "okay", "that", "it", "last", "the", "now"],
    )
    .as_str()
    {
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
    if n.split(' ')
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
                b.iter()
                    .filter(|x| !JOIN.contains(&x.to_lowercase().as_str()))
                    .count()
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
                if ws
                    .get(next)
                    .is_some_and(|nx| nx.core == "one" && !ws[at].stop)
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

/// The [`crate::BRIEFING_ACTOR`] actor; `Err` when it is not running.
pub struct ActorBriefer;

impl ActorBriefer {
    fn actor() -> Result<kameo::actor::ActorRef<crate::Briefing>, String> {
        kameo::actor::ActorRef::<crate::Briefing>::lookup(crate::BRIEFING_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "the briefing engine is not running".to_owned())
    }
}

#[async_trait::async_trait]
impl Briefer for ActorBriefer {
    async fn start(&self, s: BriefingStart) -> Result<BriefingStep, String> {
        Self::actor()?
            .ask(crate::Start(s))
            .await
            .map_err(|e| e.to_string())
    }
    async fn answer(&self, a: BriefingAnswer) -> Result<BriefingStep, String> {
        Self::actor()?
            .ask(crate::Answer(a))
            .await
            .map_err(|e| e.to_string())
    }
    async fn undo(&self, id: BriefingId) -> Result<BriefingStep, String> {
        Self::actor()?
            .ask(crate::Undo { id })
            .await
            .map_err(|e| e.to_string())
    }
    async fn stop(&self, id: BriefingId) -> Result<BriefingState, String> {
        Self::actor()?
            .ask(crate::Stop { id })
            .await
            .map_err(|e| e.to_string())
    }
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
        AnswerOutcome::Acted { action, .. } => {
            confirm().unwrap_or_else(|| format!("Done: {action}."))
        }
        AnswerOutcome::ReadBack => {
            said(step, UtteranceKind::ReadBack).unwrap_or_else(|| "Are you sure?".to_owned())
        }
        AnswerOutcome::Forwarded { .. } => {
            confirm().unwrap_or_else(|| "Sent to the agent.".to_owned())
        }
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
                line: format!(
                    "There is no {} \u{2014} the list stops at {}.",
                    c.n,
                    brief.max()
                ),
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
                source,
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

/// A scripted engine for channel tests: a fixed list, keyword answers, read-back for
/// the items marked so, and a log of what it "performed" on the attention items.
pub mod fake {
    use std::sync::Mutex;

    use roster::attention::AttentionLane;

    use super::Briefer;
    use crate::{
        AnswerOutcome, BriefingAnswer, BriefingHeard, BriefingId, BriefingItem, BriefingListEntry,
        BriefingRecap, BriefingSentence, BriefingStart, BriefingState, BriefingStatus,
        BriefingStep, BriefingUtterance, ItemBriefState, UtteranceKind,
    };

    /// One attention item on the fake's list.
    #[derive(Clone, Debug)]
    pub struct FakeItem {
        /// `AttentionItem.id`.
        pub id: String,
        /// The list line.
        pub line: String,
        /// Its answer labels.
        pub labels: Vec<String>,
        /// `allow` / `deny` are read back first (destructive).
        pub read_back: bool,
        /// Never by voice.
        pub needs_screen: bool,
    }

    impl FakeItem {
        /// An approval.
        #[must_use]
        pub fn approval(id: &str, line: &str) -> Self {
            Self {
                id: id.to_owned(),
                line: line.to_owned(),
                labels: vec!["allow".into(), "deny".into()],
                read_back: false,
                needs_screen: false,
            }
        }
    }

    struct Inner {
        id: BriefingId,
        status: BriefingStatus,
        states: Vec<ItemBriefState>,
        actions: Vec<Option<String>>,
        pending: Vec<Option<String>>,
        heard: Vec<BriefingHeard>,
        said: Vec<BriefingUtterance>,
        last_acted: Option<usize>,
        performed: Vec<(String, String)>,
        log: Vec<String>,
    }

    /// The fake engine.
    pub struct FakeBriefer {
        items: Vec<FakeItem>,
        inner: Mutex<Inner>,
    }

    fn utterance(
        seq: u32,
        kind: UtteranceKind,
        item: Option<&str>,
        text: &str,
    ) -> BriefingUtterance {
        BriefingUtterance {
            seq,
            kind,
            item: item.map(str::to_owned),
            sentences: text
                .split_inclusive(['.', '?'])
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| BriefingSentence {
                    text: t.to_owned(),
                    refs: item
                        .map(|i| vec![format!("{i}.ask_line")])
                        .unwrap_or_default(),
                    item: item.map(str::to_owned),
                })
                .collect(),
            earcon: None,
            expects_answer: kind == UtteranceKind::ReadBack,
            labels: Vec::new(),
            words: u32::try_from(text.split_whitespace().count()).unwrap_or(u32::MAX),
            polished: false,
        }
    }

    impl FakeBriefer {
        /// A fake over `items`.
        #[must_use]
        pub fn new(items: Vec<FakeItem>) -> Self {
            let n = items.len();
            let states = items
                .iter()
                .map(|i| {
                    if i.needs_screen {
                        ItemBriefState::NeedsScreen
                    } else {
                        ItemBriefState::Pending
                    }
                })
                .collect();
            Self {
                items,
                inner: Mutex::new(Inner {
                    id: BriefingId("brf_fake".into()),
                    status: BriefingStatus::Running,
                    states,
                    actions: vec![None; n],
                    pending: vec![None; n],
                    heard: Vec::new(),
                    said: Vec::new(),
                    last_acted: None,
                    performed: Vec::new(),
                    log: Vec::new(),
                }),
            }
        }

        /// The channel tests' list: a plain approval, an ask, a destructive approval
        /// (read back) and a secret (needs the screen).
        #[must_use]
        pub fn demo() -> Self {
            let mut risky = FakeItem::approval(
                "approval:3",
                "Build fixer \u{2014} delete the target folder",
            );
            risky.read_back = true;
            let mut secret = FakeItem::approval("secret:4", "Channel setup \u{2014} a secret");
            secret.needs_screen = true;
            secret.labels.clear();
            Self::new(vec![
                FakeItem::approval("approval:1", "Build fixer \u{2014} run cargo clean"),
                FakeItem {
                    labels: vec!["release".into(), "debug".into(), "later".into()],
                    ..FakeItem::approval("ask:2", "Migration writer \u{2014} which profile?")
                },
                risky,
                secret,
            ])
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
            self.inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// `(item, action)` in the order the fake performed them.
        #[must_use]
        pub fn performed(&self) -> Vec<(String, String)> {
            self.lock().performed.clone()
        }

        /// Every call, one line each.
        #[must_use]
        pub fn log(&self) -> Vec<String> {
            self.lock().log.clone()
        }

        fn step(&self, s: &mut Inner, say: Vec<BriefingUtterance>, list: bool) -> BriefingStep {
            let open = s.states.iter().any(|st| *st == ItemBriefState::Pending)
                || s.pending.iter().any(Option::is_some);
            if !open && s.status == BriefingStatus::Running {
                s.status = BriefingStatus::Done;
            }
            s.said.extend(say.iter().cloned());
            let count = |st: ItemBriefState| {
                u32::try_from(s.states.iter().filter(|x| **x == st).count()).unwrap_or(0)
            };
            let recap = (s.status == BriefingStatus::Done).then(|| {
                let (acted, later, ns) = (
                    count(ItemBriefState::Acted),
                    count(ItemBriefState::Later),
                    count(ItemBriefState::NeedsScreen),
                );
                BriefingRecap {
                    acted,
                    forwarded: count(ItemBriefState::Forwarded),
                    later,
                    skipped: count(ItemBriefState::Skipped),
                    needs_screen: ns,
                    answered_elsewhere: 0,
                    failed: 0,
                    text: format!("{acted} done, {later} for later. {ns} needs your screen."),
                }
            });
            BriefingStep {
                state: BriefingState {
                    id: s.id.clone(),
                    surface: crate::BriefingSurface::Test,
                    status: s.status,
                    started_ms: 0,
                    cursor: 0,
                    items: self
                        .items
                        .iter()
                        .zip(&s.states)
                        .zip(&s.actions)
                        .map(|((i, st), a)| BriefingItem {
                            item: i.id.clone(),
                            lane: AttentionLane::Stopped,
                            state: *st,
                            action: a.clone(),
                        })
                        .collect(),
                    said: s.said.clone(),
                    heard: s.heard.clone(),
                    undo_until_ms: None,
                    recap,
                    push_to_talk: false,
                },
                say,
                list: if list {
                    self.items
                        .iter()
                        .enumerate()
                        .map(|(n, i)| BriefingListEntry {
                            n: u32::try_from(n + 1).unwrap_or(u32::MAX),
                            item: i.id.clone(),
                            line: i.line.clone(),
                            labels: i.labels.clone(),
                        })
                        .collect()
                } else {
                    Vec::new()
                },
            }
        }
    }

    fn seq(s: &Inner) -> u32 {
        u32::try_from(s.said.len()).unwrap_or(u32::MAX)
    }

    #[async_trait::async_trait]
    impl Briefer for FakeBriefer {
        async fn start(&self, st: BriefingStart) -> Result<BriefingStep, String> {
            let mut s = self.lock();
            s.log.push(format!("start surface={:?}", st.surface));
            s.status = BriefingStatus::Running;
            let n = self.items.len();
            let text = format!(
                "{n} things need you. {} Start with the first?",
                self.items
                    .iter()
                    .map(|i| format!("{}.", i.line))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let say = vec![utterance(seq(&s), UtteranceKind::Overview, None, &text)];
            Ok(self.step(&mut s, say, true))
        }

        async fn answer(&self, a: BriefingAnswer) -> Result<BriefingStep, String> {
            let mut s = self.lock();
            s.log.push(format!(
                "answer item={} source={:?} label={:?} transcript={:?}",
                a.item.as_deref().unwrap_or("-"),
                a.source,
                a.label,
                a.transcript
            ));
            let Some(idx) = a
                .item
                .as_deref()
                .and_then(|id| self.items.iter().position(|i| i.id == id))
            else {
                return Err("no such item".into());
            };
            let item = &self.items[idx];
            let said = a
                .label
                .clone()
                .unwrap_or_else(|| a.transcript.to_lowercase());
            let word = |w: &str| {
                said.split_whitespace()
                    .any(|x| x.trim_matches(|c: char| !c.is_alphanumeric()) == w)
            };
            let (outcome, confirm) = if item.needs_screen {
                (
                    AnswerOutcome::NeedsScreen {
                        reason: "secret".into(),
                    },
                    None,
                )
            } else if let Some(action) = s.pending[idx].take() {
                if word("yes") {
                    s.states[idx] = ItemBriefState::Acted;
                    s.actions[idx] = Some(action.clone());
                    s.performed.push((item.id.clone(), action.clone()));
                    s.last_acted = Some(idx);
                    let said = if action == "deny" {
                        "Denied."
                    } else {
                        "Allowed."
                    };
                    (
                        AnswerOutcome::Acted {
                            action,
                            undo_until_ms: 0,
                        },
                        Some(said),
                    )
                } else {
                    (AnswerOutcome::Moved, Some("Left as is."))
                }
            } else if word("allow") || word("approve") || word("deny") {
                let action = if word("deny") { "deny" } else { "allow" };
                if item.read_back {
                    s.pending[idx] = Some(action.to_owned());
                    (AnswerOutcome::ReadBack, None)
                } else {
                    s.states[idx] = ItemBriefState::Acted;
                    s.actions[idx] = Some(action.to_owned());
                    s.performed.push((item.id.clone(), action.to_owned()));
                    s.last_acted = Some(idx);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
                    (
                        AnswerOutcome::Acted {
                            action: action.to_owned(),
                            undo_until_ms: now + 5_000,
                        },
                        Some(if action == "deny" {
                            "Denied."
                        } else {
                            "Allowed."
                        }),
                    )
                }
            } else if word("later") {
                s.states[idx] = ItemBriefState::Later;
                s.performed.push((item.id.clone(), "later".into()));
                (AnswerOutcome::Moved, Some("Later."))
            } else {
                s.states[idx] = ItemBriefState::Forwarded;
                s.performed
                    .push((item.id.clone(), format!("forward: {}", a.transcript)));
                (
                    AnswerOutcome::Forwarded {
                        session: "ses_fake".into(),
                    },
                    Some("Sent to the agent."),
                )
            };
            let after_seq = seq(&s).saturating_sub(1);
            s.heard.push(BriefingHeard {
                after_seq,
                transcript: a.transcript.clone(),
                answer: None,
                outcome: outcome.clone(),
                at_ms: 0,
            });
            let say = match (&outcome, confirm) {
                (AnswerOutcome::ReadBack, _) => vec![utterance(
                    seq(&s),
                    UtteranceKind::ReadBack,
                    Some(&item.id),
                    &format!("{} \u{2014} allow, right?", item.line),
                )],
                (_, Some(c)) => vec![utterance(
                    seq(&s),
                    UtteranceKind::Confirm,
                    Some(&item.id),
                    c,
                )],
                (_, None) => Vec::new(),
            };
            Ok(self.step(&mut s, say, false))
        }

        async fn undo(&self, id: BriefingId) -> Result<BriefingStep, String> {
            let mut s = self.lock();
            s.log.push(format!("undo {}", id.0));
            let Some(idx) = s.last_acted.take() else {
                return Err("nothing to undo".into());
            };
            let action = s.actions[idx].take().unwrap_or_default();
            s.states[idx] = ItemBriefState::Pending;
            s.performed
                .push((self.items[idx].id.clone(), format!("undo {action}")));
            s.status = BriefingStatus::Running;
            let after_seq = seq(&s).saturating_sub(1);
            s.heard.push(BriefingHeard {
                after_seq,
                transcript: "undo".into(),
                answer: None,
                outcome: AnswerOutcome::Undone { action },
                at_ms: 0,
            });
            let say = vec![utterance(seq(&s), UtteranceKind::Confirm, None, "Undone.")];
            Ok(self.step(&mut s, say, false))
        }

        async fn stop(&self, id: BriefingId) -> Result<BriefingState, String> {
            let mut s = self.lock();
            s.log.push(format!("stop {}", id.0));
            s.status = BriefingStatus::Paused;
            Ok(self.step(&mut s, Vec::new(), false).state)
        }
    }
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
    fn fake() -> (fake::FakeBriefer, BriefingStep) {
        let mut secret = fake::FakeItem::approval("secret:1", "Channel setup needs a secret");
        secret.needs_screen = true;
        secret.labels.clear();
        let b = fake::FakeBriefer::new(vec![
            fake::FakeItem::approval("approval:1", "Build fixer \u{2014} delete target"),
            fake::FakeItem::approval("approval:2", "Release captain \u{2014} push the tag"),
            secret,
        ]);
        let step = block(b.start(BriefingStart {
            surface: crate::BriefingSurface::Test,
            resume: true,
            skip_overview: None,
            aec: None,
            talk: None,
        }))
        .unwrap();
        (b, step)
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn the_list_numbers_items_and_marks_the_screen_only_ones() {
        let (_, step) = fake();
        let text = list_text(&step);
        assert!(text.starts_with(
            "1. Build fixer \u{2014} delete target (allow / deny)\n2. Release captain \u{2014} push the tag (allow / deny)\n3. Channel setup needs a secret \u{2014} needs your screen\n"
        ), "{text}");
        assert!(text.ends_with(HINT));
        assert_eq!(overview_sentences(&step)[0], "3 things need you.");
    }

    #[test]
    fn each_clause_answers_its_own_item() {
        let (b, step) = fake();
        let brief = ChannelBrief::new(&step);
        // An off-list number opens a clause only after punctuation ("use 2 threads" stays text).
        let Reply::Clauses(c) = parse("one allow, two later, five deny, three", brief.max()) else {
            panic!()
        };
        let (results, last) = block(answer_clauses(&b, &brief, &c, AnswerSource::Voice));
        assert_eq!(
            b.performed(),
            vec![
                ("approval:1".to_owned(), "allow".to_owned()),
                ("approval:2".to_owned(), "later".to_owned())
            ]
        );
        assert_eq!(
            confirm_text(&results),
            "1 \u{2014} Allowed.\n2 \u{2014} Later.\n5 \u{2014} There is no 5 \u{2014} the list stops at 3.\n3 \u{2014} What about 3"
        );
        assert!(results[0].undo_until_ms().is_some());
        assert_eq!(confirm_spoken(&results[..2]), "1: Allowed. 2: Later.");
        assert_eq!(
            recap(&last.unwrap()),
            Some("1 done, 1 for later. 1 needs your screen.".into())
        );
    }

    #[test]
    fn a_read_back_waits_for_the_button() {
        let mut risky = fake::FakeItem::approval("approval:9", "Delete the target folder");
        risky.read_back = true;
        let b = fake::FakeBriefer::new(vec![risky]);
        let step = block(b.start(BriefingStart {
            surface: crate::BriefingSurface::Telegram,
            resume: true,
            skip_overview: None,
            aec: None,
            talk: None,
        }))
        .unwrap();
        let brief = ChannelBrief::new(&step);
        let (r, _) = block(answer_clauses(
            &b,
            &brief,
            &[Clause {
                n: 1,
                text: "allow".into(),
            }],
            AnswerSource::Text,
        ));
        assert!(r[0].read_back());
        assert_eq!(r[0].line, "Delete the target folder \u{2014} allow, right?");
        assert!(b.performed().is_empty());
        let (yes, last) = block(press(&b, &brief, 1, true));
        assert_eq!(yes.line, "Allowed.");
        assert_eq!(
            b.performed(),
            vec![("approval:9".to_owned(), "allow".to_owned())]
        );
        assert!(recap(&last.unwrap()).is_some());
        assert!(
            b.log()
                .iter()
                .any(|l| l.contains("source=Button label=Some(\"yes\")"))
        );
    }
}
