//! The files family against a wiremock Microsoft Graph, with response shapes from the Graph docs
//! (search/query driveItem hits, drive: recent / sharedWithMe with `remoteItem`, driveItem with
//! `@microsoft.graph.downloadUrl`).

use crate::common;

use std::sync::Arc;

use common::{Tokens, client};
use m365::tools::files::{
    self, FileRefArgs, FilesListArgs, FilesSearchArgs, MAX_DOWNLOAD_BYTES, SearchScope,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn drive_item(i: usize, name: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.driveItem",
        "id": format!("01ITEM{i}"),
        "name": name,
        "size": 48211 + i,
        "webUrl": format!("https://contoso.sharepoint.com/sites/Finance/Shared%20Documents/Q3/{}", name.replace(' ', "%20")),
        "createdDateTime": "2026-03-02T09:14:00Z",
        "lastModifiedDateTime": "2026-05-03T17:20:11Z",
        "createdBy": {"user": {"displayName": "Ada Lovelace", "email": "ada@contoso.com"}},
        "lastModifiedBy": {"user": {"displayName": "Grace Hopper", "email": "grace@contoso.com"}},
        "parentReference": {
            "siteId": "contoso.sharepoint.com,5a58bb09-1fba-41c1-8125-69da264370a0,9f2ec1da-0be4-4a74-9254-973f0add78fd",
            "driveId": "b!abc",
            "id": "01PARENT",
        },
    })
}

fn search_response(hits: Vec<Value>, more: bool, total: u64) -> Value {
    json!({
        "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#Collection(microsoft.graph.searchResponse)",
        "value": [{
            "searchTerms": ["budget"],
            "hitsContainers": [{
                "hits": hits.into_iter().enumerate().map(|(n, r)| json!({
                    "hitId": r["id"].clone(),
                    "rank": n + 1,
                    "summary": "the <c0>budget</c0> for Q3 <ddd/>",
                    "resource": r,
                })).collect::<Vec<_>>(),
                "total": total,
                "moreResultsAvailable": more,
            }],
        }],
    })
}

fn search_request(r: &Request) -> Value {
    let body: Value = serde_json::from_slice(&r.body).expect("json body");
    body["requests"][0].clone()
}

#[tokio::test]
async fn search_sends_the_companion_query_and_shapes_hits() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .respond_with(|r: &Request| {
            let q = search_request(r);
            assert_eq!(q["entityTypes"], json!(["driveItem"]));
            assert_eq!(
                q["query"]["queryString"],
                "isDocument=true AND (FileName:Q3* AND FileName:budget*) AND (filetype:pdf OR filetype:docx)"
            );
            assert_eq!(q["from"], 0);
            assert_eq!(q["size"], 25);
            assert_eq!(q["sortProperties"][0]["name"], "LastModifiedTime");
            assert_eq!(q["sortProperties"][0]["isDescending"], true);
            let fields = q["fields"].as_array().unwrap();
            for f in ["id", "name", "webUrl", "parentReference", "lastModifiedDateTime"] {
                assert!(fields.contains(&json!(f)), "fields lack {f}");
            }
            ResponseTemplate::new(200).set_body_json(search_response(
                vec![drive_item(1, "Q3 budget.pdf"), drive_item(2, "Q3 budget notes.docx")],
                false,
                2,
            ))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::files_search(
        &c,
        FilesSearchArgs {
            query: "Q3 budget".into(),
            kinds: Some(vec!["pdf".into(), ".DOCX".into()]),
            scope: Some(SearchScope::Filename),
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 2);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["order"], "newest first");
    assert!(out.get("hint").is_none() && out.get("next_from").is_none());
    let f = &out["files"][0];
    assert_eq!(f["name"], "Q3 budget.pdf");
    assert_eq!(f["drive_id"], "b!abc");
    assert_eq!(f["item_id"], "01ITEM1");
    assert_eq!(f["kind"], "pdf");
    assert_eq!(f["size"], 48212);
    assert_eq!(
        f["location"],
        "contoso.sharepoint.com/sites/Finance/Shared Documents/Q3"
    );
    assert_eq!(f["created_by"], "Ada Lovelace <ada@contoso.com>");
    assert_eq!(f["modified_by"], "Grace Hopper <grace@contoso.com>");
    assert_eq!(f["snippet"], "the budget for Q3 …");
    let modified = chrono::DateTime::parse_from_rfc3339(f["modified"].as_str().unwrap()).unwrap();
    assert_eq!(modified.timestamp(), 1_777_828_811);
}

#[tokio::test]
async fn search_truncation_offers_the_next_page() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .respond_with(|r: &Request| {
            let q = search_request(r);
            assert_eq!(
                q["query"]["queryString"],
                "isDocument=true AND (author:\"Ada\" budget)"
            );
            assert_eq!(q["from"], 10);
            assert_eq!(q["size"], 2);
            assert!(
                q.get("sortProperties").is_none(),
                "content search ranks by relevance"
            );
            ResponseTemplate::new(200).set_body_json(search_response(
                vec![drive_item(1, "a.xlsx"), drive_item(2, "b.xlsx")],
                true,
                340,
            ))
        })
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::files_search(
        &c,
        FilesSearchArgs {
            query: "author:\"Ada\" budget".into(),
            limit: Some(2),
            from: Some(10),
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(out["truncated"], true);
    assert_eq!(out["next_from"], 12);
    assert_eq!(out["total"], 340);
    assert!(out["hint"].as_str().unwrap().contains("from: 12"));
}

#[tokio::test]
async fn search_refused_by_the_tenant_says_so() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .respond_with(ResponseTemplate::new(403).insert_header("request-id", "rid-403").set_body_json(json!({
            "error": {"code": "Forbidden", "message": "Access to search is denied for this user.",
                      "innerError": {"request-id": "rid-403", "date": "2026-12-17T10:00:00"}}
        })))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let err = files::files_search(
        &c,
        FilesSearchArgs {
            query: "x".into(),
            ..Default::default()
        },
    )
    .await
    .expect_err("403");
    assert_eq!(err.status(), Some(403));
    let msg = err.user_message();
    assert!(
        msg.contains("refused this request")
            && msg.contains("Forbidden")
            && msg.contains("file search is not permitted"),
        "{msg}"
    );
}

#[tokio::test]
async fn bad_search_arguments_send_nothing() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    for args in [
        FilesSearchArgs {
            query: "x".into(),
            kinds: Some(vec!["spaces are bad".into()]),
            ..Default::default()
        },
        FilesSearchArgs {
            query: "!!".into(),
            scope: Some(SearchScope::Filename),
            ..Default::default()
        },
        FilesSearchArgs {
            query: "x".into(),
            from: Some(20_000),
            ..Default::default()
        },
    ] {
        assert!(files::files_search(&c, args).await.is_err());
    }
}

