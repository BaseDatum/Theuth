//! The people family against a wiremock Microsoft Graph, Teams presence and Outlook search, with
//! response shapes from the Microsoft Graph docs (user, person, presence, directReports).

use crate::common;

use std::sync::Arc;

use common::{NoHost, Tokens, client};
use m365::tools::people::{
    self, MAX_MANAGER_LEVELS, MAX_REPORTS, OrgArgs, PeopleSearchArgs, PersonArgs,
};
use m365::{GraphClient, GraphError, Resource, TokenError, TokenSource};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const ADELE: &str = "6e7b768e-07e2-4810-8459-485f84f8f204";
const MEGAN: &str = "48d31887-5fad-4d73-a9f5-3c356e68a038";
const ALEX: &str = "87d349ed-44d7-43e1-9a83-5f2406dee5bd";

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

fn people_client(server: &MockServer, tokens: Arc<dyn TokenSource>) -> GraphClient {
    client(server, tokens).with_presence_base(&format!("{}/presence", server.uri()))
}

fn graph_error(status: u16, code: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("request-id", "0d1f2a3b-0000-4000-8000-000000000001")
        .set_body_json(json!({"error": {"code": code, "message": message,
            "innerError": {"date": "2026-12-17T09:00:00", "request-id": "0d1f2a3b-0000-4000-8000-000000000001"}}}))
}

fn denied() -> ResponseTemplate {
    graph_error(
        403,
        "ErrorAccessDenied",
        "Access is denied. Check credentials and try again.",
    )
}

fn not_found(what: &str) -> ResponseTemplate {
    graph_error(
        404,
        "Request_ResourceNotFound",
        &format!(
            "Resource '{what}' does not exist or one of its queried reference-property objects are not present."
        ),
    )
}

/// Every token but presence; presence is "not captured".
struct NoPresence(Tokens);

#[async_trait::async_trait]
impl TokenSource for NoPresence {
    async fn token(&self, r: Resource) -> Result<String, TokenError> {
        if r == Resource::Presence {
            return Err(TokenError::Unavailable(Resource::Presence));
        }
        self.0.token(r).await
    }

    fn invalidate(&self, r: Resource) {
        self.0.invalidate(r);
    }
}

