//! Answer mapping (contract §6 "Classify"): the fixed label set, the deterministic
//! [`KeywordClassifier`] and the [`DecisionClassifier`] over the in-process decision model.

use crate::ports::{AnswerClassifier, Classified};
use crate::script::tokens;
use std::path::PathBuf;
use std::time::Duration;

/// "tell me more"
pub const MORE: &str = "tell me more";
/// "repeat"
pub const REPEAT: &str = "repeat";
/// "skip"
pub const SKIP: &str = "skip";
/// "later" (= the next briefing)
pub const LATER: &str = "later";
/// "later today" (snooze preset)
pub const LATER_TODAY: &str = "later today";
/// "tomorrow" (snooze preset)
pub const TOMORROW: &str = "tomorrow";
/// "talk to the agent"
pub const TALK: &str = "talk to the agent";
/// "answer plus a note"
pub const NOTE: &str = "answer plus a note";
/// "let theuth decide"
pub const DECIDE: &str = "let theuth decide";
/// "undo"
pub const UNDO: &str = "undo";
/// "go back"
pub const BACK: &str = "go back";
/// "stop"
pub const STOP: &str = "stop";
/// "yes"
pub const YES: &str = "yes";
/// "no"
pub const NO: &str = "no";
/// "keep going"
pub const KEEP_GOING: &str = "keep going";

/// The fixed labels, in the contract's order.
pub const FIXED: [&str; 15] = [
    MORE,
    REPEAT,
    SKIP,
    LATER,
    LATER_TODAY,
    TOMORROW,
    TALK,
    NOTE,
    DECIDE,
    UNDO,
    BACK,
    STOP,
    YES,
    NO,
    KEEP_GOING,
];

/// Item labels first, then the fixed set; a fixed label equal to an item label is dropped
/// (an ask's "Yes" / "No" outcomes win over the read-back yes / no).
#[must_use]
pub fn labels_for(item_labels: &[String]) -> Vec<String> {
    let norm = |s: &str| tokens(s).join(" ");
    let mut out: Vec<String> = item_labels.to_vec();
    for f in FIXED {
        if !out.iter().any(|l| norm(l) == f) {
            out.push(f.to_owned());
        }
    }
    out
}

/// Phrases that mean a fixed label (lowercase token sequences).
fn synonyms(label: &str) -> &'static [&'static str] {
    match label {
        MORE => &[
            "tell me more",
            "more",
            "details",
            "explain",
            "what is it",
            "whats that",
        ],
        REPEAT => &[
            "repeat",
            "say again",
            "say that again",
            "again",
            "pardon",
            "come again",
        ],
        SKIP => &["skip", "next", "pass", "move on"],
        LATER => &["later", "not now"],
        LATER_TODAY => &[
            "later today",
            "this afternoon",
            "this evening",
            "tonight",
            "in a few hours",
        ],
        TOMORROW => &["tomorrow", "later tomorrow"],
        TALK => &[
            "talk to the agent",
            "talk to it",
            "tell it",
            "ask it",
            "tell the agent",
            "ask the agent",
            "talk to the asker",
        ],
        DECIDE => &[
            "let theuth decide",
            "you decide",
            "your call",
            "let it decide",
            "leave it to the agent",
            "let it choose",
        ],
        UNDO => &["undo", "take that back", "scratch that", "revert"],
        BACK => &["go back", "previous", "back"],
        STOP => &[
            "stop",
            "pause",
            "enough",
            "thats all",
            "hang on",
            "end briefing",
        ],
        YES => &[
            "yes",
            "yeah",
            "yep",
            "right",
            "correct",
            "sure",
            "do it",
            "confirm",
            "affirmative",
        ],
        NO => &["no", "nope", "dont", "negative"],
        KEEP_GOING => &["keep going", "continue", "go on", "carry on", "go ahead"],
        _ => &[],
    }
}

/// Extra phrases for common item labels.
fn item_synonyms(label: &str) -> &'static [&'static str] {
    match label {
        "allow" => &["allow", "allow it", "let it run", "let it"],
        "deny" => &["deny", "reject", "refuse", "block it", "dont allow"],
        "approve" => &["approve", "looks good", "ship it", "approved"],
        "send back" => &["send back", "send it back", "needs work"],
        "hire" => &["hire", "hire it", "hire them"],
        "decline" => &["decline", "dont hire"],
        _ => &[],
    }
}

