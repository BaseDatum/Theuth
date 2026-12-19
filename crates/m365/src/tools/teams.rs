//! The Teams meeting and chat tools (CONTRACT.md §3):
//!
//! - `m365_meeting_lookup`: a calendar event (or a join URL) → its Teams meeting: the meeting chat
//!   id (always, from the join URL if Graph will not say) and the Graph `onlineMeeting` (id,
//!   organizer, transcription/recording settings).
//! - `m365_meeting_transcripts` / `m365_meeting_transcript` / `m365_meeting_recordings`: by the
//!   meeting's `chat_id` through Teams on the web ([`Resource::Teams`]: the Substrate
//!   WorkingSetFiles API, which embeds each recording's transcript), or by `meeting_id` through
//!   Graph (which needs `OnlineMeetingTranscript.Read.All` / `OnlineMeetingRecording.Read.All`,
//!   scopes no Outlook or Teams first-party token carries; TEAMS-TOKENS.md). Transcripts come as
//!   WebVTT or `[hh:mm:ss] Speaker: text` lines, in character windows.
//! - `m365_meeting_attendance`: attendance reports (Graph).
//! - `m365_chats`, `m365_chat_messages`: the user's Teams chats (Graph); a meeting chat is where
//!   Teams posts the recording / transcript notices after a meeting.
//!
//! A 403 is explained by [`Need`]: which permission the call needs, whether the `scp` claim of
//! the token used carries it, and what the user can do instead. A 403 never invalidates a token.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use super::{ToolSpec, enc, finish, local_time, odata_str};
use crate::BackendKind;
use crate::backend::{Family, Route};
use crate::client::{GraphClient, GraphError};
use crate::token::Resource;

/// Most transcripts / recordings / attendance reports listed per meeting.
pub const MAX_ARTIFACTS: usize = 200;
/// Most attendance records read for one report.
pub const MAX_ATTENDANCE_RECORDS: usize = 1000;
/// Chats `m365_chats` returns by default, and at most.
pub const DEFAULT_CHATS: usize = 25;
/// See [`DEFAULT_CHATS`].
pub const MAX_CHATS: usize = 200;
/// Messages `m365_chat_messages` returns by default, and at most.
pub const DEFAULT_MESSAGES: usize = 50;
/// See [`DEFAULT_MESSAGES`].
pub const MAX_MESSAGES: usize = 500;
/// Characters of one chat message's text kept.
pub const MESSAGE_CHARS: usize = 4000;
/// Characters of transcript `m365_meeting_transcript` returns per call by default, and at most.
pub const DEFAULT_TRANSCRIPT_CHARS: usize = 60_000;
/// See [`DEFAULT_TRANSCRIPT_CHARS`].
pub const MAX_TRANSCRIPT_CHARS: usize = 400_000;
/// Members named per chat (the count is complete up to Graph's 25-member expansion).
const MAX_MEMBERS: usize = 10;
/// Attendees named in a meeting lookup.
const MAX_ATTENDEES: usize = 20;

/// This family's tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(MeetingLookupTool),
        Arc::new(MeetingTranscriptsTool),
        Arc::new(MeetingTranscriptTool),
        Arc::new(MeetingRecordingsTool),
        Arc::new(MeetingAttendanceTool),
        Arc::new(ChatsTool),
        Arc::new(ChatMessagesTool),
    ]
}

// ---------------------------------------------------------------------------------------------
// Arguments

/// Arguments of `m365_meeting_lookup`: exactly one of `event_id` / `join_url`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MeetingLookupArgs {
    /// A calendar event `id` from m365_calendar_view / m365_calendar_search.
    #[serde(default)]
    pub event_id: Option<String>,
    /// A Teams join URL (`https://teams.microsoft.com/l/meetup-join/...`), e.g. an event's
    /// `join_url`.
    #[serde(default)]
    pub join_url: Option<String>,
}

/// Arguments of `m365_meeting_transcripts` / `m365_meeting_recordings`: the meeting's `chat_id`,
/// its `meeting_id`, or both.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MeetingRefArgs {
    /// The meeting's chat id (`19:meeting_…@thread.v2`) from m365_meeting_lookup or m365_chats:
    /// read through Teams on the web (preferred).
    #[serde(default)]
    pub chat_id: Option<String>,
    /// The online meeting `id` from m365_meeting_lookup: read through Microsoft Graph (used when
    /// no `chat_id` is given, or when the Teams route fails).
    #[serde(default)]
    pub meeting_id: Option<String>,
}

/// Transcript output format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptFormat {
    /// `[hh:mm:ss] Speaker: text` lines, consecutive cues of one speaker merged.
    #[default]
    Text,
    /// WebVTT.
    Vtt,
}

/// Arguments of `m365_meeting_transcript`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MeetingTranscriptArgs {
    /// The meeting's chat id (`19:meeting_…@thread.v2`) from m365_meeting_lookup or m365_chats.
    #[serde(default)]
    pub chat_id: Option<String>,
    /// The online meeting `id` from m365_meeting_lookup (Microsoft Graph route).
    #[serde(default)]
    pub meeting_id: Option<String>,
    /// A transcript `id` from m365_meeting_transcripts; omit for the newest transcript.
    #[serde(default)]
    pub transcript_id: Option<String>,
    /// `text` (default): `[hh:mm:ss] Speaker: text` lines. `vtt`: WebVTT.
    #[serde(default)]
    pub format: TranscriptFormat,
    /// Character offset to start at (from a previous call's `next_offset`). Default 0.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Most characters to return (default 60,000, at most 400,000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// Arguments of `m365_meeting_attendance`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct MeetingAttendanceArgs {
    /// The online meeting `id` from m365_meeting_lookup.
    pub meeting_id: String,
    /// An attendance report `id` from a previous call; omit for the newest report.
    #[serde(default)]
    pub report_id: Option<String>,
}

/// Chat kinds `m365_chats` can keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    /// A Teams meeting's chat.
    Meeting,
    /// A named or unnamed group chat.
    Group,
    /// A one-on-one chat.
    OneOnOne,
}

impl ChatKind {
    fn graph(self) -> &'static str {
        match self {
            Self::Meeting => "meeting",
            Self::Group => "group",
            Self::OneOnOne => "oneOnOne",
        }
    }
}

/// Arguments of `m365_chats`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct ChatsArgs {
    /// How many chats to return, most recently active first (default 25, at most 200).
    #[serde(default)]
    pub top: Option<usize>,
    /// Keep only this kind of chat: `meeting`, `group` or `one_on_one`.
    #[serde(default)]
    pub chat_type: Option<ChatKind>,
    /// Words that must all appear (case-insensitive) in the chat's topic or member names.
    #[serde(default)]
    pub query: Option<String>,
}

/// Arguments of `m365_chat_messages`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ChatMessagesArgs {
    /// A chat `id` from m365_chats, or a meeting's `chat_id` from m365_meeting_lookup.
    pub chat_id: String,
    /// How many of the newest messages to return (default 50, at most 500).
    #[serde(default)]
    pub top: Option<usize>,
}

// ---------------------------------------------------------------------------------------------
// Tools

/// `m365_meeting_lookup`.
pub struct MeetingLookupTool;
/// `m365_meeting_transcripts`.
pub struct MeetingTranscriptsTool;
/// `m365_meeting_transcript`.
pub struct MeetingTranscriptTool;
/// `m365_meeting_recordings`.
pub struct MeetingRecordingsTool;
/// `m365_meeting_attendance`.
pub struct MeetingAttendanceTool;
/// `m365_chats`.
pub struct ChatsTool;
/// `m365_chat_messages`.
pub struct ChatMessagesTool;

macro_rules! read_only_tool {
    ($ty:ty, $name:literal, $args:ty, $f:path, $desc:expr) => {
        #[async_trait::async_trait]
        impl Tool for $ty {
            const NAME: &'static str = $name;
            const RISK: Risk = Risk::ReadOnly;
            const RETURNS: &'static str = "dict";
            const CONSUMES_SECRETS: bool = false;
            type Args = $args;

            fn description(&self) -> String {
                $desc.into()
            }

            async fn call(&self, args: $args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(match super::client() {
                    Ok(c) => $crate::tools::finish_on(c.kind(), $f(&c, args).await),
                    Err(e) => finish(Err(e)),
                })
            }
        }
    };
}

