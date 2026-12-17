//! "Brief me" on Slack (248 §5.4 row 3, §9 P4): the owner says "brief me" in the bot's
//! DM (text or an audio clip saying it); the reply is one audio clip ≤ 30 s (the overview,
//! `briefing.mp3` like Slack's other clips) and the numbered list. Replies — text or a
//! clip — are split into numbered clauses (`briefing::clauses`), one `briefing::Answer {
//! item: Some(id of n) }` each, confirmed in one short message (and a short clip when the
//! reply was one). Read-backs come as Block Kit Yes / No buttons (`AnswerSource::Button`);
//! the confirmation carries Undo while the undo window is open. Owner, DM only.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use briefing::clauses::{self, ChannelBrief, ClauseResult, Reply};
use briefing::{AnswerSource, BriefingStart, BriefingStep, BriefingSurface};
use kameo::actor::ActorRef;
use slack_morphism::prelude::{SlackInteractionActionContainer, SlackInteractionEvent};

use crate::api::UploadFile;
use crate::channel::Channel;

/// The overview clip's ceiling (248 §5.1).
pub const OVERVIEW_MAX_MS: u64 = 30_000;
const YES: &str = "brf:y";
const NO: &str = "brf:n";
const UNDO: &str = "brf:u";

/// Speech the briefing needs: the `voice` plugin's actors in production, a fake in tests.
#[async_trait]
pub trait Speech: Send + Sync + 'static {
    /// `voice::Transcribe`.
    async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String>;
    /// `voice::Synthesize` (MP3, as Slack's other clips); `Ok(None)` when there is nothing to say.
    async fn speak(&self, text: &str) -> Result<Option<voice::Clip>, String>;
}

/// The `voice` plugin's `transcriber` and `voice` actors.
pub struct ActorSpeech;

#[async_trait]
impl Speech for ActorSpeech {
    async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String> {
        crate::channel::transcribe(path).await
    }

    async fn speak(&self, text: &str) -> Result<Option<voice::Clip>, String> {
        let tts = ActorRef::<voice::Voice>::lookup(voice::VOICE_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "voice plugin is not running".to_owned())?;
        tts.ask(voice::Synthesize {
            text: text.to_owned(),
        })
        .await
        .map_err(|e| e.to_string())
    }
}

/// A briefing running in one DM.
#[derive(Clone, Debug)]
pub(crate) struct Live {
    pub(crate) brief: ChannelBrief,
    /// The thread the briefing answers in (`None` = top level).
    pub(crate) thread: Option<String>,
    /// The bot's briefing messages (ts): a reply in their thread is for the briefing.
    pub(crate) msgs: HashSet<String>,
}

/// A `brf:*` button press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Click {
    pub(crate) user: String,
    pub(crate) channel: String,
    pub(crate) message_ts: String,
    pub(crate) press: Press,
}

/// What was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    /// Read-back Yes / No for list item `n`.
    ReadBack { n: u32, yes: bool },
    /// Undo the last action.
    Undo,
}

/// The `brf:*` press in a `block_actions` event, if any.
pub(crate) fn click(ev: &SlackInteractionEvent) -> Option<Click> {
    let SlackInteractionEvent::BlockActions(ev) = ev else {
        return None;
    };
    let press = ev.actions.as_deref()?.iter().find_map(|a| {
        let n = || a.value.as_deref().and_then(|v| v.parse().ok());
        match a.action_id.0.as_str() {
            YES => Some(Press::ReadBack { n: n()?, yes: true }),
            NO => Some(Press::ReadBack {
                n: n()?,
                yes: false,
            }),
            UNDO => Some(Press::Undo),
            _ => None,
        }
    })?;
    let (message_ts, container_channel) = match &ev.container {
        SlackInteractionActionContainer::Message(m) => (&m.message_ts, m.channel_id.as_ref()),
        SlackInteractionActionContainer::MessageAttachment(m) => {
            (&m.message_ts, m.channel_id.as_ref())
        }
        SlackInteractionActionContainer::View(_) => return None,
    };
    let channel = ev.channel.as_ref().map(|c| &c.id).or(container_channel)?;
    Some(Click {
        user: ev.user.as_ref()?.id.0.clone(),
        channel: channel.0.clone(),
        message_ts: message_ts.0.clone(),
        press,
    })
}

fn markdown(text: &str) -> serde_json::Value {
    serde_json::json!({ "type": "markdown", "text": text })
}

fn button(action_id: &str, label: &str, value: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "button",
        "action_id": action_id,
        "text": { "type": "plain_text", "text": label },
        "value": value,
    })
}

