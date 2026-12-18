//! `theuth-link-3` (design 241) post-quantum hybrid confidentiality + ML-DSA-65 authentication
//! integration tests and deterministic cross-language interop vector fixture.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use link::conn::{
    Conn, DeviceAuthPolicy, Handshake, MAX_MSG, PairHello, V2_KIND_PAIR, V2_KIND_SESSION,
    V2_MIN_MSG1_LEN, respond_with_policy, run, run_mesh, split,
};
use link::devices::{Devices, Pending as PendingRows, Row, device_id};
use link::identity::{
    AUTH_FLAG_PK, AUTH_VERSION_V3, DEVICE_AUTH_TAG_V3, ENGINE_AUTH_TAG_V3, Identity,
    MLDSA65_PK_LEN, MLDSA65_SEED_LEN, MLDSA65_SIG_LEN, MLKEM768_CT_LEN, MLKEM768_SEED_LEN,
    MlDsaIdentity, PROTOCOL_V3, b64, decode_auth_frame, decode_mldsa_pub, derive_pair_psk_v3,
    derive_session_psk_v3, encapsulate_mlkem_deterministic, encode_auth_frame, mldsa_pub_hash,
    params, prologue_v3_for, verify_mldsa_tagged,
};
use link::initiator;
use link::pairing::{self, Pending};
use link::state::{ConnHandle, Ctx, State};
use link::store::{DB, Op, Store};
use link::types::{LinkConfig, SetDispatch};
use link::uplink::{CLOSE_REFUSED, OP_CLOSE, OP_DATA, parse};
use serde::{Deserialize, Serialize};
use snow::Builder;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

fn pq3_identity() -> Identity {
    let kp = Builder::new(params("IK").unwrap())
        .generate_keypair()
        .unwrap();
    let priv_key: [u8; 32] = kp.private.as_slice().try_into().unwrap();
    let mut mlkem_seed = [0u8; MLKEM768_SEED_LEN];
    rand::fill(&mut mlkem_seed);
    let mut mldsa_seed = [0u8; MLDSA65_SEED_LEN];
    rand::fill(&mut mldsa_seed);
    Identity::from_private_and_pq(priv_key, &mlkem_seed, &mldsa_seed)
}

fn pq2_identity() -> Identity {
    let kp = Builder::new(params("IK").unwrap())
        .generate_keypair()
        .unwrap();
    let priv_key: [u8; 32] = kp.private.as_slice().try_into().unwrap();
    let mut mlkem_seed = [0u8; MLKEM768_SEED_LEN];
    rand::fill(&mut mlkem_seed);
    Identity::from_private_and_mlkem(priv_key, &mlkem_seed)
}

fn clamp_x25519(mut k: [u8; 32]) -> [u8; 32] {
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    k
}

fn test_ctx(
    dir: &std::path::Path,
    engine: Identity,
    mesh: Option<Identity>,
    devices: Devices,
    pending: PendingRows,
) -> (Arc<Ctx>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let ctx = Ctx::new(
        runtime::Runtime::new(Default::default(), dir.to_path_buf()),
        State {
            cfg: LinkConfig {
                enabled: true,
                relay: "wss://relay.example".into(),
                ..LinkConfig::default()
            },
            hostname: "v3-engine".into(),
            identity: Some(engine),
            devices,
            pairing: None,
            pending,
            mesh_identity: mesh,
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
    let mut module = jsonrpsee::RpcModule::new(calls.clone());
    module
        .register_method("info", |_, ctx, _| {
            ctx.fetch_add(1, Ordering::SeqCst);
            serde_json::json!({ "platform": "macos", "version": "2.22.2" })
        })
        .unwrap();
    ctx.set_dispatch(SetDispatch {
        methods: module.into(),
        acp: Arc::new(|_, _| Box::pin(async {})),
    });
    (ctx, calls)
}

struct LiveConn {
    in_tx: mpsc::Sender<Bytes>,
    out_rx: mpsc::Receiver<Message>,
    cancel: CancellationToken,
}

impl LiveConn {
    fn spawn_engine(ctx: &Arc<Ctx>, id: u32) -> Self {
        let (in_tx, in_rx) = mpsc::channel(32);
        let (out_tx, out_rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        ctx.lock().conns.insert(
            id,
            ConnHandle {
                device: None,
                pending_key: None,
                inbound: in_tx.clone(),
                cancel: cancel.clone(),
            },
        );
        tokio::spawn(run(Conn {
            ctx: ctx.clone(),
            id,
            inbound: in_rx,
            out: out_tx,
            cancel: cancel.clone(),
        }));
        Self {
            in_tx,
            out_rx,
            cancel,
        }
    }

    fn spawn_mesh(ctx: &Arc<Ctx>, id: u32) -> Self {
        let (in_tx, in_rx) = mpsc::channel(32);
        let (out_tx, out_rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        ctx.lock().mesh_conns.insert(
            id,
            ConnHandle {
                device: None,
                pending_key: None,
                inbound: in_tx.clone(),
                cancel: cancel.clone(),
            },
        );
        tokio::spawn(run_mesh(Conn {
            ctx: ctx.clone(),
            id,
            inbound: in_rx,
            out: out_tx,
            cancel: cancel.clone(),
        }));
        Self {
            in_tx,
            out_rx,
            cancel,
        }
    }

    async fn send(&self, data: Vec<u8>) {
        self.in_tx.send(Bytes::from(data)).await.unwrap();
    }

    async fn recv_frame(&mut self) -> (u8, u32, Bytes) {
        let msg = tokio::time::timeout(Duration::from_secs(5), self.out_rx.recv())
            .await
            .expect("frame timeout")
            .expect("conn closed unexpectedly");
        let Message::Binary(b) = msg else {
            panic!("expected binary frame");
        };
        parse(&b).expect("valid uplink frame")
    }
}

async fn send_app_record(live: &LiveConn, transport: &mut snow::TransportState, body: &[u8]) {
    let mut buf = vec![0u8; MAX_MSG];
    for rec in split(body) {
        let n = transport.write_message(&rec, &mut buf).unwrap();
        live.send(buf[..n].to_vec()).await;
    }
}

async fn recv_app_json(
    live: &mut LiveConn,
    transport: &mut snow::TransportState,
) -> serde_json::Value {
    let (op, _, ct) = live.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let mut buf = vec![0u8; MAX_MSG];
    let n = transport.read_message(&ct, &mut buf).unwrap();
    assert_eq!(buf[0], 1, "FIN record");
    serde_json::from_slice(&buf[1..n]).unwrap()
}

#[tokio::test]
async fn v3_pairing_engine_and_mesh_live_conn() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(
        secrets::Vault::open(dir.path(), secrets::KeyStore::File)
            .await
            .unwrap(),
    );
    let store = Store::open(&dir.path().join(DB)).await.unwrap();
    let engine = pq3_identity();
    let mesh = pq3_identity();
    let device1 = pq3_identity();
    let device2 = pq3_identity();

    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        Some(mesh.clone()),
        Devices::open(store.clone()).await,
        PendingRows::new(Some(store.clone()), Some(vault.clone())),
    );

    // 1. Engine v3 pairing (#3., 5 parts).
    let pending = Pending::new_for("wss://relay.example", &engine, "Studio Mac");
    let parsed = pairing::parse(&pending.key).expect("valid #3. pairing string");
    assert_eq!(parsed.version, 3);
    assert_eq!(parsed.pending, None);
    assert_eq!(parsed.mlkem_pub.as_ref(), engine.mlkem_public());
    assert_eq!(parsed.mldsa_hash, engine.mldsa_hash());
    ctx.lock().pairing = Some(pending.clone());

    // Missing PairHello.mldsa_pub is refused without consuming pairing.
    let bad_hello = PairHello {
        name: "Bad Phone".into(),
        platform: "ios".into(),
        pending: None,
        mlkem_pub: Some(device1.mlkem.as_ref().unwrap().public_b64()),
        mldsa_pub: None,
    };
    assert!(
        initiator::pair_v3(
            &device1,
            &parsed.harness_pub,
            parsed.mlkem_pub.as_ref().unwrap(),
            parsed.mldsa_hash.as_ref().unwrap(),
            &parsed.secret,
            &bad_hello,
        )
        .is_err()
    );
    // Construct a raw v3 pairing msg1 omitting mldsa_pub to verify responder also rejects it.
    {
        let (ct, ss) =
            link::identity::encapsulate_mlkem(parsed.mlkem_pub.as_ref().unwrap()).unwrap();
        let psk2 = derive_pair_psk_v3(&parsed.secret, &ss);
        let pro = prologue_v3_for(
            &parsed.harness_pub,
            parsed.mlkem_pub.as_ref().unwrap(),
            parsed.mldsa_hash.as_ref().unwrap(),
        );
        let mut hs = Builder::new(params("IKpsk2").unwrap())
            .local_private_key(&device1.private)
            .unwrap()
            .remote_public_key(&parsed.harness_pub)
            .unwrap()
            .prologue(&pro)
            .unwrap()
            .psk(2, &psk2)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut p1 = vec![V2_KIND_PAIR];
        p1.extend_from_slice(&ct);
        p1.extend_from_slice(&serde_json::to_vec(&bad_hello).unwrap());
        let mut m1 = vec![0u8; MAX_MSG];
        let n = hs.write_message(&p1, &mut m1).unwrap();
        m1.truncate(n);

        let mut bad_live = LiveConn::spawn_engine(&ctx, 100);
        bad_live.send(m1).await;
        assert_eq!(
            bad_live.recv_frame().await,
            (OP_CLOSE, 100, Bytes::from_static(&[CLOSE_REFUSED]))
        );
        assert!(ctx.lock().pairing.is_some(), "pairing not consumed");
    }

    // Valid engine v3 pairing.
    let hello1 = PairHello {
        name: "iPhone 16".into(),
        platform: "ios".into(),
        pending: None,
        mlkem_pub: Some(device1.mlkem.as_ref().unwrap().public_b64()),
        mldsa_pub: Some(device1.mldsa.as_ref().unwrap().public_b64()),
    };
    let (hs1, msg1) = initiator::pair_v3(
        &device1,
        &parsed.harness_pub,
        parsed.mlkem_pub.as_ref().unwrap(),
        parsed.mldsa_hash.as_ref().unwrap(),
        &parsed.secret,
        &hello1,
    )
    .unwrap();
    let mut live1 = LiveConn::spawn_engine(&ctx, 1);
    live1.send(msg1).await;

    // Receive msg2 + EngineAuth (PK_PRESENT=1, 5279B encrypted) back-to-back in Flight 2.
    let (op, _, msg2) = live1.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut dev1_t, accept_bytes, h1) = initiator::finish_with_hash(hs1, &msg2).unwrap();
    let accept: serde_json::Value = serde_json::from_slice(&accept_bytes).unwrap();
    assert_eq!(accept["name"], "v3-engine");

    let (op, _, eng_auth_ct) = live1.recv_frame().await;
    assert_eq!(op, OP_DATA);
    assert_eq!(
        eng_auth_ct.len(),
        5279,
        "EngineAuth PK_PRESENT=1 encrypted size"
    );
    let got_engine_pk = initiator::verify_engine_auth_pair(
        &mut dev1_t,
        &eng_auth_ct,
        parsed.mldsa_hash.as_ref().unwrap(),
        &h1,
    )
    .unwrap();
    assert_eq!(&got_engine_pk, engine.mldsa_public().unwrap());

    // Device sends DeviceAuth (PK_PRESENT=0, 3327B encrypted) + pipelines `info` (nonce 1).
    let dev_auth_ct = initiator::write_device_auth(&mut dev1_t, &device1, &h1, false).unwrap();
    assert_eq!(
        dev_auth_ct.len(),
        3327,
        "DeviceAuth PK_PRESENT=0 encrypted size"
    );
    live1.send(dev_auth_ct).await;
    send_app_record(
        &live1,
        &mut dev1_t,
        br#"{"jsonrpc":"2.0","id":1,"method":"info","params":[]}"#,
    )
    .await;

    let resp = recv_app_json(&mut live1, &mut dev1_t).await;
    assert_eq!(resp["result"]["platform"], "macos");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    {
        let st = ctx.lock();
        let row = st
            .devices
            .by_key(&device1.public)
            .expect("device1 enrolled");
        assert_eq!(
            row.mldsa_pub.as_deref(),
            Some(device1.mldsa.as_ref().unwrap().public_b64().as_str())
        );
        assert!(row.v2_confirmed_ms.is_some());
        assert!(row.v3_confirmed_ms.is_some());
        assert!(st.online(&device1.public));
    }
    live1.cancel.cancel();

    // 2. Mesh v3 pairing (#3., 6 parts).
    let (pending_id, mesh_psk, _) = ctx.lock().pending.create("Mesh").unwrap();
    let mesh_str = pairing::build_v3(
        "wss://relay.example",
        &mesh.public,
        &mesh_psk,
        "Work Mesh",
        Some(&pending_id),
        mesh.mlkem_public().unwrap(),
        &mesh.mldsa_hash().unwrap(),
    );
    let parsed_mesh = pairing::parse(&mesh_str).unwrap();
    assert_eq!(parsed_mesh.version, 3);
    assert_eq!(parsed_mesh.pending.as_deref(), Some(pending_id.as_str()));

    let hello2 = PairHello {
        name: "iPad Pro".into(),
        platform: "ios".into(),
        pending: Some(pending_id),
        mlkem_pub: Some(device2.mlkem.as_ref().unwrap().public_b64()),
        mldsa_pub: Some(device2.mldsa.as_ref().unwrap().public_b64()),
    };
    let (hs2, msg1_m) = initiator::pair_v3(
        &device2,
        &parsed_mesh.harness_pub,
        parsed_mesh.mlkem_pub.as_ref().unwrap(),
        parsed_mesh.mldsa_hash.as_ref().unwrap(),
        &parsed_mesh.secret,
        &hello2,
    )
    .unwrap();
    let mut live2 = LiveConn::spawn_mesh(&ctx, 2);
    live2.send(msg1_m).await;

    let (op, _, msg2_m) = live2.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut dev2_t, _, h2) = initiator::finish_with_hash(hs2, &msg2_m).unwrap();
    let (op, _, eng_auth_m) = live2.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let got_mesh_pk = initiator::verify_engine_auth_pair(
        &mut dev2_t,
        &eng_auth_m,
        parsed_mesh.mldsa_hash.as_ref().unwrap(),
        &h2,
    )
    .unwrap();
    assert_eq!(&got_mesh_pk, mesh.mldsa_public().unwrap());

    let dev2_auth_ct = initiator::write_device_auth(&mut dev2_t, &device2, &h2, false).unwrap();
    live2.send(dev2_auth_ct).await;
    send_app_record(
        &live2,
        &mut dev2_t,
        br#"{"jsonrpc":"2.0","id":2,"method":"info","params":[]}"#,
    )
    .await;
    let resp2 = recv_app_json(&mut live2, &mut dev2_t).await;
    assert_eq!(resp2["result"]["version"], "2.22.2");
    assert!(ctx.lock().devices.is_v3_confirmed(&device2.public));
    live2.cancel.cancel();
}

