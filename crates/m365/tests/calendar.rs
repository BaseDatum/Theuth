//! The calendar family against a wiremock Outlook REST API, and the plugin's registration of
//! every family's tools on a real tool registry.

mod common;

use std::sync::Arc;

use common::{Tokens, client};
use m365::tools::calendar::{
    self, CalendarEventArgs, CalendarSearchArgs, CalendarViewArgs, MAX_EVENTS,
};
use serde_json::{Value, json};
use wiremock::matchers::{header, headers, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn event(i: usize, subject: &str) -> Value {
    json!({
        "Id": format!("ev{i}"),
        "Subject": subject,
        "Start": {"DateTime": "2026-05-04T09:00:00.0000000", "TimeZone": "UTC"},
        "End": {"DateTime": "2026-05-04T09:30:00.0000000", "TimeZone": "UTC"},
        "Organizer": {"EmailAddress": {"Name": "Ada Lovelace", "Address": "ada@contoso.com"}},
        "Attendees": [],
        "ShowAs": "Busy",
        "IsCancelled": false,
        "BodyPreview": "quarterly numbers",
    })
}

#[tokio::test]
async fn view_reads_the_range_with_the_companion_select() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendarview"))
        .and(query_param("startDateTime", "2026-05-04T00:00:00Z"))
        .and(query_param("endDateTime", "2026-05-05T00:00:00Z"))
        .and(query_param("$orderby", "Start/DateTime"))
        .and(header("prefer", "outlook.timezone=\"UTC\""))
        .respond_with(|r: &Request| {
            // Times go out as UTC `Z` instants: no `+` offset that a query would read as a space.
            let raw = r.url.query().unwrap_or_default();
            assert!(
                raw.contains("startDateTime=2026-05-04T00:00:00Z&endDateTime=2026-05-05T00:00:00Z"),
                "{raw}"
            );
            assert!(raw.contains("$top=250"), "explicit page size: {raw}");
            let select = r
                .url
                .query_pairs()
                .find(|(k, _)| k == "$select")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            for f in [
                "Subject",
                "Attendees",
                "OnlineMeeting",
                "WebLink",
                "BodyPreview",
                "ShowAs",
            ] {
                assert!(select.contains(f), "$select lacks {f}: {select}");
            }
            ResponseTemplate::new(200).set_body_json(json!({"value": [event(1, "Standup")]}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = calendar::calendar_view(
        &c,
        CalendarViewArgs {
            start: "2026-05-04T02:00:00+02:00".into(),
            end: "2026-05-05T00:00:00Z".into(),
            calendar_id: None,
        },
    )
    .await
    .expect("view");
    assert_eq!(out["count"], 1);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["events"][0]["subject"], "Standup");
    assert_eq!(
        out["events"][0]["organizer"],
        "Ada Lovelace <ada@contoso.com>"
    );
    assert!(out.get("hint").is_none());
}

#[tokio::test]
async fn view_of_another_calendar_and_the_2000_cap() {
    let server = MockServer::start().await;
    let next = format!(
        "{}/outlook/me/calendars/cal%2F1/calendarview?page=2",
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendars/cal%2F1/calendarview"))
        .respond_with(move |r: &Request| {
            let page2 = r.url.query_pairs().any(|(k, _)| k == "page");
            let base = if page2 { 1000 } else { 0 };
            let value: Vec<Value> = (0..1000).map(|i| event(base + i, "x")).collect();
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": value, "@odata.nextLink": next.clone()}))
        })
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = calendar::calendar_view(
        &c,
        CalendarViewArgs {
            start: "2026-01-01".into(),
            end: "2027-01-01".into(),
            calendar_id: Some("cal/1".into()),
        },
    )
    .await
    .expect("view");
    assert_eq!(out["count"], MAX_EVENTS);
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].as_str().unwrap().contains("narrower"));
}

#[tokio::test]
async fn bad_ranges_are_refused_before_any_request() {
    let server = MockServer::start().await;
    let c = client(&server, Arc::new(Tokens::default()));
    let err = calendar::calendar_view(
        &c,
        CalendarViewArgs {
            start: "2026-05-05".into(),
            end: "2026-05-04".into(),
            calendar_id: None,
        },
    )
    .await
    .expect_err("end before start");
    assert!(err.to_string().contains("must be after"));
    let err = calendar::calendar_view(
        &c,
        CalendarViewArgs {
            start: "next tuesday".into(),
            end: "2026-05-04".into(),
            calendar_id: None,
        },
    )
    .await
    .expect_err("unparseable");
    assert!(err.to_string().contains("not a date"));
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}

#[tokio::test]
async fn event_reads_the_text_body_and_every_attendee() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/events/AAMk%3D%3D"))
        .and(headers(
            "prefer",
            vec!["outlook.timezone=\"UTC\"", "outlook.body-content-type=\"text\""],
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Id": "AAMk==",
            "Subject": "Planning",
            "Start": {"DateTime": "2026-05-04T09:00:00.0000000"},
            "End": {"DateTime": "2026-05-04T10:00:00.0000000"},
            "Attendees": (0..15).map(|i| json!({"EmailAddress": {"Name": format!("P{i}"), "Address": format!("p{i}@x.com")}, "Status": {"Response": "Accepted"}, "Type": "Required"})).collect::<Vec<_>>(),
            "Body": {"ContentType": "Text", "Content": "Agenda:\n1. budget"},
            "BodyPreview": "Agenda: 1. budget",
            "Sensitivity": "Private",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = calendar::calendar_event(
        &c,
        CalendarEventArgs {
            id: "AAMk==".into(),
        },
    )
    .await
    .expect("event");
    assert_eq!(out["body"], "Agenda:\n1. budget");
    assert!(out.get("preview").is_none());
    assert_eq!(out["attendees"]["count"], 15);
    assert_eq!(out["attendees"]["list"].as_array().unwrap().len(), 15);
    assert_eq!(out["sensitivity"], "Private");
}

#[tokio::test]
async fn calendars_list_compactly() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendars"))
        .and(query_param("$top", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            {"Id": "c1", "Name": "Calendar", "IsDefaultCalendar": true, "HexColor": "#a1b2c3", "CanEdit": true,
             "Owner": {"Name": "Me", "Address": "me@contoso.com"}},
            {"Id": "c2", "Name": "Team", "Color": "Auto", "HexColor": "", "CanEdit": false},
            {"Name": "no id is skipped"},
        ]})))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = calendar::calendars(&c).await.expect("calendars");
    assert_eq!(out["count"], 2);
    assert_eq!(out["calendars"][0]["default"], true);
    assert_eq!(out["calendars"][0]["color"], "#a1b2c3");
    assert_eq!(out["calendars"][0]["owner"], "Me <me@contoso.com>");
    assert!(out["calendars"][1].get("color").is_none());
    assert_eq!(out["calendars"][1]["can_edit"], false);
}

