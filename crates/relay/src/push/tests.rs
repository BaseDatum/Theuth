//! End-to-end integration tests for relay push: `/push/v1` HTTP contract, NK HELLO caps,
//! `0x05 PUSH` / `0x06 PUSH_GONE`, two-relay chaining, 508 loops, buckets, error budget,
//! `--proxy-hops`, absent key files, `/metrics`, and `theuth-relay push send`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::post;
use clap::Parser;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::frame::{self, gone};
use crate::push::apns::tests::gen_test_p256_pem;
use crate::push::auth::{
    CONTENT_TYPE_PUSH_V1, CallerIdentity, HDR_HOPS, HDR_KEY, HDR_SIG, HDR_TIME, unix_now,
};
use crate::push::fcm::tests::gen_test_rsa_sa_json;
use crate::push::{Push, PushConfig, SendArgs, ServeMode, execute_send};
use crate::record::{
    EVENT_NEEDS_YOU, EVENT_RESPONSE_READY, EVENT_WIDGET_RELOAD, FAMILY_APNS, FAMILY_FCM,
    FLAG_APNS_SANDBOX, MAX_RECORD_LEN, Record,
};
use crate::relay::{PROTOCOL, Relay};
use crate::{App, Cli, Cmd, PushCmd, build_router, client_ip};

const NOISE: &str = "Noise_NK_25519_AESGCM_SHA256";

async fn spawn_relay(cfg: PushConfig, proxy_hops: usize) -> (SocketAddr, Arc<Relay>) {
    let push = Arc::new(Push::from_config(cfg).expect("valid push config"));
    let relay = Arc::new(Relay::with_push(64, push.clone()));
    let app = App {
        relay: relay.clone(),
        web: None,
        oauth: Arc::new(crate::oauth_do::DoOauth::new(None)),
        claims: Arc::default(),
        widgets: Arc::default(),
        proxy_hops,
        tls: false,
    };
    let router = build_router(app);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (addr, relay)
}