#[tokio::test]
async fn v3_sessions_modes_0_and_3_and_unknown_refused() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pq3_identity();
    let device = pq3_identity();
    let stranger = pq3_identity();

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
        v2_confirmed_ms: Some(100),
        mldsa_pub: Some(device.mldsa.as_ref().unwrap().public_b64()),
        v3_confirmed_ms: Some(100),
    });

    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        None,
        devices,
        PendingRows::new(None, None),
    );

    // 1. Mode 0 steady-state session.
    let (hs0, msg1_0) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();
    assert_eq!(msg1_0.len(), V2_MIN_MSG1_LEN);
    let mut live0 = LiveConn::spawn_engine(&ctx, 1);
    live0.send(msg1_0).await;
    let (op, _, msg2_0) = live0.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut t0, hello0_bytes, h0) = initiator::finish_with_hash(hs0, &msg2_0).unwrap();
    let hello0: serde_json::Value = serde_json::from_slice(&hello0_bytes).unwrap();
    assert!(hello0.get("mlkem_pub").is_none());
    assert!(hello0.get("mldsa_pub").is_none());
    assert!(hello0.get("need_mldsa_pub").is_none());

    let (op, _, eng0) = live0.recv_frame().await;
    assert_eq!(op, OP_DATA);
    assert_eq!(eng0.len(), 3327, "Session EngineAuth PK_PRESENT=0 size");
    initiator::verify_engine_auth_session(&mut t0, &eng0, engine.mldsa_public().unwrap(), &h0)
        .unwrap();

    let dev0 = initiator::write_device_auth(&mut t0, &device, &h0, false).unwrap();
    live0.send(dev0).await;
    send_app_record(
        &live0,
        &mut t0,
        br#"{"jsonrpc":"2.0","id":10,"method":"info","params":[]}"#,
    )
    .await;
    let resp0 = recv_app_json(&mut live0, &mut t0).await;
    assert_eq!(resp0["id"], 10);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    live0.cancel.cancel();

    // 2. Mode 3 (desktop) steady-state session.
    let (hs3, msg1_3) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        3,
    )
    .unwrap();
    assert_eq!(msg1_3.len(), V2_MIN_MSG1_LEN + 1);
    let mut live3 = LiveConn::spawn_engine(&ctx, 2);
    live3.send(msg1_3).await;
    let (op, _, msg2_3) = live3.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut t3, _, h3) = initiator::finish_with_hash(hs3, &msg2_3).unwrap();
    let (op, _, eng3) = live3.recv_frame().await;
    assert_eq!(op, OP_DATA);
    initiator::verify_engine_auth_session(&mut t3, &eng3, engine.mldsa_public().unwrap(), &h3)
        .unwrap();
    let dev3 = initiator::write_device_auth(&mut t3, &device, &h3, false).unwrap();
    live3.send(dev3).await;
    // Nonce 1: send invalid JSON DesktopOpenRequest so run_desktop replies with {"error":...} immediately.
    send_app_record(&live3, &mut t3, b"{not-json").await;
    let ack = recv_app_json(&mut live3, &mut t3).await;
    assert!(
        ack["error"]
            .as_str()
            .is_some_and(|e| e.contains("invalid desktop request")),
        "mode 3 handler must process nonce-1 record after DeviceAuth: {ack}"
    );
    live3.cancel.cancel();

    // 3. Unknown static on v3 session is refused (CLOSE_REFUSED, never guest mode).
    let (_, stranger_msg1) = initiator::session_v3(
        &stranger,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();
    let mut live_s = LiveConn::spawn_engine(&ctx, 3);
    live_s.send(stranger_msg1).await;
    assert_eq!(
        live_s.recv_frame().await,
        (OP_CLOSE, 3, Bytes::from_static(&[CLOSE_REFUSED]))
    );
}

