//! The read tools on the direct sign-in's Graph routes (design 255 §6.2–6.3): mail, calendar,
//! people search, presence and Teams transcripts reach Microsoft Graph only, with Graph's paths,
//! `$select` lists and filters, and — where the browser sign-in uses Outlook REST — produce
//! exactly the output the Outlook REST route produces for the same data.

mod common;

use std::sync::Arc;

use base64::Engine as _;
use common::{Tokens, client};
use m365::tools::calendar::{self, CalendarEventArgs, CalendarViewArgs};
use m365::tools::mail::{self, MailAttachmentArgs, MailReadArgs, MailSearchArgs, MailThreadArgs};
use m365::tools::people::{self, PeopleSearchArgs, PersonArgs};
use m365::tools::teams::{self, MeetingLookupArgs, MeetingRefArgs};
use m365::{BackendKind, GraphClient};
use serde_json::{Value, json};
use wiremock::matchers::{header, headers, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TZ: &str = "outlook.timezone=\"UTC\"";
const IMMUTABLE: &str = "IdType=\"ImmutableId\"";
const TEXT: &str = "outlook.body-content-type=\"text\"";
const JOIN: &str =
    "https://teams.microsoft.com/l/meetup-join/19%3ameeting_X%40thread.v2/0?context=%7b%7d";
const CHAT: &str = "19:meeting_X@thread.v2";
/// `CHAT` as a path segment (`tools::enc`).
const CHAT_SEGMENT: &str = "19%3Ameeting_X%40thread.v2";

/// The browser sign-in: Outlook REST for mail and calendar.
fn browser(server: &MockServer) -> GraphClient {
    client(server, Arc::new(Tokens::default()))
}

/// The direct sign-in: Graph for everything; presence and Substrate roots on the mock so a call
/// that should not happen is counted instead of leaving the machine.
fn direct(server: &MockServer) -> GraphClient {
    client(server, Arc::new(Tokens::default()))
        .with_kind(BackendKind::Direct)
        .with_presence_base(&format!("{}/presence", server.uri()))
        .with_teams_base(&format!("{}/substrate", server.uri()))
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

// ---------------------------------------------------------------------------------------------
// Mail

fn graph_message(i: usize, received: &str) -> Value {
    json!({
        "@odata.etag": "W/\"CQAAABYAAADAvF3EvM0nTZ9gN4P2a0vXAAAP4z7f\"",
        "id": format!("AAMkm{i}"),
        "subject": format!("Q3 budget #{i}"),
        "bodyPreview": "Hi team,\r\n\r\nattached is the   draft.",
        "from": {"emailAddress": {"name": "Ada Lovelace", "address": "ada@contoso.com"}},
        "toRecipients": [
            {"emailAddress": {"name": "Bob Kelso", "address": "bob@contoso.com"}},
            {"emailAddress": {"name": "carol@contoso.com", "address": "carol@contoso.com"}}
        ],
        "receivedDateTime": received,
        "isRead": i.is_multiple_of(2),
        "hasAttachments": i == 1,
        "webLink": format!("https://outlook.office365.com/owa/?ItemID=AAMkm{i}&exvsurl=1&viewmodel=ReadMessageItem"),
        "conversationId": "AAQkconv1",
    })
}

fn outlook_message(i: usize, received: &str) -> Value {
    json!({
        "@odata.etag": "W/\"CQAAABYAAADAvF3EvM0nTZ9gN4P2a0vXAAAP4z7f\"",
        "Id": format!("AAMkm{i}"),
        "Subject": format!("Q3 budget #{i}"),
        "BodyPreview": "Hi team,\r\n\r\nattached is the   draft.",
        "From": {"EmailAddress": {"Name": "Ada Lovelace", "Address": "ada@contoso.com"}},
        "ToRecipients": [
            {"EmailAddress": {"Name": "Bob Kelso", "Address": "bob@contoso.com"}},
            {"EmailAddress": {"Name": "carol@contoso.com", "Address": "carol@contoso.com"}}
        ],
        "ReceivedDateTime": received,
        "IsRead": i.is_multiple_of(2),
        "HasAttachments": i == 1,
        "WebLink": format!("https://outlook.office365.com/owa/?ItemID=AAMkm{i}&exvsurl=1&viewmodel=ReadMessageItem"),
        "ConversationId": "AAQkconv1",
    })
}

#[tokio::test]
async fn mail_filter_search_uses_graph_names_and_matches_outlook() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages"))
        .and(query_param(
            "$filter",
            "receivedDateTime ge 2026-05-01T00:00:00Z and receivedDateTime lt 2026-05-08T00:00:00Z \
             and isRead eq false and from/emailAddress/address eq 'ada@contoso.com'",
        ))
        .and(query_param("$orderby", "receivedDateTime desc"))
        .and(query_param("$top", "10"))
        .and(query_param(
            "$select",
            "subject,from,toRecipients,receivedDateTime,isRead,hasAttachments,bodyPreview,webLink,conversationId",
        ))
        .and(query_param_is_missing("$search"))
        // The client's own ImmutableId preference, not a second copy from the tool.
        .and(headers("prefer", vec![TZ, IMMUTABLE]))
        .respond_with(ok(json!({"value": [
            graph_message(3, "2026-05-03T08:00:00Z"),
            graph_message(1, "2026-05-05T08:00:00Z"),
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .respond_with(ok(json!({"value": [
            outlook_message(3, "2026-05-03T08:00:00Z"),
            outlook_message(1, "2026-05-05T08:00:00Z"),
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let args = MailSearchArgs {
        from: Some("ada@contoso.com".into()),
        since: Some("2026-05-01T00:00:00Z".into()),
        until: Some("2026-05-08T00:00:00Z".into()),
        unread_only: Some(true),
        top: Some(10),
        ..Default::default()
    };
    let graph = mail::mail_search(&direct(&server), args.clone())
        .await
        .expect("graph route");
    let outlook = mail::mail_search(&browser(&server), args)
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    assert_eq!(graph["count"], 2);
    assert_eq!(graph["messages"][0]["id"], "AAMkm1");
    assert_eq!(
        graph["messages"][0]["from"],
        "Ada Lovelace <ada@contoso.com>"
    );
    assert_eq!(graph["messages"][0]["unread"], true);
    assert_eq!(graph["messages"][0]["has_attachments"], true);
    assert_eq!(graph["messages"][0]["conversation_id"], "AAQkconv1");
}

#[tokio::test]
async fn mail_query_search_uses_graph_search() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages"))
        .and(query_param("$search", "\"budget\""))
        .and(query_param("$top", "25"))
        .and(query_param_is_missing("$filter"))
        .and(query_param_is_missing("$orderby"))
        .respond_with(ok(
            json!({"value": [graph_message(2, "2026-05-02T08:00:00Z")]}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let out = mail::mail_search(
        &direct(&server),
        MailSearchArgs {
            query: Some("budget".into()),
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 1);
    assert_eq!(out["messages"][0]["subject"], "Q3 budget #2");
    assert!(out["messages"][0].get("unread").is_none());
}

#[tokio::test]
async fn mail_read_with_attachments_matches_outlook() {
    let server = MockServer::start().await;
    let mut g = graph_message(1, "2026-05-05T08:00:00Z");
    g["ccRecipients"] = json!([{"emailAddress": {"name": "Dan", "address": "dan@contoso.com"}}]);
    g["sentDateTime"] = json!("2026-05-05T07:59:00Z");
    g["importance"] = json!("high");
    g["categories"] = json!(["Finance"]);
    g["body"] = json!({"contentType": "html", "content": "<p>Hi <b>team</b>,</p><p>see&nbsp;attached.</p>"});
    let mut o = outlook_message(1, "2026-05-05T08:00:00Z");
    o["CcRecipients"] = json!([{"EmailAddress": {"Name": "Dan", "Address": "dan@contoso.com"}}]);
    o["SentDateTime"] = json!("2026-05-05T07:59:00Z");
    o["Importance"] = json!("High");
    o["Categories"] = json!(["Finance"]);
    o["Body"] = json!({"ContentType": "HTML", "Content": "<p>Hi <b>team</b>,</p><p>see&nbsp;attached.</p>"});

    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkm1"))
        .and(query_param(
            "$select",
            "subject,from,toRecipients,ccRecipients,bccRecipients,replyTo,receivedDateTime,\
             sentDateTime,isRead,hasAttachments,importance,categories,webLink,conversationId,body",
        ))
        .and(headers("prefer", vec![TZ, IMMUTABLE, TEXT]))
        .respond_with(ok(g))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkm1/attachments"))
        .and(query_param("$select", "name,size,contentType,isInline"))
        .respond_with(ok(json!({"value": [
            {"@odata.type": "#microsoft.graph.fileAttachment", "id": "AAMkatt1",
             "name": "Q3.pdf", "size": 11, "contentType": "application/pdf", "isInline": false},
            {"@odata.type": "#microsoft.graph.itemAttachment", "id": "AAMkatt2",
             "name": "Fwd: plan", "size": 2048, "isInline": false},
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1"))
        .respond_with(ok(o))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1/attachments"))
        .respond_with(ok(json!({"value": [
            {"@odata.type": "#Microsoft.OutlookServices.FileAttachment", "Id": "AAMkatt1",
             "Name": "Q3.pdf", "Size": 11, "ContentType": "application/pdf", "IsInline": false},
            {"@odata.type": "#Microsoft.OutlookServices.ItemAttachment", "Id": "AAMkatt2",
             "Name": "Fwd: plan", "Size": 2048, "IsInline": false},
        ]})))
        .mount(&server)
        .await;

    let args = MailReadArgs {
        id: "AAMkm1".into(),
    };
    let graph = mail::mail_read(&direct(&server), args.clone())
        .await
        .expect("graph route");
    let outlook = mail::mail_read(&browser(&server), args)
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    assert_eq!(graph["importance"], "high");
    assert_eq!(graph["cc"], json!(["Dan <dan@contoso.com>"]));
    assert_eq!(graph["body"], "Hi team,\n\nsee attached.");
    assert_eq!(graph["attachments"][0]["id"], "AAMkatt1");
    assert_eq!(graph["attachments"][1]["kind"], "email");
}

#[tokio::test]
async fn mail_thread_filters_on_graph_conversation_id_and_matches_outlook() {
    let server = MockServer::start().await;
    let mut g = graph_message(2, "2026-05-02T08:00:00Z");
    g["uniqueBody"] = json!({"contentType": "text", "content": "Sounds good.\r\n"});
    let mut o = outlook_message(2, "2026-05-02T08:00:00Z");
    o["UniqueBody"] = json!({"ContentType": "Text", "Content": "Sounds good.\r\n"});
    Mock::given(method("GET"))
        .and(path("/graph/me/messages"))
        .and(query_param("$filter", "conversationId eq 'AAQkconv1'"))
        .and(query_param(
            "$select",
            "subject,from,toRecipients,ccRecipients,receivedDateTime,isRead,hasAttachments,\
             webLink,uniqueBody,bodyPreview",
        ))
        .and(headers("prefer", vec![TZ, IMMUTABLE, TEXT]))
        .respond_with(ok(json!({"value": [g]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .respond_with(ok(json!({"value": [o]})))
        .mount(&server)
        .await;
    let args = MailThreadArgs {
        conversation_id: "AAQkconv1".into(),
    };
    let graph = mail::mail_thread(&direct(&server), args.clone())
        .await
        .expect("graph route");
    let outlook = mail::mail_thread(&browser(&server), args)
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    assert_eq!(graph["messages"][0]["body"], "Sounds good.");
    assert_eq!(graph["subject"], "Q3 budget #2");
}

#[tokio::test]
async fn mail_folders_walk_graph_mail_folders_and_resolve_paths() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/mailFolders"))
        .and(query_param(
            "$select",
            "displayName,parentFolderId,childFolderCount,unreadItemCount,totalItemCount",
        ))
        .respond_with(ok(json!({"value": [
            {"id": "f1", "displayName": "Inbox", "childFolderCount": 1, "unreadItemCount": 3, "totalItemCount": 10},
            {"id": "f2", "displayName": "Sent Items", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 4},
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/mailFolders/f1/childFolders"))
        .respond_with(ok(json!({"value": [
            {"id": "f11", "displayName": "Projects", "childFolderCount": 0, "unreadItemCount": 1, "totalItemCount": 2},
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders"))
        .respond_with(ok(json!({"value": [
            {"Id": "f1", "DisplayName": "Inbox", "ChildFolderCount": 1, "UnreadItemCount": 3, "TotalItemCount": 10},
            {"Id": "f2", "DisplayName": "Sent Items", "ChildFolderCount": 0, "UnreadItemCount": 0, "TotalItemCount": 4},
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders/f1/childfolders"))
        .respond_with(ok(json!({"value": [
            {"Id": "f11", "DisplayName": "Projects", "ChildFolderCount": 0, "UnreadItemCount": 1, "TotalItemCount": 2},
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/mailFolders/f11/messages"))
        .respond_with(ok(
            json!({"value": [graph_message(4, "2026-05-04T08:00:00Z")]}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let graph = mail::mail_folders(&direct(&server))
        .await
        .expect("graph route");
    let outlook = mail::mail_folders(&browser(&server))
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    assert_eq!(graph["count"], 3);
    assert_eq!(graph["folders"][2]["path"], "Inbox/Projects");

    let found = mail::mail_search(
        &direct(&server),
        MailSearchArgs {
            folder: Some("Inbox/Projects".into()),
            ..Default::default()
        },
    )
    .await
    .expect("folder search");
    assert_eq!(found["messages"][0]["id"], "AAMkm4");
}

#[tokio::test]
async fn mail_attachment_is_saved_from_graph() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkm1/attachments/AAMkatt1"))
        .and(query_param("$select", "name,size,contentType,isInline"))
        .respond_with(ok(json!({
            "@odata.type": "#microsoft.graph.fileAttachment",
            "id": "AAMkatt1", "name": "Q3 report.pdf", "size": 11,
            "contentType": "application/pdf", "isInline": false,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages/AAMkm1/attachments/AAMkatt1"))
        .and(query_param_is_missing("$select"))
        .respond_with(ok(json!({
            "@odata.type": "#microsoft.graph.fileAttachment",
            "id": "AAMkatt1", "name": "Q3 report.pdf", "size": 11,
            "contentType": "application/pdf", "isInline": false,
            "contentBytes": base64::engine::general_purpose::STANDARD.encode(b"hello world"),
        })))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let out = mail::mail_attachment(
        &direct(&server),
        MailAttachmentArgs {
            message_id: "AAMkm1".into(),
            attachment_id: "AAMkatt1".into(),
        },
        dir.path(),
    )
    .await
    .expect("saved");
    let p = std::path::PathBuf::from(out["path"].as_str().unwrap());
    assert!(p.starts_with(dir.path()));
    assert_eq!(p.file_name().unwrap(), "Q3 report.pdf");
    assert_eq!(std::fs::read(&p).unwrap(), b"hello world");
    assert_eq!(out["content_type"], "application/pdf");
}

// ---------------------------------------------------------------------------------------------
// Calendar

fn graph_event() -> Value {
    json!({
        "id": "ev1",
        "subject": "Design review",
        "start": {"dateTime": "2026-05-04T09:00:00.0000000", "timeZone": "UTC"},
        "end": {"dateTime": "2026-05-04T10:00:00.0000000", "timeZone": "UTC"},
        "location": {"displayName": "Room 4"},
        "organizer": {"emailAddress": {"name": "Ada Lovelace", "address": "ada@contoso.com"}},
        "attendees": [
            {"type": "required", "status": {"response": "accepted"},
             "emailAddress": {"name": "Bob", "address": "bob@contoso.com"}},
            {"type": "optional", "status": {"response": "none"},
             "emailAddress": {"name": "Carol", "address": "carol@contoso.com"}},
        ],
        "isOnlineMeeting": true,
        "onlineMeeting": {"joinUrl": JOIN},
        "showAs": "tentative",
        "isCancelled": false,
        "isAllDay": false,
        "responseStatus": {"response": "tentativelyAccepted"},
        "type": "occurrence",
        "seriesMasterId": "evS",
        "sensitivity": "private",
        "categories": ["Blue category"],
        "isOrganizer": false,
        "webLink": "https://outlook.office365.com/owa/?itemid=ev1&exvsurl=1&path=/calendar/item",
        "bodyPreview": "agenda",
    })
}

fn outlook_event() -> Value {
    json!({
        "Id": "ev1",
        "Subject": "Design review",
        "Start": {"DateTime": "2026-05-04T09:00:00.0000000", "TimeZone": "UTC"},
        "End": {"DateTime": "2026-05-04T10:00:00.0000000", "TimeZone": "UTC"},
        "Location": {"DisplayName": "Room 4"},
        "Organizer": {"EmailAddress": {"Name": "Ada Lovelace", "Address": "ada@contoso.com"}},
        "Attendees": [
            {"Type": "Required", "Status": {"Response": "Accepted"},
             "EmailAddress": {"Name": "Bob", "Address": "bob@contoso.com"}},
            {"Type": "Optional", "Status": {"Response": "None"},
             "EmailAddress": {"Name": "Carol", "Address": "carol@contoso.com"}},
        ],
        "IsOnlineMeeting": true,
        "OnlineMeeting": {"JoinUrl": JOIN},
        "ShowAs": "Tentative",
        "IsCancelled": false,
        "IsAllDay": false,
        "ResponseStatus": {"Response": "TentativelyAccepted"},
        "Type": "Occurrence",
        "SeriesMasterId": "evS",
        "Sensitivity": "Private",
        "Categories": ["Blue category"],
        "IsOrganizer": false,
        "WebLink": "https://outlook.office365.com/owa/?itemid=ev1&exvsurl=1&path=/calendar/item",
        "BodyPreview": "agenda",
    })
}

#[tokio::test]
async fn calendar_view_reads_graph_calendar_view_and_matches_outlook() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/calendarView"))
        .and(query_param("startDateTime", "2026-05-04T00:00:00Z"))
        .and(query_param("endDateTime", "2026-05-05T00:00:00Z"))
        .and(query_param("$orderby", "start/dateTime"))
        .and(query_param("$top", "250"))
        .and(query_param(
            "$select",
            "subject,start,end,location,organizer,attendees,isOnlineMeeting,onlineMeeting,\
             onlineMeetingUrl,showAs,isCancelled,webLink,bodyPreview,isAllDay,responseStatus,\
             type,seriesMasterId,sensitivity,categories,isOrganizer",
        ))
        .and(headers("prefer", vec![TZ, IMMUTABLE]))
        .respond_with(ok(json!({"value": [graph_event()]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendarview"))
        .respond_with(ok(json!({"value": [outlook_event()]})))
        .expect(1)
        .mount(&server)
        .await;
    let args = CalendarViewArgs {
        start: "2026-05-04T00:00:00Z".into(),
        end: "2026-05-05T00:00:00Z".into(),
        calendar_id: None,
    };
    let graph = calendar::calendar_view(&direct(&server), args.clone())
        .await
        .expect("graph route");
    let outlook = calendar::calendar_view(&browser(&server), args)
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    let e = &graph["events"][0];
    assert_eq!(e["my_response"], "TentativelyAccepted");
    assert_eq!(e["show_as"], "Tentative");
    assert_eq!(e["recurring"], true);
    assert_eq!(e["join_url"], JOIN);
    assert_eq!(
        e["web_link"],
        "https://outlook.office365.com/calendar/item/ev1"
    );
}

#[tokio::test]
async fn calendar_view_of_another_calendar_uses_its_graph_calendar_view() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/calendars/c2/calendarView"))
        .respond_with(ok(json!({"value": []})))
        .expect(1)
        .mount(&server)
        .await;
    let out = calendar::calendar_view(
        &direct(&server),
        CalendarViewArgs {
            start: "2026-05-04".into(),
            end: "2026-05-05".into(),
            calendar_id: Some("c2".into()),
        },
    )
    .await
    .expect("view");
    assert_eq!(out["count"], 0);
}

#[tokio::test]
async fn calendar_event_reads_graph_event_and_matches_outlook() {
    let server = MockServer::start().await;
    let mut g = graph_event();
    g["body"] = json!({"contentType": "text", "content": "Agenda:\n1. numbers\n"});
    g["recurrence"] = json!({
        "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday"],
            "firstDayOfWeek": "sunday", "index": "first"},
        "range": {"type": "noEnd", "startDate": "2026-05-04", "endDate": "0001-01-01",
            "recurrenceTimeZone": "UTC", "numberOfOccurrences": 0},
    });
    let mut o = outlook_event();
    o["Body"] = json!({"ContentType": "Text", "Content": "Agenda:\n1. numbers\n"});
    o["Recurrence"] = json!({
        "Pattern": {"Type": "Weekly", "Interval": 1, "DaysOfWeek": ["Monday"],
            "FirstDayOfWeek": "Sunday", "Index": "First"},
        "Range": {"Type": "NoEnd", "StartDate": "2026-05-04", "EndDate": "0001-01-01",
            "RecurrenceTimeZone": "UTC", "NumberOfOccurrences": 0},
    });
    Mock::given(method("GET"))
        .and(path("/graph/me/events/ev1"))
        .and(query_param(
            "$select",
            "subject,start,end,location,organizer,attendees,isOnlineMeeting,onlineMeeting,\
             onlineMeetingUrl,showAs,isCancelled,webLink,bodyPreview,isAllDay,responseStatus,\
             type,seriesMasterId,sensitivity,categories,isOrganizer,body,recurrence,iCalUId",
        ))
        .and(headers("prefer", vec![TZ, IMMUTABLE, TEXT]))
        .respond_with(ok(g))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/ev1"))
        .respond_with(ok(o))
        .mount(&server)
        .await;
    let args = CalendarEventArgs { id: "ev1".into() };
    let graph = calendar::calendar_event(&direct(&server), args.clone())
        .await
        .expect("graph route");
    let outlook = calendar::calendar_event(&browser(&server), args)
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    assert_eq!(graph["body"], "Agenda:\n1. numbers");
    assert_eq!(graph["sensitivity"], "Private");
    assert_eq!(
        graph["recurrence"]["Pattern"]["DaysOfWeek"],
        json!(["Monday"])
    );
    assert_eq!(graph["attendees"]["count"], 2);
}

#[tokio::test]
async fn calendars_list_reads_graph_and_matches_outlook() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/calendars"))
        .and(query_param("$top", "100"))
        .respond_with(ok(json!({"value": [
            {"id": "c1", "name": "Calendar", "color": "auto", "hexColor": "",
             "isDefaultCalendar": true, "canEdit": true,
             "owner": {"name": "Ada Lovelace", "address": "ada@contoso.com"}},
            {"id": "c2", "name": "Team", "color": "lightBlue", "hexColor": "",
             "isDefaultCalendar": false, "canEdit": false,
             "owner": {"name": "Team", "address": "team@contoso.com"}},
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendars"))
        .respond_with(ok(json!({"value": [
            {"Id": "c1", "Name": "Calendar", "Color": "Auto", "HexColor": "",
             "IsDefaultCalendar": true, "CanEdit": true,
             "Owner": {"Name": "Ada Lovelace", "Address": "ada@contoso.com"}},
            {"Id": "c2", "Name": "Team", "Color": "LightBlue", "HexColor": "",
             "IsDefaultCalendar": false, "CanEdit": false,
             "Owner": {"Name": "Team", "Address": "team@contoso.com"}},
        ]})))
        .mount(&server)
        .await;
    let graph = calendar::calendars(&direct(&server))
        .await
        .expect("graph route");
    let outlook = calendar::calendars(&browser(&server))
        .await
        .expect("outlook route");
    assert_eq!(graph, outlook);
    assert_eq!(graph["calendars"][0]["default"], true);
    assert!(graph["calendars"][0].get("color").is_none());
    assert_eq!(graph["calendars"][1]["color"], "LightBlue");
}

// ---------------------------------------------------------------------------------------------
// People and presence

fn graph_user(id: &str, name: &str, mail: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.user",
        "id": id,
        "displayName": name,
        "mail": mail,
        "userPrincipalName": mail.to_lowercase(),
        "jobTitle": "Retail Manager",
        "department": "Retail",
        "officeLocation": "18/2111",
        "companyName": "Contoso",
        "businessPhones": ["+1 425 555 0109"],
        "mobilePhone": null,
    })
}

#[tokio::test]
async fn people_search_on_direct_searches_the_directory_with_eventual_consistency() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/people"))
        .and(query_param("$search", "\"ada\""))
        .respond_with(ok(json!({"value": []})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .and(query_param(
            "$search",
            "\"displayName:ada\" OR \"mail:ada\"",
        ))
        .and(header("consistencylevel", "eventual"))
        .respond_with(ok(json!({"value": [graph_user(
            "6e7b768e-07e2-4810-8459-485f84f8f204",
            "Ada Lovelace",
            "ada@contoso.com",
        )]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .and(query_param_is_missing("$search"))
        .respond_with(ok(json!({"value": []})))
        .mount(&server)
        .await;
    let out = people::people_search(
        &direct(&server),
        PeopleSearchArgs {
            query: "ada".into(),
            limit: None,
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 1);
    assert_eq!(out["people"][0]["email"], "ada@contoso.com");
    assert!(out.get("source").is_none());
}

#[tokio::test]
async fn people_search_on_direct_never_falls_back_to_outlook_suggestions() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/people"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"error": {"code": "generalException", "message": "boom"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"error": {"code": "generalException", "message": "boom"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/search/api/v1/suggestions"))
        .respond_with(ok(json!({"Groups": []})))
        .expect(0)
        .mount(&server)
        .await;
    let err = people::people_search(
        &direct(&server),
        PeopleSearchArgs {
            query: "ada".into(),
            limit: None,
        },
    )
    .await
    .expect_err("graph failed and there is no Outlook fallback");
    assert_eq!(err.status(), Some(500));
}

#[tokio::test]
async fn person_presence_on_direct_comes_from_graph_only() {
    let server = MockServer::start().await;
    let id = "6e7b768e-07e2-4810-8459-485f84f8f204";
    Mock::given(method("GET"))
        .and(path("/graph/users/ada%40contoso.com"))
        .respond_with(ok(graph_user(id, "Ada Lovelace", "ada@contoso.com")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/presence/v1/presence/getpresence/"))
        .respond_with(ok(json!([])))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/communications/getPresencesByUserId"))
        .respond_with(ok(json!({"value": [
            {"id": id, "availability": "Busy", "activity": "InACall"},
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let out = people::person(
        &direct(&server),
        PersonArgs {
            id_or_email: "ada@contoso.com".into(),
        },
    )
    .await
    .expect("person");
    assert_eq!(
        out["presence"],
        json!({"availability": "Busy", "activity": "InACall"})
    );
}

// ---------------------------------------------------------------------------------------------
// Teams meetings

#[tokio::test]
async fn meeting_lookup_on_direct_reads_the_event_from_graph() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/events/ev1"))
        .and(query_param(
            "$select",
            "subject,start,end,isOnlineMeeting,onlineMeeting,onlineMeetingUrl,body",
        ))
        .respond_with(ok(json!({
            "id": "ev1",
            "subject": "Design review",
            "start": {"dateTime": "2026-05-04T09:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-05-04T10:00:00.0000000", "timeZone": "UTC"},
            "isOnlineMeeting": true,
            "onlineMeeting": {"joinUrl": JOIN},
            "body": {"contentType": "text", "content": "agenda"},
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/ev1"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings"))
        .and(query_param("$filter", format!("JoinWebUrl eq '{JOIN}'")))
        .respond_with(ok(json!({"value": [{
            "id": "MSo1",
            "subject": "Design review",
            "joinWebUrl": JOIN,
            "chatInfo": {"threadId": CHAT},
        }]})))
        .expect(1)
        .mount(&server)
        .await;
    let out = teams::meeting_lookup(
        &direct(&server),
        MeetingLookupArgs {
            event_id: Some("ev1".into()),
            join_url: None,
        },
    )
    .await
    .expect("lookup");
    assert_eq!(out["id"], "MSo1");
    assert_eq!(out["chat_id"], CHAT);
    assert_eq!(out["event"]["subject"], "Design review");
}

#[tokio::test]
async fn transcripts_on_direct_find_the_meeting_from_the_chat_through_graph() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/substrate/api/beta/me/WorkingSetFiles/"))
        .respond_with(ok(json!({"value": []})))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/graph/chats/{CHAT_SEGMENT}")))
        .and(query_param("$select", "onlineMeetingInfo"))
        .respond_with(ok(json!({
            "id": CHAT,
            "onlineMeetingInfo": {"joinWebUrl": JOIN},
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings"))
        .and(query_param("$filter", format!("JoinWebUrl eq '{JOIN}'")))
        .respond_with(ok(json!({"value": [{"id": "MSo1"}]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/onlineMeetings/MSo1/transcripts"))
        .respond_with(ok(json!({"value": [
            {"id": "t1", "createdDateTime": "2026-05-04T10:00:00Z", "endDateTime": "2026-05-04T11:00:00Z"},
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let out = teams::meeting_transcripts(
        &direct(&server),
        MeetingRefArgs {
            chat_id: Some(CHAT.into()),
            meeting_id: None,
        },
    )
    .await
    .expect("transcripts");
    assert_eq!(out["source"], "graph");
    assert_eq!(out["meeting_id"], "MSo1");
    assert_eq!(out["transcripts"][0]["id"], "t1");
}

#[tokio::test]
async fn transcripts_on_direct_from_a_non_meeting_chat_say_so() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/graph/chats/{CHAT_SEGMENT}")))
        .respond_with(ok(json!({"id": CHAT, "onlineMeetingInfo": null})))
        .expect(1)
        .mount(&server)
        .await;
    let err = teams::meeting_recordings(
        &direct(&server),
        MeetingRefArgs {
            chat_id: Some(CHAT.into()),
            meeting_id: None,
        },
    )
    .await
    .expect_err("not a meeting chat");
    assert!(
        err.user_message().contains("not a Teams meeting chat"),
        "{err}"
    );
}
