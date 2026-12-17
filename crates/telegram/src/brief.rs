//! "Brief me" on Telegram (248 §5.4 row 3, §9 P4): the owner sends "brief me" (text,
//! `/brief` or a voice note saying it) in the private chat; the bot answers with one
//! voice note ≤ 30 s (the overview, `voice::SynthesizeAs { OggOpus }` → `sendVoice`) and
//! the numbered list. Replies — text or voice — are split into numbered clauses
//! (`briefing::clauses`), one `briefing::Answer { item: Some(id of n) }` each, confirmed in
//! one short text (and a short voice note when the reply was one). Read-backs come back
//! as Yes / No buttons (`AnswerSource::Button`); the confirmation carries Undo while the
//! undo window is open. Owner-only, private chat only: the list names the owner's work.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use briefing::clauses::{self, Briefer, ChannelBrief, ClauseResult, Reply};
use briefing::{AnswerSource, BriefingStart, BriefingStep, BriefingSurface};
use kameo::actor::ActorRef;

use crate::api::{Button, Keyboard, MsgRef, OutFile, Target};
use crate::channel::Channel;
use crate::poll::{ChatKind, IncomingCallback, IncomingMessage, MediaKind};

/// The overview voice note's ceiling (248 §5.1).
pub const OVERVIEW_MAX_MS: u64 = 30_000;
/// `callback_data` prefix of the briefing's buttons.
const DATA: &str = "brf:";

/// Speech the briefing needs: the `voice` plugin's actors in production, a fake in tests.
#[async_trait]
pub trait Speech: Send + Sync + 'static {
    /// `voice::Transcribe`.
    async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String>;
    /// `voice::SynthesizeAs { format: OggOpus }`; `Ok(None)` when there is nothing to say.
    async fn speak_ogg(&self, text: &str) -> Result<Option<voice::Clip>, String>;
}

/// The `voice` plugin's `transcriber` and `voice` actors.
pub struct ActorSpeech;

#[async_trait]
impl Speech for ActorSpeech {
    async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String> {
        crate::channel::transcribe(path).await
    }

    async fn speak_ogg(&self, text: &str) -> Result<Option<voice::Clip>, String> {
        let tts = ActorRef::<voice::Voice>::lookup(voice::VOICE_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "voice plugin not running".to_owned())?;
        tts.ask(voice::SynthesizeAs {
            text: text.to_owned(),
            format: voice::ClipFormat::OggOpus,
        })
        .await
        .map_err(|e| e.to_string())
    }
}

/// A briefing running in one chat.
#[derive(Clone, Debug)]
pub(crate) struct Live {
    pub(crate) brief: ChannelBrief,
    /// The bot's briefing messages there (voice note, list, read-backs, confirmations):
    /// a reply to one is always for the briefing.
    pub(crate) msgs: HashSet<i64>,
}

/// A parsed `brf:` press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    /// Read-back Yes / No for list item `n`.
    ReadBack { n: u32, yes: bool },
    /// Undo the last action.
    Undo,
}

pub(crate) fn parse_press(data: &str) -> Option<Press> {
    let rest = data.strip_prefix(DATA)?;
    if rest == "u" {
        return Some(Press::Undo);
    }
    let (yn, n) = rest.split_once(':')?;
    let n = n.parse().ok()?;
    match yn {
        "y" => Some(Press::ReadBack { n, yes: true }),
        "n" => Some(Press::ReadBack { n, yes: false }),
        _ => None,
    }
}

fn read_back_keyboard(n: u32) -> Keyboard {
    Keyboard {
        rows: vec![vec![
            Button::Callback {
                text: "Yes".into(),
                data: format!("{DATA}y:{n}"),
            },
            Button::Callback {
                text: "No".into(),
                data: format!("{DATA}n:{n}"),
            },
        ]],
        force_reply: false,
    }
}

