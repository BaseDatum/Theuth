//! Responder mode (248 contract §7): a talk whose turns are answered by the briefing engine
//! instead of the session's model. Talk keeps the audio, the VAD/turn end, barge-in, the
//! heard-prefix ledger and TTS; the briefing decides what is said next.
//!
//! [`BriefingPort`] is the seam to the [`briefing::BRIEFING_ACTOR`] (a fake in tests);
//! [`Responder`] tracks which briefing utterance each ledger sentence belongs to so the
//! briefing hears `Heard { seq }` when an utterance finished playing.

use std::sync::Arc;

use briefing::{
    BriefingAnswer, BriefingId, BriefingStart, BriefingState, BriefingStatus, BriefingStep,
    BriefingUtterance,
};
use kameo::actor::ActorRef;

use crate::policy::Policy;

/// What produces the talk's next utterance instead of the session's turn (contract §7).
/// Wire: `{"kind":"briefing","id":"brf_…"}`.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TalkResponder {
    /// The briefing `id` answers each turn.
    Briefing {
        /// `BriefingId`, `"brf_<ulid>"`.
        id: String,
    },
}

/// The briefing engine as Talk calls it (contract §3). Production: [`ActorPort`].
#[async_trait::async_trait]
pub trait BriefingPort: Send + Sync + 'static {
    /// `briefing::Start`.
    async fn start(&self, start: BriefingStart) -> Result<BriefingStep, String>;
    /// `briefing::Next`.
    async fn next(&self, id: &BriefingId) -> Result<BriefingStep, String>;
    /// `briefing::Answer`.
    async fn answer(&self, answer: BriefingAnswer) -> Result<BriefingStep, String>;
    /// `briefing::Stop`.
    async fn stop(&self, id: &BriefingId) -> Result<BriefingState, String>;
    /// `briefing::State`.
    async fn state(&self, id: &BriefingId) -> Result<Option<BriefingState>, String>;
    /// `briefing::Heard`.
    async fn heard(&self, id: &BriefingId, seq: u32) -> Result<(), String>;
}

/// [`BriefingPort`] over the registered [`briefing::BRIEFING_ACTOR`].
pub struct ActorPort;

fn actor() -> Result<ActorRef<briefing::Briefing>, String> {
    ActorRef::lookup(briefing::BRIEFING_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| "briefing is not running".to_owned())
}

#[async_trait::async_trait]
impl BriefingPort for ActorPort {
    async fn start(&self, start: BriefingStart) -> Result<BriefingStep, String> {
        actor()?
            .ask(briefing::Start(start))
            .await
            .map_err(|e| e.to_string())
    }
    async fn next(&self, id: &BriefingId) -> Result<BriefingStep, String> {
        let m = briefing::Next { id: id.clone() };
        actor()?.ask(m).await.map_err(|e| e.to_string())
    }
    async fn answer(&self, answer: BriefingAnswer) -> Result<BriefingStep, String> {
        actor()?
            .ask(briefing::Answer(answer))
            .await
            .map_err(|e| e.to_string())
    }
    async fn stop(&self, id: &BriefingId) -> Result<BriefingState, String> {
        let m = briefing::Stop { id: id.clone() };
        actor()?.ask(m).await.map_err(|e| e.to_string())
    }
    async fn state(&self, id: &BriefingId) -> Result<Option<BriefingState>, String> {
        let m = briefing::State {
            id: Some(id.clone()),
        };
        actor()?.ask(m).await.map_err(|e| e.to_string())
    }
    async fn heard(&self, id: &BriefingId, seq: u32) -> Result<(), String> {
        let m = briefing::Heard {
            id: id.clone(),
            seq,
        };
        actor()?.ask(m).await.map_err(|e| e.to_string())
    }
}

/// The production port.
pub fn actor_port() -> Arc<dyn BriefingPort> {
    Arc::new(ActorPort)
}