#[tokio::test]
async fn v3_tofu_upgrade_from_link2_paired_device() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join(DB)).await.unwrap();
    let engine = pq3_identity();
    let device = pq3_identity();

    // Pre-v3 link-2-paired device: mlkem_pub + v2_confirmed_ms set, mldsa_pub + v3_confirmed_ms = None.
    let row = Row {
        id: device_id(&device.public),
        key: device.public,
        name: "Link2 Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 100,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(device.mlkem.as_ref().unwrap().public_b64()),
        v2_confirmed_ms: Some(100),
        mldsa_pub: None,
        v3_confirmed_ms: None,
    };
    store.apply(&Op::PutDevice(Box::new(row))).await.unwrap();

    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        None,
        Devices::open(store.clone()).await,
        PendingRows::new(None, None),
    );

    // Step 1: Device connects over link-2 and learns engine's mldsa_pub from SessionHello.
    let (hs_v2, msg1_v2) =
        initiator::session_v2(&device, &engine.public, engine.mlkem_public().unwrap(), 0).unwrap();
    let mut live_v2 = LiveConn::spawn_engine(&ctx, 1);
    live_v2.send(msg1_v2).await;
    let (op, _, msg2_v2) = live_v2.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (_, hello_v2_bytes) = initiator::finish(hs_v2, &msg2_v2).unwrap();
    let hello_v2: serde_json::Value = serde_json::from_slice(&hello_v2_bytes).unwrap();
    let advertised = hello_v2["mldsa_pub"]
        .as_str()
        .expect("link-2 SessionHello must advertise engine mldsa_pub");
    let learned_engine_dsa = decode_mldsa_pub(advertised).expect("valid ML-DSA-65 pubkey");
    assert_eq!(&learned_engine_dsa, engine.mldsa_public().unwrap());
    assert!(hello_v2.get("mlkem_pub").is_none());
    live_v2.cancel.cancel();

    // Step 2a: First v3 session with wrong PK_PRESENT=0 (omitting device PK when need_mldsa_pub=true) is refused.
    {
        let (hs_bad, msg1_bad) = initiator::session_v3(
            &device,
            &engine.public,
            engine.mlkem_public().unwrap(),
            &learned_engine_dsa,
            0,
        )
        .unwrap();
        let mut live_bad = LiveConn::spawn_engine(&ctx, 2);
        live_bad.send(msg1_bad).await;
        let (_, _, msg2_bad) = live_bad.recv_frame().await;
        let (mut t_bad, hello_bad_bytes, h_bad) =
            initiator::finish_with_hash(hs_bad, &msg2_bad).unwrap();
        let hello_bad: serde_json::Value = serde_json::from_slice(&hello_bad_bytes).unwrap();
        assert_eq!(hello_bad["need_mldsa_pub"], true);
        let (_, _, eng_bad) = live_bad.recv_frame().await;
        initiator::verify_engine_auth_session(&mut t_bad, &eng_bad, &learned_engine_dsa, &h_bad)
            .unwrap();
        let bad_dev_auth =
            initiator::write_device_auth(&mut t_bad, &device, &h_bad, false).unwrap();
        live_bad.send(bad_dev_auth).await;
        assert_eq!(
            live_bad.recv_frame().await,
            (OP_CLOSE, 2, Bytes::from_static(&[CLOSE_REFUSED]))
        );
        assert!(!ctx.lock().devices.is_v3_confirmed(&device.public));
    }

    // Step 2b: First v3 session with PK_PRESENT=1 (5279B ct) completes TOFU upgrade and pins mldsa_pub.
    let (hs_up, msg1_up) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        &learned_engine_dsa,
        0,
    )
    .unwrap();
    let mut live_up = LiveConn::spawn_engine(&ctx, 3);
    live_up.send(msg1_up).await;
    let (_, _, msg2_up) = live_up.recv_frame().await;
    let (mut t_up, hello_up_bytes, h_up) = initiator::finish_with_hash(hs_up, &msg2_up).unwrap();
    let hello_up: serde_json::Value = serde_json::from_slice(&hello_up_bytes).unwrap();
    assert_eq!(hello_up["need_mldsa_pub"], true);
    let (_, _, eng_up) = live_up.recv_frame().await;
    initiator::verify_engine_auth_session(&mut t_up, &eng_up, &learned_engine_dsa, &h_up).unwrap();

    let dev_up = initiator::write_device_auth(&mut t_up, &device, &h_up, true).unwrap();
    assert_eq!(dev_up.len(), 5279, "TOFU DeviceAuth PK_PRESENT=1 size");
    live_up.send(dev_up).await;
    send_app_record(
        &live_up,
        &mut t_up,
        br#"{"jsonrpc":"2.0","id":3,"method":"info","params":[]}"#,
    )
    .await;
    let resp = recv_app_json(&mut live_up, &mut t_up).await;
    assert_eq!(resp["id"], 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    {
        let st = ctx.lock();
        let r = st.devices.by_key(&device.public).unwrap();
        assert_eq!(
            r.mldsa_pub.as_deref(),
            Some(device.mldsa.as_ref().unwrap().public_b64().as_str())
        );
        assert!(r.v3_confirmed_ms.is_some());
    }
    live_up.cancel.cancel();

    // Wait for async Store writer to persist ConfirmV3 and verify persistence across reopen.
    for _ in 0..50 {
        let rows = store.devices().await.unwrap();
        if rows[0].v3_confirmed_ms.is_some() {
            assert_eq!(
                rows[0].mldsa_pub.as_deref(),
                Some(device.mldsa.as_ref().unwrap().public_b64().as_str())
            );
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reloaded = Devices::open(store.clone()).await;
    assert!(reloaded.is_v3_confirmed(&device.public));

    // Step 3: Subsequent v3 reconnect omits need_mldsa_pub and requires PK_PRESENT=0.
    let (hs_next, msg1_next) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        &learned_engine_dsa,
        0,
    )
    .unwrap();
    let mut live_next = LiveConn::spawn_engine(&ctx, 4);
    live_next.send(msg1_next).await;
    let (_, _, msg2_next) = live_next.recv_frame().await;
    let (mut t_next, hello_next_bytes, h_next) =
        initiator::finish_with_hash(hs_next, &msg2_next).unwrap();
    let hello_next: serde_json::Value = serde_json::from_slice(&hello_next_bytes).unwrap();
    assert!(hello_next.get("need_mldsa_pub").is_none());
    let (_, _, eng_next) = live_next.recv_frame().await;
    initiator::verify_engine_auth_session(&mut t_next, &eng_next, &learned_engine_dsa, &h_next)
        .unwrap();
    let dev_next = initiator::write_device_auth(&mut t_next, &device, &h_next, false).unwrap();
    live_next.send(dev_next).await;
    send_app_record(
        &live_next,
        &mut t_next,
        br#"{"jsonrpc":"2.0","id":4,"method":"info","params":[]}"#,
    )
    .await;
    let resp4 = recv_app_json(&mut live_next, &mut t_next).await;
    assert_eq!(resp4["id"], 4);
    live_next.cancel.cancel();
}

#[tokio::test]
async fn v3_anti_downgrade_refuses_v2_and_v1_on_both_sides() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pq3_identity();
    let device = pq3_identity();

    let mut devices = Devices::empty();
    // Device already has mldsa_pub stored (e.g. from a #2. PairHello) but v3_confirmed_ms = None.
    devices.insert(Row {
        id: device_id(&device.public),
        key: device.public,
        name: "Upgrading".into(),
        platform: "ios".into(),
        paired_at_ms: 100,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(device.mlkem.as_ref().unwrap().public_b64()),
        v2_confirmed_ms: Some(100),
        mldsa_pub: Some(device.mldsa.as_ref().unwrap().public_b64()),
        v3_confirmed_ms: None,
    });

    // 1. Before v3_confirmed_ms: link-2 is STILL allowed so device can learn engine.mldsa_pub.
    let (hs_v2, msg1_v2) =
        initiator::session_v2(&device, &engine.public, engine.mlkem_public().unwrap(), 0).unwrap();
    let Some(Handshake::Session { msg2, v2, v3, .. }) = respond_with_policy(
        &msg1_v2,
        &engine,
        "Engine",
        |k| devices.auth_policy(k),
        |_| None,
    ) else {
        panic!("unconfirmed device with mldsa_pub must still complete link-2 upgrade");
    };
    assert!(v2 && !v3);
    let (_, hello_bytes) = initiator::finish(hs_v2, &msg2).unwrap();
    let hello: serde_json::Value = serde_json::from_slice(&hello_bytes).unwrap();
    assert_eq!(
        hello["mldsa_pub"].as_str(),
        Some(engine.mldsa.as_ref().unwrap().public_b64().as_str())
    );

    // 2. Confirm v3 -> responder now refuses BOTH link-2 AND link-1.
    assert!(devices.confirm_v3(&device.public, None, 200));
    assert!(devices.is_v3_confirmed(&device.public));

    let (_, down_v2) =
        initiator::session_v2(&device, &engine.public, engine.mlkem_public().unwrap(), 0).unwrap();
    assert!(
        respond_with_policy(
            &down_v2,
            &engine,
            "Engine",
            |k| devices.auth_policy(k),
            |_| None,
        )
        .is_none(),
        "v3-confirmed device must be refused on link-2"
    );

    let (_, down_v1) = initiator::session(&device, &engine.public, 0).unwrap();
    assert!(
        respond_with_policy(
            &down_v1,
            &engine,
            "Engine",
            |k| devices.auth_policy(k),
            |_| None,
        )
        .is_none(),
        "v3-confirmed device must be refused on link-1"
    );

    // Also verify via live conn::run that link-2 and link-1 downgrades receive CLOSE_REFUSED.
    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        None,
        devices,
        PendingRows::new(None, None),
    );
    let mut live_v2 = LiveConn::spawn_engine(&ctx, 1);
    live_v2.send(down_v2).await;
    assert_eq!(
        live_v2.recv_frame().await,
        (OP_CLOSE, 1, Bytes::from_static(&[CLOSE_REFUSED]))
    );
    let mut live_v1 = LiveConn::spawn_engine(&ctx, 2);
    live_v1.send(down_v1).await;
    assert_eq!(
        live_v1.recv_frame().await,
        (OP_CLOSE, 2, Bytes::from_static(&[CLOSE_REFUSED]))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 3. Initiator with pinned mldsa_pub sends prologue_v3 msg1 which a v2-only responder
    //    cannot decrypt (never falls back or downgrades to v2/v1).
    let engine_v2_only =
        Identity::from_private_and_mlkem(engine.private, engine.mlkem_seed().unwrap());
    let (_, v3_msg1) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();
    assert!(
        respond_with_policy(
            &v3_msg1,
            &engine_v2_only,
            "OldV2",
            |k| (k == &device.public).then_some(DeviceAuthPolicy {
                v2_confirmed: true,
                v3_confirmed: false,
                has_mldsa_pub: false,
            }),
            |_| None,
        )
        .is_none(),
        "v3 initiator msg1 must never silently downgrade to v2/v1 on a v2-only responder"
    );
    // And initiator without local ML-DSA key refuses to start v3 rather than silently downgrading.
    let dev_no_dsa = pq2_identity();
    assert!(
        initiator::session_v3(
            &dev_no_dsa,
            &engine.public,
            engine.mlkem_public().unwrap(),
            engine.mldsa_public().unwrap(),
            0,
        )
        .is_err()
    );
}