#[tokio::test]
async fn recent_reads_the_drive_list_across_pages_and_caps_it() {
    let server = MockServer::start().await;
    let next = format!("{}/graph/me/drive/recent?$skiptoken=p2", server.uri());
    Mock::given(method("GET"))
        .and(path("/graph/me/drive/recent"))
        .respond_with(move |r: &Request| {
            if r.url.query().is_some_and(|q| q.contains("skiptoken")) {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "value": [drive_item(3, "c.docx"), drive_item(4, "d.docx")],
                }));
            }
            ResponseTemplate::new(200).set_body_json(json!({
                "value": [
                    {
                        "id": "1312abc!1231",
                        "remoteItem": {
                            "id": "1991210caf!192",
                            "name": "March Proposal.docx",
                            "file": {"mimeType": "application/vnd.openxmlformats-officedocument.wordprocessingml.document"},
                            "size": 19121,
                            "webUrl": "https://contoso-my.sharepoint.com/personal/grace_contoso_com/Documents/March%20Proposal.docx",
                            "parentReference": {"driveId": "1991210caf", "id": "1991210caf!104"},
                        },
                        "fileSystemInfo": {"lastAccessedDateTime": "2026-12-15T19:13:00Z"},
                    },
                    drive_item(2, "b.xlsx"),
                ],
                "@odata.nextLink": next,
            }))
        })
        .expect(2)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::files_recent(&c, FilesListArgs { limit: Some(3) })
        .await
        .expect("recent");
    assert_eq!(out["source"], "recent");
    assert_eq!(out["count"], 3);
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].is_string());
    let remote = &out["files"][0];
    assert_eq!(remote["name"], "March Proposal.docx");
    assert_eq!(remote["drive_id"], "1991210caf");
    assert_eq!(remote["item_id"], "1991210caf!192");
    assert_eq!(remote["size"], 19121);
    assert_eq!(
        remote["location"],
        "contoso-my.sharepoint.com/personal/grace_contoso_com/Documents"
    );
    assert!(remote["last_opened"].is_string());
}

