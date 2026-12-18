//! Design 241 §3.3 (Surface C): hybrid Ed25519 + ML-DSA-65 tests for A2A Agent Cards,
//! sticky PQ key pinning (`contact_pq_keys`), and signed rosters.

use std::collections::{BTreeMap, BTreeSet};

use a2a::contacts::{
    self, BINDING_IROH, CARD_BYTES_MAX, CardFacts, EXT_PQ_IDENTITY, JWS_ACCEPTED_ALGS, JWS_ALG,
    JWS_ALG_PQ, JWS_TYP, JwsProtected,
    offers::{self, CARD_MARGIN},
    records::{CONTACT_PQ_KEYS_DDL, PqPins},
    rosters::{
        self, CARRIED, Carried, Copy as RosterCopy, DOMAIN, Hop, MEMBERS_MAX, NOTICE_BYTES_MAX,
        PATH_BYTES_MAX, PQ_SIGS_CARRIED_MAX, PathAnswer, ROSTER_DOMAIN_PQ, SIGS_MAX,
    },
};
use a2a_types::AgentCard;
use data_encoding::BASE64URL_NOPAD;
use serde::Deserialize;

struct HybridKey {
    ed: iroh::SecretKey,
    pq: pqsig::SigningKey,
}

impl HybridKey {
    fn new(seed: u8) -> Self {
        Self {
            ed: iroh::SecretKey::from_bytes(&[seed; 32]),
            pq: pqsig::SigningKey::from_seed(&[seed.wrapping_add(100); pqsig::SEED_LEN]),
        }
    }

    fn random() -> Self {
        Self {
            ed: iroh::SecretKey::generate(),
            pq: pqsig::SigningKey::generate(),
        }
    }

    fn eid(&self) -> String {
        self.ed.public().to_string()
    }

    fn pq_pk(&self) -> pqsig::VerifyingKey {
        self.pq.verifying_key()
    }

    fn sign_ed(&self, msg: &[u8]) -> Vec<u8> {
        self.ed.sign(msg).to_bytes().to_vec()
    }

    fn sign_pq(&self, msg: &[u8]) -> Vec<u8> {
        self.pq.sign(msg).to_bytes().to_vec()
    }

    fn binding(&self) -> pqsig::IdentityBinding {
        let ed_pk = *self.ed.public().as_bytes();
        pqsig::IdentityBinding::create(&ed_pk, |msg| self.ed.sign(msg).to_bytes(), &self.pq)
    }

    fn card_facts(&self, name: &str) -> CardFacts {
        CardFacts {
            name: name.to_owned(),
            description: format!("{name}'s harness"),
            machine: format!("{name}-box"),
            os_name: "Linux".to_owned(),
            endpoint: self.eid(),
            public_url: None,
            skills: Vec::new(),
        }
    }

    fn sign_card_hybrid(&self, name: &str) -> AgentCard {
        contacts::signed_card_with_pq(
            &self.card_facts(name),
            &|m| self.sign_ed(m),
            &self.pq_pk(),
            &|m| self.sign_pq(m),
        )
        .expect("dual-sign card")
    }

    fn sign_card_ed_only(&self, name: &str) -> AgentCard {
        contacts::signed_card(&self.card_facts(name), &|m| self.sign_ed(m))
            .expect("ed-only sign card")
    }

    fn sign_roster_hybrid(&self, chain: &str, version: u64, members: &[String]) -> RosterCopy {
        rosters::sign_with_pq(
            chain,
            version,
            members,
            &self.eid(),
            &|m| self.sign_ed(m),
            &|m| self.sign_pq(m),
        )
    }

    fn sign_roster_ed_only(&self, chain: &str, version: u64, members: &[String]) -> RosterCopy {
        rosters::sign(chain, version, members, &self.eid(), &|m| self.sign_ed(m))
    }
}