#[tokio::test]
async fn v3_tampered_auth_frames_and_wrong_pairing_hash_refused_before_app_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pq3_identity();
    let device = pq3_identity();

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
        v2_confirmed_ms: Some(100),
        mldsa_pub: Some(device.mldsa.as_ref().unwrap().public_b64()),
        v3_confirmed_ms: Some(100),
    });
    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        None,
        devices,
        PendingRows::new(None, None),
    );

    enum TamperKind {
        BitFlipSig,
        WrongTag,
        CrossDirectionReplay,
        WrongPkFlag,
        ReservedFlagBit,
        WrongVersion,
    }

    let cases = [
        ("bit flip in DeviceAuth sig", TamperKind::BitFlipSig),
        ("wrong domain tag on DeviceAuth", TamperKind::WrongTag),
        (
            "cross-direction EngineAuth replayed as DeviceAuth",
            TamperKind::CrossDirectionReplay,
        ),
        (
            "unexpected PK_PRESENT=1 flag on normal session",
            TamperKind::WrongPkFlag,
        ),
        ("reserved flag bit 0x02 set", TamperKind::ReservedFlagBit),
        ("wrong auth version 0x02", TamperKind::WrongVersion),
    ];

    for (idx, (label, kind)) in cases.into_iter().enumerate() {
        let conn_id = (idx + 1) as u32;
        let (hs, msg1) = initiator::session_v3(
            &device,
            &engine.public,
            engine.mlkem_public().unwrap(),
            engine.mldsa_public().unwrap(),
            0,
        )
        .unwrap();
        let mut live = LiveConn::spawn_engine(&ctx, conn_id);
        live.send(msg1).await;
        let (_, _, msg2) = live.recv_frame().await;
        let (mut t, _, h) = initiator::finish_with_hash(hs, &msg2).unwrap();
        let (_, _, eng_auth_ct) = live.recv_frame().await;

        // Decrypt EngineAuth to get engine's plaintext (for cross-direction replay test).
        let mut buf = vec![0u8; MAX_MSG];
        let n = t.read_message(&eng_auth_ct, &mut buf).unwrap();
        let eng_pt = buf[..n].to_vec();
        let (_, eng_sig) = decode_auth_frame(&eng_pt, false).unwrap();
        assert!(verify_mldsa_tagged(
            engine.mldsa_public().unwrap(),
            ENGINE_AUTH_TAG_V3,
            &h,
            &eng_sig
        ));

        let dev_sig = device
            .mldsa
            .as_ref()
            .unwrap()
            .sign_tagged(DEVICE_AUTH_TAG_V3, &h);
        let tampered_pt = match kind {
            TamperKind::BitFlipSig => {
                let mut bad = dev_sig;
                bad[42] ^= 0x01;
                encode_auth_frame(None, &bad)
            }
            TamperKind::WrongTag => {
                let bad = device
                    .mldsa
                    .as_ref()
                    .unwrap()
                    .sign_tagged(ENGINE_AUTH_TAG_V3, &h);
                encode_auth_frame(None, &bad)
            }
            TamperKind::CrossDirectionReplay => eng_pt,
            TamperKind::WrongPkFlag => encode_auth_frame(device.mldsa_public(), &dev_sig),
            TamperKind::ReservedFlagBit => {
                let mut frame = encode_auth_frame(None, &dev_sig);
                frame[1] |= 0x02;
                frame
            }
            TamperKind::WrongVersion => {
                let mut frame = encode_auth_frame(None, &dev_sig);
                frame[0] = 0x02;
                frame
            }
        };

        let n = t.write_message(&tampered_pt, &mut buf).unwrap();
        live.send(buf[..n].to_vec()).await;
        // Pipeline an app RPC right behind the tampered DeviceAuth — it must NEVER execute!
        send_app_record(
            &live,
            &mut t,
            br#"{"jsonrpc":"2.0","id":99,"method":"info","params":[]}"#,
        )
        .await;

        assert_eq!(
            live.recv_frame().await,
            (OP_CLOSE, conn_id, Bytes::from_static(&[CLOSE_REFUSED])),
            "{label}: responder must close with CLOSE_REFUSED"
        );
        assert!(
            !ctx.lock().online(&device.public),
            "{label}: device must never be marked online"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "{label}: zero application bytes may reach RPC handler"
        );
    }

    // Now test initiator-side EngineAuth tamper & wrong pairing-string hash rejections!
    let make_pair_transports = |engine_id: &Identity| {
        let psk = [0x33u8; 32];
        let hello = PairHello {
            name: "Phone".into(),
            platform: "ios".into(),
            pending: None,
            mlkem_pub: Some(device.mlkem.as_ref().unwrap().public_b64()),
            mldsa_pub: Some(device.mldsa.as_ref().unwrap().public_b64()),
        };
        let (init_hs, msg1) = initiator::pair_v3(
            &device,
            &engine_id.public,
            engine_id.mlkem_public().unwrap(),
            &engine_id.mldsa_hash().unwrap(),
            &psk,
            &hello,
        )
        .unwrap();
        let Some(Handshake::Pair {
            transport: resp_t,
            msg2,
            handshake_hash: Some(h),
            ..
        }) = respond_with_policy(&msg1, engine_id, "Engine", |_| None, |_| Some(psk))
        else {
            panic!("expected v3 pair");
        };
        let (init_t, _, h_init) = initiator::finish_with_hash(init_hs, &msg2).unwrap();
        assert_eq!(h, h_init);
        (init_t, resp_t, h)
    };

    // 1. EngineAuth bit flip in signature.
    {
        let (mut init_t, mut resp_t, h) = make_pair_transports(&engine);
        let mut sig = engine
            .mldsa
            .as_ref()
            .unwrap()
            .sign_tagged(ENGINE_AUTH_TAG_V3, &h);
        sig[10] ^= 0x80;
        let pt = encode_auth_frame(engine.mldsa_public(), &sig);
        let mut buf = vec![0u8; MAX_MSG];
        let n = resp_t.write_message(&pt, &mut buf).unwrap();
        assert!(
            initiator::verify_engine_auth_pair(
                &mut init_t,
                &buf[..n],
                &engine.mldsa_hash().unwrap(),
                &h,
            )
            .is_err(),
            "bit flip in EngineAuth sig must fail"
        );
    }

    // 2. EngineAuth signed with wrong tag (DEVICE_AUTH_TAG_V3 instead of ENGINE_AUTH_TAG_V3).
    {
        let (mut init_t, mut resp_t, h) = make_pair_transports(&engine);
        let sig = engine
            .mldsa
            .as_ref()
            .unwrap()
            .sign_tagged(DEVICE_AUTH_TAG_V3, &h);
        let pt = encode_auth_frame(engine.mldsa_public(), &sig);
        let mut buf = vec![0u8; MAX_MSG];
        let n = resp_t.write_message(&pt, &mut buf).unwrap();
        assert!(
            initiator::verify_engine_auth_pair(
                &mut init_t,
                &buf[..n],
                &engine.mldsa_hash().unwrap(),
                &h,
            )
            .is_err(),
            "EngineAuth with wrong tag must fail"
        );
    }

    // 3. Wrong pairing-string hash: valid signature by another ML-DSA key whose hash != expected.
    {
        let (mut init_t, mut resp_t, h) = make_pair_transports(&engine);
        let attacker_dsa = MlDsaIdentity::generate();
        let sig = attacker_dsa.sign_tagged(ENGINE_AUTH_TAG_V3, &h);
        let pt = encode_auth_frame(Some(&attacker_dsa.public), &sig);
        let mut buf = vec![0u8; MAX_MSG];
        let n = resp_t.write_message(&pt, &mut buf).unwrap();
        assert!(
            initiator::verify_engine_auth_pair(
                &mut init_t,
                &buf[..n],
                &engine.mldsa_hash().unwrap(),
                &h,
            )
            .is_err(),
            "EngineAuth whose pk hash mismatches pairing string must fail"
        );
    }

    // 4. Session EngineAuth with PK_PRESENT=1 or reserved bit set is rejected.
    {
        let (init_hs, msg1) = initiator::session_v3(
            &device,
            &engine.public,
            engine.mlkem_public().unwrap(),
            engine.mldsa_public().unwrap(),
            0,
        )
        .unwrap();
        let Some(Handshake::Session {
            mut transport,
            msg2,
            handshake_hash: Some(h),
            ..
        }) = respond_with_policy(
            &msg1,
            &engine,
            "Engine",
            |k| {
                (k == &device.public).then_some(DeviceAuthPolicy {
                    v2_confirmed: true,
                    v3_confirmed: true,
                    has_mldsa_pub: true,
                })
            },
            |_| None,
        )
        else {
            panic!("expected v3 session");
        };
        let (mut init_t, _, _) = initiator::finish_with_hash(init_hs, &msg2).unwrap();
        let sig = engine
            .mldsa
            .as_ref()
            .unwrap()
            .sign_tagged(ENGINE_AUTH_TAG_V3, &h);
        let mut pt = encode_auth_frame(engine.mldsa_public(), &sig);
        let mut buf = vec![0u8; MAX_MSG];
        let n = transport.write_message(&pt, &mut buf).unwrap();
        assert!(
            initiator::verify_engine_auth_session(
                &mut init_t,
                &buf[..n],
                engine.mldsa_public().unwrap(),
                &h,
            )
            .is_err(),
            "session EngineAuth with PK_PRESENT=1 must fail"
        );
        // Also direct decode_auth_frame check for reserved flag bits.
        pt[1] = AUTH_FLAG_PK | 0x04;
        assert!(decode_auth_frame(&pt, true).is_none());
    }
}

