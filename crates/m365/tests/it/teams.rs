//! The Teams family (meetings, transcripts, recordings, attendance, chats) against a wiremock
//! Microsoft Graph, with response shapes from the Graph v1.0 reference.

use crate::common;

use std::sync::Arc;

use base64::Engine as _;
use common::{Tokens, client};
use m365::tools::teams::{
    self, ChatKind, ChatMessagesArgs, ChatsArgs, MAX_ARTIFACTS, MeetingAttendanceArgs,
    MeetingLookupArgs, MeetingRefArgs, MeetingTranscriptArgs, TranscriptFormat,
};
use m365::{GraphError, Resource, TokenError, TokenSource};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const JOIN: &str = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_NjA2MmY4%40thread.v2/0?context=%7b%22Tid%22%3a%22t1%22%2c%22Oid%22%3a%22o1%22%7d";
const MEETING: &str = "MSpkYzE3Njc0Yy04MWQ5LTRhZGItYmZi_MjE5ZWMyMTI3NDY4KjAqKjE5Om1lZXRpbmc";
const THREAD: &str = "19:meeting_NjA2MmY4@thread.v2";

fn graph_ref(meeting_id: String) -> MeetingRefArgs {
    MeetingRefArgs {
        chat_id: None,
        meeting_id: Some(meeting_id),
    }
}

/// A client whose Teams (Substrate) root is the mock server's `/substrate`.
fn teams_client(server: &MockServer, tokens: Arc<dyn TokenSource>) -> m365::GraphClient {
    client(server, tokens).with_teams_base(&format!("{}/substrate", server.uri()))
}