/// Simulates a pre-241 legacy A2A verifier: inspects ONLY `card.signatures[0]`, requires
/// `alg == "EdDSA"` and `kid == eid`, and ignores unknown `required: false` extensions.
fn legacy_v1_verify_card(card: &AgentCard, eid: &str) -> Result<(), String> {
    let key: iroh::EndpointId = eid.parse().map_err(|_| "bad eid".to_owned())?;
    let iface = format!("iroh:{eid}");
    if !card
        .supported_interfaces
        .iter()
        .any(|i| i.protocol_binding == BINDING_IROH && i.url == iface)
    {
        return Err("wrong interface".into());
    }
    let sig = card
        .signatures
        .as_ref()
        .and_then(|s| s.first())
        .ok_or("not signed")?;
    let header_bytes = BASE64URL_NOPAD
        .decode(sig.protected.as_bytes())
        .map_err(|_| "bad protected b64")?;
    let protected: JwsProtected =
        serde_json::from_slice(&header_bytes).map_err(|_| "bad protected json")?;
    if protected.alg != JWS_ALG || protected.kid != eid {
        return Err("wrong alg or kid".into());
    }
    let sig_bytes: [u8; 64] = BASE64URL_NOPAD
        .decode(sig.signature.as_bytes())
        .map_err(|_| "bad sig b64")?
        .try_into()
        .map_err(|_| "bad sig len")?;
    let mut bare = card.clone();
    bare.signatures = None;
    let payload = BASE64URL_NOPAD
        .encode(contacts::jcs(&serde_json::to_value(&bare).map_err(|e| e.to_string())?).as_bytes());
    let input = format!("{}.{payload}", sig.protected);
    key.verify(input.as_bytes(), &iroh::Signature::from_bytes(&sig_bytes))
        .map_err(|_| "ed25519 verify failed".to_owned())
}

fn flip_b64url_byte(s: &str, idx: usize) -> String {
    let mut raw = BASE64URL_NOPAD.decode(s.as_bytes()).expect("valid b64url");
    raw[idx] ^= 0x01;
    BASE64URL_NOPAD.encode(&raw)
}