#[test]
fn v3_pairing_string_round_trip_and_qr() {
    let harness = pq3_identity();
    let secret = [0xABu8; 32];
    let kem_pk = harness.mlkem_public().unwrap();
    let dsa_hash = harness.mldsa_hash().unwrap();

    // 5-part engine #3. string.
    let engine_key = pairing::build_v3(
        "wss://relay.example:8443/",
        &harness.public,
        &secret,
        "Sky's Mac",
        None,
        kem_pk,
        &dsa_hash,
    );
    assert!(engine_key.starts_with("https://relay.example:8443/link#3."));
    let frag = engine_key.split_once('#').unwrap().1;
    assert_eq!(frag.split('.').count(), 5, "engine v3 has 5 parts");
    let parsed = pairing::parse(&engine_key).unwrap();
    assert_eq!(parsed.version, 3);
    assert_eq!(parsed.relay_host, "relay.example:8443");
    assert!(parsed.secure);
    assert_eq!(parsed.harness_pub, harness.public);
    assert_eq!(parsed.secret, secret);
    assert_eq!(parsed.name, "Sky's Mac");
    assert_eq!(parsed.pending, None);
    assert_eq!(parsed.mlkem_pub.as_ref(), Some(kem_pk));
    assert_eq!(parsed.mldsa_hash, Some(dsa_hash));

    // Bare 3.<...> accepted.
    let bare = pairing::parse(frag).unwrap();
    assert_eq!(bare.version, 3);
    assert_eq!(bare.relay_host, "");
    assert!(bare.secure);
    assert_eq!(bare.mldsa_hash, Some(dsa_hash));

    // 6-part mesh #3. string.
    let mesh_key = pairing::build_v3(
        "ws://127.0.0.1:8787",
        &harness.public,
        &secret,
        "Work Mesh",
        Some("AbC-_123"),
        kem_pk,
        &dsa_hash,
    );
    assert!(mesh_key.starts_with("http://127.0.0.1:8787/link#3."));
    let mesh_frag = mesh_key.split_once('#').unwrap().1;
    assert_eq!(mesh_frag.split('.').count(), 6, "mesh v3 has 6 parts");
    let parsed_mesh = pairing::parse(&mesh_key).unwrap();
    assert_eq!(parsed_mesh.version, 3);
    assert!(!parsed_mesh.secure);
    assert_eq!(parsed_mesh.pending.as_deref(), Some("AbC-_123"));
    assert_eq!(parsed_mesh.mlkem_pub.as_ref(), Some(kem_pk));
    assert_eq!(parsed_mesh.mldsa_hash, Some(dsa_hash));

    // Pending::new_for emits #3. for a full PQ identity.
    let p_v3 = Pending::new_for("wss://relay.example", &harness, "Mac");
    assert_eq!(pairing::parse(&p_v3.key).unwrap().version, 3);

    // QR renders #3. mesh string cleanly under EcLevel::L.
    let rendered = link::qr(&mesh_key);
    assert!(
        !rendered.starts_with("(qr unavailable"),
        "v3 QR must render with EcLevel::L: {rendered}"
    );

    // Reject malformed #3. strings.
    assert!(
        pairing::parse(&format!("{mesh_frag}.extra")).is_none(),
        "7-part v3 rejected"
    );
    let short_hash = format!(
        "3.{}.{}.{}.{}",
        b64(&[0u8; 64]),
        b64(b"Mac"),
        b64(kem_pk),
        b64(&[0u8; 31])
    );
    assert!(
        pairing::parse(&short_hash).is_none(),
        "31-byte hash rejected"
    );
    let empty_pending = format!(
        "3.{}.{}.{}.{}.{}",
        b64(&[0u8; 64]),
        b64(b"Mac"),
        b64(b""),
        b64(kem_pk),
        b64(&dsa_hash)
    );
    assert!(
        pairing::parse(&empty_pending).is_none(),
        "empty pending_id in 6-part v3 rejected"
    );
}