async fn mount_me(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/graph/me"))
        .and(query_param("$select", "id,userPrincipalName,mail"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "48d31887-5fad-4d73-a9f5-3c356e68a038",
            "userPrincipalName": "Ada@contoso.onmicrosoft.com",
            "mail": "ada@contoso.com",
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn recent_falls_back_to_search_once_microsoft_retired_it() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/drive/recent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .expect(1)
        .mount(&server)
        .await;
    mount_me(&server).await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .respond_with(|r: &Request| {
            let q = search_request(r);
            let qs = q["query"]["queryString"].as_str().unwrap();
            assert!(
                qs.starts_with("isDocument=true AND (AuthorOWSUSER:("),
                "{qs}"
            );
            assert!(
                qs.contains("\"i:0#.f|membership|ada@contoso.onmicrosoft.com\""),
                "{qs}"
            );
            assert!(qs.contains("\"i:0#.f|membership|ada@contoso.com\""), "{qs}");
            assert!(
                qs.contains("ModifierAADIDs:\"48d31887-5fad-4d73-a9f5-3c356e68a038\""),
                "{qs}"
            );
            assert_eq!(q["size"], 50);
            assert_eq!(q["sortProperties"][0]["name"], "LastModifiedTime");
            ResponseTemplate::new(200).set_body_json(search_response(
                vec![drive_item(1, "mine.docx")],
                false,
                1,
            ))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::files_recent(&c, FilesListArgs::default())
        .await
        .expect("recent");
    assert_eq!(out["source"], "search");
    assert_eq!(out["count"], 1);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["files"][0]["name"], "mine.docx");
    assert!(out["note"].as_str().unwrap().contains("created or edited"));
}

#[tokio::test]
async fn shared_with_me_lists_who_shared_what() {
    let server = MockServer::start().await;
    let shared = json!({
        "id": "1312abc",
        "name": "Contoso Project",
        "remoteItem": {
            "id": "1991210caf!104",
            "name": "Contoso Project",
            "folder": {"childCount": 4},
            "size": 9876,
            "webUrl": "https://contoso-my.sharepoint.com/personal/grace_contoso_com/Documents/Contoso%20Project",
            "parentReference": {"driveId": "1991210caf", "driveType": "business"},
            "shared": {
                "sharedBy": {"user": {"displayName": "Grace Hopper", "email": "grace@contoso.com"}},
                "sharedDateTime": "2026-11-02T08:00:00Z",
            },
        },
    });
    // Paging can repeat an item; it is listed once.
    Mock::given(method("GET"))
        .and(path("/graph/me/drive/sharedWithMe"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"value": [shared.clone(), shared]})),
        )
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::files_shared_with_me(&c, FilesListArgs::default())
        .await
        .expect("shared");
    assert_eq!(out["source"], "shared_with_me");
    assert_eq!(out["count"], 1);
    let f = &out["files"][0];
    assert_eq!(f["kind"], "folder");
    assert_eq!(f["child_count"], 4);
    assert_eq!(f["item_id"], "1991210caf!104");
    assert_eq!(f["shared_by"], "Grace Hopper <grace@contoso.com>");
    assert!(f["shared_at"].is_string());
}

#[tokio::test]
async fn shared_with_me_falls_back_to_search_when_the_list_fails() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/drive/sharedWithMe"))
        .respond_with(ResponseTemplate::new(410).set_body_json(json!({
            "error": {"code": "resourceGone", "message": "This API is no longer supported."}
        })))
        .mount(&server)
        .await;
    mount_me(&server).await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .respond_with(|r: &Request| {
            let qs = search_request(r)["query"]["queryString"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(
                qs.contains("SharedWithUsersOWSUSER:\"ada@contoso.com\""),
                "{qs}"
            );
            assert!(qs.contains("AND NOT (AuthorOWSUSER:("), "{qs}");
            ResponseTemplate::new(200).set_body_json(search_response(
                vec![drive_item(7, "plan.pptx")],
                true,
                80,
            ))
        })
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::files_shared_with_me(&c, FilesListArgs { limit: Some(1) })
        .await
        .expect("shared");
    assert_eq!(out["source"], "search");
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].is_string());
    assert_eq!(out["files"][0]["kind"], "pptx");
}

#[tokio::test]
async fn shared_with_me_propagates_a_missing_sign_in() {
    let server = MockServer::start().await;
    let c = client(&server, Arc::new(common::NoHost));
    let err = files::files_shared_with_me(&c, FilesListArgs::default())
        .await
        .expect_err("no host");
    assert!(err.user_message().contains("Open the theuth desktop app"));
}

fn r#ref(d: &str, i: &str) -> FileRefArgs {
    FileRefArgs {
        drive_id: d.into(),
        item_id: i.into(),
    }
}