/// Graph tokens with `scp`; no Teams token (a desktop that does not capture Teams on the web).
struct NoTeams(&'static str);

#[async_trait::async_trait]
impl TokenSource for NoTeams {
    async fn token(&self, r: Resource) -> Result<String, TokenError> {
        if r == Resource::Teams {
            return Err(TokenError::Unavailable(Resource::Teams));
        }
        JwtTokens(self.0).token(r).await
    }

    fn invalidate(&self, _: Resource) {}
}

/// A JWT whose `scp` is `scp` (what Outlook on the web's Graph token would carry).
struct JwtTokens(&'static str);

#[async_trait::async_trait]
impl TokenSource for JwtTokens {
    async fn token(&self, _: Resource) -> Result<String, TokenError> {
        let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        Ok(format!(
            "{}.{}.sig",
            e.encode(br#"{"alg":"RS256","typ":"JWT"}"#),
            e.encode(json!({"aud": "https://graph.microsoft.com", "scp": self.0}).to_string())
        ))
    }

    fn invalidate(&self, _: Resource) {}
}

const OWA_SCOPES: &str = "Chat.Read Chat.ReadWrite OnlineMeetingArtifact.Read.All OnlineMeetings.Read \
                          OnlineMeetings.ReadWrite People.Read User.Read User.ReadBasic.All";

fn online_meeting() -> Value {
    json!({
        "id": MEETING,
        "creationDateTime": "2026-05-01T08:00:00.0000000Z",
        "startDateTime": "2026-05-04T09:00:00Z",
        "endDateTime": "2026-05-04T10:00:00Z",
        "joinWebUrl": JOIN,
        "subject": "Q3 planning",
        "isBroadcast": false,
        "autoAdmittedUsers": "everyoneInCompany",
        "outerMeetingAutoAdmittedUsers": null,
        "allowTranscription": true,
        "allowRecording": true,
        "recordAutomatically": false,
        "joinMeetingIdSettings": {"isPasscodeRequired": false, "joinMeetingId": "1234567890", "passcode": null},
        "chatInfo": {"threadId": "19:meeting_NjA2MmY4@thread.v2", "messageId": "0", "replyChainMessageId": null},
        "participants": {
            "organizer": {
                "upn": "ada@contoso.com",
                "role": "presenter",
                "identity": {"user": {"id": "o1", "displayName": "Ada Lovelace", "tenantId": "t1", "identityProvider": "AAD"}}
            },
            "attendees": [
                {"upn": "charles@contoso.com", "role": "attendee", "identity": {"user": {"id": "u2", "displayName": "Charles Babbage"}}},
                {"upn": "grace@contoso.com", "role": "attendee", "identity": {"user": {"id": "u3", "displayName": null}}}
            ]
        }
    })
}

fn transcript(id: &str, created: &str) -> Value {
    json!({
        "id": id,
        "meetingId": MEETING,
        "callId": "af630fe0-04d3-4559-8cf9-91fe45e36296",
        "createdDateTime": created,
        "endDateTime": "2026-05-04T10:00:03.1234567Z",
        "contentCorrelationId": "bc842d7a-2f6e-4b18-a1c7-73ef91d5c8e3",
        "transcriptContentUrl": format!("https://graph.microsoft.com/v1.0/me/onlineMeetings('{MEETING}')/transcripts('{id}')/content"),
        "meetingOrganizer": {"application": null, "device": null, "user": {"id": "o1", "displayName": null, "userIdentityType": "aadUser", "tenantId": "t1"}}
    })
}

fn forbidden(message: &str) -> ResponseTemplate {
    ResponseTemplate::new(403)
        .insert_header("request-id", "req-403")
        .set_body_json(json!({"error": {
            "code": "Forbidden",
            "message": message,
            "innerError": {"date": "2026-05-04T10:00:00", "request-id": "req-403", "client-request-id": "c1"}
        }}))
}

fn not_found(message: &str) -> ResponseTemplate {
    ResponseTemplate::new(404)
        .set_body_json(json!({"error": {"code": "NotFound", "message": message}}))
}

#[tokio::test]
async fn lookup_by_join_url_filters_on_the_exact_url() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings"))
        .and(query_param("$filter", format!("JoinWebUrl eq '{JOIN}'")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#users('o1')/onlineMeetings",
            "value": [online_meeting()]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_lookup(
        &c,
        MeetingLookupArgs {
            event_id: None,
            join_url: Some(format!(" {JOIN} ")),
        },
    )
    .await
    .expect("lookup");
    assert_eq!(out["id"], MEETING);
    assert_eq!(out["subject"], "Q3 planning");
    assert_eq!(out["chat_id"], "19:meeting_NjA2MmY4@thread.v2");
    assert_eq!(out["organizer"], "Ada Lovelace <ada@contoso.com>");
    assert_eq!(out["attendees"]["count"], 2);
    assert_eq!(out["attendees"]["first"][1], "grace@contoso.com");
    assert_eq!(out["allow_transcription"], true);
    assert_eq!(out["join_url"], JOIN);
    assert_eq!(out["join_meeting_id"], "1234567890");
    let start = chrono::DateTime::parse_from_rfc3339(out["start"].as_str().unwrap()).unwrap();
    assert_eq!(
        start.with_timezone(&chrono::Utc).to_rfc3339(),
        "2026-05-04T09:00:00+00:00"
    );
    assert!(
        out["next"]
            .as_str()
            .unwrap()
            .contains("m365_meeting_transcripts")
    );
}

#[tokio::test]
async fn lookup_by_event_reads_the_join_url_from_outlook_then_graph() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/AAMkAD%3D%3D"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Id": "AAMkAD==",
            "Subject": "Q3 planning",
            "Start": {"DateTime": "2026-05-04T09:00:00.0000000", "TimeZone": "UTC"},
            "End": {"DateTime": "2026-05-04T10:00:00.0000000", "TimeZone": "UTC"},
            "IsOnlineMeeting": false,
            "OnlineMeeting": null,
            "OnlineMeetingUrl": null,
            // Invitations sent from Teams or an add-in often carry the link only in the body.
            "Body": {"ContentType": "Text", "Content": format!("Microsoft Teams meeting\nJoin: <{JOIN}>\nMeeting ID: 123")},
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings"))
        .and(query_param("$filter", format!("JoinWebUrl eq '{JOIN}'")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"value": [online_meeting()]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_lookup(
        &c,
        MeetingLookupArgs {
            event_id: Some("AAMkAD==".into()),
            join_url: None,
        },
    )
    .await
    .expect("lookup");
    assert_eq!(out["id"], MEETING);
    assert_eq!(out["event"]["id"], "AAMkAD==");
    assert_eq!(out["event"]["subject"], "Q3 planning");
}

#[tokio::test]
async fn lookup_errors_are_specific() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/plain"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Id": "plain", "Subject": "Lunch", "Body": {"ContentType": "Text", "Content": "sandwiches"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/gone"))
        .respond_with(not_found(
            "The specified object was not found in the store.",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let lookup = |event_id: Option<&str>, join_url: Option<&str>| {
        teams::meeting_lookup(
            &c,
            MeetingLookupArgs {
                event_id: event_id.map(str::to_owned),
                join_url: join_url.map(str::to_owned),
            },
        )
    };

    let e = lookup(None, None).await.expect_err("no argument");
    assert!(e.to_string().contains("event_id"), "{e}");
    let e = lookup(Some("x"), Some(JOIN)).await.expect_err("both");
    assert!(e.to_string().contains("not both"), "{e}");
    let e = lookup(Some("plain"), None)
        .await
        .expect_err("no teams link");
    assert!(e.to_string().contains("Lunch"), "{e}");
    assert!(e.to_string().contains("no Teams meeting link"), "{e}");
    let e = lookup(Some("gone"), None).await.expect_err("event 404");
    assert_eq!(e.status(), Some(404));
    assert!(
        e.user_message().contains("m365_calendar_view"),
        "{}",
        e.user_message()
    );
    let e = lookup(None, Some(JOIN))
        .await
        .expect_err("meeting not found");
    assert_eq!(e.status(), Some(404));
    assert!(
        e.user_message().contains("Not found"),
        "{}",
        e.user_message()
    );
}

#[tokio::test]
async fn transcripts_list_newest_first_across_pages_with_the_cap() {
    let server = MockServer::start().await;
    let next = format!(
        "{}/graph/me/onlineMeetings/{MEETING}/transcripts?$skiptoken=p2",
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts"
        )))
        .respond_with(move |r: &Request| {
            let page2 = r.url.query_pairs().any(|(k, _)| k == "$skiptoken");
            let base = if page2 { 150 } else { 0 };
            let value: Vec<Value> = (0..150)
                .map(|i| {
                    let n = base + i;
                    transcript(
                        &format!("t{n}"),
                        &format!("2026-05-{:02}T09:00:00Z", 1 + n % 28),
                    )
                })
                .collect();
            let mut body = json!({"@odata.context": "x", "value": value});
            if !page2 {
                body["@odata.nextLink"] = next.clone().into();
            }
            ResponseTemplate::new(200).set_body_json(body)
        })
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_transcripts(&c, graph_ref(MEETING.into()))
        .await
        .expect("transcripts");
    assert_eq!(out["count"], MAX_ARTIFACTS);
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].is_string());
    let first = out["transcripts"][0]["created"].as_str().unwrap();
    let last = out["transcripts"][MAX_ARTIFACTS - 1]["created"]
        .as_str()
        .unwrap();
    assert!(
        chrono::DateTime::parse_from_rfc3339(first).unwrap()
            >= chrono::DateTime::parse_from_rfc3339(last).unwrap()
    );
    assert!(out["transcripts"][0].get("ended").is_some());
}

#[tokio::test]
async fn transcripts_403_names_the_missing_permission_from_the_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts"
        )))
        .respond_with(forbidden(
            "Insufficient privileges to complete the operation.",
        ))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(JwtTokens(OWA_SCOPES)));
    let e = teams::meeting_transcripts(&c, graph_ref(MEETING.into()))
        .await
        .expect_err("403");
    let GraphError::Http {
        status,
        code,
        request_id,
        ..
    } = &e
    else {
        panic!("{e:?}")
    };
    assert_eq!(*status, 403);
    assert_eq!(code.as_deref(), Some("Forbidden"));
    assert_eq!(request_id.as_deref(), Some("req-403"));
    let msg = e.user_message();
    assert!(msg.contains("OnlineMeetingTranscript.Read.All"), "{msg}");
    assert!(msg.contains("Outlook on the web"), "{msg}");
    assert!(msg.contains("does not carry it"), "{msg}");
    assert!(msg.contains("m365_chat_messages"), "{msg}");

    // The full transcript tool explains the same way when it has to list first.
    let e = teams::meeting_transcript(
        &c,
        MeetingTranscriptArgs {
            chat_id: None,
            meeting_id: Some(MEETING.into()),
            transcript_id: None,
            format: TranscriptFormat::Text,
            offset: None,
            max_chars: None,
        },
    )
    .await
    .expect_err("403");
    assert!(
        e.user_message()
            .contains("OnlineMeetingTranscript.Read.All")
    );
}