/// One briefing utterance on the ledger: sentences `from..to`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Play {
    seq: u32,
    from: usize,
    to: usize,
    expects_answer: bool,
}

/// What [`Responder::settle`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settled {
    /// Utterances heard in full: `briefing::Heard { seq }` for each.
    pub heard: Vec<u32>,
    /// Everything said has finished playing and the last utterance asks nothing: time for `Next`.
    pub idle: bool,
}

/// What [`Responder::follow`] found in the briefing's state that Talk did not cause itself
/// (an answer, undo or pause from a screen, the phone's buttons, another client).
#[derive(Debug, Default, PartialEq)]
pub struct Followed {
    /// Cut what is still playing first: the briefing moved on (an answer Talk did not send) or
    /// paused elsewhere — what plays now is stale.
    pub hush: bool,
    /// Said since Talk last looked: speak these, in order.
    pub say: Vec<BriefingUtterance>,
}

/// A talk in responder mode.
#[derive(Debug)]
pub struct Responder {
    /// The briefing answering the turns.
    pub id: BriefingId,
    /// The briefing's status after its newest step.
    pub status: BriefingStatus,
    /// Push-to-talk: the mic is heard only while the voice key is held (no echo cancellation, §5.7).
    pub push_to_talk: bool,
    plays: Vec<Play>,
    /// Newest `said` seq Talk has seen (spoken or passed over); later ones are new.
    seen_seq: Option<u32>,
    /// `heard.len()` Talk has seen; entries past it are answers Talk did not send.
    seen_heard: usize,
}

/// Cut the briefing's speech: drop every queued or playing sentence (never heard, so never
/// `Heard`) — the "cut elsewhere" path of the policy. Used when the briefing moved on or paused
/// from another surface, and when the talk leaves the briefing.
pub fn hush(
    policy: &mut Policy,
    r: Option<&mut Responder>,
    now: std::time::Instant,
) -> Vec<crate::policy::Action> {
    if let Some(r) = r {
        r.cut();
    }
    policy.step(crate::policy::Input::TurnFinished("cancelled".into()), now)
}

impl Responder {
    /// Responding for `id`; `push_to_talk` when the talk has no echo cancellation.
    pub fn new(id: BriefingId, push_to_talk: bool) -> Self {
        Self {
            id,
            status: BriefingStatus::Running,
            push_to_talk,
            plays: Vec::new(),
            seen_seq: None,
            seen_heard: 0,
        }
    }

    /// Everything in `state` is known to Talk (its own step, or what it attached to).
    pub fn seen(&mut self, state: &BriefingState) {
        if let Some(u) = state.said.last() {
            self.seen_seq = Some(self.seen_seq.map_or(u.seq, |s| s.max(u.seq)));
        }
        self.seen_heard = self.seen_heard.max(state.heard.len());
    }

    /// Catch up with `state` after a briefing event: what was said that Talk has not spoken,
    /// and whether to cut what plays first. Marks it all seen and takes the new status.
    pub fn follow(&mut self, state: &BriefingState) -> Followed {
        let answered_elsewhere = state
            .heard
            .iter()
            .skip(self.seen_heard)
            .any(|h| !matches!(h.outcome, briefing::AnswerOutcome::Ignored { .. }));
        let paused_elsewhere =
            self.status != BriefingStatus::Paused && matches!(state.status, BriefingStatus::Paused);
        let say = state
            .said
            .iter()
            .filter(|u| self.seen_seq.is_none_or(|s| u.seq > s))
            .cloned()
            .collect();
        self.seen(state);
        self.status = state.status;
        Followed {
            hush: answered_elsewhere || paused_elsewhere,
            say,
        }
    }

    /// The briefing ended or paused and nothing of it is left to hear: back to the session.
    pub fn finished(&self) -> bool {
        matches!(self.status, BriefingStatus::Done | BriefingStatus::Paused)
            && self.plays.is_empty()
    }

