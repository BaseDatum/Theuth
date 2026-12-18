//! `theuth-link-2` (design 241) post-quantum hybrid Noise integration tests and
//! deterministic cross-language interop vector fixture.

use std::path::PathBuf;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use link::conn::{
    Handshake, MAX_MSG, PairHello, V2_KIND_PAIR, V2_KIND_SESSION, V2_MIN_MSG1_LEN, respond,
};
use link::devices::{Devices, Row, device_id};
use link::identity::{
    Identity, MLKEM768_CT_LEN, MLKEM768_PK_LEN, MLKEM768_SEED_LEN, MlKemIdentity, PROTOCOL,
    PROTOCOL_V2, SUBPROTOCOLS, b64, decode_mlkem_pub, derive_pair_psk, derive_session_psk,
    derive_uplink_psk, encapsulate_mlkem, encapsulate_mlkem_deterministic, params, prologue_v2_for,
};
use link::initiator;
use link::pairing::{self, Pending};
use link::state::{Ctx, State};
use link::store::{DB, Op, Store};
use link::types::LinkConfig;
use link::uplink::{CAP_PUSH, CAP_PUSH_GONE, OP_HELLO, frame, parse, supervise};
use serde::{Deserialize, Serialize};
use snow::Builder;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

fn pq_identity() -> Identity {
    let kp = Builder::new(params("IK").unwrap())
        .generate_keypair()
        .unwrap();
    let priv_key: [u8; 32] = kp.private.as_slice().try_into().unwrap();
    let mut mlkem_seed = [0u8; MLKEM768_SEED_LEN];
    rand::fill(&mut mlkem_seed);
    Identity::from_private_and_mlkem(priv_key, &mlkem_seed)
}

fn v1_identity() -> Identity {
    let kp = Builder::new(params("IK").unwrap())
        .generate_keypair()
        .unwrap();
    Identity::from_private(kp.private.as_slice().try_into().unwrap())
}

fn clamp_x25519(mut k: [u8; 32]) -> [u8; 32] {
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    k
}

