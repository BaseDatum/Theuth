//! The script (design 248 §5.5): deterministic templates per kind from item fields only, word
//! budgets, redaction, and the validator every polish output must pass.

use crate::wire::{BriefingSentence, Earcon, UtteranceKind};
use roster::attention::{AttentionItem, AttentionKind, AttentionLane};
use std::collections::BTreeSet;

/// A sentence before it gets its seq: text (redacted) and the fields it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// What is said.
    pub text: String,
    /// `"<item_id>.<field>"`.
    pub refs: Vec<String>,
    /// The item.
    pub item: Option<String>,
}

impl Line {
    fn new(item: Option<&str>, text: impl AsRef<str>, refs: &[&str]) -> Self {
        let refs = refs
            .iter()
            .map(|f| match item {
                Some(id) => format!("{id}.{f}"),
                None => (*f).to_owned(),
            })
            .collect();
        Self {
            text: speakable(text.as_ref()),
            refs,
            item: item.map(str::to_owned),
        }
    }

    /// As a wire sentence.
    #[must_use]
    pub fn sentence(&self) -> BriefingSentence {
        BriefingSentence {
            text: self.text.clone(),
            refs: self.refs.clone(),
            item: self.item.clone(),
        }
    }
}

/// An utterance before it gets its seq.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// What it is.
    pub kind: UtteranceKind,
    /// The item.
    pub item: Option<String>,
    /// Its sentences.
    pub lines: Vec<Line>,
    /// Its tone.
    pub earcon: Option<Earcon>,
    /// Listen after it.
    pub expects_answer: bool,
    /// Answer chips.
    pub labels: Vec<String>,
}

impl Draft {
    fn new(kind: UtteranceKind, item: Option<&str>, lines: Vec<Line>) -> Self {
        Self {
            kind,
            item: item.map(str::to_owned),
            lines,
            earcon: None,
            expects_answer: false,
            labels: Vec::new(),
        }
    }

    /// Words over all lines.
    #[must_use]
    pub fn words(&self) -> u32 {
        self.lines.iter().map(|l| words(&l.text)).sum()
    }

