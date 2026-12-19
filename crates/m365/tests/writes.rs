//! The write tools (design 255 §3–§4) against a wiremock Microsoft 365: each mail and calendar
//! case on both routes (Outlook REST for the browser sign-in, Graph for the direct sign-in), the
//! Teams chat send, and the registration of the write tools and their always-ask entries on a
//! real tool registry.

mod common;

use std::sync::Arc;

use common::{Tokens, client};
use m365::GraphClient;
use m365::backend::Route;
use m365::tools::calendar_write::{self, Attendee, CreateEventArgs, RespondArgs, Response};
use m365::tools::chat_write::{self, ChatImportance, ChatSendArgs};
use m365::tools::mail_write::{self, Compose, MailForwardArgs, MailReplyArgs, MailSendArgs};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn graph_message(id: &str, subject: &str) -> Value {
    json!({
        "id": id,
        "subject": subject,
        "webLink": format!("https://outlook.office365.com/owa/?ItemID={id}"),
        "conversationId": "AAQkconv1",
        "from": {"emailAddress": {"name": "Ada Lovelace", "address": "ada@contoso.com"}},
        "toRecipients": [{"emailAddress": {"name": "Bob Kelso", "address": "bob@contoso.com"}}],
        "ccRecipients": [{"emailAddress": {"address": "carol@contoso.com"}}],
        "hasAttachments": true,
        "body": {"contentType": "text", "content": "Numbers attached."},
    })
}

fn outlook_message(id: &str, subject: &str) -> Value {
    json!({
        "Id": id,
        "Subject": subject,
        "WebLink": format!("https://outlook.office365.com/owa/?ItemID={id}"),
        "ConversationId": "AAQkconv1",
        "From": {"EmailAddress": {"Name": "Ada Lovelace", "Address": "ada@contoso.com"}},
        "ToRecipients": [{"EmailAddress": {"Name": "Bob Kelso", "Address": "bob@contoso.com"}}],
        "CcRecipients": [{"EmailAddress": {"Address": "carol@contoso.com"}}],
        "HasAttachments": true,
        "Body": {"ContentType": "Text", "Content": "Numbers attached."},
    })
}

fn error(status: u16, code: &str, msg: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({"error": {"code": code, "message": msg}}))
}

async fn setup() -> (MockServer, GraphClient) {
    let server = MockServer::start().await;
    let c = client(&server, Arc::new(Tokens::default()));
    (server, c)
}

async fn bodies(server: &MockServer, p: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.path() == p)
        .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Mail