#[tokio::test]
async fn transcripts_disabled_by_the_tenant_says_so() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts"
        )))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error": {
            "code": "Forbidden",
            "message": "Graph API access to transcripts is disabled for this tenant.",
            "innerError": {"code": "GraphAccessToTranscriptsDisabled"}
        }})))
        .mount(&server)
        .await;
    let c = client(
        &server,
        Arc::new(JwtTokens("OnlineMeetingTranscript.Read.All")),
    );
    let e = teams::meeting_transcripts(&c, graph_ref(MEETING.into()))
        .await
        .expect_err("403");
    assert!(
        e.user_message().contains("tenant administrator"),
        "{}",
        e.user_message()
    );
}

const VTT: &str = "WEBVTT\n\n\
    a1b2c3d4-0000-4000-8000-000000000001/17-0\n\
    00:00:00.500 --> 00:00:04.000\n\
    <v Ada Lovelace>Welcome to Q3 planning.</v>\n\n\
    a1b2c3d4-0000-4000-8000-000000000001/18-0\n\
    00:00:04.000 --> 00:00:09.250\n\
    <v Charles Babbage>Thanks. First item is the engine budget.</v>\n\n\
    a1b2c3d4-0000-4000-8000-000000000001/19-0\n\
    00:01:10.000 --> 00:01:12.000\n\
    <v Ada Lovelace>Approved.</v>\n";

#[tokio::test]
async fn transcript_text_defaults_to_the_newest_and_windows_long_content() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            transcript("old", "2026-04-27T09:00:00Z"),
            transcript("new", "2026-05-04T09:00:00Z"),
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts/new/content"
        )))
        .and(query_param("$format", "text/vtt"))
        .and(header("accept", "text/vtt"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/vtt")
                .set_body_string(VTT),
        )
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_transcript(
        &c,
        MeetingTranscriptArgs {
            chat_id: None,
            meeting_id: Some(MEETING.into()),
            transcript_id: None,
            format: TranscriptFormat::Text,
            offset: None,
            max_chars: None,
        },
    )
    .await
    .expect("transcript");
    assert_eq!(out["transcript_id"], "new");
    assert_eq!(out["format"], "text");
    assert_eq!(out["truncated"], false);
    assert_eq!(
        out["content"],
        "[00:00:00] Ada Lovelace: Welcome to Q3 planning.\n\
         [00:00:04] Charles Babbage: Thanks. First item is the engine budget.\n\
         [00:01:10] Ada Lovelace: Approved."
    );
    assert_eq!(out["speakers"], json!(["Ada Lovelace", "Charles Babbage"]));
    assert!(out.get("created").is_some());

    // Raw VTT in 1,000-character windows (the minimum): a short transcript fits in one.
    let out = teams::meeting_transcript(
        &c,
        MeetingTranscriptArgs {
            chat_id: None,
            meeting_id: Some(MEETING.into()),
            transcript_id: Some("new".into()),
            format: TranscriptFormat::Vtt,
            offset: None,
            max_chars: Some(10),
        },
    )
    .await
    .expect("vtt");
    assert_eq!(out["format"], "vtt");
    assert_eq!(out["content"], VTT);
    assert!(out.get("speakers").is_none());
}

#[tokio::test]
async fn transcript_windows_resume_at_next_offset() {
    let server = MockServer::start().await;
    let mut vtt = String::from("WEBVTT\n\n");
    for i in 0..200u32 {
        let speaker = if i % 2 == 0 {
            "Ada Lovelace"
        } else {
            "Charles Babbage"
        };
        vtt.push_str(&format!(
            "00:{:02}:{:02}.000 --> 00:{:02}:{:02}.900\n<v {speaker}>Sentence number {i} about the analytical engine.</v>\n\n",
            i / 60, i % 60, i / 60, i % 60
        ));
    }
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts/t1/content"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_string(vtt))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let mut offset = None;
    let mut joined = String::new();
    let mut calls = 0;
    loop {
        calls += 1;
        let out = teams::meeting_transcript(
            &c,
            MeetingTranscriptArgs {
                chat_id: None,
                meeting_id: Some(MEETING.into()),
                transcript_id: Some("t1".into()),
                format: TranscriptFormat::Text,
                offset,
                max_chars: Some(1000),
            },
        )
        .await
        .expect("window");
        let part = out["content"].as_str().unwrap();
        assert!(part.chars().count() <= 1000);
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(part);
        if out["truncated"] == false {
            assert!(out.get("next_offset").is_none());
            break;
        }
        assert!(out["hint"].as_str().unwrap().contains("offset"));
        offset = Some(out["next_offset"].as_u64().unwrap() as usize);
    }
    assert!(calls > 5, "{calls}");
    let lines: Vec<&str> = joined.lines().collect();
    assert_eq!(lines.len(), 200);
    assert_eq!(
        lines[0],
        "[00:00:00] Ada Lovelace: Sentence number 0 about the analytical engine."
    );
    assert_eq!(
        lines[199],
        "[00:03:19] Charles Babbage: Sentence number 199 about the analytical engine."
    );
}