    /// All lines joined.
    #[must_use]
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Whitespace-separated words.
#[must_use]
pub fn words(text: &str) -> u32 {
    u32::try_from(text.split_whitespace().count()).unwrap_or(u32::MAX)
}

/// Lowercase alphanumeric tokens (apostrophes dropped), for matching and the echo guard.
#[must_use]
pub fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace(['\'', '\u{2019}'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Secret-redacted, paths cut to their last two segments, long command lines described,
/// markdown code marks dropped (§5.5 "Redaction").
#[must_use]
pub fn speakable(text: &str) -> String {
    let redacted = tools::secrets::redact(text);
    let described = describe_code(&redacted);
    let out: Vec<String> = described.split_whitespace().map(short_path).collect();
    out.join(" ")
}

/// `` `cmd with many args` `` → "a cmd command" when longer than six tokens; else the span bare.
fn describe_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            out.push_str(after);
            return out;
        };
        out.push_str(&describe_command(&after[..end]));
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    // "Wants to run shell: cargo build --release -p x --features y" (the approval ask line).
    if let Some((head, cmd)) = out.split_once(": ")
        && head.to_lowercase().contains("run ")
    {
        return format!("{head}: {}", describe_command(cmd));
    }
    out
}

fn describe_command(cmd: &str) -> String {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    match parts.first() {
        Some(first) if parts.len() > 6 => {
            let name = first.rsplit('/').next().unwrap_or(first);
            format!("a {name} command")
        }
        _ => cmd.to_owned(),
    }
}

/// `/a/b/c/d.rs` → `c/d.rs`; anything without three path segments is kept.
fn short_path(word: &str) -> String {
    let trimmed = word.trim_end_matches(['.', ',', ';', ':', '?', '!', ')']);
    let tail = &word[trimmed.len()..];
    let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if trimmed.contains('/') && segs.len() >= 3 && !trimmed.contains("://") {
        format!("{}/{}{tail}", segs[segs.len() - 2], segs[segs.len() - 1])
    } else {
        word.to_owned()
    }
}

fn number(n: usize) -> String {
    const W: [&str; 13] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    W.get(n).map_or_else(|| n.to_string(), |w| (*w).to_owned())
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// `a`, `a or b`, `a, b or c`.
fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

fn end_sentence(s: &str) -> String {
    let t = s.trim();
    if t.ends_with(['.', '?', '!']) {
        t.to_owned()
    } else {
        format!("{t}.")
    }
}

/// First `n` words of `s`, with "…" dropped (spoken).
fn clip_words(s: &str, n: usize) -> String {
    let w: Vec<&str> = s.split_whitespace().collect();
    if w.len() <= n {
        s.trim().trim_end_matches(['.', '…']).to_owned()
    } else {
        w[..n]
            .join(" ")
            .trim_end_matches([',', ';', ':'])
            .to_owned()
    }
}

/// The asker's role (or the agent, or "An agent") and the field it came from.
pub fn who(i: &AttentionItem) -> (String, &'static str) {
    if let Some(r) = i
        .asker
        .as_ref()
        .map(|a| a.role.trim())
        .filter(|r| !r.is_empty())
    {
        return (r.to_owned(), "asker.role");
    }
    if let Some(a) = i.agent.as_deref().filter(|a| !a.is_empty()) {
        return (a.to_owned(), "agent");
    }
    ("An agent".to_owned(), "kind")
}

fn ask(i: &AttentionItem) -> (String, &'static str) {
    match i.ask_line.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(a) => (a.trim().to_owned(), "ask_line"),
        None => (i.title.trim().to_owned(), "title"),
    }
}

/// Effective lane: `None` (an older engine) counts as when-you-can.
#[must_use]
pub fn lane(i: &AttentionItem) -> AttentionLane {
    i.lane.unwrap_or(AttentionLane::WhenYouCan)
}

/// Kinds that are never answered by voice (§5.3): the reason, else `None`.
#[must_use]
pub fn never_by_voice(i: &AttentionItem) -> Option<&'static str> {
    match i.kind {
        AttentionKind::Secret => Some("secret"),
        AttentionKind::Handoff => Some("handoff"),
        _ => None,
    }
}

/// The item's answer labels (its outcomes' labels).
#[must_use]
pub fn item_labels(i: &AttentionItem) -> Vec<String> {
    i.outcomes.iter().map(|o| o.label.clone()).collect()
}

/// The overview (≤ `budget` words): counts, one line per stopped item while it fits, the
/// never-by-voice items, the lane-2 count.
#[must_use]
pub fn overview(
    stopped: &[&AttentionItem],
    screen: &[(&AttentionItem, String)],
    wait: usize,
    budget: u32,
) -> Draft {
    let mut head = Vec::new();
    let n = stopped.len();
    let counts = match (n, wait) {
        (0, 0) => "Nothing is stopped on you, and nothing else is waiting.".to_owned(),
        (0, w) => format!("Nothing is stopped on you; {} can wait.", number(w)),
        (1, 0) => "One thing has an agent stopped on you.".to_owned(),
        (s, 0) => format!(
            "{} things have agents stopped on you.",
            capitalise(&number(s))
        ),
        (1, w) => format!(
            "One thing has an agent stopped on you; {} more can wait.",
            number(w)
        ),
        (s, w) => format!(
            "{} things have agents stopped on you; {} more can wait.",
            capitalise(&number(s)),
            number(w)
        ),
    };
    head.push(Line::new(None, counts, &["attention.lane"]));
    let mut tail = Vec::new();
    for (i, reason) in screen {
        let (role, role_ref) = who(i);
        let what = match reason.as_str() {
            "secret" => "One secret",
            "handoff" => "One desktop hand-off",
            _ => "One approval",
        };
        let place = i.effort.as_ref().map_or(role.clone(), |e| e.name.clone());
        let f = if i.effort.is_some() {
            "effort.name"
        } else {
            role_ref
        };
        tail.push(Line::new(
            Some(&i.id),
            format!("{what}, for {place}, needs your screen."),
            &[f, "kind"],
        ));
    }
    let fixed: u32 = head.iter().chain(&tail).map(|l| words(&l.text)).sum();
    let mut lines = head;
    let mut used = fixed;
    let mut said = 0usize;
    for i in stopped {
        let (role, role_ref) = who(i);
        let (a, ask_ref) = ask(i);
        let text = match i.effort.as_ref() {
            Some(e) => format!("{}: {role} — {}.", e.name, clip_words(&a, 10)),
            None => format!("{role} — {}.", clip_words(&a, 10)),
        };
        let line = Line::new(Some(&i.id), text, &["effort.name", role_ref, ask_ref]);
        // Leave room for "And N more." (3 words).
        let more = if said + 1 < n { 3 } else { 0 };
        if used + words(&line.text) + more > budget {
            break;
        }
        used += words(&line.text);
        lines.push(line);
        said += 1;
    }
    if said < n && said > 0 {
        lines.push(Line::new(
            None,
            format!("And {} more.", number(n - said)),
            &["attention.lane"],
        ));
    }
    lines.extend(tail);
    Draft::new(UtteranceKind::Overview, None, lines)
}