fn read_back_blocks(r: &ClauseResult) -> serde_json::Value {
    let n = r.n.to_string();
    serde_json::json!([
        markdown(&format!("{} \u{2014} {}", r.n, r.line)),
        { "type": "actions", "elements": [button(YES, "Yes", &n), button(NO, "No", &n)] },
    ])
}

fn with_undo(text: &str) -> serde_json::Value {
    serde_json::json!([
        markdown(text),
        { "type": "actions", "elements": [button(UNDO, "Undo", "1")] },
    ])
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl Channel {
    /// Whether the owner's DM message is for the briefing; if so it was handled.
    pub(crate) async fn brief_intercept(
        self: &Arc<Self>,
        channel: &str,
        ts: &str,
        thread_ts: Option<&str>,
        text: &str,
        files: &[slack_morphism::prelude::SlackFile],
    ) -> bool {
        let live = self.lock().briefs.get(channel).cloned();
        let audio = files.len() == 1
            && files[0]
                .mimetype
                .as_ref()
                .is_some_and(|m| m.0.starts_with("audio/"));
        let (said, voice) = if text.is_empty() && audio {
            match self.brief_transcribe(&files[0], ts).await {
                Some(t) => (t, true),
                None => return false,
            }
        } else {
            (text.to_owned(), false)
        };
        let reply = clauses::parse(&said, live.as_ref().map_or(0, |l| l.brief.max()));
        if reply == Reply::BriefMe {
            self.lock().heard.remove(ts);
            self.brief_start(channel, thread_ts).await;
            return true;
        }
        let Some(live) = live else {
            return false;
        };
        let replying = thread_ts.is_some_and(|t| live.msgs.contains(t));
        let source = if voice {
            AnswerSource::Voice
        } else {
            AnswerSource::Text
        };
        let thread = live.thread.clone();
        match reply {
            Reply::BriefMe => return false,
            Reply::Clauses(c) => {
                let (results, step) =
                    clauses::answer_clauses(self.briefer.as_ref(), &live.brief, &c, source).await;
                self.brief_confirm(channel, thread.as_deref(), &results, step.as_ref(), voice)
                    .await;
            }
            Reply::Undo => self.brief_undo(channel, &live).await,
            Reply::Stop => {
                self.lock().briefs.remove(channel);
                let line = match self.briefer.stop(live.brief.id.clone()).await {
                    Ok(_) => "Paused. Send \u{201c}brief me\u{201d} to pick up.".to_owned(),
                    Err(e) => format!("\u{26a0}\u{fe0f} {e}"),
                };
                self.brief_post(channel, thread.as_deref(), &line).await;
            }
            Reply::All => {
                self.brief_post(channel, thread.as_deref(), clauses::ONE_BY_ONE)
                    .await;
            }
            Reply::Unclear if replying => {
                self.brief_post(channel, thread.as_deref(), clauses::HINT)
                    .await;
            }
            Reply::Unclear => return false,
        }
        self.lock().heard.remove(ts);
        true
    }

    /// Downloads and transcribes the clip; the result is kept by message ts so the
    /// normal route does not transcribe it again.
    async fn brief_transcribe(
        &self,
        f: &slack_morphism::prelude::SlackFile,
        ts: &str,
    ) -> Option<String> {
        let url = f.url_private_download.as_ref()?;
        let bytes = self.api.download(url.as_str()).await.ok()?;
        let dir = self.rt.data_dir.join("slack").join("inbox");
        tokio::fs::create_dir_all(&dir).await.ok()?;
        let path = dir.join(format!("{ts}-brief.audio"));
        tokio::fs::write(&path, &bytes).await.ok()?;
        let heard = self.speech.transcribe(&path).await;
        let text = heard.as_ref().ok().map(|t| t.text.clone());
        self.lock().heard.insert(ts.to_owned(), heard);
        text
    }

    /// `briefing::Start { surface: slack }` → the overview clip + the numbered list.
    async fn brief_start(self: &Arc<Self>, channel: &str, thread: Option<&str>) {
        let step = self
            .briefer
            .start(BriefingStart {
                surface: BriefingSurface::Slack,
                resume: true,
                skip_overview: None,
                aec: None,
                talk: None,
            })
            .await;
        let step = match step {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "slack: briefing start failed");
                self.brief_post(
                    channel,
                    thread,
                    &format!("\u{26a0}\u{fe0f} Briefing unavailable: {e}"),
                )
                .await;
                return;
            }
        };
        let sentences = clauses::overview_sentences(&step);
        let spoken = match self.overview_clip(&sentences).await {
            Some(c) => self.brief_clip(channel, thread, c).await,
            None => false,
        };
        let list = clauses::list_text(&step);
        let body = if spoken || sentences.is_empty() {
            list
        } else {
            format!("{}\n\n{list}", sentences.join(" "))
        };
        let mut msgs = HashSet::new();
        if let Some(ts) = self.brief_post(channel, thread, &body).await {
            msgs.insert(ts);
        }
        let mut s = self.lock();
        if clauses::recap(&step).is_some() {
            s.briefs.remove(channel);
        } else {
            s.briefs.insert(
                channel.to_owned(),
                Live {
                    brief: ChannelBrief::new(&step),
                    thread: thread.map(str::to_owned),
                    msgs,
                },
            );
        }
    }

    async fn overview_clip(&self, sentences: &[String]) -> Option<voice::Clip> {
        let mut take = sentences.len();
        while take > 0 {
            match self.speech.speak(&sentences[..take].join(" ")).await {
                Ok(Some(c)) if c.duration_ms <= OVERVIEW_MAX_MS || take == 1 => return Some(c),
                Ok(Some(_)) => take -= 1,
                Ok(None) => return None,
                Err(e) => {
                    tracing::debug!(error = %e, "slack: briefing overview not synthesized");
                    return None;
                }
            }
        }
        None
    }

    async fn brief_clip(&self, channel: &str, thread: Option<&str>, c: voice::Clip) -> bool {
        let file = UploadFile {
            name: "briefing.mp3".to_owned(),
            mime: c.mime.to_owned(),
            bytes: c.bytes,
            title: None,
            alt: None,
        };
        match self
            .api
            .upload_file(channel, thread, std::slice::from_ref(&file), None)
            .await
        {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "slack: briefing clip not uploaded");
                false
            }
        }
    }

    async fn brief_confirm(
        self: &Arc<Self>,
        channel: &str,
        thread: Option<&str>,
        results: &[ClauseResult],
        step: Option<&BriefingStep>,
        voice: bool,
    ) {
        let undo_until = results.iter().filter_map(ClauseResult::undo_until_ms).max();
        let plain: Vec<ClauseResult> = results.iter().filter(|r| !r.read_back()).cloned().collect();
        if !plain.is_empty() {
            let text = clauses::confirm_text(&plain);
            match undo_until {
                Some(until) => {
                    if let Some(ts) = self.brief_blocks(channel, thread, with_undo(&text)).await {
                        self.expire_undo(channel, ts, text, until);
                    }
                }
                None => {
                    self.brief_post(channel, thread, &text).await;
                }
            }
        }
        for r in results.iter().filter(|r| r.read_back()) {
            self.brief_blocks(channel, thread, read_back_blocks(r))
                .await;
        }
        if voice {
            let said = clauses::confirm_spoken(results);
            if !said.is_empty() {
                match self.speech.speak(&said).await {
                    Ok(Some(c)) => {
                        self.brief_clip(channel, thread, c).await;
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!(error = %e, "slack: confirmation not spoken"),
                }
            }
        }
        if let Some(step) = step {
            self.brief_maybe_end(channel, thread, step).await;
        }
    }

    async fn brief_maybe_end(&self, channel: &str, thread: Option<&str>, step: &BriefingStep) {
        if let Some(r) = clauses::recap(step) {
            self.lock().briefs.remove(channel);
            self.brief_post(channel, thread, &r).await;
        }
    }

    async fn brief_undo(&self, channel: &str, live: &Live) {
        let line = match self.briefer.undo(live.brief.id.clone()).await {
            Ok(step) => step.state.heard.last().map_or_else(
                || "Undone.".to_owned(),
                |h| clauses::outcome_line(&step, &h.outcome),
            ),
            Err(e) => format!("Nothing undone: {e}"),
        };
        self.brief_post(channel, live.thread.as_deref(), &line)
            .await;
    }

    /// Posts a briefing message and remembers its ts.
    async fn brief_post(&self, channel: &str, thread: Option<&str>, md: &str) -> Option<String> {
        match self.api.post_markdown(channel, thread, md).await {
            Ok(ts) => {
                self.remember_msg(channel, &ts);
                Some(ts)
            }
            Err(e) => {
                tracing::debug!(error = %e, "slack: briefing message not sent");
                None
            }
        }
    }

    async fn brief_blocks(
        &self,
        channel: &str,
        thread: Option<&str>,
        blocks: serde_json::Value,
    ) -> Option<String> {
        match self.api.post_blocks(channel, thread, blocks).await {
            Ok(ts) => {
                self.remember_msg(channel, &ts);
                Some(ts)
            }
            Err(e) => {
                tracing::debug!(error = %e, "slack: briefing buttons not sent");
                None
            }
        }
    }

    fn remember_msg(&self, channel: &str, ts: &str) {
        if let Some(l) = self.lock().briefs.get_mut(channel) {
            l.msgs.insert(ts.to_owned());
        }
    }

    /// Takes the Undo button off once the undo window has passed.
    fn expire_undo(self: &Arc<Self>, channel: &str, ts: String, text: String, until_ms: u64) {
        let chan = Arc::clone(self);
        let channel = channel.to_owned();
        let wait = Duration::from_millis(until_ms.saturating_sub(now_ms()));
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let blocks = serde_json::json!([markdown(&text)]);
            if let Err(e) = chan.api.update_blocks(&channel, &ts, blocks).await {
                tracing::debug!(error = %e, "slack: undo button not removed");
            }
        });
    }

    /// A `brf:*` press: owner only, on a message of the DM's running briefing.
    pub(crate) async fn brief_click(self: &Arc<Self>, c: Click) {
        if c.user != self.owner {
            tracing::warn!(user = %c.user, "slack briefing press from a non-owner ignored");
            return;
        }
        let live = self
            .lock()
            .briefs
            .get(&c.channel)
            .filter(|l| l.msgs.contains(&c.message_ts))
            .cloned();
        let Some(live) = live else {
            tracing::debug!("slack briefing press on a finished briefing");
            return;
        };
        let thread = live.thread.clone();
        match c.press {
            Press::ReadBack { n, yes } => {
                let (r, step) = clauses::press(self.briefer.as_ref(), &live.brief, n, yes).await;
                let text = format!("{} \u{2014} {}", r.n, r.line);
                let blocks = match r.undo_until_ms() {
                    Some(_) => with_undo(&text),
                    None => serde_json::json!([markdown(&text)]),
                };
                if let Err(e) = self
                    .api
                    .update_blocks(&c.channel, &c.message_ts, blocks)
                    .await
                {
                    tracing::debug!(error = %e, "slack: read-back not finalised");
                }
                if let Some(until) = r.undo_until_ms() {
                    self.expire_undo(&c.channel, c.message_ts.clone(), text, until);
                }
                if let Some(step) = step {
                    self.brief_maybe_end(&c.channel, thread.as_deref(), &step)
                        .await;
                }
            }
            Press::Undo => self.brief_undo(&c.channel, &live).await,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    /// Scripted speech: transcripts by file bytes, MP3 "clips" that say what they were asked.
    #[derive(Default)]
    pub(crate) struct FakeSpeech {
        on: AtomicBool,
        by_bytes: Mutex<HashMap<Vec<u8>, String>>,
        pub(crate) transcribed: AtomicUsize,
        pub(crate) spoken: Mutex<Vec<String>>,
    }

    impl FakeSpeech {
        pub(crate) fn enable(&self) {
            self.on.store(true, Ordering::SeqCst);
        }
        pub(crate) fn hear(&self, bytes: &[u8], text: &str) {
            self.by_bytes
                .lock()
                .unwrap()
                .insert(bytes.to_vec(), text.to_owned());
        }
    }

    #[async_trait]
    impl Speech for FakeSpeech {
        async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String> {
            if !self.on.load(Ordering::SeqCst) {
                return Err("voice plugin is not running".into());
            }
            self.transcribed.fetch_add(1, Ordering::SeqCst);
            let bytes = tokio::fs::read(path).await.map_err(|e| e.to_string())?;
            let text = self
                .by_bytes
                .lock()
                .unwrap()
                .get(&bytes)
                .cloned()
                .unwrap_or_default();
            Ok(voice::Transcript {
                text,
                duration_ms: 2_000,
            })
        }

        async fn speak(&self, text: &str) -> Result<Option<voice::Clip>, String> {
            if !self.on.load(Ordering::SeqCst) {
                return Err("voice plugin is not running".into());
            }
            self.spoken.lock().unwrap().push(text.to_owned());
            Ok(Some(voice::Clip {
                bytes: [b"ID3 ".as_slice(), text.as_bytes()].concat(),
                mime: "audio/mpeg",
                duration_ms: 400 * u64::try_from(text.split_whitespace().count()).unwrap_or(0),
                waveform: None,
            }))
        }
    }
}