#[tokio::test]
async fn transcript_of_an_unknown_meeting_is_a_clear_404() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings/nope/transcripts/t1/content"))
        .respond_with(not_found("The requested resource does not exist."))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let e = teams::meeting_transcript(
        &c,
        MeetingTranscriptArgs {
            chat_id: None,
            meeting_id: Some("nope".into()),
            transcript_id: Some("t1".into()),
            format: TranscriptFormat::Text,
            offset: None,
            max_chars: None,
        },
    )
    .await
    .expect_err("404");
    assert_eq!(e.status(), Some(404));
    assert!(
        e.user_message().contains("m365_meeting_lookup"),
        "{}",
        e.user_message()
    );
}

#[tokio::test]
async fn recordings_list_and_their_403() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/graph/me/onlineMeetings/{MEETING}/recordings")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [{
            "id": "VjEjI0FmZXI",
            "meetingId": MEETING,
            "callId": "af630fe0",
            "contentCorrelationId": "e87c6a7c",
            "createdDateTime": "2026-05-04T09:01:00.0000000Z",
            "endDateTime": "2026-05-04T09:59:00.0000000Z",
            "recordingContentUrl": "https://graph.microsoft.com/v1.0/me/onlineMeetings/x/recordings/VjEjI0FmZXI/content",
            "meetingOrganizer": {"user": {"id": "o1"}}
        }]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings/locked/recordings"))
        .respond_with(forbidden("Forbidden"))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(JwtTokens(OWA_SCOPES)));
    let out = teams::meeting_recordings(&c, graph_ref(MEETING.into()))
        .await
        .expect("recordings");
    assert_eq!(out["count"], 1);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["recordings"][0]["id"], "VjEjI0FmZXI");
    assert!(out["recordings"][0].get("ended").is_some());
    let e = teams::meeting_recordings(&c, graph_ref("locked".into()))
        .await
        .expect_err("403");
    assert!(
        e.user_message().contains("OnlineMeetingRecording.Read.All"),
        "{}",
        e.user_message()
    );
}

#[tokio::test]
async fn attendance_reads_the_newest_report() {
    let server = MockServer::start().await;
    let base = format!("/graph/me/onlineMeetings/{MEETING}/attendanceReports");
    Mock::given(method("GET"))
        .and(path(base.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            {"id": "r-old", "totalParticipantCount": 3, "meetingStartDateTime": "2026-04-27T09:00:00.000Z", "meetingEndDateTime": "2026-04-27T10:00:00.000Z"},
            {"id": "r-new", "totalParticipantCount": 2, "meetingStartDateTime": "2026-05-04T09:00:00.000Z", "meetingEndDateTime": "2026-05-04T10:00:00.000Z"}
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/r-new/attendanceRecords")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            {
                "id": "a1", "emailAddress": "ada@contoso.com", "totalAttendanceInSeconds": 3570, "role": "Organizer",
                "identity": {"id": "o1", "displayName": "Ada Lovelace", "tenantId": null},
                "attendanceIntervals": [{"joinDateTime": "2026-05-04T08:59:30Z", "leaveDateTime": "2026-05-04T09:59:00Z", "durationInSeconds": 3570}]
            },
            {
                "id": "a2", "emailAddress": "charles@contoso.com", "totalAttendanceInSeconds": 1200, "role": "Attendee",
                "identity": {"id": "u2", "displayName": "Charles Babbage", "tenantId": null},
                "attendanceIntervals": [
                    {"joinDateTime": "2026-05-04T09:05:00Z", "leaveDateTime": "2026-05-04T09:15:00Z", "durationInSeconds": 600},
                    {"joinDateTime": "2026-05-04T09:30:00Z", "leaveDateTime": "2026-05-04T09:40:00Z", "durationInSeconds": 600}
                ]
            }
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_attendance(
        &c,
        MeetingAttendanceArgs {
            meeting_id: MEETING.into(),
            report_id: None,
        },
    )
    .await
    .expect("attendance");
    assert_eq!(out["count"], 2);
    assert_eq!(out["reports"][0]["id"], "r-new");
    assert_eq!(out["report_id"], "r-new");
    assert_eq!(out["truncated"], false);
    let list = &out["attendees"]["list"];
    assert_eq!(list[0]["name"], "Ada Lovelace");
    assert_eq!(list[0]["minutes"], 60);
    assert_eq!(list[1]["sessions"], 2);
    assert_eq!(list[1]["role"], "Attendee");
    assert!(list[1]["left"].is_string());
}

#[tokio::test]
async fn attendance_without_reports_and_when_forbidden() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings/empty/attendanceReports"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings/theirs/attendanceReports"))
        .respond_with(forbidden(
            "Insufficient privileges to complete the operation.",
        ))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(JwtTokens(OWA_SCOPES)));
    let out = teams::meeting_attendance(
        &c,
        MeetingAttendanceArgs {
            meeting_id: "empty".into(),
            report_id: None,
        },
    )
    .await
    .expect("no reports");
    assert_eq!(out["count"], 0);
    assert!(out["note"].as_str().unwrap().contains("organizer"));
    // The token carries OnlineMeetingArtifact.Read.All, so the refusal is about the meeting.
    let e = teams::meeting_attendance(
        &c,
        MeetingAttendanceArgs {
            meeting_id: "theirs".into(),
            report_id: None,
        },
    )
    .await
    .expect_err("403");
    let msg = e.user_message();
    assert!(
        msg.contains("carries OnlineMeetingArtifact.Read.All"),
        "{msg}"
    );
    assert!(msg.contains("organizer"), "{msg}");
}