#[test]
fn v2_pairing_handshake_round_trip() {
    let harness = pq_identity();
    let device = pq_identity();
    let raw_psk = [0x42u8; 32];
    let dev_mlkem_b64 = device.mlkem.as_ref().unwrap().public_b64();

    // Engine pairing (pending: None) and Mesh pairing (pending: Some).
    for pending in [None, Some("pending-row-123".to_owned())] {
        let hello = PairHello {
            name: "Sky's iPhone".into(),
            platform: "ios".into(),
            pending: pending.clone(),
            mlkem_pub: Some(dev_mlkem_b64.clone()),
            mldsa_pub: None,
        };
        let (init_hs, msg1) = initiator::pair_v2(
            &device,
            &harness.public,
            harness.mlkem_public().unwrap(),
            &raw_psk,
            &hello,
        )
        .unwrap();
        assert!(msg1.len() >= V2_MIN_MSG1_LEN);

        let expected_pending = pending.clone();
        let Some(Handshake::Pair {
            mut transport,
            key,
            hello: got_hello,
            psk: got_psk,
            msg2,
            v2,
            ..
        }) = respond(
            &msg1,
            &harness,
            "Studio Mac",
            |_| false,
            |_| false,
            |hint| (hint == expected_pending.as_deref()).then_some(raw_psk),
        )
        else {
            panic!("expected v2 Handshake::Pair");
        };
        assert!(v2);

        assert_eq!(key, device.public);
        assert_eq!(got_hello.name, "Sky's iPhone");
        assert_eq!(got_hello.platform, "ios");
        assert_eq!(got_hello.pending, pending);
        assert_eq!(got_hello.mlkem_pub.as_deref(), Some(dev_mlkem_b64.as_str()));
        assert_eq!(
            got_psk, raw_psk,
            "Handshake::Pair must preserve the raw pairing_psk for commit_pairing/claims"
        );

        let (mut dev_transport, accept_bytes) = initiator::finish(init_hs, &msg2).unwrap();
        let accept: serde_json::Value = serde_json::from_slice(&accept_bytes).unwrap();
        assert_eq!(accept["name"], "Studio Mac");

        // Bidirectional transport messages under hybrid PQ + X25519 keys.
        let mut buf = vec![0u8; MAX_MSG];
        let n = dev_transport
            .write_message(b"\x01hello-engine", &mut buf)
            .unwrap();
        let ct = buf[..n].to_vec();
        let n = transport.read_message(&ct, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x01hello-engine");

        let n = transport
            .write_message(b"\x01hello-device", &mut buf)
            .unwrap();
        let ct = buf[..n].to_vec();
        let n = dev_transport.read_message(&ct, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x01hello-device");
    }
}

#[test]
fn v2_session_handshake_modes_0_and_3() {
    let harness = pq_identity();
    let device = pq_identity();

    for (mode, expected_len) in [(0u8, V2_MIN_MSG1_LEN), (3u8, V2_MIN_MSG1_LEN + 1)] {
        let (init_hs, msg1) = initiator::session_v2(
            &device,
            &harness.public,
            harness.mlkem_public().unwrap(),
            mode,
        )
        .unwrap();
        assert_eq!(msg1.len(), expected_len, "mode {mode} msg1 wire length");

        let Some(Handshake::Session {
            mut transport,
            key,
            msg2,
            mode: got_mode,
            v2,
            ..
        }) = respond(
            &msg1,
            &harness,
            "Studio",
            |k| k == &device.public,
            |_| false,
            |_| None,
        )
        else {
            panic!("expected v2 Handshake::Session for mode {mode}");
        };
        assert!(v2);
        assert_eq!(key, device.public);
        assert_eq!(got_mode, mode);

        let (mut dev_transport, hello_bytes) = initiator::finish(init_hs, &msg2).unwrap();
        let hello: serde_json::Value = serde_json::from_slice(&hello_bytes).unwrap();
        assert_eq!(hello["name"], "Studio");
        assert!(
            hello.get("mlkem_pub").is_none(),
            "v2 SessionHello omits mlkem_pub"
        );

        let mut buf = vec![0u8; MAX_MSG];
        let n = dev_transport.write_message(b"\x01ping", &mut buf).unwrap();
        let ct = buf[..n].to_vec();
        let n = transport.read_message(&ct, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x01ping");

        let n = transport.write_message(b"\x01pong", &mut buf).unwrap();
        let ct = buf[..n].to_vec();
        let n = dev_transport.read_message(&ct, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x01pong");
    }
}

#[test]
fn v2_tampered_ct_fails_handshake() {
    let harness = pq_identity();
    let device = pq_identity();
    let resp_pk = harness.mlkem_public().unwrap();
    let prologue = prologue_v2_for(&harness.public, resp_pk);

    // 1. Session with 1-bit flipped in ML-KEM ciphertext ct:
    //    Initiator keeps the true mlkem_ss; responder decapsulates tampered ct via
    //    FIPS 203 implicit rejection -> different psk2 -> initiator rejects msg2 AEAD.
    let (mut ct, ss) = encapsulate_mlkem(resp_pk).unwrap();
    ct[0] ^= 0x01;
    let psk = derive_session_psk(&ss);
    let mut init_hs = Builder::new(params("IKpsk2").unwrap())
        .local_private_key(&device.private)
        .unwrap()
        .remote_public_key(&harness.public)
        .unwrap()
        .prologue(&prologue)
        .unwrap()
        .psk(2, &psk)
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut payload1 = Vec::with_capacity(1 + MLKEM768_CT_LEN);
    payload1.push(V2_KIND_SESSION);
    payload1.extend_from_slice(&ct);
    let mut msg1 = vec![0u8; MAX_MSG];
    let n = init_hs.write_message(&payload1, &mut msg1).unwrap();
    msg1.truncate(n);

    let Some(Handshake::Session { msg2, .. }) = respond(
        &msg1,
        &harness,
        "Studio",
        |k| k == &device.public,
        |_| false,
        |_| None,
    ) else {
        panic!("responder decapsulates implicitly and replies with msg2 under rejected key");
    };
    assert!(
        initiator::finish(init_hs, &msg2).is_err(),
        "initiator must reject msg2 when ct was tampered"
    );

    // 2. Pairing with 1-bit flipped in ct also fails msg2 AEAD.
    let raw_psk = [0x99u8; 32];
    let (mut ct, ss) = encapsulate_mlkem(resp_pk).unwrap();
    ct[512] ^= 0x80;
    let psk = derive_pair_psk(&raw_psk, &ss);
    let mut init_hs = Builder::new(params("IKpsk2").unwrap())
        .local_private_key(&device.private)
        .unwrap()
        .remote_public_key(&harness.public)
        .unwrap()
        .prologue(&prologue)
        .unwrap()
        .psk(2, &psk)
        .unwrap()
        .build_initiator()
        .unwrap();
    let hello_json = serde_json::to_vec(&PairHello {
        name: "Phone".into(),
        platform: "ios".into(),
        pending: None,
        mlkem_pub: None,
        mldsa_pub: None,
    })
    .unwrap();
    let mut payload1 = Vec::with_capacity(1 + MLKEM768_CT_LEN + hello_json.len());
    payload1.push(V2_KIND_PAIR);
    payload1.extend_from_slice(&ct);
    payload1.extend_from_slice(&hello_json);
    let mut msg1 = vec![0u8; MAX_MSG];
    let n = init_hs.write_message(&payload1, &mut msg1).unwrap();
    msg1.truncate(n);

    let Some(Handshake::Pair { msg2, .. }) = respond(
        &msg1,
        &harness,
        "Studio",
        |_| false,
        |_| false,
        |_| Some(raw_psk),
    ) else {
        panic!("responder replies with msg2 under implicitly-rejected key");
    };
    assert!(
        initiator::finish(init_hs, &msg2).is_err(),
        "initiator must reject pairing msg2 when ct was tampered"
    );

    // 3. Wire tampering on msg1 itself is rejected by conn::respond.
    let (_, mut valid_msg1) = initiator::session_v2(&device, &harness.public, resp_pk, 0).unwrap();
    valid_msg1[100] ^= 0x01;
    assert!(
        respond(
            &valid_msg1,
            &harness,
            "Studio",
            |k| k == &device.public,
            |_| false,
            |_| None
        )
        .is_none()
    );
}

#[test]
fn v2_msg1_rejected_by_v1_only_responder() {
    let harness_pq = pq_identity();
    let harness_v1 = Identity::from_private(harness_pq.private);
    let device = pq_identity();
    let (_, msg1) = initiator::session_v2(
        &device,
        &harness_pq.public,
        harness_pq.mlkem_public().unwrap(),
        0,
    )
    .unwrap();
    assert!(
        respond(
            &msg1,
            &harness_v1,
            "Old",
            |k| k == &device.public,
            |_| false,
            |_| None
        )
        .is_none(),
        "v1-only responder must refuse v2 msg1"
    );
}

#[test]
fn v1_initiator_against_mlkem_responder_receives_mlkem_pub() {
    let harness = pq_identity();
    let device = v1_identity();

    // Link-1 IK session receives SessionHello.mlkem_pub for opportunistic upgrade.
    let (hs, msg1) = initiator::session(&device, &harness.public, 0).unwrap();
    let Some(Handshake::Session {
        mut transport,
        key,
        msg2,
        mode,
        v2,
        ..
    }) = respond(
        &msg1,
        &harness,
        "Upgraded",
        |k| k == &device.public,
        |_| false,
        |_| None,
    )
    else {
        panic!("expected link-1 Handshake::Session");
    };
    assert!(!v2);
    assert_eq!((key, mode), (device.public, 0));
    let (mut dev_transport, hello_bytes) = initiator::finish(hs, &msg2).unwrap();
    let hello: serde_json::Value = serde_json::from_slice(&hello_bytes).unwrap();
    assert_eq!(hello["name"], "Upgraded");
    let advertised = hello["mlkem_pub"]
        .as_str()
        .expect("link-1 SessionHello from ML-KEM responder must include mlkem_pub");
    let decoded =
        decode_mlkem_pub(advertised).expect("advertised mlkem_pub must be valid FIPS 203");
    assert_eq!(&decoded, harness.mlkem_public().unwrap());

    // Transport still works on the link-1 session.
    let mut buf = vec![0u8; MAX_MSG];
    let n = dev_transport.write_message(b"\x01ok", &mut buf).unwrap();
    let ct = buf[..n].to_vec();
    let n = transport.read_message(&ct, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x01ok");

    // Link-1 IKpsk2 pairing against ML-KEM responder also still works.
    let psk = [0x11u8; 32];
    let pair_hello = PairHello {
        name: "Legacy Phone".into(),
        platform: "ios".into(),
        pending: None,
        mlkem_pub: None,
        mldsa_pub: None,
    };
    let (phs, pmsg1) = initiator::pair(&device, &harness.public, &psk, &pair_hello).unwrap();
    let Some(Handshake::Pair { msg2, v2, .. }) = respond(
        &pmsg1,
        &harness,
        "Upgraded",
        |_| false,
        |_| false,
        |_| Some(psk),
    ) else {
        panic!("expected link-1 Handshake::Pair");
    };
    assert!(!v2);
    let (_, accept) = initiator::finish(phs, &msg2).unwrap();
    assert_eq!(accept, br#"{"name":"Upgraded"}"#);
}

/// 241 review fix 4: responder refuses link-1 IK once `v2_confirmed_ms` is set on a device
/// (when the responder has ML-KEM), while an unconfirmed device that already has `mlkem_pub`
/// stored (e.g. paired via `#1`) still gets link-1 + `SessionHello.mlkem_pub`.
#[test]
fn responder_refuses_link1_for_v2_confirmed_device_but_allows_unconfirmed_with_mlkem_pub() {
    let harness = pq_identity();
    let device = pq_identity();

    let mut devices = Devices::empty();
    devices.insert(Row {
        id: device_id(&device.public),
        key: device.public,
        name: "Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 100,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(device.mlkem.as_ref().unwrap().public_b64()),
        v2_confirmed_ms: None,
        mldsa_pub: None,
        v3_confirmed_ms: None,
    });

    // 1. Unconfirmed device with mlkem_pub stored still gets link-1 + SessionHello.mlkem_pub.
    let (hs, msg1) = initiator::session(&device, &harness.public, 0).unwrap();
    let Some(Handshake::Session { msg2, v2, .. }) = respond(
        &msg1,
        &harness,
        "Upgraded",
        |k| devices.by_key(k).is_some(),
        |k| devices.is_v2_confirmed(k),
        |_| None,
    ) else {
        panic!("unconfirmed device with mlkem_pub must still be allowed link-1");
    };
    assert!(!v2);
    let (_, hello_bytes) = initiator::finish(hs, &msg2).unwrap();
    let hello: serde_json::Value = serde_json::from_slice(&hello_bytes).unwrap();
    assert_eq!(
        hello["mlkem_pub"].as_str(),
        Some(harness.mlkem.as_ref().unwrap().public_b64().as_str())
    );

    // 2. Once v2_confirmed_ms is set, link-1 IK is refused (CLOSE 3 path).
    assert!(devices.confirm_v2(&device.public, 200));
    assert!(
        !devices.confirm_v2(&device.public, 300),
        "confirm_v2 writes once"
    );
    assert!(devices.is_v2_confirmed(&device.public));

    let (_, downgrade_msg1) = initiator::session(&device, &harness.public, 0).unwrap();
    assert!(
        respond(
            &downgrade_msg1,
            &harness,
            "Upgraded",
            |k| devices.by_key(k).is_some(),
            |k| devices.is_v2_confirmed(k),
            |_| None,
        )
        .is_none(),
        "v2-confirmed device must be refused on link-1 IK"
    );

    // 3. The v2-confirmed device still succeeds over theuth-link-2.
    let (hs_v2, msg1_v2) =
        initiator::session_v2(&device, &harness.public, harness.mlkem_public().unwrap(), 0)
            .unwrap();
    let Some(Handshake::Session { msg2, v2, .. }) = respond(
        &msg1_v2,
        &harness,
        "Upgraded",
        |k| devices.by_key(k).is_some(),
        |k| devices.is_v2_confirmed(k),
        |_| None,
    ) else {
        panic!("v2-confirmed device must still connect via link-2");
    };
    assert!(v2);
    initiator::finish(hs_v2, &msg2).unwrap();

    // 4. A v1-only responder (identity.mlkem == None) does not refuse link-1.
    let harness_v1 = Identity::from_private(harness.private);
    let (_, msg1_v1_resp) = initiator::session(&device, &harness_v1.public, 0).unwrap();
    assert!(
        respond(
            &msg1_v1_resp,
            &harness_v1,
            "Legacy",
            |k| devices.by_key(k).is_some(),
            |k| devices.is_v2_confirmed(k),
            |_| None,
        )
        .is_some(),
        "v1-only responder must not refuse link-1"
    );
}

#[test]
fn pairing_string_v2_round_trip() {
    let harness = pq_identity();
    let secret = [0xABu8; 32];
    let pk = harness.mlkem_public().unwrap();

    // 4-part engine v2 pairing string.
    let engine_key = pairing::build_v2(
        "wss://relay.example:8443/",
        &harness.public,
        &secret,
        "Sky's Mac",
        None,
        pk,
    );
    assert!(engine_key.starts_with("https://relay.example:8443/link#2."));
    let frag = engine_key.split_once('#').unwrap().1;
    assert_eq!(frag.split('.').count(), 4, "engine v2 has 4 parts");
    let parsed = pairing::parse(&engine_key).unwrap();
    assert_eq!(parsed.version, 2);
    assert_eq!(parsed.relay_host, "relay.example:8443");
    assert!(parsed.secure);
    assert_eq!(parsed.harness_pub, harness.public);
    assert_eq!(parsed.secret, secret);
    assert_eq!(parsed.name, "Sky's Mac");
    assert_eq!(parsed.pending, None);
    assert_eq!(parsed.mlkem_pub.as_ref(), Some(pk));

    // Bare v2 fragment without URL.
    let bare = pairing::parse(frag).unwrap();
    assert_eq!(bare.version, 2);
    assert_eq!(bare.relay_host, "");
    assert!(bare.secure);
    assert_eq!(bare.mlkem_pub.as_ref(), Some(pk));

    // 5-part mesh v2 pairing string.
    let mesh_key = pairing::build_v2(
        "ws://127.0.0.1:8787",
        &harness.public,
        &secret,
        "Work Mesh",
        Some("AbC-_123"),
        pk,
    );
    assert!(mesh_key.starts_with("http://127.0.0.1:8787/link#2."));
    let mesh_frag = mesh_key.split_once('#').unwrap().1;
    assert_eq!(mesh_frag.split('.').count(), 5, "mesh v2 has 5 parts");
    let parsed_mesh = pairing::parse(&mesh_key).unwrap();
    assert_eq!(parsed_mesh.version, 2);
    assert!(!parsed_mesh.secure);
    assert_eq!(parsed_mesh.pending.as_deref(), Some("AbC-_123"));
    assert_eq!(parsed_mesh.mlkem_pub.as_ref(), Some(pk));

    // Pending::new_for emits v2 when identity has ML-KEM, v1 otherwise.
    let p_v2 = Pending::new_for("wss://relay.example", &harness, "Mac");
    assert_eq!(pairing::parse(&p_v2.key).unwrap().version, 2);
    let p_v1 = Pending::new_for("wss://relay.example", &v1_identity(), "Old");
    assert_eq!(pairing::parse(&p_v1.key).unwrap().version, 1);

    // QR renders a dense v2 pairing string cleanly under EcLevel::L.
    let rendered = link::qr(&mesh_key);
    assert!(
        !rendered.starts_with("(qr unavailable"),
        "v2 QR must render with EcLevel::L: {rendered}"
    );

    // Reject malformed v2 strings.
    let mut bad_pk = [0xFFu8; MLKEM768_PK_LEN];
    bad_pk[0] = 0xFF;
    let bad_pk_str = pairing::build_v2(
        "wss://relay.example",
        &harness.public,
        &secret,
        "Bad",
        None,
        &bad_pk,
    );
    assert!(
        pairing::parse(&bad_pk_str).is_none(),
        "invalid FIPS 203 ML-KEM key must be rejected"
    );
    assert!(
        pairing::parse(&format!("{mesh_frag}.extra")).is_none(),
        "6-part v2 rejected"
    );
    let empty_pending = format!(
        "2.{}.{}.{}.{}",
        b64(&[0u8; 64]),
        b64(b"Mac"),
        b64(b""),
        b64(pk)
    );
    assert!(
        pairing::parse(&empty_pending).is_none(),
        "empty pending_id in 5-part v2 rejected"
    );
    assert!(pairing::parse("3.abc.def.ghi").is_none());
}

#[test]
fn identity_mlkem_persists_across_reload_and_upgrades_v1_dir() {
    let dir = tempfile::tempdir().unwrap();

    // Fresh directory: creates both identity (32B) and identity.mlkem (64B).
    let a = Identity::load_or_create(dir.path()).unwrap();
    assert!(a.mlkem.is_some());
    assert_eq!(
        std::fs::read(dir.path().join("identity")).unwrap().len(),
        32
    );
    assert_eq!(
        std::fs::read(dir.path().join("identity.mlkem"))
            .unwrap()
            .len(),
        MLKEM768_SEED_LEN
    );
    let b = Identity::load_or_create(dir.path()).unwrap();
    assert_eq!(a.private, b.private);
    assert_eq!(a.public, b.public);
    assert_eq!(a.mlkem_public(), b.mlkem_public());
    assert_eq!(a.mlkem_seed(), b.mlkem_seed());

    // Pre-existing v1 install (only 32-byte `identity` exists): preserves X25519 key,
    // lazily creates `identity.mlkem`, and reloads identically.
    let legacy_dir = tempfile::tempdir().unwrap();
    let legacy_priv = clamp_x25519([0x33u8; 32]);
    std::fs::write(legacy_dir.path().join("identity"), legacy_priv).unwrap();
    let upgraded1 = Identity::load_or_create(legacy_dir.path()).unwrap();
    assert_eq!(upgraded1.private, legacy_priv);
    assert!(upgraded1.mlkem.is_some());
    assert_eq!(
        std::fs::read(legacy_dir.path().join("identity")).unwrap(),
        legacy_priv,
        "existing 32-byte identity must remain untouched"
    );
    let upgraded2 = Identity::load_or_create(legacy_dir.path()).unwrap();
    assert_eq!(upgraded1.mlkem_public(), upgraded2.mlkem_public());
}

#[tokio::test]
async fn devices_store_persists_mlkem_pub_and_v2_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join(DB)).await.unwrap();
    let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    engine
        .attach(store.pool(), link::store::TABLES)
        .await
        .unwrap();

    let key = [7u8; 32];
    let pk_b64 = MlKemIdentity::generate().public_b64();
    let row = Row {
        id: device_id(&key),
        key,
        name: "PQ Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 100,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(pk_b64.clone()),
        v2_confirmed_ms: None,
        mldsa_pub: None,
        v3_confirmed_ms: None,
    };
    store
        .apply(&Op::PutDevice(Box::new(row.clone())))
        .await
        .unwrap();
    let devices = Devices::open(store.clone()).await;
    let loaded = devices.by_id(&row.id).unwrap();
    assert_eq!(loaded.mlkem_pub.as_deref(), Some(pk_b64.as_str()));
    assert_eq!(loaded.v2_confirmed_ms, None);
    assert!(!devices.is_v2_confirmed(&key));

    // ConfirmV2 sets v2_confirmed_ms once and persists across reopen.
    store
        .apply(&Op::ConfirmV2 {
            id: row.id.clone(),
            at_ms: 500,
        })
        .await
        .unwrap();
    store
        .apply(&Op::ConfirmV2 {
            id: row.id.clone(),
            at_ms: 999,
        })
        .await
        .unwrap();
    let devices2 = Devices::open(store.clone()).await;
    assert_eq!(devices2.by_id(&row.id).unwrap().v2_confirmed_ms, Some(500));
    assert!(devices2.is_v2_confirmed(&key));
}

#[tokio::test]
async fn uplink_negotiates_v2_nkpsk2_and_falls_back_to_v1() {
    let identity = pq_identity();

    // 1. Upgraded relay selecting `theuth-link-2`: pre-HELLO + NKpsk2.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let expected_pub = identity.public;
    let expected_mlkem = *identity.mlkem_public().unwrap();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<(String, u8)>();

    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut offered = String::new();
        #[allow(clippy::result_large_err)]
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut res: tokio_tungstenite::tungstenite::handshake::server::Response| {
                offered = req
                    .headers()
                    .get("Sec-WebSocket-Protocol")
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                res.headers_mut()
                    .insert("Sec-WebSocket-Protocol", PROTOCOL_V2.parse().unwrap());
                Ok(res)
            },
        )
        .await
        .unwrap();

        // Receive Engine -> Relay pre-HELLO: 0x02 ‖ mlkem_pub[1184]
        let Some(Ok(Message::Binary(b))) = ws.next().await else {
            panic!("expected pre-HELLO");
        };
        let (OP_HELLO, 0, pre) = parse(&b).unwrap() else {
            panic!("expected OP_HELLO conn=0");
        };
        assert_eq!(pre.len(), 1 + MLKEM768_PK_LEN);
        assert_eq!(pre[0], 0x02);
        let pk: [u8; MLKEM768_PK_LEN] = pre[1..].try_into().unwrap();
        assert_eq!(pk, expected_mlkem);

        let (ct, ss) = encapsulate_mlkem(&pk).unwrap();
        let psk = derive_uplink_psk(&ss);
        let prologue = prologue_v2_for(&expected_pub, &pk);
        let mut hs = Builder::new(params("NKpsk2").unwrap())
            .remote_public_key(&expected_pub)
            .unwrap()
            .prologue(&prologue)
            .unwrap()
            .psk(2, &psk)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut payload1 = Vec::with_capacity(MLKEM768_CT_LEN + 1);
        payload1.extend_from_slice(&ct);
        payload1.push(CAP_PUSH);
        let mut buf = vec![0u8; 2048];
        let n = hs.write_message(&payload1, &mut buf).unwrap();
        ws.send(frame(OP_HELLO, 0, &buf[..n])).await.unwrap();

        let Some(Ok(Message::Binary(b))) = ws.next().await else {
            panic!("expected NKpsk2 msg2");
        };
        let (OP_HELLO, 0, msg2) = parse(&b).unwrap() else {
            panic!("expected OP_HELLO conn=0 msg2");
        };
        let n = hs.read_message(&msg2, &mut buf).unwrap();
        assert!(hs.is_handshake_finished());
        assert_eq!(&buf[..n], &[CAP_PUSH_GONE]);
        let _ = done_tx.send((offered, buf[0]));
        std::future::pending::<()>().await;
    });

    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(
        runtime::Runtime::new(Default::default(), dir.path().to_path_buf()),
        State {
            cfg: LinkConfig {
                relay: format!("ws://{addr}"),
                ..LinkConfig::default()
            },
            hostname: "pq-test".into(),
            identity: Some(identity.clone()),
            devices: Devices::empty(),
            pairing: None,
            pending: link::devices::Pending::new(None, None),
            mesh_identity: None,
            mesh: None,
            connected: false,
            conns: Default::default(),
            mesh_conns: Default::default(),
            uplink: None,
            mesh_uplink: None,
            mesh_uplink_gen: 0,
            guests: Default::default(),
        },
    );
    let cancel = CancellationToken::new();
    let task = tokio::spawn(supervise(ctx.clone(), cancel.clone()));
    let (offered, engine_caps) = tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(offered, SUBPROTOCOLS);
    assert_eq!(engine_caps, CAP_PUSH_GONE);
    for _ in 0..100 {
        if ctx.lock().connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ctx.lock().connected);
    assert_eq!(ctx.lock().uplink.as_ref().unwrap().caps, CAP_PUSH);
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), task).await;

    // 2. Unupgraded relay selecting `theuth-link-1`: engine falls back to NK cleanly.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let v1_prologue = identity.prologue();
    let (v1_tx, v1_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut res: tokio_tungstenite::tungstenite::handshake::server::Response| {
                res.headers_mut()
                    .insert("Sec-WebSocket-Protocol", PROTOCOL.parse().unwrap());
                Ok(res)
            },
        )
        .await
        .unwrap();
        let mut hs = Builder::new(params("NK").unwrap())
            .remote_public_key(&expected_pub)
            .unwrap()
            .prologue(&v1_prologue)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut buf = vec![0u8; 256];
        let n = hs.write_message(&[CAP_PUSH], &mut buf).unwrap();
        ws.send(frame(OP_HELLO, 0, &buf[..n])).await.unwrap();
        let Some(Ok(Message::Binary(b))) = ws.next().await else {
            panic!("expected NK msg2");
        };
        let (OP_HELLO, 0, msg2) = parse(&b).unwrap() else {
            panic!("expected OP_HELLO");
        };
        let n = hs.read_message(&msg2, &mut buf).unwrap();
        assert_eq!(&buf[..n], &[CAP_PUSH_GONE]);
        let _ = v1_tx.send(());
        std::future::pending::<()>().await;
    });

    let ctx2 = Ctx::new(
        runtime::Runtime::new(Default::default(), dir.path().to_path_buf()),
        State {
            cfg: LinkConfig {
                relay: format!("ws://{addr}"),
                ..LinkConfig::default()
            },
            hostname: "pq-test".into(),
            identity: Some(identity),
            devices: Devices::empty(),
            pairing: None,
            pending: link::devices::Pending::new(None, None),
            mesh_identity: None,
            mesh: None,
            connected: false,
            conns: Default::default(),
            mesh_conns: Default::default(),
            uplink: None,
            mesh_uplink: None,
            mesh_uplink_gen: 0,
            guests: Default::default(),
        },
    );
    let cancel2 = CancellationToken::new();
    let task2 = tokio::spawn(supervise(ctx2.clone(), cancel2.clone()));
    tokio::time::timeout(Duration::from_secs(5), v1_rx)
        .await
        .unwrap()
        .unwrap();
    cancel2.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), task2).await;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HandshakeVector {
    msg1: String,
    msg2: String,
    handshake_hash: String,
    init_to_resp_pt: String,
    init_to_resp_ct: String,
    resp_to_init_pt: String,
    resp_to_init_ct: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Link2Vectors {
    protocol_v2: String,
    resp_x25519_priv: String,
    resp_x25519_pub: String,
    resp_id: String,
    resp_mlkem_seed: String,
    resp_mlkem_pub: String,
    init_x25519_priv: String,
    init_x25519_pub: String,
    init_x25519_eph: String,
    resp_x25519_eph: String,
    m: String,
    ct: String,
    mlkem_ss: String,
    prologue_v2: String,
    pairing_psk: String,
    pending_id: String,
    device_name: String,
    device_platform: String,
    harness_name: String,
    session_version: String,
    handshake_psk_session: String,
    handshake_psk_pair: String,
    handshake_psk_uplink: String,
    pairing_string_engine: String,
    pairing_string_mesh: String,
    pair_hello_json: String,
    pair_accept_json: String,
    session_hello_json: String,
    pair: HandshakeVector,
    session_mode0: HandshakeVector,
    session_mode3: HandshakeVector,
}

struct DeterministicKeys<'a> {
    init_priv: &'a [u8; 32],
    init_eph: &'a [u8; 32],
    resp_priv: &'a [u8; 32],
    resp_pub: &'a [u8; 32],
    resp_eph: &'a [u8; 32],
    prologue: &'a [u8],
}