read_only_tool!(
    MeetingLookupTool,
    "m365_meeting_lookup",
    MeetingLookupArgs,
    meeting_lookup,
    "Find the Microsoft Teams meeting behind a calendar event (`event_id` from \
     m365_calendar_view / m365_calendar_search) or a Teams `join_url`. Returns the meeting \
     `chat_id` (pass it to m365_meeting_transcripts, m365_meeting_transcript, \
     m365_meeting_recordings and m365_chat_messages: Teams posts recording and transcript notices \
     in the meeting chat), the online meeting `id` (`meeting_id` for the same tools and \
     m365_meeting_attendance), subject, start/end in local time, organizer, attendees, whether \
     transcription/recording is allowed and the join URL. A recurring series has one meeting and \
     one chat for all occurrences."
);
read_only_tool!(
    MeetingTranscriptsTool,
    "m365_meeting_transcripts",
    MeetingRefArgs,
    meeting_transcripts,
    "List the transcripts of a Microsoft Teams meeting, newest first (`chat_id` and/or \
     `meeting_id` from m365_meeting_lookup): transcript id, recording title, start/end (local \
     time), speakers and link to the recording. A recurring meeting lists every occurrence's \
     transcripts; match them by time. Read one with m365_meeting_transcript."
);
read_only_tool!(
    MeetingTranscriptTool,
    "m365_meeting_transcript",
    MeetingTranscriptArgs,
    meeting_transcript,
    "Read a Microsoft Teams meeting transcript (`chat_id` and/or `meeting_id` from \
     m365_meeting_lookup; `transcript_id` from m365_meeting_transcripts, or omit it for the \
     newest). `format: text` (default) gives `[hh:mm:ss] Speaker: text` lines (time from the \
     start of the recording) and the list of speakers; `format: vtt` gives WebVTT. Long \
     transcripts come in windows of `max_chars` (default 60,000): when `truncated` is true, call \
     again with `offset: next_offset`."
);
read_only_tool!(
    MeetingRecordingsTool,
    "m365_meeting_recordings",
    MeetingRefArgs,
    meeting_recordings,
    "List the recordings of a Microsoft Teams meeting, newest first (`chat_id` and/or \
     `meeting_id` from m365_meeting_lookup): recording id, title, start/end (local time), whether \
     it has a transcript and its link (a video file in the organizer's OneDrive). Listing only."
);
read_only_tool!(
    MeetingAttendanceTool,
    "m365_meeting_attendance",
    MeetingAttendanceArgs,
    meeting_attendance,
    "Attendance of a Microsoft Teams meeting (`meeting_id` from m365_meeting_lookup): every \
     attendance report (one per session; id, start, end, participant count) and, for the newest \
     report or `report_id`, each participant's name, email, role, first join, last leave and \
     minutes attended. Teams keeps attendance reports for organizers and co-organizers only."
);
read_only_tool!(
    ChatsTool,
    "m365_chats",
    ChatsArgs,
    chats,
    "List the user's Microsoft Teams chats, most recently active first: chat id, kind \
     (meeting / group / one_on_one), topic, members, last message preview and time, Teams web \
     link, and for meeting chats the join URL. `chat_type` keeps one kind, `query` matches words \
     in the topic or member names (over the 200 most recent chats). Read a chat with \
     m365_chat_messages."
);
read_only_tool!(
    ChatMessagesTool,
    "m365_chat_messages",
    ChatMessagesArgs,
    chat_messages,
    "Read the newest messages of a Microsoft Teams chat (`chat_id` from m365_chats, or a \
     meeting's `chat_id` from m365_meeting_lookup), oldest of them first: time (local), sender, \
     text, attachments with links, and Teams' event notices (meeting started/ended, recording \
     and transcript available, members added). Default 50 messages, at most 500 \
     (`top`)."
);

// ---------------------------------------------------------------------------------------------
// Permission explanations

/// What a call needs, for explaining a 403 / 404.
#[derive(Clone, Copy, Debug)]
pub struct Need {
    /// Which token the call uses (whose `scp` a 403 is checked against).
    pub resource: Resource,
    /// What the call does, as the user would say it ("reading Teams meeting transcripts").
    pub what: &'static str,
    /// Delegated permissions any one of which allows the call; the first is the one named.
    pub scopes: &'static [&'static str],
    /// What the user can do instead when the token lacks the permission.
    pub instead: &'static str,
    /// What a 404 means here.
    pub not_found: &'static str,
}

impl Need {
    /// The web app whose token the call uses.
    fn holder(&self) -> &'static str {
        match self.resource {
            Resource::Teams => "Teams on the web",
            _ => "Outlook on the web",
        }
    }
}

/// `m365_meeting_lookup` (Graph `/me/onlineMeetings`).
pub const NEED_MEETING: Need = Need {
    resource: Resource::Graph,
    what: "looking up Teams online meetings",
    scopes: &["OnlineMeetings.Read", "OnlineMeetings.ReadWrite"],
    instead: "Open the meeting from the calendar in Teams or Outlook instead.",
    not_found: "no Teams meeting with that id or join URL is visible to this account",
};
/// `m365_meeting_transcripts` / `m365_meeting_transcript` through Graph.
pub const NEED_TRANSCRIPTS: Need = Need {
    resource: Resource::Graph,
    what: "reading Teams meeting transcripts through Microsoft Graph",
    scopes: &["OnlineMeetingTranscript.Read.All"],
    instead: "Pass the meeting's `chat_id` to read it through Teams on the web instead, open the \
              transcript in Teams (the meeting's Recap tab), or read the meeting chat with \
              m365_chat_messages.",
    not_found: "no such meeting or transcript (meeting ids come from m365_meeting_lookup, \
                transcript ids from m365_meeting_transcripts), or the meeting has expired",
};
/// `m365_meeting_recordings` through Graph.
pub const NEED_RECORDINGS: Need = Need {
    resource: Resource::Graph,
    what: "listing Teams meeting recordings through Microsoft Graph",
    scopes: &["OnlineMeetingRecording.Read.All"],
    instead: "Pass the meeting's `chat_id` to list them through Teams on the web instead; \
              recordings are video files in the organizer's OneDrive (Recordings folder).",
    not_found: "no such meeting (meeting ids come from m365_meeting_lookup), or it has expired",
};
/// The Teams-on-the-web route (Substrate WorkingSetFiles) of the transcript / recording tools.
pub const NEED_TEAMS: Need = Need {
    resource: Resource::Teams,
    what: "reading Teams meeting recordings and transcripts through Teams on the web",
    scopes: &["SubstrateSearch-Internal.ReadWrite"],
    instead: "Open the transcript in Teams (the meeting's Recap tab), or read the meeting chat \
              with m365_chat_messages.",
    not_found: "Teams on the web found no such meeting chat (chat ids come from \
                m365_meeting_lookup or m365_chats)",
};
/// `m365_meeting_attendance`.
pub const NEED_ATTENDANCE: Need = Need {
    resource: Resource::Graph,
    what: "reading Teams meeting attendance reports",
    scopes: &["OnlineMeetingArtifact.Read.All"],
    instead: "Attendance reports are available to the organizer and co-organizers only; open \
              the meeting in Teams (Attendance tab) instead.",
    not_found: "no such meeting or attendance report (meeting ids come from \
                m365_meeting_lookup), or the meeting has expired",
};
/// `m365_chats`.
pub const NEED_CHATS: Need = Need {
    resource: Resource::Graph,
    what: "listing Teams chats",
    scopes: &[
        "Chat.ReadBasic",
        "Chat.Read",
        "Chat.ReadWrite",
        "Chat.ReadWrite.All",
    ],
    instead: "Open Teams to read chats instead.",
    not_found: "Teams chats are not available for this account",
};
/// `m365_chat_messages`.
pub const NEED_CHAT_MESSAGES: Need = Need {
    resource: Resource::Graph,
    what: "reading Teams chat messages",
    scopes: &["Chat.Read", "Chat.ReadWrite", "Chat.ReadWrite.All"],
    instead: "Open the chat in Teams instead.",
    not_found: "no chat with that id is visible to this account (chat ids come from m365_chats \
                or a meeting's chat_id from m365_meeting_lookup)",
};

/// The `scp` claim of a JWT (space-separated delegated scopes), read without verifying; `None`
/// when the token is not a JWT or has no `scp`.
#[must_use]
pub fn jwt_scopes(token: &str) -> Option<Vec<String>> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let scp = claims.get("scp")?.as_str()?;
    Some(scp.split_whitespace().map(str::to_owned).collect())
}

/// `e` with a message that says what was refused and why: a 403 names the missing permission
/// (checked against the `scp` of the token the call used), a 404 says what is missing. Other
/// errors pass through. Never invalidates a token: a 403 is "not permitted", not "signed out".
pub async fn explain(c: &GraphClient, e: GraphError, need: &Need) -> GraphError {
    let GraphError::Http {
        status,
        code,
        message,
        request_id,
    } = e
    else {
        return e;
    };
    let message = match status {
        403 => {
            let scopes = match c.tokens().token(need.resource).await {
                Ok(t) => jwt_scopes(&t),
                Err(_) => None,
            };
            let has = scopes.as_ref().map(|s| {
                need.scopes
                    .iter()
                    .any(|n| s.iter().any(|x| x.eq_ignore_ascii_case(n)))
            });
            tracing::info!(
                target: "m365",
                resource = %need.resource,
                what = need.what,
                needs = need.scopes[0],
                token_has_it = ?has,
                token_scopes = scopes.as_ref().map(|s| s.join(" ")).as_deref().unwrap_or("(unreadable)"),
                code = code.as_deref().unwrap_or("-"),
                "Microsoft refused a Teams request (403)"
            );
            if matches!(c.kind(), BackendKind::Direct) {
                // The direct sign-in has no Teams-on-the-web route to suggest instead.
                let mut direct = *need;
                if direct.instead.contains("on the web") {
                    direct.instead = DIRECT_INSTEAD;
                }
                forbidden_message(&direct, DIRECT_HOLDER, has, &message)
            } else {
                forbidden_message(need, need.holder(), has, &message)
            }
        }
        404 => format!("{} (Microsoft said: {message})", need.not_found),
        _ => message,
    };
    GraphError::Http {
        status,
        code,
        message,
        request_id,
    }
}

/// Whose token a 403 names on the direct sign-in ([`Need::holder`] on the browser sign-in).
const DIRECT_HOLDER: &str = "theuth's direct Microsoft 365 sign-in";

/// What the user can do instead on the direct sign-in when a Teams call is refused.
const DIRECT_INSTEAD: &str = "Open it in Teams (the meeting's Recap tab), or read the meeting chat with \
     m365_chat_messages.";