#[tokio::test]
async fn search_matches_every_word_across_fields() {
    let server = MockServer::start().await;
    let mut planning = event(2, "Q3 planning");
    planning["Location"] = json!({"DisplayName": "Room Ada"});
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendarview"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            event(1, "Standup"),
            planning,
            event(3, "Budget review"),
        ]})))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = calendar::calendar_search(
        &c,
        CalendarSearchArgs {
            query: "planning ADA".into(),
            start: None,
            end: None,
            calendar_id: None,
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 1);
    assert_eq!(out["events"][0]["id"], "ev2");
    assert_eq!(out["query"], "planning ADA");

    let none = calendar::calendar_search(
        &c,
        CalendarSearchArgs {
            query: "offsite".into(),
            start: Some("2026-05-01".into()),
            end: Some("2026-06-01".into()),
            calendar_id: None,
        },
    )
    .await
    .expect("search");
    assert_eq!(none["count"], 0);
}

#[tokio::test]
async fn the_plugin_registers_every_family_tool_read_only() {
    use runtime::Plugin as _;
    let names: Vec<String> = m365::tools::all().iter().map(|t| t.spec().name).collect();
    for n in [
        "m365_calendar_view",
        "m365_calendar_event",
        "m365_calendars",
        "m365_calendar_search",
    ] {
        assert!(names.iter().any(|x| x == n), "missing {n}");
    }

    let dir = tempfile::tempdir().unwrap();
    let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    Box::new(tools::ToolsPlugin)
        .start(&rt)
        .await
        .expect("tools plugin");
    Box::new(m365::M365Plugin)
        .start(&rt)
        .await
        .expect("m365 plugin");
    let reg = rt
        .lookup_when::<tools::ToolRegistry>(tools::REGISTRY_ACTOR)
        .await
        .expect("registry");
    let mut specs = Vec::new();
    for _ in 0..200 {
        specs = reg.ask(tools::ListTools(None)).await.expect("list");
        if names.iter().all(|n| specs.iter().any(|s| &s.name == n)) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    for n in &names {
        let s = specs
            .iter()
            .find(|s| &s.name == n)
            .unwrap_or_else(|| panic!("{n} not registered"));
        assert!(n.starts_with("m365_"), "{n}");
        assert_eq!(s.risk, tools::Risk::ReadOnly, "{n}");
        assert_eq!(s.schema["type"], "object", "{n}");
    }
    assert!(
        m365::client_handle().is_some(),
        "the plugin installs the client"
    );
}
