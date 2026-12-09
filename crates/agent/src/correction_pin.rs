//! Owner-correction pin (01a2589c-da59).
//!
//! At round 0 the desk pins the owner's correction of the previous action as a
//! Constraints row, verbatim. A wrong pin is closed with the normal ledger
//! `close` op; this module adds no second way to drop one.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

/// Leading cues for an explicit correction when the double oracle is not loaded.
/// Matched case-insensitively at the start of the owner's words. A cue that ends
/// on a letter also requires a token boundary, so `wrong` does not match
/// `wrongfully` and `no ` does not match `nothing`. False positives are worse
/// than misses: a new request that does not lead with one of these is not a correction.
pub const CORRECTION_CUES: &[&str] = &[
    "no,",
    "no ",
    "don't",
    "do not",
    "stop ",
    "never ",
    "not that",
    "i said",
    "i didn't say",
    "that's wrong",
    "wrong",
    "instead",
];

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

/// `text` without one leading owner-channel marker (`[voice note, …]`,
/// `[spoken, …]`, `[command]`). Those markers are the owner's words arriving
/// by voice or the agent key, not harness input.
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
        || tag.len() > "command".len()
            && tag[.."command".len()].eq_ignore_ascii_case("command")
            && tag["command".len()..].starts_with(',')
        || tag.len() >= "spoken".len() && tag[.."spoken".len()].eq_ignore_ascii_case("spoken")
        || tag.len() >= "voice note".len()
            && tag[.."voice note".len()].eq_ignore_ascii_case("voice note");
    if owner { after } else { text }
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
    let lower = text.trim().to_ascii_lowercase();
    CORRECTION_CUES.iter().any(|cue| cue_at_start(&lower, cue))
}

fn cue_at_start(lower: &str, cue: &str) -> bool {
    if !lower.starts_with(cue) {
        return false;
    }
    let boundary = cue.ends_with(|c: char| !c.is_ascii_alphanumeric());
    boundary
        || lower[cue.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_leading_and_conservative() {
        assert!(explicit_correction("no, use the staging relay, not prod"));
        assert!(explicit_correction("No, stop"));
        assert!(explicit_correction("don't push that"));
        assert!(explicit_correction("do not use prod"));
        assert!(explicit_correction("stop deploying"));
        assert!(explicit_correction("never write to prod"));
        assert!(explicit_correction("not that relay"));
        assert!(explicit_correction("I said staging"));
        assert!(explicit_correction("I didn't say prod"));
        assert!(explicit_correction("that's wrong"));
        assert!(explicit_correction("wrong"));
        assert!(explicit_correction("instead use staging"));
        assert!(!explicit_correction("add a dark mode toggle"));
        assert!(!explicit_correction("nothing to change"));
        assert!(!explicit_correction("now add a toggle"));
        assert!(!explicit_correction("wrongfully accused"));
        assert!(!explicit_correction("please stop"));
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