async fn spawn_apns_stub(
    initial: (StatusCode, &'static str),
) -> (SocketAddr, Arc<AsyncMutex<(StatusCode, String)>>) {
    let state = Arc::new(AsyncMutex::new((initial.0, initial.1.to_owned())));
    let st = state.clone();
    let router = Router::new().route(
        "/3/device/{tok}",
        post(move |Path(_tok): Path<String>| {
            let st = st.clone();
            async move { st.lock().await.clone() }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, state)
}

fn apns_record(tok_byte: u8) -> (Record, Vec<u8>) {
    let rec = Record {
        event: EVENT_RESPONSE_READY,
        family: FAMILY_APNS,
        flags: FLAG_APNS_SANDBOX,
        app: "io.theuth.ios".into(),
        token: vec![tok_byte; 32],
        meta: None,
    };
    let raw = rec.encode().unwrap();
    (rec, raw)
}

async fn post_signed(
    addr: SocketAddr,
    caller: &CallerIdentity,
    body: &[u8],
    time: u64,
    hops: u8,
    extra_xff: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let host = addr.to_string();
    let signed = caller.sign_request(&host, time, hops, body);
    let client = reqwest::Client::new();
    let mut req = client
        .post(format!("http://{addr}/push/v1"))
        .header("content-type", CONTENT_TYPE_PUSH_V1)
        .header(HDR_KEY, &signed.key)
        .header(HDR_TIME, &signed.time)
        .header(HDR_HOPS, &signed.hops)
        .header(HDR_SIG, &signed.sig)
        .body(body.to_vec());
    if let Some(xff) = extra_xff {
        req = req.header("x-forwarded-for", xff);
    }
    let res = req.send().await.unwrap();
    let status = StatusCode::from_u16(res.status().as_u16()).unwrap();
    let headers = res.headers().clone();
    let bytes = res.bytes().await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json)
}

#[test]
fn absent_key_files_and_upstream_none_start_cleanly() {
    let cfg = PushConfig {
        apns_key: Some("/nonexistent/path/to/apns.p8".into()),
        apns_key_id: Some("KEY1234567".into()),
        apns_team: Some("8H548FVL95".into()),
        apns_topics: vec!["io.theuth.ios".into()],
        fcm_credentials: Some("/nonexistent/path/to/fcm.json".into()),
        fcm_packages: vec!["io.theuth.android".into()],
        push_upstream: "none".into(),
        push_serve: ServeMode::Open,
        ..Default::default()
    };
    let push = Push::from_config(cfg).expect("must start cleanly with missing key files");
    assert!(!push.can_push());
    assert!(push.route_summary().is_empty());
    assert_eq!(push.upstream_display(), "none");
}

#[test]
fn droplet_empty_env_defaults_start_cleanly() {
    // Mirrors deploy/do/host/compose.yaml before secrets are dropped.
    let cfg = PushConfig {
        apns_key: Some("/nonexistent/apns.p8".into()),
        apns_key_id: Some(String::new()),
        apns_team: Some(String::new()),
        apns_topics: vec!["io.theuth.ios".into()],
        apns_sandbox_key: Some("/nonexistent/apns-sandbox.p8".into()),
        apns_sandbox_key_id: Some(String::new()),
        apns_sandbox_team: Some(String::new()),
        fcm_credentials: Some("/nonexistent/fcm.json".into()),
        fcm_packages: vec!["io.theuth.android".into()],
        push_upstream: "none".into(),
        push_serve: ServeMode::Open,
        ..Default::default()
    };
    let push = Push::from_config(cfg).expect("droplet defaults must boot cleanly");
    assert!(!push.can_push());

    // Primary APNs key present with absent optional sandbox key file also boots cleanly.
    let (pem, _) = gen_test_p256_pem();
    let cfg_with_prod = PushConfig {
        apns_key: Some(pem),
        apns_key_id: Some("KEY1234567".into()),
        apns_team: Some("8H548FVL95".into()),
        apns_topics: vec!["io.theuth.ios".into()],
        apns_sandbox_key: Some("/nonexistent/apns-sandbox.p8".into()),
        apns_sandbox_key_id: Some(String::new()),
        apns_sandbox_team: Some(String::new()),
        push_upstream: "none".into(),
        push_serve: ServeMode::Open,
        ..Default::default()
    };
    let push_prod =
        Push::from_config(cfg_with_prod).expect("prod key + absent sandbox key must boot cleanly");
    assert!(push_prod.can_push());
}

#[test]
fn proxy_hops_client_ip_resolution() {
    let peer = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 1), 54321));
    let mut h = HeaderMap::new();
    h.insert(
        "x-forwarded-for",
        HeaderValue::from_static("198.51.100.9, 203.0.113.4, 172.30.0.11"),
    );

    // hops = 0 -> always TCP peer
    assert_eq!(
        client_ip(&h, peer, 0),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))
    );
    // hops = 1 -> rightmost valid IP
    assert_eq!(
        client_ip(&h, peer, 1),
        IpAddr::V4(Ipv4Addr::new(172, 30, 0, 11))
    );
    // hops = 2 -> 2nd from right
    assert_eq!(
        client_ip(&h, peer, 2),
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 4))
    );
    // hops = 3 -> 3rd from right
    assert_eq!(
        client_ip(&h, peer, 3),
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9))
    );
    // hops = 4 -> fewer than 4 valid IPs -> fallback to peer
    assert_eq!(
        client_ip(&h, peer, 4),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))
    );

    // Multiple XFF headers with garbage entry
    let mut h2 = HeaderMap::new();
    h2.append(
        "x-forwarded-for",
        HeaderValue::from_static("spoofed, garbage"),
    );
    h2.append("x-forwarded-for", HeaderValue::from_static("203.0.113.77"));
    assert_eq!(
        client_ip(&h2, peer, 1),
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 77))
    );
    assert_eq!(
        client_ip(&h2, peer, 2),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))
    );
}

