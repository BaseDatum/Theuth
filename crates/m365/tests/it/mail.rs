//! The mail family against a wiremock Outlook REST API (`/api/v2.0` shapes).

use crate::common;

use std::sync::Arc;

use base64::Engine as _;
use common::{Tokens, client};
use m365::GraphError;
use m365::tools::mail::{
    self, MAX_THREAD, MailAttachmentArgs, MailReadArgs, MailSearchArgs, MailThreadArgs,
};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CTX: &str = "https://outlook.office.com/api/v2.0/$metadata#Me/Messages";

fn message(i: usize, received: &str) -> Value {
    json!({
        "@odata.id": format!("https://outlook.office.com/api/v2.0/Users('0f1e@72f9')/Messages('AAMkm{i}')"),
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

fn select_of(r: &Request) -> String {
    r.url
        .query_pairs()
        .find(|(k, _)| k == "$select")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

fn graph_error(status: u16, code: &str, msg: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("request-id", "5d1c3a0e-0000-4000-8000-000000000001")
        .set_body_json(json!({"error": {"code": code, "message": msg}}))
}

#[tokio::test]
async fn search_without_query_is_an_exact_ordered_filter() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .and(query_param(
            "$filter",
            "ReceivedDateTime ge 2026-05-01T00:00:00Z and ReceivedDateTime lt 2026-05-08T00:00:00Z \
             and IsRead eq false and From/EmailAddress/Address eq 'ada@contoso.com'",
        ))
        .and(query_param("$orderby", "ReceivedDateTime desc"))
        .and(query_param("$top", "10"))
        .and(query_param_is_missing("$search"))
        .respond_with(|r: &Request| {
            // Times travel as UTC `Z` and spaces as %20, never `+` (read as a space by Graph).
            let raw = r.url.query().unwrap_or_default();
            assert!(
                raw.contains("$filter=ReceivedDateTime%20ge%202026-05-01T00%3A00%3A00Z%20and"),
                "{raw}"
            );
            assert!(!raw.contains('+'), "{raw}");
            let select = select_of(r);
            for f in [
                "Subject",
                "From",
                "ToRecipients",
                "ReceivedDateTime",
                "IsRead",
                "HasAttachments",
                "BodyPreview",
                "WebLink",
                "ConversationId",
            ] {
                assert!(select.contains(f), "$select lacks {f}: {select}");
            }
            ResponseTemplate::new(200).set_body_json(json!({
                "@odata.context": CTX,
                "value": [message(1, "2026-05-04T09:12:33Z"), message(3, "2026-05-03T17:00:00Z")]
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_search(
        &c,
        MailSearchArgs {
            from: Some("ada@contoso.com".into()),
            since: Some("2026-05-01T00:00:00Z".into()),
            until: Some("2026-05-08T00:00:00Z".into()),
            unread_only: Some(true),
            top: Some(10),
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 2);
    assert_eq!(out["truncated"], false);
    assert!(out.get("hint").is_none());
    let m = &out["messages"][0];
    assert_eq!(m["id"], "AAMkm1");
    assert_eq!(m["subject"], "Q3 budget #1");
    assert_eq!(m["from"], "Ada Lovelace <ada@contoso.com>");
    assert_eq!(
        m["to"],
        json!(["Bob Kelso <bob@contoso.com>", "carol@contoso.com"])
    );
    assert_eq!(m["unread"], true);
    assert_eq!(m["has_attachments"], true);
    assert_eq!(m["preview"], "Hi team, attached is the draft.");
    assert_eq!(m["conversation_id"], "AAQkconv1");
    assert!(
        m["web_link"]
            .as_str()
            .unwrap()
            .starts_with("https://outlook.office365.com/owa/")
    );
    let at = chrono::DateTime::parse_from_rfc3339(m["received"].as_str().unwrap()).unwrap();
    assert_eq!(at.to_utc().to_rfc3339(), "2026-05-04T09:12:33+00:00");
    assert!(out["messages"][1].get("has_attachments").is_none());
}

#[tokio::test]
async fn search_with_query_pages_and_truncates_at_top() {
    let server = MockServer::start().await;
    let next = format!(
        "{}/outlook/me/messages?$search={}&$top=4&$skiptoken=MSZZVlJCUFF",
        server.uri(),
        m365::tools::enc("\"budget from:\\\"Ada Lovelace\\\"\"")
    );
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .and(query_param(
            "$search",
            "\"budget from:\\\"Ada Lovelace\\\"\"",
        ))
        .and(header("consistencylevel", "eventual"))
        .and(query_param_is_missing("$filter"))
        .and(query_param_is_missing("$orderby"))
        .respond_with(move |r: &Request| {
            let page2 = r.url.query_pairs().any(|(k, _)| k == "$skiptoken");
            assert!(!r.url.query_pairs().any(|(k, _)| k == "$skip"));
            // Page 2 repeats message 2 across the boundary, as Outlook search can.
            let ids: &[usize] = if page2 { &[2, 3, 4] } else { &[1, 2] };
            ResponseTemplate::new(200).set_body_json(json!({
                "@odata.context": CTX,
                "value": ids
                    .iter()
                    .map(|&i| message(i, &format!("2026-05-0{}T10:00:00Z", 9 - i)))
                    .collect::<Vec<_>>(),
                "@odata.nextLink": next,
            }))
        })
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_search(
        &c,
        MailSearchArgs {
            query: Some("budget".into()),
            from: Some("Ada Lovelace".into()),
            top: Some(4),
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 3);
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].as_str().unwrap().contains("since/until"));
    let ids: Vec<&str> = out["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["AAMkm1", "AAMkm2", "AAMkm3"]);
}

#[tokio::test]
async fn search_query_applies_exact_range_and_unread_after_kql() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .respond_with(|r: &Request| {
            let search = r
                .url
                .query_pairs()
                .find(|(k, _)| k == "$search")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            assert_eq!(search, "\"invoice received>=2026-04-30\"");
            ResponseTemplate::new(200).set_body_json(json!({
                "@odata.context": CTX,
                "value": [
                    message(1, "2026-05-02T10:00:00Z"),  // unread, in range
                    message(2, "2026-05-02T09:00:00Z"),  // read
                    message(3, "2026-04-30T12:00:00Z"),  // unread, before since
                ],
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_search(
        &c,
        MailSearchArgs {
            query: Some("invoice".into()),
            since: Some("2026-05-01T00:00:00Z".into()),
            unread_only: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 1);
    assert_eq!(out["messages"][0]["id"], "AAMkm1");
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn search_resolves_folder_names_and_well_known_aliases() {
    let server = MockServer::start().await;
    let inbox = "AAMkAGI2TG93AAA=inbox-folder-id-0000000000000000";
    let projects = "AAMkAGI2TG93AAA=projects-folder-id-00000000000000";
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [
                {"Id": inbox, "DisplayName": "Inbox", "ParentFolderId": "root", "ChildFolderCount": 1, "UnreadItemCount": 4, "TotalItemCount": 120},
                {"Id": "AAMkAGI2TG93AAA=sent-folder-id-00000000000000000", "DisplayName": "Sent Items", "ChildFolderCount": 0, "UnreadItemCount": 0, "TotalItemCount": 30}
            ]
        })))
        .expect(2) // the named folder, then the unknown one
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/outlook/me/MailFolders/{}/childfolders", "AAMkAGI2TG93AAA%3Dinbox-folder-id-0000000000000000")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [{"Id": projects, "DisplayName": "Projects", "ParentFolderId": inbox, "ChildFolderCount": 0, "UnreadItemCount": 1, "TotalItemCount": 7}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/outlook/me/MailFolders/AAMkAGI2TG93AAA%3Dprojects-folder-id-00000000000000/messages",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": [message(5, "2026-05-01T08:00:00Z")]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders/sentitems/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_search(
        &c,
        MailSearchArgs {
            folder: Some("inbox/projects".into()),
            ..Default::default()
        },
    )
    .await
    .expect("named folder");
    assert_eq!(out["messages"][0]["id"], "AAMkm5");
    let out = mail::mail_search(
        &c,
        MailSearchArgs {
            folder: Some("Sent Items".into()),
            ..Default::default()
        },
    )
    .await
    .expect("well-known folder");
    assert_eq!(out["count"], 0);
    let err = mail::mail_search(
        &c,
        MailSearchArgs {
            folder: Some("Nope".into()),
            ..Default::default()
        },
    )
    .await
    .expect_err("unknown folder");
    assert!(
        err.user_message().contains("m365_mail_folders"),
        "{}",
        err.user_message()
    );
}

#[tokio::test]
async fn search_403_says_access_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .respond_with(graph_error(
            403,
            "ErrorAccessDenied",
            "Access is denied. Check credentials and try again.",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let err = mail::mail_search(&c, MailSearchArgs::default())
        .await
        .expect_err("403");
    match &err {
        GraphError::Http {
            status,
            code,
            request_id,
            ..
        } => {
            assert_eq!(*status, 403);
            assert_eq!(code.as_deref(), Some("ErrorAccessDenied"));
            assert_eq!(
                request_id.as_deref(),
                Some("5d1c3a0e-0000-4000-8000-000000000001")
            );
        }
        other => panic!("expected Http, got {other:?}"),
    }
    assert!(err.user_message().contains("refused this request"));
}

#[tokio::test]
async fn read_returns_plain_text_body_and_attachments() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMk%2Bm1%3D"))
        .respond_with(|r: &Request| {
            let prefer: Vec<String> = r
                .headers
                .get_all("prefer")
                .iter()
                .map(|v| v.to_str().unwrap().to_owned())
                .collect();
            // One joined `Prefer` header (CONTRACT.md §2): look for the preference among its values.
            assert!(
                prefer.iter().flat_map(|p| p.split(", ")).any(|p| p == "outlook.body-content-type=\"text\""),
                "{prefer:?}"
            );
            for f in ["Body", "CcRecipients", "SentDateTime", "Importance"] {
                assert!(select_of(r).contains(f), "$select lacks {f}");
            }
            let mut m = message(1, "2026-05-04T09:12:33Z");
            m["Id"] = "AAMk+m1=".into();
            m["CcRecipients"] = json!([{"EmailAddress": {"Name": "Dan", "Address": "dan@contoso.com"}}]);
            m["BccRecipients"] = json!([]);
            m["ReplyTo"] = json!([]);
            m["SentDateTime"] = "2026-05-04T09:12:30Z".into();
            m["Importance"] = "High".into();
            m["Categories"] = json!(["Finance"]);
            // Outlook ignoring the text preference: the body comes back as HTML.
            m["Body"] = json!({
                "ContentType": "HTML",
                "Content": "<html><head><style>p{}</style></head><body><p>Hi&nbsp;team,</p><p>See <a href=\"https://contoso.sharepoint.com/q3\">the deck</a>.</p></body></html>"
            });
            ResponseTemplate::new(200).set_body_json(m)
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMk%2Bm1%3D/attachments"))
        .and(query_param("$select", "Name,Size,ContentType,IsInline"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [
                {"@odata.type": "#Microsoft.OutlookServices.FileAttachment", "Id": "AAMkatt1", "Name": "Q3.xlsx", "Size": 48213, "ContentType": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "IsInline": false},
                {"@odata.type": "#Microsoft.OutlookServices.ItemAttachment", "Id": "AAMkatt2", "Name": "Fwd: numbers", "Size": 9120, "ContentType": null, "IsInline": false},
                {"@odata.type": "#Microsoft.OutlookServices.FileAttachment", "Id": "AAMkatt3", "Name": "image001.png", "Size": 2048, "ContentType": "image/png", "IsInline": true}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_read(
        &c,
        MailReadArgs {
            id: "AAMk+m1=".into(),
        },
    )
    .await
    .expect("read");
    assert_eq!(out["id"], "AAMk+m1=");
    assert_eq!(
        out["body"],
        "Hi team,\n\nSee the deck <https://contoso.sharepoint.com/q3>."
    );
    assert!(out.get("preview").is_none());
    assert_eq!(out["cc"], json!(["Dan <dan@contoso.com>"]));
    assert!(out.get("bcc").is_none());
    assert_eq!(out["importance"], "high");
    assert_eq!(out["categories"], json!(["Finance"]));
    assert!(out["sent"].is_string());
    let atts = out["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 3);
    assert_eq!(
        atts[0],
        json!({"id": "AAMkatt1", "name": "Q3.xlsx", "size": 48213, "content_type": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"})
    );
    assert_eq!(atts[1]["kind"], "email");
    assert_eq!(atts[2]["inline"], true);
}

#[tokio::test]
async fn read_404_says_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/gone"))
        .respond_with(graph_error(
            404,
            "ErrorItemNotFound",
            "The specified object was not found in the store.",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let err = mail::mail_read(&c, MailReadArgs { id: "gone".into() })
        .await
        .expect_err("404");
    assert_eq!(err.status(), Some(404));
    assert!(
        err.user_message().starts_with("Not found in Microsoft 365"),
        "{}",
        err.user_message()
    );
}

#[tokio::test]
async fn thread_is_oldest_first_with_unique_bodies_and_capped() {
    let server = MockServer::start().await;
    let next = format!("{}/outlook/me/messages?page=2", server.uri());
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages"))
        .respond_with(move |r: &Request| {
            let page2 = r.url.query_pairs().any(|(k, _)| k == "page");
            if !page2 {
                let filter = r
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "$filter")
                    .map(|(_, v)| v.into_owned());
                assert_eq!(filter.as_deref(), Some("ConversationId eq 'AAQk''conv'"));
                assert!(select_of(r).contains("UniqueBody"));
            }
            let base = if page2 { 60 } else { 0 };
            // Newest first in the page, as Outlook tends to answer: the tool reorders.
            let value: Vec<Value> = (0..60)
                .rev()
                .map(|i| {
                    let n = base + i;
                    let mut m = message(n + 10, &format!("2026-05-01T{:02}:{:02}:00Z", n / 60, n % 60));
                    m["UniqueBody"] = json!({"ContentType": "Text", "Content": format!("reply {n}\r\n\r\n\r\n-- sig")});
                    m
                })
                .collect();
            let mut body = json!({"value": value});
            if !page2 {
                body["@odata.nextLink"] = next.clone().into();
            }
            ResponseTemplate::new(200).set_body_json(body)
        })
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_thread(
        &c,
        MailThreadArgs {
            conversation_id: "AAQk'conv".into(),
        },
    )
    .await
    .expect("thread");
    assert_eq!(out["count"], MAX_THREAD);
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].is_string());
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["body"], "reply 0\n\n-- sig");
    assert!(msgs[0].get("conversation_id").is_none());
    assert!(msgs[0].get("preview").is_none());
    let times: Vec<&str> = msgs
        .iter()
        .map(|m| m["received"].as_str().unwrap())
        .collect();
    let mut sorted = times.clone();
    sorted.sort_by_key(|t| chrono::DateTime::parse_from_rfc3339(t).unwrap());
    assert_eq!(times, sorted);
    assert_eq!(out["subject"], "Q3 budget #10");
}

#[tokio::test]
async fn folders_walk_the_tree_with_paths_and_counts() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders"))
        .and(query_param("$select", "DisplayName,ParentFolderId,ChildFolderCount,UnreadItemCount,TotalItemCount"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "@odata.context": "https://outlook.office.com/api/v2.0/$metadata#Me/MailFolders",
            "value": [
                {"Id": "inbox1", "DisplayName": "Inbox", "ParentFolderId": "root", "ChildFolderCount": 1, "UnreadItemCount": 4, "TotalItemCount": 120},
                {"Id": "drafts1", "DisplayName": "Drafts", "ParentFolderId": "root", "ChildFolderCount": 0, "UnreadItemCount": 0, "TotalItemCount": 2}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders/inbox1/childfolders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [{"Id": "proj1", "DisplayName": "Projects", "ParentFolderId": "inbox1", "ChildFolderCount": 1, "UnreadItemCount": 1, "TotalItemCount": 7}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/MailFolders/proj1/childfolders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "value": [{"Id": "apollo1", "DisplayName": "Apollo", "ParentFolderId": "proj1", "ChildFolderCount": 0, "UnreadItemCount": 0, "TotalItemCount": 3}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_folders(&c).await.expect("folders");
    assert_eq!(out["count"], 4);
    assert_eq!(out["truncated"], false);
    assert_eq!(
        out["folders"][0],
        json!({"id": "inbox1", "name": "Inbox", "unread": 4, "total": 120})
    );
    assert_eq!(out["folders"][3]["path"], "Inbox/Projects/Apollo");
}

fn attachment_meta(kind: &str, size: u64) -> Mock {
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1/attachments/AAMkatt%2F1"))
        .and(query_param("$select", "Name,Size,ContentType,IsInline"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "@odata.type": format!("#Microsoft.OutlookServices.{kind}"),
            "Id": "AAMkatt/1",
            "Name": "Q3 report.pdf",
            "Size": size,
            "ContentType": "application/pdf",
            "IsInline": false
        })))
        .expect(1)
}

fn att_args() -> MailAttachmentArgs {
    MailAttachmentArgs {
        message_id: "AAMkm1".into(),
        attachment_id: "AAMkatt/1".into(),
    }
}

#[tokio::test]
async fn attachment_is_saved_under_the_given_dir() {
    let server = MockServer::start().await;
    attachment_meta("FileAttachment", 11).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1/attachments/AAMkatt%2F1"))
        .and(query_param_is_missing("$select"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "@odata.type": "#Microsoft.OutlookServices.FileAttachment",
            "Id": "AAMkatt/1",
            "Name": "Q3 report.pdf",
            "Size": 11,
            "ContentType": "application/pdf",
            "IsInline": false,
            "ContentBytes": base64::engine::general_purpose::STANDARD.encode(b"hello world")
        })))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_attachment(&c, att_args(), dir.path())
        .await
        .expect("saved");
    let p = std::path::PathBuf::from(out["path"].as_str().unwrap());
    assert!(p.starts_with(dir.path()));
    assert_eq!(p.file_name().unwrap(), "Q3 report.pdf");
    assert_eq!(std::fs::read(&p).unwrap(), b"hello world");
    assert_eq!(out["size"], 11);
    assert_eq!(out["content_type"], "application/pdf");
}

#[tokio::test]
async fn oversized_attachment_is_refused_before_download() {
    let server = MockServer::start().await;
    attachment_meta("FileAttachment", 30 * 1024 * 1024)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1/attachments/AAMkatt%2F1"))
        .and(query_param_is_missing("$select"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let err = mail::mail_attachment(&c, att_args(), dir.path())
        .await
        .expect_err("too big");
    assert!(
        err.user_message().contains("25 MB"),
        "{}",
        err.user_message()
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn attached_email_is_saved_as_eml() {
    let server = MockServer::start().await;
    attachment_meta("ItemAttachment", 300).mount(&server).await;
    Mock::given(method("GET"))
        .and(path(
            "/outlook/me/messages/AAMkm1/attachments/AAMkatt%2F1/$value",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "message/rfc822")
                .set_body_bytes(b"Subject: numbers\r\n\r\nbody".to_vec()),
        )
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let out = mail::mail_attachment(&c, att_args(), dir.path())
        .await
        .expect("saved");
    assert_eq!(out["kind"], "email");
    assert!(out["path"].as_str().unwrap().ends_with("Q3 report.pdf.eml"));
    assert_eq!(out["content_type"], "message/rfc822");
}

#[tokio::test]
async fn attachment_404_says_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/messages/AAMkm1/attachments/AAMkatt%2F1"))
        .respond_with(graph_error(
            404,
            "ErrorItemNotFound",
            "The specified object was not found in the store.",
        ))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let err = mail::mail_attachment(&c, att_args(), dir.path())
        .await
        .expect_err("404");
    assert_eq!(err.status(), Some(404));
}