fn chat(i: usize, kind: &str, topic: Option<&str>) -> Value {
    json!({
        "id": format!("19:chat{i}@thread.v2"),
        "topic": topic,
        "createdDateTime": "2026-04-01T10:00:00.000Z",
        "lastUpdatedDateTime": "2026-05-04T10:05:00.000Z",
        "chatType": kind,
        "webUrl": format!("https://teams.microsoft.com/l/chat/19%3Achat{i}%40thread.v2/0?tenantId=t1"),
        "tenantId": "t1",
        "onlineMeetingInfo": if kind == "meeting" { json!({"calendarEventId": null, "joinWebUrl": JOIN, "organizer": {"id": "o1"}}) } else { Value::Null },
        "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "0001-01-01T00:00:00Z"},
        "members": [
            {"@odata.type": "#microsoft.graph.aadUserConversationMember", "id": "m1", "roles": ["owner"], "displayName": "Ada Lovelace", "userId": "o1", "email": "ada@contoso.com"},
            {"@odata.type": "#microsoft.graph.aadUserConversationMember", "id": "m2", "roles": ["owner"], "displayName": format!("Person {i}"), "userId": "u2", "email": format!("p{i}@contoso.com")}
        ],
        "lastMessagePreview": {
            "id": "1714817100000",
            "createdDateTime": "2026-05-04T10:05:00.000Z",
            "isDeleted": false,
            "messageType": "message",
            "eventDetail": null,
            "body": {"contentType": "html", "content": "<p>See you <b>tomorrow</b></p>"},
            "from": {"application": null, "device": null, "user": {"@odata.type": "#microsoft.graph.teamworkUserIdentity", "id": "u2", "displayName": format!("Person {i}"), "userIdentityType": "aadUser"}}
        }
    })
}