#[tokio::test]
async fn me_reads_the_profile_with_the_companion_select() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me"))
        .and(query_param(
            "$select",
            "id,displayName,mail,userPrincipalName,jobTitle,department,officeLocation,companyName,businessPhones,mobilePhone",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#users/$entity",
            "id": ADELE,
            "displayName": "Adele Vance",
            "mail": "AdeleV@contoso.com",
            "userPrincipalName": "AdeleV@contoso.com",
            "jobTitle": "Retail Manager",
            "department": "Retail",
            "officeLocation": "18/2111",
            "companyName": "Contoso",
            "businessPhones": ["+1 425 555 0109"],
            "mobilePhone": "+1 425 555 0110",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::me(&c).await.expect("me");
    assert_eq!(
        out,
        json!({
            "id": ADELE,
            "name": "Adele Vance",
            "email": "AdeleV@contoso.com",
            "title": "Retail Manager",
            "department": "Retail",
            "office": "18/2111",
            "company": "Contoso",
            "phones": [
                {"number": "+1 425 555 0109", "type": "business"},
                {"number": "+1 425 555 0110", "type": "mobile"}
            ],
        })
    );
}

#[tokio::test]
async fn search_merges_relevant_people_directory_and_department_without_duplicates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/people"))
        .and(query_param("$search", "\"ret\""))
        .and(query_param("$top", "25"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            {
                "id": ADELE,
                "displayName": "Adele Vance",
                "scoredEmailAddresses": [{"address": "AdeleV@contoso.com", "relevanceScore": 8.0, "selectionLikelihood": "notSpecified"}],
                "userPrincipalName": "AdeleV@contoso.com",
                "jobTitle": "Retail Manager",
                "department": "Retail",
                "officeLocation": "18/2111",
                "companyName": "Contoso",
                "phones": [{"type": "business", "number": "+1 425 555 0109"}],
                "personType": {"class": "Person", "subclass": "OrganizationUser"}
            },
            {
                "id": "e3d0513b-449e-4198-ba6f-bd97ae7cae85",
                "displayName": "Rebecca Retailer",
                "scoredEmailAddresses": [{"address": "rebecca@fabrikam.com", "relevanceScore": 3.0}],
                "phones": [],
                "personType": {"class": "Person", "subclass": "PersonalContact"}
            }
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .and(query_param("$search", "\"displayName:ret\" OR \"mail:ret\""))
        .and(header("consistencylevel", "eventual"))
        .respond_with(move |r: &Request| {
            // Graph reads a literal `+` in a query as a space: everything is percent-encoded.
            let raw = r.url.query().unwrap();
            assert!(!raw.contains('+'), "{raw}");
            assert!(raw.contains("%22displayName%3Aret%22%20OR%20%22mail%3Aret%22"), "{raw}");
            let next = format!("{}?$skiptoken=X", r.url.as_str().split('?').next().unwrap());
            ResponseTemplate::new(200).set_body_json(json!({
                "@odata.nextLink": next,
                "value": [graph_user(ADELE, "Adele Vance", "AdeleV@contoso.com"), graph_user(MEGAN, "Megan Retford", "MeganB@contoso.com")]
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .and(query_param("$filter", "startsWith(department,'ret')"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            graph_user(MEGAN, "Megan Retford", "MeganB@contoso.com"),
            graph_user(ALEX, "Alex Wilber", "AlexW@contoso.com"),
        ]})))
        .expect(1)
        .mount(&server)
        .await;

    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::people_search(
        &c,
        PeopleSearchArgs {
            query: "ret".into(),
            limit: None,
        },
    )
    .await
    .expect("search");
    let names: Vec<&str> = out["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "Adele Vance",
            "Rebecca Retailer",
            "Megan Retford",
            "Alex Wilber"
        ]
    );
    assert_eq!(out["count"], 4);
    assert_eq!(out["people"][1]["kind"], "PersonalContact");
    assert!(out["people"][0].get("kind").is_none());
    assert_eq!(out["people"][0]["phones"][0]["type"], "business");
    // The directory had a next page: more people match than were read.
    assert_eq!(out["truncated"], true);
    assert!(out["hint"].as_str().unwrap().contains("fuller name"));
    assert!(out.get("unavailable").is_none());
}

#[tokio::test]
async fn search_caps_at_the_limit() {
    let server = MockServer::start().await;
    let many: Vec<Value> = (0..10)
        .map(|i| {
            graph_user(
                &format!("00000000-0000-0000-0000-{i:012}"),
                &format!("Person {i}"),
                &format!("p{i}@contoso.com"),
            )
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/graph/me/people"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .and(query_param("$top", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": many})))
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::people_search(
        &c,
        PeopleSearchArgs {
            query: "person".into(),
            limit: Some(3),
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 3);
    assert_eq!(out["truncated"], true);
}

#[tokio::test]
async fn search_survives_a_403_on_one_source() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/people"))
        .respond_with(denied())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            graph_user(MEGAN, "Megan Bowen", "MeganB@contoso.com")
        ]})))
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::people_search(
        &c,
        PeopleSearchArgs {
            query: "megan".into(),
            limit: None,
        },
    )
    .await
    .expect("search");
    assert_eq!(out["count"], 1);
    assert_eq!(out["truncated"], false);
    assert_eq!(out["people"][0]["email"], "MeganB@contoso.com");
    let why = out["unavailable"][0].as_str().unwrap();
    assert!(
        why.contains("403") && why.contains("ErrorAccessDenied"),
        "{why}"
    );
}