fn forbidden_message(need: &Need, holder: &str, has: Option<bool>, ms: &str) -> String {
    let scope = need.scopes[0];
    if ms.to_ascii_lowercase().contains("disabled for this tenant") {
        return format!(
            "a tenant administrator has turned off Microsoft Graph access for {} (Microsoft said: \
             {ms}). {}",
            need.what, need.instead
        );
    }
    match has {
        Some(false) => format!(
            "{} needs the permission {scope}, and the token {holder} holds (which is what theuth \
             signs in with) does not carry it, so this cannot work through {holder} (Microsoft \
             said: {ms}). {}",
            need.what, need.instead
        ),
        Some(true) => format!(
            "{} was refused although the {holder} token carries {scope}: this account is not \
             allowed to see it (for example it is not the meeting organizer) or a tenant policy \
             blocks it (Microsoft said: {ms}). {}",
            need.what, need.instead
        ),
        None => format!(
            "{} needs the permission {scope}, which the token {holder} holds most likely does \
             not carry (Microsoft said: {ms}). {}",
            need.what, need.instead
        ),
    }
}

fn bad_arg(msg: impl Into<String>) -> GraphError {
    GraphError::Other(msg.into())
}

fn required<'a>(v: &'a str, name: &str) -> Result<&'a str, GraphError> {
    let v = v.trim();
    if v.is_empty() {
        Err(bad_arg(format!("`{name}` is empty")))
    } else {
        Ok(v)
    }
}

async fn graph_get(c: &GraphClient, path: &str, need: &Need) -> Result<Value, GraphError> {
    match c.get_json(Resource::Graph, path).await {
        Ok(v) => Ok(v),
        Err(e) => Err(explain(c, e, need).await),
    }
}

async fn graph_paged(
    c: &GraphClient,
    path: &str,
    max: usize,
    need: &Need,
) -> Result<crate::client::Paged, GraphError> {
    match c.paged(Resource::Graph, path, max).await {
        Ok(p) => Ok(p),
        Err(e) => Err(explain(c, e, need).await),
    }
}

// ---------------------------------------------------------------------------------------------
// Meetings