/// One item (≤ `budget` words): who and on what, the ask, what each answer does, who waits,
/// the question. Over budget: drop who waits, then the consequences — never the ask or the
/// outcome names.
#[must_use]
pub fn item(i: &AttentionItem, budget: u32) -> Draft {
    let id = i.id.as_str();
    let (role, role_ref) = who(i);
    let intro = match i.effort.as_ref() {
        Some(e) => Line::new(
            Some(id),
            format!("{role}, on {}.", e.name),
            &[role_ref, "effort.name"],
        ),
        None => Line::new(Some(id), end_sentence(&role), &[role_ref]),
    };
    let (a, ask_ref) = ask(i);
    let ask_line = Line::new(Some(id), end_sentence(&capitalise(&a)), &[ask_ref]);
    let consequences: Vec<Line> = i
        .outcomes
        .iter()
        .enumerate()
        .filter(|(_, o)| !o.consequence.trim().is_empty())
        .map(|(n, o)| {
            Line::new(
                Some(id),
                format!("{}: {}", o.label, end_sentence(&o.consequence)),
                &[&format!("outcomes[{n}]")],
            )
        })
        .collect();
    let waiting = (!i.waiting_behind.is_empty()).then(|| {
        let names: Vec<String> = i.waiting_behind.iter().map(|w| w.role.clone()).collect();
        let verb = if names.len() == 1 { "is" } else { "are" };
        Line::new(
            Some(id),
            format!("{} {verb} waiting on it.", and_list(&names)),
            &["waiting_behind"],
        )
    });
    let labels = item_labels(i);
    let question = (!labels.is_empty() && never_by_voice(i).is_none())
        .then(|| Line::new(Some(id), format!("{}?", or_list(&labels)), &["outcomes"]));
    let build = |with_wait: bool, with_cons: bool| {
        let mut lines = vec![intro.clone(), ask_line.clone()];
        if with_cons {
            lines.extend(consequences.iter().cloned());
        }
        if with_wait {
            lines.extend(waiting.iter().cloned());
        }
        lines.extend(question.iter().cloned());
        lines
    };
    let mut d = Draft::new(UtteranceKind::Item, Some(id), build(true, true));
    if d.words() > budget {
        d.lines = build(false, true);
    }
    if d.words() > budget {
        d.lines = build(false, false);
    }
    if d.words() > budget {
        // The ask itself is long: clip it, keep the question.
        let room = budget
            .saturating_sub(words(&intro.text) + question.as_ref().map_or(0, |q| words(&q.text)));
        let clipped = Line::new(
            Some(id),
            end_sentence(&clip_words(
                &capitalise(&a),
                usize::try_from(room.max(4)).unwrap_or(4),
            )),
            &[ask_ref],
        );
        d.lines = vec![intro.clone(), clipped];
        d.lines.extend(question.iter().cloned());
    }
    d.expects_answer = true;
    d.labels = labels;
    d
}