#[tokio::test]
async fn chats_page_filter_and_shape() {
    let server = MockServer::start().await;
    let next = format!("{}/graph/me/chats?$skiptoken=p2", server.uri());
    Mock::given(method("GET"))
        .and(path("/graph/me/chats"))
        .and(query_param("$expand", "members,lastMessagePreview"))
        .and(query_param(
            "$orderby",
            "lastMessagePreview/createdDateTime desc",
        ))
        .respond_with(move |_: &Request| {
            let value: Vec<Value> = (0..50)
                .map(|i| match i % 3 {
                    0 => chat(i, "meeting", Some(&format!("Meeting {i}"))),
                    1 => chat(i, "group", Some("Engine team")),
                    _ => chat(i, "oneOnOne", None),
                })
                .collect();
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": value, "@odata.nextLink": next.clone()}))
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/chats"))
        .and(query_param("$skiptoken", "p2"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": [chat(99, "meeting", Some("Q3 planning"))]})),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));

    let out = teams::chats(
        &c,
        ChatsArgs {
            top: Some(5),
            chat_type: None,
            query: None,
        },
    )
    .await
    .expect("chats");
    assert_eq!(out["count"], 5);
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].as_str().unwrap().contains("top"));
    let first = &out["chats"][0];
    assert_eq!(first["kind"], "meeting");
    assert_eq!(first["topic"], "Meeting 0");
    assert_eq!(first["join_url"], JOIN);
    assert_eq!(first["members"]["count"], 2);
    assert_eq!(first["last_message"]["text"], "See you tomorrow");
    assert_eq!(first["last_message"]["from"], "Person 0");
    assert!(
        first["web_url"]
            .as_str()
            .unwrap()
            .starts_with("https://teams.microsoft.com/l/chat/")
    );
    assert_eq!(out["chats"][2]["kind"], "one_on_one");
    assert!(out["chats"][2].get("topic").is_none());

    let out = teams::chats(
        &c,
        ChatsArgs {
            top: None,
            chat_type: Some(ChatKind::Meeting),
            query: Some("q3 PLANNING".into()),
        },
    )
    .await
    .expect("filtered");
    assert_eq!(out["count"], 1);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["chats"][0]["id"], "19:chat99@thread.v2");

    let out = teams::chats(
        &c,
        ChatsArgs {
            top: None,
            chat_type: Some(ChatKind::OneOnOne),
            query: Some("p5@contoso.com".into()),
        },
    )
    .await
    .expect("by member");
    assert_eq!(out["count"], 1);
    assert_eq!(out["chats"][0]["members"]["first"][1], "Person 5");
}

#[tokio::test]
async fn chats_fall_back_without_members_and_explain_403() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/chats"))
        .and(query_param("$expand", "members,lastMessagePreview"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": {"code": "BadRequest", "message": "Expand on multiple navigation properties is not supported."}})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/chats"))
        .and(query_param("$expand", "lastMessagePreview"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": [chat(1, "group", Some("Engine team"))]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::chats(&c, ChatsArgs::default()).await.expect("lean");
    assert_eq!(out["count"], 1);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/chats"))
        .respond_with(forbidden("Missing scope permissions on the request. API requires one of 'Chat.ReadBasic, Chat.Read, Chat.ReadWrite'."))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(JwtTokens("User.Read People.Read")));
    let e = teams::chats(&c, ChatsArgs::default())
        .await
        .expect_err("403");
    let msg = e.user_message();
    assert!(msg.contains("Chat.ReadBasic"), "{msg}");
    assert!(msg.contains("does not carry it"), "{msg}");
}

#[tokio::test]
async fn chat_messages_newest_n_in_reading_order_with_meeting_notices() {
    let server = MockServer::start().await;
    let chat_path = "/graph/me/chats/19%3Ameeting_NjA2MmY4%40thread.v2/messages";
    let next = format!(
        "{}{chat_path}?$top=50&$orderby=createdDateTime%20desc&$skiptoken=older",
        server.uri()
    );
    let msg = |i: u32| {
        json!({
            "id": format!("{}", 1_714_800_000_000u64 + u64::from(i)),
            "replyToId": null,
            "etag": "1",
            "messageType": "message",
            "createdDateTime": format!("2026-05-04T10:{:02}:00.000Z", 59 - i),
            "lastModifiedDateTime": format!("2026-05-04T10:{:02}:00.000Z", 59 - i),
            "lastEditedDateTime": null,
            "deletedDateTime": null,
            "subject": null,
            "chatId": "19:meeting_NjA2MmY4@thread.v2",
            "importance": "normal",
            "locale": "en-us",
            "webUrl": null,
            "channelIdentity": null,
            "from": {"application": null, "device": null, "user": {"id": "u2", "displayName": "Charles Babbage", "userIdentityType": "aadUser"}},
            "body": {"contentType": "html", "content": format!("<p>message {i}</p>")},
            "attachments": [],
            "mentions": [],
            "reactions": []
        })
    };
    Mock::given(method("GET"))
        .and(path(chat_path))
        .and(query_param("$orderby", "createdDateTime desc"))
        .and(query_param("$top", "50"))
        .respond_with(move |r: &Request| {
            if r.url.query_pairs().any(|(k, _)| k == "$skiptoken") {
                let value: Vec<Value> = (50..60).map(msg).collect();
                return ResponseTemplate::new(200).set_body_json(json!({"value": value}));
            }
            let mut value: Vec<Value> = Vec::new();
            value.push(json!({
                "id": "1714817000000", "messageType": "systemEventMessage",
                "createdDateTime": "2026-05-04T11:00:00.000Z", "deletedDateTime": null,
                "from": null, "body": {"contentType": "html", "content": "<systemEventMessage/>"}, "attachments": [],
                "eventDetail": {
                    "@odata.type": "#microsoft.graph.callRecordingEventMessageDetail",
                    "callId": "c1", "callRecordingDisplayName": "Q3 planning-20260504_090100-Meeting Recording.mp4",
                    "callRecordingUrl": "https://contoso-my.sharepoint.com/personal/ada/Documents/Recordings/Q3.mp4",
                    "callRecordingDuration": "PT58M", "callRecordingStatus": "success",
                    "initiator": {"application": null, "device": null, "user": {"id": "o1", "displayName": "Ada Lovelace"}}
                }
            }));
            value.push(json!({
                "id": "1714816990000", "messageType": "systemEventMessage",
                "createdDateTime": "2026-05-04T10:59:59.000Z", "deletedDateTime": null,
                "from": null, "body": {"contentType": "html", "content": "<systemEventMessage/>"}, "attachments": [],
                "eventDetail": {
                    "@odata.type": "#microsoft.graph.callTranscriptEventMessageDetail",
                    "callId": "c1", "callTranscriptICalUid": "040000008200E00074C5B7101A82E008",
                    "meetingOrganizer": {"user": {"id": "o1", "displayName": null}}
                }
            }));
            value.push(json!({
                "id": "1714816980000", "messageType": "message",
                "createdDateTime": "2026-05-04T10:59:58.000Z", "deletedDateTime": "2026-05-04T11:00:30.000Z",
                "from": null, "body": {"contentType": "html", "content": ""}, "attachments": []
            }));
            value.extend((0..47).map(msg));
            ResponseTemplate::new(200).set_body_json(json!({"value": value, "@odata.nextLink": next.clone()}))
        })
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::chat_messages(
        &c,
        ChatMessagesArgs {
            chat_id: "19:meeting_NjA2MmY4@thread.v2".into(),
            top: Some(55),
        },
    )
    .await
    .expect("messages");
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].as_str().unwrap().contains("top"));
    // 55 read, one of them deleted.
    assert_eq!(out["count"], 54);
    let list = out["messages"].as_array().unwrap();
    // Oldest first: the second page's messages lead, the recording notice ends the list.
    assert_eq!(list[0]["text"], "message 54");
    let last = list.last().unwrap();
    assert_eq!(last["type"], "systemEventMessage");
    assert_eq!(last["event"]["kind"], "callRecording");
    assert_eq!(last["event"]["duration"], "PT58M");
    assert_eq!(last["event"]["by"], "Ada Lovelace");
    assert!(last["event"]["url"].as_str().unwrap().ends_with("Q3.mp4"));
    assert!(last.get("text").is_none());
    let transcript = &list[list.len() - 2];
    assert_eq!(transcript["event"]["kind"], "callTranscript");
    assert!(
        transcript["event"]["note"]
            .as_str()
            .unwrap()
            .contains("m365_meeting_transcripts")
    );
    assert_eq!(list[list.len() - 3]["from"], "Charles Babbage");
    assert_eq!(list[list.len() - 3]["text"], "message 0");
}

