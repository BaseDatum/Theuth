//! End-to-end integration tests for Surface A (design 241 §3.1):
//! hybrid Ed25519 + ML-DSA-65 mesh identity, binding verification, pairing exchange,
//! `Msg::PqIdentity` transitive propagation, persistence across restarts, and ticket hygiene.

#![cfg(not(target_os = "ios"))]

use std::sync::Arc;
use std::time::Duration;

use mesh::identity::{self, Identity};
use mesh::net::{BindOpts, Net};
use mesh::store::Store;
use mesh::types::HubPref;

async fn bind_dir(name: &str, dir: &std::path::Path) -> Arc<Net> {
    let id = Identity::load_or_create(&dir.join(mesh::DIR)).unwrap();
    let store = Store::open(&dir.join(mesh::DB), id.id()).await.unwrap();
    Net::bind_with_pq(
        BindOpts {
            secret: id.secret,
            relay: String::new(),
            discovery: false,
            bind_addr: Some("127.0.0.1:0".parse().unwrap()),
            storm_frames_per_sec: 50,
            first_seen_ms: id.first_seen_ms,
            vault: None,
            mdns: None,
        },
        id.pq_secret,
        store,
        name.into(),
        HubPref::Eligible,
    )
    .await
    .unwrap()
}

async fn eventually(secs: u64, mut f: impl AsyncFnMut() -> bool) -> bool {
    for _ in 0..secs * 40 {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn net_pq_api_pairing_exchange_persistence_and_ticket_hygiene() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();

    let a = bind_dir("a", dir_a.path()).await;
    let b = bind_dir("b", dir_b.path()).await;

    // 1. Public PQ signing & binding API on Net.
    let msg = b"theuth hybrid mesh test message";
    let sig_bytes = a.sign_pq(msg);
    assert_eq!(sig_bytes.len(), pqsig::SIG_LEN);
    let sig = pqsig::Signature::from_bytes(&sig_bytes).expect("valid ML-DSA-65 signature");
    a.pq_public().verify(msg, &sig).expect("signature verifies");

    let a_binding = a.pq_binding();
    assert_eq!(
        identity::verify_binding(&a_binding, &a.endpoint.id()),
        Ok(a.pq_public())
    );
    assert_eq!(a.peer_pq_key(&b.id.0), None);
    assert_eq!(b.peer_pq_key(&a.id.0), None);

    // 2. Pairing strings and remote tickets MUST NEVER embed ML-DSA keys or signatures.
    let pair_str = a.pairing_string().await;
    let ticket = a.remote_ticket(60_000).await;
    let a_pq_b64 = a.pq_public().to_b64url();
    assert!(
        pair_str.len() < 1024 && !pair_str.contains(&a_pq_b64),
        "pairing string must remain compact without ML-DSA key material (len={})",
        pair_str.len()
    );
    assert!(
        ticket.len() < 1024 && !ticket.contains(&a_pq_b64),
        "remote ticket must remain compact without ML-DSA key material (len={})",
        ticket.len()
    );

    // 3. Pairing exchanges PQ bindings immediately via PairHello/PairAck + PqIdentity.
    b.add_peer(&pair_str).await.unwrap();
    let a_pq = a.pq_public();
    let b_pq = b.pq_public();
    let a_id = a.id.0.clone();
    let b_id = b.id.0.clone();

    assert!(
        eventually(5, async || a.peer_pq_key(&b_id) == Some(b_pq.clone())).await,
        "a should pin b's ML-DSA-65 key"
    );
    assert!(
        eventually(5, async || b.peer_pq_key(&a_id) == Some(a_pq.clone())).await,
        "b should pin a's ML-DSA-65 key"
    );

    // 4. Restarting A from the same data_dir keeps its own ML-DSA key stable and
    //    hydrates B's pinned PQ key from peer_pq_keys even while B is offline.
    a.shutdown().await;
    b.shutdown().await;

    let a2 = bind_dir("a", dir_a.path()).await;
    assert_eq!(a2.id.0, a_id);
    assert_eq!(
        a2.pq_public(),
        a_pq,
        "identity-mldsa must persist stably across restarts"
    );
    assert_eq!(
        a2.peer_pq_key(&b_id),
        Some(b_pq),
        "peer_pq_keys must hydrate Net::peer_pq_key on restart before reconnect"
    );
    a2.shutdown().await;
}

#[tokio::test]
async fn transitive_pq_identity_propagates_while_second_peer_is_offline() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let dir_c = tempfile::tempdir().unwrap();

    let a = bind_dir("a", dir_a.path()).await;
    let b = bind_dir("b", dir_b.path()).await;
    let b_id = b.id.0.clone();
    let b_pq = b.pq_public();

    // A and B pair and pin each other's PQ keys.
    b.add_peer(&a.pairing_string().await).await.unwrap();
    assert!(
        eventually(5, async || a.peer_pq_key(&b_id) == Some(b_pq.clone())).await,
        "a should pin b before b goes offline"
    );

    // Shut down B completely before C ever joins.
    b.shutdown().await;

    // C pairs with A; A's PairAck gives C peer B, and A's on-connect Msg::PqIdentity
    // carries B's verified binding in `peers`.
    let c = bind_dir("c", dir_c.path()).await;
    c.add_peer(&a.pairing_string().await).await.unwrap();

    assert!(
        eventually(5, async || c.peer_pq_key(&a.id.0) == Some(a.pq_public())).await,
        "c should pin a's PQ key"
    );
    assert!(
        eventually(5, async || c.peer_pq_key(&b_id) == Some(b_pq.clone())).await,
        "c should learn offline peer b's PQ key transitively via A's Msg::PqIdentity"
    );

    a.shutdown().await;
    c.shutdown().await;
}

#[test]
fn stored_self_id_is_read_only_and_does_not_create_mldsa() {
    let dir = tempfile::tempdir().unwrap();
    let mesh_dir = dir.path().join(mesh::DIR);
    assert_eq!(mesh::stored_self_id(dir.path()), None);

    // Create only Ed25519 identity (simulating a pre-241 data dir).
    std::fs::create_dir_all(&mesh_dir).unwrap();
    let sk = mesh::iroh::SecretKey::generate();
    std::fs::write(mesh_dir.join("identity"), sk.to_bytes()).unwrap();

    assert_eq!(
        mesh::stored_self_id(dir.path()),
        Some(sk.public().to_string())
    );
    assert!(
        !mesh_dir.join(identity::MLDSA_FILE).exists(),
        "stored_self_id must not create identity-mldsa"
    );
}