/// "Tell me more": the long form (summary, mission, detail), ≤ `budget` words.
#[must_use]
pub fn more(i: &AttentionItem, budget: u32) -> Draft {
    let id = i.id.as_str();
    let mut lines = Vec::new();
    if let Some(m) = i
        .asker
        .as_ref()
        .and_then(|a| a.mission.as_deref())
        .filter(|m| !m.trim().is_empty())
    {
        lines.push(Line::new(
            Some(id),
            format!("Its job: {}", end_sentence(m)),
            &["asker.mission"],
        ));
    }
    if let Some(w) = i.why_here.as_deref().filter(|w| !w.trim().is_empty()) {
        lines.push(Line::new(Some(id), end_sentence(w), &["why_here"]));
    }
    if let Some(s) = i.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::new(Some(id), end_sentence(s), &["summary"]));
    } else if let Some(dt) = i.detail.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::new(Some(id), end_sentence(dt), &["detail"]));
    }
    for (n, o) in i.outcomes.iter().enumerate() {
        if !o.consequence.trim().is_empty() {
            lines.push(Line::new(
                Some(id),
                format!("{}: {}", o.label, end_sentence(&o.consequence)),
                &[&format!("outcomes[{n}]")],
            ));
        }
    }
    if lines.is_empty() {
        lines.push(Line::new(Some(id), "That's all I have on it.", &["kind"]));
    }
    let mut kept = Vec::new();
    let mut used = 0;
    for l in lines {
        if used + words(&l.text) > budget && !kept.is_empty() {
            break;
        }
        used += words(&l.text);
        kept.push(l);
    }
    let mut d = Draft::new(UtteranceKind::More, Some(id), kept);
    d.expects_answer = true;
    d.labels = item_labels(i);
    d
}

/// "Delete the target folder — allow, right?"
#[must_use]
pub fn read_back(i: &AttentionItem, label: &str) -> Draft {
    let (a, ask_ref) = ask(i);
    let text = format!(
        "{} — {}, right?",
        capitalise(&clip_words(&a, 12)),
        label.to_lowercase()
    );
    let mut d = Draft::new(
        UtteranceKind::ReadBack,
        Some(&i.id),
        vec![Line::new(Some(&i.id), text, &[ask_ref, "outcomes"])],
    );
    d.expects_answer = true;
    d.labels = vec!["yes".into(), "no".into()];
    d
}

/// Earcon + ≤ 3 words.
#[must_use]
pub fn confirm(item: Option<&str>, text: &str, earcon: Earcon) -> Draft {
    let mut d = Draft::new(
        UtteranceKind::Confirm,
        item,
        vec![Line::new(item, text, &["action"])],
    );
    d.earcon = Some(earcon);
    d
}

/// The confirmation words and earcon for an action key.
#[must_use]
pub fn confirm_words(action: &str) -> (&'static str, Earcon) {
    match action {
        "allow" => ("Allowed.", Earcon::Done),
        "deny" => ("Denied.", Earcon::Declined),
        "approve" => ("Approved.", Earcon::Done),
        "send_back" => ("Sent back.", Earcon::Declined),
        "hire" => ("Hired.", Earcon::Done),
        "decline" => ("Declined.", Earcon::Declined),
        "lift_limit" => ("Limit lifted.", Earcon::Done),
        "leave" => ("Left to it.", Earcon::Done),
        "snooze:today" => ("Later, today.", Earcon::Done),
        "snooze:tomorrow" => ("Later, tomorrow.", Earcon::Done),
        "later" => ("Later.", Earcon::Done),
        "skip" => ("Skipped.", Earcon::Done),
        "no" => ("Answered no.", Earcon::Done),
        _ => ("Answered.", Earcon::Done),
    }
}