/// Where `needle` occurs as a token run in `hay`.
fn find_run(hay: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Deterministic phrase matcher: the longest phrase (label or synonym) found in the
/// transcript wins; ties go to the earliest. Confidence 1.0 when the phrase is the whole
/// transcript, 0.8 when it is inside a longer one.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeywordClassifier;

impl KeywordClassifier {
    /// Synchronous core, shared by the decision fallback.
    #[must_use]
    pub fn pick(transcript: &str, labels: &[String]) -> Classified {
        let t = tokens(transcript);
        let mut best: Option<(usize, usize, &String)> = None; // (len, pos, label)
        for label in labels {
            let norm = tokens(label).join(" ");
            let mut phrases: Vec<Vec<String>> = vec![tokens(label)];
            phrases.extend(synonyms(&norm).iter().map(|s| tokens(s)));
            phrases.extend(item_synonyms(&norm).iter().map(|s| tokens(s)));
            for p in phrases {
                if let Some(pos) = find_run(&t, &p) {
                    let better = match best {
                        None => true,
                        Some((len, bpos, _)) => p.len() > len || (p.len() == len && pos < bpos),
                    };
                    if better {
                        best = Some((p.len(), pos, label));
                    }
                }
            }
        }
        match best {
            Some((len, _, label)) => Classified {
                label: Some(label.clone()),
                confidence: if len == t.len() { 1.0 } else { 0.8 },
            },
            None => Classified {
                label: None,
                confidence: 0.0,
            },
        }
    }
}

#[async_trait::async_trait]
impl AnswerClassifier for KeywordClassifier {
    fn name(&self) -> String {
        "keywords".into()
    }

    async fn classify(
        &self,
        transcript: &str,
        labels: &[String],
        _context: &str,
    ) -> Result<Classified, String> {
        Ok(Self::pick(transcript, labels))
    }
}

/// The decision model in-process (the `decide_many` engine; `capture = "briefing"` so
/// `decide_label` can learn from corrections). Falls back to [`KeywordClassifier`] when the
/// checkpoint's files are missing or the engine answers an error.
pub struct DecisionClassifier {
    decide: decision::tool::Decide,
    checkpoint: String,
    budget: Duration,
}

impl DecisionClassifier {
    /// The default `decide_many` checkpoint (invented labels).
    pub const CHECKPOINT: &'static str = "gliner";

    /// Over the runtime's `decision:` section; `None` when the model files are not installed
    /// (then the caller uses [`KeywordClassifier`]).
    #[must_use]
    pub fn open(rt: &runtime::Runtime) -> Option<Self> {
        let cfg: decision::DecisionConfig = rt.section("decision").unwrap_or_default();
        if !cfg.enabled {
            return None;
        }
        let model_dir = cfg.model_dir_in(&rt.data_dir);
        let dir: Option<PathBuf> = cfg
            .checkpoint_dirs(&model_dir)
            .into_iter()
            .find(|(name, _)| name == Self::CHECKPOINT)
            .map(|(_, d)| d);
        let installed =
            dir.is_some_and(|d| std::fs::read_dir(d).is_ok_and(|mut e| e.next().is_some()));
        if !installed {
            return None;
        }
        Some(Self {
            decide: decision::tool::Decide::new(cfg, &rt.data_dir.join("decisions")),
            checkpoint: Self::CHECKPOINT.to_owned(),
            budget: Duration::from_millis(1_500),
        })
    }
}

#[async_trait::async_trait]
impl AnswerClassifier for DecisionClassifier {
    fn name(&self) -> String {
        format!("decision:{}", self.checkpoint)
    }

    async fn classify(
        &self,
        transcript: &str,
        labels: &[String],
        context: &str,
    ) -> Result<Classified, String> {
        let state = format!("Owner said: {transcript}\n\nAbout: {context}");
        let q = decision::tool::Q::Choice {
            instructions: "Which answer did the owner give to the briefing item?".into(),
            labels: labels.to_vec(),
            ids: None,
            state,
        };
        let budget = u64::try_from(self.budget.as_millis()).unwrap_or(1_500);
        let (rows, _) = self
            .decide
            .run(
                vec![q],
                Some(&self.checkpoint),
                None,
                Some("briefing"),
                Some(budget),
            )
            .await?;
        let row = rows.into_iter().next().ok_or("decision: no row")?;
        if let Some(e) = row.error {
            return Err(e);
        }
        let label = row.choice.filter(|c| c != "none");
        Ok(Classified {
            confidence: if label.is_some() { row.confidence } else { 0.0 },
            label,
        })
    }
}

/// [`DecisionClassifier`] when installed, with [`KeywordClassifier`] behind it on any error.
pub struct WithFallback {
    primary: Option<DecisionClassifier>,
}

impl WithFallback {
    /// Open the decision model if its files are there.
    #[must_use]
    pub fn open(rt: &runtime::Runtime) -> Self {
        Self {
            primary: DecisionClassifier::open(rt),
        }
    }
}

#[async_trait::async_trait]
impl AnswerClassifier for WithFallback {
    fn name(&self) -> String {
        self.primary
            .as_ref()
            .map_or_else(|| KeywordClassifier.name(), DecisionClassifier::name)
    }

    async fn classify(
        &self,
        transcript: &str,
        labels: &[String],
        context: &str,
    ) -> Result<Classified, String> {
        // An exact phrase is never worth a model call (and keeps "yes" / "undo" instant).
        let k = KeywordClassifier::pick(transcript, labels);
        if k.confidence >= 1.0 {
            return Ok(k);
        }
        match &self.primary {
            Some(d) => match d.classify(transcript, labels, context).await {
                Ok(c) => Ok(c),
                Err(e) => {
                    tracing::debug!("briefing: decision classifier failed, using keywords: {e}");
                    Ok(k)
                }
            },
            None => Ok(k),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(item: &[&str]) -> Vec<String> {
        labels_for(&item.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn keyword_picks_the_longest_phrase() {
        let l = labels(&["Allow", "Deny"]);
        assert_eq!(
            KeywordClassifier::pick("allow", &l).label.as_deref(),
            Some("Allow")
        );
        assert_eq!(
            KeywordClassifier::pick("later today please", &l)
                .label
                .as_deref(),
            Some(LATER_TODAY)
        );
        assert_eq!(
            KeywordClassifier::pick("talk to it: use the release profile", &l)
                .label
                .as_deref(),
            Some(TALK)
        );
        assert_eq!(KeywordClassifier::pick("hmm", &l).label, None);
    }

    #[test]
    fn item_yes_no_shadow_the_fixed_ones() {
        let l = labels(&["Yes", "No"]);
        assert_eq!(
            l.iter().filter(|x| x.eq_ignore_ascii_case("yes")).count(),
            1
        );
        assert_eq!(
            KeywordClassifier::pick("yes", &l).label.as_deref(),
            Some("Yes")
        );
    }
}
