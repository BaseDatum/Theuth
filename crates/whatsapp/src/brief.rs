//! "Brief me" on WhatsApp (248 §5.4 row 3, §9 P4) — the Telegram flow without buttons: the
//! owner sends "brief me" (text, `/brief` or a voice note saying it); the reply is one
//! voice note ≤ 30 s (the overview) and the numbered list. Replies — text or voice — are
//! split into numbered clauses (`briefing::clauses`), one `briefing::Answer { item: Some(id
//! of n) }` each, confirmed in one short text (and a short voice note when the reply was
//! one). Voice notes go out as PTT Ogg Opus (`media::from_voice_clip`). The channel sends
//! no interactive buttons, so a read-back asks for "3 yes" / "3 no" and the undo window
//! is "undo" as text. Owner only, DMs only.

use std::path::Path;

use async_trait::async_trait;
use briefing::clauses::{self, ChannelBrief, ClauseResult, Reply};
use briefing::{AnswerSource, BriefingStart, BriefingStep, BriefingSurface};
use kameo::actor::ActorRef;

use crate::channel::{Channel, Recipient};
use crate::transport::MediaRef;

/// The overview voice note's ceiling (248 §5.1).
pub const OVERVIEW_MAX_MS: u64 = 30_000;

/// Speech the briefing needs: the `voice` plugin's actors in production, a fake in tests.
#[async_trait]
pub trait Speech: Send + Sync + 'static {
    /// `voice::Transcribe`.
    async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String>;
    /// `voice::SynthesizeAs { OggOpus }` (a PTT voice note); `Ok(None)` when there is nothing to say.
    async fn speak(&self, text: &str) -> Result<Option<voice::Clip>, String>;
}

/// The `voice` plugin's `transcriber` and `voice` actors.
pub struct ActorSpeech;

#[async_trait]
impl Speech for ActorSpeech {
    async fn transcribe(&self, path: &Path) -> Result<voice::Transcript, String> {
        let stt = ActorRef::<voice::Transcriber>::lookup(voice::TRANSCRIBER_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "voice plugin is not running".to_owned())?;
        stt.ask(voice::Transcribe {
            path: path.to_path_buf(),
        })
        .await
        .map_err(|e| e.to_string())
    }

    async fn speak(&self, text: &str) -> Result<Option<voice::Clip>, String> {
        let tts = ActorRef::<voice::Voice>::lookup(voice::VOICE_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| "voice plugin is not running".to_owned())?;
        tts.ask(voice::SynthesizeAs {
            text: text.to_owned(),
            format: voice::ClipFormat::OggOpus,
        })
        .await
        .map_err(|e| e.to_string())
    }
}

/// The read-back question, answered by number (the channel sends no buttons).
fn read_back_line(r: &ClauseResult) -> String {
    format!(
        "{n} \u{2014} {q} Reply \u{201c}{n} yes\u{201d} or \u{201c}{n} no\u{201d}.",
        n = r.n,
        q = r.line
    )
}

impl Channel {
    /// Whether the owner's message is for the briefing; if so it was handled.
    pub(crate) async fn brief_intercept(
        &self,
        sender: &Recipient,
        body: &str,
        media: Option<&MediaRef>,
        ts: u64,
    ) -> bool {
        if !self.is_owner(&sender.number) {
            return false;
        }
        let spoken = media.filter(|m| {
            m.voice_note || m.mime.as_deref().is_some_and(|t| t.starts_with("audio/"))
        });
        let (said, voice) = if let (true, Some(m)) = (body.is_empty(), spoken) {
            match self.brief_transcribe(m, ts).await {
                Some(t) => (t, true),
                None => return false,
            }
        } else if body.starts_with('/') && body.trim() != "/brief" {
            return false;
        } else {
            (body.to_owned(), false)
        };
        let live = self.lock().briefs.get(&sender.number).cloned();
        let reply = clauses::parse(&said, live.as_ref().map_or(0, ChannelBrief::max));
        if reply == Reply::BriefMe {
            self.lock().heard.remove(&ts);
            self.brief_start(sender).await;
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
            Reply::BriefMe | Reply::Unclear => return false,
            Reply::Clauses(c) => {
                let (results, step) =
                    clauses::answer_clauses(self.briefer.as_ref(), &live, &c, source).await;
                self.brief_confirm(sender, &results, step.as_ref(), voice)
                    .await;
            }
            Reply::Undo => {
                let line = match self.briefer.undo(live.id.clone()).await {
                    Ok(step) => step.state.heard.last().map_or_else(
                        || "Undone.".to_owned(),
                        |h| clauses::outcome_line(&step, &h.outcome),
                    ),
                    Err(e) => format!("Nothing undone: {e}"),
                };
                self.send_chunks(sender, &line).await;
            }
            Reply::Stop => {
                self.lock().briefs.remove(&sender.number);
                let line = match self.briefer.stop(live.id.clone()).await {
                    Ok(_) => "Paused. Send \u{201c}brief me\u{201d} to pick up.".to_owned(),
                    Err(e) => format!("\u{26a0}\u{fe0f} {e}"),
                };
                self.send_chunks(sender, &line).await;
            }
            Reply::All => {
                self.send_chunks(sender, clauses::ONE_BY_ONE).await;
            }
        }
        self.lock().heard.remove(&ts);
        true
    }