#[tokio::test]
async fn file_info_shows_a_file_and_lists_a_folder() {
    let server = MockServer::start().await;
    let mut file = drive_item(1, "Q3 budget.xlsx");
    file["file"] =
        json!({"mimeType": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"});
    file["parentReference"]["path"] = json!("/drives/b!abc/root:/Q3%20Reports");
    file["shared"] = json!({"scope": "organization"});
    Mock::given(method("GET"))
        .and(path("/graph/drives/b%21abc/items/01ITEM1"))
        .respond_with(move |r: &Request| {
            let sel = r
                .url
                .query_pairs()
                .find(|(k, _)| k == "$select")
                .unwrap()
                .1
                .into_owned();
            assert!(
                sel.contains("parentReference") && sel.contains("folder"),
                "{sel}"
            );
            ResponseTemplate::new(200).set_body_json(file.clone())
        })
        .mount(&server)
        .await;
    let mut folder = drive_item(9, "Q3 Reports");
    folder["folder"] = json!({"childCount": 3});
    Mock::given(method("GET"))
        .and(path("/graph/drives/b%21abc/items/01ITEM9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(folder))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/b%21abc/items/01ITEM9/children"))
        .and(query_param("$top", "200"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            drive_item(10, "a.pdf"), drive_item(11, "b.pdf"), drive_item(12, "c.pdf"),
        ]})))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));

    let f = files::file_info(&c, r#ref("b!abc", "01ITEM1"))
        .await
        .expect("info");
    assert_eq!(f["name"], "Q3 budget.xlsx");
    assert_eq!(f["kind"], "xlsx");
    assert_eq!(
        f["mime_type"],
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
    );
    assert_eq!(f["folder_path"], "/Q3 Reports");
    assert_eq!(f["shared_scope"], "organization");
    assert_eq!(f["downloadable"], true);
    assert!(
        f["web_url"]
            .as_str()
            .unwrap()
            .starts_with("https://contoso.sharepoint.com/")
    );
    assert!(f.get("children").is_none());

    let d = files::file_info(&c, r#ref("b!abc", "01ITEM9"))
        .await
        .expect("folder");
    assert_eq!(d["kind"], "folder");
    assert_eq!(d["downloadable"], false);
    assert_eq!(d["children"]["count"], 3);
    assert_eq!(d["children"]["truncated"], false);
    assert_eq!(d["children"]["items"][2]["item_id"], "01ITEM12");
}

#[tokio::test]
async fn file_info_of_a_missing_item_is_a_404() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/b%21abc/items/gone"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "itemNotFound", "message": "The resource could not be found."}
        })))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let err = files::file_info(&c, r#ref("b!abc", "gone"))
        .await
        .expect_err("404");
    assert_eq!(err.status(), Some(404));
    assert!(err.user_message().starts_with("Not found in Microsoft 365"));
    assert!(files::file_info(&c, r#ref(" ", "x")).await.is_err());
}

#[tokio::test]
async fn download_uses_the_preauthenticated_url_without_a_token() {
    let server = MockServer::start().await;
    let mut meta = drive_item(1, "Q3 budget.xlsx");
    meta["@microsoft.graph.downloadUrl"] = json!(format!(
        "{}/dl/Q3.xlsx?tempauth=v1.secret-capability",
        server.uri()
    ));
    meta["file"] =
        json!({"mimeType": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"});
    Mock::given(method("GET"))
        .and(path("/graph/drives/b%21abc/items/01ITEM1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(meta))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/Q3.xlsx"))
        .respond_with(|r: &Request| {
            assert!(
                !r.headers.contains_key("authorization"),
                "token sent to the download URL"
            );
            ResponseTemplate::new(200).set_body_bytes(b"PK\x03\x04 spreadsheet bytes".to_vec())
        })
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::file_download(&c, r#ref("b!abc", "01ITEM1"), dir.path())
        .await
        .expect("download");
    let p = std::path::PathBuf::from(out["path"].as_str().unwrap());
    assert!(p.starts_with(dir.path()));
    assert!(
        p.file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-Q3 budget.xlsx")
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"PK\x03\x04 spreadsheet bytes");
    assert_eq!(out["bytes"], 22);
    assert_eq!(out["drive_id"], "b!abc");
    assert!(
        !out.to_string().contains("tempauth"),
        "capability URL leaked: {out}"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "no .part left"
    );
}

#[tokio::test]
async fn download_without_a_url_reads_content() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/d1/items/i1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(drive_item(1, "notes.txt")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/d1/items/i1/content"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"hello".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let out = files::file_download(&c, r#ref("d1", "i1"), dir.path())
        .await
        .expect("download");
    assert_eq!(
        std::fs::read(out["path"].as_str().unwrap()).unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn content_redirect_to_the_file_host_drops_the_token() {
    let graph = MockServer::start().await;
    let file_host = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/d1/items/i1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(drive_item(1, "notes.txt")))
        .mount(&graph)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/d1/items/i1/content"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/file/notes.txt", file_host.uri())),
        )
        .mount(&graph)
        .await;
    Mock::given(method("GET"))
        .and(path("/file/notes.txt"))
        .respond_with(|r: &Request| {
            assert!(
                !r.headers.contains_key("authorization"),
                "token followed the redirect to another host"
            );
            ResponseTemplate::new(200).set_body_bytes(b"redirected".to_vec())
        })
        .expect(1)
        .mount(&file_host)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&graph, Arc::new(Tokens::default()));
    let out = files::file_download(&c, r#ref("d1", "i1"), dir.path())
        .await
        .expect("download");
    assert_eq!(
        std::fs::read(out["path"].as_str().unwrap()).unwrap(),
        b"redirected"
    );
}

#[tokio::test]
async fn download_refuses_folders_and_files_over_the_cap() {
    let server = MockServer::start().await;
    let mut big = drive_item(1, "video.mp4");
    big["size"] = json!(MAX_DOWNLOAD_BYTES + 1);
    Mock::given(method("GET"))
        .and(path("/graph/drives/d/items/big"))
        .respond_with(ResponseTemplate::new(200).set_body_json(big))
        .mount(&server)
        .await;
    let mut folder = drive_item(2, "Reports");
    folder["folder"] = json!({"childCount": 2});
    Mock::given(method("GET"))
        .and(path("/graph/drives/d/items/folder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(folder))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/d/items/big/content"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let e = files::file_download(&c, r#ref("d", "big"), dir.path())
        .await
        .expect_err("too big");
    let msg = e.user_message();
    assert!(
        msg.contains("100.0 MB") && msg.contains("https://contoso.sharepoint.com/"),
        "{msg}"
    );
    let e = files::file_download(&c, r#ref("d", "folder"), dir.path())
        .await
        .expect_err("folder");
    assert!(e.user_message().contains("m365_file_info"));
}

#[tokio::test]
async fn download_stops_at_the_cap_when_the_size_lied() {
    let server = MockServer::start().await;
    let mut meta = drive_item(1, "a.bin");
    meta["size"] = json!(5);
    meta["@microsoft.graph.downloadUrl"] = json!(format!("{}/dl/a", server.uri()));
    Mock::given(method("GET"))
        .and(path("/graph/drives/d/items/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(meta))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/a"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7u8; 4096]))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let e = files::file_download_capped(&c, r#ref("d", "a"), dir.path(), 1024)
        .await
        .expect_err("over cap");
    assert!(
        e.user_message().contains("larger than 1.0 KB"),
        "{}",
        e.user_message()
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "partial file removed"
    );
}

#[tokio::test]
async fn download_of_a_forbidden_item_is_a_403() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/drives/d/items/secret"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "accessDenied", "message": "Access denied"}
        })))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let c = client(&server, Arc::new(Tokens::default()));
    let e = files::file_download(&c, r#ref("d", "secret"), dir.path())
        .await
        .expect_err("403");
    assert_eq!(e.status(), Some(403));
    assert!(e.user_message().contains("accessDenied"));
}

#[tokio::test]
async fn prune_removes_only_old_downloads() {
    let root = tempfile::tempdir().unwrap();
    let s = root.path().join("session-1");
    std::fs::create_dir_all(&s).unwrap();
    let old = s.join("old.pdf");
    let new = s.join("new.pdf");
    std::fs::write(&old, b"x").unwrap();
    std::fs::write(&new, b"y").unwrap();
    let f = std::fs::File::options().write(true).open(&old).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400))
        .unwrap();
    drop(f);
    files::prune_downloads(root.path()).await;
    assert!(!old.exists());
    assert!(new.exists());
}

#[test]
fn the_family_registers_five_read_only_tools() {
    let specs: Vec<_> = files::tools().iter().map(|t| t.spec()).collect();
    assert!(specs.iter().all(|s| s.risk == tools::Risk::ReadOnly));
    let names: Vec<String> = specs.into_iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        [
            "m365_files_search",
            "m365_files_recent",
            "m365_file_info",
            "m365_file_download",
            "m365_files_shared_with_me"
        ]
    );
}
