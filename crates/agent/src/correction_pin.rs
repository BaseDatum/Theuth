//! Owner-correction pin (01a2589c-da59).
//!
//! At round 0 the desk pins the owner's correction of the previous action as a
//! Constraints row, verbatim. A wrong pin is closed with the normal ledger
//! `close` op; this module adds no second way to drop one.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

/// Leading cues for an explicit correction when the double oracle is not loaded.
/// Matched case-insensitively at the start of the owner's words, after `’` is
/// read as `'`. A cue that ends on a letter also requires a token boundary, so
/// `that's wrong` does not match `that's wrongly`. False positives are worse
/// than misses: everyday openers (`no worries`, `never mind`, `stop the build`,
/// `don't forget the tests`, `instead of X …`) are requests, not corrections, and
/// a new request that does not lead with one of these is not a correction.
pub const CORRECTION_CUES: &[&str] = &[
    "no,",
    "not that",
    "i said",
    "i didn't say",
    "that's wrong",
    "wrong,",
];

/// How long the turn hook waits for the oracle before the cue list answers.
pub const ORACLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Loaded double oracle. `Some(true)` / `Some(false)` is the verdict (P >= 0.8
/// is `true`); `None` means the oracle could not answer and the cue list applies.
#[async_trait]
pub trait CorrectionOracle: Send + Sync {
    /// Whether `text` corrects the previous action; `None` when unanswered.
    async fn is_correction(&self, text: &str) -> Option<bool>;
}

static ORACLE: Mutex<Option<Arc<dyn CorrectionOracle>>> = Mutex::new(None);

/// Register the double actor's correction ask. Replaces any previous oracle.
pub fn install_correction_oracle(oracle: Arc<dyn CorrectionOracle>) {
    *ORACLE.lock().unwrap_or_else(|p| p.into_inner()) = Some(oracle);
}

/// The loaded oracle, if the double actor has started.
pub fn correction_oracle() -> Option<Arc<dyn CorrectionOracle>> {
    ORACLE.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Whether `s` starts with the ASCII `prefix`, ignoring ASCII case. `get` is
/// `None` off a char boundary, so a multibyte tag is simply not a match.
fn has_prefix_ci(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// `text` without one leading owner-channel marker (`[voice note, …]`,
/// `[spoken, …]`, `[command]`) and the `[screen …]` lines (one per display)
/// that ride with it, right after the marker or after the words. Those
/// markers are the owner's words arriving by voice or the agent key, not
/// harness input.
pub fn strip_owner_marker(text: &str) -> &str {
    let t = text.trim_start();
    let Some(rest) = t.strip_prefix('[') else {
        return text;
    };
    let Some((tag, after)) = rest.split_once(']') else {
        return text;
    };
    let tag = tag.trim();
    let owner = tag.eq_ignore_ascii_case("command")
        || has_prefix_ci(tag, "command")
            && tag
                .get("command".len()..)
                .is_some_and(|r| r.starts_with(','))
        || has_prefix_ci(tag, "spoken")
        || has_prefix_ci(tag, "voice note");
    if owner {
        drop_screen_lines(after)
    } else {
        text
    }
}

/// `s` without leading or trailing `[screen …]` lines.
fn drop_screen_lines(mut s: &str) -> &str {
    while s.trim_start().starts_with("[screen") {
        s = s.trim_start().split_once('\n').map_or("", |(_, rest)| rest);
    }
    loop {
        let t = s.trim_end();
        match t.rsplit_once('\n') {
            Some((head, last)) if last.trim_start().starts_with("[screen") => s = head,
            _ => return s,
        }
    }
}

/// The string the `double.correction` ask scores: clock stamp and owner-channel
/// marker removed, trimmed. The turn hook and the double actor share this so
/// they hit one cached model call.
pub fn correction_state(text: &str) -> String {
    strip_owner_marker(crate::clock::strip(text))
        .trim()
        .to_owned()
}

/// The owner's own words, or `None` when `text` is harness, injected, empty,
/// or opens with `<` (a tag the transcript has not classified is still not the
/// owner's). Voice / spoken / command markers are stripped first; what follows
/// is the owner's.
pub fn owner_words(text: &str) -> Option<&str> {
    let words = strip_owner_marker(crate::clock::strip(text)).trim();
    if words.is_empty() || words.starts_with('<') {
        return None;
    }
    if crate::loop_::is_wake_or_harness_input(words) || crate::context::injected(words).is_some() {
        return None;
    }
    Some(words)
}

/// Whether `text` leads with an explicit-correction cue ([`CORRECTION_CUES`]).
pub fn explicit_correction(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase().replace('\u{2019}', "'");
    CORRECTION_CUES.iter().any(|cue| cue_at_start(&lower, cue))
}

/// `no,` openers that are an answer or a pleasantry, not a correction.
const NO_COMMA_DENY: &[&str] = &[
    "thanks",
    "thank you",
    "go ahead",
    "worries",
    "problem",
    "rush",
    "need",
    "that's fine",
    "all good",
    "no worries",
    "no problem",
    "no rush",
];

/// Words after `not that` that make it a degree phrase (`not that bad`), not a
/// pointer at the prior action (`not that one`). Adverbs in `-ly` are rejected too.
const NOT_THAT_DEGREE: &[&str] = &[
    "bad",
    "urgent",
    "big",
    "important",
    "hard",
    "much",
    "many",
    "long",
    "far",
    "good",
    "great",
    "difficult",
    "serious",
    "sure",
    "late",
    "early",
    "often",
    "soon",
    "small",
    "fast",
    "slow",
    "expensive",
    "complicated",
    "interested",
    "critical",
    "different",
    "old",
    "new",
    "high",
    "low",
    "easy",
    "simple",
    "likely",
];

/// Whether `s` starts with the word or phrase `head` at a token boundary.
fn starts_with_word(s: &str, head: &str) -> bool {
    s.strip_prefix(head).is_some_and(|rest| {
        rest.chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '\'')
    })
}

/// Whether what follows a matched cue still reads as a correction.
fn continues_as_correction(cue: &str, rest: &str) -> bool {
    let rest = rest.trim_start();
    match cue {
        "no," => !NO_COMMA_DENY.iter().any(|d| starts_with_word(rest, d)),
        "not that" => {
            let word: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '\'')
                .collect();
            // End of text, or punctuation straight after: `not that.`, `not that,`.
            word.is_empty()
                || !(NOT_THAT_DEGREE.contains(&word.as_str())
                    || (word.len() > 4 && word.ends_with("ly")))
        }
        _ => true,
    }
}

fn cue_at_start(lower: &str, cue: &str) -> bool {
    let Some(rest) = lower.strip_prefix(cue) else {
        return false;
    };
    let boundary = cue.ends_with(|c: char| !c.is_ascii_alphanumeric())
        || rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
    boundary && continues_as_correction(cue, rest)
}

/// Whether `text` (the turn's input) corrects the previous action: the oracle's
/// verdict when it answers within `limit`, else the cue list over `words`. An
/// oracle that errors (`None`) or never answers is the cue fallback, never a miss.
pub async fn classify_with(
    oracle: Option<&dyn CorrectionOracle>,
    text: &str,
    words: &str,
    limit: Duration,
) -> bool {
    let verdict = match oracle {
        Some(o) => tokio::time::timeout(limit, o.is_correction(text))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    verdict.unwrap_or_else(|| explicit_correction(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_leading_and_conservative() {
        assert!(explicit_correction("no, use the staging relay, not prod"));
        assert!(explicit_correction("No, stop"));
        assert!(explicit_correction("not that relay"));
        assert!(explicit_correction("I said staging"));
        assert!(explicit_correction("I didn't say prod"));
        assert!(explicit_correction("I didn\u{2019}t say prod"));
        assert!(explicit_correction("that's wrong"));
        assert!(explicit_correction("That\u{2019}s wrong, use staging"));
        assert!(explicit_correction("wrong, that relay is prod"));
        assert!(!explicit_correction("add a dark mode toggle"));
        assert!(!explicit_correction("nothing to change"));
        assert!(!explicit_correction("now add a toggle"));
        assert!(!explicit_correction("wrongfully accused"));
        assert!(!explicit_correction("wrong"));
        assert!(!explicit_correction("please stop"));
    }

    #[test]
    fn owner_marker_drops_the_screen_lines() {
        assert_eq!(
            owner_words(
                "[command] use the staging relay\n[screen 1/1 \"Terminal\" · accessibility: on]"
            ),
            Some("use the staging relay")
        );
        assert_eq!(
            owner_words("[command, 2 s]\n[screen 1/2 · a]\n[screen 2/2 · b]\nstop that"),
            Some("stop that")
        );
        assert_eq!(
            strip_owner_marker("[spoken, 3 s] stop\n[screen 1/1]").trim(),
            "stop"
        );
        // Only the owner marker brings the screen line along; the text between stays.
        assert_eq!(
            strip_owner_marker("[attached file x \"y\"]\n[screen 1/1]"),
            "[attached file x \"y\"]\n[screen 1/1]"
        );
        assert!(owner_words("[command]\n[screen 1/1]").is_none());
    }

    #[test]
    fn everyday_phrasings_do_not_pin() {
        for text in [
            "no worries, go ahead",
            "Never mind, ship it",
            "instead of X can you also do Y",
            "stop the build",
            "don't forget the tests",
            "don\u{2019}t forget the tests",
            "do not forget the tests",
        ] {
            assert!(!explicit_correction(text), "{text:?} is not a correction");
        }
    }

    /// 01a25f61-818e: `not that` is a pointer at the prior action, `no,` an objection;
    /// `not that bad` and `no, thanks` are neither.
    #[test]
    fn degree_and_pleasantry_openers_do_not_pin() {
        for text in [
            "not that bad",
            "Not that urgent, take your time",
            "not that important",
            "not that much",
            "not that likely",
            "not bad",
            "no, thanks",
            "No, thank you",
            "no, go ahead",
            "no, no worries",
            "no problem",
            "no, problem solved",
            "no, no rush",
            "no, need to wait",
            "no, that\u{2019}s fine",
            "no, all good",
        ] {
            assert!(!explicit_correction(text), "{text:?} is not a correction");
        }
        for text in [
            "no, use staging",
            "not that one, the other",
            "not that.",
            "not that",
            "not that,",
            "not that file",
            "Not that relay, the staging one",
            "no, needle is the wrong index",
        ] {
            assert!(explicit_correction(text), "{text:?} is a correction");
        }
    }

    #[test]
    fn multibyte_bracket_tag_does_not_panic() {
        for text in ["[Привет мир] no, fix", "[日本語x] no"] {
            assert_eq!(strip_owner_marker(text), text);
            assert_eq!(owner_words(text), Some(text));
            assert_eq!(correction_state(text), text);
        }
        assert_eq!(
            strip_owner_marker("[spoken, 2 s] 日本語 no, fix"),
            " 日本語 no, fix"
        );
    }

    struct Silent;

    #[async_trait]
    impl CorrectionOracle for Silent {
        async fn is_correction(&self, _: &str) -> Option<bool> {
            std::future::pending().await
        }
    }

    struct Says(Option<bool>);

    #[async_trait]
    impl CorrectionOracle for Says {
        async fn is_correction(&self, _: &str) -> Option<bool> {
            self.0
        }
    }

    #[tokio::test]
    async fn silent_oracle_falls_back_to_cues() {
        let limit = Duration::from_millis(50);
        async fn run(o: &dyn CorrectionOracle, words: &str, limit: Duration) -> Result<bool, ()> {
            tokio::time::timeout(
                Duration::from_secs(5),
                classify_with(Some(o), words, words, limit),
            )
            .await
            .map_err(|_| ())
        }
        let hang = "classify must not wait on a silent oracle";
        assert!(run(&Silent, "no, use staging", limit).await.expect(hang));
        assert!(
            !run(&Silent, "no worries, go ahead", limit)
                .await
                .expect(hang)
        );
        // An errored ask is the cue list; a real verdict wins over it.
        assert!(
            run(&Says(None), "no, use staging", limit)
                .await
                .expect(hang)
        );
        assert!(
            !run(&Says(Some(false)), "no, use staging", limit)
                .await
                .expect(hang)
        );
        assert!(
            run(&Says(Some(true)), "use staging", limit)
                .await
                .expect(hang)
        );
        assert!(classify_with(None, "no, use staging", "no, use staging", limit).await);
    }

    #[test]
    fn voice_marker_is_owner_words_and_a_wake_is_not() {
        let voiced = "[voice note, 4 s] no, use the staging relay, not prod";
        assert_eq!(
            owner_words(voiced),
            Some("no, use the staging relay, not prod")
        );
        assert!(owner_words("Wake: task 01a2589c").is_none());
        assert!(owner_words("<reminder>\nno, stop\n</reminder>").is_none());
        assert!(owner_words("<message from=\"peer:x\">no, stop</message>").is_none());
        assert_eq!(
            owner_words("[spoken, 2 s, interrupted] stop that"),
            Some("stop that")
        );
        assert_eq!(
            owner_words("[command] never do that"),
            Some("never do that")
        );
    }
}