    /// Saves and transcribes the voice note; the result is kept by envelope timestamp
    /// so the normal route does not transcribe it again.
    async fn brief_transcribe(&self, m: &MediaRef, ts: u64) -> Option<String> {
        let bytes = self.transport.download_media(m).await.ok()?;
        let dir = self.rt.data_dir.join("whatsapp").join("inbox");
        tokio::fs::create_dir_all(&dir).await.ok()?;
        let mime = m.mime.as_deref().unwrap_or("audio/ogg");
        let path = dir.join(format!("{ts}-brief.{}", chat_common::extension_for(mime)));
        tokio::fs::write(&path, &bytes).await.ok()?;
        let heard = self.speech.transcribe(&path).await;
        let text = heard.as_ref().ok().map(|t| t.text.clone());
        self.lock().heard.insert(ts, heard);
        text
    }

    /// `briefing::Start { surface: whatsapp }` → the overview voice note + the numbered list.
    async fn brief_start(&self, to: &Recipient) {
        let step = self
            .briefer
            .start(BriefingStart {
                surface: BriefingSurface::Whatsapp,
                resume: true,
                skip_overview: None,
                aec: None,
                talk: None,
            })
            .await;
        let step = match step {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "whatsapp: briefing start failed");
                self.send_chunks(to, &format!("\u{26a0}\u{fe0f} Briefing unavailable: {e}"))
                    .await;
                return;
            }
        };
        let sentences = clauses::overview_sentences(&step);
        let spoken = match self.overview_clip(&sentences).await {
            Some(c) => self.send_media(to, crate::media::from_voice_clip(c)).await,
            None => false,
        };
        let list = clauses::list_text(&step);
        let body = if spoken || sentences.is_empty() {
            list
        } else {
            format!("{}\n\n{list}", sentences.join(" "))
        };
        self.send_chunks(to, &body).await;
        let mut s = self.lock();
        if clauses::recap(&step).is_some() {
            s.briefs.remove(&to.number);
        } else {
            s.briefs.insert(to.number.clone(), ChannelBrief::new(&step));
        }
    }

    /// The overview clip ≤ 30 s: sentences dropped from the end until it fits.
    async fn overview_clip(&self, sentences: &[String]) -> Option<voice::Clip> {
        let mut take = sentences.len();
        while take > 0 {
            match self.speech.speak(&sentences[..take].join(" ")).await {
                Ok(Some(c)) if c.duration_ms <= OVERVIEW_MAX_MS || take == 1 => return Some(c),
                Ok(Some(_)) => take -= 1,
                Ok(None) => return None,
                Err(e) => {
                    tracing::debug!(error = %e, "whatsapp: briefing overview not synthesized");
                    return None;
                }
            }
        }
        None
    }

    async fn brief_confirm(
        &self,
        to: &Recipient,
        results: &[ClauseResult],
        step: Option<&BriefingStep>,
        voice: bool,
    ) {
        let mut lines: Vec<String> = results
            .iter()
            .map(|r| {
                if r.read_back() {
                    read_back_line(r)
                } else {
                    format!("{} \u{2014} {}", r.n, r.line)
                }
            })
            .collect();
        if results.iter().any(|r| r.undo_until_ms().is_some()) {
            lines.push("(\u{201c}undo\u{201d} reverts the last one for a few seconds)".to_owned());
        }
        self.send_chunks(to, &lines.join("\n")).await;
        if voice {
            let said = clauses::confirm_spoken(results);
            if !said.is_empty() {
                match self.speech.speak(&said).await {
                    Ok(Some(c)) => {
                        self.send_media(to, crate::media::from_voice_clip(c)).await;
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!(error = %e, "whatsapp: confirmation not spoken"),
                }
            }
        }
        if let Some(r) = step.and_then(clauses::recap) {
            self.lock().briefs.remove(&to.number);
            self.send_chunks(to, &r).await;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    /// Scripted speech: transcripts by file bytes, Ogg Opus "clips" that say what they were asked.
    #[derive(Default)]
    pub(crate) struct FakeSpeech {
        on: AtomicBool,
        by_bytes: Mutex<HashMap<Vec<u8>, String>>,
        pub(crate) transcribed: AtomicUsize,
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
            Ok(Some(voice::Clip {
                bytes: [b"OggS ".as_slice(), text.as_bytes()].concat(),
                mime: "audio/ogg; codecs=opus",
                duration_ms: 400 * u64::try_from(text.split_whitespace().count()).unwrap_or(0),
                waveform: None,
            }))
        }
    }
}