fn run_deterministic_ikpsk2(
    keys: &DeterministicKeys<'_>,
    psk: &[u8; 32],
    payload1: &[u8],
    payload2: &[u8],
) -> HandshakeVector {
    let mut init_hs = Builder::new(params("IKpsk2").unwrap())
        .local_private_key(keys.init_priv)
        .unwrap()
        .remote_public_key(keys.resp_pub)
        .unwrap()
        .fixed_ephemeral_key_for_testing_only(keys.init_eph)
        .prologue(keys.prologue)
        .unwrap()
        .psk(2, psk)
        .unwrap()
        .build_initiator()
        .unwrap();

    let mut msg1 = vec![0u8; MAX_MSG];
    let n1 = init_hs.write_message(payload1, &mut msg1).unwrap();
    msg1.truncate(n1);

    let mut resp_hs = Builder::new(params("IKpsk2").unwrap())
        .local_private_key(keys.resp_priv)
        .unwrap()
        .fixed_ephemeral_key_for_testing_only(keys.resp_eph)
        .prologue(keys.prologue)
        .unwrap()
        .psk(2, &[0u8; 32])
        .unwrap()
        .build_responder()
        .unwrap();
    let mut got_p1 = vec![0u8; MAX_MSG];
    let gn1 = resp_hs.read_message(&msg1, &mut got_p1).unwrap();
    assert_eq!(&got_p1[..gn1], payload1);

    resp_hs.set_psk(2, psk).unwrap();
    let mut msg2 = vec![0u8; MAX_MSG];
    let n2 = resp_hs.write_message(payload2, &mut msg2).unwrap();
    msg2.truncate(n2);

    let mut got_p2 = vec![0u8; MAX_MSG];
    let gn2 = init_hs.read_message(&msg2, &mut got_p2).unwrap();
    assert_eq!(&got_p2[..gn2], payload2);

    let hash_init = init_hs.get_handshake_hash().to_vec();
    let hash_resp = resp_hs.get_handshake_hash().to_vec();
    assert_eq!(hash_init, hash_resp);

    let mut init_t = init_hs.into_transport_mode().unwrap();
    let mut resp_t = resp_hs.into_transport_mode().unwrap();

    let init_to_resp_pt = b"\x01{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"info\"}";
    let resp_to_init_pt = b"\x01{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}";

    let mut buf = vec![0u8; MAX_MSG];
    let c1n = init_t.write_message(init_to_resp_pt, &mut buf).unwrap();
    let init_to_resp_ct = buf[..c1n].to_vec();
    let d1n = resp_t.read_message(&init_to_resp_ct, &mut buf).unwrap();
    assert_eq!(&buf[..d1n], init_to_resp_pt);

    let c2n = resp_t.write_message(resp_to_init_pt, &mut buf).unwrap();
    let resp_to_init_ct = buf[..c2n].to_vec();
    let d2n = init_t.read_message(&resp_to_init_ct, &mut buf).unwrap();
    assert_eq!(&buf[..d2n], resp_to_init_pt);

    HandshakeVector {
        msg1: hex::encode(&msg1),
        msg2: hex::encode(&msg2),
        handshake_hash: hex::encode(&hash_init),
        init_to_resp_pt: hex::encode(init_to_resp_pt),
        init_to_resp_ct: hex::encode(&init_to_resp_ct),
        resp_to_init_pt: hex::encode(resp_to_init_pt),
        resp_to_init_ct: hex::encode(&resp_to_init_ct),
    }
}