#[tokio::test]
async fn v3_atomic_three_key_rotation_and_migration_0006() {
    let dir = tempfile::tempdir().unwrap();
    let vault = secrets::Vault::open(dir.path(), secrets::KeyStore::File)
        .await
        .unwrap();
    let x1 = vault.mesh_device_key().await.unwrap();
    let k1 = vault.mesh_device_mlkem_key().await.unwrap();
    let d1 = vault.mesh_device_mldsa_key().await.unwrap();

    let changes = vault.watch_changes();
    let gen0 = *changes.borrow();
    assert!(vault.rotate_device_key().await.unwrap());
    assert_eq!(*changes.borrow(), gen0 + 1, "single atomic refresh");

    let x2 = vault.mesh_device_key_if_set().unwrap().unwrap();
    let k2 = vault.mesh_device_mlkem_key_if_set().unwrap().unwrap();
    let d2 = vault.mesh_device_mldsa_key_if_set().unwrap().unwrap();
    assert_ne!(*x1, *x2);
    assert_ne!(*k1, *k2);
    assert_ne!(*d1, *d2);

    // 0006 migration attaches to replica and ConfirmV3 pins mldsa_pub once (never overwrites).
    let store = Store::open(&dir.path().join(DB)).await.unwrap();
    let engine = replica::engine::Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    engine
        .attach(store.pool(), link::store::TABLES)
        .await
        .unwrap();

    let key = [0x44u8; 32];
    let pk1 = MlDsaIdentity::generate().public_b64();
    let pk2 = MlDsaIdentity::generate().public_b64();
    let row = Row {
        id: device_id(&key),
        key,
        name: "Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 10,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: None,
        v2_confirmed_ms: None,
        mldsa_pub: None,
        v3_confirmed_ms: None,
    };
    store
        .apply(&Op::PutDevice(Box::new(row.clone())))
        .await
        .unwrap();
    store
        .apply(&Op::ConfirmV3 {
            id: row.id.clone(),
            mldsa_pub: Some(pk1.clone()),
            at_ms: 500,
        })
        .await
        .unwrap();
    store
        .apply(&Op::ConfirmV3 {
            id: row.id.clone(),
            mldsa_pub: Some(pk2),
            at_ms: 999,
        })
        .await
        .unwrap();
    let loaded = Devices::open(store.clone()).await;
    let r = loaded.by_id(&row.id).unwrap();
    assert_eq!(
        r.mldsa_pub.as_deref(),
        Some(pk1.as_str()),
        "pinned key never overwritten"
    );
    assert_eq!(r.v2_confirmed_ms, Some(500));
    assert_eq!(r.v3_confirmed_ms, Some(500));

    // mint_mesh_link_id mints all three mesh device keys (X25519 + ML-KEM + ML-DSA).
    let dir2 = tempfile::tempdir().unwrap();
    let vault2 = secrets::Vault::open(dir2.path(), secrets::KeyStore::File)
        .await
        .unwrap();
    let mesh_id = link::mint_mesh_link_id(&vault2, true).await.unwrap();
    assert_eq!(mesh_id.len(), 43);
    assert!(vault2.mesh_device_key_if_set().unwrap().is_some());
    assert!(vault2.mesh_device_mlkem_key_if_set().unwrap().is_some());
    assert!(vault2.mesh_device_mldsa_key_if_set().unwrap().is_some());
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HandshakeVectorV3 {
    msg1: String,
    msg2: String,
    handshake_hash: String,
    engine_auth_pt: String,
    engine_auth_ct: String,
    device_auth_pt: String,
    device_auth_ct: String,
    init_to_resp_pt: String,
    init_to_resp_ct: String,
    resp_to_init_pt: String,
    resp_to_init_ct: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Link3Vectors {
    protocol_v3: String,
    engine_auth_tag_v3: String,
    device_auth_tag_v3: String,
    resp_x25519_priv: String,
    resp_x25519_pub: String,
    resp_id: String,
    resp_mlkem_seed: String,
    resp_mlkem_pub: String,
    resp_mldsa_seed: String,
    resp_mldsa_pub: String,
    resp_mldsa_hash: String,
    init_x25519_priv: String,
    init_x25519_pub: String,
    init_mlkem_seed: String,
    init_mlkem_pub: String,
    init_mldsa_seed: String,
    init_mldsa_pub: String,
    init_x25519_eph: String,
    resp_x25519_eph: String,
    m: String,
    ct: String,
    mlkem_ss: String,
    prologue_v3: String,
    pairing_psk: String,
    pending_id: String,
    device_name: String,
    device_platform: String,
    harness_name: String,
    session_version: String,
    handshake_psk_session: String,
    handshake_psk_pair: String,
    pairing_string_engine: String,
    pairing_string_mesh: String,
    pair_hello_json: String,
    pair_accept_json: String,
    session_hello_json: String,
    session_hello_tofu_json: String,
    pair: HandshakeVectorV3,
    session_mode0: HandshakeVectorV3,
    session_mode3: HandshakeVectorV3,
    session_tofu_upgrade: HandshakeVectorV3,
}

struct DeterministicKeysV3<'a> {
    init: &'a Identity,
    init_eph: &'a [u8; 32],
    resp: &'a Identity,
    resp_eph: &'a [u8; 32],
    prologue: &'a [u8; 120],
}

fn run_deterministic_v3(
    keys: &DeterministicKeysV3<'_>,
    psk: &[u8; 32],
    payload1: &[u8],
    payload2: &[u8],
    engine_pk_present: bool,
    device_pk_present: bool,
) -> HandshakeVectorV3 {
    let mut init_hs = Builder::new(params("IKpsk2").unwrap())
        .local_private_key(&keys.init.private)
        .unwrap()
        .remote_public_key(&keys.resp.public)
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
        .local_private_key(&keys.resp.private)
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

    let hash_init: [u8; 32] = init_hs.get_handshake_hash().try_into().unwrap();
    let hash_resp: [u8; 32] = resp_hs.get_handshake_hash().try_into().unwrap();
    assert_eq!(hash_init, hash_resp);

    let mut init_t = init_hs.into_transport_mode().unwrap();
    let mut resp_t = resp_hs.into_transport_mode().unwrap();

    let mut buf = vec![0u8; MAX_MSG];

    // Responder Transport Record #0 (nonce 0): EngineAuth.
    let resp_mldsa = keys.resp.mldsa.as_ref().unwrap();
    let eng_sig = resp_mldsa.sign_tagged(ENGINE_AUTH_TAG_V3, &hash_resp);
    let engine_auth_pt =
        encode_auth_frame(engine_pk_present.then_some(&resp_mldsa.public), &eng_sig);
    assert_eq!(engine_auth_pt[0], AUTH_VERSION_V3);
    assert_eq!(
        engine_auth_pt[1],
        if engine_pk_present { AUTH_FLAG_PK } else { 0 }
    );
    assert_eq!(
        engine_auth_pt.len(),
        if engine_pk_present {
            2 + MLDSA65_PK_LEN + MLDSA65_SIG_LEN
        } else {
            2 + MLDSA65_SIG_LEN
        }
    );
    let en = resp_t.write_message(&engine_auth_pt, &mut buf).unwrap();
    let engine_auth_ct = buf[..en].to_vec();
    let edn = init_t.read_message(&engine_auth_ct, &mut buf).unwrap();
    assert_eq!(&buf[..edn], engine_auth_pt.as_slice());

    // Initiator Transport Record #0 (nonce 0): DeviceAuth.
    let init_mldsa = keys.init.mldsa.as_ref().unwrap();
    let dev_sig = init_mldsa.sign_tagged(DEVICE_AUTH_TAG_V3, &hash_init);
    let device_auth_pt =
        encode_auth_frame(device_pk_present.then_some(&init_mldsa.public), &dev_sig);
    assert_eq!(
        device_auth_pt.len(),
        if device_pk_present {
            2 + MLDSA65_PK_LEN + MLDSA65_SIG_LEN
        } else {
            2 + MLDSA65_SIG_LEN
        }
    );
    let dn = init_t.write_message(&device_auth_pt, &mut buf).unwrap();
    let device_auth_ct = buf[..dn].to_vec();
    let ddn = resp_t.read_message(&device_auth_ct, &mut buf).unwrap();
    assert_eq!(&buf[..ddn], device_auth_pt.as_slice());

    // Nonce 1 bidirectional application records.
    let init_to_resp_pt = b"\x01{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"info\"}";
    let resp_to_init_pt = b"\x01{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}";

    let c1n = init_t.write_message(init_to_resp_pt, &mut buf).unwrap();
    let init_to_resp_ct = buf[..c1n].to_vec();
    let d1n = resp_t.read_message(&init_to_resp_ct, &mut buf).unwrap();
    assert_eq!(&buf[..d1n], init_to_resp_pt);

    let c2n = resp_t.write_message(resp_to_init_pt, &mut buf).unwrap();
    let resp_to_init_ct = buf[..c2n].to_vec();
    let d2n = init_t.read_message(&resp_to_init_ct, &mut buf).unwrap();
    assert_eq!(&buf[..d2n], resp_to_init_pt);

    HandshakeVectorV3 {
        msg1: hex::encode(&msg1),
        msg2: hex::encode(&msg2),
        handshake_hash: hex::encode(hash_init),
        engine_auth_pt: hex::encode(&engine_auth_pt),
        engine_auth_ct: hex::encode(&engine_auth_ct),
        device_auth_pt: hex::encode(&device_auth_pt),
        device_auth_ct: hex::encode(&device_auth_ct),
        init_to_resp_pt: hex::encode(init_to_resp_pt),
        init_to_resp_ct: hex::encode(&init_to_resp_ct),
        resp_to_init_pt: hex::encode(resp_to_init_pt),
        resp_to_init_ct: hex::encode(&resp_to_init_ct),
    }
}

fn generate_vectors() -> Link3Vectors {
    let resp_x25519_priv = clamp_x25519(std::array::from_fn(|i| 0x10u8.wrapping_add(i as u8)));
    let init_x25519_priv = clamp_x25519(std::array::from_fn(|i| 0x40u8.wrapping_add(i as u8)));
    let init_x25519_eph = clamp_x25519(std::array::from_fn(|i| 0x70u8.wrapping_add(i as u8)));
    let resp_x25519_eph = clamp_x25519(std::array::from_fn(|i| 0xA0u8.wrapping_add(i as u8)));
    let resp_mlkem_seed: [u8; MLKEM768_SEED_LEN] =
        std::array::from_fn(|i| 0x01u8.wrapping_add(i as u8));
    let init_mlkem_seed: [u8; MLKEM768_SEED_LEN] =
        std::array::from_fn(|i| 0x81u8.wrapping_add(i as u8));
    let resp_mldsa_seed: [u8; MLDSA65_SEED_LEN] =
        std::array::from_fn(|i| 0x21u8.wrapping_add(i as u8));
    let init_mldsa_seed: [u8; MLDSA65_SEED_LEN] =
        std::array::from_fn(|i| 0x61u8.wrapping_add(i as u8));
    let m: [u8; 32] = std::array::from_fn(|i| 0xC0u8.wrapping_add(i as u8));
    let pairing_psk: [u8; 32] = std::array::from_fn(|i| 0x55u8.wrapping_add(i as u8));

    let resp = Identity::from_private_and_pq(resp_x25519_priv, &resp_mlkem_seed, &resp_mldsa_seed);
    let init = Identity::from_private_and_pq(init_x25519_priv, &init_mlkem_seed, &init_mldsa_seed);
    let resp_mlkem_pub = *resp.mlkem_public().unwrap();
    let resp_mldsa_pub = *resp.mldsa_public().unwrap();
    let resp_mldsa_hash = resp.mldsa_hash().unwrap();
    assert_eq!(resp_mldsa_hash, mldsa_pub_hash(&resp_mldsa_pub));
    let init_mlkem_pub = *init.mlkem_public().unwrap();
    let init_mldsa_pub = *init.mldsa_public().unwrap();

    let (ct, mlkem_ss) = encapsulate_mlkem_deterministic(&resp_mlkem_pub, &m).unwrap();
    let decapped = resp.mlkem.as_ref().unwrap().decapsulate(&ct);
    assert_eq!(*mlkem_ss, *decapped);

    let prologue_v3 = prologue_v3_for(&resp.public, &resp_mlkem_pub, &resp_mldsa_hash);
    assert_eq!(prologue_v3, resp.prologue_v3().unwrap());

    let handshake_psk_session = derive_session_psk_v3(&mlkem_ss);
    let handshake_psk_pair = derive_pair_psk_v3(&pairing_psk, &mlkem_ss);

    let pending_id = "pending-vector-03".to_owned();
    let device_name = "Vector Phone".to_owned();
    let device_platform = "ios".to_owned();
    let harness_name = "Vector Mac".to_owned();
    let session_version = "0.0.0-vector".to_owned();

    let pairing_string_engine = pairing::build_v3(
        "wss://relay.example",
        &resp.public,
        &pairing_psk,
        &harness_name,
        None,
        &resp_mlkem_pub,
        &resp_mldsa_hash,
    );
    let pairing_string_mesh = pairing::build_v3(
        "wss://relay.example",
        &resp.public,
        &pairing_psk,
        &harness_name,
        Some(&pending_id),
        &resp_mlkem_pub,
        &resp_mldsa_hash,
    );

    let pair_hello = PairHello {
        name: device_name.clone(),
        platform: device_platform.clone(),
        pending: Some(pending_id.clone()),
        mlkem_pub: Some(b64(&init_mlkem_pub)),
        mldsa_pub: Some(b64(&init_mldsa_pub)),
    };
    let pair_hello_json = serde_json::to_string(&pair_hello).unwrap();
    let pair_accept_json = format!(r#"{{"name":"{harness_name}"}}"#);
    let session_hello_json =
        format!(r#"{{"name":"{harness_name}","version":"{session_version}"}}"#);
    let session_hello_tofu_json = format!(
        r#"{{"name":"{harness_name}","version":"{session_version}","need_mldsa_pub":true}}"#
    );

    let keys = DeterministicKeysV3 {
        init: &init,
        init_eph: &init_x25519_eph,
        resp: &resp,
        resp_eph: &resp_x25519_eph,
        prologue: &prologue_v3,
    };

    // 1. pair (EngineAuth PK_PRESENT=1, DeviceAuth PK_PRESENT=0).
    let mut pair_p1 = Vec::with_capacity(1 + MLKEM768_CT_LEN + pair_hello_json.len());
    pair_p1.push(V2_KIND_PAIR);
    pair_p1.extend_from_slice(&ct);
    pair_p1.extend_from_slice(pair_hello_json.as_bytes());
    let pair = run_deterministic_v3(
        &keys,
        &handshake_psk_pair,
        &pair_p1,
        pair_accept_json.as_bytes(),
        true,
        false,
    );

    // 2. session_mode0 (EngineAuth PK_PRESENT=0, DeviceAuth PK_PRESENT=0).
    let mut sess0_p1 = Vec::with_capacity(1 + MLKEM768_CT_LEN);
    sess0_p1.push(V2_KIND_SESSION);
    sess0_p1.extend_from_slice(&ct);
    let session_mode0 = run_deterministic_v3(
        &keys,
        &handshake_psk_session,
        &sess0_p1,
        session_hello_json.as_bytes(),
        false,
        false,
    );
    assert_eq!(session_mode0.msg1.len() / 2, V2_MIN_MSG1_LEN);

    // 3. session_mode3 (EngineAuth PK_PRESENT=0, DeviceAuth PK_PRESENT=0).
    let mut sess3_p1 = Vec::with_capacity(1 + MLKEM768_CT_LEN + 1);
    sess3_p1.push(V2_KIND_SESSION);
    sess3_p1.extend_from_slice(&ct);
    sess3_p1.push(3u8);
    let session_mode3 = run_deterministic_v3(
        &keys,
        &handshake_psk_session,
        &sess3_p1,
        session_hello_json.as_bytes(),
        false,
        false,
    );
    assert_eq!(session_mode3.msg1.len() / 2, V2_MIN_MSG1_LEN + 1);

    // 4. session_tofu_upgrade (SessionHello.need_mldsa_pub=true, EngineAuth PK_PRESENT=0, DeviceAuth PK_PRESENT=1).
    let session_tofu_upgrade = run_deterministic_v3(
        &keys,
        &handshake_psk_session,
        &sess0_p1,
        session_hello_tofu_json.as_bytes(),
        false,
        true,
    );

    Link3Vectors {
        protocol_v3: PROTOCOL_V3.to_owned(),
        engine_auth_tag_v3: hex::encode(ENGINE_AUTH_TAG_V3),
        device_auth_tag_v3: hex::encode(DEVICE_AUTH_TAG_V3),
        resp_x25519_priv: hex::encode(resp_x25519_priv),
        resp_x25519_pub: hex::encode(resp.public),
        resp_id: resp.id,
        resp_mlkem_seed: hex::encode(resp_mlkem_seed),
        resp_mlkem_pub: hex::encode(resp_mlkem_pub),
        resp_mldsa_seed: hex::encode(resp_mldsa_seed),
        resp_mldsa_pub: hex::encode(resp_mldsa_pub),
        resp_mldsa_hash: hex::encode(resp_mldsa_hash),
        init_x25519_priv: hex::encode(init_x25519_priv),
        init_x25519_pub: hex::encode(init.public),
        init_mlkem_seed: hex::encode(init_mlkem_seed),
        init_mlkem_pub: hex::encode(init_mlkem_pub),
        init_mldsa_seed: hex::encode(init_mldsa_seed),
        init_mldsa_pub: hex::encode(init_mldsa_pub),
        init_x25519_eph: hex::encode(init_x25519_eph),
        resp_x25519_eph: hex::encode(resp_x25519_eph),
        m: hex::encode(m),
        ct: hex::encode(ct),
        mlkem_ss: hex::encode(*mlkem_ss),
        prologue_v3: hex::encode(prologue_v3),
        pairing_psk: hex::encode(pairing_psk),
        pending_id,
        device_name,
        device_platform,
        harness_name,
        session_version,
        handshake_psk_session: hex::encode(*handshake_psk_session),
        handshake_psk_pair: hex::encode(*handshake_psk_pair),
        pairing_string_engine,
        pairing_string_mesh,
        pair_hello_json,
        pair_accept_json,
        session_hello_json,
        session_hello_tofu_json,
        pair,
        session_mode0,
        session_mode3,
        session_tofu_upgrade,
    }
}

#[tokio::test]
async fn v3_revoke_during_device_auth_window_refuses_without_mode_handler_or_online_event() {
    #[derive(kameo::Actor)]
    struct EventSpy {
        events: Arc<std::sync::Mutex<Vec<link::LinkEvent>>>,
    }
    impl kameo::message::Message<link::LinkEvent> for EventSpy {
        type Reply = ();
        async fn handle(
            &mut self,
            msg: link::LinkEvent,
            _: &mut kameo::message::Context<Self, ()>,
        ) {
            self.events.lock().unwrap().push(msg);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let engine = pq3_identity();
    let device = pq3_identity();
    let dev_id = device_id(&device.public);

    let mut devices = Devices::empty();
    devices.insert(Row {
        id: dev_id.clone(),
        key: device.public,
        name: "Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 100,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(device.mlkem.as_ref().unwrap().public_b64()),
        v2_confirmed_ms: Some(100),
        mldsa_pub: Some(device.mldsa.as_ref().unwrap().public_b64()),
        v3_confirmed_ms: Some(100),
    });

    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        None,
        devices,
        PendingRows::new(None, None),
    );
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let spy = <EventSpy as kameo::actor::Spawn>::spawn(EventSpy {
        events: events.clone(),
    });
    ctx.rt.subscribe::<EventSpy, link::LinkEvent>(&spy).await;

    // 1. Sub-case A: device starts v3 session, receives msg2 + EngineAuth, then its row is
    //    revoked while DeviceAuth is in flight (even without cancelling the token, the post-verify
    //    locked check must refuse with CLOSE_REFUSED before mode dispatch or online event).
    let (hs, msg1) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();
    let mut live = LiveConn::spawn_engine(&ctx, 1);
    live.send(msg1).await;

    let (op, _, msg2) = live.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut t, _, h) = initiator::finish_with_hash(hs, &msg2).unwrap();
    let (op, _, eng_auth) = live.recv_frame().await;
    assert_eq!(op, OP_DATA);
    initiator::verify_engine_auth_session(&mut t, &eng_auth, engine.mldsa_public().unwrap(), &h)
        .unwrap();

    // During the 10 s DeviceAuth window, pending_key is tracked and device is not yet online.
    {
        let st = ctx.lock();
        let ch = st.conns.get(&1).expect("conn handle present");
        assert_eq!(ch.pending_key, Some(device.public));
        assert_eq!(ch.device, None);
        assert!(!st.online(&device.public));
    }

    // Revoke the row in State::devices during the window (without cancelling the conn token).
    assert!(ctx.lock().devices.remove(&dev_id).is_some());

    // Now the device sends a cryptographically valid DeviceAuth + pipelined `info` RPC.
    let dev_auth = initiator::write_device_auth(&mut t, &device, &h, false).unwrap();
    live.send(dev_auth).await;
    send_app_record(
        &live,
        &mut t,
        br#"{"jsonrpc":"2.0","id":1,"method":"info","params":[]}"#,
    )
    .await;

    assert_eq!(
        live.recv_frame().await,
        (OP_CLOSE, 1, Bytes::from_static(&[CLOSE_REFUSED])),
        "revoked device must be refused after DeviceAuth verification"
    );
    // Let any spawned tasks / events settle.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no mode handler may run");
    assert!(!ctx.lock().online(&device.public));
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|e| !matches!(e, link::LinkEvent::LinkDevice { .. })),
        "no LinkDevice online/offline event may be published: {:?}",
        events.lock().unwrap()
    );

    // 2. Sub-case B: re-pair (re-activate) and verify cancelling via `matches_key` during the
    //    DeviceAuth window closes the conn immediately with CLOSE_NORMAL and no online event.
    ctx.lock().devices.insert(Row {
        id: dev_id.clone(),
        key: device.public,
        name: "Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 200,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(device.mlkem.as_ref().unwrap().public_b64()),
        v2_confirmed_ms: Some(200),
        mldsa_pub: Some(device.mldsa.as_ref().unwrap().public_b64()),
        v3_confirmed_ms: Some(200),
    });
    let (hs2, msg1_2) = initiator::session_v3(
        &device,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();
    let mut live2 = LiveConn::spawn_engine(&ctx, 2);
    live2.send(msg1_2).await;
    let (op, _, msg2_2) = live2.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (_t2, _, _h2) = initiator::finish_with_hash(hs2, &msg2_2).unwrap();
    let (op, _, _eng2) = live2.recv_frame().await;
    assert_eq!(op, OP_DATA);

    {
        let mut st = ctx.lock();
        for c in st.all_conns().filter(|c| c.matches_key(&device.public)) {
            c.cancel.cancel();
        }
        st.devices.remove(&dev_id);
    }
    assert_eq!(
        live2.recv_frame().await,
        (
            OP_CLOSE,
            2,
            Bytes::from_static(&[link::uplink::CLOSE_NORMAL])
        ),
        "pending_key cancellation during DeviceAuth window must close immediately"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|e| !matches!(e, link::LinkEvent::LinkDevice { .. })),
        "still no LinkDevice events: {:?}",
        events.lock().unwrap()
    );
}

#[tokio::test]
async fn v3_concurrent_tofu_race_pins_exactly_one_and_refuses_different_mldsa_key() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pq3_identity();
    let device_a = pq3_identity();
    // Same X25519 static key & ML-KEM seed as device_a, but a DIFFERENT ML-DSA-65 keypair.
    let mut other_mldsa_seed = [0u8; MLDSA65_SEED_LEN];
    rand::fill(&mut other_mldsa_seed);
    let device_b = Identity::from_private_and_pq(
        device_a.private,
        device_a.mlkem_seed().unwrap(),
        &other_mldsa_seed,
    );
    assert_eq!(device_a.public, device_b.public);
    assert_ne!(
        device_a.mldsa_public().unwrap(),
        device_b.mldsa_public().unwrap()
    );

    let mut devices = Devices::empty();
    devices.insert(Row {
        id: device_id(&device_a.public),
        key: device_a.public,
        name: "Upgrading Phone".into(),
        platform: "ios".into(),
        paired_at_ms: 100,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: Some(device_a.mlkem.as_ref().unwrap().public_b64()),
        v2_confirmed_ms: Some(100),
        mldsa_pub: None,
        v3_confirmed_ms: None,
    });
    let (ctx, calls) = test_ctx(
        dir.path(),
        engine.clone(),
        None,
        devices,
        PendingRows::new(None, None),
    );

    // Open BOTH first-v3 TOFU sessions concurrently so both see need_mldsa_pub = true.
    let (hs_a, msg1_a) = initiator::session_v3(
        &device_a,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();
    let (hs_b, msg1_b) = initiator::session_v3(
        &device_b,
        &engine.public,
        engine.mlkem_public().unwrap(),
        engine.mldsa_public().unwrap(),
        0,
    )
    .unwrap();

    let mut live_a = LiveConn::spawn_engine(&ctx, 1);
    let mut live_b = LiveConn::spawn_engine(&ctx, 2);
    live_a.send(msg1_a).await;
    live_b.send(msg1_b).await;

    let (op, _, msg2_a) = live_a.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut t_a, hello_a_bytes, h_a) = initiator::finish_with_hash(hs_a, &msg2_a).unwrap();
    let hello_a: serde_json::Value = serde_json::from_slice(&hello_a_bytes).unwrap();
    assert_eq!(hello_a["need_mldsa_pub"], true);
    let (op, _, eng_a) = live_a.recv_frame().await;
    assert_eq!(op, OP_DATA);
    initiator::verify_engine_auth_session(&mut t_a, &eng_a, engine.mldsa_public().unwrap(), &h_a)
        .unwrap();

    let (op, _, msg2_b) = live_b.recv_frame().await;
    assert_eq!(op, OP_DATA);
    let (mut t_b, hello_b_bytes, h_b) = initiator::finish_with_hash(hs_b, &msg2_b).unwrap();
    let hello_b: serde_json::Value = serde_json::from_slice(&hello_b_bytes).unwrap();
    assert_eq!(hello_b["need_mldsa_pub"], true);
    let (op, _, eng_b) = live_b.recv_frame().await;
    assert_eq!(op, OP_DATA);
    initiator::verify_engine_auth_session(&mut t_b, &eng_b, engine.mldsa_public().unwrap(), &h_b)
        .unwrap();

    // Send DeviceAuth + pipelined `info` RPC on both sessions concurrently.
    let dev_auth_a = initiator::write_device_auth(&mut t_a, &device_a, &h_a, true).unwrap();
    let dev_auth_b = initiator::write_device_auth(&mut t_b, &device_b, &h_b, true).unwrap();
    live_a.send(dev_auth_a).await;
    send_app_record(
        &live_a,
        &mut t_a,
        br#"{"jsonrpc":"2.0","id":1,"method":"info","params":[]}"#,
    )
    .await;
    live_b.send(dev_auth_b).await;
    send_app_record(
        &live_b,
        &mut t_b,
        br#"{"jsonrpc":"2.0","id":2,"method":"info","params":[]}"#,
    )
    .await;

    let (frame_a, frame_b) = tokio::join!(live_a.recv_frame(), live_b.recv_frame());
    let (winner_a, winner_b) = (frame_a.0 == OP_DATA, frame_b.0 == OP_DATA);
    assert_ne!(
        winner_a, winner_b,
        "exactly one concurrent TOFU session must succeed and the other must be refused: a={frame_a:?} b={frame_b:?}"
    );
    let (loser_frame, expected_pinned_b64) = if winner_a {
        let mut buf = vec![0u8; MAX_MSG];
        let n = t_a.read_message(&frame_a.2, &mut buf).unwrap();
        let resp: serde_json::Value = serde_json::from_slice(&buf[1..n]).unwrap();
        assert_eq!(resp["id"], 1);
        (frame_b, device_a.mldsa.as_ref().unwrap().public_b64())
    } else {
        let mut buf = vec![0u8; MAX_MSG];
        let n = t_b.read_message(&frame_b.2, &mut buf).unwrap();
        let resp: serde_json::Value = serde_json::from_slice(&buf[1..n]).unwrap();
        assert_eq!(resp["id"], 2);
        (frame_a, device_b.mldsa.as_ref().unwrap().public_b64())
    };
    assert_eq!(loser_frame.0, OP_CLOSE);
    assert_eq!(loser_frame.2, Bytes::from_static(&[CLOSE_REFUSED]));

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "only the winning TOFU session's mode handler may run"
    );
    {
        let st = ctx.lock();
        let row = st.devices.by_key(&device_a.public).unwrap();
        assert_eq!(row.mldsa_pub.as_deref(), Some(expected_pinned_b64.as_str()));
        assert!(row.v3_confirmed_ms.is_some());
    }

    // Confirm confirm_v3 directly refuses a different mldsa_pub too.
    assert!(
        !ctx.lock()
            .devices
            .confirm_v3(&device_a.public, Some("different-key".into()), 999),
        "confirm_v3 must refuse mismatched mldsa_pub"
    );
    live_a.cancel.cancel();
    live_b.cancel.cancel();
}

#[test]
fn link3_deterministic_vectors_match_fixture() {
    let generated = generate_vectors();
    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("link3_vectors.json");

    if std::env::var("LINK3_VECTORS_WRITE").as_deref() == Ok("1") {
        std::fs::create_dir_all(fixture_path.parent().unwrap()).unwrap();
        let json = serde_json::to_string_pretty(&generated).unwrap() + "\n";
        std::fs::write(&fixture_path, json).unwrap();
    }

    let raw = std::fs::read_to_string(&fixture_path).unwrap_or_else(|e| {
        panic!(
            "failed to read {}: {e} (run with LINK3_VECTORS_WRITE=1 to generate)",
            fixture_path.display()
        )
    });
    let checked_in: Link3Vectors = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        generated, checked_in,
        "link3_vectors.json drifted (re-run with LINK3_VECTORS_WRITE=1 if intentional)"
    );
}