fn undo_keyboard() -> Keyboard {
    Keyboard {
        rows: vec![vec![Button::Callback {
            text: "Undo".into(),
            data: format!("{DATA}u"),
        }]],
        force_reply: false,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl Channel {
    /// Whether `m` is for the briefing; if so it was handled. Owner, private chat only.
    /// A voice note is transcribed here once; when it is not for the briefing its
    /// transcript is kept for the normal route (`take_heard`).
    pub(crate) async fn brief_intercept(self: &Arc<Self>, m: &IncomingMessage, from: u64) -> bool {
        if self.owner() != Some(from) || m.chat.kind != ChatKind::Private {
            return false;
        }
        let to = Target {
            chat: m.chat.id,
            thread: m.thread,
        };
        if let Some(cmd) = &m.command {
            if cmd.name == "brief" && !cmd.for_other_bot {
                self.brief_start(&to).await;
                return true;
            }
            return false;
        }
        let live = self.lock().briefs.get(&m.chat.id).cloned();
        let replying = m
            .reply_to
            .as_ref()
            .zip(live.as_ref())
            .is_some_and(|(r, l)| l.msgs.contains(&r.message_id));
        let text = m.text.as_deref().map(str::trim).unwrap_or("");
        let spoken = m.media.len() == 1
            && matches!(
                m.media[0].kind,
                MediaKind::Voice | MediaKind::VideoNote | MediaKind::Audio
            );
        let (said, voice) = if text.is_empty() && spoken {
            match self.brief_transcribe(m).await {
                Some(t) => (t, true),
                None => return false,
            }
        } else {
            (text.to_owned(), false)
        };
        let max = live.as_ref().map_or(0, |l| l.brief.max());
        let reply = clauses::parse(&said, max);
        if reply == Reply::BriefMe {
            self.take_heard(m);
            self.brief_start(&to).await;
            return true;
        }
        let Some(live) = live else {
            return false;
        };
        let source = if voice {
            AnswerSource::Voice
        } else {
            AnswerSource::Text
        };
        match reply {
            Reply::BriefMe => unreachable!("handled above"),
            Reply::Clauses(c) => {
                self.take_heard(m);
                let (results, step) =
                    clauses::answer_clauses(self.briefer.as_ref(), &live.brief, &c, source).await;
                self.brief_confirm(&to, &results, step.as_ref(), voice).await;
            }
            Reply::Undo => {
                self.take_heard(m);
                self.brief_undo(&to, &live).await;
            }
            Reply::Stop => {
                self.take_heard(m);
                self.brief_stop(&to, &live).await;
            }
            Reply::All => {
                self.take_heard(m);
                self.brief_note(&to, clauses::ONE_BY_ONE, None).await;
            }
            Reply::Unclear if replying => {
                self.take_heard(m);
                self.brief_note(&to, clauses::HINT, None).await;
            }
            Reply::Unclear => return false,
        }
        true
    }

    /// Downloads and transcribes the voice note; the transcript is kept by file id so
    /// the normal route does not transcribe it again.
    async fn brief_transcribe(&self, m: &IncomingMessage) -> Option<String> {
        let a = &m.media[0];
        let (bytes, _) = match self.api.download(&a.file_id, 20 * 1024 * 1024).await {
            Ok(d) => d,
            Err(e) => {
                tracing::debug!(error = %e, "briefing: voice note download failed");
                return None;
            }
        };
        let dir = self.rt.data_dir.join("telegram").join("inbox");
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            tracing::debug!(error = %e, "briefing: inbox dir");
            return None;
        }
        let path = dir.join(format!("{}.{}-voice.ogg", m.date, m.message_id));
        if let Err(e) = tokio::fs::write(&path, &bytes).await {
            tracing::debug!(error = %e, "briefing: voice note not saved");
            return None;
        }
        let heard = self.speech.transcribe(&path).await;
        let text = match &heard {
            Ok(t) => Some(t.text.clone()),
            Err(e) => {
                tracing::debug!(error = %e, "briefing: voice note not transcribed");
                None
            }
        };
        self.lock().heard.insert(a.file_id.clone(), heard);
        text
    }

    /// Drops the kept transcript of `m` (it was for the briefing).
    fn take_heard(&self, m: &IncomingMessage) {
        let mut s = self.lock();
        for a in &m.media {
            s.heard.remove(&a.file_id);
        }
    }

    /// `briefing::Start { surface: telegram }` → the overview voice note + the numbered list.
    pub(crate) async fn brief_start(self: &Arc<Self>, to: &Target) {
        let step = self
            .briefer
            .start(BriefingStart {
                surface: BriefingSurface::Telegram,
                resume: true,
                skip_overview: None,
                aec: None,
                talk: None,
            })
            .await;
        let step = match step {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "telegram: briefing start failed");
                self.brief_note(to, &format!("\u{26a0}\u{fe0f} Briefing unavailable: {e}"), None)
                    .await;
                return;
            }
        };
        let mut msgs = HashSet::new();
        let sentences = clauses::overview_sentences(&step);
        let spoken = match self.overview_clip(&sentences).await {
            Some(file) => match self.send_file(to, &file, None, None).await {
                Ok(id) => {
                    msgs.insert(id);
                    true
                }
                Err(e) => {
                    tracing::warn!(error = %e, "telegram: briefing voice note not sent");
                    false
                }
            },
            None => false,
        };
        let list = clauses::list_text(&step);
        // Without a voice note the overview rides as text above the list.
        let body = if spoken || sentences.is_empty() {
            list
        } else {
            format!("{}\n\n{list}", sentences.join(" "))
        };
        if let Ok(id) = self.send(to, &body, None, None, None).await {
            msgs.insert(id);
        }
        if let Some(r) = clauses::recap(&step) {
            self.lock().briefs.remove(&to.chat);
            tracing::debug!(recap = %r, "telegram: briefing had nothing to walk");
            return;
        }
        self.lock().briefs.insert(
            to.chat,
            Live {
                brief: ChannelBrief::new(&step),
                msgs,
            },
        );
    }

    /// The overview as an Ogg Opus voice note ≤ 30 s: sentences are dropped from the end
    /// until it fits (the list carries everything). `None` when speech is unavailable.
    async fn overview_clip(&self, sentences: &[String]) -> Option<OutFile> {
        let mut take = sentences.len();
        while take > 0 {
            let text = sentences[..take].join(" ");
            match self.speech.speak_ogg(&text).await {
                Ok(Some(c)) if c.duration_ms <= OVERVIEW_MAX_MS || take == 1 => {
                    return Some(ogg(c));
                }
                Ok(Some(_)) => take -= 1,
                Ok(None) => return None,
                Err(e) => {
                    tracing::debug!(error = %e, "telegram: briefing overview not synthesized");
                    return None;
                }
            }
        }
        None
    }

    /// One confirmation text for the clauses (Undo while the window is open), a Yes / No
    /// message per read-back, a short voice note when the reply was one, the recap at the end.
    async fn brief_confirm(
        self: &Arc<Self>,
        to: &Target,
        results: &[ClauseResult],
        step: Option<&BriefingStep>,
        voice: bool,
    ) {
        let undo_until = results.iter().filter_map(ClauseResult::undo_until_ms).max();
        let plain: Vec<ClauseResult> = results.iter().filter(|r| !r.read_back()).cloned().collect();
        if !plain.is_empty() {
            let kb = undo_until.map(|_| undo_keyboard());
            let sent = self
                .brief_note(to, &clauses::confirm_text(&plain), kb.as_ref())
                .await;
            if let (Some(id), Some(until)) = (sent, undo_until) {
                self.expire_undo(MsgRef { chat: to.chat, id }, until);
            }
        }
        for r in results.iter().filter(|r| r.read_back()) {
            self.brief_note(
                to,
                &format!("{} \u{2014} {}", r.n, r.line),
                Some(&read_back_keyboard(r.n)),
            )
            .await;
        }
        if voice {
            let said = clauses::confirm_spoken(results);
            if !said.is_empty() {
                match self.speech.speak_ogg(&said).await {
                    Ok(Some(c)) => {
                        if let Ok(id) = self.send_file(to, &ogg(c), None, None).await {
                            self.remember_msg(to.chat, id);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!(error = %e, "telegram: briefing confirmation not spoken"),
                }
            }
        }
        if let Some(step) = step {
            self.brief_maybe_end(to, step).await;
        }
    }

    /// The recap when the briefing is done; the chat forgets it.
    async fn brief_maybe_end(&self, to: &Target, step: &BriefingStep) {
        if let Some(r) = clauses::recap(step) {
            self.lock().briefs.remove(&to.chat);
            self.brief_note(to, &r, None).await;
        }
    }

    async fn brief_undo(&self, to: &Target, live: &Live) {
        match self.briefer.undo(live.brief.id.clone()).await {
            Ok(step) => {
                let line = step.state.heard.last().map_or_else(
                    || "Undone.".to_owned(),
                    |h| clauses::outcome_line(&step, &h.outcome),
                );
                self.brief_note(to, &line, None).await;
            }
            Err(e) => {
                self.brief_note(to, &format!("Nothing undone: {e}"), None)
                    .await;
            }
        }
    }

    async fn brief_stop(&self, to: &Target, live: &Live) {
        self.lock().briefs.remove(&to.chat);
        let line = match self.briefer.stop(live.brief.id.clone()).await {
            Ok(_) => "Paused. Send \u{201c}brief me\u{201d} to pick up.".to_owned(),
            Err(e) => format!("\u{26a0}\u{fe0f} {e}"),
        };
        self.brief_note(to, &line, None).await;
    }

    /// Sends a briefing message and remembers it (a reply to it is for the briefing).
    async fn brief_note(&self, to: &Target, md: &str, kb: Option<&Keyboard>) -> Option<i64> {
        match self.send(to, md, kb, None, None).await {
            Ok(id) => {
                self.remember_msg(to.chat, id);
                Some(id)
            }
            Err(e) => {
                tracing::debug!(error = %e, "telegram: briefing message not sent");
                None
            }
        }
    }

    fn remember_msg(&self, chat: i64, id: i64) {
        if let Some(l) = self.lock().briefs.get_mut(&chat) {
            l.msgs.insert(id);
        }
    }

    /// Takes the Undo button off `at` once the undo window has passed.
    fn expire_undo(self: &Arc<Self>, at: MsgRef, until_ms: u64) {
        let chan = Arc::clone(self);
        let wait = Duration::from_millis(until_ms.saturating_sub(now_ms()));
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if let Err(e) = chan.api.edit_markup(&at, None).await {
                tracing::debug!(error = %e, "telegram: undo button not removed");
            }
        });
    }

    /// A `brf:` press: owner only, on a message of the chat's running briefing.
    pub(crate) async fn brief_press(self: &Arc<Self>, cb: &IncomingCallback, p: Press) {
        if self.owner() != Some(cb.from.id) {
            return self.answer_press(&cb.id, Some("not allowed")).await;
        }
        let live = self
            .lock()
            .briefs
            .get(&cb.chat)
            .filter(|l| l.msgs.contains(&cb.message_id))
            .cloned();
        let Some(live) = live else {
            return self.answer_press(&cb.id, Some("that briefing is over")).await;
        };
        let to = Target {
            chat: cb.chat,
            thread: cb.thread,
        };
        let at = MsgRef {
            chat: cb.chat,
            id: cb.message_id,
        };
        match p {
            Press::ReadBack { n, yes } => {
                let (r, step) = clauses::press(self.briefer.as_ref(), &live.brief, n, yes).await;
                self.answer_press(&cb.id, None).await;
                let undo = r.undo_until_ms();
                let kb = undo.map(|_| undo_keyboard());
                let text = format!("{} \u{2014} {}", r.n, r.line);
                if let Err(e) = self.api.edit_rich(&at, &text, kb.as_ref()).await {
                    tracing::debug!(error = %e, "telegram: read-back not finalised");
                }
                if let Some(until) = undo {
                    self.expire_undo(at, until);
                }
                if let Some(step) = step {
                    self.brief_maybe_end(&to, &step).await;
                }
            }
            Press::Undo => {
                self.answer_press(&cb.id, None).await;
                if let Err(e) = self.api.edit_markup(&at, None).await {
                    tracing::debug!(error = %e, "telegram: undo button not removed");
                }
                self.brief_undo(&to, &live).await;
            }
        }
    }

    async fn answer_press(&self, id: &str, toast: Option<&str>) {
        if let Err(e) = self.api.answer_callback(id, toast).await {
            tracing::debug!(error = %e, "telegram answerCallbackQuery failed");
        }
    }
}

/// `sendVoice` takes `audio/ogg`; the clip's mime carries `; codecs=opus`.
fn ogg(c: voice::Clip) -> OutFile {
    OutFile {
        name: "briefing.ogg".to_owned(),
        mime: "audio/ogg".to_owned(),
        bytes: c.bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_round_trip_their_data() {
        let kb = read_back_keyboard(3);
        let datas: Vec<&str> = kb.rows[0]
            .iter()
            .map(|b| match b {
                Button::Callback { data, .. } => data.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(
            datas.iter().map(|d| parse_press(d)).collect::<Vec<_>>(),
            vec![
                Some(Press::ReadBack { n: 3, yes: true }),
                Some(Press::ReadBack { n: 3, yes: false })
            ]
        );
        assert_eq!(parse_press("brf:u"), Some(Press::Undo));
        assert_eq!(parse_press("brf:x:1"), None);
        assert_eq!(parse_press("ap:1"), None);
    }
}
