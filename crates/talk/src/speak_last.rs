//! `session_speak_last` RPC helper: select the last (or requested turn's) assistant reply from
//! session history and synthesize it into an audio clip via the existing [`voice::Voice`] TTS path.

use base64::Engine as _;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Optional turn selector accepted by `session_speak_last`: accepts either an integer turn seq
/// (`42`) or its string representation (`"42"`, matching APNs `theuth.turn`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(untagged)]
pub enum SpeakLastTurn {
    /// Numeric turn sequence id.
    Number(#[cfg_attr(feature = "ts", ts(type = "number"))] i64),
    /// Stringified turn sequence id (e.g. from mobile push `theuth.turn`).
    String(String),
}

impl SpeakLastTurn {
    /// Parse the turn selector into an `i64` sequence id, if valid.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::String(s) => s.trim().parse::<i64>().ok(),
        }
    }
}

/// Reply to the `session_speak_last` RPC: synthesized audio for the last (or requested turn's)
/// assistant reply plus its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SpeakLastReply {
    /// Target session identifier.
    pub session: SessionId,
    /// Turn/sequence identifier of the spoken assistant reply, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number | null"))]
    pub turn: Option<i64>,
    /// Plain assistant reply text that was synthesized.
    pub text: String,
    /// Standard base64-encoded audio bytes (e.g. MP3 from `voice::Synthesize`).
    pub audio_b64: String,
    /// MIME type of the encoded audio (e.g. `"audio/mpeg"`).
    pub mime: String,
    /// Duration of the synthesized audio clip in milliseconds.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub duration_ms: u64,
}

/// Pick the assistant reply to read aloud from `history`.
///
/// - When `want_turn` is `Some(t)`, returns the latest non-empty `HistoryEntry::Assistant` whose
///   `turn == Some(t)`.
/// - When `want_turn` is `None`, returns the latest non-empty `HistoryEntry::Assistant`.
pub(crate) fn pick_assistant_reply(
    history: &[agent::HistoryEntry],
    want_turn: Option<i64>,
) -> Option<(String, Option<i64>)> {
    history.iter().rev().find_map(|entry| match entry {
        agent::HistoryEntry::Assistant { text, turn, .. } if !text.trim().is_empty() => {
            if let Some(target) = want_turn
                && *turn != Some(target)
            {
                return None;
            }
            Some((text.clone(), *turn))
        }
        _ => None,
    })
}

/// Build a [`SpeakLastReply`] from a selected reply and a synthesized [`voice::Clip`].
pub(crate) fn build_speak_last_reply(
    session: SessionId,
    turn: Option<i64>,
    text: String,
    clip: Option<voice::Clip>,
) -> Result<SpeakLastReply, String> {
    let clip = clip.ok_or_else(|| "reply has no speakable text".to_owned())?;
    if clip.bytes.is_empty() {
        return Err("reply produced empty audio".to_owned());
    }
    let audio_b64 = base64::engine::general_purpose::STANDARD.encode(&clip.bytes);
    Ok(SpeakLastReply {
        session,
        turn,
        text,
        audio_b64,
        mime: clip.mime.to_owned(),
        duration_ms: clip.duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant(text: &str, turn: Option<i64>) -> agent::HistoryEntry {
        agent::HistoryEntry::Assistant {
            text: text.into(),
            turn,
            context: None,
        }
    }

    fn user(text: &str, turn: Option<i64>) -> agent::HistoryEntry {
        agent::HistoryEntry::User {
            text: text.into(),
            turn,
            context: None,
            peer: None,
            vision: None,
            channel: None,
        }
    }

    #[test]
    fn pick_assistant_reply_selects_latest_or_matching_turn() {
        let history = vec![
            user("first", Some(1)),
            assistant("Reply one.", Some(1)),
            user("second", Some(2)),
            assistant("   ", Some(2)),
            assistant("Reply two.", Some(2)),
            user("third", Some(3)),
        ];

        assert_eq!(
            pick_assistant_reply(&history, None),
            Some(("Reply two.".into(), Some(2)))
        );
        assert_eq!(
            pick_assistant_reply(&history, Some(1)),
            Some(("Reply one.".into(), Some(1)))
        );
        assert_eq!(pick_assistant_reply(&history, Some(3)), None);
        assert_eq!(pick_assistant_reply(&[], None), None);
    }

    #[test]
    fn build_speak_last_reply_encodes_audio_and_refuses_unspeakable() {
        let session = SessionId::new();
        let clip = voice::Clip {
            bytes: vec![0xff, 0xfb, 0x90, 0x64],
            mime: "audio/mpeg",
            duration_ms: 1450,
            waveform: None,
        };
        let reply = build_speak_last_reply(session, Some(7), "All tests pass.".into(), Some(clip))
            .expect("valid reply");
        assert_eq!(reply.session, session);
        assert_eq!(reply.turn, Some(7));
        assert_eq!(reply.text, "All tests pass.");
        assert_eq!(reply.mime, "audio/mpeg");
        assert_eq!(reply.duration_ms, 1450);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&reply.audio_b64)
                .unwrap(),
            vec![0xff, 0xfb, 0x90, 0x64]
        );

        let err = build_speak_last_reply(session, Some(7), "```rust\n```".into(), None)
            .expect_err("unspeakable reply must refuse cleanly");
        assert!(err.contains("no speakable text"), "got: {err}");
    }

    #[test]
    fn speak_last_turn_accepts_string_and_number() {
        let from_str: SpeakLastTurn = serde_json::from_str(r#""42""#).unwrap();
        assert_eq!(from_str.as_i64(), Some(42));
        let from_num: SpeakLastTurn = serde_json::from_str("42").unwrap();
        assert_eq!(from_num.as_i64(), Some(42));
        let bad: SpeakLastTurn = serde_json::from_str(r#""not-a-turn""#).unwrap();
        assert_eq!(bad.as_i64(), None);
    }
}
