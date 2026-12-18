//! 191 P2 end to end on loopback (the design's rig cases): our machines are one mesh (paired
//! in their mesh stores; `replicate` plays the record replica between them), a contact's
//! machines are another, every engine its own endpoint, store and agent. A "stale" or
//! "offline" contact machine is one whose own roster state is written back to an older one.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::contacts::{records, rosters};

/// Poll `cond` (it may `.await`) until it holds, 20 s at most.
macro_rules! until_true {
    ($what:expr, $cond:expr) => {{
        let mut ok = false;
        for _ in 0..400 {
            if $cond {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(ok, "timed out waiting for {}", $what);
    }};
}

/// The record replica between two machines of one mesh, the heads rows included.
async fn replicate(from: &Engine, to: &Engine) {
    replicate_rows(from, to, true).await;
}

fn entry(id: &str) -> mesh::pairing::PeerEntry {
    mesh::pairing::PeerEntry {
        id: mesh::EngineId(id.to_owned()),
        name: id[..8].to_owned(),
        addrs: Vec::new(),
        hub_pref: mesh::HubPref::Eligible,
        added_ms: mesh::identity::now_ms(),
        removed_ms: None,
    }
}

/// `a` and `b` are machines of one mesh (paired over loopback so they also exchange
/// `Msg::PqIdentity` bindings, as real mesh engines do).
async fn mesh_pair(a: &Engine, b: &Engine) {
    let a_eid: iroh::EndpointId = a.eid().parse().unwrap();
    let b_eid: iroh::EndpointId = b.eid().parse().unwrap();
    if !a.net.is_paired(&b_eid) && !b.net.is_paired(&a_eid) {
        let ticket = b.net.pairing_string().await;
        a.net.add_peer(&ticket).await.unwrap();
        until_true!(
            "mesh peers exchange PQ bindings",
            a.net.peer_pq_key(&b.eid()).is_some() && b.net.peer_pq_key(&a.eid()).is_some()
        );
    } else {
        if !a.net.is_paired(&b_eid) {
            a.net.merge_peers(&[entry(&b.eid())], None).await.unwrap();
        }
        if !b.net.is_paired(&a_eid) {
            b.net.merge_peers(&[entry(&a.eid())], None).await.unwrap();
        }
    }
}

async fn mesh_add(a: &Engine, id: &str) {
    a.net.merge_peers(&[entry(id)], None).await.unwrap();
}

async fn mesh_remove(a: &Engine, id: &str) {
    a.net
        .remove_peer(&mesh::EngineId(id.to_owned()))
        .await
        .unwrap();
}

fn admits(e: &Engine, other: &str) -> bool {
    matches!(e.ctx.gate(other), IrohGate::Contact { .. })
}

fn fake_eid() -> String {
    iroh::SecretKey::generate().public().to_string()
}

/// The one live record of `e` and its roster state.
async fn state(e: &Engine) -> (String, Option<rosters::Local>) {
    let r = e.ctx.records().await.unwrap();
    let id = r
        .contacts
        .iter()
        .find(|c| c.removed_ms.is_none())
        .expect("a live record")
        .id
        .clone();
    let l = records::local_of(&r, &id);
    (id, l)
}

async fn version(e: &Engine) -> Option<u64> {
    state(e).await.1.map(|l| l.head().version)
}

/// `e`'s own heads row of its record: `(version, conflict)`.
async fn my_head(e: &Engine) -> Option<(u64, bool)> {
    let r = e.ctx.records().await.unwrap();
    r.heads
        .iter()
        .find(|h| h.machine.as_deref() == Some(e.eid().as_str()))
        .map(|h| (h.version.unwrap_or(0) as u64, h.conflict == Some(1)))
}

/// Write `l` back as `e`'s state (and its heads row): the machine was offline (stale). The
/// card fetches the last pushes started land first.
async fn rewind(e: &Engine, record: &str, l: &rosters::Local) {
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let w = vec![
        records::local_row(record, l),
        records::head_row(record, &e.eid(), l, false),
    ];
    e.ctx
        .agents()
        .unwrap()
        .ask(agent::communication::network::WriteContactRecords(w))
        .await
        .unwrap();
    e.ctx.reconcile_now().await.unwrap();
}

/// Each of `engines` learns the others' direct addresses (what the relay, discovery or a
/// past connection gives a real machine; these engines have none of them), restaged.
async fn introduce(engines: &[&Engine]) {
    for a in engines {
        for b in engines.iter().filter(|b| b.eid() != a.eid()) {
            a.ctx
                .agents()
                .unwrap()
                .ask(agent::communication::network::SetContactAddrs {
                    eid: b.eid(),
                    addrs: b.addrs().iter().map(ToString::to_string).collect(),
                })
                .await
                .unwrap();
        }
        let _ = a.ctx.tick().await;
    }
}

/// Our n1 and n2 (one mesh) and a contact `c` paired with n1: `c` bases on n1's version 1
/// (n1 and n2), n2 gets the record, co-signs, and verifies `c` from its pin by a proof path.
async fn our_two_and(c: &Engine) -> (Engine, Engine) {
    let lan = Lan::default();
    let n1 = engine("n1", &lan, true, cfg(600)).await;
    let n2 = engine("n2", &lan, true, cfg(600)).await;
    mesh_pair(&n1, &n2).await;
    introduce(&[&n1, &n2, c]).await;
    paired(&n1, c).await;
    until_true!("c bases on n1's roster and admits n2", admits(c, &n2.eid()));
    replicate(&n1, &n2).await;
    assert!(n2.ctx.tick().await);
    assert!(
        !admits(&n2, &c.eid()),
        "based on n1, not verified on n2 yet: never the pin alone"
    );
    n2.ctx.roster_round().await;
    assert!(admits(&n2, &c.eid()), "n2 verified c from its pin");
    until_true!(
        "c has n2's co-signature",
        state(c)
            .await
            .1
            .is_some_and(|l| l.signers.contains(&n2.eid()))
    );
    (n1, n2)
}

/// Rig 4a and 8: removing the pairing machine n1 (on n2) signs a roster without it, pushed;
/// the contact refuses n1 and reaches n2. Offline across ten more versions (only the last
/// eight carried), it jumps to the first one a member it trusts signed and replays to the
/// latest: n1 and n2 back, the passing n5s refused.
#[tokio::test]
async fn removing_the_pairing_machine_leaves_the_others_and_a_stale_contact_catches_up() {
    let lan = Lan::default();
    let c = engine("c", &lan, true, cfg(600)).await;
    let (n1, n2) = our_two_and(&c).await;
    assert_eq!(version(&c).await, Some(1));
    assert_ne!(
        c.net.a2a_path(&n1.eid()),
        mesh::PeerPath::Offline,
        "c and n1 are connected"
    );
    mesh_remove(&n2, &n1.eid()).await;
    assert!(n2.ctx.tick().await, "a membership change signs");
    until_true!(
        "c accepted version 2 without n1",
        version(&c).await == Some(2) && !admits(&c, &n1.eid()) && admits(&c, &n2.eid())
    );
    assert_eq!(c.ctx.gate(&n1.eid()), IrohGate::Refuse);
    // Review SHOULD 2 (D2 step 6): the dropped machine's open connections closed with it.
    until_true!(
        "n1's connections closed",
        c.net.a2a_path(&n1.eid()) == mesh::PeerPath::Offline
    );
    assert!(c.ctx.refresh_offers(&n2.eid()).await, "C reaches n2");

    // Case 8: n1 is back; ten changes (an n5 added, removed, five times): versions 3..13.
    mesh_add(&n2, &n1.eid()).await;
    assert!(n2.ctx.tick().await);
    let (record, Some(at3)) = ({
        until_true!("c at 3", version(&c).await == Some(3));
        state(&c).await
    }) else {
        panic!("c has a state")
    };
    let mut gone = Vec::new();
    for _ in 0..5 {
        let n5 = fake_eid();
        mesh_add(&n2, &n5).await;
        assert!(n2.ctx.tick().await);
        mesh_remove(&n2, &n5).await;
        assert!(n2.ctx.tick().await);
        gone.push(n5);
    }
    until_true!("the pushes landed", version(&c).await == Some(13));
    // C was offline all along: back at version 3. Its card from n2 carries 6..13 only.
    rewind(&c, &record, &at3).await;
    assert_eq!(version(&c).await, Some(3));
    let carried = n2.ctx.carried_to(&c.eid()).await.unwrap();
    let versions: BTreeSet<u64> = carried.chains[0]
        .versions
        .iter()
        .map(|v| v.version)
        .collect();
    assert_eq!(versions, (6..=13).collect(), "the last eight");
    assert!(c.ctx.refresh_offers(&n2.eid()).await);
    assert_eq!(version(&c).await, Some(13), "jumped to 6, replayed to 13");
    assert!(admits(&c, &n1.eid()) && admits(&c, &n2.eid()));
    for n5 in &gone {
        assert_eq!(c.ctx.gate(n5), IrohGate::Refuse);
    }
    // D8 (P4): c's row lists our machines as c accepted them: n1 and n2 now, then as `left`
    // the passing n5s its history kept (versions 6..12: the first n5 was only in version 4,
    // which c skipped), by their short ids (no card of theirs was ever fetched); n2 by its
    // card's machine. The record was paired on c.
    let row = c.ctx.contact_list().remove(0);
    assert!(row.machines[..2].iter().all(|m| !m.left), "current first");
    assert_eq!(
        row.machines[..2]
            .iter()
            .map(|m| m.eid.clone())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([n1.eid(), n2.eid()])
    );
    let left = &row.machines[2..];
    assert_eq!(
        left.iter().map(|m| m.eid.clone()).collect::<BTreeSet<_>>(),
        gone[1..].iter().cloned().collect::<BTreeSet<_>>()
    );
    assert!(left.iter().all(|m| m.left && m.name == m.eid[..8]));
    let n2_row = row.machines.iter().find(|m| m.eid == n2.eid()).unwrap();
    assert_eq!(n2_row.name, mesh::self_name(), "from n2's card");
    assert_eq!(row.paired_on, Some(c.eid()));
    assert_eq!((row.problem, row.problem_kind), (None, None));
    // Our side keeps the hop chain from the pin plus the last eight, nothing else.
    let r = n2.ctx.records().await.unwrap();
    let kept: BTreeSet<u64> = records::chain_copies(&r, &state(&n2).await.0)
        .iter()
        .map(|c| c.version)
        .collect();
    assert!(
        kept.contains(&1) && kept.contains(&13) && !kept.contains(&4),
        "{kept:?}"
    );
    // Review SHOULD 3: a push is ingested under the contact's permit, before its 204 (no
    // task outlives the request).
    rewind(&c, &record, &at3).await;
    let body = serde_json::to_vec(&carried).unwrap();
    let (s, _) = crate::contacts::offers::call_with(
        &n2.net,
        &c.eid(),
        hyper::Method::POST,
        crate::contacts::offers::NOTICE_PATH,
        Some(body.into()),
    )
    .await
    .unwrap();
    assert_eq!(s, hyper::StatusCode::NO_CONTENT);
    assert_eq!(version(&c).await, Some(13), "ingested before the answer");
}

/// Rig 9: a new contact machine c2 after our pin n1 retired: it has the record and c1's
/// heads row but no state, dials n2 found only through c1's untrusted hints, verifies the
/// proof path from the pin itself and ends at our latest: n2 admitted, n1 refused. With n2
/// gone too, a third machine cannot bootstrap: it denies, and never admits n1.
#[tokio::test]
async fn a_fresh_contact_machine_bootstraps_from_the_retired_pin_or_denies() {
    let lan = Lan::default();
    let c1 = engine("c1", &lan, true, cfg(600)).await;
    let (n1, n2) = our_two_and(&c1).await;
    mesh_remove(&n2, &n1.eid()).await;
    assert!(n2.ctx.tick().await);
    until_true!("c1 at version 2", version(&c1).await == Some(2));
    n1.net.shutdown().await;
    // c2 joins c1's mesh: c1's roster (signed for n2) now lists it.
    let c2 = engine("c2", &lan, true, cfg(600)).await;
    mesh_pair(&c1, &c2).await;
    introduce(&[&c1, &c2, &n2]).await;
    assert!(c1.ctx.tick().await);
    until_true!("n2 admits c2", admits(&n2, &c2.eid()));
    replicate(&c1, &c2).await;
    assert!(c2.ctx.tick().await);
    assert!(!admits(&c2, &n1.eid()) && !admits(&c2, &n2.eid()));
    let row = c2.ctx.contact_list().remove(0);
    assert_eq!(row.problem.as_deref(), Some(rosters::NOT_VERIFIED));
    assert_eq!(
        row.problem_kind,
        Some(crate::contacts::ProblemKind::Refused),
        "D8: cannot verify is refused, with Remove"
    );
    assert_eq!(
        row.machines
            .iter()
            .map(|m| m.eid.clone())
            .collect::<Vec<_>>(),
        vec![n1.eid()],
        "no roster based here: its pin"
    );
    c2.ctx.roster_round().await;
    assert_eq!(
        version(&c2).await,
        Some(2),
        "verified from the pin, through n2"
    );
    assert!(admits(&c2, &n2.eid()));
    assert_eq!(c2.ctx.gate(&n1.eid()), IrohGate::Refuse);
    // n2 gone too: a third machine cannot verify anything.
    n2.net.shutdown().await;
    let c3 = engine("c3", &lan, true, cfg(600)).await;
    mesh_pair(&c1, &c3).await;
    introduce(&[&c1, &c3]).await;
    replicate(&c1, &c3).await;
    assert!(c3.ctx.tick().await);
    c3.ctx.roster_round().await;
    assert_eq!(version(&c3).await, None);
    assert_eq!(
        c3.ctx.gate(&n1.eid()),
        IrohGate::Refuse,
        "never the retired pin"
    );
    assert_eq!(
        c3.ctx.contact_list()[0].problem.as_deref(),
        Some(rosters::NOT_VERIFIED)
    );
}

/// Rig 10: c3 took a rogue version 3 from the removed n1 while stale (our chain at 2): no
/// conflict while our chain stops short of 3 (c3 alone follows it: the limit). Once we sign
/// an honest version 3, c1's path reaches it with another hash: conflict, and every machine
/// of the contact denies, with the problem said. Version 3 asked of n2 before it existed is
/// an inflation observation there.
#[tokio::test]
async fn a_divergence_is_a_conflict_only_once_our_chain_reaches_it() {
    let lan = Lan::default();
    let c1 = engine("c1", &lan, true, cfg(600)).await;
    let c3 = engine("c3", &lan, true, cfg(600)).await;
    mesh_pair(&c1, &c3).await;
    let (n1, n2) = our_two_and(&c1).await;
    introduce(&[&n1, &n2, &c1, &c3]).await;
    replicate(&c1, &c3).await;
    assert!(c3.ctx.tick().await);
    c3.ctx.roster_round().await;
    assert_eq!(version(&c3).await, Some(1), "c3 verified from the pin");
    let (record, Some(at1)) = state(&c3).await else {
        panic!("a state")
    };
    mesh_remove(&n2, &n1.eid()).await;
    assert!(n2.ctx.tick().await);
    until_true!(
        "c1 and c3 at 2",
        version(&c1).await == Some(2) && version(&c3).await == Some(2)
    );
    // c3 was off: still at 1. The removed n1, modified, signs 3 = {n1, Z1}; c3 takes it.
    rewind(&c3, &record, &at1).await;
    let chain = at1.chain.clone();
    let rogue = rosters::sign_with_pq(
        &chain,
        3,
        &[n1.eid(), fake_eid()],
        &n1.eid(),
        &|m| n1.net.sign(m),
        &|m| n1.net.sign_pq(m),
    );
    let carried = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            std::slice::from_ref(&rogue),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    assert!(c3.ctx.ingest(&carried, &n1.eid()).await);
    assert_eq!(state(&c3).await.1.unwrap().head().hash, rogue.hash());
    // c1 sees c3's head: its path from n2 stops at 2 short of 3: no conflict.
    replicate(&c3, &c1).await;
    assert!(c1.ctx.tick().await);
    c1.ctx.roster_round().await;
    assert_eq!(my_head(&c1).await, Some((2, false)));
    assert!(
        admits(&c1, &n2.eid()),
        "no deny while our chain stops short"
    );
    // An honest version 3 on our side: c1 takes it; the poisoned c3 refuses the push.
    mesh_add(&n2, &fake_eid()).await;
    assert!(n2.ctx.tick().await);
    until_true!(
        "c1 at an honest 3",
        state(&c1)
            .await
            .1
            .is_some_and(|l| l.head().version == 3 && l.head().hash != rogue.hash())
    );
    c1.ctx.roster_round().await;
    assert_eq!(my_head(&c1).await, Some((3, true)), "conflict at 3");
    assert!(!admits(&c1, &n2.eid()));
    replicate(&c1, &c3).await;
    assert!(c3.ctx.tick().await);
    for c in [&c1, &c3] {
        assert_eq!(
            c.ctx.contact_list()[0].problem.as_deref(),
            Some(rosters::DISAGREE)
        );
        assert!(!admits(c, &n1.eid()) && !admits(c, &n2.eid()));
    }
    // n2 saw c1 ask for version 3 above its latest (2), then a head at 3 it never signed.
    assert!(n2.ctx.rosters.lock().seen.values().any(|(_, n)| *n >= 1));

    // Review MUST 2. Our mesh unreachable (n2 down; n1, removed, serves a path short of 3):
    // a round proves nothing, and c1's flag stands.
    n2.net.shutdown().await;
    c1.ctx.roster_round().await;
    assert_eq!(
        my_head(&c1).await,
        Some((3, true)),
        "a failed or short fetch keeps the flag"
    );
    assert!(!admits(&c1, &n2.eid()));
    // A slow round (its fetches still running): the next round still stamps the flag.
    let before = stamp_of(&c1, &c1.eid()).await;
    c1.ctx.rosters.lock().busy = true;
    tokio::time::sleep(Duration::from_millis(5)).await;
    c1.ctx.roster_round().await;
    assert!(stamp_of(&c1, &c1.eid()).await > before, "stamped again");
    // c3 gets c1's row stamped by a clock an hour behind: still denied. Unchanged, it expires
    // only after three of c3's own rounds (its fetches held off: they would dial n2).
    replicate(&c1, &c3).await;
    let skewed = mesh::identity::now_ms() as i64 - 3_600_000;
    c3.ctx
        .agents()
        .unwrap()
        .ask(agent::communication::network::WriteContactRecords(vec![
            agent::store::contacts::RecordWrite::new(
                agent::store::contacts::RecordTable::Heads,
                format!("{record}|{}", c1.eid()),
                vec![("at_ms", agent::store::contacts::Cell::Int(skewed))],
            ),
        ]))
        .await
        .unwrap();
    c3.ctx.reconcile_now().await.unwrap();
    c3.ctx.rosters.lock().busy = true;
    for round in 1..=4 {
        c3.ctx.roster_round().await;
        let problem = c3.ctx.contact_list()[0].problem.clone();
        assert_eq!(
            problem.as_deref() == Some(rosters::DISAGREE),
            round <= 3,
            "round {round}: {problem:?}"
        );
    }
}

/// When `e`'s copy of `machine`'s heads row was last stamped.
async fn stamp_of(e: &Engine, machine: &str) -> Option<i64> {
    e.ctx
        .records()
        .await
        .unwrap()
        .heads
        .iter()
        .find(|h| h.machine.as_deref() == Some(machine))
        .and_then(|h| h.at_ms)
}

/// Rig 12 and 13: n1 and n2 partitioned each sign a different version 2 (n5 through one, n6
/// through the other); a contact machine on each. Healed, the machines' heads differ at one
/// version: each fetches a path that holds both contents, the lower switches to the higher
/// hash, no conflict is ever set, and our side signs version 3 with n5 and n6. A machine
/// that missed both version-2 signings jumps from 1 to 3 through an old member's copy.
#[tokio::test]
async fn a_same_version_fork_converges_without_a_conflict() {
    let lan = Lan::default();
    let c1 = engine("c1", &lan, true, cfg(600)).await;
    let c2 = engine("c2", &lan, true, cfg(600)).await;
    mesh_pair(&c1, &c2).await;
    let (n1, n2) = our_two_and(&c1).await;
    introduce(&[&n1, &n2, &c1, &c2]).await;
    replicate(&c1, &c2).await;
    assert!(c2.ctx.tick().await);
    c2.ctx.roster_round().await;
    let (record, Some(at1)) = state(&c2).await else {
        panic!("a state")
    };
    assert_eq!(at1.head().version, 1);
    let (n5, n6) = (fake_eid(), fake_eid());
    mesh_add(&n1, &n5).await;
    mesh_add(&n2, &n6).await;
    let copies = |e: &Engine| {
        let e = e.ctx.clone();
        async move {
            let r = e.records().await.unwrap();
            records::chain_copies(&r, &r.contacts[0].id)
        }
    };
    let v2 = |e: &Engine| {
        let copies = copies(e);
        async move { copies.await.into_iter().find(|c| c.version == 2) }
    };
    // Another reconcile (a pairing retry, a notice's refresh, a members push) may take the
    // membership change first, or a failed one pause the next: tick() proves nothing here;
    // each machine holding its version-2 copy does.
    until_true!("both sign version 2", {
        let _ = n1.ctx.tick().await;
        let _ = n2.ctx.tick().await;
        v2(&n1).await.is_some() && v2(&n2).await.is_some()
    });
    let a = v2(&n1).await.unwrap();
    let b = v2(&n2).await.unwrap();
    assert_ne!(a.hash(), b.hash(), "a fork at version 2");
    let (low, high) = if a.hash() < b.hash() { (a, b) } else { (b, a) };
    until_true!(
        "both pushes in",
        version(&c1).await == Some(2) && version(&c2).await == Some(2)
    );
    // c1 holds the lower, c2 the higher (as if each heard one side only).
    let mut on_low = at1.clone();
    rosters::advance(&mut on_low, std::slice::from_ref(&low), &mut 0, None);
    rewind(&c1, &record, &on_low).await;
    let mut on_high = at1.clone();
    rosters::advance(&mut on_high, std::slice::from_ref(&high), &mut 0, None);
    rewind(&c2, &record, &on_high).await;
    // Healed: our rows meet.
    replicate(&n1, &n2).await;
    replicate(&n2, &n1).await;
    replicate(&c1, &c2).await;
    replicate(&c2, &c1).await;
    let _ = c1.ctx.tick().await;
    let _ = c2.ctx.tick().await;
    c1.ctx.roster_round().await;
    c2.ctx.roster_round().await;
    for c in [&c1, &c2] {
        assert_eq!(state(c).await.1.unwrap().head().hash, high.hash());
        assert_eq!(
            my_head(c).await.map(|h| h.1),
            Some(false),
            "never a conflict"
        );
        assert!(admits(c, &n1.eid()) && admits(c, &n2.eid()));
    }
    // Our side: both learn both newcomers and sign 3 with them.
    mesh_add(&n1, &n6).await;
    mesh_add(&n2, &n5).await;
    assert!(n1.ctx.tick().await);
    until_true!(
        "c1 and c2 at 3",
        version(&c1).await == Some(3) && version(&c2).await == Some(3)
    );
    let l = state(&c1).await.1.unwrap();
    assert!(l.head().members.contains(&n5) && l.head().members.contains(&n6));
    // Rig 13: c2 had missed both version-2 signings: from 1 it jumps to 3.
    rewind(&c2, &record, &at1).await;
    assert!(c2.ctx.refresh_offers(&n1.eid()).await);
    assert_eq!(version(&c2).await, Some(3));
    replicate(&c2, &c1).await;
    let _ = c1.ctx.tick().await;
    c1.ctx.roster_round().await;
    assert_eq!(my_head(&c1).await, Some((3, false)));
}

/// Rig 14: the pin n1, modified, holds a chain to version 20 our other machines never
/// signed. A fresh machine with a peer at our real head adopts nothing from it ("cannot
/// verify"); with no peer at all it follows the verified path (the limit class). A synced
/// n2 asked for version 20 twice raises the alert, and denies nothing.
#[tokio::test]
async fn an_inflated_path_from_the_pin_is_never_adopted_beside_a_peer_and_alerts() {
    use agent::store::contacts::RecordWrite;
    let lan = Lan::default();
    let c1 = engine("c1", &lan, true, cfg(600)).await;
    let c4 = engine("c4", &lan, true, cfg(600)).await;
    mesh_pair(&c1, &c4).await;
    let (n1, n2) = our_two_and(&c1).await;
    introduce(&[&n1, &n2, &c1, &c4]).await;
    let (chain, _) = state(&n1).await;
    // n1's own rows gain versions 2..20 of {n1, Z1}, signed by n1 (never replicated).
    let z1 = fake_eid();
    let rogue: Vec<RecordWrite> = (2..=20u64)
        .map(|v| {
            records::roster_row(&rosters::sign_with_pq(
                &chain,
                v,
                &[n1.eid(), z1.clone()],
                &n1.eid(),
                &|m| n1.net.sign(m),
                &|m| n1.net.sign_pq(m),
            ))
        })
        .collect();
    n1.ctx
        .agents()
        .unwrap()
        .ask(agent::communication::network::WriteContactRecords(rogue))
        .await
        .unwrap();
    // c4 beside c1 (at our real head, 1): the path from n1 verifies to 20, but no peer
    // holds it and n2's path agrees with nothing of it.
    replicate(&c1, &c4).await;
    assert!(c4.ctx.tick().await);
    c4.ctx.roster_round().await;
    assert_eq!(version(&c4).await, None);
    assert_eq!(
        c4.ctx.contact_list()[0].problem.as_deref(),
        Some(rosters::NOT_VERIFIED)
    );
    assert!(!admits(&c4, &n1.eid()));
    // A machine with no peer at all (nothing based): its pin's card leads it to 20.
    let c5 = engine("c5", &lan, true, cfg(600)).await;
    introduce(&[&c1, &c5]).await;
    replicate(&c1, &c5).await;
    let heads: Vec<RecordWrite> = c5
        .ctx
        .records()
        .await
        .unwrap()
        .heads
        .iter()
        .map(|h| RecordWrite::delete(agent::store::contacts::RecordTable::Heads, h.id.clone()))
        .collect();
    c5.ctx
        .agents()
        .unwrap()
        .ask(agent::communication::network::WriteContactRecords(heads))
        .await
        .unwrap();
    assert!(c5.ctx.tick().await);
    let from_pin = n1.ctx.carried_to(&c1.eid()).await.unwrap();
    assert!(c5.ctx.ingest(&from_pin, &n1.eid()).await);
    assert_eq!(version(&c5).await, Some(20), "the limit class");
    // The synced n2, asked twice (two refreshes apart) for 20 above its latest (1): alerted.
    let q = format!("chain={chain}&pin={}&from=0&to=20", n1.eid());
    n2.ctx.roster_path(&c1.eid(), &q).await.unwrap();
    for (at, _) in n2.ctx.rosters.lock().seen.values_mut() {
        *at -= crate::contacts::members::INFLATION_GAP;
    }
    n2.ctx.roster_path(&c1.eid(), &q).await.unwrap();
    let list = n2.ctx.contact_list();
    assert_eq!(
        list[0].problem.as_deref(),
        Some(rosters::inflated(&list[0].name).as_str())
    );
    assert_eq!(
        list[0].problem_kind,
        Some(crate::contacts::ProblemKind::Alert),
        "D8: the contact still works"
    );
    let items = super::super::FirstContactItems(Arc::downgrade(&n2.ctx))
        .items()
        .await;
    assert!(items.iter().any(|i| i.id.starts_with("contact_roster:")));
    assert!(admits(&n2, &c1.eid()), "an alert only: nothing denied");
}

/// Rig 4b: a modified n1 signs {n1, Z1} at a higher version; the contact follows it (the
/// stated limit: n1 and Z1 admitted, n2 refused). The remedy: n1 removed from our mesh, the
/// contact removed on both sides, a fresh pairing from n2: a new record and a new chain at
/// version 1; n1 and Z1 stay refused, the old record is never revived and its rows go, and
/// its deny entries do not block the new pairing.
#[tokio::test]
async fn a_rogue_member_is_the_limit_and_the_remedy_is_a_fresh_pairing() {
    let lan = Lan::default();
    let c = engine("c", &lan, true, cfg(600)).await;
    let (n1, n2) = our_two_and(&c).await;
    let (old_chain, _) = state(&n1).await;
    let z1 = fake_eid();
    let rogue = rosters::sign_with_pq(
        &old_chain,
        2,
        &[n1.eid(), z1.clone()],
        &n1.eid(),
        &|m| n1.net.sign(m),
        &|m| n1.net.sign_pq(m),
    );
    let carried = rosters::Carried {
        chains: vec![rosters::carried(
            &old_chain,
            std::slice::from_ref(&rogue),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    assert!(c.ctx.ingest(&carried, &n1.eid()).await);
    assert!(admits(&c, &n1.eid()) && admits(&c, &z1), "the stated limit");
    assert!(!admits(&c, &n2.eid()));
    // The remedy, on both sides.
    mesh_remove(&n2, &n1.eid()).await;
    let ours = n2.ctx.contact_list()[0].name.clone();
    n2.ctx
        .remove_contact(ContactRemove {
            name: ours,
            block: false,
        })
        .await
        .unwrap();
    let theirs = c.ctx.contact_list()[0].name.clone();
    c.ctx
        .remove_contact(ContactRemove {
            name: theirs,
            block: false,
        })
        .await
        .unwrap();
    let old_c = c.ctx.records().await.unwrap().contacts[0].id.clone();
    paired(&n2, &c).await;
    until_true!("c bases on the new chain", admits(&c, &n2.eid()));
    let r = c.ctx.records().await.unwrap();
    let fresh = r.contacts.iter().find(|x| x.removed_ms.is_none()).unwrap();
    assert_ne!(fresh.id, old_c, "a new record");
    assert!(
        r.contacts
            .iter()
            .any(|x| x.id == old_c && x.removed_ms.is_some())
    );
    let l = records::local_of(&r, &fresh.id).unwrap();
    assert_ne!(l.chain, old_chain, "a new chain");
    assert_eq!(
        (l.head().version, l.head().members.clone()),
        (1, vec![n2.eid()])
    );
    assert_eq!(c.ctx.gate(&n1.eid()), IrohGate::Refuse);
    assert_eq!(c.ctx.gate(&z1), IrohGate::Refuse);
    // Our side: the removed record's chain is never kept, signed or carried.
    let r = n2.ctx.records().await.unwrap();
    assert!(records::chain_copies(&r, &old_chain).is_empty());
}

/// Rig 7: a record from before any roster (C pinned n1 only, nothing based): a copy signed
/// by n2 alone is ignored (n2 is not its pin); n1's copy is its base, and then n1 and n2
/// are admitted.
#[tokio::test]
async fn an_existing_contact_bases_on_its_pins_copy_only() {
    use agent::store::contacts::{RecordTable, RecordWrite};
    let lan = Lan::default();
    let c = engine("c", &lan, true, cfg(600)).await;
    let (n1, n2) = our_two_and(&c).await;
    // Back to a P1 record on c: no state, no heads row.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let r = c.ctx.records().await.unwrap();
    let mut w: Vec<RecordWrite> = r
        .heads
        .iter()
        .map(|h| RecordWrite::delete(RecordTable::Heads, h.id.clone()))
        .collect();
    w.extend(
        r.local
            .iter()
            .map(|l| RecordWrite::delete(RecordTable::Local, l.record.clone())),
    );
    c.ctx
        .agents()
        .unwrap()
        .ask(agent::communication::network::WriteContactRecords(w))
        .await
        .unwrap();
    c.ctx.reconcile_now().await.unwrap();
    assert!(
        admits(&c, &n1.eid()) && !admits(&c, &n2.eid()),
        "its pin only"
    );
    let (chain, _) = state(&n2).await;
    let r = n2.ctx.records().await.unwrap();
    let by_n2: Vec<rosters::Copy> = records::chain_copies(&r, &chain)
        .into_iter()
        .filter(|x| x.signer == n2.eid())
        .collect();
    let only_n2 = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            &by_n2,
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    assert!(
        !c.ctx.ingest(&only_n2, &n1.eid()).await,
        "n2 is not its pin"
    );
    assert_eq!(version(&c).await, None);
    let from_n1 = n1.ctx.carried_to(&c.eid()).await.unwrap();
    assert!(c.ctx.ingest(&from_n1, &n1.eid()).await);
    let l = state(&c).await.1.unwrap();
    assert_eq!((l.base.as_str(), l.head().version), (n1.eid().as_str(), 1));
    assert!(admits(&c, &n1.eid()) && admits(&c, &n2.eid()));
}

/// The proof-path route serves only the caller's own records from one of that record's
/// pins (another chain, a pin that is not one, a stranger: refused).
#[tokio::test]
async fn the_proof_path_serves_only_the_callers_own_record_from_its_pin() {
    use hyper::StatusCode;
    let lan = Lan::default();
    let c = engine("c", &lan, true, cfg(600)).await;
    let (n1, _n2) = our_two_and(&c).await;
    let (chain, _) = state(&n1).await;
    let ok = n1
        .ctx
        .roster_path(&c.eid(), &format!("chain={chain}&pin={}&from=0", n1.eid()))
        .await
        .unwrap();
    assert_eq!(
        (ok.chain.as_str(), ok.versions[0].version),
        (chain.as_str(), 1)
    );
    let refused = |q: String| {
        let (n1, c) = (n1.ctx.clone(), c.eid());
        async move { n1.roster_path(&c, &q).await.unwrap_err().0 }
    };
    assert_eq!(
        refused(format!("chain={chain}&pin={}&from=0", c.eid())).await,
        StatusCode::FORBIDDEN,
        "not a pin of that record"
    );
    assert_eq!(
        refused(format!(
            "chain={}&pin={}&from=0",
            uuid::Uuid::now_v7(),
            n1.eid()
        ))
        .await,
        StatusCode::NOT_FOUND,
        "not the caller's record"
    );
    let stranger = fake_eid();
    assert_eq!(
        n1.ctx
            .roster_path(&stranger, &format!("chain={chain}&pin={}", n1.eid()))
            .await
            .unwrap_err()
            .0,
        StatusCode::UNAUTHORIZED
    );
    // A push body over 192 KiB: 413, over the wire.
    let big = bytes::Bytes::from(vec![b' '; rosters::NOTICE_BYTES_MAX + 1]);
    let (s, _) = crate::contacts::offers::call_with(
        &c.net,
        &n1.eid(),
        hyper::Method::POST,
        crate::contacts::offers::NOTICE_PATH,
        Some(big),
    )
    .await
    .unwrap();
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
}

/// Review SHOULD 6: three of our machines each run a ceremony with the same contact
/// machine. The endpoint row's pins hold all three, so after the third ceremony the second
/// machine is still a pin: its proof path is served (never 403) and its hop chain kept.
#[tokio::test]
async fn three_ceremonies_with_one_contact_machine_keep_every_pin() {
    let lan = Lan::default();
    let c = engine("c", &lan, true, cfg(600)).await;
    let (n1, n2) = our_two_and(&c).await;
    paired(&n2, &c).await;
    replicate(&n2, &n1).await;
    let n3 = engine("n3", &lan, true, cfg(600)).await;
    mesh_pair(&n1, &n3).await;
    mesh_pair(&n2, &n3).await;
    introduce(&[&n1, &n2, &n3, &c]).await;
    replicate(&n2, &n3).await;
    assert!(n2.ctx.tick().await, "n3 joined: a new version");
    until_true!("c admits n3", admits(&c, &n3.eid()));
    assert!(n3.ctx.tick().await);
    n3.ctx.roster_round().await;
    paired(&n3, &c).await;
    replicate(&n3, &n1).await;
    replicate(&n3, &n2).await;
    let (chain, _) = state(&n3).await;
    for n in [&n1, &n2, &n3] {
        let _ = n.ctx.tick().await;
        let r = n.ctx.records().await.unwrap();
        let row = r
            .endpoints
            .iter()
            .find(|e| e.eid.as_deref() == Some(c.eid().as_str()))
            .expect("c's pin row");
        assert_eq!(
            records::pinners(row),
            BTreeSet::from([n1.eid(), n2.eid(), n3.eid()]),
            "on {}",
            n.eid()
        );
        for pin in [&n1, &n2, &n3] {
            let path = n
                .ctx
                .roster_path(&c.eid(), &format!("chain={chain}&pin={}&from=0", pin.eid()))
                .await;
            assert!(path.is_ok(), "pin {} on {}: {path:?}", pin.eid(), n.eid());
        }
    }
}

/// A stand-in contact machine: every JSON-RPC call answers `code` (or a result), counted.
struct Answers(Option<i32>, Arc<std::sync::atomic::AtomicUsize>);

impl mesh::net::ContactAlpn for Answers {
    fn admit(&self, _: &str) -> bool {
        true
    }

    fn stream(
        &self,
        _: String,
        stream: Box<dyn replica::ByteStream>,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        let (code, hits) = (self.0, self.1.clone());
        Box::pin(async move {
            let svc = hyper::service::service_fn(move |_req| {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = match code {
                    Some(c) => serde_json::json!({"jsonrpc": "2.0", "id": "x",
                        "error": {"code": c, "message": agent::communication::network::NOT_OWNER_TEXT}}),
                    None => serde_json::json!({"jsonrpc": "2.0", "id": "x", "result": {"ok": 1}}),
                };
                async move {
                    Ok::<_, std::convert::Infallible>(hyper::Response::new(
                        http_body_util::Full::new(bytes::Bytes::from(body.to_string())),
                    ))
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                .await;
        })
    }
}

/// 191 (D3, S4): a member answering `not owner` (or unreachable) moves the call to the next
/// member, which is then tried first; any other answer after admission is final (never sent
/// again elsewhere); when every member refuses, each tried once, the caller gets `not owner`.
#[tokio::test]
async fn not_owner_moves_the_call_to_the_next_member() {
    let stand_in = |code: Option<i32>| async move {
        let dir = tempfile::tempdir().unwrap();
        let net = node("m", dir.path()).await;
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        net.set_contacts(Arc::new(Answers(code, hits.clone())));
        (net, hits, dir)
    };
    let (owner_elsewhere, h1, _d1) =
        stand_in(Some(agent::communication::network::NOT_OWNER_CODE)).await;
    let (owner, h2, _d2) = stand_in(None).await;
    let (busy, h3, _d3) = stand_in(Some(a2a_types::error_code::TASK_NOT_FOUND)).await;
    let (elsewhere, h4, _d4) = stand_in(Some(agent::communication::network::NOT_OWNER_CODE)).await;
    let dir = tempfile::tempdir().unwrap();
    let me = node("me", dir.path()).await;
    let addr = |n: &Arc<mesh::net::Net>| {
        n.a2a_reach()
            .0
            .iter()
            .filter_map(|a| a.parse().ok())
            .collect::<Vec<std::net::SocketAddr>>()
    };
    let t = reach::IrohTransport {
        net: me.clone(),
        eid: owner_elsewhere.id.0.clone(),
        hints: reach::Hints {
            addrs: addr(&owner_elsewhere),
            relay: None,
        },
        export: None,
        members: vec![owner.id.0.clone()],
        answered: Default::default(),
    };
    // The stand-ins' addresses, as the gate's hints would give them.
    struct Hints(Vec<(String, Vec<std::net::SocketAddr>)>);
    impl mesh::net::ContactAlpn for Hints {
        fn admit(&self, _: &str) -> bool {
            false
        }
        fn stream(
            &self,
            _: String,
            _: Box<dyn replica::ByteStream>,
        ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn hints(&self, remote: &str) -> Vec<std::net::SocketAddr> {
            self.0
                .iter()
                .find(|(e, _)| e == remote)
                .map(|(_, a)| a.clone())
                .unwrap_or_default()
        }
    }
    me.set_contacts(Arc::new(Hints(vec![
        (owner.id.0.clone(), addr(&owner)),
        (busy.id.0.clone(), addr(&busy)),
        (elsewhere.id.0.clone(), addr(&elsewhere)),
    ])));
    let v = t
        .call(&Default::default(), "SendMessage", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(v, serde_json::json!({"ok": 1}));
    assert_eq!(
        (
            h1.load(std::sync::atomic::Ordering::SeqCst),
            h2.load(std::sync::atomic::Ordering::SeqCst)
        ),
        (1, 1)
    );
    assert_eq!(t.answered.lock().as_deref(), Some(owner.id.0.as_str()));
    // The member that answered goes first next time.
    t.call(&Default::default(), "GetTask", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(h1.load(std::sync::atomic::Ordering::SeqCst), 1);
    // An answer after admission (TASK_NOT_FOUND) is final: the next member is not tried.
    // (Both have a live connection by now, so the order is as given.)
    let transport = |members: Vec<String>| reach::IrohTransport {
        net: me.clone(),
        eid: busy.id.0.clone(),
        hints: reach::Hints::default(),
        export: None,
        members,
        answered: Default::default(),
    };
    let _ = transport(Vec::new())
        .call(&Default::default(), "GetTask", serde_json::json!({}))
        .await;
    let before = (
        h2.load(std::sync::atomic::Ordering::SeqCst),
        h3.load(std::sync::atomic::Ordering::SeqCst),
    );
    let e = transport(vec![owner.id.0.clone()])
        .call(&Default::default(), "GetTask", serde_json::json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code, a2a_types::error_code::TASK_NOT_FOUND);
    assert_eq!(
        (
            h2.load(std::sync::atomic::Ordering::SeqCst),
            h3.load(std::sync::atomic::Ordering::SeqCst)
        ),
        (before.0, before.1 + 1)
    );
    // Every member refuses (two `not owner`, one unreachable): each tried once, and the
    // caller gets `not owner`, never "unreachable" nor an internal error.
    let (h1_before, h4_before) = (
        h1.load(std::sync::atomic::Ordering::SeqCst),
        h4.load(std::sync::atomic::Ordering::SeqCst),
    );
    let none = reach::IrohTransport {
        net: me.clone(),
        eid: owner_elsewhere.id.0.clone(),
        hints: reach::Hints {
            addrs: addr(&owner_elsewhere),
            relay: None,
        },
        export: None,
        members: vec![
            elsewhere.id.0.clone(),
            owner_elsewhere.id.0.clone(),
            iroh::SecretKey::generate().public().to_string(),
        ],
        answered: Default::default(),
    };
    let e = none
        .call(&Default::default(), "SendMessage", serde_json::json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (
            agent::communication::network::NOT_OWNER_CODE,
            agent::communication::network::NOT_OWNER_TEXT
        )
    );
    assert_eq!(
        (
            h1.load(std::sync::atomic::Ordering::SeqCst) - h1_before,
            h4.load(std::sync::atomic::Ordering::SeqCst) - h4_before
        ),
        (1, 1),
        "each member once"
    );
}

/// 241 §3.3 end-to-end: pairing pins `n1`'s ML-DSA-65 key to disk (`contact_pq_keys.json`),
/// `Ctx::ingest` verifies a newly added member's hybrid Ed25519 + ML-DSA-65 roster copy via
/// `pq_bindings` and sticky-pins its ML-DSA-65 key to disk, rejects Ed25519-only downgrades and
/// PQ key swaps from pinned signers, and accepts subsequent hybrid copies verified directly
/// against the pin.
#[tokio::test]
async fn pq_roster_ingest_pins_key_and_rejects_downgrade_and_swap() {
    let lan = Lan::default();
    let n1 = engine("n1", &lan, true, cfg(600)).await;
    let c = engine("c", &lan, true, cfg(600)).await;
    paired(&n1, &c).await;
    until_true!("c based n1's roster", version(&c).await == Some(1));
    let (_, local1) = state(&c).await;
    let chain = local1.unwrap().chain;

    // Pairing + v1 already pinned n1's real ML-DSA-65 key from its dual-signed card/roster.
    let n1_pq_vk = n1.net.pq_public();
    assert_eq!(c.ctx.pq_pin(&n1.eid()), Some(n1_pq_vk.clone()));
    let reloaded_n1 = records::PqPins::load(&c.ctx.rt.data_dir.join(records::PQ_KEYS_FILE));
    assert_eq!(reloaded_n1.get(&n1.eid()), Some(n1_pq_vk));

    // Introduce a second member n2 in v2 (signed by already-pinned n1 without needing pq_bindings).
    let n2_ed_sk = iroh::SecretKey::generate();
    let n2_eid = n2_ed_sk.public().to_string();
    let n2_pk_bytes: [u8; 32] = *n2_ed_sk.public().as_bytes();
    let n2_pq_sk = pqsig::SigningKey::from_seed(&[0x5a; pqsig::SEED_LEN]);
    let n2_pq_vk = n2_pq_sk.verifying_key();
    let n2_binding =
        pqsig::IdentityBinding::create(&n2_pk_bytes, |m| n2_ed_sk.sign(m).to_bytes(), &n2_pq_sk);
    assert_eq!(c.ctx.pq_pin(&n2_eid), None);

    let m2 = vec![n1.eid(), n2_eid.clone()];
    let v2 = rosters::sign_with_pq(&chain, 2, &m2, &n1.eid(), &|m| n1.net.sign(m), &|m| {
        n1.net.sign_pq(m)
    });
    let carried_v2 = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            std::slice::from_ref(&v2),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    assert!(c.ctx.ingest(&carried_v2, &n1.eid()).await);
    assert_eq!(version(&c).await, Some(2));

    // v3: hybrid PQ copy signed by previously unpinned n2 with pq_bindings -> accepted and pins n2's ML-DSA-65 key.
    let m3 = vec![n1.eid(), n2_eid.clone(), fake_eid()];
    let v3 = rosters::sign_with_pq(
        &chain,
        3,
        &m3,
        &n2_eid,
        &|m| n2_ed_sk.sign(m).to_bytes().to_vec(),
        &|m| n2_pq_sk.sign(m).to_bytes().to_vec(),
    );
    let mut carried_v3 = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            std::slice::from_ref(&v3),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    rosters::attach_pq_bindings(
        &mut carried_v3,
        &BTreeMap::from([(n2_eid.clone(), n2_binding)]),
    );
    assert!(c.ctx.ingest(&carried_v3, &n1.eid()).await);
    assert_eq!(version(&c).await, Some(3));
    assert_eq!(c.ctx.pq_pin(&n2_eid), Some(n2_pq_vk.clone()));
    let reloaded = records::PqPins::load(&c.ctx.rt.data_dir.join(records::PQ_KEYS_FILE));
    assert_eq!(reloaded.get(&n2_eid), Some(n2_pq_vk));

    // v4 downgrade (Ed25519-only) from pinned n2 -> rejected.
    let m4_down = vec![n1.eid(), n2_eid.clone(), fake_eid()];
    let v4_down = rosters::sign(&chain, 4, &m4_down, &n2_eid, &|m| {
        n2_ed_sk.sign(m).to_bytes().to_vec()
    });
    let carried_down = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            std::slice::from_ref(&v4_down),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    assert!(
        !c.ctx.ingest(&carried_down, &n1.eid()).await,
        "pinned signer must reject Ed25519-only downgrade"
    );
    assert_eq!(version(&c).await, Some(3));

    // v4 key swap (different ML-DSA-65 key + valid binding) -> rejected.
    let pq_sk_swap = pqsig::SigningKey::from_seed(&[0x99; pqsig::SEED_LEN]);
    let swap_binding =
        pqsig::IdentityBinding::create(&n2_pk_bytes, |m| n2_ed_sk.sign(m).to_bytes(), &pq_sk_swap);
    let v4_swap = rosters::sign_with_pq(
        &chain,
        4,
        &m4_down,
        &n2_eid,
        &|m| n2_ed_sk.sign(m).to_bytes().to_vec(),
        &|m| pq_sk_swap.sign(m).to_bytes().to_vec(),
    );
    let mut carried_swap = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            std::slice::from_ref(&v4_swap),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    rosters::attach_pq_bindings(
        &mut carried_swap,
        &BTreeMap::from([(n2_eid.clone(), swap_binding)]),
    );
    assert!(
        !c.ctx.ingest(&carried_swap, &n1.eid()).await,
        "pinned signer must reject PQ key swap"
    );
    assert_eq!(version(&c).await, Some(3));

    // v4 valid hybrid copy signed by pinned key (no pq_bindings needed) -> accepted.
    let m4_ok = vec![n1.eid(), n2_eid.clone(), fake_eid()];
    let v4_ok = rosters::sign_with_pq(
        &chain,
        4,
        &m4_ok,
        &n2_eid,
        &|m| n2_ed_sk.sign(m).to_bytes().to_vec(),
        &|m| n2_pq_sk.sign(m).to_bytes().to_vec(),
    );
    let carried_ok = rosters::Carried {
        chains: vec![rosters::carried(
            &chain,
            std::slice::from_ref(&v4_ok),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..rosters::Carried::default()
    };
    assert!(c.ctx.ingest(&carried_ok, &n1.eid()).await);
    assert_eq!(version(&c).await, Some(4));
}

/// 241 review blocker 1: a malicious proof-path answer carrying self-signed hybrid copies
/// for unrelated eids must NOT pin any PQ keys when `verify_path` rejects the path, nor pin
/// unrelated eids when a valid path is adopted.
#[tokio::test]
async fn malicious_proof_path_never_pins_unrelated_or_rejected_pq_keys() {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    struct StaticPathServer {
        body: Arc<parking_lot::Mutex<Vec<u8>>>,
        hits: Arc<AtomicUsize>,
    }

    impl mesh::net::ContactAlpn for StaticPathServer {
        fn admit(&self, _remote: &str) -> bool {
            true
        }

        fn stream(
            &self,
            _remote: String,
            mut stream: Box<dyn replica::ByteStream>,
        ) -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
            let body = self.body.lock().clone();
            let hits = self.hits.clone();
            Box::pin(async move {
                let mut req_buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req_buf.extend_from_slice(&chunk[..n]),
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            })
        }
    }

    let lan = Lan::default();
    let victim = engine("victim", &lan, true, cfg(600)).await;
    let evil_dir = tempfile::tempdir().unwrap();
    let evil_net = node("evil", evil_dir.path()).await;
    let evil_eid = evil_net.id.0.clone();

    let payload = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let hits = Arc::new(AtomicUsize::new(0));
    evil_net.set_contacts(Arc::new(StaticPathServer {
        body: payload.clone(),
        hits: hits.clone(),
    }));
    victim.net.join_network().await;
    evil_net.join_network().await;
    let evil_addrs: Vec<String> = evil_net.a2a_reach().0;
    victim
        .ctx
        .agents()
        .unwrap()
        .ask(agent::communication::network::SetContactAddrs {
            eid: evil_eid.clone(),
            addrs: evil_addrs,
        })
        .await
        .unwrap();
    let _ = victim.ctx.tick().await;

    let chain = "evil-chain";
    let real_pin_sk = iroh::SecretKey::generate();
    let real_pin_eid = real_pin_sk.public().to_string();
    let pins: BTreeSet<String> = [real_pin_eid.clone()].into_iter().collect();

    // Two unrelated identities with valid self-signed hybrid copies + valid PQ bindings.
    let rogue1_ed = iroh::SecretKey::generate();
    let rogue1_eid = rogue1_ed.public().to_string();
    let rogue1_pq = pqsig::SigningKey::from_seed(&[0x41; pqsig::SEED_LEN]);
    let rogue1_bind = pqsig::IdentityBinding::create(
        rogue1_ed.public().as_bytes(),
        |m| rogue1_ed.sign(m).to_bytes(),
        &rogue1_pq,
    );

    let rogue2_ed = iroh::SecretKey::generate();
    let rogue2_eid = rogue2_ed.public().to_string();
    let rogue2_pq = pqsig::SigningKey::from_seed(&[0x42; pqsig::SEED_LEN]);
    let rogue2_bind = pqsig::IdentityBinding::create(
        rogue2_ed.public().as_bytes(),
        |m| rogue2_ed.sign(m).to_bytes(),
        &rogue2_pq,
    );

    let mut rogue_members = vec![rogue1_eid.clone(), rogue2_eid.clone()];
    rogue_members.sort();

    let rogue_copy1 = rosters::sign_with_pq(
        chain,
        1,
        &rogue_members,
        &rogue1_eid,
        &|m| rogue1_ed.sign(m).to_bytes().to_vec(),
        &|m| rogue1_pq.sign(m).to_bytes().to_vec(),
    );
    let rogue_copy2 = rosters::sign_with_pq(
        chain,
        1,
        &rogue_members,
        &rogue2_eid,
        &|m| rogue2_ed.sign(m).to_bytes().to_vec(),
        &|m| rogue2_pq.sign(m).to_bytes().to_vec(),
    );

    let answer = rosters::PathAnswer {
        chain: chain.to_owned(),
        versions: vec![rosters::Version {
            version: 1,
            members: rogue_copy1.members.clone(),
            sigs: vec![
                rosters::Sig {
                    signer: rogue_copy1.signer.clone(),
                    sig: rogue_copy1.sig.clone(),
                    alg_pq: rogue_copy1.alg_pq.clone(),
                    sig_pq: rogue_copy1.sig_pq.clone(),
                },
                rosters::Sig {
                    signer: rogue_copy2.signer.clone(),
                    sig: rogue_copy2.sig.clone(),
                    alg_pq: rogue_copy2.alg_pq.clone(),
                    sig_pq: rogue_copy2.sig_pq.clone(),
                },
            ],
        }],
        next: None,
        pq_bindings: BTreeMap::from([
            (rogue1_eid.clone(), rogue1_bind.clone()),
            (rogue2_eid.clone(), rogue2_bind.clone()),
        ]),
    };
    *payload.lock() = serde_json::to_vec(&answer).unwrap();

    // 1. Path does not verify from `pins`: `paths` rejects it and pins NOTHING even though
    //    both self-signed hybrid copies verified individually.
    let got = victim
        .ctx
        .paths(std::slice::from_ref(&evil_eid), chain, &pins, None)
        .await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "must actually query evil server"
    );
    assert!(
        got.is_empty(),
        "path signed only by unrelated eids must not verify"
    );
    assert!(
        victim.ctx.pq_pin(&rogue1_eid).is_none(),
        "rejected path must not pin rogue1"
    );
    assert!(
        victim.ctx.pq_pin(&rogue2_eid).is_none(),
        "rejected path must not pin rogue2"
    );
    let on_disk = records::PqPins::load(&victim.ctx.rt.data_dir.join(records::PQ_KEYS_FILE));
    assert!(on_disk.get(&rogue1_eid).is_none());
    assert!(on_disk.get(&rogue2_eid).is_none());

    // 2. When the answer contains a valid copy signed by `real_pin` PLUS an unrelated rogue
    //    copy, `paths()` returns the verified path and its learned map without mutating pins
    //    yet, and `filter_path_pins` keeps only signers/members of the accepted path.
    let pin_pq = pqsig::SigningKey::from_seed(&[0x43; pqsig::SEED_LEN]);
    let pin_bind = pqsig::IdentityBinding::create(
        real_pin_sk.public().as_bytes(),
        |m| real_pin_sk.sign(m).to_bytes(),
        &pin_pq,
    );
    let legit_copy = rosters::sign_with_pq(
        chain,
        1,
        std::slice::from_ref(&real_pin_eid),
        &real_pin_eid,
        &|m| real_pin_sk.sign(m).to_bytes().to_vec(),
        &|m| pin_pq.sign(m).to_bytes().to_vec(),
    );
    let mixed_answer = rosters::PathAnswer {
        chain: chain.to_owned(),
        versions: vec![
            rosters::Version {
                version: 1,
                members: legit_copy.members.clone(),
                sigs: vec![rosters::Sig {
                    signer: legit_copy.signer.clone(),
                    sig: legit_copy.sig.clone(),
                    alg_pq: legit_copy.alg_pq.clone(),
                    sig_pq: legit_copy.sig_pq.clone(),
                }],
            },
            rosters::Version {
                version: 1,
                members: rogue_copy1.members.clone(),
                sigs: vec![rosters::Sig {
                    signer: rogue_copy1.signer.clone(),
                    sig: rogue_copy1.sig.clone(),
                    alg_pq: rogue_copy1.alg_pq.clone(),
                    sig_pq: rogue_copy1.sig_pq.clone(),
                }],
            },
        ],
        next: None,
        pq_bindings: BTreeMap::from([
            (real_pin_eid.clone(), pin_bind),
            (rogue1_eid.clone(), rogue1_bind),
        ]),
    };
    *payload.lock() = serde_json::to_vec(&mixed_answer).unwrap();

    let got_mixed = victim
        .ctx
        .paths(std::slice::from_ref(&evil_eid), chain, &pins, None)
        .await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "must query evil server again"
    );
    assert_eq!(got_mixed.len(), 1);
    assert!(
        victim.ctx.pq_pin(&real_pin_eid).is_none(),
        "paths() itself must not pin before adoption/commit"
    );
    assert!(victim.ctx.pq_pin(&rogue1_eid).is_none());

    let (v, _, learned) = got_mixed.into_iter().next().unwrap();
    let filtered = super::super::members::filter_path_pins(&v.local, learned);
    assert_eq!(filtered.get(&real_pin_eid), Some(&pin_pq.verifying_key()));
    assert!(!filtered.contains_key(&rogue1_eid));
}