#[tokio::test]
async fn chat_messages_404_and_403() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/chats/19%3Agone%40thread.v2/messages"))
        .respond_with(not_found("Chat not found"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/chats/19%3Alocked%40thread.v2/messages"))
        .respond_with(forbidden("Forbidden"))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let e = teams::chat_messages(
        &c,
        ChatMessagesArgs {
            chat_id: "19:gone@thread.v2".into(),
            top: None,
        },
    )
    .await
    .expect_err("404");
    assert_eq!(e.status(), Some(404));
    assert!(
        e.user_message().contains("m365_chats"),
        "{}",
        e.user_message()
    );
    // A token that is not a readable JWT: the permission is still named.
    let e = teams::chat_messages(
        &c,
        ChatMessagesArgs {
            chat_id: "19:locked@thread.v2".into(),
            top: None,
        },
    )
    .await
    .expect_err("403");
    let msg = e.user_message();
    assert!(msg.contains("Chat.Read"), "{msg}");
    assert!(msg.contains("most likely does not carry"), "{msg}");
    let e = teams::chat_messages(
        &c,
        ChatMessagesArgs {
            chat_id: "  ".into(),
            top: None,
        },
    )
    .await
    .expect_err("empty");
    assert!(e.to_string().contains("chat_id"));
}

#[test]
fn every_teams_tool_is_registered_read_only() {
    let specs: Vec<_> = teams::tools().iter().map(|t| t.spec()).collect();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "m365_meeting_lookup",
            "m365_meeting_transcripts",
            "m365_meeting_transcript",
            "m365_meeting_recordings",
            "m365_meeting_attendance",
            "m365_chats",
            "m365_chat_messages",
        ]
    );
    for s in &specs {
        assert_eq!(s.risk, tools::Risk::ReadOnly, "{}", s.name);
        assert_eq!(s.schema["type"], "object", "{}", s.name);
    }
}

/// A WorkingSetFiles item for a Teams recording (Substrate's shape as Teams on the web reads it).
fn recording(id: &str, start: &str, entries: Option<Value>) -> Value {
    let mut default = json!({
        "MeetingCallId": "af630fe0-04d3-4559-8cf9-91fe45e36296",
        "DriveId": "b!x1y2",
        "RecordingStartDateTime": start,
        "RecordingEndDateTime": "2026-05-04T09:58:30.0000000Z",
        "DocumentLink": format!("https://contoso-my.sharepoint.com/personal/ada_contoso_com/Documents/Recordings/{id}.mp4"),
    });
    if let Some(e) = entries {
        default["TranscriptJson"] = json!({"version": "1.0.0", "type": "Transcript", "entries": e})
            .to_string()
            .into();
    }
    json!({
        "Id": id,
        "SharePointItem": {"FileUrl": format!("https://contoso-my.sharepoint.com/{id}.mp4")},
        "Visualization": {"Title": format!("Q3 planning-{id}-Meeting Recording"), "Type": "Video"},
        "ItemProperties": {"Default": default},
    })
}

fn entries() -> Value {
    json!([
        {"id": "1", "speechServiceResultId": "a", "text": "Welcome to Q3 planning.", "speakerId": "o1", "speakerDisplayName": "Ada Lovelace",
         "confidence": 0.9, "startOffset": "00:00:00.5000000", "endOffset": "00:00:04.0000000", "hasBeenEdited": false, "roleId": "o1", "spokenLanguageTag": "en-us"},
        {"id": "2", "text": "First item is the engine budget.", "speakerDisplayName": "Charles Babbage",
         "startOffset": "00:00:04.0000000", "endOffset": "00:00:09.2500000"}
    ])
}

async fn mount_working_set(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path("/substrate/api/beta/me/WorkingSetFiles/"))
        .and(query_param(
            "$filter",
            format!("ItemProperties/Default/MeetingThreadId eq '{THREAD}'"),
        ))
        .and(query_param("$orderby", "FileCreatedTime desc"))
        .respond_with(move |r: &Request| {
            let prefer: Vec<&str> = r
                .headers
                .get_all("prefer")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect();
            assert!(
                prefer
                    .iter()
                    .any(|p| p.contains("exchange.behavior=\"SubstrateFiles\"")),
                "{prefer:?}"
            );
            let select = r
                .url
                .query_pairs()
                .find(|(k, _)| k == "$select")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            assert!(
                select.contains("ItemProperties/Default/TranscriptJson"),
                "{select}"
            );
            ResponseTemplate::new(200).set_body_json(body.clone())
        })
        .mount(server)
        .await;
}