fn generate_vectors() -> Link2Vectors {
    let resp_x25519_priv = clamp_x25519(std::array::from_fn(|i| 0x10u8.wrapping_add(i as u8)));
    let init_x25519_priv = clamp_x25519(std::array::from_fn(|i| 0x40u8.wrapping_add(i as u8)));
    let init_x25519_eph = clamp_x25519(std::array::from_fn(|i| 0x70u8.wrapping_add(i as u8)));
    let resp_x25519_eph = clamp_x25519(std::array::from_fn(|i| 0xA0u8.wrapping_add(i as u8)));
    let resp_mlkem_seed: [u8; MLKEM768_SEED_LEN] =
        std::array::from_fn(|i| 0x01u8.wrapping_add(i as u8));
    let m: [u8; 32] = std::array::from_fn(|i| 0xC0u8.wrapping_add(i as u8));
    let pairing_psk: [u8; 32] = std::array::from_fn(|i| 0x55u8.wrapping_add(i as u8));

    let resp = Identity::from_private_and_mlkem(resp_x25519_priv, &resp_mlkem_seed);
    let init = Identity::from_private(init_x25519_priv);
    let resp_mlkem_pub = *resp.mlkem_public().unwrap();

    let (ct, mlkem_ss) = encapsulate_mlkem_deterministic(&resp_mlkem_pub, &m).unwrap();
    let decapped = resp.mlkem.as_ref().unwrap().decapsulate(&ct);
    assert_eq!(*mlkem_ss, *decapped);

    let prologue_v2 = prologue_v2_for(&resp.public, &resp_mlkem_pub);
    assert_eq!(prologue_v2, resp.prologue_v2().unwrap());

    let handshake_psk_session = derive_session_psk(&mlkem_ss);
    let handshake_psk_pair = derive_pair_psk(&pairing_psk, &mlkem_ss);
    let handshake_psk_uplink = derive_uplink_psk(&mlkem_ss);

    let pending_id = "pending-vector-01".to_owned();
    let device_name = "Vector Phone".to_owned();
    let device_platform = "ios".to_owned();
    let harness_name = "Vector Mac".to_owned();
    let session_version = "0.0.0-vector".to_owned();

    let pairing_string_engine = pairing::build_v2(
        "wss://relay.example",
        &resp.public,
        &pairing_psk,
        &harness_name,
        None,
        &resp_mlkem_pub,
    );
    let pairing_string_mesh = pairing::build_v2(
        "wss://relay.example",
        &resp.public,
        &pairing_psk,
        &harness_name,
        Some(&pending_id),
        &resp_mlkem_pub,
    );

    let pair_hello = PairHello {
        name: device_name.clone(),
        platform: device_platform.clone(),
        pending: Some(pending_id.clone()),
        mlkem_pub: None,
        mldsa_pub: None,
    };
    let pair_hello_json = serde_json::to_string(&pair_hello).unwrap();
    let pair_accept_json = format!(r#"{{"name":"{harness_name}"}}"#);
    let session_hello_json =
        format!(r#"{{"name":"{harness_name}","version":"{session_version}"}}"#);

    let keys = DeterministicKeys {
        init_priv: &init.private,
        init_eph: &init_x25519_eph,
        resp_priv: &resp.private,
        resp_pub: &resp.public,
        resp_eph: &resp_x25519_eph,
        prologue: &prologue_v2,
    };

    let mut pair_p1 = Vec::with_capacity(1 + MLKEM768_CT_LEN + pair_hello_json.len());
    pair_p1.push(V2_KIND_PAIR);
    pair_p1.extend_from_slice(&ct);
    pair_p1.extend_from_slice(pair_hello_json.as_bytes());

    let pair = run_deterministic_ikpsk2(
        &keys,
        &handshake_psk_pair,
        &pair_p1,
        pair_accept_json.as_bytes(),
    );

    let mut sess0_p1 = Vec::with_capacity(1 + MLKEM768_CT_LEN);
    sess0_p1.push(V2_KIND_SESSION);
    sess0_p1.extend_from_slice(&ct);
    let session_mode0 = run_deterministic_ikpsk2(
        &keys,
        &handshake_psk_session,
        &sess0_p1,
        session_hello_json.as_bytes(),
    );
    assert_eq!(session_mode0.msg1.len() / 2, V2_MIN_MSG1_LEN);

    let mut sess3_p1 = Vec::with_capacity(1 + MLKEM768_CT_LEN + 1);
    sess3_p1.push(V2_KIND_SESSION);
    sess3_p1.extend_from_slice(&ct);
    sess3_p1.push(3u8);
    let session_mode3 = run_deterministic_ikpsk2(
        &keys,
        &handshake_psk_session,
        &sess3_p1,
        session_hello_json.as_bytes(),
    );
    assert_eq!(session_mode3.msg1.len() / 2, V2_MIN_MSG1_LEN + 1);

    Link2Vectors {
        protocol_v2: PROTOCOL_V2.to_owned(),
        resp_x25519_priv: hex::encode(resp_x25519_priv),
        resp_x25519_pub: hex::encode(resp.public),
        resp_id: resp.id,
        resp_mlkem_seed: hex::encode(resp_mlkem_seed),
        resp_mlkem_pub: hex::encode(resp_mlkem_pub),
        init_x25519_priv: hex::encode(init_x25519_priv),
        init_x25519_pub: hex::encode(init.public),
        init_x25519_eph: hex::encode(init_x25519_eph),
        resp_x25519_eph: hex::encode(resp_x25519_eph),
        m: hex::encode(m),
        ct: hex::encode(ct),
        mlkem_ss: hex::encode(*mlkem_ss),
        prologue_v2: hex::encode(prologue_v2),
        pairing_psk: hex::encode(pairing_psk),
        pending_id,
        device_name,
        device_platform,
        harness_name,
        session_version,
        handshake_psk_session: hex::encode(*handshake_psk_session),
        handshake_psk_pair: hex::encode(*handshake_psk_pair),
        handshake_psk_uplink: hex::encode(*handshake_psk_uplink),
        pairing_string_engine,
        pairing_string_mesh,
        pair_hello_json,
        pair_accept_json,
        session_hello_json,
        pair,
        session_mode0,
        session_mode3,
    }
}

#[test]
fn link2_deterministic_vectors_match_fixture() {
    let generated = generate_vectors();
    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("link2_vectors.json");

    if std::env::var("LINK2_VECTORS_WRITE").as_deref() == Ok("1") {
        std::fs::create_dir_all(fixture_path.parent().unwrap()).unwrap();
        let json = serde_json::to_string_pretty(&generated).unwrap() + "\n";
        std::fs::write(&fixture_path, json).unwrap();
    }

    let raw = std::fs::read_to_string(&fixture_path).unwrap_or_else(|e| {
        panic!(
            "failed to read {}: {e} (run with LINK2_VECTORS_WRITE=1 to generate)",
            fixture_path.display()
        )
    });
    let checked_in: Link2Vectors = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        generated, checked_in,
        "link2_vectors.json drifted (re-run with LINK2_VECTORS_WRITE=1 if intentional)"
    );
}
