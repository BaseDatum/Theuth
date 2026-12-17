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
                self.brief_confirm(&to, &results, step.as_ref(), voice)
                    .await;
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
                self.brief_note(
                    to,
                    &format!("\u{26a0}\u{fe0f} Briefing unavailable: {e}"),
                    None,
                )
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
                    Err(e) => {
                        tracing::debug!(error = %e, "telegram: briefing confirmation not spoken")
                    }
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
            return self
                .answer_press(&cb.id, Some("that briefing is over"))
                .await;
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
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use briefing::clauses::fake::FakeBriefer;
    use parking_lot::Mutex;

    use super::*;
    use crate::api::mock::Call;
    use crate::channel::tests::{
        FRIEND, Fixture, GROUP, OWNER, PortCall, fixture, group, msg, private,
    };
    use crate::poll::{Media, ReplyRef};

    /// Scripted speech: transcripts by file bytes, clips that say what they were asked.
    #[derive(Default)]
    pub(crate) struct FakeSpeech {
        on: AtomicBool,
        by_bytes: Mutex<HashMap<Vec<u8>, String>>,
        spoken: Mutex<Vec<String>>,
        pub(crate) transcribed: AtomicUsize,
        /// Clip length per word (default 400 ms).
        pub(crate) ms_per_word: Mutex<Option<u64>>,
    }

    impl FakeSpeech {
        /// The voice plugin is "running" (off by default, like the other channel tests).
        pub(crate) fn enable(&self) {
            self.on.store(true, Ordering::SeqCst);
        }
        /// A file with exactly `bytes` transcribes to `text`.
        pub(crate) fn hear(&self, bytes: &[u8], text: &str) {
            self.by_bytes.lock().insert(bytes.to_vec(), text.to_owned());
        }
        pub(crate) fn spoken(&self) -> Vec<String> {
            self.spoken.lock().clone()
        }
    }

    #[async_trait]
    impl Speech for FakeSpeech {
        async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String> {
            if !self.on.load(Ordering::SeqCst) {
                return Err("voice plugin not running".into());
            }
            self.transcribed.fetch_add(1, Ordering::SeqCst);
            let bytes = tokio::fs::read(path).await.map_err(|e| e.to_string())?;
            let text = self
                .by_bytes
                .lock()
                .get(&bytes)
                .cloned()
                .unwrap_or_default();
            Ok(voice::Transcript {
                text,
                duration_ms: 2_000,
            })
        }

        async fn speak_ogg(&self, text: &str) -> Result<Option<voice::Clip>, String> {
            if !self.on.load(Ordering::SeqCst) {
                return Err("voice plugin not running".into());
            }
            self.spoken.lock().push(text.to_owned());
            let per = self.ms_per_word.lock().unwrap_or(400);
            let words = u64::try_from(text.split_whitespace().count()).unwrap_or(0);
            Ok(Some(voice::Clip {
                bytes: [b"OggS ".as_slice(), text.as_bytes()].concat(),
                mime: "audio/ogg; codecs=opus",
                duration_ms: words * per,
                waveform: None,
            }))
        }
    }

    pub(crate) fn fake_briefer() -> FakeBriefer {
        FakeBriefer::demo()
    }

    const CHAT: i64 = OWNER as i64;

    fn voice_note(file_id: &str) -> IncomingMessage {
        let mut m = msg(private(OWNER), OWNER, None, "");
        m.text = None;
        m.media = vec![Media {
            kind: MediaKind::Voice,
            file_id: file_id.into(),
            file_name: None,
            mime: Some("audio/ogg".into()),
            size: Some(32),
            duration_ms: Some(2_000),
            emoji: None,
        }];
        m
    }

    fn rich(calls: &[Call]) -> Vec<(String, Option<Keyboard>)> {
        calls
            .iter()
            .filter_map(|c| match c {
                Call::SendRich { md, markup, .. } => Some((md.clone(), markup.clone())),
                _ => None,
            })
            .collect()
    }

    fn voices(calls: &[Call]) -> Vec<String> {
        calls
            .iter()
            .filter_map(|c| match c {
                Call::SendFile {
                    name, mime, bytes, ..
                } => {
                    assert_eq!(
                        (name.as_str(), mime.as_str()),
                        ("briefing.ogg", "audio/ogg")
                    );
                    Some(String::from_utf8_lossy(&bytes[5..]).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    fn newest_msg(f: &Fixture) -> i64 {
        *f.chan.lock().briefs[&CHAT].msgs.iter().max().unwrap()
    }

    async fn started(f: &Fixture) {
        f.speech.enable();
        f.inbound(msg(private(OWNER), OWNER, None, "Brief me"))
            .await;
        f.api.take_calls();
    }

    #[tokio::test]
    async fn brief_me_sends_one_voice_note_then_the_numbered_list() {
        let f = fixture(false);
        f.speech.enable();
        f.inbound(msg(private(OWNER), OWNER, None, "brief me"))
            .await;
        let calls = f.api.take_calls();
        let first_send = calls
            .iter()
            .position(|c| matches!(c, Call::SendFile { .. } | Call::SendRich { .. }))
            .unwrap();
        assert!(
            matches!(calls[first_send], Call::SendFile { .. }),
            "voice note first: {calls:?}"
        );
        let said = voices(&calls);
        assert_eq!(said.len(), 1);
        assert!(said[0].starts_with("4 things need you."), "{said:?}");
        let list = rich(&calls);
        assert_eq!(list.len(), 1);
        assert!(
            list[0].0.starts_with(
                "1. Build fixer \u{2014} run cargo clean (allow / deny)\n\
                 2. Migration writer \u{2014} which profile? (release / debug / later)\n\
                 3. Build fixer \u{2014} delete the target folder (allow / deny)\n\
                 4. Channel setup \u{2014} a secret \u{2014} needs your screen\n"
            ),
            "{}",
            list[0].0
        );
        assert_eq!(f.brief.log(), vec!["start surface=Telegram"]);
        assert!(f.stub.calls().is_empty(), "nothing reached an agent");
    }

    #[tokio::test]
    async fn the_overview_voice_note_is_cut_to_30_seconds() {
        let f = fixture(false);
        *f.speech.ms_per_word.lock() = Some(1_500);
        started(&f).await;
        let spoken = f.speech.spoken();
        let sent = spoken.last().unwrap();
        let words = u64::try_from(sent.split_whitespace().count()).unwrap();
        assert!(words * 1_500 <= OVERVIEW_MAX_MS, "{sent}");
        assert!(
            spoken.len() > 1,
            "longer versions were tried first: {spoken:?}"
        );
    }

    #[tokio::test]
    async fn a_voice_reply_answers_each_numbered_item_and_confirms_in_text_and_voice() {
        let f = fixture(false);
        started(&f).await;
        let ogg = b"OggS fixture: one allow two later".to_vec();
        f.api
            .set_download("v2", ogg.clone(), Some("voice/file_2.oga"));
        f.speech.hear(&ogg, "one allow two later");
        f.inbound(voice_note("v2")).await;
        assert_eq!(
            f.brief.performed(),
            vec![
                ("approval:1".to_owned(), "allow".to_owned()),
                ("ask:2".to_owned(), "later".to_owned())
            ]
        );
        let calls = f.api.take_calls();
        let sent = rich(&calls);
        assert_eq!(sent[0].0, "1 \u{2014} Allowed.\n2 \u{2014} Later.");
        assert_eq!(
            sent[0].1,
            Some(undo_keyboard()),
            "Undo while the window is open"
        );
        assert_eq!(voices(&calls), vec!["1: Allowed. 2: Later."]);
        assert!(
            f.brief
                .log()
                .iter()
                .any(|l| l.contains("item=approval:1 source=Voice"))
        );
        assert!(
            f.stub.calls().is_empty(),
            "the voice note did not reach an agent"
        );
        assert_eq!(f.speech.transcribed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_read_back_arrives_as_buttons_and_yes_acts() {
        let f = fixture(false);
        started(&f).await;
        f.inbound(msg(private(OWNER), OWNER, None, "3 allow")).await;
        assert!(f.brief.performed().is_empty(), "nothing before the yes");
        let sent = rich(&f.api.take_calls());
        assert_eq!(
            sent,
            vec![(
                "3 \u{2014} Build fixer \u{2014} delete the target folder \u{2014} allow, right?"
                    .to_owned(),
                Some(read_back_keyboard(3))
            )]
        );
        let at = newest_msg(&f);
        f.press(FRIEND, CHAT, None, at, "brf:y:3").await;
        assert!(f.brief.performed().is_empty(), "only the owner presses");
        f.press(OWNER, CHAT, None, at, "brf:y:3").await;
        assert_eq!(
            f.brief.performed(),
            vec![("approval:3".to_owned(), "allow".to_owned())]
        );
        let calls = f.api.take_calls();
        assert!(
            calls.contains(&Call::EditRich {
                at: MsgRef { chat: CHAT, id: at },
                md: "3 \u{2014} Allowed.".into(),
                markup: None,
            }),
            "{calls:?}"
        );
        assert!(
            f.brief
                .log()
                .iter()
                .any(|l| l.contains("source=Button label=Some(\"yes\")"))
        );
    }

    #[tokio::test]
    async fn undo_button_reverts_the_last_action() {
        let f = fixture(false);
        started(&f).await;
        f.inbound(msg(private(OWNER), OWNER, None, "1 allow")).await;
        f.api.take_calls();
        let at = newest_msg(&f);
        f.press(OWNER, CHAT, None, at, "brf:u").await;
        assert_eq!(
            f.brief.performed(),
            vec![
                ("approval:1".to_owned(), "allow".to_owned()),
                ("approval:1".to_owned(), "undo allow".to_owned())
            ]
        );
        let calls = f.api.take_calls();
        assert!(calls.contains(&Call::EditMarkup {
            at: MsgRef { chat: CHAT, id: at },
            markup: None
        }));
        assert_eq!(rich(&calls)[0].0, "Undone.");
    }

    #[tokio::test]
    async fn allow_all_is_refused_and_unnumbered_text_still_reaches_the_agent() {
        let f = fixture(false);
        started(&f).await;
        f.inbound(msg(private(OWNER), OWNER, None, "allow all"))
            .await;
        assert_eq!(rich(&f.api.take_calls())[0].0, clauses::ONE_BY_ONE);
        f.inbound(msg(
            private(OWNER),
            OWNER,
            None,
            "use 2 threads for the build",
        ))
        .await;
        assert!(matches!(
            f.stub.calls().as_slice(),
            [PortCall::SendInput(_, t, _)] if t == "use 2 threads for the build"
        ));
        assert!(f.brief.performed().is_empty());
    }

    #[tokio::test]
    async fn a_reply_to_the_list_that_is_not_numbered_gets_the_hint() {
        let f = fixture(false);
        started(&f).await;
        let list = newest_msg(&f);
        let mut m = msg(private(OWNER), OWNER, None, "hmm not sure");
        m.reply_to = Some(ReplyRef {
            message_id: list,
            from_bot: true,
            text: None,
        });
        f.inbound(m).await;
        assert_eq!(rich(&f.api.take_calls())[0].0, clauses::HINT);
        assert!(f.stub.calls().is_empty());
    }

    #[tokio::test]
    async fn only_the_owner_in_the_private_chat_is_briefed() {
        let f = fixture(false);
        f.speech.enable();
        f.inbound(msg(private(FRIEND), FRIEND, None, "brief me"))
            .await;
        f.inbound(msg(group(GROUP), OWNER, None, "brief me @theuth_bot"))
            .await;
        assert!(f.brief.log().is_empty());
        assert_eq!(f.stub.calls().len(), 2, "both went to agents as usual");
    }

    #[tokio::test]
    async fn a_voice_note_not_for_the_briefing_is_transcribed_once_and_reaches_the_agent() {
        let f = fixture(false);
        f.speech.enable();
        let ogg = b"OggS remind me".to_vec();
        f.api
            .set_download("v9", ogg.clone(), Some("voice/file_9.oga"));
        f.speech.hear(&ogg, "remind me to buy milk");
        f.inbound(voice_note("v9")).await;
        assert!(matches!(
            f.stub.calls().as_slice(),
            [PortCall::SendInput(_, t, _)] if t == "[voice note, 2 s] remind me to buy milk"
        ));
        assert_eq!(f.speech.transcribed.load(Ordering::SeqCst), 1);
        assert!(f.brief.log().is_empty());
    }

    #[tokio::test]
    async fn slash_brief_starts_and_stop_pauses() {
        let f = fixture(false);
        f.speech.enable();
        f.inbound(msg(private(OWNER), OWNER, None, "/brief")).await;
        f.inbound(msg(private(OWNER), OWNER, None, "stop")).await;
        assert_eq!(
            f.brief.log(),
            vec!["start surface=Telegram", "stop brf_fake"]
        );
        assert!(f.chan.lock().briefs.is_empty());
        assert!(f.stub.calls().is_empty());
    }

    /// 248 P4 proof: a Telegram voice-note round trip against a fake Bot API (wiremock):
    /// real `getUpdates` JSON in through `poll::classify`, real HTTP out through `Api`.
    /// With `BRIEFME_PROOF_OUT=<file>` the request/response sequence is written there.
    #[tokio::test]
    async fn proof_voice_note_round_trip_against_a_fake_bot_api() {
        use std::fmt::Write as _;
        use std::sync::atomic::AtomicI64;

        use serde_json::{Value, json};
        use wiremock::matchers::{path, path_regex};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        use crate::TelegramConfig;
        use crate::api::Api;
        use crate::channel::tests::fixture_on;
        use crate::poll::{self, Incoming};

        const TOKEN: &str = "123:TEST";
        const OGG: &[u8] = b"OggS\0fixture voice note: one allow two later";

        struct Bot {
            next: AtomicI64,
        }
        impl Respond for Bot {
            fn respond(&self, req: &Request) -> ResponseTemplate {
                let method = req.url.path().rsplit('/').next().unwrap_or("");
                let result = match method {
                    "getFile" => json!({
                        "file_id": "voice-1", "file_unique_id": "vu1",
                        "file_size": OGG.len(), "file_path": "voice/file_1.oga"
                    }),
                    "sendVoice" | "sendRichMessage" | "sendMessage" | "editMessageText" => json!({
                        "message_id": self.next.fetch_add(1, Ordering::SeqCst), "date": 1_700_000_000,
                        "chat": { "id": CHAT, "type": "private", "first_name": "Owner" }
                    }),
                    _ => json!(true),
                };
                ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": result }))
            }
        }

        let server = MockServer::start().await;
        Mock::given(path_regex(r"^/bot[^/]+/[A-Za-z]+$"))
            .respond_with(Bot {
                next: AtomicI64::new(500),
            })
            .mount(&server)
            .await;
        Mock::given(path(format!("/file/bot{TOKEN}/voice/file_1.oga")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(OGG.to_vec()))
            .mount(&server)
            .await;
        let api = Arc::new(Api::new(TOKEN, Some(&server.uri())).unwrap());
        let f = fixture_on(TelegramConfig::default(), false, Some(api));
        f.speech.enable();
        f.speech.hear(OGG, "one allow two later");
        let me = f.chan.identity.get().unwrap().clone();

        let owner = json!({ "id": OWNER, "is_bot": false, "first_name": "Owner" });
        let chat = json!({ "id": CHAT, "type": "private", "first_name": "Owner" });
        let mut log = String::new();
        let mut seen = 0;
        let describe = |req: &Request| -> String {
            let method = req.url.path().rsplit('/').next().unwrap_or("").to_owned();
            let ct = req
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            if req.url.path().starts_with("/file/") {
                return format!(
                    "GET {} (file download, {} bytes)",
                    req.url.path(),
                    OGG.len()
                );
            }
            if ct.starts_with("multipart/form-data") {
                let boundary = ct.split("boundary=").nth(1).unwrap_or("").trim_matches('"');
                let text = String::from_utf8_lossy(&req.body);
                let parts: Vec<String> = text
                    .split(&format!("--{boundary}"))
                    .filter_map(|part| {
                        let (head, val) = part.split_once("\r\n\r\n")?;
                        let name = head.split("name=\"").nth(1)?.split('"').next()?;
                        let val = val.trim_end_matches("\r\n");
                        Some(if head.contains("filename=") {
                            format!("{name}=<file {} bytes: {:?}>", val.len(), val)
                        } else {
                            format!("{name}={val}")
                        })
                    })
                    .collect();
                return format!("POST {method} multipart {{ {} }}", parts.join(", "));
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            format!("POST {method} {body}")
        };
        let mut step = async |log: &mut String, title: &str, update: Value| {
            let u: tgbot::types::Update = serde_json::from_value(update.clone()).unwrap();
            writeln!(log, "\n== {title}\n<- update {update}").unwrap();
            f.incoming(poll::classify(&u, &me)).await;
            let reqs = server.received_requests().await.unwrap();
            for r in &reqs[seen..] {
                writeln!(log, "-> {}", describe(r)).unwrap();
            }
            seen = reqs.len();
        };

        step(
            &mut log,
            "owner sends \"brief me\"",
            json!({ "update_id": 1, "message": {
                "message_id": 1, "date": 1_700_000_000, "chat": chat, "from": owner, "text": "brief me"
            }}),
        )
        .await;
        step(
            &mut log,
            "owner replies with a voice note (fake transcript: \"one allow two later\")",
            json!({ "update_id": 2, "message": {
                "message_id": 2, "date": 1_700_000_001, "chat": chat, "from": owner,
                "voice": { "file_id": "voice-1", "file_unique_id": "vu1", "duration": 2,
                           "mime_type": "audio/ogg", "file_size": OGG.len() }
            }}),
        )
        .await;
        assert_eq!(
            f.brief.performed(),
            vec![
                ("approval:1".to_owned(), "allow".to_owned()),
                ("ask:2".to_owned(), "later".to_owned())
            ]
        );
        step(
            &mut log,
            "owner texts \"3 allow\" (destructive: read back)",
            json!({ "update_id": 3, "message": {
                "message_id": 3, "date": 1_700_000_002, "chat": chat, "from": owner, "text": "3 allow"
            }}),
        )
        .await;
        assert_eq!(f.brief.performed().len(), 2, "nothing before the yes");
        let read_back = newest_msg(&f);
        step(
            &mut log,
            "owner presses Yes on the read-back",
            json!({ "update_id": 4, "callback_query": {
                "id": "cq-1", "from": owner, "chat_instance": "ci", "data": "brf:y:3",
                "message": { "message_id": read_back, "date": 1_700_000_003, "chat": chat, "text": "3 — …" }
            }}),
        )
        .await;
        assert_eq!(
            f.brief.performed()[2],
            ("approval:3".to_owned(), "allow".to_owned())
        );
        let reqs = server.received_requests().await.unwrap();
        let methods: Vec<String> = reqs
            .iter()
            .map(|r| r.url.path().rsplit('/').next().unwrap_or("").to_owned())
            .collect();
        let first_voice = methods.iter().position(|m| m == "sendVoice").unwrap();
        assert_eq!(
            methods[first_voice + 1],
            "sendRichMessage",
            "voice note, then the list"
        );
        assert_eq!(
            methods.iter().filter(|m| *m == "sendVoice").count(),
            2,
            "overview + spoken confirmation"
        );
        assert!(methods.contains(&"answerCallbackQuery".to_owned()));
        assert!(methods.contains(&"editMessageText".to_owned()));
        assert!(f.stub.calls().is_empty(), "nothing reached an agent");

        writeln!(log, "\n== fake briefing engine calls").unwrap();
        for l in f.brief.log() {
            writeln!(log, "{l}").unwrap();
        }
        writeln!(log, "\n== performed on the fake attention backend").unwrap();
        for (item, action) in f.brief.performed() {
            writeln!(log, "{item}: {action}").unwrap();
        }
        writeln!(log, "\n== spoken (TTS input, Ogg Opus out)").unwrap();
        for s in f.speech.spoken() {
            writeln!(log, "{s}").unwrap();
        }
        if let Ok(out) = std::env::var("BRIEFME_PROOF_OUT") {
            std::fs::write(out, format!("# 248 P4 — Telegram voice-note briefing against a fake Bot API (wiremock)\n{log}")).unwrap();
        }
    }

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