#[tokio::test]
async fn push_v1_discovery_validation_auth_clock_and_policy() {
    let (apns_addr, _) = spawn_apns_stub((StatusCode::OK, "")).await;
    let (pem, _) = gen_test_p256_pem();
    let (sa, _) = gen_test_rsa_sa_json("http://127.0.0.1:1/token");

    // 1. serve == Off -> 404 for both GET and POST
    let (off_addr, _) = spawn_relay(
        PushConfig {
            push_serve: ServeMode::Off,
            ..Default::default()
        },
        0,
    )
    .await;
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(format!("http://{off_addr}/push/v1"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let caller = CallerIdentity::random();
    let (_, raw) = apns_record(0x11);
    let (st, _, _) = post_signed(off_addr, &caller, &raw, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 2. serve == Open with APNs + FCM routes
    let (addr, relay) = spawn_relay(
        PushConfig {
            apns_key: Some(pem.clone()),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            fcm_credentials: Some(sa),
            fcm_packages: vec!["io.theuth.android".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Open,
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        0,
    )
    .await;

    // GET /push/v1 discovery JSON
    let disc = http
        .get(format!("http://{addr}/push/v1"))
        .send()
        .await
        .unwrap();
    assert_eq!(disc.status(), 200);
    assert_eq!(
        disc.headers()
            .get("cache-control")
            .unwrap()
            .to_str()
            .unwrap(),
        "no-store"
    );
    let disc_json: Value = disc.json().await.unwrap();
    assert_eq!(disc_json["versions"], json!([1]));
    assert_eq!(disc_json["serve"], "open");
    assert_eq!(disc_json["max_hops"], 3);
    assert_eq!(
        disc_json["routes"],
        json!([
            { "family": 1, "app": "io.theuth.ios", "sandbox": true },
            { "family": 2, "app": "io.theuth.android" }
        ])
    );

    // Valid POST -> 204
    let (st, _, _) = post_signed(addr, &caller, &raw, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Body > 674 -> 413 too_large
    let big = vec![1u8; MAX_RECORD_LEN + 1];
    let (st, _, j) = post_signed(addr, &caller, &big, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(j["reason"], "too_large");

    // Wrong version -> 400 version
    let mut bad_ver = raw.clone();
    bad_ver[0] = 3;
    let (st, _, j) = post_signed(addr, &caller, &bad_ver, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(j["reason"], "version");

    // Wrong content-type -> 400 malformed
    let res = http
        .post(format!("http://{addr}/push/v1"))
        .header("content-type", "application/octet-stream")
        .body(raw.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(res.json::<Value>().await.unwrap()["reason"], "malformed");

    // hops == 0 -> 400 malformed; hops == 4 -> 508 loop
    let (st, _, j) = post_signed(addr, &caller, &raw, unix_now(), 0, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(j["reason"], "malformed");
    let (st, _, j) = post_signed(addr, &caller, &raw, unix_now(), 4, None).await;
    assert_eq!(st, StatusCode::LOOP_DETECTED);
    assert_eq!(j["reason"], "loop");

    // Self-key loop -> 508 loop
    let (st, _, j) = post_signed(addr, relay.push.identity(), &raw, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::LOOP_DETECTED);
    assert_eq!(j["reason"], "loop");

    // Clock skew > 300 s -> 401 clock (both past and future)
    let (st, _, j) = post_signed(addr, &caller, &raw, unix_now() - 301, 1, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(j["reason"], "clock");
    let (st, _, j) = post_signed(addr, &caller, &raw, unix_now() + 301, 1, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(j["reason"], "clock");

    // Bad signature -> 401 signature
    let signed = caller.sign_request(&addr.to_string(), unix_now(), 1, &raw);
    let mut bad_sig = signed.sig.clone();
    bad_sig.replace_range(0..1, if bad_sig.starts_with('A') { "B" } else { "A" });
    let res = http
        .post(format!("http://{addr}/push/v1"))
        .header("content-type", CONTENT_TYPE_PUSH_V1)
        .header(HDR_KEY, &signed.key)
        .header(HDR_TIME, &signed.time)
        .header(HDR_HOPS, &signed.hops)
        .header(HDR_SIG, &bad_sig)
        .body(raw.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    assert_eq!(res.json::<Value>().await.unwrap()["reason"], "signature");

    // Unknown route -> 404 no_route
    let other_app = Record {
        event: EVENT_NEEDS_YOU,
        family: FAMILY_APNS,
        flags: 0,
        app: "com.example.other".into(),
        token: vec![0x22; 32],
        meta: None,
    }
    .encode()
    .unwrap();
    let (st, _, j) = post_signed(addr, &caller, &other_app, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(j["reason"], "no_route");

    // Verify /metrics contains every contract §3.6 counter name
    let metrics_text = relay.render_metrics();
    for name in [
        "push_frames",
        "push_sent_apns",
        "push_sent_fcm",
        "push_gone",
        "push_failed",
        "push_dropped",
        "push_rejected",
        "push_no_route",
        "push_forwarded",
        "push_rate_limited",
        "push_served_204",
        "push_served_400",
        "push_served_401",
        "push_served_403",
        "push_served_404",
        "push_served_410",
        "push_served_413",
        "push_served_429",
        "push_served_502",
        "push_served_503",
        "push_served_508",
        "push_callers",
        "push_upstream_ok",
    ] {
        assert!(
            metrics_text
                .lines()
                .any(|l| l.starts_with(&format!("{name} "))),
            "missing metric {name} in:\n{metrics_text}"
        );
    }

    // 3. serve == Registered -> unlisted 403 registration_required, listed 204
    let listed = CallerIdentity::random();
    let unlisted = CallerIdentity::random();
    let callers_file =
        std::env::temp_dir().join(format!("theuth-callers-{}.yaml", rand::random::<u64>()));
    std::fs::write(
        &callers_file,
        format!(
            "- {{ key: {}, name: trusted, per_hour: 1000 }}\n",
            listed.public_key_b64()
        ),
    )
    .unwrap();
    let (reg_addr, reg_relay) = spawn_relay(
        PushConfig {
            apns_key: Some(pem),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Registered,
            push_callers: Some(callers_file.clone()),
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        0,
    )
    .await;

    let (st, _, j) = post_signed(reg_addr, &unlisted, &raw, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(j["reason"], "registration_required");
    let (st, _, _) = post_signed(reg_addr, &listed, &raw, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Reload callers file (simulating SIGHUP): now unlisted is allowed!
    std::fs::write(
        &callers_file,
        format!(
            "- {{ key: {}, name: trusted, per_hour: 1000 }}\n- {{ key: {}, name: added, per_hour: 500 }}\n",
            listed.public_key_b64(),
            unlisted.public_key_b64(),
        ),
    )
    .unwrap();
    assert_eq!(reg_relay.push.reload_callers().unwrap(), 2);
    let (st, _, _) = post_signed(reg_addr, &unlisted, &raw, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let _ = std::fs::remove_file(&callers_file);
}

#[tokio::test]
async fn push_v1_http_buckets_and_error_budget_suspension() {
    let (apns_addr, apns_state) = spawn_apns_stub((StatusCode::OK, "")).await;
    let (pem, _) = gen_test_p256_pem();

    let (addr, _) = spawn_relay(
        PushConfig {
            apns_key: Some(pem),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Open,
            push_max_per_sec: 200,
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        0,
    )
    .await;

    // Per-token burst is 10 -> 11th returns 429 token with retry-after >= 1
    let caller1 = CallerIdentity::random();
    let (_, raw_same) = apns_record(0x55);
    for _ in 0..10 {
        let (st, _, _) = post_signed(addr, &caller1, &raw_same, unix_now(), 1, None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    let (st, hdrs, j) = post_signed(addr, &caller1, &raw_same, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(j["reason"], "token");
    assert!(
        hdrs.get("retry-after")
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            >= 1
    );

    // Error budget suspension: 20 sends where > 50% return 410 -> 21st returns 403 suspended
    let bad_caller = CallerIdentity::random();
    *apns_state.lock().await = (StatusCode::GONE, r#"{"reason":"Unregistered"}"#.into());
    for i in 0u8..20 {
        // distinct tokens so token bucket doesn't trip
        let (_, rec_raw) = apns_record(100 + i);
        let (st, _, j) = post_signed(addr, &bad_caller, &rec_raw, unix_now(), 1, None).await;
        assert_eq!(st, StatusCode::GONE, "send {i}");
        assert_eq!(j["reason"], "unregistered");
    }
    let (_, rec_next) = apns_record(200);
    let (st, _, j) = post_signed(addr, &bad_caller, &rec_next, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(j["reason"], "suspended");
}

async fn connect_uplink(
    addr: SocketAddr,
    keys: &snow::Keypair,
    engine_msg2_payload: &[u8],
) -> (
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    u8,
) {
    let id = crate::relay::base64url(&keys.public);
    let url = format!("ws://{addr}/h/{id}?role=harness");
    let mut req = url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(PROTOCOL));
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    let mut prologue = PROTOCOL.as_bytes().to_vec();
    prologue.extend_from_slice(id.as_bytes());
    let mut hs = snow::Builder::new(NOISE.parse().unwrap())
        .local_private_key(&keys.private)
        .unwrap()
        .prologue(&prologue)
        .unwrap()
        .build_responder()
        .unwrap();

    let Some(Ok(WsMessage::Binary(msg1))) = ws.next().await else {
        panic!("expected HELLO msg1");
    };
    let f1 = frame::decode_uplink(&msg1).unwrap();
    assert_eq!((f1.op, f1.conn), (frame::HELLO, 0));
    let mut buf = [0u8; 128];
    let n = hs.read_message(&f1.payload, &mut buf).unwrap();
    assert_eq!(n, 1, "relay sends 1-byte caps in msg1");
    let relay_caps = buf[0];

    let n2 = hs.write_message(engine_msg2_payload, &mut buf).unwrap();
    ws.send(WsMessage::Binary(frame::encode_uplink(
        frame::HELLO,
        0,
        &buf[..n2],
    )))
    .await
    .unwrap();
    (ws, relay_caps)
}

#[tokio::test]
async fn uplink_caps_old_peer_and_two_relay_chaining_with_push_gone() {
    let (apns_addr, apns_state) = spawn_apns_stub((StatusCode::OK, "")).await;
    let (pem, _) = gen_test_p256_pem();

    // Main relay (B): serves /push/v1 open, owns APNs route, no upstream
    let (main_addr, main_relay) = spawn_relay(
        PushConfig {
            apns_key: Some(pem),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Open,
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        0,
    )
    .await;

    // Edge relay (A): no local routes, serves /push/v1 open, forwards to Main relay (B)
    let (edge_addr, edge_relay) = spawn_relay(
        PushConfig {
            push_upstream: format!("http://{main_addr}"),
            push_serve: ServeMode::Open,
            ..Default::default()
        },
        0,
    )
    .await;

    // Discovery probe sets push_upstream_ok = 1
    edge_relay
        .push
        .spawn_background(edge_relay.shutdown.clone());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(edge_relay.push.upstream_ok(), 1);

    // Disabled relay advertises caps = 0x00
    let (dis_addr, _) = spawn_relay(PushConfig::default(), 0).await;
    let keys_dis = snow::Builder::new(NOISE.parse().unwrap())
        .generate_keypair()
        .unwrap();
    let (_ws_dis, caps_dis) = connect_uplink(dis_addr, &keys_dis, &[]).await;
    assert_eq!(caps_dis, 0x00);

    // 1. New engine (msg2 payload = [0x01]) connects to Edge relay -> caps = 0x01
    let keys_new = snow::Builder::new(NOISE.parse().unwrap())
        .generate_keypair()
        .unwrap();
    let (mut ws_new, relay_caps) =
        connect_uplink(edge_addr, &keys_new, &[frame::CAP_PUSH_GONE]).await;
    assert_eq!(relay_caps, frame::CAP_PUSH);

    // Send valid 0x05 PUSH frame -> forwarded Edge -> Main -> APNs (200) -> 204
    let tag1 = *b"tag12345";
    let (_, raw_ok) = apns_record(0x10);
    let mut payload = Vec::with_capacity(8 + raw_ok.len());
    payload.extend_from_slice(&tag1);
    payload.extend_from_slice(&raw_ok);
    ws_new
        .send(WsMessage::Binary(frame::encode_uplink(
            frame::PUSH,
            0,
            &payload,
        )))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        edge_relay
            .metrics
            .push
            .frames
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        edge_relay
            .metrics
            .push
            .forwarded
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        main_relay
            .metrics
            .push
            .sent_apns
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // Unparsable record keeps uplink open and increments push_rejected
    let mut bad_payload = tag1.to_vec();
    bad_payload.extend_from_slice(&[99, 1, 1]); // bad version
    ws_new
        .send(WsMessage::Binary(frame::encode_uplink(
            frame::PUSH,
            0,
            &bad_payload,
        )))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        edge_relay
            .metrics
            .push
            .rejected
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // APNs returns 400 BadDeviceToken -> Main returns 410 bad_token -> Edge sends 0x06 PUSH_GONE reason=2!
    *apns_state.lock().await = (
        StatusCode::BAD_REQUEST,
        r#"{"reason":"BadDeviceToken"}"#.into(),
    );
    let tag2 = *b"deadtok!";
    let (_, raw_bad) = apns_record(0x20);
    let mut payload2 = tag2.to_vec();
    payload2.extend_from_slice(&raw_bad);
    ws_new
        .send(WsMessage::Binary(frame::encode_uplink(
            frame::PUSH,
            0,
            &payload2,
        )))
        .await
        .unwrap();

    let gone_msg = tokio::time::timeout(Duration::from_secs(2), ws_new.next())
        .await
        .expect("timed out waiting for PUSH_GONE")
        .unwrap()
        .unwrap();
    let WsMessage::Binary(gb) = gone_msg else {
        panic!("expected binary PUSH_GONE");
    };
    let gf = frame::decode_uplink(&gb).unwrap();
    assert_eq!(gf.op, frame::PUSH_GONE);
    assert_eq!(gf.conn, 0);
    assert_eq!(gf.payload.len(), 9);
    assert_eq!(&gf.payload[..8], &tag2);
    assert_eq!(gf.payload[8], gone::BAD_TOKEN);

    // Non-zero conn on 0x05 PUSH closes uplink with 1002 PROTOCOL
    ws_new
        .send(WsMessage::Binary(frame::encode_uplink(
            frame::PUSH,
            7,
            &payload,
        )))
        .await
        .unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(2), ws_new.next())
        .await
        .unwrap();
    assert!(
        matches!(closed, Some(Ok(WsMessage::Close(Some(ref cf)))) if u16::from(cf.code) == 1002),
        "expected 1002 PROTOCOL close, got {closed:?}"
    );

    // 2. Old engine (msg2 empty payload `[]`) NEVER receives PUSH_GONE even on 410
    let keys_old = snow::Builder::new(NOISE.parse().unwrap())
        .generate_keypair()
        .unwrap();
    let (mut ws_old, _) = connect_uplink(edge_addr, &keys_old, &[]).await;
    ws_old
        .send(WsMessage::Binary(frame::encode_uplink(
            frame::PUSH,
            0,
            &payload2,
        )))
        .await
        .unwrap();
    let no_msg = tokio::time::timeout(Duration::from_millis(200), ws_old.next()).await;
    assert!(no_msg.is_err(), "old engine must not receive PUSH_GONE");

    // 3. HTTP chaining through Edge (A) -> Main (B):
    //    hops=1 -> succeeds (Main sees hops=2), hops=3 -> 508 loop (next_hops=4 > 3)
    *apns_state.lock().await = (StatusCode::OK, String::new());
    let ext_caller = CallerIdentity::random();
    let (_, raw_chain) = apns_record(0x30);
    let (st, _, _) = post_signed(edge_addr, &ext_caller, &raw_chain, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, _) = post_signed(edge_addr, &ext_caller, &raw_chain, unix_now(), 2, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, j) = post_signed(edge_addr, &ext_caller, &raw_chain, unix_now(), 3, None).await;
    assert_eq!(st, StatusCode::LOOP_DETECTED);
    assert_eq!(j["reason"], "loop");

    edge_relay.stop();
    main_relay.stop();
}

#[tokio::test]
async fn push_send_cli_parse_and_execute() {
    let (apns_addr, apns_state) = spawn_apns_stub((StatusCode::OK, "")).await;
    let (pem, _) = gen_test_p256_pem();
    let (addr, _) = spawn_relay(
        PushConfig {
            apns_key: Some(pem),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Open,
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        0,
    )
    .await;

    // Test clap parsing of `theuth-relay push send`
    let tok_hex = "aa".repeat(32);
    let cli = Cli::try_parse_from([
        "theuth-relay",
        "push",
        "send",
        "--to",
        &format!("http://{addr}"),
        "--family",
        "1",
        "--app",
        "io.theuth.ios",
        "--token",
        &tok_hex,
        "--event",
        "1",
        "--sandbox",
        "--hops",
        "1",
    ])
    .unwrap();
    let Some(Cmd::Push {
        cmd: PushCmd::Send(args),
    }) = cli.cmd
    else {
        panic!("expected PushCmd::Send");
    };
    let (status, body) = execute_send(&args, None).await.unwrap();
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_empty());

    // Test `--record <hex>` form with 410 propagation
    *apns_state.lock().await = (
        StatusCode::BAD_REQUEST,
        r#"{"reason":"DeviceTokenNotForTopic"}"#.into(),
    );
    let (_, rec_raw) = apns_record(0xbb);
    let args_hex = SendArgs {
        to: format!("http://{addr}"),
        record: Some(hex::encode(&rec_raw)),
        family: None,
        app: None,
        token: None,
        event: None,
        sandbox: false,
        push_key: None,
        hops: 1,
    };
    let (status, body) = execute_send(&args_hex, None).await.unwrap();
    assert_eq!(status, StatusCode::GONE);
    assert!(body.contains("wrong_app"), "body={body}");

    // Test `--event 4` (WidgetKit reload) with variable-length APNs token via CLI
    *apns_state.lock().await = (StatusCode::OK, String::new());
    let widget_args = SendArgs {
        to: format!("http://{addr}"),
        record: None,
        family: Some(1),
        app: Some("io.theuth.ios".into()),
        token: Some("cc".repeat(48)),
        event: Some(EVENT_WIDGET_RELOAD),
        sandbox: true,
        push_key: None,
        hops: 1,
    };
    let (status, body) = execute_send(&widget_args, None).await.unwrap();
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_empty());
}

#[tokio::test]
async fn proxy_hops_http_bucket_and_cli_flags() {
    let (apns_addr, _) = spawn_apns_stub((StatusCode::OK, "")).await;
    let (pem, _) = gen_test_p256_pem();
    // Global cap high, proxy_hops = 1 so rightmost XFF IP is used
    let (addr, _) = spawn_relay(
        PushConfig {
            apns_key: Some(pem),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Open,
            push_max_per_sec: 1000,
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        1,
    )
    .await;

    // Exhaust IP bucket (burst 120) for rightmost IP 203.0.113.5 even while spoofing leftmost IP
    for i in 0u32..120 {
        let caller = CallerIdentity::random();
        let rec = Record {
            event: EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: 0,
            app: "io.theuth.ios".into(),
            token: {
                let mut t = vec![0u8; 32];
                t[..4].copy_from_slice(&i.to_le_bytes());
                t
            },
            meta: None,
        }
        .encode()
        .unwrap();
        let xff = format!("198.51.100.{}, 203.0.113.5", (i % 250) + 1);
        let (st, _, _) = post_signed(addr, &caller, &rec, unix_now(), 1, Some(&xff)).await;
        assert_eq!(st, StatusCode::NO_CONTENT, "req {i}");
    }
    let caller = CallerIdentity::random();
    let (_, raw) = apns_record(0xfe);
    let (st, hdrs, j) = post_signed(
        addr,
        &caller,
        &raw,
        unix_now(),
        1,
        Some("198.51.100.251, 203.0.113.5"),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(j["reason"], "ip");
    assert!(hdrs.get("retry-after").is_some());

    // A different rightmost IP is NOT limited
    let (st, _, _) = post_signed(
        addr,
        &caller,
        &raw,
        unix_now(),
        1,
        Some("198.51.100.251, 203.0.113.6"),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Verify FCM record + CLI flag parsing (including debug-only --apns-host / --fcm-host)
    let fcm_rec = Record {
        event: EVENT_NEEDS_YOU,
        family: FAMILY_FCM,
        flags: 0,
        app: "io.theuth.android".into(),
        token: b"fid-test-123".to_vec(),
        meta: None,
    };
    assert_eq!(fcm_rec.fcm_fid(), "fid-test-123");

    let parsed = Cli::try_parse_from([
        "theuth-relay",
        "--push-serve",
        "open",
        "--push-upstream",
        "none",
        "--push-max-per-sec",
        "150",
        "--proxy-hops",
        "2",
        "--apns-topic",
        "io.theuth.ios,com.example.ios",
        "--fcm-package",
        "io.theuth.android",
        "--apns-host",
        "http://127.0.0.1:9999",
        "--fcm-host",
        "http://127.0.0.1:9998",
    ])
    .unwrap();
    assert_eq!(parsed.push_serve, ServeMode::Open);
    assert_eq!(parsed.push_upstream, "none");
    assert_eq!(parsed.push_max_per_sec, 150);
    assert_eq!(parsed.proxy_hops, 2);
    assert_eq!(parsed.apns_topic, vec!["io.theuth.ios", "com.example.ios"]);
    assert_eq!(parsed.fcm_package, vec!["io.theuth.android"]);
    assert_eq!(parsed.apns_host.as_deref(), Some("http://127.0.0.1:9999"));
    assert_eq!(parsed.fcm_host.as_deref(), Some("http://127.0.0.1:9998"));
}

#[tokio::test]
async fn widget_push_uplink_coalesce_budget_gone_and_http() {
    #[derive(Default)]
    struct ApnsCapture {
        next: (StatusCode, String),
        requests: Vec<(String, String, String, Value)>,
    }

    let cap = Arc::new(AsyncMutex::new(ApnsCapture {
        next: (StatusCode::OK, String::new()),
        requests: Vec::new(),
    }));
    let cap_r = cap.clone();
    let router = Router::new().route(
        "/3/device/{tok}",
        post(
            move |Path(tok): Path<String>, headers: HeaderMap, body: axum::body::Bytes| {
                let cap = cap_r.clone();
                async move {
                    let mut g = cap.lock().await;
                    let push_type = headers
                        .get("apns-push-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    let topic = headers
                        .get("apns-topic")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    g.requests.push((tok, push_type, topic, json));
                    g.next.clone()
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let apns_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (pem, _) = gen_test_p256_pem();
    let (relay_addr, relay) = spawn_relay(
        PushConfig {
            apns_key: Some(pem),
            apns_key_id: Some("KEY1234567".into()),
            apns_team: Some("8H548FVL95".into()),
            apns_topics: vec!["io.theuth.ios".into()],
            push_upstream: "none".into(),
            push_serve: ServeMode::Open,
            widget_coalesce_secs: 60,
            widget_max_per_day: 2,
            apns_host: Some(format!("http://{apns_addr}")),
            ..Default::default()
        },
        0,
    )
    .await;

    // 1. Discovery advertises widget_push: true
    let disc: Value = reqwest::Client::new()
        .get(format!("http://{relay_addr}/push/v1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(disc["widget_push"], json!(true));

    // 2. Uplink widget push sends apns-push-type=widgets, topic=io.theuth.ios.push-type.widgets
    let keys = snow::Builder::new(NOISE.parse().unwrap())
        .generate_keypair()
        .unwrap();
    let (mut ws, caps) = connect_uplink(relay_addr, &keys, &[frame::CAP_PUSH_GONE]).await;
    assert_eq!(caps, frame::CAP_PUSH);

    let widget_rec = Record {
        event: EVENT_WIDGET_RELOAD,
        family: FAMILY_APNS,
        flags: FLAG_APNS_SANDBOX,
        app: "io.theuth.ios".into(),
        token: vec![0x5a; 64],
        meta: None,
    };
    let raw = widget_rec.encode().unwrap();
    let mut payload = b"wtag0001".to_vec();
    payload.extend_from_slice(&raw);
    ws.send(WsMessage::Binary(frame::encode_uplink(
        frame::PUSH,
        0,
        &payload,
    )))
    .await
    .unwrap();
    // Immediate second push for same token must be coalesced on the relay.
    ws.send(WsMessage::Binary(frame::encode_uplink(
        frame::PUSH,
        0,
        &payload,
    )))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;

    {
        let g = cap.lock().await;
        assert_eq!(g.requests.len(), 1, "second push coalesced");
        assert_eq!(g.requests[0].0, "5a".repeat(64));
        assert_eq!(g.requests[0].1, "widgets");
        assert_eq!(g.requests[0].2, "io.theuth.ios.push-type.widgets");
        assert_eq!(
            g.requests[0].3,
            json!({ "aps": { "content-changed": true } })
        );
    }
    assert_eq!(
        relay
            .metrics
            .push
            .sent_apns_widgets
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        relay
            .metrics
            .push
            .widget_coalesced
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // 3. APNs 410 Unregistered on a widget token returns 0x06 PUSH_GONE
    *cap.lock().await = ApnsCapture {
        next: (StatusCode::GONE, r#"{"reason":"Unregistered"}"#.into()),
        requests: Vec::new(),
    };
    let dead_rec = Record {
        event: EVENT_WIDGET_RELOAD,
        family: FAMILY_APNS,
        flags: 0,
        app: "io.theuth.ios.push-type.widgets".into(),
        token: vec![0x7c; 48],
        meta: None,
    }
    .encode()
    .unwrap();
    let mut dead_payload = b"wdead001".to_vec();
    dead_payload.extend_from_slice(&dead_rec);
    ws.send(WsMessage::Binary(frame::encode_uplink(
        frame::PUSH,
        0,
        &dead_payload,
    )))
    .await
    .unwrap();
    let gone_msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("expected PUSH_GONE for dead widget token")
        .unwrap()
        .unwrap();
    let WsMessage::Binary(gb) = gone_msg else {
        panic!("expected binary PUSH_GONE");
    };
    let gf = frame::decode_uplink(&gb).unwrap();
    assert_eq!(gf.op, frame::PUSH_GONE);
    assert_eq!(&gf.payload[..8], b"wdead001");
    assert_eq!(gf.payload[8], gone::UNREGISTERED);

    // 4. HTTP POST /push/v1 with widget record returns 204 first, then 429 widget_coalesced
    *cap.lock().await = ApnsCapture {
        next: (StatusCode::OK, String::new()),
        requests: Vec::new(),
    };
    let caller = CallerIdentity::random();
    let http_rec = Record {
        event: EVENT_WIDGET_RELOAD,
        family: FAMILY_APNS,
        flags: 0,
        app: "io.theuth.ios".into(),
        token: vec![0x9e; 40],
        meta: None,
    }
    .encode()
    .unwrap();
    let (st, _, _) = post_signed(relay_addr, &caller, &http_rec, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, hdrs, j) = post_signed(relay_addr, &caller, &http_rec, unix_now(), 1, None).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(j["reason"], "widget_coalesced");
    assert!(hdrs.get("retry-after").is_some());

    // 5. /metrics exposes widget push + mailbox counters
    let metrics_text = reqwest::Client::new()
        .get(format!("http://{relay_addr}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for name in [
        "push_sent_apns_widgets",
        "push_widget_coalesced",
        "push_widget_budget_dropped",
        "widget_mailbox_mailboxes",
        "widget_mailbox_snapshots",
        "widget_mailbox_puts",
        "widget_mailbox_gets",
    ] {
        assert!(
            metrics_text
                .lines()
                .any(|l| l.starts_with(&format!("{name} "))),
            "missing metric {name}"
        );
    }

    relay.stop();
}