    /// A submit reset the ledger: what was still playing was cut, never heard.
    pub fn cut(&mut self) {
        self.plays.clear();
    }

    /// Speak `utterances` through `policy` (one `Announce` per sentence, earcons skipped:
    /// the server sink has no tone) and remember which ledger sentences each one is.
    pub fn say(
        &mut self,
        policy: &mut Policy,
        utterances: &[BriefingUtterance],
        now: std::time::Instant,
    ) -> Vec<crate::policy::Action> {
        let mut out = Vec::new();
        for u in utterances {
            let from = policy.ledger.sentences.len();
            for s in &u.sentences {
                out.extend(policy.step(crate::policy::Input::Announce(s.text.clone()), now));
            }
            let to = policy.ledger.sentences.len();
            if to > from {
                self.plays.push(Play {
                    seq: u.seq,
                    from,
                    to,
                    expects_answer: u.expects_answer,
                });
            }
            self.seen_seq = Some(self.seen_seq.map_or(u.seq, |s| s.max(u.seq)));
        }
        out
    }

    /// Take every leading utterance that finished playing; see [`Settled`].
    pub fn settle(&mut self, policy: &Policy) -> Settled {
        let mut done = Settled::default();
        let mut last = None;
        while let Some(p) = self.plays.first() {
            let Some(heard) = policy.settled(p.from..p.to) else {
                break;
            };
            if heard {
                done.heard.push(p.seq);
            }
            last = Some(self.plays.remove(0));
        }
        done.idle = self.plays.is_empty()
            && self.status == BriefingStatus::Running
            && last.is_some_and(|p| !p.expects_answer);
        done
    }
}

