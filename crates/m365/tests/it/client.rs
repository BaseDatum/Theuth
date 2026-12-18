//! `GraphClient` against wiremock: auth header, 401 retry, throttling, paging and origin
//! pinning, `ConsistencyLevel`, error mapping.

use crate::common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::{NoHost, Tokens, client};
use m365::{GraphError, Resource, TokenError};
use serde_json::json;
use wiremock::matchers::{header, headers, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[tokio::test]
async fn sends_bearer_and_utc_preference_on_the_resource_root() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me"))
        .and(header("authorization", "Bearer tok-0"))
        // One `Prefer` header; wiremock splits it on commas.
        .and(headers(
            "prefer",
            vec!["outlook.timezone=\"UTC\"", "IdType=\"ImmutableId\""],
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "me"})))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let v = c.get_json(Resource::Graph, "/me").await.expect("ok");
    assert_eq!(v["id"], "me");
}

#[tokio::test]
async fn a_401_invalidates_and_retries_once_with_a_fresh_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendars"))
        .and(header("authorization", "Bearer tok-0"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/outlook/me/calendars"))
        .and(header("authorization", "Bearer tok-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .expect(1)
        .mount(&server)
        .await;
    let tokens = Arc::new(Tokens::default());
    let c = client(&server, tokens.clone());
    c.get_json(Resource::Outlook, "/me/calendars")
        .await
        .expect("ok after retry");
    assert_eq!(tokens.invalidated.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_second_401_is_an_error_naming_what_to_do() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("request-id", "req-7")
                .set_body_json(
                    json!({"error": {"code": "InvalidAuthenticationToken", "message": "expired"}}),
                ),
        )
        .expect(2)
        .mount(&server)
        .await;
    let tokens = Arc::new(Tokens::default());
    let err = client(&server, tokens.clone())
        .get_json(Resource::Graph, "/me")
        .await
        .expect_err("401 twice");
    match &err {
        GraphError::Http {
            status,
            code,
            request_id,
            ..
        } => {
            assert_eq!(*status, 401);
            assert_eq!(code.as_deref(), Some("InvalidAuthenticationToken"));
            assert_eq!(request_id.as_deref(), Some("req-7"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(err.user_message().contains("Sign out and back in"));
    assert_eq!(tokens.invalidated.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn throttling_honours_retry_after_at_most_twice() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/busy"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/busy"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let v = c
        .get_json(Resource::Graph, "/busy")
        .await
        .expect("ok on third try");
    assert_eq!(v["ok"], true);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_json(
                    json!({"error": {"code": "serviceNotAvailable", "message": "busy"}}),
                ),
        )
        .expect(3)
        .mount(&server)
        .await;
    let err = client(&server, Arc::new(Tokens::default()))
        .get_json(Resource::Graph, "/x")
        .await
        .expect_err("still 503");
    assert_eq!(err.status(), Some(503));
    assert!(err.user_message().contains("throttling"));
}

#[tokio::test]
async fn search_and_count_ask_for_eventual_consistency() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graph/me/people"))
        .and(header("consistencylevel", "eventual"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": []})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/messages"))
        .respond_with(|r: &Request| {
            assert!(
                r.headers.get("consistencylevel").is_none(),
                "no $search, no header"
            );
            ResponseTemplate::new(200).set_body_json(json!({"value": []}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    c.get_json(Resource::Graph, "/me/people?$search=%22ada%22")
        .await
        .expect("search");
    c.get_json(Resource::Graph, "/me/messages?$top=5")
        .await
        .expect("plain");
}

#[tokio::test]
async fn paging_follows_same_origin_links_up_to_the_cap() {
    let server = MockServer::start().await;
    let next = format!("{}/graph/items?page=2", server.uri());
    Mock::given(method("GET"))
        .and(path("/graph/items"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [3, 4]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/items"))
        .and(query_param("$top", "2"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": [1, 2], "@odata.nextLink": next})),
        )
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let all = c
        .paged(Resource::Graph, "/items?$top=2", 10)
        .await
        .expect("paged");
    assert_eq!(all.items, vec![json!(1), json!(2), json!(3), json!(4)]);
    assert!(!all.truncated);

    let capped = c
        .paged(Resource::Graph, "/items?$top=2", 3)
        .await
        .expect("paged");
    assert_eq!(capped.items.len(), 3);
    assert!(capped.truncated);

    let exact = c
        .paged(Resource::Graph, "/items?$top=2", 2)
        .await
        .expect("paged");
    assert_eq!(exact.items.len(), 2);
    assert!(exact.truncated, "a next page existed beyond the cap");
}

#[tokio::test]
async fn a_next_link_to_another_origin_is_never_followed() {
    let server = MockServer::start().await;
    let evil = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": ["stolen"]})))
        .expect(0)
        .mount(&evil)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/items"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"value": [1], "@odata.nextLink": format!("{}/graph/items", evil.uri())}),
        ))
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let p = c
        .paged(Resource::Graph, "/items", 100)
        .await
        .expect("paged");
    assert_eq!(p.items, vec![json!(1)]);
    assert!(p.truncated);

    // A caller-supplied absolute URL off the resource's origin is refused before any token.
    let err = c
        .get_json(Resource::Graph, &format!("{}/graph/items", evil.uri()))
        .await
        .expect_err("foreign origin");
    assert!(matches!(err, GraphError::Other(_)), "{err:?}");
    let err = c
        .get_json(Resource::Graph, "https://outlook.office.com/api/v2.0/me")
        .await
        .expect_err("another resource's host");
    assert!(err.to_string().contains("refusing"));
}

#[tokio::test]
async fn post_json_and_get_bytes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .and(wiremock::matchers::body_json(json!({"q": 1})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [{"hits": 0}]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/graph/me/photo/$value"))
        .and(header("accept", "image/*"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/jpeg")
                .set_body_bytes(vec![0xff, 0xd8]),
        )
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let v = c
        .post_json(Resource::Graph, "/search/query", &json!({"q": 1}))
        .await
        .expect("post");
    assert_eq!(v["value"][0]["hits"], 0);
    let (ct, bytes) = c
        .get_bytes(Resource::Graph, "/me/photo/$value", "image/*")
        .await
        .expect("bytes");
    assert_eq!(ct, "image/jpeg");
    assert_eq!(bytes, vec![0xff, 0xd8]);
}

#[tokio::test]
async fn token_errors_tell_the_user_what_to_do() {
    let server = MockServer::start().await;
    let err = client(&server, Arc::new(NoHost))
        .get_json(Resource::Graph, "/me")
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
async fn a_long_retry_after_is_returned_not_waited_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .expect(1)
        .mount(&server)
        .await;
    let err = client(&server, Arc::new(Tokens::default()))
        .get_json(Resource::Graph, "/me")
        .await
        .expect_err("throttled");
    assert!(
        matches!(err, GraphError::Throttled { retry_after_s: 120 }),
        "{err:?}"
    );
    assert!(err.user_message().contains("try again in 120 s"));
}

#[tokio::test]
async fn only_safe_requests_are_resent_after_503_or_504() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graph/write"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/search/query"))
        .respond_with(ResponseTemplate::new(504).insert_header("retry-after", "0"))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graph/limited"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .expect(3)
        .mount(&server)
        .await;
    let c = client(&server, Arc::new(Tokens::default()));
    let e = c
        .post_json(Resource::Graph, "/write", &json!({}))
        .await
        .expect_err("503");
    assert_eq!(e.status(), Some(503));
    let e = c
        .post_json_read_only(Resource::Graph, "/search/query", &json!({}))
        .await
        .expect_err("504");
    assert_eq!(e.status(), Some(504));
    let e = c
        .post_json(Resource::Graph, "/limited", &json!({}))
        .await
        .expect_err("429");
    assert_eq!(e.status(), Some(429), "a 429 is resent for any method");
}

#[tokio::test]
async fn a_403_is_a_missing_permission_never_a_sign_in_problem() {
    use base64::Engine as _;
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let tok = format!(
        "{}.{}.sig",
        e.encode(b"{}"),
        e.encode(json!({"scp": "Calendars.Read Mail.Read"}).to_string())
    );
    struct Fixed(String);
    #[async_trait::async_trait]
    impl m365::TokenSource for Fixed {
        async fn token(&self, _: Resource) -> Result<String, TokenError> {
            Ok(self.0.clone())
        }
        fn invalidate(&self, _: Resource) {
            panic!("a 403 must not invalidate the token");
        }
    }
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403).set_body_json(
            json!({"error": {"code": "ErrorAccessDenied", "message": "Access is denied."}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let err = client(&server, Arc::new(Fixed(tok)))
        .get_json(Resource::Graph, "/me/presence")
        .await
        .expect_err("403");
    let msg = err.user_message();
    assert!(msg.contains("does not carry permission"), "{msg}");
    assert!(msg.contains("Calendars.Read Mail.Read"), "{msg}");
    assert!(!msg.to_lowercase().contains("sign in to"), "{msg}");
}

#[tokio::test]
async fn a_claims_challenge_is_passed_to_the_token_source() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer tok-0"))
        .respond_with(ResponseTemplate::new(401).insert_header(
            "www-authenticate",
            r#"Bearer authorization_uri="https://login.microsoftonline.com/common/oauth2/authorize", error="insufficient_claims", claims="eyJ4Ijp7fX0=""#,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer tok-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let tokens = Arc::new(Tokens::default());
    client(&server, tokens.clone())
        .get_json(Resource::Graph, "/me")
        .await
        .expect("ok after a new token");
    assert_eq!(tokens.claims_challenges.load(Ordering::SeqCst), 1);
}

#[test]
fn logged_paths_hide_addresses_and_long_ids() {
    assert_eq!(
        m365::client::redact_path("/v1.0/users/someone@contoso.com/calendar"),
        "/v1.0/users/…/calendar"
    );
    assert_eq!(
        m365::client::redact_path(
            "/api/v2.0/me/events/AAMkAGI2TG93AAA0123456789012345678901234567890"
        ),
        "/api/v2.0/me/events/…"
    );
    assert_eq!(m365::client::redact_path("/users/a%40b.com"), "/users/…");
    assert_eq!(m365::client::redact_path("/me/calendars"), "/me/calendars");
}