#[tokio::test]
async fn draft_posts_to_messages_and_returns_id_on_both_routes() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages"))
        .and(body_partial_json(json!({
            "subject": "Q3",
            "body": {"contentType": "text", "content": "Draft text"},
            "toRecipients": [{"emailAddress": {"address": "bob@contoso.com", "name": "Bob"}}],
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(graph_message("AAMkg1", "Q3")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/outlook/me/messages"))
        .and(body_partial_json(json!({
            "Subject": "Q3",
            "Body": {"ContentType": "Text", "Content": "Draft text"},
            "ToRecipients": [{"EmailAddress": {"Address": "bob@contoso.com", "Name": "Bob"}}],
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(outlook_message("AAMko1", "Q3")))
        .expect(1)
        .mount(&server)
        .await;
    let args = Compose {
        to: vec!["Bob <bob@contoso.com>".into()],
        subject: "Q3".into(),
        body: "Draft text".into(),
        ..Compose::default()
    };
    let g = mail_write::mail_draft(&c, Route::Graph, args.clone())
        .await
        .expect("graph");
    assert_eq!(g["id"], "AAMkg1");
    assert_eq!(g["status"], "draft");
    assert_eq!(g["backend"], "direct");
    assert_eq!(g["conversation_id"], "AAQkconv1");
    let o = mail_write::mail_draft(&c, Route::OutlookRest, args)
        .await
        .expect("outlook");
    assert_eq!(o["id"], "AAMko1");
    assert_eq!(o["backend"], "browser");
    assert_eq!(o["to"], json!(["Bob Kelso <bob@contoso.com>"]));
}

#[tokio::test]
async fn send_with_draft_id_posts_send() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkd1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph_message("AAMkd1", "Hi")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkd1/send"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail_write::mail_send(
        &c,
        Route::Graph,
        MailSendArgs {
            draft_id: Some("AAMkd1".into()),
            ..MailSendArgs::default()
        },
    )
    .await
    .expect("send");
    assert_eq!(out["status"], "sent");
    assert_eq!(out["id"], "AAMkd1");

    let both = mail_write::mail_send(
        &c,
        Route::Graph,
        MailSendArgs {
            draft_id: Some("AAMkd1".into()),
            to: vec!["x@contoso.com".into()],
            ..MailSendArgs::default()
        },
    )
    .await;
    assert!(
        both.is_err(),
        "draft_id and message fields together are refused"
    );
}

#[tokio::test]
async fn a_new_message_goes_through_sendmail_on_outlook() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/outlook/me/sendmail"))
        .and(body_partial_json(json!({
            "SaveToSentItems": false,
            "Message": {
                "Subject": "Hello",
                "ToRecipients": [{"EmailAddress": {"Address": "bob@contoso.com"}}],
                "Importance": "High",
            },
        })))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail_write::mail_send(
        &c,
        Route::OutlookRest,
        MailSendArgs {
            to: vec!["bob@contoso.com".into()],
            subject: "Hello".into(),
            body: "Hi Bob".into(),
            importance: Some(mail_write::Importance::High),
            save_to_sent: Some(false),
            ..MailSendArgs::default()
        },
    )
    .await
    .expect("send");
    assert_eq!(out["status"], "sent");
    assert!(out.get("id").is_none());
}

#[tokio::test]
async fn send_is_never_resent_after_503() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/sendMail"))
        .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "0"))
        .expect(1)
        .mount(&server)
        .await;
    let r = mail_write::mail_send(
        &c,
        Route::Graph,
        MailSendArgs {
            to: vec!["bob@contoso.com".into()],
            subject: "Once".into(),
            ..MailSendArgs::default()
        },
    )
    .await;
    assert_eq!(r.unwrap_err().status(), Some(503));
}

#[tokio::test]
async fn invalid_recipient_maps_to_a_clear_message() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/sendMail"))
        .respond_with(error(
            400,
            "ErrorInvalidRecipients",
            "At least one recipient is not valid.",
        ))
        .mount(&server)
        .await;
    let e = mail_write::mail_send(
        &c,
        Route::Graph,
        MailSendArgs {
            to: vec!["nobody@nowhere.invalid".into()],
            ..MailSendArgs::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        e.user_message().contains("a recipient address is invalid"),
        "{}",
        e.user_message()
    );
    // A malformed address never reaches Microsoft.
    let e = mail_write::mail_send(
        &c,
        Route::Graph,
        MailSendArgs {
            to: vec!["Bob".into()],
            ..MailSendArgs::default()
        },
    )
    .await
    .unwrap_err();
    assert!(e.user_message().contains("not an email address"));
}

#[tokio::test]
async fn reply_defaults_to_draft() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm1/createReply"))
        .and(body_partial_json(json!({"comment": "Thanks!"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(graph_message("AAMkr1", "RE: Q3")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkr1/send"))
        .respond_with(ResponseTemplate::new(202))
        .expect(0)
        .mount(&server)
        .await;
    let out = mail_write::mail_reply(
        &c,
        Route::Graph,
        MailReplyArgs {
            id: "AAMkm1".into(),
            body: "Thanks!".into(),
            ..MailReplyArgs::default()
        },
    )
    .await
    .expect("reply");
    assert_eq!(out["status"], "draft");
    assert_eq!(out["id"], "AAMkr1");
    let sent = bodies(&server, "/graph/me/messages/AAMkm1/createReply").await;
    assert!(
        sent[0].get("message").is_none(),
        "no cc: no message override"
    );
}

#[tokio::test]
async fn reply_all_uses_create_reply_all_and_keeps_the_original_cc() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(outlook_message("AAMkm1", "Q3")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/outlook/me/messages/AAMkm1/createreplyall"))
        .respond_with(ResponseTemplate::new(201).set_body_json(outlook_message("AAMkr2", "RE: Q3")))
        .expect(1)
        .mount(&server)
        .await;
    mail_write::mail_reply(
        &c,
        Route::OutlookRest,
        MailReplyArgs {
            id: "AAMkm1".into(),
            body: "All good".into(),
            reply_all: Some(true),
            cc: vec!["Dan <dan@contoso.com>".into(), "CAROL@contoso.com".into()],
            ..MailReplyArgs::default()
        },
    )
    .await
    .expect("reply all");
    let sent = bodies(&server, "/outlook/me/messages/AAMkm1/createreplyall").await;
    assert_eq!(sent[0]["Comment"], "All good");
    assert_eq!(
        sent[0]["Message"]["CcRecipients"],
        json!([
            {"EmailAddress": {"Address": "carol@contoso.com"}},
            {"EmailAddress": {"Address": "dan@contoso.com", "Name": "Dan"}},
        ])
    );
}

#[tokio::test]
async fn reply_sends_via_create_attach_send() {
    let (server, c) = setup().await;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("plan.txt");
    std::fs::write(&f, b"plan").unwrap();
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm1/createReply"))
        .respond_with(ResponseTemplate::new(201).set_body_json(graph_message("AAMkr3", "RE: Q3")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkr3/attachments"))
        .and(body_partial_json(json!({
            "@odata.type": "#microsoft.graph.fileAttachment",
            "name": "plan.txt",
            "contentBytes": "cGxhbg==",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "att1"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkr3/send"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail_write::mail_reply(
        &c,
        Route::Graph,
        MailReplyArgs {
            id: "AAMkm1".into(),
            body: "See plan".into(),
            attachments: vec![f.to_string_lossy().into_owned()],
            draft: Some(false),
            ..MailReplyArgs::default()
        },
    )
    .await
    .expect("reply");
    assert_eq!(out["status"], "sent");
    assert_eq!(out["id"], "AAMkr3");
}

#[tokio::test]
async fn reply_falls_back_to_one_shot_reply_without_readwrite() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm1/createReply"))
        .respond_with(error(403, "ErrorAccessDenied", "Access is denied."))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm1/reply"))
        .and(body_partial_json(json!({"comment": "Sent anyway"})))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail_write::mail_reply(
        &c,
        Route::Graph,
        MailReplyArgs {
            id: "AAMkm1".into(),
            body: "Sent anyway".into(),
            draft: Some(false),
            ..MailReplyArgs::default()
        },
    )
    .await
    .expect("reply");
    assert_eq!(out["status"], "sent");
    assert!(out.get("id").is_none());
    assert!(out["note"].as_str().unwrap().contains("no message id"));
}

#[tokio::test]
async fn a_draft_reply_refused_with_403_is_an_error() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm1/createReply"))
        .respond_with(error(403, "ErrorAccessDenied", "Access is denied."))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm1/reply"))
        .respond_with(ResponseTemplate::new(202))
        .expect(0)
        .mount(&server)
        .await;
    let e = mail_write::mail_reply(
        &c,
        Route::Graph,
        MailReplyArgs {
            id: "AAMkm1".into(),
            body: "x".into(),
            ..MailReplyArgs::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        e.user_message().contains("Mail.ReadWrite"),
        "{}",
        e.user_message()
    );
}

#[tokio::test]
async fn forward_keeps_attachments_unless_told() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/outlook/me/messages/AAMkm1/createforward"))
        .and(body_partial_json(json!({
            "Comment": "FYI",
            "ToRecipients": [{"EmailAddress": {"Address": "eve@contoso.com"}}],
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(outlook_message("AAMkf1", "FW: Q3")))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail_write::mail_forward(
        &c,
        Route::OutlookRest,
        MailForwardArgs {
            id: "AAMkm1".into(),
            to: vec!["eve@contoso.com".into()],
            comment: Some("FYI".into()),
            ..MailForwardArgs::default()
        },
    )
    .await
    .expect("forward");
    assert_eq!(out["status"], "draft");
    assert_eq!(out["id"], "AAMkf1");

    // Without attachments: a new message quoting the original, no createForward.
    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkm2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph_message("AAMkm2", "Q3")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages/AAMkm2/createForward"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/messages"))
        .and(body_partial_json(json!({
            "subject": "FW: Q3",
            "toRecipients": [{"emailAddress": {"address": "eve@contoso.com"}}],
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(graph_message("AAMkf2", "FW: Q3")))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail_write::mail_forward(
        &c,
        Route::Graph,
        MailForwardArgs {
            id: "AAMkm2".into(),
            to: vec!["eve@contoso.com".into()],
            comment: Some("FYI".into()),
            include_attachments: Some(false),
            ..MailForwardArgs::default()
        },
    )
    .await
    .expect("forward without attachments");
    assert_eq!(out["id"], "AAMkf2");
    let sent = bodies(&server, "/graph/me/messages").await;
    let text = sent[0]["body"]["content"].as_str().unwrap();
    assert!(
        text.starts_with("FYI\n\n---------- Forwarded message"),
        "{text}"
    );
    assert!(text.contains("Numbers attached."), "{text}");
}

#[tokio::test]
async fn the_reply_card_resolves_recipients_from_the_original() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkm1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph_message("AAMkm1", "Q3")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "displayName": "Bob Kelso", "mail": "bob@contoso.com"
        })))
        .mount(&server)
        .await;
    let card = mail_write::reply_card(
        &c,
        Route::Graph,
        &MailReplyArgs {
            id: "AAMkm1".into(),
            body: "x".into(),
            reply_all: Some(true),
            ..MailReplyArgs::default()
        },
    )
    .await
    .expect("card");
    assert_eq!(card["mode"], "draft only, nothing is sent");
    assert_eq!(card["from"], "Bob Kelso <bob@contoso.com>");
    // The user's own address is not a recipient of their reply-all.
    assert_eq!(
        card["recipients"],
        "Ada Lovelace <ada@contoso.com>, carol@contoso.com"
    );
    assert_eq!(card["subject"], "RE: Q3");
}

// ---------------------------------------------------------------------------------------------
// Calendar

fn event_args() -> CreateEventArgs {
    CreateEventArgs {
        subject: "Planning".into(),
        start: "2026-05-04T09:00:00Z".into(),
        end: "2026-05-04T09:30:00Z".into(),
        ..CreateEventArgs::default()
    }
}

#[tokio::test]
async fn create_event_without_attendees_says_no_invitations() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/outlook/me/events"))
        .and(body_partial_json(json!({
            "Subject": "Planning",
            "Start": {"DateTime": "2026-05-04T09:00:00", "TimeZone": "UTC"},
            "End": {"DateTime": "2026-05-04T09:30:00", "TimeZone": "UTC"},
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "Id": "AAMkev1",
            "Subject": "Planning",
            "WebLink": "https://outlook.office365.com/owa/?itemid=AAMkev1",
            "Start": {"DateTime": "2026-05-04T09:00:00.0000000", "TimeZone": "UTC"},
            "End": {"DateTime": "2026-05-04T09:30:00.0000000", "TimeZone": "UTC"},
            "Attendees": [],
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = calendar_write::calendar_create_event(&c, Route::OutlookRest, event_args())
        .await
        .expect("create");
    assert_eq!(out["id"], "AAMkev1");
    assert_eq!(out["attendees"], "No invitations (only your calendar)");
    assert_eq!(out["backend"], "browser");
    let sent = bodies(&server, "/outlook/me/events").await;
    assert!(sent[0].get("Attendees").is_none());
}

#[tokio::test]
async fn teams_meeting_sets_online_meeting_provider() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/me/calendars/cal%201/events"))
        .and(body_partial_json(json!({
            "isOnlineMeeting": true,
            "onlineMeetingProvider": "teamsForBusiness",
            "attendees": [{"emailAddress": {"address": "ada@contoso.com"}, "type": "optional"}],
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": "AAMkev2",
            "subject": "Planning",
            "start": {"dateTime": "2026-05-04T09:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-05-04T09:30:00.0000000", "timeZone": "UTC"},
            "attendees": [{"emailAddress": {"name": "Ada", "address": "ada@contoso.com"}, "type": "optional"}],
            "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/abc"},
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut a = event_args();
    a.teams_meeting = Some(true);
    a.calendar_id = Some("cal 1".into());
    a.attendees = vec![Attendee {
        email: "ada@contoso.com".into(),
        kind: Some(calendar_write::AttendeeType::Optional),
    }];
    let out = calendar_write::calendar_create_event(&c, Route::Graph, a)
        .await
        .expect("create");
    assert_eq!(
        out["join_url"],
        "https://teams.microsoft.com/l/meetup-join/abc"
    );
    assert_eq!(out["attendees"], json!(["Ada <ada@contoso.com>"]));
}

fn invitation(organizer: bool, response_requested: bool) -> Value {
    json!({
        "id": "AAMkev3",
        "subject": "Review",
        "organizer": {"emailAddress": {"name": "Ada", "address": "ada@contoso.com"}},
        "start": {"dateTime": "2026-05-04T09:00:00.0000000", "timeZone": "UTC"},
        "end": {"dateTime": "2026-05-04T10:00:00.0000000", "timeZone": "UTC"},
        "isOrganizer": organizer,
        "responseRequested": response_requested,
    })
}

fn respond(response: Response) -> RespondArgs {
    RespondArgs {
        event_id: "AAMkev3".into(),
        response,
        comment: Some("Running late".into()),
        send_response: None,
        proposed_start: None,
        proposed_end: None,
    }
}

#[tokio::test]
async fn respond_maps_tentative_to_tentatively_accept_on_both_routes() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/events/AAMkev3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(invitation(false, true)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/AAMkev3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(invitation(false, true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/events/AAMkev3/tentativelyAccept"))
        .and(body_partial_json(
            json!({"comment": "Running late", "sendResponse": true}),
        ))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/outlook/me/events/AAMkev3/tentativelyaccept"))
        .and(body_partial_json(
            json!({"Comment": "Running late", "SendResponse": true}),
        ))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    let g = calendar_write::calendar_respond(&c, Route::Graph, respond(Response::Tentative))
        .await
        .expect("graph");
    assert_eq!(g["response"], "tentative");
    assert_eq!(g["sent_to_organizer"], true);
    calendar_write::calendar_respond(&c, Route::OutlookRest, respond(Response::Tentative))
        .await
        .expect("outlook");
    // Proposing a new time needs Graph.
    let mut p = respond(Response::Decline);
    p.proposed_start = Some("2026-05-05T09:00:00Z".into());
    p.proposed_end = Some("2026-05-05T10:00:00Z".into());
    assert!(
        calendar_write::calendar_respond(&c, Route::OutlookRest, p)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_answer_nobody_asked_for_is_recorded_without_sending() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/events/AAMkev3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(invitation(false, false)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/events/AAMkev3/accept"))
        .and(body_partial_json(json!({"sendResponse": false})))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    let out = calendar_write::calendar_respond(&c, Route::Graph, respond(Response::Accept))
        .await
        .expect("accept");
    assert_eq!(out["sent_to_organizer"], false);
    assert!(
        out["note"]
            .as_str()
            .unwrap()
            .contains("did not request responses")
    );
}

#[tokio::test]
async fn organizer_cannot_respond() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/events/AAMkev3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(invitation(true, true)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/me/events/AAMkev3/decline"))
        .respond_with(ResponseTemplate::new(202))
        .expect(0)
        .mount(&server)
        .await;
    let e = calendar_write::calendar_respond(&c, Route::Graph, respond(Response::Decline))
        .await
        .unwrap_err();
    assert!(
        e.user_message().contains("you are the organizer"),
        "{}",
        e.user_message()
    );
}

// ---------------------------------------------------------------------------------------------
// Teams chat

#[tokio::test]
async fn chat_send_posts_body_and_importance() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/chats/19%3Aabc%40thread.v2/messages"))
        .and(body_partial_json(json!({
            "body": {"contentType": "text", "content": "On my way"},
            "importance": "high",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": "1716000000000",
            "createdDateTime": "2026-05-04T09:00:00Z",
            "webUrl": "https://teams.microsoft.com/l/message/19:abc@thread.v2/1716000000000",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = chat_write::chat_send(
        &c,
        ChatSendArgs {
            chat_id: "19:abc@thread.v2".into(),
            text: "On my way".into(),
            content_type: None,
            importance: Some(ChatImportance::High),
        },
    )
    .await
    .expect("send");
    assert_eq!(out["id"], "1716000000000");
    assert_eq!(out["chat_id"], "19:abc@thread.v2");
    assert!(out["created"].as_str().is_some());
}

#[tokio::test]
async fn chat_send_403_names_chat_message_send() {
    let (server, c) = setup().await;
    Mock::given(method("POST"))
        .and(path("/graph/chats/19%3Aabc%40thread.v2/messages"))
        .respond_with(error(
            403,
            "Forbidden",
            "Missing scope permissions on the request.",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let e = chat_write::chat_send(
        &c,
        ChatSendArgs {
            chat_id: "19:abc@thread.v2".into(),
            text: "hi".into(),
            content_type: None,
            importance: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        e.user_message().contains("ChatMessage.Send"),
        "{}",
        e.user_message()
    );
}

#[tokio::test]
async fn the_chat_card_names_members_when_there_is_no_topic() {
    let (server, c) = setup().await;
    Mock::given(method("GET"))
        .and(path("/graph/chats/19%3Aabc%40thread.v2"))
        .respond_with(|_: &Request| {
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "19:abc@thread.v2",
                "topic": null,
                "members": [{"displayName": "Ada"}, {"displayName": "Bob"}],
            }))
        })
        .mount(&server)
        .await;
    let card = chat_write::chat_send_card(
        &c,
        &ChatSendArgs {
            chat_id: "19:abc@thread.v2".into(),
            text: "hello".into(),
            content_type: None,
            importance: None,
        },
    )
    .await
    .expect("card");
    assert_eq!(card["chat"], "Ada, Bob");
    assert_eq!(card["text"], "hello");
    assert!(!card.contains_key("importance"));
}

// ---------------------------------------------------------------------------------------------
// Registration and always-ask

#[tokio::test]
async fn write_tools_register_only_when_on_and_sends_join_always_ask() {
    use runtime::Plugin as _;
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    Box::new(tools::ToolsPlugin)
        .start(&rt)
        .await
        .expect("tools plugin");
    let reg = rt
        .lookup_when::<tools::ToolRegistry>(tools::REGISTRY_ACTOR)
        .await
        .expect("registry");

    m365::tools::apply_writes(&reg, true, true)
        .await
        .expect("writes on");
    let specs = reg.ask(tools::ListTools(None)).await.expect("list");
    for n in m365::tools::WRITE_TOOLS {
        let s = specs
            .iter()
            .find(|s| &s.name == n)
            .unwrap_or_else(|| panic!("{n} not registered"));
        let want = if *n == mail_write::DRAFT {
            tools::Risk::Mutating
        } else {
            tools::Risk::Destructive
        };
        assert_eq!(s.risk, want, "{n}");
        assert_eq!(s.schema["type"], "object", "{n}");
    }
    let ask = reg
        .ask(tools::GetAlwaysAsk { session: None })
        .await
        .expect("always ask");
    for n in m365::tools::SEND_TOOLS {
        assert!(ask.global.iter().any(|g| g == n), "{n} not always-ask");
    }
    for n in [mail_write::DRAFT, "mail_send", "mail_reply", "mail_forward"] {
        assert!(!ask.global.iter().any(|g| g == n), "{n} must not be forced");
    }

    m365::tools::set_send_always_ask(&reg, false)
        .await
        .expect("switch off");
    let ask = reg
        .ask(tools::GetAlwaysAsk { session: None })
        .await
        .expect("always ask");
    assert!(ask.global.iter().all(|g| !g.starts_with("m365_")));

    m365::tools::apply_writes(&reg, false, true)
        .await
        .expect("writes off");
    let specs = reg.ask(tools::ListTools(None)).await.expect("list");
    for n in m365::tools::WRITE_TOOLS {
        assert!(!specs.iter().any(|s| &s.name == n), "{n} still registered");
    }
}