/// Lowercase words of `text` without the `[spoken, N s]` marker and punctuation.
fn words(text: &str) -> Vec<String> {
    strip_marker(text)
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The transcript of a submitted turn: `[spoken, N s] text` → `text`.
pub fn strip_marker(text: &str) -> &str {
    match text.strip_prefix("[spoken") {
        Some(rest) => rest.split_once(']').map_or(text, |(_, t)| t.trim_start()),
        None => text,
    }
}

/// "brief me" said in any talk (contract §7): the exact phrase after normalisation.
pub fn is_brief_me(text: &str) -> bool {
    words(text) == ["brief", "me"]
}

/// "stop" ends responder mode even when the briefing heard something else.
pub fn is_stop(text: &str) -> bool {
    matches!(words(text).as_slice(), [w] if w == "stop")
        || words(text) == ["stop", "the", "briefing"]
        || words(text) == ["stop", "briefing"]
}

/// Utterances of `state` not yet answered: every `said` after the last answer's `after_seq`
/// (what a talk attaching to a running briefing speaks first).
pub fn unanswered(state: &BriefingState) -> Vec<BriefingUtterance> {
    let after = state.heard.iter().map(|h| h.after_seq).max();
    state
        .said
        .iter()
        .filter(|u| after.is_none_or(|a| u.seq > a))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use briefing::{BriefingSentence, UtteranceKind};
    use voice::SpeechId;

    use super::*;
    use crate::policy::{Action, Input};
    use crate::{Sink, TalkConfig};

    fn utt(seq: u32, texts: &[&str], expects_answer: bool) -> BriefingUtterance {
        BriefingUtterance {
            seq,
            kind: UtteranceKind::Item,
            item: None,
            sentences: texts
                .iter()
                .map(|t| BriefingSentence {
                    text: (*t).to_owned(),
                    refs: Vec::new(),
                    item: None,
                })
                .collect(),
            earcon: None,
            expects_answer,
            labels: Vec::new(),
            words: 0,
            polished: false,
        }
    }

    fn speak_all(p: &mut Policy, actions: &[Action]) -> Vec<SpeechId> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    p.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .collect()
    }

    fn heard(after_seq: u32, outcome: briefing::AnswerOutcome) -> briefing::BriefingHeard {
        briefing::BriefingHeard {
            after_seq,
            transcript: "allow".into(),
            answer: None,
            outcome,
            at_ms: 0,
        }
    }

    fn state(
        status: BriefingStatus,
        said: Vec<BriefingUtterance>,
        heard: Vec<briefing::BriefingHeard>,
    ) -> BriefingState {
        BriefingState {
            id: BriefingId("brf_1".into()),
            surface: briefing::BriefingSurface::Desktop,
            status,
            started_ms: 0,
            cursor: 0,
            items: Vec::new(),
            said,
            heard,
            undo_until_ms: None,
            recap: None,
            push_to_talk: false,
        }
    }

    /// An answer Talk did not send (a chip on the panel, the phone's skip) makes Talk
    /// speak what the briefing said since, once, after cutting the stale item; an ignored one
    /// (echo, unclear) cuts nothing; a pause elsewhere cuts too.
    #[test]
    fn follow_speaks_what_was_said_elsewhere_once_and_cuts_on_a_screen_answer() {
        let item = utt(
            0,
            &["Build fixer wants to delete the target folder. Allow or deny?"],
            true,
        );
        let mut r = Responder::new(BriefingId("brf_1".into()), false);
        r.seen(&state(
            BriefingStatus::Running,
            vec![item.clone()],
            Vec::new(),
        ));

        let ignored = heard(
            0,
            briefing::AnswerOutcome::Ignored {
                reason: "unclear".into(),
            },
        );
        let f = r.follow(&state(
            BriefingStatus::Running,
            vec![item.clone()],
            vec![ignored.clone()],
        ));
        assert_eq!(f, Followed::default(), "nothing new, nothing to cut");

        let acted = heard(
            0,
            briefing::AnswerOutcome::Acted {
                action: "allow".into(),
                undo_until_ms: 5_000,
            },
        );
        let after = state(
            BriefingStatus::Running,
            vec![
                item.clone(),
                utt(1, &["Allowed."], false),
                utt(2, &["Item two?"], true),
            ],
            vec![ignored, acted],
        );
        let f = r.follow(&after);
        assert!(
            f.hush,
            "an answer from the screen cuts the item still playing"
        );
        assert_eq!(f.say.iter().map(|u| u.seq).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(
            r.follow(&after),
            Followed::default(),
            "every event of one answer speaks it once"
        );

        let mut paused = after.clone();
        paused.status = BriefingStatus::Paused;
        assert_eq!(
            r.follow(&paused),
            Followed {
                hush: true,
                say: Vec::new()
            },
            "paused on the screen: cut"
        );
        assert_eq!(r.status, BriefingStatus::Paused);
    }

    /// What Talk said from its own step is never said again when the step's events arrive.
    #[test]
    fn its_own_step_is_not_followed_again() {
        let mut p = Policy::new(TalkConfig::default(), Sink::Device);
        let _ = p.start();
        let mut r = Responder::new(BriefingId("brf_1".into()), false);
        let step = state(
            BriefingStatus::Running,
            vec![utt(0, &["Overview."], true), utt(1, &["Allowed."], false)],
            vec![heard(0, briefing::AnswerOutcome::Moved)],
        );
        let _ = r.say(&mut p, &step.said, Instant::now());
        r.seen(&step);
        assert_eq!(r.follow(&step), Followed::default());
    }

    /// Cutting drops the sentence playing and the ones queued; none of it is heard.
    #[test]
    fn hush_stops_what_plays_and_it_is_never_heard() {
        let mut p = Policy::new(TalkConfig::default(), Sink::Device);
        let _ = p.start();
        let mut r = Responder::new(BriefingId("brf_1".into()), false);
        let t0 = Instant::now();
        let a = r.say(
            &mut p,
            &[utt(
                0,
                &[
                    "Build fixer wants to delete the target folder.",
                    "Allow or deny?",
                ],
                true,
            )],
            t0,
        );
        let ids = speak_all(&mut p, &a);
        let _ = p.step(Input::SpeechStarted(ids[0]), t0);
        let cut = hush(&mut p, Some(&mut r), t0 + Duration::from_millis(300));
        assert!(cut.contains(&Action::StopSpeech), "{cut:?}");
        // The voice actor reports the stop; the sentence still ends unheard.
        let _ = p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: false,
            },
            t0 + Duration::from_millis(320),
        );
        assert_eq!(r.settle(&p), Settled::default());
    }

    #[test]
    fn brief_me_is_the_exact_phrase_after_normalisation() {
        assert!(is_brief_me("[spoken, 1 s] Brief me."));
        assert!(is_brief_me("brief me!"));
        assert!(!is_brief_me(
            "[spoken, 2 s] can you brief me on the release"
        ));
        assert!(!is_brief_me("briefing"));
        assert!(is_stop("[spoken, 1 s] Stop."));
        assert!(!is_stop("don't stop"));
        assert_eq!(
            strip_marker("[spoken, 3 s, interrupted] allow it"),
            "allow it"
        );
        assert_eq!(strip_marker("allow"), "allow");
    }

    /// An utterance is `Heard` once all its sentences played (device sink); the briefing
    /// is idle (→ `Next`) when the last one asked nothing.
    #[test]
    fn settle_reports_heard_utterances_in_order_then_idle() {
        let mut p = Policy::new(TalkConfig::default(), Sink::Device);
        let _ = p.start();
        let mut r = Responder::new(BriefingId("brf_1".into()), false);
        let t0 = Instant::now();
        let a = r.say(
            &mut p,
            &[
                utt(4, &["Allowed."], false),
                utt(5, &["Next one.", "Skip or later?"], true),
            ],
            t0,
        );
        let ids = speak_all(&mut p, &a);
        assert_eq!(ids.len(), 3);
        assert_eq!(r.settle(&p), Settled::default(), "nothing played yet");
        let _ = p.step(Input::SpeechStarted(ids[0]), t0);
        let _ = p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            t0 + Duration::from_millis(500),
        );
        assert_eq!(
            r.settle(&p),
            Settled {
                heard: vec![4],
                idle: false
            }
        );
        for id in &ids[1..] {
            let _ = p.step(Input::SpeechStarted(*id), t0);
            let _ = p.step(
                Input::SpeechFinished {
                    speech: *id,
                    done: true,
                },
                t0 + Duration::from_secs(1),
            );
        }
        // The item asks a question: heard, but not idle.
        assert_eq!(
            r.settle(&p),
            Settled {
                heard: vec![5],
                idle: false
            }
        );

        let a = r.say(&mut p, &[utt(6, &["Later, tomorrow."], false)], t0);
        let ids = speak_all(&mut p, &a);
        let _ = p.step(Input::SpeechStarted(ids[0]), t0);
        let _ = p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: false,
            },
            t0 + Duration::from_secs(2),
        );
        // Cut short: not heard, but the briefing may move on.
        assert_eq!(
            r.settle(&p),
            Settled {
                heard: vec![],
                idle: true
            }
        );
    }

    #[test]
    fn attaching_speaks_only_what_follows_the_last_answer() {
        let state = BriefingState {
            id: BriefingId("brf_1".into()),
            surface: briefing::BriefingSurface::Desktop,
            status: BriefingStatus::Running,
            started_ms: 0,
            cursor: 1,
            items: Vec::new(),
            said: vec![
                utt(0, &["Overview."], true),
                utt(1, &["Allowed."], false),
                utt(2, &["Item two?"], true),
            ],
            heard: vec![briefing::BriefingHeard {
                after_seq: 0,
                transcript: "allow".into(),
                answer: None,
                outcome: briefing::AnswerOutcome::Moved,
                at_ms: 0,
            }],
            undo_until_ms: None,
            recap: None,
            push_to_talk: false,
        };
        let seqs: Vec<u32> = unanswered(&state).iter().map(|u| u.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
    }
}