#[tokio::test]
async fn teams_route_lists_and_reads_transcripts_by_chat_id() {
    let server = MockServer::start().await;
    mount_working_set(
        &server,
        json!({"value": [
            recording("rec-new", "2026-05-11T09:01:00.0000000Z", None),
            recording("rec-old", "2026-05-04T09:01:00.0000000Z", Some(entries())),
        ]}),
    )
    .await;
    let c = teams_client(&server, Arc::new(Tokens::default()));
    let by_chat = || MeetingRefArgs {
        chat_id: Some(THREAD.into()),
        meeting_id: None,
    };

    let out = teams::meeting_transcripts(&c, by_chat())
        .await
        .expect("transcripts");
    assert_eq!(out["source"], "teams");
    assert_eq!(out["count"], 1);
    let t = &out["transcripts"][0];
    assert_eq!(t["id"], "rec-old");
    assert_eq!(t["speakers"], json!(["Ada Lovelace", "Charles Babbage"]));
    assert_eq!(t["entries"], 2);
    assert!(t["link"].as_str().unwrap().ends_with("rec-old.mp4"));
    assert!(t["recording_start"].is_string());

    let out = teams::meeting_recordings(&c, by_chat())
        .await
        .expect("recordings");
    assert_eq!(out["count"], 2);
    assert_eq!(out["recordings"][0]["has_transcript"], false);
    assert_eq!(out["recordings"][1]["has_transcript"], true);

    let read = |transcript_id: Option<&str>, format| {
        teams::meeting_transcript(
            &c,
            MeetingTranscriptArgs {
                chat_id: Some(THREAD.into()),
                transcript_id: transcript_id.map(str::to_owned),
                format,
                ..Default::default()
            },
        )
    };
    let out = read(None, TranscriptFormat::Text)
        .await
        .expect("newest transcript");
    assert_eq!(out["source"], "teams");
    assert_eq!(out["transcript_id"], "rec-old");
    assert_eq!(out["chat_id"], THREAD);
    assert_eq!(
        out["content"],
        "[00:00:00] Ada Lovelace: Welcome to Q3 planning.\n[00:00:04] Charles Babbage: First item is the engine budget."
    );
    assert_eq!(out["truncated"], false);
    let out = read(Some("rec-old"), TranscriptFormat::Vtt)
        .await
        .expect("vtt");
    assert!(
        out["content"]
            .as_str()
            .unwrap()
            .starts_with("WEBVTT\n\n00:00:00.500 --> 00:00:04.000\n<v Ada Lovelace>")
    );
    let e = read(Some("rec-new"), TranscriptFormat::Text)
        .await
        .expect_err("no transcript");
    assert_eq!(e.status(), Some(404));
    assert!(
        e.user_message().contains("m365_meeting_transcripts"),
        "{}",
        e.user_message()
    );
}

#[tokio::test]
async fn teams_route_with_nothing_indexed_says_why() {
    let server = MockServer::start().await;
    mount_working_set(&server, json!({"Items": []})).await;
    let c = teams_client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_transcripts(
        &c,
        MeetingRefArgs {
            chat_id: Some(THREAD.into()),
            meeting_id: None,
        },
    )
    .await
    .expect("empty");
    assert_eq!(out["count"], 0);
    assert!(out["note"].as_str().unwrap().contains("working set"));
    let e = teams::meeting_transcript(
        &c,
        MeetingTranscriptArgs {
            chat_id: Some(THREAD.into()),
            ..Default::default()
        },
    )
    .await
    .expect_err("none");
    assert_eq!(e.status(), Some(404));
}

#[tokio::test]
async fn without_a_teams_token_the_tools_say_so_and_fall_back_to_graph() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/graph/me/onlineMeetings/{MEETING}/transcripts"
        )))
        .and(query_param("$top", "100"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": [transcript("g1", "2026-05-04T09:00:00Z")]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings/locked/transcripts"))
        .respond_with(forbidden(
            "Insufficient privileges to complete the operation.",
        ))
        .mount(&server)
        .await;
    let c = teams_client(&server, Arc::new(NoTeams(OWA_SCOPES)));

    let e = teams::meeting_transcripts(
        &c,
        MeetingRefArgs {
            chat_id: Some(THREAD.into()),
            meeting_id: None,
        },
    )
    .await
    .expect_err("no teams token");
    let msg = e.user_message();
    assert!(msg.contains("sign in to Microsoft Teams"), "{msg}");
    assert!(msg.contains("m365_chat_messages"), "{msg}");

    let out = teams::meeting_transcripts(
        &c,
        MeetingRefArgs {
            chat_id: Some(THREAD.into()),
            meeting_id: Some(MEETING.into()),
        },
    )
    .await
    .expect("graph fallback");
    assert_eq!(out["source"], "graph");
    assert_eq!(out["transcripts"][0]["id"], "g1");

    let e = teams::meeting_transcripts(
        &c,
        MeetingRefArgs {
            chat_id: Some(THREAD.into()),
            meeting_id: Some("locked".into()),
        },
    )
    .await
    .expect_err("both refused");
    let msg = e.user_message();
    assert!(msg.contains("Teams on the web"), "{msg}");
    assert!(msg.contains("OnlineMeetingTranscript.Read.All"), "{msg}");

    let e = teams::meeting_transcripts(&c, MeetingRefArgs::default())
        .await
        .expect_err("no ids");
    assert!(e.to_string().contains("chat_id"), "{e}");
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .all(|r| !r.url.path().contains("substrate"))
    );
}

#[tokio::test]
async fn a_teams_403_names_the_teams_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/substrate/api/beta/me/WorkingSetFiles/"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error": {"code": "ErrorAccessDenied", "message": "Access is denied. Check credentials and try again."}})))
        .mount(&server)
        .await;
    let c = teams_client(&server, Arc::new(JwtTokens("Files.ReadWrite.All")));
    let e = teams::meeting_recordings(
        &c,
        MeetingRefArgs {
            chat_id: Some(THREAD.into()),
            meeting_id: None,
        },
    )
    .await
    .expect_err("403");
    let msg = e.user_message();
    assert!(msg.contains("Teams on the web"), "{msg}");
    assert!(msg.contains("SubstrateSearch-Internal.ReadWrite"), "{msg}");
}

#[tokio::test]
async fn lookup_falls_back_to_the_chat_id_when_graph_refuses() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings"))
        .respond_with(forbidden(
            "Insufficient privileges to complete the operation.",
        ))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = teams::meeting_lookup(
        &c,
        MeetingLookupArgs {
            event_id: None,
            join_url: Some(JOIN.into()),
        },
    )
    .await
    .expect("degraded lookup");
    assert_eq!(out["chat_id"], THREAD);
    assert_eq!(out["join_url"], JOIN);
    assert!(out.get("id").is_none());
    let why = out["details_unavailable"].as_str().unwrap();
    assert!(why.contains("OnlineMeetings.Read"), "{why}");
}