/// `m365_meeting_lookup`.
pub async fn meeting_lookup(c: &GraphClient, args: MeetingLookupArgs) -> Result<Value, GraphError> {
    let event_id = args
        .event_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let join_url = args
        .join_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (join, event) = match (event_id, join_url) {
        (Some(_), Some(_)) => {
            return Err(bad_arg("pass either `event_id` or `join_url`, not both"));
        }
        (None, None) => {
            return Err(bad_arg(
                "pass `event_id` (from m365_calendar_view) or `join_url`",
            ));
        }
        (None, Some(u)) => (u.to_owned(), None),
        (Some(id), None) => {
            let (join, ev) = event_join_url(c, id).await?;
            (join, Some(ev))
        }
    };
    if !join.starts_with("https://") {
        return Err(bad_arg(format!("`{join}` is not an https Teams join URL")));
    }
    let thread = thread_from_join_url(&join);
    let path = format!(
        "/me/onlineMeetings?$filter={}",
        enc(&format!("JoinWebUrl eq {}", odata_str(&join)))
    );
    let page = match graph_get(c, &path, &NEED_MEETING).await {
        Ok(p) => p,
        // Graph would not say: the join URL alone still names the meeting chat, which is what the
        // transcript, recording and chat tools need.
        Err(e)
            if thread.is_some()
                && (e.status() == Some(403) || matches!(e, GraphError::Token(_))) =>
        {
            tracing::info!(target: "m365", error = %e, "online meeting details unavailable; using the chat id from the join URL");
            let mut out = json!({
                "chat_id": thread,
                "join_url": join,
                "details_unavailable": e.user_message(),
            });
            if let Some(ev) = event {
                out["event"] = ev;
            }
            out["next"] = "`chat_id` → m365_meeting_transcripts / m365_meeting_transcript / \
                           m365_meeting_recordings / m365_chat_messages"
                .into();
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    let Some(m) = page
        .get("value")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    else {
        tracing::info!(target: "m365", "no onlineMeeting matches the join URL");
        return Err(GraphError::Http {
            status: 404,
            code: Some("NotFound".into()),
            message: format!(
                "{} (the join URL may belong to another organization, or the meeting was not \
                 created in Teams)",
                NEED_MEETING.not_found
            ),
            request_id: None,
        });
    };
    let mut out = meeting_summary(m);
    if out.get("chat_id").is_none()
        && let Some(t) = thread
    {
        out["chat_id"] = t.into();
    }
    if let Some(ev) = event {
        out["event"] = ev;
    }
    out["next"] = Value::String(
        "`chat_id` → m365_meeting_transcripts / m365_meeting_transcript / \
         m365_meeting_recordings / m365_chat_messages; meeting `id` → m365_meeting_attendance \
         (and `meeting_id` of the transcript / recording tools)"
            .into(),
    );
    Ok(out)
}

/// The meeting chat id in a Teams join URL:
/// `https://teams.microsoft.com/l/meetup-join/19%3ameeting_X%40thread.v2/0?…` → `19:meeting_X@thread.v2`.
#[must_use]
pub fn thread_from_join_url(join: &str) -> Option<String> {
    let u = url::Url::parse(join).ok()?;
    let mut segs = u.path_segments()?;
    segs.find(|s| *s == "meetup-join")?;
    let raw = segs.next()?;
    let decoded = percent_decode(raw)?;
    (decoded.starts_with("19:") && decoded.contains("@thread")).then_some(decoded)
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The Teams join URL of a calendar event (Outlook REST, or Graph on the direct sign-in), and a
/// compact `{id, subject, start, end}` of it.
async fn event_join_url(c: &GraphClient, id: &str) -> Result<(String, Value), GraphError> {
    let graph = matches!(c.route(Family::Calendar), Route::Graph);
    let (res, select) = if graph {
        (
            Resource::Graph,
            "subject,start,end,isOnlineMeeting,onlineMeeting,onlineMeetingUrl,body",
        )
    } else {
        (
            Resource::Outlook,
            "Subject,Start,End,IsOnlineMeeting,OnlineMeeting,OnlineMeetingUrl,Body",
        )
    };
    let path = format!("/me/events/{}?$select={select}", enc(id));
    let e = c
        .get_json_with(
            res,
            &path,
            &[("Prefer", "outlook.body-content-type=\"text\"")],
        )
        .await
        .map(|e| {
            if graph {
                super::calendar::outlook_shape(e)
            } else {
                e
            }
        })
        .map_err(|e| match e {
            GraphError::Http {
                status: 404,
                code,
                message,
                request_id,
            } => GraphError::Http {
                status: 404,
                code,
                message: format!(
                    "no calendar event with that id (ids come from m365_calendar_view) \
                     (Microsoft said: {message})"
                ),
                request_id,
            },
            e => e,
        })?;
    let mut ev = Map::new();
    ev.insert("id".into(), id.into());
    if let Some(s) = e.get("Subject").and_then(Value::as_str) {
        ev.insert("subject".into(), s.into());
    }
    for (k, out) in [("Start", "start"), ("End", "end")] {
        if let Some(t) = super::local_time_obj(e.get(k)) {
            ev.insert(out.into(), t.into());
        }
    }
    let join = [
        e.pointer("/OnlineMeeting/JoinUrl").and_then(Value::as_str),
        e.get("OnlineMeetingUrl").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|s| s.starts_with("https://"))
    .map(str::to_owned)
    .or_else(|| {
        e.pointer("/Body/Content")
            .and_then(Value::as_str)
            .and_then(teams_link_in)
    });
    match join {
        Some(j) => Ok((j, Value::Object(ev))),
        None => Err(bad_arg(format!(
            "the calendar event `{}` has no Teams meeting link, so it has no transcripts, \
             recordings or meeting chat",
            ev.get("subject").and_then(Value::as_str).unwrap_or(id)
        ))),
    }
}

/// The first `https://teams.microsoft.com/l/meetup-join/...` link in a text body.
fn teams_link_in(body: &str) -> Option<String> {
    const MARK: &str = "https://teams.microsoft.com/l/meetup-join/";
    let start = body.find(MARK)?;
    let rest = &body[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn time_at(v: &Value, ptr: &str) -> Option<String> {
    str_at(v, ptr)
        .filter(|s| !s.starts_with("0001-"))
        .and_then(local_time)
}

/// A meeting participant (`{upn, role, identity: {user: {displayName}}}`) as `Name <upn>`.
fn participant(p: &Value) -> Option<String> {
    let name = str_at(p, "/identity/user/displayName");
    let upn = str_at(p, "/upn");
    match (name, upn) {
        (Some(n), Some(u)) if !n.eq_ignore_ascii_case(u) => Some(format!("{n} <{u}>")),
        (Some(n), _) => Some(n.to_owned()),
        (None, Some(u)) => Some(u.to_owned()),
        (None, None) => None,
    }
}

fn meeting_summary(m: &Value) -> Value {
    let mut o = Map::new();
    if let Some(id) = str_at(m, "/id") {
        o.insert("id".into(), id.into());
    }
    if let Some(s) = str_at(m, "/subject") {
        o.insert("subject".into(), s.into());
    }
    if let Some(t) = time_at(m, "/startDateTime") {
        o.insert("start".into(), t.into());
    }
    if let Some(t) = time_at(m, "/endDateTime") {
        o.insert("end".into(), t.into());
    }
    if let Some(org) = m.pointer("/participants/organizer").and_then(participant) {
        o.insert("organizer".into(), org.into());
    }
    if let Some(list) = m
        .pointer("/participants/attendees")
        .and_then(Value::as_array)
    {
        o.insert(
            "attendees".into(),
            json!({
                "count": list.len(),
                "first": list.iter().filter_map(participant).take(MAX_ATTENDEES).collect::<Vec<_>>(),
            }),
        );
    }
    if let Some(j) = str_at(m, "/joinWebUrl") {
        o.insert("join_url".into(), j.into());
    }
    if let Some(chat) = str_at(m, "/chatInfo/threadId") {
        o.insert("chat_id".into(), chat.into());
    }
    if let Some(id) = str_at(m, "/joinMeetingIdSettings/joinMeetingId") {
        o.insert("join_meeting_id".into(), id.into());
    }
    for (k, out) in [
        ("allowTranscription", "allow_transcription"),
        ("allowRecording", "allow_recording"),
        ("recordAutomatically", "record_automatically"),
    ] {
        if let Some(b) = m.get(k).and_then(Value::as_bool) {
            o.insert(out.into(), b.into());
        }
    }
    Value::Object(o)
}

// ---------------------------------------------------------------------------------------------
// Teams on the web: the Substrate WorkingSetFiles API ([`Resource::Teams`], TEAMS-TOKENS.md)

/// The user's working set of files, which indexes Teams meeting recordings with their
/// transcript embedded as JSON.
pub const WORKING_SET_PATH: &str = "/api/beta/me/WorkingSetFiles/";
/// The `Prefer` header Teams on the web sends with WorkingSetFiles queries.
pub const SUBSTRATE_PREFER: &str = "substrate.flexibleschema,outlook.data-source=\"Substrate\",exchange.behavior=\"SubstrateFiles\"";
const WORKING_SET_SELECT: &str = "SharePointItem,Visualization,\
ItemProperties/Default/MeetingCallId,ItemProperties/Default/DriveId,\
ItemProperties/Default/RecordingStartDateTime,ItemProperties/Default/RecordingEndDateTime,\
ItemProperties/Default/DocumentLink,ItemProperties/Default/TranscriptJson";

const NO_TEAMS_TRANSCRIPT: &str = "no recording with a transcript for this meeting is in your \
    Microsoft 365 working set: the meeting was not transcribed, the transcript is still \
    processing, or it is stored in another organizer's OneDrive and was not shared with you. The \
    meeting chat (m365_chat_messages) shows Teams' recording and transcript notices.";

/// What the user must do when the desktop app has no Teams-on-the-web token.
const TEAMS_UNAVAILABLE: &str = "reading Teams transcripts and recordings needs Microsoft Teams \
    on the web to be signed in inside the theuth desktop app, and it did not provide a Teams \
    token (this desktop version may not capture one yet, or Teams on the web is not signed in). \
    Open the theuth desktop app and sign in to Microsoft Teams when prompted, then retry. \
    Meanwhile the meeting chat (m365_chat_messages) shows Teams' recording and transcript \
    notices.";

/// The recordings of meeting thread `chat_id` in the user's working set, newest first, each
/// with its `TranscriptJson` when Teams transcribed it.
async fn working_set(c: &GraphClient, chat_id: &str) -> Result<Vec<Value>, GraphError> {
    let filter = format!(
        "ItemProperties/Default/MeetingThreadId eq {}",
        odata_str(chat_id)
    );
    let path = format!(
        "{WORKING_SET_PATH}?$filter={}&$orderby={}&$select={}",
        enc(&filter),
        enc("FileCreatedTime desc"),
        enc(WORKING_SET_SELECT)
    );
    let v = match c
        .get_json_with(Resource::Teams, &path, &[("Prefer", SUBSTRATE_PREFER)])
        .await
    {
        Ok(v) => v,
        Err(GraphError::Token(crate::token::TokenError::Unavailable(Resource::Teams))) => {
            return Err(GraphError::Other(TEAMS_UNAVAILABLE.into()));
        }
        Err(e) => return Err(explain(c, e, &NEED_TEAMS).await),
    };
    let items = v
        .get("value")
        .or_else(|| v.get("Items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    tracing::debug!(target: "m365", items = items.len(), "WorkingSetFiles recordings for a meeting thread");
    Ok(items)
}

/// An item's stable id: Substrate `Id`, the SharePoint item's unique id, else its document link.
fn working_set_id(item: &Value) -> Option<&str> {
    [
        "/Id",
        "/SharePointItem/UniqueId",
        "/SharePointItem/Id",
        "/ItemProperties/Default/DocumentLink",
        "/ItemProperties/Default/MeetingCallId",
    ]
    .iter()
    .find_map(|p| str_at(item, p))
}

/// The parsed `TranscriptJson` of a working-set item, when it has entries.
fn transcript_json(item: &Value) -> Option<Vec<Value>> {
    let raw = str_at(item, "/ItemProperties/Default/TranscriptJson")?;
    let v: Value = serde_json::from_str(raw).ok()?;
    let entries = v.get("entries")?.as_array()?;
    (!entries.is_empty()).then(|| entries.clone())
}

/// `TranscriptJson` entries (`{startOffset, endOffset, speakerDisplayName, text}`) as cues.
fn substrate_cues(entries: &[Value]) -> Vec<Line> {
    entries
        .iter()
        .filter_map(|e| {
            Some(Line {
                at: vtt_seconds(str_at(e, "/startOffset")?)?,
                speaker: str_at(e, "/speakerDisplayName").map(str::to_owned),
                text: e
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

/// `00:00:03.0200000` (Substrate's 100 ns offsets) as WebVTT's `00:00:03.020`.
fn vtt_time(s: &str) -> String {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut parts: Vec<u64> = whole.split(':').filter_map(|p| p.parse().ok()).collect();
    while parts.len() < 3 {
        parts.insert(0, 0);
    }
    let ms: String = frac.chars().chain(std::iter::repeat('0')).take(3).collect();
    format!("{:02}:{:02}:{:02}.{ms}", parts[0], parts[1], parts[2])
}

/// `TranscriptJson` entries as WebVTT.
fn substrate_vtt(entries: &[Value]) -> String {
    let mut out = String::from("WEBVTT\n");
    for e in entries {
        let (Some(start), Some(end)) = (str_at(e, "/startOffset"), str_at(e, "/endOffset")) else {
            continue;
        };
        let text = e
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        out.push_str(&format!("\n{} --> {}\n", vtt_time(start), vtt_time(end)));
        match str_at(e, "/speakerDisplayName") {
            Some(sp) => out.push_str(&format!("<v {sp}>{text}</v>\n")),
            None => out.push_str(&format!("{text}\n")),
        }
    }
    out
}

/// A working-set recording, compactly; `transcripts` adds the speakers and entry count.
fn recording_summary(item: &Value, transcripts: bool) -> Value {
    let mut o = Map::new();
    if let Some(id) = working_set_id(item) {
        o.insert("id".into(), id.into());
    }
    if let Some(t) = str_at(item, "/Visualization/Title") {
        o.insert("title".into(), t.into());
    }
    if let Some(t) = time_at(item, "/ItemProperties/Default/RecordingStartDateTime") {
        o.insert("recording_start".into(), t.into());
    }
    if let Some(t) = time_at(item, "/ItemProperties/Default/RecordingEndDateTime") {
        o.insert("recording_end".into(), t.into());
    }
    if let Some(l) =
        str_at(item, "/ItemProperties/Default/DocumentLink").filter(|l| l.starts_with("https://"))
    {
        o.insert("link".into(), l.into());
    }
    let entries = transcript_json(item);
    if transcripts {
        if let Some(es) = &entries {
            let lines = merge_cues(substrate_cues(es));
            let mut speakers: Vec<&str> = Vec::new();
            for l in &lines {
                if let Some(s) = l.speaker.as_deref()
                    && !speakers.contains(&s)
                {
                    speakers.push(s);
                }
            }
            o.insert("speakers".into(), json!(speakers));
            o.insert("entries".into(), es.len().into());
        }
    } else {
        o.insert("has_transcript".into(), entries.is_some().into());
    }
    Value::Object(o)
}

async fn teams_transcript(
    c: &GraphClient,
    chat_id: &str,
    wanted: Option<&str>,
    (format, offset, max_chars): WindowArgs,
) -> Result<Value, GraphError> {
    let items = working_set(c, chat_id).await?;
    let found = items.iter().find_map(|i| {
        if wanted.is_some_and(|w| working_set_id(i) != Some(w)) {
            return None;
        }
        transcript_json(i).map(|es| (i, es))
    });
    let Some((item, entries)) = found else {
        let message = match wanted {
            Some(w) => format!(
                "no transcript `{w}` for this meeting (transcript ids come from \
                 m365_meeting_transcripts with the same chat_id)"
            ),
            None => NO_TEAMS_TRANSCRIPT.to_owned(),
        };
        return Err(GraphError::Http {
            status: 404,
            code: Some("NotFound".into()),
            message,
            request_id: None,
        });
    };
    let mut out = recording_summary(item, false);
    if let Some(o) = out.as_object_mut() {
        o.remove("has_transcript");
        if let Some(id) = o.remove("id") {
            o.insert("transcript_id".into(), id);
        }
        o.insert("source".into(), "teams".into());
        o.insert("chat_id".into(), chat_id.into());
    }
    let lines = merge_cues(substrate_cues(&entries));
    let vtt = if format == TranscriptFormat::Vtt {
        substrate_vtt(&entries)
    } else {
        String::new()
    };
    transcript_window(&mut out, format, &vtt, &lines, offset, max_chars);
    Ok(out)
}

/// A transcript or recording (`callTranscript` / `callRecording`) as `{id, created, ended}`.
fn artifact(a: &Value) -> Option<Value> {
    let mut o = Map::new();
    o.insert("id".into(), str_at(a, "/id")?.into());
    if let Some(t) = time_at(a, "/createdDateTime") {
        o.insert("created".into(), t.into());
    }
    if let Some(t) = time_at(a, "/endDateTime") {
        o.insert("ended".into(), t.into());
    }
    Some(Value::Object(o))
}

fn created_at(a: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(str_at(a, "/createdDateTime")?)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

async fn artifacts(
    c: &GraphClient,
    meeting_id: &str,
    kind: &str,
    need: &Need,
) -> Result<(Vec<Value>, bool), GraphError> {
    let path = format!("/me/onlineMeetings/{}/{kind}?$top=100", enc(meeting_id));
    let mut page = graph_paged(c, &path, MAX_ARTIFACTS, need).await?;
    page.items.sort_by_key(|a| std::cmp::Reverse(created_at(a)));
    Ok((page.items, page.truncated))
}

fn artifact_list(meeting_id: &str, key: &str, items: &[Value], truncated: bool) -> Value {
    let list: Vec<Value> = items.iter().filter_map(artifact).collect();
    let mut out = json!({
        "source": "graph",
        "meeting_id": meeting_id,
        "count": list.len(),
        "truncated": truncated,
        key: list,
    });
    if truncated {
        out["hint"] = format!(
            "more than {MAX_ARTIFACTS} {key}; only {MAX_ARTIFACTS} were read (a long-running \
             recurring meeting): look the meeting up again from a recent occurrence's event"
        )
        .into();
    }
    out
}

/// The `chat_id` / `meeting_id` pair of a meeting-artifact call: trimmed, at least one present.
fn meeting_refs<'a>(
    chat_id: Option<&'a str>,
    meeting_id: Option<&'a str>,
) -> Result<(Option<&'a str>, Option<&'a str>), GraphError> {
    let chat = chat_id.map(str::trim).filter(|s| !s.is_empty());
    let meeting = meeting_id.map(str::trim).filter(|s| !s.is_empty());
    if chat.is_none() && meeting.is_none() {
        return Err(bad_arg(
            "pass the meeting's `chat_id` (19:meeting_…@thread.v2, from m365_meeting_lookup or \
             m365_chats) and/or its `meeting_id` (from m365_meeting_lookup)",
        ));
    }
    Ok((chat, meeting))
}

/// Whether the Teams-on-the-web route (Substrate) can run: the direct sign-in has Graph tokens
/// only, so its transcript and recording tools go through Graph by meeting id.
fn teams_route(c: &GraphClient) -> bool {
    !matches!(c.kind(), BackendKind::Direct)
}

/// The online meeting id of meeting chat `chat_id`, through Graph: the chat's
/// `onlineMeetingInfo.joinWebUrl`, then the `onlineMeeting` with that join URL. Used on the
/// direct sign-in when only a `chat_id` is given.
async fn meeting_id_for_chat(c: &GraphClient, chat_id: &str) -> Result<String, GraphError> {
    let chat = graph_get(
        c,
        &format!("/chats/{}?$select=onlineMeetingInfo", enc(chat_id)),
        &NEED_CHATS,
    )
    .await?;
    let join = str_at(&chat, "/onlineMeetingInfo/joinWebUrl").ok_or_else(|| {
        bad_arg(format!(
            "the chat `{chat_id}` is not a Teams meeting chat, so it has no transcripts or \
             recordings (meeting chat ids come from m365_meeting_lookup)"
        ))
    })?;
    let path = format!(
        "/me/onlineMeetings?$filter={}",
        enc(&format!("JoinWebUrl eq {}", odata_str(join)))
    );
    let page = graph_get(c, &path, &NEED_MEETING).await?;
    page.get("value")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|m| str_at(m, "/id"))
        .map(str::to_owned)
        .ok_or_else(|| GraphError::Http {
            status: 404,
            code: Some("NotFound".into()),
            message: format!(
                "{} (the meeting chat's join URL matched no online meeting)",
                NEED_MEETING.not_found
            ),
            request_id: None,
        })
}

/// The meeting id of the Graph route: `meeting`, else looked up from `chat` (one of the two is
/// always present after [`meeting_refs`]).
async fn graph_meeting_id(
    c: &GraphClient,
    chat: Option<&str>,
    meeting: Option<&str>,
) -> Result<String, GraphError> {
    match (meeting, chat) {
        (Some(m), _) => Ok(m.to_owned()),
        (None, Some(chat)) => meeting_id_for_chat(c, chat).await,
        (None, None) => Err(bad_arg("pass the meeting's `chat_id` or `meeting_id`")),
    }
}

/// The Graph route failed: when the Teams route failed first, say what each one answered.
fn after_teams(teams: Option<GraphError>, graph: GraphError) -> GraphError {
    match teams {
        Some(t) => GraphError::Other(format!(
            "through Teams on the web: {} Through Microsoft Graph: {}",
            t.user_message(),
            graph.user_message()
        )),
        None => graph,
    }
}

/// `m365_meeting_transcripts`.
pub async fn meeting_transcripts(
    c: &GraphClient,
    args: MeetingRefArgs,
) -> Result<Value, GraphError> {
    let (chat, meeting) = meeting_refs(args.chat_id.as_deref(), args.meeting_id.as_deref())?;
    let mut teams_failed = None;
    if let Some(chat) = chat.filter(|_| teams_route(c)) {
        match working_set(c, chat).await {
            Ok(items) => {
                let list: Vec<Value> = items
                    .iter()
                    .filter(|i| transcript_json(i).is_some())
                    .map(|i| recording_summary(i, true))
                    .collect();
                let mut out = json!({
                    "source": "teams",
                    "chat_id": chat,
                    "count": list.len(),
                    "truncated": false,
                    "transcripts": list,
                });
                if list.is_empty() {
                    out["note"] = NO_TEAMS_TRANSCRIPT.into();
                }
                return Ok(out);
            }
            Err(e) if meeting.is_some() => {
                tracing::info!(target: "m365", error = %e, "Teams transcripts unavailable; trying Microsoft Graph");
                teams_failed = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    let id = graph_meeting_id(c, chat, meeting).await?;
    let id = id.as_str();
    let (items, truncated) = match artifacts(c, id, "transcripts", &NEED_TRANSCRIPTS).await {
        Ok(r) => r,
        Err(e) => return Err(after_teams(teams_failed, e)),
    };
    let mut out = artifact_list(id, "transcripts", &items, truncated);
    if items.is_empty() {
        out["note"] =
            "no transcripts: the meeting was not transcribed, or it has not ended yet".into();
    }
    Ok(out)
}

/// `m365_meeting_recordings`.
pub async fn meeting_recordings(
    c: &GraphClient,
    args: MeetingRefArgs,
) -> Result<Value, GraphError> {
    let (chat, meeting) = meeting_refs(args.chat_id.as_deref(), args.meeting_id.as_deref())?;
    let mut teams_failed = None;
    if let Some(chat) = chat.filter(|_| teams_route(c)) {
        match working_set(c, chat).await {
            Ok(items) => {
                let list: Vec<Value> = items.iter().map(|i| recording_summary(i, false)).collect();
                let mut out = json!({
                    "source": "teams",
                    "chat_id": chat,
                    "count": list.len(),
                    "truncated": false,
                    "recordings": list,
                });
                if list.is_empty() {
                    out["note"] = "no recordings of this meeting are in your Microsoft 365 \
                                   working set: it was not recorded, the recording is still \
                                   processing, or it was not shared with you"
                        .into();
                }
                return Ok(out);
            }
            Err(e) if meeting.is_some() => {
                tracing::info!(target: "m365", error = %e, "Teams recordings unavailable; trying Microsoft Graph");
                teams_failed = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    let id = graph_meeting_id(c, chat, meeting).await?;
    match artifacts(c, &id, "recordings", &NEED_RECORDINGS).await {
        Ok((items, truncated)) => Ok(artifact_list(&id, "recordings", &items, truncated)),
        Err(e) => Err(after_teams(teams_failed, e)),
    }
}

/// `m365_meeting_transcript`.
pub async fn meeting_transcript(
    c: &GraphClient,
    args: MeetingTranscriptArgs,
) -> Result<Value, GraphError> {
    let (chat, meeting) = meeting_refs(args.chat_id.as_deref(), args.meeting_id.as_deref())?;
    let window_args = (
        args.format,
        args.offset.unwrap_or(0),
        args.max_chars
            .unwrap_or(DEFAULT_TRANSCRIPT_CHARS)
            .clamp(1000, MAX_TRANSCRIPT_CHARS),
    );
    let wanted = args
        .transcript_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut teams_failed = None;
    if let Some(chat) = chat.filter(|_| teams_route(c)) {
        match teams_transcript(c, chat, wanted, window_args).await {
            Ok(v) => return Ok(v),
            Err(e) if meeting.is_some() => {
                tracing::info!(target: "m365", error = %e, "Teams transcript unavailable; trying Microsoft Graph");
                teams_failed = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    let id = graph_meeting_id(c, chat, meeting).await?;
    graph_transcript(c, &id, wanted, window_args)
        .await
        .map_err(|e| after_teams(teams_failed, e))
}

type WindowArgs = (TranscriptFormat, usize, usize);

async fn graph_transcript(
    c: &GraphClient,
    meeting: &str,
    wanted: Option<&str>,
    (format, offset, max_chars): WindowArgs,
) -> Result<Value, GraphError> {
    let (transcript_id, meta) = match wanted {
        Some(t) => (t.to_owned(), None),
        None => {
            let (items, _) = artifacts(c, meeting, "transcripts", &NEED_TRANSCRIPTS).await?;
            let newest = items
                .first()
                .and_then(artifact)
                .ok_or_else(|| GraphError::Http {
                    status: 404,
                    code: Some("NotFound".into()),
                    message: "this meeting has no transcripts: it was not transcribed, or it has \
                          not ended yet"
                        .into(),
                    request_id: None,
                })?;
            let id = newest["id"].as_str().unwrap_or_default().to_owned();
            (id, Some(newest))
        }
    };
    let path = format!(
        "/me/onlineMeetings/{}/transcripts/{}/content?$format=text/vtt",
        enc(meeting),
        enc(&transcript_id)
    );
    let (_, bytes) = match c.get_bytes(Resource::Graph, &path, "text/vtt").await {
        Ok(b) => b,
        Err(e) => return Err(explain(c, e, &NEED_TRANSCRIPTS).await),
    };
    let vtt = String::from_utf8_lossy(&bytes);
    let vtt = vtt.trim_start_matches('\u{feff}');
    let mut out = json!({
        "source": "graph",
        "meeting_id": meeting,
        "transcript_id": transcript_id,
    });
    if let Some(m) = meta {
        for k in ["created", "ended"] {
            if let Some(v) = m.get(k) {
                out[k] = v.clone();
            }
        }
    }
    let lines = if format == TranscriptFormat::Text {
        vtt_lines(vtt)
    } else {
        Vec::new()
    };
    transcript_window(&mut out, format, vtt, &lines, offset, max_chars);
    Ok(out)
}

/// Fill `out` with one window of a transcript: `content` (text lines or the VTT), `speakers`,
/// `offset`, `total_chars`, `truncated`, and `next_offset` + `hint` when more follows.
fn transcript_window(
    out: &mut Value,
    format: TranscriptFormat,
    vtt: &str,
    lines: &[Line],
    offset: usize,
    max_chars: usize,
) {
    let full = match format {
        TranscriptFormat::Vtt => vtt.to_owned(),
        TranscriptFormat::Text => {
            let mut speakers: Vec<&str> = Vec::new();
            for l in lines {
                if let Some(s) = l.speaker.as_deref()
                    && !speakers.contains(&s)
                {
                    speakers.push(s);
                }
            }
            out["speakers"] = json!(speakers);
            lines
                .iter()
                .map(Line::render)
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    let total = full.chars().count();
    let (content, next) = window(&full, offset, max_chars);
    out["format"] = match format {
        TranscriptFormat::Text => "text",
        TranscriptFormat::Vtt => "vtt",
    }
    .into();
    out["offset"] = offset.min(total).into();
    out["total_chars"] = total.into();
    out["truncated"] = next.is_some().into();
    out["content"] = content.into();
    if let Some(n) = next {
        out["next_offset"] = n.into();
        out["hint"] = format!(
            "the transcript continues: call again with offset: {n} (same ids) for the next part"
        )
        .into();
    }
    if total == 0 {
        out["note"] = "the transcript is empty".into();
    }
}

/// Characters `[offset, offset + max)` of `s`, cut back to the last line break when more
/// follows; and the offset of what follows, if anything does.
fn window(s: &str, offset: usize, max: usize) -> (String, Option<usize>) {
    let rest: String = s.chars().skip(offset).collect();
    let n = rest.chars().count();
    if n <= max {
        return (rest, None);
    }
    let head: String = rest.chars().take(max).collect();
    let cut = match head.rfind('\n') {
        Some(i) if i > 0 => &head[..i],
        _ => head.as_str(),
    };
    let taken = cut.chars().count();
    let skip_newline = usize::from(rest.chars().nth(taken) == Some('\n'));
    (cut.to_owned(), Some(offset + taken + skip_newline))
}

/// One merged transcript line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Seconds from the start.
    pub at: u64,
    /// The speaker, if the cue named one.
    pub speaker: Option<String>,
    /// The spoken text.
    pub text: String,
}

impl Line {
    /// `[hh:mm:ss] Speaker: text`.
    #[must_use]
    pub fn render(&self) -> String {
        let (h, m, s) = (self.at / 3600, self.at / 60 % 60, self.at % 60);
        match &self.speaker {
            Some(sp) => format!("[{h:02}:{m:02}:{s:02}] {sp}: {}", self.text),
            None => format!("[{h:02}:{m:02}:{s:02}] {}", self.text),
        }
    }
}

/// Longest merged line before a new one starts for the same speaker.
const MERGE_CHARS: usize = 1200;

/// Cues as lines: whitespace collapsed, empty cues dropped, consecutive cues of one speaker
/// merged (up to [`MERGE_CHARS`]).
fn merge_cues(cues: impl IntoIterator<Item = Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    for Line { at, speaker, text } in cues {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.speaker == speaker
            && last.text.len() + text.len() < MERGE_CHARS
        {
            last.text.push(' ');
            last.text.push_str(&text);
            continue;
        }
        out.push(Line { at, speaker, text });
    }
    out
}

/// WebVTT cues as merged lines (see [`merge_cues`]).
#[must_use]
pub fn vtt_lines(vtt: &str) -> Vec<Line> {
    let vtt = vtt.replace("\r\n", "\n").replace('\r', "\n");
    let cues = vtt.split("\n\n").filter_map(|block| {
        let lines: Vec<&str> = block.lines().collect();
        let ti = lines.iter().position(|l| l.contains("-->"))?;
        let at = lines[ti]
            .split("-->")
            .next()
            .and_then(|s| vtt_seconds(s.trim()))?;
        let (speaker, text) = cue_voice(&lines[ti + 1..].join(" "));
        Some(Line { at, speaker, text })
    });
    merge_cues(cues)
}

/// `hh:mm:ss.mmm`, `mm:ss.mmm` or Teams' unpadded `0:0:5.32` as whole seconds.
fn vtt_seconds(s: &str) -> Option<u64> {
    let s = s.split_whitespace().next()?;
    let whole = s.split(['.', ',']).next()?;
    let mut secs = 0u64;
    let parts: Vec<&str> = whole.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    for p in parts {
        secs = secs * 60 + p.parse::<u64>().ok()?;
    }
    Some(secs)
}

/// `<v Speaker>text</v>` → (`Speaker`, `text`); other tags dropped, entities decoded.
fn cue_voice(raw: &str) -> (Option<String>, String) {
    let mut speaker = None;
    if let Some(i) = raw.find("<v")
        && let Some(end) = raw[i..].find('>')
    {
        let tag = &raw[i + 2..i + end];
        // `<v Name>` or `<v.class Name>`
        let name = tag
            .trim_start_matches(|c: char| c != ' ' && c != '\t')
            .trim();
        if !name.is_empty() {
            speaker = Some(decode_entities(name));
        }
    }
    let text = decode_entities(&strip_tags(raw));
    (speaker, text)
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `m365_meeting_attendance`.
pub async fn meeting_attendance(
    c: &GraphClient,
    args: MeetingAttendanceArgs,
) -> Result<Value, GraphError> {
    let meeting = required(&args.meeting_id, "meeting_id")?;
    let base = format!("/me/onlineMeetings/{}/attendanceReports", enc(meeting));
    let mut page = graph_paged(c, &base, MAX_ARTIFACTS, &NEED_ATTENDANCE).await?;
    let start_of = |r: &Value| {
        str_at(r, "/meetingStartDateTime")
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc))
    };
    page.items.sort_by_key(|r| std::cmp::Reverse(start_of(r)));
    let reports: Vec<Value> = page
        .items
        .iter()
        .filter_map(|r| {
            let mut o = Map::new();
            o.insert("id".into(), str_at(r, "/id")?.into());
            if let Some(t) = time_at(r, "/meetingStartDateTime") {
                o.insert("start".into(), t.into());
            }
            if let Some(t) = time_at(r, "/meetingEndDateTime") {
                o.insert("end".into(), t.into());
            }
            if let Some(n) = r.get("totalParticipantCount").and_then(Value::as_u64) {
                o.insert("participants".into(), n.into());
            }
            Some(Value::Object(o))
        })
        .collect();
    let mut out = json!({
        "meeting_id": meeting,
        "count": reports.len(),
        "reports": reports,
    });
    let report_id = match args
        .report_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(r) => Some(r.to_owned()),
        None => reports
            .first()
            .and_then(|r| r["id"].as_str())
            .map(str::to_owned),
    };
    let Some(report_id) = report_id else {
        out["truncated"] = false.into();
        out["note"] = "no attendance reports: the meeting has not taken place, or this account \
                       is not its organizer or a co-organizer"
            .into();
        return Ok(out);
    };
    let path = format!("{base}/{}/attendanceRecords", enc(&report_id));
    let records = graph_paged(c, &path, MAX_ATTENDANCE_RECORDS, &NEED_ATTENDANCE).await?;
    let list: Vec<Value> = records.items.iter().map(attendance_record).collect();
    out["report_id"] = report_id.into();
    out["attendees"] = json!({ "count": list.len(), "list": list });
    let truncated = page.truncated || records.truncated;
    out["truncated"] = truncated.into();
    if truncated {
        out["hint"] = format!(
            "more than {MAX_ARTIFACTS} reports or {MAX_ATTENDANCE_RECORDS} attendees; only the \
             first were read: pass a specific `report_id`"
        )
        .into();
    }
    Ok(out)
}

fn attendance_record(r: &Value) -> Value {
    let mut o = Map::new();
    if let Some(n) = str_at(r, "/identity/displayName") {
        o.insert("name".into(), n.into());
    }
    if let Some(e) = str_at(r, "/emailAddress") {
        o.insert("email".into(), e.into());
    }
    if let Some(role) = str_at(r, "/role") {
        o.insert("role".into(), role.into());
    }
    let intervals = r
        .get("attendanceIntervals")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if let Some(t) = intervals.first().and_then(|i| time_at(i, "/joinDateTime")) {
        o.insert("joined".into(), t.into());
    }
    if let Some(t) = intervals.last().and_then(|i| time_at(i, "/leaveDateTime")) {
        o.insert("left".into(), t.into());
    }
    if let Some(s) = r.get("totalAttendanceInSeconds").and_then(Value::as_u64) {
        o.insert("minutes".into(), ((s + 30) / 60).into());
    }
    if intervals.len() > 1 {
        o.insert("sessions".into(), intervals.len().into());
    }
    Value::Object(o)
}

// ---------------------------------------------------------------------------------------------
// Chats

const CHATS_FULL: &str = "/me/chats?$top=50&$expand=members,lastMessagePreview&$orderby=lastMessagePreview/createdDateTime%20desc";
const CHATS_LEAN: &str = "/me/chats?$top=50&$expand=lastMessagePreview&$orderby=lastMessagePreview/createdDateTime%20desc";

/// `m365_chats`.
pub async fn chats(c: &GraphClient, args: ChatsArgs) -> Result<Value, GraphError> {
    let top = args.top.unwrap_or(DEFAULT_CHATS).clamp(1, MAX_CHATS);
    let words: Vec<String> = args
        .query
        .as_deref()
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let filtering = args.chat_type.is_some() || !words.is_empty();
    let scan = if filtering { MAX_CHATS } else { top };
    let page = match c.paged(Resource::Graph, CHATS_FULL, scan).await {
        Ok(p) => p,
        // Members and the last message preview together are documented separately; a tenant that
        // refuses the combination still answers without members.
        Err(GraphError::Http { status: 400, .. }) => {
            tracing::info!(target: "m365", "chats with $expand=members,lastMessagePreview refused (400); retrying without members");
            graph_paged(c, CHATS_LEAN, scan, &NEED_CHATS).await?
        }
        Err(e) => return Err(explain(c, e, &NEED_CHATS).await),
    };
    let matching: Vec<&Value> = page
        .items
        .iter()
        .filter(|ch| {
            args.chat_type
                .is_none_or(|k| str_at(ch, "/chatType") == Some(k.graph()))
        })
        .filter(|ch| {
            if words.is_empty() {
                return true;
            }
            let hay = chat_haystack(ch);
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect();
    let list: Vec<Value> = matching
        .iter()
        .take(top)
        .map(|ch| chat_summary(ch))
        .collect();
    let truncated = matching.len() > list.len() || page.truncated;
    let mut out = json!({
        "count": list.len(),
        "truncated": truncated,
        "chats": list,
    });
    if truncated {
        out["hint"] = if filtering {
            format!(
                "only the {scan} most recently active chats were searched and up to {top} \
                 returned: raise `top` or use a more specific `query`"
            )
        } else {
            format!("more chats exist: raise `top` (at most {MAX_CHATS}) or filter with `chat_type` / `query`")
        }
        .into();
    }
    Ok(out)
}

fn member_name(m: &Value) -> Option<String> {
    str_at(m, "/displayName")
        .or_else(|| str_at(m, "/email"))
        .map(str::to_owned)
}

fn chat_haystack(ch: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = str_at(ch, "/topic") {
        parts.push(t.to_owned());
    }
    if let Some(ms) = ch.get("members").and_then(Value::as_array) {
        parts.extend(ms.iter().filter_map(member_name));
        parts.extend(
            ms.iter()
                .filter_map(|m| str_at(m, "/email").map(str::to_owned)),
        );
    }
    parts.join("\n").to_lowercase()
}

fn chat_summary(ch: &Value) -> Value {
    let mut o = Map::new();
    if let Some(id) = str_at(ch, "/id") {
        o.insert("id".into(), id.into());
    }
    let kind = match str_at(ch, "/chatType") {
        Some("oneOnOne") => "one_on_one",
        Some("group") => "group",
        Some("meeting") => "meeting",
        Some(other) => other,
        None => "unknown",
    };
    o.insert("kind".into(), kind.into());
    if let Some(t) = str_at(ch, "/topic") {
        o.insert("topic".into(), t.into());
    }
    if let Some(ms) = ch.get("members").and_then(Value::as_array) {
        let names: Vec<String> = ms.iter().filter_map(member_name).collect();
        o.insert(
            "members".into(),
            json!({ "count": ms.len(), "first": names.into_iter().take(MAX_MEMBERS).collect::<Vec<_>>() }),
        );
    }
    if let Some(p) = ch.get("lastMessagePreview").filter(|p| !p.is_null()) {
        let mut last = Map::new();
        if let Some(t) = time_at(p, "/createdDateTime") {
            last.insert("at".into(), t.into());
        }
        if let Some(f) = sender(p.get("from")) {
            last.insert("from".into(), f.into());
        }
        if p.get("isDeleted").and_then(Value::as_bool) == Some(true) {
            last.insert("deleted".into(), true.into());
        } else if let Some(b) = str_at(p, "/body/content") {
            let text = body_text(b, str_at(p, "/body/contentType"));
            if !text.is_empty() {
                last.insert("text".into(), clip(&text, 200).into());
            }
        }
        if !last.is_empty() {
            o.insert("last_message".into(), Value::Object(last));
        }
    } else if let Some(t) = time_at(ch, "/lastUpdatedDateTime") {
        o.insert("updated".into(), t.into());
    }
    if let Some(j) = str_at(ch, "/onlineMeetingInfo/joinWebUrl") {
        o.insert("join_url".into(), j.into());
    }
    if let Some(u) = str_at(ch, "/webUrl") {
        o.insert("web_url".into(), u.into());
    }
    Value::Object(o)
}

/// A message's `from` (`{user|application|device: {displayName}}`).
fn sender(from: Option<&Value>) -> Option<String> {
    let f = from.filter(|f| !f.is_null())?;
    ["user", "application", "device"]
        .iter()
        .find_map(|k| str_at(f, &format!("/{k}/displayName")).map(str::to_owned))
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// A chat message body as plain text: HTML tags dropped (block ends and `<br>` become line
/// breaks, `<at>` mentions `@Name`, emoji their `alt`), entities decoded, whitespace collapsed and
/// blank lines dropped.
#[must_use]
pub fn body_text(content: &str, content_type: Option<&str>) -> String {
    let text = if content_type.is_some_and(|t| t.eq_ignore_ascii_case("text")) {
        content.to_owned()
    } else {
        html_to_text(content)
    };
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&decode_entities(&rest[..i]));
        let Some(end) = rest[i..].find('>') else {
            out.push_str(&decode_entities(&rest[i..]));
            return out;
        };
        let tag = &rest[i + 1..i + end];
        rest = &rest[i + end + 1..];
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        let closing = tag.starts_with('/');
        match name.as_str() {
            "br" => out.push('\n'),
            "p" | "div" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" => {
                out.push('\n');
            }
            "li" if !closing => out.push_str("\n- "),
            "at" if !closing => out.push('@'),
            "emoji" | "img" if !closing => {
                if let Some(alt) = attr(tag, "alt") {
                    out.push_str(&decode_entities(alt));
                }
            }
            _ => {}
        }
    }
    out.push_str(&decode_entities(rest));
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let i = tag.find(&key)? + key.len();
    let end = tag[i..].find('"')?;
    Some(&tag[i..i + end])
}

/// `m365_chat_messages`.
pub async fn chat_messages(c: &GraphClient, args: ChatMessagesArgs) -> Result<Value, GraphError> {
    let chat = required(&args.chat_id, "chat_id")?;
    let top = args.top.unwrap_or(DEFAULT_MESSAGES).clamp(1, MAX_MESSAGES);
    let path = format!(
        "/me/chats/{}/messages?$top={}&$orderby=createdDateTime%20desc",
        enc(chat),
        top.min(50)
    );
    let page = graph_paged(c, &path, top, &NEED_CHAT_MESSAGES).await?;
    let mut list: Vec<Value> = page.items.iter().filter_map(message).collect();
    list.reverse();
    let mut out = json!({
        "chat_id": chat,
        "count": list.len(),
        "truncated": page.truncated,
        "order": "oldest first (of the newest messages)",
        "messages": list,
    });
    if page.truncated {
        out["hint"] = format!(
            "older messages exist: raise `top` (at most {MAX_MESSAGES}) to read further back"
        )
        .into();
    }
    Ok(out)
}

/// A chat message, compactly; `None` for a deleted message.
fn message(m: &Value) -> Option<Value> {
    if str_at(m, "/deletedDateTime").is_some() {
        return None;
    }
    let mut o = Map::new();
    if let Some(id) = str_at(m, "/id") {
        o.insert("id".into(), id.into());
    }
    if let Some(t) = time_at(m, "/createdDateTime") {
        o.insert("at".into(), t.into());
    }
    if let Some(f) = sender(m.get("from")) {
        o.insert("from".into(), f.into());
    }
    if let Some(t) = str_at(m, "/messageType").filter(|t| *t != "message") {
        o.insert("type".into(), t.into());
    }
    if let Some(s) = str_at(m, "/subject") {
        o.insert("subject".into(), s.into());
    }
    if let Some(b) = str_at(m, "/body/content") {
        let text = body_text(b, str_at(m, "/body/contentType"));
        if !text.is_empty() {
            o.insert("text".into(), clip(&text, MESSAGE_CHARS).into());
        }
    }
    if let Some(atts) = m.get("attachments").and_then(Value::as_array) {
        let list: Vec<Value> = atts.iter().filter_map(attachment).collect();
        if !list.is_empty() {
            o.insert("attachments".into(), Value::Array(list));
        }
    }
    if let Some(ev) = m
        .get("eventDetail")
        .filter(|e| !e.is_null())
        .and_then(event_detail)
    {
        o.insert("event".into(), ev);
    }
    if str_at(m, "/lastEditedDateTime").is_some() {
        o.insert("edited".into(), true.into());
    }
    Some(Value::Object(o))
}

fn attachment(a: &Value) -> Option<Value> {
    let mut o = Map::new();
    if let Some(n) = str_at(a, "/name") {
        o.insert("name".into(), n.into());
    }
    let ct = str_at(a, "/contentType");
    match ct {
        Some("reference") | None => {}
        Some(t) => {
            o.insert("type".into(), t.into());
        }
    }
    if let Some(u) = str_at(a, "/contentUrl").filter(|u| u.starts_with("https://")) {
        o.insert("url".into(), u.into());
    }
    // Cards (adaptive / hero / meeting recap) carry their text in `content` JSON.
    if ct.is_some_and(|t| t.starts_with("application/vnd.microsoft.card"))
        && let Some(text) = str_at(a, "/content").map(card_text)
        && !text.is_empty()
    {
        o.insert("text".into(), clip(&text, 1000).into());
    }
    (!o.is_empty()).then_some(Value::Object(o))
}

/// The visible strings of a card's JSON `content` (`text` / `title` / `subtitle` fields).
fn card_text(content: &str) -> String {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    if matches!(k.as_str(), "text" | "title" | "subtitle")
                        && let Some(s) = v.as_str()
                    {
                        let s = s.trim();
                        if !s.is_empty() {
                            out.push(s.to_owned());
                        }
                    } else {
                        walk(v, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let Ok(v) = serde_json::from_str::<Value>(content) else {
        return String::new();
    };
    let mut parts = Vec::new();
    walk(&v, &mut parts);
    parts.join("\n")
}

/// A system message's `eventDetail` as `{kind, ...}`: the meeting / recording / transcript
/// notices Teams posts into a meeting chat.
fn event_detail(e: &Value) -> Option<Value> {
    let t = str_at(e, "/@odata.type")?
        .trim_start_matches('#')
        .trim_start_matches("microsoft.graph.");
    let kind = t.trim_end_matches("EventMessageDetail");
    let mut o = Map::new();
    o.insert("kind".into(), kind.into());
    match kind {
        "callRecording" => {
            if let Some(n) = str_at(e, "/callRecordingDisplayName") {
                o.insert("name".into(), n.into());
            }
            if let Some(u) = str_at(e, "/callRecordingUrl").filter(|u| u.starts_with("https://")) {
                o.insert("url".into(), u.into());
            }
            if let Some(d) = str_at(e, "/callRecordingDuration") {
                o.insert("duration".into(), d.into());
            }
            if let Some(s) = str_at(e, "/callRecordingStatus") {
                o.insert("status".into(), s.into());
            }
        }
        "callTranscript" => {
            o.insert(
                "note".into(),
                "a transcript is available: m365_meeting_transcripts lists it".into(),
            );
        }
        "callEnded" => {
            if let Some(d) = str_at(e, "/callDuration") {
                o.insert("duration".into(), d.into());
            }
            if let Some(ps) = e.get("callParticipants").and_then(Value::as_array) {
                let names: Vec<String> = ps
                    .iter()
                    .filter_map(|p| sender(p.get("participant")))
                    .collect();
                o.insert("participants".into(), json!(names));
            }
        }
        "membersAdded" | "membersDeleted" | "membersJoined" | "membersLeft" => {
            if let Some(ms) = e.get("members").and_then(Value::as_array) {
                let names: Vec<String> = ms
                    .iter()
                    .filter_map(|m| str_at(m, "/displayName").map(str::to_owned))
                    .collect();
                o.insert("members".into(), json!(names));
            }
        }
        "chatRenamed" => {
            if let Some(t) = str_at(e, "/chatDisplayName") {
                o.insert("topic".into(), t.into());
            }
        }
        _ => {}
    }
    if let Some(by) = sender(e.get("initiator")) {
        o.insert("by".into(), by.into());
    }
    Some(Value::Object(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEAMS_VTT: &str = "WEBVTT\r\n\r\n\
        0f1e2d3c-aaaa-bbbb-cccc-111122223333/12-0\r\n\
        00:00:03.020 --> 00:00:05.120\r\n\
        <v Ada Lovelace>Good morning, everyone.</v>\r\n\r\n\
        0f1e2d3c-aaaa-bbbb-cccc-111122223333/13-0\r\n\
        00:00:05.400 --> 00:00:07.000\r\n\
        <v Ada Lovelace>Let&apos;s start with the budget.</v>\r\n\r\n\
        1:02:03.5 --> 1:02:04.0\r\n\
        <v Charles Babbage>Agreed &amp; noted.</v>\r\n\r\n\
        00:10.000 --> 00:11.000\r\n\
        no voice here\r\n";

    #[test]
    fn vtt_becomes_merged_speaker_lines() {
        let lines = vtt_lines(TEAMS_VTT);
        let rendered: Vec<String> = lines.iter().map(Line::render).collect();
        assert_eq!(
            rendered,
            vec![
                "[00:00:03] Ada Lovelace: Good morning, everyone. Let's start with the budget.",
                "[01:02:03] Charles Babbage: Agreed & noted.",
                "[00:00:10] no voice here",
            ]
        );
    }

    #[test]
    fn window_cuts_on_line_breaks_and_resumes() {
        let s = "aaaa\nbbbb\ncccc";
        let (first, next) = window(s, 0, 7);
        assert_eq!(first, "aaaa");
        assert_eq!(next, Some(5));
        let (second, next) = window(s, 5, 7);
        assert_eq!(second, "bbbb");
        let (third, next) = window(s, next.unwrap(), 7);
        assert_eq!(third, "cccc");
        assert_eq!(next, None);
        assert_eq!(window(s, 99, 7), (String::new(), None));
    }

    #[test]
    fn chat_html_becomes_text() {
        let html = "<div><p>Hi <at id=\"0\">Ada</at>,</p><p>see&nbsp;notes &amp; slides<br>thanks \
                    <emoji id=\"smile\" alt=\"🙂\" title=\"Smile\"></emoji></p><ul><li>one</li><li>two</li></ul></div>";
        assert_eq!(
            body_text(html, Some("html")),
            "Hi @Ada,\nsee notes & slides\nthanks 🙂\n- one\n- two"
        );
        assert_eq!(
            body_text("plain <b>kept</b>", Some("text")),
            "plain <b>kept</b>"
        );
    }

    #[test]
    fn finds_a_teams_link_in_a_text_body() {
        let body = "Join: <https://teams.microsoft.com/l/meetup-join/19%3ameeting_X%40thread.v2/0?context=%7b%7d> \nMeeting ID: 1";
        assert_eq!(
            teams_link_in(body).as_deref(),
            Some(
                "https://teams.microsoft.com/l/meetup-join/19%3ameeting_X%40thread.v2/0?context=%7b%7d"
            )
        );
        assert!(teams_link_in("no link").is_none());
    }

    #[test]
    fn forbidden_messages_name_the_permission() {
        let m = forbidden_message(
            &NEED_TRANSCRIPTS,
            NEED_TRANSCRIPTS.holder(),
            Some(false),
            "Insufficient privileges",
        );
        assert!(m.contains("OnlineMeetingTranscript.Read.All"), "{m}");
        assert!(m.contains("does not carry it"), "{m}");
        assert!(m.contains("Outlook on the web"), "{m}");
        let m = forbidden_message(&NEED_TRANSCRIPTS, DIRECT_HOLDER, Some(false), "Forbidden");
        assert!(
            m.contains("the token theuth's direct Microsoft 365 sign-in holds"),
            "{m}"
        );
        assert!(!m.contains("Outlook on the web"), "{m}");
        let m = forbidden_message(
            &NEED_ATTENDANCE,
            NEED_ATTENDANCE.holder(),
            Some(true),
            "Forbidden",
        );
        assert!(m.contains("not the meeting organizer"), "{m}");
        let m = forbidden_message(
            &NEED_TRANSCRIPTS,
            NEED_TRANSCRIPTS.holder(),
            None,
            "Graph API access to transcripts is disabled for this tenant.",
        );
        assert!(m.contains("tenant administrator"), "{m}");
    }

    #[test]
    fn the_meeting_chat_id_comes_from_the_join_url() {
        assert_eq!(
            thread_from_join_url(
                "https://teams.microsoft.com/l/meetup-join/19%3ameeting_NjA2MmY4%40thread.v2/0?context=%7b%7d"
            )
            .as_deref(),
            Some("19:meeting_NjA2MmY4@thread.v2")
        );
        assert!(
            thread_from_join_url("https://teams.microsoft.com/l/chat/19%3ax%40thread.v2/0")
                .is_none()
        );
        assert!(thread_from_join_url("https://teams.microsoft.com/l/meetup-join/%zz/0").is_none());
        assert!(thread_from_join_url("not a url").is_none());
    }

    #[test]
    fn substrate_transcripts_become_lines_and_vtt() {
        let entries = vec![
            json!({"startOffset": "00:00:03.0200000", "endOffset": "00:00:05.1200000", "speakerDisplayName": "Ada Lovelace", "text": "Good morning."}),
            json!({"startOffset": "00:00:05.4000000", "endOffset": "00:00:07.0000000", "speakerDisplayName": "Ada Lovelace", "text": "Budget first."}),
            json!({"startOffset": "01:02:03.5000000", "endOffset": "01:02:04.0000000", "speakerDisplayName": "", "text": "Agreed."}),
        ];
        let lines: Vec<String> = merge_cues(substrate_cues(&entries))
            .iter()
            .map(Line::render)
            .collect();
        assert_eq!(
            lines,
            vec![
                "[00:00:03] Ada Lovelace: Good morning. Budget first.",
                "[01:02:03] Agreed.",
            ]
        );
        let vtt = substrate_vtt(&entries);
        assert!(
            vtt.starts_with(
                "WEBVTT\n\n00:00:03.020 --> 00:00:05.120\n<v Ada Lovelace>Good morning.</v>\n"
            ),
            "{vtt}"
        );
        assert_eq!(vtt_lines(&vtt).len(), 2);
        assert_eq!(vtt_time("3.5"), "00:00:03.500");
    }
}