/// A one-line notice ("New: …", "Picking up — two left.", failures).
#[must_use]
pub fn notice(item: Option<&str>, text: &str, refs: &[&str], earcon: Option<Earcon>) -> Draft {
    let mut d = Draft::new(
        UtteranceKind::Notice,
        item,
        vec![Line::new(item, text, refs)],
    );
    d.earcon = earcon;
    d
}

/// "New: Build fixer — wants to …"
#[must_use]
pub fn new_item(i: &AttentionItem) -> Draft {
    let (role, role_ref) = who(i);
    let (a, ask_ref) = ask(i);
    notice(
        Some(&i.id),
        &format!("New: {role} — {}.", clip_words(&a, 10)),
        &[role_ref, ask_ref],
        None,
    )
}

/// "That's everything stopped on you. Three more can wait — keep going?"
#[must_use]
pub fn boundary(wait: usize) -> Draft {
    let mut d = Draft::new(
        UtteranceKind::Boundary,
        None,
        vec![Line::new(
            None,
            format!(
                "That's everything stopped on you. {} more can wait — keep going?",
                capitalise(&number(wait))
            ),
            &["attention.lane"],
        )],
    );
    d.expects_answer = true;
    d.labels = vec!["keep going".into(), "stop".into()];
    d
}

/// Recap counts, in speaking order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Acted.
    pub acted: u32,
    /// Forwarded.
    pub forwarded: u32,
    /// Later.
    pub later: u32,
    /// Skipped.
    pub skipped: u32,
    /// Needs the screen.
    pub needs_screen: u32,
    /// Answered elsewhere.
    pub answered_elsewhere: u32,
    /// Failed.
    pub failed: u32,
}

/// "Two done, one sent to its agent, one for later. One needs your screen."
#[must_use]
pub fn recap_text(c: &Counts) -> String {
    let n = |k: u32| number(usize::try_from(k).unwrap_or(usize::MAX));
    let mut parts = Vec::new();
    if c.acted > 0 {
        parts.push(format!("{} done", n(c.acted)));
    }
    if c.forwarded > 0 {
        let what = if c.forwarded == 1 {
            "sent to its agent"
        } else {
            "sent to their agents"
        };
        parts.push(format!("{} {what}", n(c.forwarded)));
    }
    if c.later > 0 {
        parts.push(format!("{} for later", n(c.later)));
    }
    if c.skipped > 0 {
        parts.push(format!("{} skipped", n(c.skipped)));
    }
    if c.answered_elsewhere > 0 {
        parts.push(format!("{} answered on screen", n(c.answered_elsewhere)));
    }
    let mut out = if parts.is_empty() {
        "That's all.".to_owned()
    } else {
        format!("{}.", capitalise(&and_list(&parts)))
    };
    if c.needs_screen > 0 {
        let verb = if c.needs_screen == 1 { "needs" } else { "need" };
        out.push_str(&format!(
            " {} {verb} your screen.",
            capitalise(&n(c.needs_screen))
        ));
    }
    if c.failed > 0 {
        out.push_str(&format!(" {} didn't go through.", capitalise(&n(c.failed))));
    }
    out
}

/// The recap utterance.
#[must_use]
pub fn recap(c: &Counts) -> Draft {
    Draft::new(
        UtteranceKind::Recap,
        None,
        vec![Line::new(None, recap_text(c), &["briefing.items"])],
    )
}

/// Every field of the item a polish output may draw from, normalised (for the validator and
/// the polish prompt).
#[must_use]
pub fn fields_text(i: &AttentionItem) -> String {
    let mut f = vec![i.id.clone(), i.title.clone()];
    f.extend(i.detail.clone());
    f.extend(i.ask_line.clone());
    f.extend(i.tool.clone());
    f.extend(i.agent.clone());
    f.extend(i.summary.clone());
    f.extend(i.why_here.clone());
    f.extend(i.project.clone());
    if let Some(e) = &i.effort {
        f.push(e.name.clone());
        f.extend(e.project.clone());
    }
    if let Some(a) = &i.asker {
        f.push(a.role.clone());
        f.extend(a.mission.clone());
        f.extend(a.status.clone());
    }
    for o in &i.outcomes {
        f.push(o.label.clone());
        f.push(o.consequence.clone());
    }
    for w in &i.waiting_behind {
        f.push(w.role.clone());
        f.extend(w.status.clone());
    }
    f.join("\n")
}