#[tokio::test]
async fn search_falls_back_to_outlook_suggestions_when_graph_refuses() {
    let server = MockServer::start().await;
    Mock::given(path_regex("^/graph/"))
        .respond_with(denied())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/search/api/v1/suggestions"))
        .respond_with(|r: &Request| {
            let body: Value = serde_json::from_slice(&r.body).unwrap();
            let req = &body["EntityRequests"][0];
            assert_eq!(req["EntityType"], "People");
            assert_eq!(req["Query"]["QueryString"], "ada");
            assert_eq!(req["Size"], 25);
            assert_eq!(body["Scenario"]["Name"], "owa.react.people");
            ResponseTemplate::new(200).set_body_json(json!({"Groups": [{"Type": "People", "Suggestions": [
                {
                    "Id": format!("{ADELE}@9188040d-6c67-4c5b-b112-36a304b66dad"),
                    "DisplayName": "\u{E000}Ad\u{E001}ele Vance",
                    "EmailAddresses": [{"Address": "AdeleV@contoso.com", "Name": "Adele Vance"}],
                    "JobTitle": "Retail Manager",
                    "Phones": [{"Number": "+1 425 555 0109", "Type": "Business"}],
                    "PeopleType": "Person",
                    "PeopleSubtype": "OrganizationUser"
                },
                {
                    "Id": "AAMkADg=",
                    "DisplayName": "Ada's Book Club",
                    "EmailAddresses": [{"Address": "bookclub@contoso.com"}],
                    "PeopleType": "Group",
                    "PeopleSubtype": "PersonalDistributionList"
                }
            ]}]}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::people_search(
        &c,
        PeopleSearchArgs {
            query: "ada".into(),
            limit: None,
        },
    )
    .await
    .expect("search");
    assert_eq!(out["source"], "outlook");
    assert_eq!(out["count"], 2);
    assert_eq!(out["people"][0]["name"], "Adele Vance");
    assert_eq!(out["people"][0]["id"], ADELE);
    assert_eq!(out["people"][1]["kind"], "PersonalDistributionList");
}

#[tokio::test]
async fn search_without_a_desktop_says_so() {
    let server = MockServer::start().await;
    let c = people_client(&server, Arc::new(NoHost));
    let err = people::people_search(
        &c,
        PeopleSearchArgs {
            query: "ada".into(),
            limit: None,
        },
    )
    .await
    .expect_err("no host");
    assert!(matches!(err, GraphError::Token(TokenError::NoHost)));
    assert!(err.user_message().contains("Open the theuth desktop app"));
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}

#[tokio::test]
async fn person_by_email_with_teams_presence() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/users/AdeleV%40contoso.com"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph_user(
            ADELE,
            "Adele Vance",
            "AdeleV@contoso.com",
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/presence/v1/presence/getpresence/"))
        .and(body_json(json!([{"mri": format!("8:orgid:{ADELE}")}])))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "mri": format!("8:orgid:{ADELE}"),
            "presence": {
                "sourceNetwork": "Self",
                "availability": "Away",
                "activity": "OffWork",
                "deviceType": "Desktop",
                "calendarData": {"isOutOfOffice": true, "outOfOfficeNote": {"message": "Back on Monday", "publishTime": "2026-12-16T17:00:00Z", "expiry": "2026-12-21T08:00:00Z"}}
            },
            "status": 20000
        }])))
        .expect(1)
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::person(
        &c,
        PersonArgs {
            id_or_email: "AdeleV@contoso.com".into(),
        },
    )
    .await
    .expect("person");
    assert_eq!(out["id"], ADELE);
    assert_eq!(out["title"], "Retail Manager");
    assert_eq!(out["office"], "18/2111");
    // The sign-in name only differs from the email by case: not repeated.
    assert!(out.get("upn").is_none());
    assert_eq!(
        out["teams_chat"],
        "https://teams.microsoft.com/l/chat/0/0?users=AdeleV%40contoso.com"
    );
    assert_eq!(
        out["presence"],
        json!({"availability": "Away", "activity": "OffWork", "out_of_office": true, "out_of_office_message": "Back on Monday"})
    );
}