#[test]
fn dual_signed_card_verifies_hybrid_and_legacy_v1_verifier() {
    assert_eq!(JWS_ALG, "EdDSA");
    assert_eq!(JWS_ALG_PQ, "ML-DSA-65");
    assert_eq!(JWS_ACCEPTED_ALGS, &["EdDSA", "ML-DSA-65"]);
    assert_eq!(EXT_PQ_IDENTITY, "https://theuth.io/a2a/ext/pq-identity/v1");

    let alice = HybridKey::new(1);
    let eid = alice.eid();
    let card = alice.sign_card_hybrid("Alice");

    // Check EXT_PQ_IDENTITY extension metadata.
    let pq_ext = card
        .capabilities
        .extensions
        .iter()
        .flatten()
        .find(|e| e.uri == EXT_PQ_IDENTITY)
        .expect("EXT_PQ_IDENTITY present");
    assert_eq!(pq_ext.required, Some(false));
    let params = pq_ext.params.as_ref().expect("params present");
    assert_eq!(params["alg"], serde_json::json!("ML-DSA-65"));
    assert_eq!(params["pk"], serde_json::json!(alice.pq_pk().to_b64url()));

    // Check dual signatures array layout: [0] = EdDSA, [1] = ML-DSA-65.
    let sigs = card.signatures.as_ref().expect("signatures present");
    assert_eq!(sigs.len(), 2);
    let h0: JwsProtected = serde_json::from_slice(
        &BASE64URL_NOPAD
            .decode(sigs[0].protected.as_bytes())
            .unwrap(),
    )
    .unwrap();
    let h1: JwsProtected = serde_json::from_slice(
        &BASE64URL_NOPAD
            .decode(sigs[1].protected.as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        h0,
        JwsProtected {
            alg: JWS_ALG.to_owned(),
            kid: eid.clone(),
            typ: JWS_TYP.to_owned(),
        }
    );
    assert_eq!(
        h1,
        JwsProtected {
            alg: JWS_ALG_PQ.to_owned(),
            kid: eid.clone(),
            typ: JWS_TYP.to_owned(),
        }
    );

    // 1. Old-style v1 verifier reading only signatures[0] accepts the dual-signed card.
    legacy_v1_verify_card(&card, &eid).expect("legacy v1 verifier accepts [0] EdDSA");

    // 2. New verifier verifies BOTH EdDSA and ML-DSA-65 and returns the bound PQ pubkey.
    contacts::verify_card(&card, &eid).expect("verify_card succeeds");
    let got_pk = contacts::verify_card_with_pq(&card, &eid, None)
        .expect("hybrid verify succeeds")
        .expect("returns PQ verifying key");
    assert_eq!(got_pk, alice.pq_pk());

    // 3. JSON wire round-trip verifies identically.
    let wire = serde_json::to_string(&card).unwrap();
    let decoded: AgentCard = serde_json::from_str(&wire).unwrap();
    assert_eq!(
        contacts::verify_card_with_pq(&decoded, &eid, Some(&alice.pq_pk())).unwrap(),
        Some(alice.pq_pk())
    );

    // 4. Unknown future algorithm entry in signatures[2] is ignored cleanly.
    let mut future = card.clone();
    future
        .signatures
        .as_mut()
        .unwrap()
        .push(a2a_types::AgentCardSignature {
            protected: BASE64URL_NOPAD.encode(br#"{"alg":"SLH-DSA-128f","kid":"future"}"#),
            signature: BASE64URL_NOPAD.encode(b"opaque-future-sig"),
            header: None,
        });
    assert_eq!(
        contacts::verify_card_with_pq(&future, &eid, None).unwrap(),
        Some(alice.pq_pk())
    );
}

#[test]
fn dual_signed_card_tamper_either_fails_and_malformed_rejected() {
    let alice = HybridKey::new(2);
    let bob = HybridKey::new(3);
    let eid = alice.eid();
    let card = alice.sign_card_hybrid("Alice");

    // Tamper signatures[0] (EdDSA).
    let mut bad_ed = card.clone();
    bad_ed.signatures.as_mut().unwrap()[0].signature =
        flip_b64url_byte(&card.signatures.as_ref().unwrap()[0].signature, 0);
    assert!(contacts::verify_card(&bad_ed, &eid).is_err());
    assert!(contacts::verify_card_with_pq(&bad_ed, &eid, Some(&alice.pq_pk())).is_err());

    // Tamper signatures[1] (ML-DSA-65).
    let mut bad_pq = card.clone();
    bad_pq.signatures.as_mut().unwrap()[1].signature =
        flip_b64url_byte(&card.signatures.as_ref().unwrap()[1].signature, 0);
    assert!(contacts::verify_card(&bad_pq, &eid).is_err());
    assert!(contacts::verify_card_with_pq(&bad_pq, &eid, None).is_err());
    assert!(contacts::verify_card_with_pq(&bad_pq, &eid, Some(&alice.pq_pk())).is_err());

    // Tamper card body.
    let mut tampered_body = card.clone();
    tampered_body.name = "Mallory".into();
    assert!(contacts::verify_card(&tampered_body, &eid).is_err());

    // Extension present without ML-DSA-65 signature -> rejected.
    let mut ext_only = card.clone();
    ext_only.signatures.as_mut().unwrap().truncate(1);
    assert!(
        contacts::verify_card(&ext_only, &eid)
            .unwrap_err()
            .contains("without an ML-DSA-65 signature")
    );

    // ML-DSA-65 signature present without EXT_PQ_IDENTITY (unpinned) -> rejected.
    let mut sig_only = card.clone();
    sig_only
        .capabilities
        .extensions
        .as_mut()
        .unwrap()
        .retain(|e| e.uri != EXT_PQ_IDENTITY);
    // Re-sign [0] & [1] without EXT_PQ_IDENTITY so EdDSA passes first.
    let mut re = sig_only.clone();
    re.signatures = None;
    let payload =
        BASE64URL_NOPAD.encode(contacts::jcs(&serde_json::to_value(&re).unwrap()).as_bytes());
    let p0 = card.signatures.as_ref().unwrap()[0].protected.clone();
    let p1 = card.signatures.as_ref().unwrap()[1].protected.clone();
    re.signatures = Some(vec![
        a2a_types::AgentCardSignature {
            signature: BASE64URL_NOPAD.encode(&alice.sign_ed(format!("{p0}.{payload}").as_bytes())),
            protected: p0,
            header: None,
        },
        a2a_types::AgentCardSignature {
            signature: BASE64URL_NOPAD.encode(&alice.sign_pq(format!("{p1}.{payload}").as_bytes())),
            protected: p1,
            header: None,
        },
    ]);
    assert!(
        contacts::verify_card_with_pq(&re, &eid, None)
            .unwrap_err()
            .contains("without a post-quantum identity extension")
    );

    // Wrong order ([ML-DSA-65, EdDSA]) -> rejected ([0] must be EdDSA).
    let mut swapped = card.clone();
    swapped.signatures.as_mut().unwrap().swap(0, 1);
    assert!(contacts::verify_card(&swapped, &eid).is_err());

    // Duplicate ML-DSA-65 entry -> rejected.
    let mut dup_pq = card.clone();
    let s1 = dup_pq.signatures.as_ref().unwrap()[1].clone();
    dup_pq.signatures.as_mut().unwrap().push(s1);
    assert!(
        contacts::verify_card(&dup_pq, &eid)
            .unwrap_err()
            .contains("duplicate")
    );

    // Duplicate EdDSA entry -> rejected.
    let mut dup_ed = card.clone();
    let s0 = dup_ed.signatures.as_ref().unwrap()[0].clone();
    dup_ed.signatures.as_mut().unwrap().push(s0);
    assert!(
        contacts::verify_card(&dup_ed, &eid)
            .unwrap_err()
            .contains("duplicate")
    );

    // Mismatched kid on signatures[1] -> rejected.
    let mut wrong_kid = card;
    wrong_kid.signatures.as_mut().unwrap()[1].protected = BASE64URL_NOPAD.encode(
        &serde_json::to_vec(&JwsProtected {
            alg: JWS_ALG_PQ.to_owned(),
            kid: bob.eid(),
            typ: JWS_TYP.to_owned(),
        })
        .unwrap(),
    );
    assert!(contacts::verify_card(&wrong_kid, &eid).is_err());
}

#[test]
fn pinned_contact_rejects_downgrade_and_pq_key_swap() {
    assert!(CONTACT_PQ_KEYS_DDL.contains("CREATE TABLE IF NOT EXISTS contact_pq_keys"));

    let alice = HybridKey::new(4);
    let alice_swapped = HybridKey {
        ed: alice.ed.clone(),
        pq: pqsig::SigningKey::from_seed(&[0xee; pqsig::SEED_LEN]),
    };
    let eid = alice.eid();

    let dir = tempfile::tempdir().unwrap();
    let pin_path = dir.path().join("a2a/contact_pq_keys.json");

    // 1. First contact: dual-signed card verifies and pins Alice's PQ key.
    let card_pq = alice.sign_card_hybrid("Alice");
    let mut pins = PqPins::load(&pin_path);
    assert!(pins.is_empty());
    let learned = contacts::verify_card_with_pq(&card_pq, &eid, pins.get(&eid).as_ref())
        .expect("initial dual-signed card verifies")
        .expect("PQ key learned");
    assert!(pins.pin(&eid, &learned, 1_700_000_000_000).unwrap());
    // Idempotent re-pin of same key returns Ok(false).
    assert!(!pins.pin(&eid, &learned, 1_700_000_000_001).unwrap());
    pins.save(&pin_path).expect("save pins");

    // Reload from disk (simulating engine restart).
    let mut reloaded = PqPins::load(&pin_path);
    let pinned = reloaded.get(&eid).expect("pin survived reload");
    assert_eq!(pinned, alice.pq_pk());

    // 2. Valid dual-signed card from Alice still verifies against pin.
    assert_eq!(
        contacts::verify_card_with_pq(&card_pq, &eid, Some(&pinned)).unwrap(),
        Some(alice.pq_pk())
    );

    // 3. Downgrade attack: EdDSA-only card from Alice is accepted if unpinned, REJECTED once pinned.
    let card_v1 = alice.sign_card_ed_only("Alice");
    assert_eq!(
        contacts::verify_card_with_pq(&card_v1, &eid, None).unwrap(),
        None,
        "legacy unpinned peer accepted"
    );
    assert!(
        contacts::verify_card_with_pq(&card_v1, &eid, Some(&pinned))
            .unwrap_err()
            .contains("missing its required ML-DSA-65 signature"),
        "pinned contact rejects EdDSA-only downgrade"
    );

    // 4. PQ key swap attack: same Ed25519 key, different ML-DSA-65 key -> REJECTED.
    let card_swap = alice_swapped.sign_card_hybrid("Alice");
    assert!(
        contacts::verify_card_with_pq(&card_swap, &eid, Some(&pinned))
            .unwrap_err()
            .contains("does not match the pinned key"),
        "pinned contact rejects PQ key swap"
    );
    assert!(
        reloaded
            .pin(&eid, &alice_swapped.pq_pk(), 1_700_000_000_002)
            .is_err(),
        "PqPins refuses key swap"
    );
    assert_eq!(reloaded.get(&eid), Some(alice.pq_pk()));
}

#[test]
fn roster_copy_hybrid_verify_and_old_deserializer_compat() {
    assert_eq!(DOMAIN, "theuth/a2a/roster/v1\n");
    assert_eq!(ROSTER_DOMAIN_PQ, "theuth/a2a/roster/pq/v2\n");

    let n1 = HybridKey::new(10);
    let n2 = HybridKey::new(11);
    let members = vec![n1.eid(), n2.eid()];
    let binding_n1 = n1.binding();

    let copy = n1.sign_roster_hybrid("chain-1", 1, &members);
    assert_eq!(copy.alg_pq.as_deref(), Some(JWS_ALG_PQ));
    assert!(copy.sig_pq.is_some());

    // 1. Hybrid AND verification via IdentityBinding (unpinned) and via pinned PQ key.
    let pk = copy
        .verify_with_pq(None, Some(&binding_n1))
        .expect("hybrid verify via binding")
        .expect("returns PQ key");
    assert_eq!(pk, n1.pq_pk());
    assert_eq!(
        copy.verify_with_pq(Some(&n1.pq_pk()), None).unwrap(),
        Some(n1.pq_pk())
    );

    // 2. Missing binding & no pin when sig_pq is present -> rejected.
    assert!(copy.verify_with_pq(None, None).is_err());

    // 3. Tampering Ed25519 sig fails.
    let mut bad_ed = copy.clone();
    bad_ed.sig = flip_b64url_byte(&copy.sig, 0);
    assert!(bad_ed.verify_with_pq(Some(&n1.pq_pk()), None).is_err());

    // 4. Tampering ML-DSA-65 sig_pq fails.
    let mut bad_pq = copy.clone();
    bad_pq.sig_pq = Some(flip_b64url_byte(copy.sig_pq.as_deref().unwrap(), 0));
    assert!(bad_pq.verify_with_pq(Some(&n1.pq_pk()), None).is_err());

    // 5. Cross-domain signing (using Ed25519 DOMAIN for sig_pq) MUST fail.
    let mut wrong_domain = copy.clone();
    let v = serde_json::json!({
        "chain": wrong_domain.chain,
        "version": wrong_domain.version,
        "members": wrong_domain.members,
        "signer": wrong_domain.signer,
    });
    let mut wrong_input = DOMAIN.as_bytes().to_vec();
    wrong_input.extend_from_slice(contacts::jcs(&v).as_bytes());
    wrong_domain.sig_pq = Some(BASE64URL_NOPAD.encode(&n1.sign_pq(&wrong_input)));
    assert!(
        wrong_domain
            .verify_with_pq(Some(&n1.pq_pk()), None)
            .is_err()
    );

    // 6. Anti-downgrade & anti-key-swap for pinned roster signer.
    let ed_only = n1.sign_roster_ed_only("chain-1", 1, &members);
    assert_eq!(ed_only.verify_with_pq(None, None).unwrap(), None);
    assert!(
        ed_only
            .verify_with_pq(Some(&n1.pq_pk()), None)
            .unwrap_err()
            .contains("missing its required ML-DSA-65")
    );
    let n1_swapped = HybridKey {
        ed: n1.ed.clone(),
        pq: pqsig::SigningKey::from_seed(&[0xdd; pqsig::SEED_LEN]),
    };
    let swapped_copy = n1_swapped.sign_roster_hybrid("chain-1", 1, &members);
    let swapped_binding = n1_swapped.binding();
    assert!(
        swapped_copy
            .verify_with_pq(Some(&n1.pq_pk()), Some(&swapped_binding))
            .is_err()
    );

    // 7. Old v1 deserializer ignores additive alg_pq / sig_pq / pq_bindings fields cleanly.
    #[derive(Deserialize)]
    struct OldCopy {
        chain: String,
        version: u64,
        members: Vec<String>,
        signer: String,
        sig: String,
    }
    #[derive(Deserialize)]
    struct OldSig {
        signer: String,
        sig: String,
    }
    #[derive(Deserialize)]
    struct OldVersion {
        version: u64,
        members: Vec<String>,
        sigs: Vec<OldSig>,
    }
    #[derive(Deserialize)]
    struct OldChain {
        chain: String,
        versions: Vec<OldVersion>,
    }
    #[derive(Deserialize)]
    struct OldCarried {
        chains: Vec<OldChain>,
    }

    let copy_json = serde_json::to_string(&copy).unwrap();
    let old_copy: OldCopy = serde_json::from_str(&copy_json).expect("old Copy ignores new fields");
    assert_eq!(old_copy.chain, "chain-1");
    assert_eq!(old_copy.version, 1);
    assert_eq!(old_copy.signer, n1.eid());
    assert_eq!(old_copy.members.len(), 2);
    // Verify Ed25519 signature as a legacy verifier would.
    let reconstructed = RosterCopy {
        chain: old_copy.chain,
        version: old_copy.version,
        members: old_copy.members,
        signer: old_copy.signer,
        sig: old_copy.sig,
        alg_pq: None,
        sig_pq: None,
    };
    reconstructed
        .verify()
        .expect("legacy Ed25519 copy verifies");

    let mut carried = Carried {
        chains: vec![rosters::carried(
            "chain-1",
            std::slice::from_ref(&copy),
            &BTreeSet::new(),
            &BTreeMap::new(),
        )],
        ..Carried::default()
    };
    let bindings = BTreeMap::from([(n1.eid(), binding_n1.clone())]);
    rosters::attach_pq_bindings(&mut carried, &bindings);
    assert_eq!(carried.pq_bindings.len(), 1);

    let carried_json = serde_json::to_string(&carried).unwrap();
    let old_carried: OldCarried =
        serde_json::from_str(&carried_json).expect("old Carried ignores pq_bindings & sig_pq");
    assert_eq!(old_carried.chains.len(), 1);
    assert_eq!(old_carried.chains[0].chain, "chain-1");
    assert_eq!(old_carried.chains[0].versions[0].version, 1);
    assert_eq!(old_carried.chains[0].versions[0].members.len(), 2);
    assert_eq!(old_carried.chains[0].versions[0].sigs[0].signer, n1.eid());
    assert_eq!(old_carried.chains[0].versions[0].sigs[0].sig, copy.sig);

    // 8. Legacy v1 JSON (no PQ fields) deserializes cleanly into new Carried and verifies unpinned.
    let v1_json = serde_json::json!({
        "chains": [{
            "chain": "chain-1",
            "versions": [{
                "version": 1,
                "members": ed_only.members,
                "sigs": [{ "signer": ed_only.signer, "sig": ed_only.sig }]
            }]
        }]
    })
    .to_string();
    let parsed_v1: Carried = serde_json::from_str(&v1_json).unwrap();
    assert!(parsed_v1.pq_bindings.is_empty());
    let (ok_v1, learned_v1) =
        rosters::verified_with_pq(parsed_v1.copies(), &BTreeMap::new(), &parsed_v1.pq_bindings);
    assert_eq!(ok_v1.len(), 1);
    assert!(learned_v1.is_empty());
}

#[test]
fn pq_sigs_carried_cap_and_size_budgets_under_card_notice_path_limits() {
    assert_eq!(CARD_MARGIN, 16 * 1024);
    assert_eq!(PQ_SIGS_CARRIED_MAX, 4);

    // 1. 20 PQ-signed co-signers on one version -> capped at PQ_SIGS_CARRIED_MAX (4)
    //    full hybrid sigs; excess PQ co-signers are omitted rather than downgraded to
    //    Ed25519-only (which pinned contacts would reject).
    let signers: Vec<HybridKey> = (0..20).map(|i| HybridKey::new(20 + i)).collect();
    let member_eids: Vec<String> = signers.iter().map(HybridKey::eid).collect();
    let added: BTreeMap<String, u64> = signers
        .iter()
        .enumerate()
        .map(|(i, k)| (k.eid(), i as u64))
        .collect();
    let copies: Vec<RosterCopy> = signers
        .iter()
        .map(|k| k.sign_roster_hybrid("chain-a", 1, &member_eids))
        .collect();
    let chain = rosters::carried("chain-a", &copies, &BTreeSet::new(), &added);
    let v1 = &chain.versions[0];
    assert_eq!(v1.sigs.len(), PQ_SIGS_CARRIED_MAX);
    for (i, s) in v1.sigs.iter().enumerate() {
        assert_eq!(s.signer, signers[i].eid());
        assert_eq!(s.alg_pq.as_deref(), Some(JWS_ALG_PQ));
        assert!(s.sig_pq.is_some());
    }
    // Legacy Ed25519-only co-signers alongside PQ signers are still carried up to SIGS_MAX.
    let mixed_copies: Vec<RosterCopy> = signers
        .iter()
        .enumerate()
        .map(|(i, k)| {
            if i < 6 {
                k.sign_roster_hybrid("chain-a", 1, &member_eids)
            } else {
                k.sign_roster_ed_only("chain-a", 1, &member_eids)
            }
        })
        .collect();
    let mixed_chain = rosters::carried("chain-a", &mixed_copies, &BTreeSet::new(), &added);
    let mixed_v1 = &mixed_chain.versions[0];
    assert_eq!(mixed_v1.sigs.len(), SIGS_MAX);
    assert_eq!(
        mixed_v1.sigs.iter().filter(|s| s.sig_pq.is_some()).count(),
        PQ_SIGS_CARRIED_MAX
    );
    // The 5th and 6th PQ signers (indices 4, 5) are omitted rather than emitted stripped.
    assert!(
        !mixed_v1
            .sigs
            .iter()
            .any(|s| s.signer == signers[4].eid() || s.signer == signers[5].eid())
    );

    // 2. Full 256-member rosters with 2 chains × CARRIED (8) versions × 4 PQ sigs + pq_bindings:
    //    trimmed to NOTICE_BYTES_MAX and to CARD_BYTES_MAX - own - CARD_MARGIN, staying under caps.
    let top4: Vec<HybridKey> = (0..4).map(|_| HybridKey::random()).collect();
    let mut all_members: Vec<String> = top4.iter().map(HybridKey::eid).collect();
    for _ in 4..MEMBERS_MAX {
        all_members.push(iroh::SecretKey::generate().public().to_string());
    }
    let bindings: BTreeMap<String, pqsig::IdentityBinding> =
        top4.iter().map(|k| (k.eid(), k.binding())).collect();

    let mut chains = Vec::new();
    for cname in ["chain-a", "chain-b"] {
        let mut chain_copies = Vec::new();
        for v in 1..=CARRIED as u64 {
            for k in &top4 {
                chain_copies.push(k.sign_roster_hybrid(cname, v, &all_members));
            }
        }
        chains.push(rosters::carried(
            cname,
            &chain_copies,
            &BTreeSet::new(),
            &BTreeMap::new(),
        ));
    }
    let mut full = Carried {
        chains,
        ..Carried::default()
    };
    rosters::attach_pq_bindings(&mut full, &bindings);
    assert_eq!(full.pq_bindings.len(), 4);
    let raw_size = serde_json::to_vec(&full).unwrap().len();
    assert!(
        raw_size > CARD_BYTES_MAX,
        "untrimmed payload ({raw_size}) should exceed CARD_BYTES_MAX to exercise trimming"
    );

    // Trim for NOTICE_BYTES_MAX push.
    let mut for_notice = full.clone();
    rosters::trim(&mut for_notice, NOTICE_BYTES_MAX);
    let notice_len = serde_json::to_vec(&for_notice).unwrap().len();
    assert!(
        notice_len <= NOTICE_BYTES_MAX,
        "notice payload {notice_len} exceeded NOTICE_BYTES_MAX ({NOTICE_BYTES_MAX})"
    );
    assert!(!for_notice.chains.is_empty());
    let (ok_notice, learned_notice) = rosters::verified_with_pq(
        for_notice.copies(),
        &BTreeMap::new(),
        &for_notice.pq_bindings,
    );
    assert!(!ok_notice.is_empty());
    assert!(!learned_notice.is_empty());

    // Trim for AgentCard EXT_MEMBERS using CARD_MARGIN = 16 KiB, then dual-sign the card.
    let host = &top4[0];
    let mut card = contacts::card(&host.card_facts("Host"));
    let own = serde_json::to_vec(&card).unwrap().len();
    let mut for_card = full.clone();
    rosters::trim(
        &mut for_card,
        CARD_BYTES_MAX.saturating_sub(own + CARD_MARGIN),
    );
    let params = match serde_json::to_value(&for_card).unwrap() {
        serde_json::Value::Object(m) => m.into_iter().collect(),
        _ => panic!("expected object"),
    };
    card.capabilities
        .extensions
        .get_or_insert_with(Vec::new)
        .push(a2a_types::AgentExtension {
            uri: rosters::EXT_MEMBERS.to_owned(),
            description: None,
            required: Some(false),
            params: Some(params),
        });
    let dual_card = contacts::sign_card_with_pq(
        card,
        &host.eid(),
        &|m| host.sign_ed(m),
        &host.pq_pk(),
        &|m| host.sign_pq(m),
    )
    .expect("dual-sign full card with members");
    let final_card_bytes = serde_json::to_vec(&dual_card).unwrap().len();
    assert!(
        final_card_bytes <= CARD_BYTES_MAX,
        "final dual-signed card ({final_card_bytes} B) exceeded CARD_BYTES_MAX ({CARD_BYTES_MAX} B)"
    );
    assert_eq!(
        contacts::verify_card_with_pq(&dual_card, &host.eid(), None).unwrap(),
        Some(host.pq_pk())
    );
    legacy_v1_verify_card(&dual_card, &host.eid()).expect("legacy verifier accepts full card");
    // Ensure offers::CARD_MARGIN matches the public constant used above.
    assert_eq!(offers::CARD_MARGIN, 16 * 1024);

    // 3. PathAnswer with pq_bindings stays under PATH_BYTES_MAX (256 KiB).
    let mut hops = Vec::new();
    for v in 1..=20u64 {
        let hop_copies: Vec<RosterCopy> = top4
            .iter()
            .map(|k| k.sign_roster_hybrid("chain-p", v, &all_members))
            .collect();
        hops.push(Hop {
            version: v,
            roster: all_members.clone(),
            copies: hop_copies,
        });
    }
    let answer: PathAnswer = rosters::path_answer_with_bindings("chain-p", &hops, 0, &bindings);
    let answer_bytes = serde_json::to_vec(&answer).unwrap().len();
    assert!(
        answer_bytes <= PATH_BYTES_MAX,
        "PathAnswer ({answer_bytes} B) exceeded PATH_BYTES_MAX ({PATH_BYTES_MAX} B)"
    );
    assert!(answer.next.is_some());
    assert_eq!(answer.pq_bindings.len(), 4);
}

/// 241 review blocker 2: in a >4-engine mesh, a contact pinned to the rank-6 signer
/// (oldest-6th by `added_ms`) still verifies both initial base and subsequent versions
/// without ever seeing a stripped Ed25519-only downgrade copy.
#[test]
fn large_mesh_contact_pinned_to_rank_six_signer_verifies_without_pq_downgrade() {
    let engines: Vec<HybridKey> = (0..6).map(|i| HybridKey::new(70 + i)).collect();
    let mut members_v1: Vec<String> = engines.iter().map(HybridKey::eid).collect();
    members_v1.sort();
    let extra = HybridKey::new(99);
    let mut members_v2 = members_v1.clone();
    members_v2.push(extra.eid());
    members_v2.sort();

    let added: BTreeMap<String, u64> = engines
        .iter()
        .enumerate()
        .map(|(i, k)| (k.eid(), (i as u64 + 1) * 100))
        .collect();
    let bindings: BTreeMap<String, pqsig::IdentityBinding> =
        engines.iter().map(|k| (k.eid(), k.binding())).collect();

    // All 6 engines sign v1 and v2 with hybrid Ed25519 + ML-DSA-65.
    let mut all_copies = Vec::new();
    for k in &engines {
        all_copies.push(k.sign_roster_hybrid("mesh-chain", 1, &members_v1));
        all_copies.push(k.sign_roster_hybrid("mesh-chain", 2, &members_v2));
    }

    // Contact is pinned to engine[5] (rank 6 by `added_ms`).
    let rank6 = &engines[5];
    let our_pins: BTreeSet<String> = [rank6.eid()].into_iter().collect();
    let contact_pq_pins: BTreeMap<String, pqsig::VerifyingKey> =
        [(rank6.eid(), rank6.pq_pk())].into_iter().collect();

    let chain = rosters::carried("mesh-chain", &all_copies, &our_pins, &added);
    let mut payload = Carried {
        chains: vec![chain],
        ..Carried::default()
    };
    rosters::attach_pq_bindings(&mut payload, &bindings);

    // Every carried signature on v1 and v2 must carry a full hybrid PQ signature (never stripped),
    // and rank6 must be present in both v1 and v2.
    for v in &payload.chains[0].versions {
        assert_eq!(v.sigs.len(), PQ_SIGS_CARRIED_MAX);
        assert!(
            v.sigs.iter().all(|s| s.sig_pq.is_some()),
            "no PQ-signed copy may ever be emitted with sig_pq stripped"
        );
        assert_eq!(
            v.sigs[0].signer,
            rank6.eid(),
            "pinned rank-6 signer must rank first (v{})",
            v.version
        );
    }

    // Contact verifies payload against its pinned PQ key for rank6 and advances v1 -> v2.
    let (verified, _learned) =
        rosters::verified_with_pq(payload.copies(), &contact_pq_pins, &payload.pq_bindings);
    assert_eq!(verified.len(), PQ_SIGS_CARRIED_MAX * 2);
    let mut local = rosters::base(&our_pins, &verified).expect("contact bases on rank-6 pin");
    assert_eq!(local.head().version, 1);
    assert!(rosters::advance(&mut local, &verified, &mut 0, None));
    assert_eq!(local.head().version, 2);
    assert!(local.signers.contains(&rank6.eid()));

    // Even if `our_pins` is empty (so rank6 is outside top 4 in `carried`), rank6 is omitted
    // rather than downgraded, AND a proof path requested for `pin = rank6` still verifies.
    let unpinned_chain = rosters::carried("mesh-chain", &all_copies, &BTreeSet::new(), &added);
    for v in &unpinned_chain.versions {
        assert!(
            !v.sigs
                .iter()
                .any(|s| s.signer == rank6.eid() && s.sig_pq.is_none()),
            "rank-6 signer must never be emitted downgraded"
        );
    }
    let hops = rosters::hops(&all_copies, &rank6.eid(), u64::MAX);
    let ans = rosters::path_answer_with_bindings("mesh-chain", &hops, 0, &bindings);
    let ans_copies = rosters::Chain {
        chain: ans.chain.clone(),
        versions: ans.versions,
    }
    .copies();
    let (path_verified, _) =
        rosters::verified_with_pq(ans_copies, &contact_pq_pins, &ans.pq_bindings);
    let path_v = rosters::verify_path(&our_pins, "mesh-chain", &path_verified)
        .expect("proof path from rank-6 pin verifies");
    assert_eq!(path_v.local.head().version, 2);
}

#[test]
fn pq_pins_load_backs_up_corrupt_file_instead_of_silently_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("contact_pq_keys.json");
    let corrupt_bytes = b"{ not valid json at all";
    std::fs::write(&path, corrupt_bytes).unwrap();

    let loaded = PqPins::load(&path);
    assert!(loaded.all().is_empty());
    assert!(
        !path.exists(),
        "corrupt file should be moved aside to a .corrupt-<ts> backup"
    );
    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("contact_pq_keys.json.corrupt-")
        })
        .collect();
    assert_eq!(
        backups.len(),
        1,
        "expected exactly one .corrupt-<ts> backup"
    );
    assert_eq!(std::fs::read(backups[0].path()).unwrap(), corrupt_bytes);
}