/// D8 validator: every proper noun, number, path, tool name and option label in `output` must
/// appear in `fields` (normalised), and every option `template` names must survive. `Err` is
/// the reason for the `rejected:<reason>` log row.
pub fn validate(
    output: &str,
    fields: &str,
    template: &str,
    options: &[String],
    budget: u32,
) -> Result<(), String> {
    if output.trim().is_empty() {
        return Err("empty".into());
    }
    if words(output) > budget {
        return Err("over_budget".into());
    }
    let known: BTreeSet<String> = tokens(fields).into_iter().chain(tokens(template)).collect();
    let known_text = format!("{}\n{}", fields.to_lowercase(), template.to_lowercase());
    for sentence in output.split_inclusive(['.', '?', '!', ';', ':', '—']) {
        for (n, raw) in sentence.split_whitespace().enumerate() {
            let word = raw.trim_matches(|c: char| {
                !c.is_alphanumeric() && c != '/' && c != '_' && c != '-' && c != '.'
            });
            let word = word.trim_end_matches('.');
            if word.is_empty() {
                continue;
            }
            let has_digit = word.chars().any(|c| c.is_ascii_digit());
            let path_like = word.contains('/')
                || word.contains('_')
                || (word.contains('.') && !word.ends_with('.'));
            let proper = n > 0 && word.chars().next().is_some_and(char::is_uppercase);
            if has_digit || path_like {
                if !known_text.contains(&word.to_lowercase()) {
                    return Err(format!("invented:{word}"));
                }
            } else if proper {
                let missing = tokens(word).into_iter().find(|t| !known.contains(t));
                if missing.is_some() {
                    return Err(format!("invented:{word}"));
                }
            }
        }
    }
    let out_tokens = tokens(output).join(" ");
    for o in options {
        let ot = tokens(o).join(" ");
        if template.to_lowercase().contains(&o.to_lowercase())
            && !format!(" {out_tokens} ").contains(&format!(" {ot} "))
        {
            return Err(format!("missing_option:{o}"));
        }
    }
    Ok(())
}

/// Self-echo guard (§5.7): more than 60 % of the transcript's word pairs (single words for a
/// one- or two-word transcript is too little evidence: never echo) occur in `last`.
#[must_use]
pub fn is_echo(transcript: &str, last: &str) -> bool {
    let t = tokens(transcript);
    if t.len() < 3 {
        return false;
    }
    let l = tokens(last);
    let pairs = |v: &[String]| -> BTreeSet<(String, String)> {
        v.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect()
    };
    let lp = pairs(&l);
    let tp: Vec<(String, String)> = t.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect();
    let hit = tp.iter().filter(|p| lp.contains(p)).count();
    hit * 10 > tp.len() * 6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_commands_are_described_and_paths_shortened() {
        let s = speakable(
            "Wants to run shell: cargo build --release -p theuth --features full --locked",
        );
        assert_eq!(s, "Wants to run shell: a cargo command");
        assert_eq!(
            speakable("Edit /Users/sky/x/crates/briefing/src/lib.rs now"),
            "Edit src/lib.rs now"
        );
        assert_eq!(
            speakable("run `rm -rf target` please"),
            "run rm -rf target please"
        );
    }

    #[test]
    fn echo_needs_word_pairs_not_single_words() {
        let last =
            "Build fixer, on Vault redesign. Wants to delete the target folder. Allow or deny?";
        assert!(is_echo(
            "wants to delete the target folder allow or deny",
            last
        ));
        assert!(!is_echo("allow", last));
        assert!(!is_echo("deny it please now", last));
    }
}