#[tokio::test]
async fn person_404_by_sign_in_name_falls_back_to_mail_and_graph_presence() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/users/megan%40contoso.com"))
        .respond_with(not_found("megan@contoso.com"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .and(query_param("$filter", "mail eq 'megan@contoso.com'"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
            graph_user(MEGAN, "Megan Bowen", "megan@contoso.com")
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/communications/getPresencesByUserId"))
        .and(body_json(json!({"ids": [MEGAN]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [{
            "id": MEGAN, "availability": "Busy", "activity": "InACall",
            "outOfOfficeSettings": {"message": null, "isOutOfOffice": false}
        }]})))
        .expect(1)
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(NoPresence(Tokens::default())));
    let out = people::person(
        &c,
        PersonArgs {
            id_or_email: "megan@contoso.com".into(),
        },
    )
    .await
    .expect("person");
    assert_eq!(out["id"], MEGAN);
    assert_eq!(
        out["presence"],
        json!({"availability": "Busy", "activity": "InACall"})
    );
}

#[tokio::test]
async fn person_without_any_presence_omits_it() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/graph/users/{ALEX}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph_user(
            ALEX,
            "Alex Wilber",
            "AlexW@contoso.com",
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/presence/v1/presence/getpresence/"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/communications/getPresencesByUserId"))
        .respond_with(graph_error(
            403,
            "Forbidden",
            "Missing scope permissions on the request.",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::person(
        &c,
        PersonArgs {
            id_or_email: ALEX.into(),
        },
    )
    .await
    .expect("person");
    assert_eq!(out["name"], "Alex Wilber");
    assert!(out.get("presence").is_none());
}

#[tokio::test]
async fn person_not_in_the_directory_is_a_clear_404() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/users/nobody%40fabrikam.com"))
        .respond_with(not_found("nobody@fabrikam.com"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let err = people::person(
        &c,
        PersonArgs {
            id_or_email: "nobody@fabrikam.com".into(),
        },
    )
    .await
    .expect_err("missing");
    assert_eq!(err.status(), Some(404));
    let msg = err.user_message();
    assert!(
        msg.starts_with("Not found") && msg.contains("m365_people_search"),
        "{msg}"
    );

    let err = people::person(
        &c,
        PersonArgs {
            id_or_email: "Ada Lovelace".into(),
        },
    )
    .await
    .expect_err("a name is not an id");
    assert!(err.to_string().contains("m365_people_search"));
}

/// Manager chain `u0 -> u1 -> ... -> u<depth>` (404 above the top); `u0` is the user.
async fn mount_chain(server: &MockServer, depth: usize) {
    Mock::given(method("GET"))
        .and(path_regex(r"^/graph/users/u\d+/manager$"))
        .respond_with(move |r: &Request| {
            let n: usize = r.url.path().split('/').nth(3).unwrap()[1..]
                .parse()
                .unwrap();
            if n >= depth {
                return not_found("manager");
            }
            let m = n + 1;
            ResponseTemplate::new(200).set_body_json(json!({
                "@odata.type": "#microsoft.graph.user",
                "id": format!("u{m}"),
                "displayName": format!("Manager {m}"),
                "mail": format!("m{m}@contoso.com"),
                "jobTitle": format!("Level {m}"),
            }))
        })
        .mount(server)
        .await;
}

async fn mount_me(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/graph/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph_user(
            "u0",
            "Adele Vance",
            "AdeleV@contoso.com",
        )))
        .mount(server)
        .await;
}

/// `total` direct reports of `u0`, 100 a page, plus one device on the first page.
async fn mount_reports(server: &MockServer, total: usize) {
    let page_url = format!("{}/graph/users/u0/directReports", server.uri());
    Mock::given(method("GET"))
        .and(path("/graph/users/u0/directReports"))
        .respond_with(move |r: &Request| {
            let skip: usize = r
                .url
                .query_pairs()
                .find(|(k, _)| k == "$skiptoken")
                .map_or(0, |(_, v)| v.parse().unwrap());
            if skip == 0 {
                let select = r.url.query_pairs().find(|(k, _)| k == "$select").unwrap().1.into_owned();
                assert!(select.contains("jobTitle") && select.contains("mobilePhone"), "{select}");
            }
            let end = (skip + 100).min(total);
            let mut value: Vec<Value> = (skip..end)
                .rev()
                .map(|i| graph_user(&format!("r{i}"), &format!("Report {i:03}"), &format!("r{i}@contoso.com")))
                .collect();
            if skip == 0 {
                value.push(json!({"@odata.type": "#microsoft.graph.device", "id": "dev1", "displayName": "Kiosk"}));
            }
            let mut body = json!({"value": value});
            if end < total {
                body["@odata.nextLink"] =
                    format!("{page_url}?$select=id&$top=100&$skiptoken={end}").into();
            }
            ResponseTemplate::new(200).set_body_json(body)
        })
        .mount(server)
        .await;
}

#[tokio::test]
async fn org_walks_the_chain_and_pages_direct_reports() {
    let server = MockServer::start().await;
    mount_me(&server).await;
    mount_chain(&server, 3).await;
    mount_reports(&server, 150).await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::org(&c, OrgArgs::default()).await.expect("org");
    assert_eq!(out["person"]["name"], "Adele Vance");
    let managers: Vec<&str> = out["managers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(managers, ["Manager 1", "Manager 2", "Manager 3"]);
    assert_eq!(out["managers"][0]["title"], "Level 1");
    assert_eq!(out["direct_report_count"], 150);
    let reports = out["direct_reports"].as_array().unwrap();
    assert_eq!(reports[0]["name"], "Report 000");
    assert_eq!(reports[149]["name"], "Report 149");
    assert!(reports.iter().all(|r| r["id"] != "dev1"));
    assert_eq!(out["truncated"], false);
    assert!(out.get("hint").is_none());
}

#[tokio::test]
async fn org_caps_the_chain_and_the_reports() {
    let server = MockServer::start().await;
    mount_me(&server).await;
    mount_chain(&server, MAX_MANAGER_LEVELS + 3).await;
    // 600 users + the device: the cap is hit on the sixth page.
    mount_reports(&server, 600).await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::org(
        &c,
        OrgArgs {
            id_or_email: Some("me".into()),
        },
    )
    .await
    .expect("org");
    assert_eq!(
        out["managers"].as_array().unwrap().len(),
        MAX_MANAGER_LEVELS
    );
    assert_eq!(
        out["managers"][MAX_MANAGER_LEVELS - 1]["id"],
        format!("u{MAX_MANAGER_LEVELS}")
    );
    assert!(out["direct_report_count"].as_u64().unwrap() <= MAX_REPORTS as u64);
    assert_eq!(out["truncated"], true);
    let hint = out["hint"].as_str().unwrap();
    assert!(
        hint.contains("last manager's id") && hint.contains("direct reports"),
        "{hint}"
    );
}

#[tokio::test]
async fn org_stops_at_a_manager_loop() {
    let server = MockServer::start().await;
    mount_me(&server).await;
    mount_reports(&server, 0).await;
    Mock::given(method("GET"))
        .and(path("/graph/users/u0/manager"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "u1", "displayName": "Manager 1"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/users/u1/manager"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "u0", "displayName": "Adele Vance"})),
        )
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let out = people::org(&c, OrgArgs::default()).await.expect("org");
    assert_eq!(out["managers"].as_array().unwrap().len(), 1);
    assert_eq!(out["direct_report_count"], 0);
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn org_403_on_direct_reports_tells_the_user() {
    let server = MockServer::start().await;
    mount_me(&server).await;
    mount_chain(&server, 1).await;
    Mock::given(method("GET"))
        .and(path("/graph/users/u0/directReports"))
        .respond_with(graph_error(
            403,
            "Authorization_RequestDenied",
            "Insufficient privileges to complete the operation.",
        ))
        .mount(&server)
        .await;
    let c = people_client(&server, Arc::new(Tokens::default()));
    let err = people::org(&c, OrgArgs::default()).await.expect_err("403");
    assert_eq!(err.status(), Some(403));
    let msg = err.user_message();
    assert!(
        msg.contains("Authorization_RequestDenied") && msg.contains("refused this request"),
        "{msg}"
    );
}

#[tokio::test]
async fn the_family_is_registered_read_only() {
    let names: Vec<String> = people::tools().iter().map(|t| t.spec().name).collect();
    assert_eq!(
        names,
        ["m365_me", "m365_people_search", "m365_person", "m365_org"]
    );
    for t in people::tools() {
        let s = t.spec();
        assert_eq!(s.risk, tools::Risk::ReadOnly, "{}", s.name);
        assert_eq!(s.schema["type"], "object", "{}", s.name);
    }
}
