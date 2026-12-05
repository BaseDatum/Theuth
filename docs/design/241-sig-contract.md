# 241 — hybrid post-quantum signatures lane contract (Ed25519 + ML-DSA-65)

*Planner report by agy gemini-4-neon, 2026-12-05. Frozen contract for the signature builder lanes; §3.0 (pqsig API) and the tag/constant strings in §3 are normative. Part of design 241.*

# Post-Quantum Hybrid Signatures (Ed25519 + ML-DSA-65) Migration Plan

> Read-only plan for `/Users/sky/Develop/skymoore/theuth` targeting FIPS 204 **ML-DSA-65** (`ml-dsa = "0.1.2"`, already resolved in [Cargo.lock#L14742-L14757](Cargo.lock#L14742-L14757)) in **hybrid AND** mode alongside existing Ed25519 across Surfaces A–D.

---

## 1. Findings

### 1.0 Dependency & Registry Findings

- **`ml-dsa 0.1.2`** (pulled transitively by `bitwarden-crypto`, [Cargo.lock#L14742-L14757](Cargo.lock#L14742-L14757)):
  - Compiled features already in `Cargo.lock`: `alloc`, `pkcs8`, `zeroize` (plus `const-oid`, `crypto-common`, `ctutils`, `hybrid-array`, `module-lattice`, `shake`, `signature`). `rand_core` / `getrandom` are **not** enabled on `ml-dsa` in `Cargo.lock`, though `rand 0.10` is in [Cargo.toml#L465](Cargo.toml#L465) and `rand_core 0.10.1` is in [Cargo.lock#L14769](Cargo.lock#L14769).
  - Exact API in `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2`:
    - Parameter set: `ml_dsa::MlDsa65` ([src/lib.rs#L227](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/lib.rs#L227)).
    - Encoded sizes ([src/lib.rs#L277-L279](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/lib.rs#L277-L279)): `Seed` = **32 B**, `EncodedVerifyingKey<MlDsa65>` = **1,952 B**, `EncodedSignature<MlDsa65>` = **3,309 B**, `ExpandedSigningKey` = 4,032 B (derived in-memory, never persisted).
    - Keygen from 32-byte seed: `SigningKey::<MlDsa65>::from_seed(&seed)` ([src/signing.rs#L57-L94](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L57-L94)); seed export `to_seed()` ([src/signing.rs#L118-L120](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L118-L120)); `ZeroizeOnDrop` implemented when feature `zeroize` is enabled ([src/signing.rs#L225-L234](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L225-L234)).
    - Sign: `sk.expanded_key().sign_deterministic(msg, ctx)` ([src/signing.rs#L440-L442](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L440-L442)) or `Signer::sign(&sk, msg)` (deterministic FIPS 204 Algorithm 2 with `ctx = b""`, [src/signing.rs#L186-L198](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L186-L198)). Randomized hedged signing `sign_randomized(msg, ctx, rng)` requires `feature = "rand_core"` ([src/signing.rs#L385-L393](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L385-L393)).
    - Verify: `vk.verify_with_context(msg, ctx, &sig) -> bool` ([src/verifying.rs#L136-L138](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/verifying.rs#L136-L138)) and `Verifier::verify(&vk, msg, &sig)` (`ctx = b""`, [src/verifying.rs#L199-L203](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/verifying.rs#L199-L203)).
    - Encode/Decode: `vk.encode()` / `VerifyingKey::<MlDsa65>::decode(&enc)` ([src/verifying.rs#L163-L174](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/verifying.rs#L163-L174)); `sig.encode()` / `Signature::<MlDsa65>::decode(&enc) -> Option<Self>` ([src/lib.rs#L106-L127](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/lib.rs#L106-L127)) and `TryFrom<&[u8]>` ([src/lib.rs#L135-L142](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/lib.rs#L135-L142)).
- **`minisign-verify 0.3.0`** ([Cargo.toml#L189](Cargo.toml#L189)):
  - **Cannot verify SLH-DSA (`minisign2.pub`) or any PQ algorithm.** `PublicKey::from_base64` requires `bin.len() == 42` and rejects any algorithm bytes other than `(0x45, 0x64)` (`Ed`) or `(0x45, 0x44)` (`ED`) with `Error::UnsupportedAlgorithm` ([minisign-verify-0.3.0/src/lib.rs#L289-L310](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/minisign-verify-0.3.0/src/lib.rs#L289-L310)). `Signature::decode` requires `bin1.len() == 74`, `bin2.len() == 64`, and the same Ed25519-only algorithm bytes ([minisign-verify-0.3.0/src/lib.rs#L232-L268](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/minisign-verify-0.3.0/src/lib.rs#L232-L268)).
- **`tauri-plugin-updater 2.14.1`** ([Cargo.toml#L436](Cargo.toml#L436), [crates/desktop/Cargo.toml#L44](crates/desktop/Cargo.toml#L44)):
  - Verifies independently using `minisign-verify` against `plugins.updater.pubkey` in [crates/desktop/tauri.conf.json#L73-L81](crates/desktop/tauri.conf.json#L73-L81) inside `Update::download` ([tauri-plugin-updater-2.14.1/src/updater.rs#L17](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tauri-plugin-updater-2.14.1/src/updater.rs#L17), [#L1893-L1917](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tauri-plugin-updater-2.14.1/src/updater.rs#L1893-L1917)).
  - **Crucial escape hatch**: `Update` exposes `pub raw_json: serde_json::Value` ([tauri-plugin-updater-2.14.1/src/updater.rs#L781-L798](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tauri-plugin-updater-2.14.1/src/updater.rs#L781-L798)), and `update.download(...)` returns `Vec<u8>` before `update.install(&bytes)` runs ([crates/desktop/src/update.rs#L405-L468](crates/desktop/src/update.rs#L405-L468)). Desktop can therefore verify `signature_pq` over the returned bytes using `raw_json` before staging/installing, without touching `tauri-plugin-updater`.

### 1.1 Surface A — Mesh Identity (`crates/mesh`)

- **Storage & creation**: [crates/mesh/src/identity.rs#L1-L3](crates/mesh/src/identity.rs#L1-L3), [#L144-L187](crates/mesh/src/identity.rs#L144-L187) loads `<data_dir>/mesh/identity` (32-byte raw Ed25519 secret, mode `0600` via `platform::files::create_private`) and derives `first_seen_ms` from file metadata. `crates/mesh/src/lib.rs#L1748-L1784` passes `identity.secret` into `Net::bind`, where it becomes the iroh QUIC `Endpoint` secret key ([crates/mesh/src/net.rs#L604-L605](crates/mesh/src/net.rs#L604-L605)). On iOS, `iroh` is gated out behind stubs in [crates/mesh/src/identity.rs#L13-L140](crates/mesh/src/identity.rs#L13-L140) and [crates/mesh/src/net_ios.rs#L1-L250](crates/mesh/src/net_ios.rs#L1-L250).
- **Where peers learn each other's keys today**:
  1. **Pairing string (`t mesh pair` / `t mesh add`)**: `pairing::Payload` (`1.<base32(json)>`, [crates/mesh/src/pairing.rs#L58-L77](crates/mesh/src/pairing.rs#L58-L77), [#L137-L152](crates/mesh/src/pairing.rs#L137-L152)) and `Net::remote_ticket` ([crates/mesh/src/net.rs#L1365-L1384](crates/mesh/src/net.rs#L1365-L1384)) carry `id: EndpointId`.
  2. **Nearby mDNS (`_theuth-mesh._udp`)**: `nearby::Advert` ([crates/mesh/src/nearby.rs#L72-L81](crates/mesh/src/nearby.rs#L72-L81), [#L104-L110](crates/mesh/src/nearby.rs#L104-L110)) puts `id` in a DNS-SD TXT attribute (hard 255-byte limit per TXT pair, [#L65](crates/mesh/src/nearby.rs#L65)), followed by commit-reveal ceremony over `theuth/mesh/1`.
  3. **Pairing handshake on `theuth/mesh/1`**: `Msg::PairHello` / `Msg::PairAck` ([crates/mesh/src/net.rs#L152-L181](crates/mesh/src/net.rs#L152-L181), [#L1429-L1463](crates/mesh/src/net.rs#L1429-L1463)) exchange `me: PeerEntry` and `peers: Vec<PeerEntry>` over QUIC authenticated by `conn.remote_id()`.
  4. **Peer-set push & SQLite replication**: `Msg::Peers { peers }` ([crates/mesh/src/net.rs#L185](crates/mesh/src/net.rs#L185), [#L1767-L1772](crates/mesh/src/net.rs#L1767-L1772)) and replicated tables `peers`, `engine_stats`, `availability`, `mesh_meta` in `mesh.sqlite` ([crates/mesh/src/lib.rs#L1944-L1947](crates/mesh/src/lib.rs#L1944-L1947), [crates/mesh/migrations/0001_mesh.sql#L5-L23](crates/mesh/migrations/0001_mesh.sql#L5-L23)).
  5. **Control-connection per-peer frames**: `Msg::KeyEpoch` ([crates/mesh/src/net.rs#L210-L213](crates/mesh/src/net.rs#L210-L213)) and `Msg::DocsSchema` ([crates/mesh/src/net.rs#L228](crates/mesh/src/net.rs#L228), [#L1760](crates/mesh/src/net.rs#L1760), [#L1863-L1912](crates/mesh/src/net.rs#L1863-L1912)), recorded in rollback-safe local table `peer_docs_seen` (`CREATE TABLE IF NOT EXISTS` in [crates/mesh/src/store.rs#L94-L108](crates/mesh/src/store.rs#L94-L108), [#L142-L145](crates/mesh/src/store.rs#L142-L145)). Unknown `Msg` variants are logged and ignored by older peers ([crates/mesh/src/net.rs#L145-L148](crates/mesh/src/net.rs#L145-L148), [#L1798](crates/mesh/src/net.rs#L1798)).
  6. **Signing hook for A2A**: `Net::sign(&self, msg: &[u8]) -> Vec<u8>` ([crates/mesh/src/net.rs#L1175-L1177](crates/mesh/src/net.rs#L1175-L1177)) signs cards and rosters with the engine's Ed25519 key.

### 1.2 Surface B — Share Protocol (`crates/share-proto`, `crates/share`, `crates/share-edge`, `crates/secrets`)

- **Wire format & tags**: [crates/share-proto/src/signed.rs#L14-L46](crates/share-proto/src/signed.rs#L14-L46) defines `Signed { body: Vec<u8>, sig: [u8; 64] }` (both base64url in JSON, `body` is postcard) and `SignedRekey { body, sig_old: [u8; 64], sig_new: [u8; 64] }` ([#L260-L270](crates/share-proto/src/signed.rs#L260-L270)), with domain tags `theuth/share/delegation/1\0`, `theuth/share/rekey/1\0`, `theuth/share/retire/1\0`. Body limit on the control API is `MAX_JSON_BODY = 64 * 1024` ([crates/share-proto/src/lib.rs#L98](crates/share-proto/src/lib.rs#L98), [crates/share-edge/src/control.rs#L264](crates/share-edge/src/control.rs#L264)).
- **Who signs what & how keys are learned**:
  1. **`Delegation`** ([signed.rs#L67-L82](crates/share-proto/src/signed.rs#L67-L82), [#L146-L224](crates/share-proto/src/signed.rs#L146-L224)): Signed by **`mesh/share_key`** (NOT the engine's `mesh/identity` key!), stored as a 32-byte Ed25519 secret in the replicated vault ([crates/secrets/src/vault.rs#L605-L658](crates/secrets/src/vault.rs#L605-L658)) and wrapped by `mesh::share::ShareKey` ([crates/mesh/src/share.rs#L20-L54](crates/mesh/src/share.rs#L20-L54)). Issued by the lease holder in [crates/share/src/holder.rs#L22-L41](crates/share/src/holder.rs#L22-L41) / [crates/share/src/wiring.rs#L73-L88](crates/share/src/wiring.rs#L73-L88) (forwarded via `share_delegate` RPC, [crates/share/src/rpc_share.rs#L155-L162](crates/share/src/rpc_share.rs#L155-L162)). Sent in `POST /v1/hello` ([api.rs#L56-L69](crates/share-proto/src/api.rs#L56-L69)) and `POST /v1/names/status`. On the edge, `vet_delegation` ([crates/share-edge/src/control.rs#L295-L327](crates/share-edge/src/control.rs#L295-L327)) reads `d.mesh` directly from the delegation body (TOFU-admitted into `meshes.mesh`, [crates/share-edge/migrations/0001_init.sql#L5-L7](crates/share-edge/migrations/0001_init.sql#L5-L7)) and checks `d.engine == c.tunnel.engine` (the QUIC peer `conn.remote_id()`).
  2. **`Rekey`** ([signed.rs#L241-L256](crates/share-proto/src/signed.rs#L241-L256), [#L311-L352](crates/share-proto/src/signed.rs#L311-L352)): Signed by both `old` and `new` `mesh/share_key`s in [crates/share/src/rekey.rs#L650-L654](crates/share/src/rekey.rs#L650-L654) (using local 0600 `rekey.stash`). Verified on `POST /v1/mesh/rekey` ([crates/share-edge/src/control.rs#L1151-L1189](crates/share-edge/src/control.rs#L1151-L1189)) using `r.old` / `r.new` from the body against `meshes`.
  3. **`Retire`** ([signed.rs#L357-L410](crates/share-proto/src/signed.rs#L357-L410)): Signed by the edge's standby key (`iroh.standby.key`, [crates/share-edge/src/lib.rs#L133-L198](crates/share-edge/src/lib.rs#L133-L198)), saved to `retire.json`, loaded at start ([#L201-L216](crates/share-edge/src/lib.rs#L201-L216)), and returned in `Welcome.retire` ([api.rs#L236](crates/share-proto/src/api.rs#L236)). Verified by clients in `EdgePins::accept_retire` ([signed.rs#L504-L520](crates/share-proto/src/signed.rs#L504-L520); note client failover wiring is still a `TODO(210-M4)` at [crates/share/src/edge.rs#L680](crates/share/src/edge.rs#L680)).
  4. **Pre-`hello` capability discovery**: `GET /v1/info` ([api.rs#L29-L52](crates/share-proto/src/api.rs#L29-L52), [control.rs#L268-L289](crates/share-edge/src/control.rs#L268-L289)) ALWAYS runs before `POST /v1/hello` (to obtain `edge_id`, `domain`, and `now_ms`).
  5. **Edge tickets**: `ShareEdgeTicket` ([crates/share-proto/src/ticket.rs#L69-L112](crates/share-proto/src/ticket.rs#L69-L112)) uses `iroh_tickets::Ticket` (`theuthedge<base32(postcard Wire::V1)>`); shipped defaults in [crates/share/src/config.rs#L94-L97](crates/share/src/config.rs#L94-L97) are ~114 chars each.
- **Crate boundary**: `share-proto` explicitly depends on no internal theuth crates ([crates/share-proto/Cargo.toml#L9](crates/share-proto/Cargo.toml#L9)), and `share-edge` forbids `runtime`, `mesh`, `secrets`, `replica`, or plugin crates ([crates/share-edge/Cargo.toml#L21](crates/share-edge/Cargo.toml#L21)).

### 1.3 Surface C — A2A Agent Cards & Rosters (`crates/a2a`)

- **Agent Cards**:
  - Constants: `JWS_ALG = "EdDSA"` ([crates/a2a/src/contacts.rs#L63-L64](crates/a2a/src/contacts.rs#L63-L64)), `JWS_TYP = "JOSE"` ([#L66](crates/a2a/src/contacts.rs#L66)), `CARD_BYTES_MAX = 256 * 1024` ([#L60](crates/a2a/src/contacts.rs#L60)), `CARD_MARGIN = 4 * 1024` ([crates/a2a/src/contacts/offers.rs#L35](crates/a2a/src/contacts/offers.rs#L35)).
  - `sign_card` ([contacts.rs#L659-L680](crates/a2a/src/contacts.rs#L659-L680)) computes `BASE64URL(protected).BASE64URL(JCS(card_without_signatures))` and writes a 1-element `card.signatures: Option<Vec<a2a_types::AgentCardSignature>>`.
  - `verify_card` ([contacts.rs#L682-L722](crates/a2a/src/contacts.rs#L682-L722)) checks `supported_interfaces` contains `iroh:<eid>`, inspects **only `card.signatures.first()`** ([#L696-L700](crates/a2a/src/contacts.rs#L696-L700)), requires `protected.alg == "EdDSA"` and `protected.kid == eid` ([#L708-L715](crates/a2a/src/contacts.rs#L708-L715)), and verifies 64-byte Ed25519 against `eid`.
  - Cards are exchanged in `ceremony.rs` (`PairFrame::Challenge` / `Reveal`, [ceremony.rs#L175-L190](crates/a2a/src/contacts/ceremony.rs#L175-L190), [#L254-L280](crates/a2a/src/contacts/ceremony.rs#L254-L280)), `offers.rs` (`GET /.well-known/agent-card.json`, [offers.rs#L365](crates/a2a/src/contacts/offers.rs#L365), [#L412-L425](crates/a2a/src/contacts/offers.rs#L412-L425)), and public card / `CardUrl` paths ([contacts.rs#L947](crates/a2a/src/contacts.rs#L947), [#L1459](crates/a2a/src/contacts.rs#L1459), [#L1533](crates/a2a/src/contacts.rs#L1533)).
  - **Invite tickets**: `InviteTicket` ([contacts.rs#L346-L362](crates/a2a/src/contacts.rs#L346-L362), `theuth-contact:1.<base32 json>` at [ceremony.rs#L60-L75](crates/a2a/src/contacts/ceremony.rs#L60-L75)) is QR-scannable/pasteable and carries only `eid`, `name`, `relay`, `addrs`, `nonce`, `exp`.
- **Rosters**:
  - [crates/a2a/src/contacts/rosters.rs#L1-L172](crates/a2a/src/contacts/rosters.rs#L1-L172): `DOMAIN = "theuth/a2a/roster/v1\n"` ([#L16](crates/a2a/src/contacts/rosters.rs#L16)), `Copy { chain, version, members, signer, sig }` ([#L68-L79](crates/a2a/src/contacts/rosters.rs#L68-L79)), wire `Sig { signer, sig }` ([#L180-L185](crates/a2a/src/contacts/rosters.rs#L180-L185)) inside `Carried` / `PathAnswer`.
  - Signed in [crates/a2a/src/contacts/members.rs#L124](crates/a2a/src/contacts/members.rs#L124) (`net.sign(m)`), stored as JSON in `contact_rosters.roster` ([crates/agent/migrations/0060_contact_rosters.sql#L9-L18](crates/agent/migrations/0060_contact_rosters.sql#L9-L18), [records.rs#L349-L365](crates/a2a/src/contacts/records.rs#L349-L365)), carried inside `EXT_MEMBERS` on cards (trimmed to `CARD_BYTES_MAX - own - CARD_MARGIN`, [offers.rs#L345-L349](crates/a2a/src/contacts/offers.rs#L345-L349)), pushed to `NOTICE_PATH` (trimmed to `NOTICE_BYTES_MAX = 192 KiB`, [members.rs#L233](crates/a2a/src/contacts/members.rs#L233)), and served on `/theuth/roster-path` (`PATH_BYTES_MAX = 256 KiB`, [rosters.rs#L32](crates/a2a/src/contacts/rosters.rs#L32)). Verified in `ingest` ([members.rs#L390](crates/a2a/src/contacts/members.rs#L390)) via `rosters::verified` ([rosters.rs#L258-L265](crates/a2a/src/contacts/rosters.rs#L258-L265)).

### 1.4 Surface D — Release Signatures (`crates/update`, `crates/sandbox`, `crates/desktop`)

- **CLI self-updater**: [crates/update/src/lib.rs#L58-L61](crates/update/src/lib.rs#L58-L61) compiles in `PUBKEY` via `include_str!("../pubkey.txt")` (Tauri base64 of minisign `.pub`). `Manifest` / `Platform { url, signature }` ([lib.rs#L616-L626](crates/update/src/lib.rs#L616-L626)) streams the archive to disk in `download()` ([lib.rs#L1256-L1308](crates/update/src/lib.rs#L1256-L1308)), feeding `minisign_verify::StreamVerifier` (`pk.verify_stream(&sig)`) per chunk and calling `verifier.finalize()`.
- **Sandbox remote installer**: [crates/sandbox/src/release.rs#L19-L29](crates/sandbox/src/release.rs#L19-L29), [#L71-L207](crates/sandbox/src/release.rs#L71-L207) duplicates `Manifest`/`Platform` and runs `minisign_verify::PublicKey::verify_stream` against `update::PUBKEY` ([#L73](crates/sandbox/src/release.rs#L73), [#L87](crates/sandbox/src/release.rs#L87)).
- **Docker / cloud-init bootstrap**: [crates/sandbox/src/docker.rs#L39-L52](crates/sandbox/src/docker.rs#L39-L52), [#L184](crates/sandbox/src/docker.rs#L184), [#L469](crates/sandbox/src/docker.rs#L469) embeds [deploy/computer/Dockerfile#L31-L44](deploy/computer/Dockerfile#L31-L44) and [deploy/computer/theuth-install.sh#L90-L109](deploy/computer/theuth-install.sh#L90-L109), both invoking apt's `minisign -Vq` / `minisign -V` binary (Ed25519-only on Ubuntu 24.04).
- **Desktop updater**: [crates/desktop/src/update.rs#L226-L240](crates/desktop/src/update.rs#L226-L240), [#L405-L470](crates/desktop/src/update.rs#L405-L470) delegates download + Ed25519 verification to `tauri-plugin-updater` against [crates/desktop/tauri.conf.json#L73-L81](crates/desktop/tauri.conf.json#L73-L81). CI ([.github/workflows/release.yml#L169-L172](.github/workflows/release.yml#L169-L172)) and [scripts/release-dev.sh#L629-L634](scripts/release-dev.sh#L629-L634) assert `pubkey.txt == tauri.conf.json plugins.updater.pubkey`. Per [docs/design/39-update.md#L80-L82](docs/design/39-update.md#L80-L82), `desktop` does not depend on `crates/update`.

---

## 2. Key Code to Change

| Area | File & Anchors | Structs / Functions to Add or Modify |
|---|---|---|
| **Shared PQ helper** | [Cargo.toml#L1-L506](Cargo.toml#L1-L506), new `crates/pqsig/Cargo.toml`, `crates/pqsig/src/lib.rs` | Add `ml-dsa = { version = "0.1.2", default-features = false, features = ["alloc", "zeroize"] }` & `pqsig = { path = "crates/pqsig" }` to `[workspace.dependencies]`. Implement `SigningKey`, `VerifyingKey`, `Signature`, `IdentityBinding`, `SigAlg`, `PqError`, base64url helpers, tagged sign/verify. |
| **A: Mesh identity** | [crates/mesh/src/identity.rs#L144-L187](crates/mesh/src/identity.rs#L144-L187) | Add `pq_secret: pqsig::SigningKey` to `Identity`; load/create sibling `<dir>/identity-mldsa` (32 B seed, `0600`); add `Identity::pq_binding(&self) -> IdentityBinding`. |
| **A: Mesh store** | [crates/mesh/src/store.rs#L102-L166](crates/mesh/src/store.rs#L102-L166) | Add rollback-safe `CREATE TABLE IF NOT EXISTS peer_pq_keys (...)` in `Store::open`; add `get_peer_pq_key`, `put_peer_pq_key` (rejecting key swap once pinned), `all_peer_pq_bindings`. |
| **A: Mesh net** | [crates/mesh/src/net.rs#L150-L229](crates/mesh/src/net.rs#L150-L229), [#L232-L251](crates/mesh/src/net.rs#L232-L251), [#L460-L539](crates/mesh/src/net.rs#L460-L539), [#L1174-L1177](crates/mesh/src/net.rs#L1174-L1177), [#L1429-L1463](crates/mesh/src/net.rs#L1429-L1463), [#L1760-L1803](crates/mesh/src/net.rs#L1760-L1803) | Add `pq_secret: pqsig::SigningKey` to `BindOpts` & `Net`; append `Msg::PqIdentity { binding, peers }` variant; add optional `pq_binding` to `PairHello`/`PairAck`; send on connect beside `docs_on_connect`; expose `Net::sign_pq`, `Net::pq_public`, `Net::pq_binding`, `Net::peer_pq_key`. Mirror stubs in [crates/mesh/src/net_ios.rs#L51-L181](crates/mesh/src/net_ios.rs#L51-L181). Wire in [crates/mesh/src/lib.rs#L1774-L1788](crates/mesh/src/lib.rs#L1774-L1788). |
| **B: Share vault key** | [crates/secrets/src/vault.rs#L603-L658](crates/secrets/src/vault.rs#L603-L658), [crates/mesh/src/share.rs#L20-L97](crates/mesh/src/share.rs#L20-L97) | Add sibling vault row `MESH_SHARE_KEY_PQ = "mesh/share_key_mldsa"` (32 B seed, base64url) + `mesh_share_key_pq_if_set` / `mesh_share_key_pq` / `replace_mesh_share_key_pq`; attach `Option<pqsig::SigningKey>` to `mesh::share::ShareKey`. |
| **B: Share wire** | [crates/share-proto/src/signed.rs#L14-L410](crates/share-proto/src/signed.rs#L14-L410), [#L471-L521](crates/share-proto/src/signed.rs#L471-L521); [crates/share-proto/src/api.rs#L29-L69](crates/share-proto/src/api.rs#L29-L69) | Add `DELEGATION_TAG_V2`, `REKEY_TAG_V2`, `RETIRE_TAG_V2`; extend `Signed` & `SignedRekey` with alg-agile `sigs: Vec<AlgSig>` while keeping v1 `sig` compat; add `DelegationV2`/`RekeyV2`/`RetireV2` (or `v = 2` wire variants carrying `mesh_pq` / `old_pq` / `new_pq` / `edge_pq`); add `sig_algs` & `edge_pq_binding` to `Info`; add `standby_pq_hash` to `EdgePins`. |
| **B: Share client** | [crates/share/src/holder.rs#L22-L41](crates/share/src/holder.rs#L22-L41), [wiring.rs#L73-L116](crates/share/src/wiring.rs#L73-L116), [rpc_share.rs#L155-L162](crates/share/src/rpc_share.rs#L155-L162), [edge.rs#L94-L130](crates/share/src/edge.rs#L94-L130), [rekey.rs#L634-L670](crates/share/src/rekey.rs#L634-L670), [duties.rs#L25-L105](crates/share/src/duties.rs#L25-L105) | Check `info.sig_algs` for `SigAlg::MlDsa65` to choose v2 hybrid vs v1 fallback; pass `sig_v2` on `share_delegate`; rotate & stash `mesh/share_key_mldsa` in lockstep during `Rekey`. |
| **B: Share edge** | [crates/share-edge/src/control.rs#L268-L354](crates/share-edge/src/control.rs#L268-L354), [#L1151-L1189](crates/share-edge/src/control.rs#L1151-L1189); [lib.rs#L39-L216](crates/share-edge/src/lib.rs#L39-L216); [store.rs#L56-L67](crates/share-edge/src/store.rs#L56-L67); new migration `0005_mesh_pq.sql` | Advertise `sig_algs: [Ed25519, MlDsa65]` + `edge_pq_binding` in `/v1/info`; add `meshes.mesh_pq BLOB`; verify hybrid v2 `Delegation`/`Rekey` and enforce anti-downgrade once `mesh_pq` is pinned; load/create sibling `iroh.mldsa.key` + `iroh.standby.mldsa.key` for hybrid `Retire`. |
| **C: A2A cards** | [crates/a2a/src/contacts.rs#L63-L75](crates/a2a/src/contacts.rs#L63-L75), [#L485-L515](crates/a2a/src/contacts.rs#L485-L515), [#L569-L722](crates/a2a/src/contacts.rs#L569-L722), [#L947](crates/a2a/src/contacts.rs#L947), [#L1459](crates/a2a/src/contacts.rs#L1459), [#L1533](crates/a2a/src/contacts.rs#L1533); [offers.rs#L35](crates/a2a/src/contacts/offers.rs#L35), [#L345-L366](crates/a2a/src/contacts/offers.rs#L345-L366), [#L412-L450](crates/a2a/src/contacts/offers.rs#L412-L450); [ceremony.rs#L190](crates/a2a/src/contacts/ceremony.rs#L190), [#L257](crates/a2a/src/contacts/ceremony.rs#L257) | Add `JWS_ALG_PQ = "ML-DSA-65"`, `JWS_ACCEPTED_ALGS`, `EXT_PQ_IDENTITY`; emit 2-signature `card.signatures = [EdDSA, ML-DSA-65]` with `EXT_PQ_IDENTITY` params `{alg, pk}`; upgrade `verify_card` to hybrid AND + pin check; bump `CARD_MARGIN` `4 KiB → 16 KiB`; persist pinned contact PQ keys. |
| **C: A2A rosters** | [crates/a2a/src/contacts/rosters.rs#L14-L285](crates/a2a/src/contacts/rosters.rs#L14-L285); [members.rs#L120-L129](crates/a2a/src/contacts/members.rs#L120-L129), [#L389-L395](crates/a2a/src/contacts/members.rs#L389-L395); [records.rs#L323-L365](crates/a2a/src/contacts/records.rs#L323-L365) | Add `DOMAIN_PQ = "theuth/a2a/roster/pq/v2\n"`; add optional `alg_pq`/`sig_pq` on `Copy` & `Sig` and optional `pq_bindings` map on `Carried`/`PathAnswer`; hybrid AND verification + anti-downgrade; cap carried PQ sigs per version to stay inside `NOTICE_BYTES_MAX`/`CARD_BYTES_MAX`. |
| **D: Release sigs** | [crates/update/src/lib.rs#L58-L62](crates/update/src/lib.rs#L58-L62), [#L615-L663](crates/update/src/lib.rs#L615-L663), [#L929-L936](crates/update/src/lib.rs#L929-L936), [#L1253-L1308](crates/update/src/lib.rs#L1253-L1308), new `crates/update/pubkey_pq.txt`; [crates/sandbox/src/release.rs#L25-L29](crates/sandbox/src/release.rs#L25-L29), [#L71-L190](crates/sandbox/src/release.rs#L71-L190); [crates/desktop/src/update.rs#L405-L470](crates/desktop/src/update.rs#L405-L470) | Add empty `crates/update/pubkey_pq.txt` + `PUBKEY_PQ`; add `signature_pq: Option<String>` to `Platform`; stream `Sha256` alongside `minisign_verify::StreamVerifier`; verify ML-DSA-65 only when `PUBKEY_PQ` is non-empty AND `signature_pq` is present; reuse in `sandbox::release` and add post-`update.download()` check in `desktop::update` via `update.raw_json`. |

---

## 3. Proposed Design

### 3.0 Shared `pqsig` Crate (`crates/pqsig`)

**Why a new zero-internal-dep leaf crate instead of `crates/platform`?**
- `crates/share-proto/Cargo.toml#L9` enforces **D14** ("no theuth crate here, so `theuth-share-edge` checks everything standalone"), and `crates/platform/Cargo.toml` pulls `tokio`, `dirs`, `objc2-*`, `windows-sys`, and optional `sqlx`.
- `crates/desktop` must not depend on `crates/update` ([docs/design/39-update.md#L80-L82](docs/design/39-update.md#L80-L82)), and `crates/mesh` does not depend on `crates/share-proto`.
- A tiny leaf crate **`crates/pqsig`** with **zero internal theuth crate dependencies** (`ml-dsa`, `zeroize`, `thiserror`, `data-encoding`, `rand`, optional `serde` feature) can be depended on cleanly by `share-proto`, `share-edge`, `share`, `mesh`, `a2a`, `update`, `sandbox`, and `desktop` with **zero dependency cycles** and **zero new transitive crates** in `Cargo.lock`.

**Core types & signing rule**:
- Fixed parameter set: **ML-DSA-65** (`SEED_LEN = 32`, `PK_LEN = 1952`, `SIG_LEN = 3309`).
- **Context rule**: Always use FIPS 204 Algorithm 2 deterministic signing with empty context string (`ctx = b""`) and caller-supplied domain-separation tags prepended to the message (`tag || body`). This matches IETF JOSE `ML-DSA-65` (which signs raw JWS signing input with `ctx = b""`), matches `share-proto`'s `tag || body` convention, and ensures Ed25519 and ML-DSA-65 sign identical canonical transcripts where applicable.
- `SigningKey` wraps `ml_dsa::SigningKey<MlDsa65>` (already `ZeroizeOnDrop` via `ml-dsa`'s `zeroize` feature); `from_seed(&[u8; 32])`, `generate()` (via `rand::random::<[u8; 32]>()`, zeroized temporary), `to_seed() -> Zeroizing<[u8; 32]>`, `verifying_key() -> VerifyingKey`, `sign(msg: &[u8]) -> Signature`, `sign_tagged(tag: &[u8], body: &[u8]) -> Signature`.
- `VerifyingKey` wraps `ml_dsa::VerifyingKey<MlDsa65>`; `from_bytes(&[u8]) -> Result<Self, PqError>` (strictly 1,952 B), `to_bytes() -> [u8; 1952]`, `verify(msg, &sig) -> Result<(), PqError>`, `verify_tagged(tag, body, &sig) -> Result<(), PqError>`, `sha256() -> [u8; 32]` (for compact ticket/pin fingerprints).
- `Signature` wraps `[u8; 3309]` (or `ml_dsa::Signature<MlDsa65>`); `from_bytes(&[u8]) -> Result<Self, PqError>` (validates length == 3,309 AND `ml_dsa::Signature::decode` norm/hint invariants), `to_bytes() -> [u8; 3309]`.
- `IdentityBinding` (serde-serializable with base64url-nopad): `{ v: u8 (= 1), ed25519_pk: [u8; 32], mldsa_pk: VerifyingKey, sig_ed25519: [u8; 64], sig_mldsa: Signature }`, verifying BOTH:
  - Ed25519 over `b"theuth/mesh/pq-bind/ed25519/1\0" || ed25519_pk || mldsa_pk` (using caller-provided Ed25519 verify callback so `pqsig` does not even need to pull `iroh-base`/`ed25519-dalek`!), AND
  - ML-DSA-65 over `b"theuth/mesh/pq-bind/mldsa65/1\0" || ed25519_pk || mldsa_pk`.

---

### 3.1 Surface A — Mesh Identity (`crates/mesh`)

- **Key storage**: Sibling file `<data_dir>/mesh/identity-mldsa` (32 raw seed bytes, mode `0600` via `platform::files::create_private`, created on first run beside `<data_dir>/mesh/identity` in `Identity::load_or_create`). `first_seen_ms` remains anchored solely to `identity` so upgrading an existing engine never resets its hub-lease probation clock.
- **Cross-signature binding**: On startup, `Identity::pq_binding(&self)` computes and caches an `IdentityBinding` signing `ed25519_pk || mldsa_pk` under both `identity` (`b"theuth/mesh/pq-bind/ed25519/1\0"`) and `identity-mldsa` (`b"theuth/mesh/pq-bind/mldsa65/1\0"`).
- **Publication & distribution**:
  - **Never** embed `mldsa_pk` or `IdentityBinding` in `pairing::Payload` (`1.<base32>`) or mDNS TXT (`_theuth-mesh._udp`, 255 B cap).
  - **On-connect frame**: Append `Msg::PqIdentity { binding: IdentityBinding, peers: Vec<IdentityBinding> }` to `Msg` ([crates/mesh/src/net.rs#L229](crates/mesh/src/net.rs#L229)). Sent immediately after `docs_on_connect` on every `theuth/mesh/1` connection (`peers` carries known verified bindings for other live mesh peers so offline/transitive peers' PQ keys propagate without direct connections; capped to stay well under `MAX_MSG = 1 MiB`).
  - **Pairing handshake**: Add optional `#[serde(default, skip_serializing_if = "Option::is_none")] pq_binding: Option<IdentityBinding>` to `Msg::PairHello` and `Msg::PairAck` so newly paired peers learn each other's PQ key immediately inside the authenticated QUIC pairing stream.
  - **Rollback-safe local persistence**: Create `peer_pq_keys (id TEXT PRIMARY KEY, mldsa_pk BLOB NOT NULL, binding_json TEXT NOT NULL, verified_ms INTEGER NOT NULL)` via `CREATE TABLE IF NOT EXISTS` in `Store::open` (matching `peer_docs_seen` at [crates/mesh/src/store.rs#L94-L108](crates/mesh/src/store.rs#L94-L108) — no numbered migration, so rolling back to an older binary never hits sqlx `VersionMissing`).
- **Verification & pinning rule**:
  - For `binding` in `Msg::PqIdentity` / `PairHello` / `PairAck`: `binding.ed25519_pk` MUST match `conn.remote_id()` (or a live paired peer for transitive `peers` entries), and **both** Ed25519 and ML-DSA-65 signatures MUST verify.
  - **Immutability (anti-swap)**: If `peer_pq_keys` already holds a `mldsa_pk` for `id`, a binding with a different `mldsa_pk` is rejected and logged as a warning; identical `mldsa_pk` is a no-op.
  - **Cutover**: Pre-PQ mesh peers never send `Msg::PqIdentity` and ignore it on receipt ([net.rs#L1798](crates/mesh/src/net.rs#L1798)); `Net::peer_pq_key(&id)` returns `None` until upgraded.

---

### 3.2 Surface B — Share Protocol (`crates/share-proto`, `crates/share`, `crates/share-edge`, `crates/secrets`)

- **Who signs & where the verifier gets the ML-DSA-65 public key**:
  1. **`Delegation` & `Rekey`** are signed by the **mesh share key**, not an engine key. Add sibling replicated vault secret **`mesh/share_key_mldsa`** (32-byte ML-DSA-65 seed, base64url, minted by lease holder alongside `mesh/share_key`, rotated and stashed in `rekey.stash` in lockstep during `Rekey`).
     - The edge does **not** know a mesh's PQ key ahead of time — just like Ed25519 `d.mesh`, the v2 `Delegation` body embeds `mesh_pq: pqsig::VerifyingKey` (1,952 B) and `Rekey` v2 embeds `old_pq: Option<pqsig::VerifyingKey>` + `new_pq: pqsig::VerifyingKey`.
     - On first valid hybrid v2 `Delegation` for `d.mesh`, the edge stores `meshes.mesh_pq` in `share-edge.sqlite` (`0005_mesh_pq.sql`: `ALTER TABLE meshes ADD COLUMN mesh_pq BLOB`).
  2. **`Retire`** is signed by the **edge's standby key**. Add sibling edge key files `<data_dir>/iroh.mldsa.key` and `<data_dir>/iroh.standby.mldsa.key` (32-byte seeds, `0600`) + optional config `standby_pq_public_hash: Option<[u8; 32]>` (SHA-256 of standby ML-DSA-65 pubkey).
     - `GET /v1/info` adds optional `sig_algs: Vec<SigAlg>` and `edge_pq_binding: Option<IdentityBinding>` (proving the connected edge's Ed25519 ↔ ML-DSA-65 binding).
     - `Retire` v2 embeds `edge_pq: pqsig::VerifyingKey`; `EdgePins` gains optional `standby_pq_hash: Option<[u8; 32]>` (pinned beside `DEFAULT_EDGE_TICKETS` in `crates/share/src/config.rs`, or carried in a future `ShareEdgeTicket` `Wire::V2` as a compact 32-byte hash rather than a 1,952-byte key).
- **Tags & Wire Envelopes**:
  - New tags in `crates/share-proto/src/signed.rs`:
    - `DELEGATION_TAG_V2 = b"theuth/share/delegation/2\0"`
    - `REKEY_TAG_V2 = b"theuth/share/rekey/2\0"`
    - `RETIRE_TAG_V2 = b"theuth/share/retire/2\0"`
  - Alg-agile `Signed` & `SignedRekey` (wire-compatible with v1 JSON):
    ```rust
    pub struct AlgSig {
        pub alg: pqsig::SigAlg,           // "ed25519" | "ml-dsa-65"
        #[serde(with = "b64::bytes")]
        pub sig: Vec<u8>,                 // 64 B or 3309 B
    }

    pub struct Signed {
        #[serde(with = "b64::bytes")]
        pub body: Vec<u8>,
        /// Present on v1 envelopes (Ed25519 over `<tag>/1\0 || body`).
        #[serde(default, skip_serializing_if = "Option::is_none", with = "b64::opt_array64")]
        pub sig: Option<[u8; 64]>,
        /// Present on v2 envelopes (alg-agile list over `<tag>/2\0 || body`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub sigs: Vec<AlgSig>,
    }

    pub struct SignedRekey {
        #[serde(with = "b64::bytes")]
        pub body: Vec<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "b64::opt_array64")]
        pub sig_old: Option<[u8; 64]>,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "b64::opt_array64")]
        pub sig_new: Option<[u8; 64]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub sigs_old: Vec<AlgSig>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub sigs_new: Vec<AlgSig>,
    }
    ```
  - Record body versioning (postcard):
    - `Delegation` v1 (`v = 1`): unchanged fields, decoded via `Delegation` (or `DelegationBody::V1` peeked by leading byte `v`).
    - `Delegation` v2 (`v = 2`): identical fields + `mesh_pq: [u8; 1952]` (serialized as byte slice in postcard), signed under `DELEGATION_TAG_V2` with `sigs = [Ed25519, MlDsa65]`.
    - `Rekey` v2 (`v = 2`): identical fields + `old_pq: Option<[u8; 1952]>` + `new_pq: [u8; 1952]`, signed under `REKEY_TAG_V2` with `sigs_old` (Ed25519 + MlDsa65 if `old_pq.is_some()`) and `sigs_new` (Ed25519 + MlDsa65).
    - `Retire` v2 (`v = 2`): identical fields + `edge_pq: [u8; 1952]`, signed under `RETIRE_TAG_V2` with `sigs = [Ed25519, MlDsa65]`.
- **Negotiation & Verification Rules**:
  - **Client → Edge negotiation**: Client reads `GET /v1/info`. If `info.sig_algs` contains `MlDsa65` AND the mesh has `mesh/share_key_mldsa`, client sends v2 hybrid `Delegation` / `Rekey` (passing `sig_v2: true` on `share_delegate`). Against deployed v1 edges (where `info.sig_algs` is absent/empty), client emits v1 `Signed { body, sig: Some(..), sigs: [] }` with `v = 1` — 100% wire-identical to today.
  - **Edge verification**:
    - v1 envelope (`sig.is_some()`, `sigs.is_empty()`, `body.v == 1`): verify Ed25519 under `<tag>/1\0`. Accepted **only if** `meshes.mesh_pq IS NULL` (pre-PQ mesh) and before the v1 sunset cutover (`min_client` bump).
    - v2 envelope (`sigs` non-empty, `sig.is_none()`, `body.v == 2`): reject duplicate `SigAlg`; require BOTH `Ed25519` (under `d.mesh`) AND `MlDsa65` (under `d.mesh_pq`) to verify over `<tag>/2\0 || body`.
    - **Anti-downgrade**: Once `meshes.mesh_pq` is stored for a mesh, any v1 delegation/rekey OR any v2 delegation/rekey whose `mesh_pq` / `old_pq` differs from `meshes.mesh_pq` is rejected (`403 bad_delegation` / `403 bad_signature`). A rekey from a PQ-pinned `old` MUST carry `new_pq`.
    - **Cutover**: Once all clients ≥ the PQ release (`edge.cfg.min_client` bumped), reject v1 delegations/rekeys unconditionally.

---

### 3.3 Surface C — A2A Agent Cards & Rosters (`crates/a2a`)

- **Constants**:
  - `JWS_ALG = "EdDSA"` (kept), `JWS_ALG_PQ = "ML-DSA-65"` (IETF JOSE draft algorithm name), `JWS_ACCEPTED_ALGS: &[&str] = &["EdDSA", "ML-DSA-65"]`.
  - `EXT_PQ_IDENTITY = "https://theuth.io/a2a/ext/pq-identity/v1"` (`required: Some(false)`, `params: { "alg": "ML-DSA-65", "pk": "<base64url-nopad 1952B>" }`).
  - `ROSTER_DOMAIN_PQ = "theuth/a2a/roster/pq/v2\n"` (while keeping `DOMAIN = "theuth/a2a/roster/v1\n"` for Ed25519).
- **Agent Card Dual JWS (General Multi-Signature Array in `AgentCard.signatures`)**:
  - **Signing**: Include `EXT_PQ_IDENTITY` in `card.capabilities.extensions`. Emit `card.signatures = Some(vec![sig_eddsa, sig_mldsa65])`:
    - **Index `[0]` MUST always be `alg: "EdDSA"`**: remote contacts on old versions read only `card.signatures.first()` ([contacts.rs#L696-L700](crates/a2a/src/contacts.rs#L696-L700)) and ignore unknown `required: false` extensions, so they verify `[0]` cleanly with zero breakage.
    - **Index `[1]` is `alg: "ML-DSA-65"`** with `protected = {"alg": "ML-DSA-65", "kid": eid, "typ": "JOSE"}` signing `BASE64URL(protected_pq).BASE64URL(JCS(card_without_signatures))` via pure ML-DSA-65 (`ctx = b""`).
    - Because `JCS(card_without_signatures)` commits to both `supported_interfaces` (`iroh:<eid>`) and `EXT_PQ_IDENTITY.params.pk`, the two JWS signatures **mutually bind** Ed25519 `eid` ↔ ML-DSA-65 `pk` without needing a separate 3.4 KB binding blob inside the card.
  - **Verification (`verify_card_with_pq(card, eid, pinned_pq: Option<&VerifyingKey>) -> Result<Option<VerifyingKey>, String>`)**:
    1. Validate `supported_interfaces` names `iroh:<eid>`.
    2. Parse all entries of `card.signatures`; reject duplicate algorithms within `JWS_ACCEPTED_ALGS`; ignore unknown future algorithms unless none of `JWS_ACCEPTED_ALGS` matches; require `kid == eid` on every recognized signature.
    3. **Always require a valid `"EdDSA"` signature** against `eid`.
    4. Extract optional `pk` from `EXT_PQ_IDENTITY` and optional `"ML-DSA-65"` signature:
       - If `pinned_pq` is `Some(pin)`: **require** `"ML-DSA-65"` signature AND (if `EXT_PQ_IDENTITY` present, `pk == pin`), and verify ML-DSA-65 against `pin` (anti-downgrade & anti-key-swap).
       - If `pinned_pq` is `None` and both `EXT_PQ_IDENTITY` and `"ML-DSA-65"` are present: verify ML-DSA-65 against `pk` and return `Ok(Some(pk))` so the caller pins `(eid -> pk)`.
       - If only one of `EXT_PQ_IDENTITY` / `"ML-DSA-65"` is present: reject as malformed.
       - If neither is present and `pinned_pq` is `None`: accept as legacy v1 remote contact (`Ok(None)`).
  - **Pin storage**: Local rollback-safe table `contact_pq_keys (eid TEXT PRIMARY KEY, mldsa_pk BLOB NOT NULL, pinned_ms INTEGER NOT NULL)` in `sessions.sqlite` (created idempotently via `CREATE TABLE IF NOT EXISTS`, cached in `offers::Cached`), populated after card verification in `ceremony.rs` and `offers.rs`.
  - **Card headroom**: Increase `CARD_MARGIN` in [crates/a2a/src/contacts/offers.rs#L35](crates/a2a/src/contacts/offers.rs#L35) from `4 * 1024` to `16 * 1024` so `rosters::trim` reserves space for the ~4.5 KB ML-DSA-65 JWS + ~2.7 KB `EXT_PQ_IDENTITY`.
- **Rosters (`rosters.rs`, `members.rs`, `records.rs`)**:
  - Extend `Copy` ([rosters.rs#L68-L79](crates/a2a/src/contacts/rosters.rs#L68-L79)) and `Sig` ([rosters.rs#L180-L185](crates/a2a/src/contacts/rosters.rs#L180-L185)) with additive fields:
    ```rust
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg_pq: Option<String>, // "ML-DSA-65"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig_pq: Option<String>, // base64url-nopad of 3309 B ML-DSA-65 sig
    ```
  - Extend `Carried` and `PathAnswer` with optional `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub pq_bindings: BTreeMap<String, pqsig::IdentityBinding>` (keyed by signer `eid`) so a contact can verify `sig_pq` from a newly added remote mesh member whose Agent Card it has not fetched yet.
  - **Signing**: Always produce Ed25519 `sig` over `DOMAIN || JCS({chain, version, members, signer})` (unchanged for old remote contacts!) AND, when local `net.sign_pq` is available, `alg_pq = Some("ML-DSA-65")` + `sig_pq` over `ROSTER_DOMAIN_PQ || JCS({chain, version, members, signer})`. Stored verbatim in `contact_rosters.roster` JSON (no SQLite schema change required!).
  - **Verification**: Hybrid AND — always verify Ed25519 `sig`; if `sig_pq.is_some()` OR `signer` has a pinned PQ key in `contact_pq_keys`, resolve `pk` (pinned key wins; else verify `pq_bindings[signer]`), reject if missing/mismatched, require `alg_pq == Some("ML-DSA-65")`, and verify `sig_pq` over `ROSTER_DOMAIN_PQ || JCS(...)`.
  - **Size-cap adjustment**: Because each `sig_pq` adds ~4.4 KB, add `PQ_SIGS_CARRIED_MAX: usize = 4` (keep `SIGS_MAX = 16` for Ed25519, attach `sig_pq` to the top-ranked `PQ_SIGS_CARRIED_MAX` signers per version when trimming to fit `NOTICE_BYTES_MAX` / `CARD_BYTES_MAX` / `PATH_BYTES_MAX`, preserving Ed25519 co-signers for quorum/hop reachability).
  - **Cutover**: Legacy v1 cards/rosters (Ed25519-only from unpinned peers) remain accepted until a future major release flips `REQUIRE_PQ_CARDS = true`.

---

### 3.4 Surface D — Release Signatures (`crates/update`, `crates/sandbox`, `crates/desktop`)

- **Algorithm choice**: Because `minisign-verify 0.3.0` is Ed25519-only (cannot verify minisign's SLH-DSA `minisign2.pub`), use **ML-DSA-65** (`pqsig`) as the additive PQ release signature over a domain-separated SHA-256 digest of the archive:
  - Signing input:
    `b"theuth/release/ml-dsa-65/1\0" || version.as_bytes() || b"\0" || asset_filename.as_bytes() || b"\0" || sha256(archive_bytes)`
  - Binding `version` and `asset_filename` mirrors minisign's trusted-comment protection against version-substitution attacks ([tauri-plugin-updater-2.14.1/src/updater.rs#L1919-L1930](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tauri-plugin-updater-2.14.1/src/updater.rs#L1919-L1930), [theuth-install.sh#L102-L109](deploy/computer/theuth-install.sh#L102-L109)) while streaming ~330 MB tarballs with O(1) memory (`sha2::Sha256` updated beside `minisign_verify::StreamVerifier`).
- **Manifest schema (`latest.json` / `latest-dev.json`)**:
  - Add optional `#[serde(default)] signature_pq: Option<String>` (base64url-nopad of 3,309-byte ML-DSA-65 signature) to each `platforms.<target>` object. Old CLI binaries, old `sandbox`, and `tauri-plugin-updater` all ignore unknown fields in `platforms.<target>`.
- **Compiled-in pubkey & exact zero-change behavior until owner generates key**:
  - Commit empty/comment-only `crates/update/pubkey_pq.txt` (loaded via `pub const PUBKEY_PQ: &str = include_str!("../pubkey_pq.txt");`).
  - `pub fn parse_pq_pubkey(raw: &str) -> anyhow::Result<Option<pqsig::VerifyingKey>>`: strips `#` comments and whitespace; returns `Ok(None)` when empty, `Ok(Some(vk))` when valid base64url of 1,952 B, `Err` if non-empty and malformed.
  - **Verification rule**:
    1. Always verify Ed25519 minisign (`PUBKEY` + `platform.signature`) exactly as today.
    2. If `parse_pq_pubkey(PUBKEY_PQ)?` is **`None`**: return `Ok(())` immediately — **behaviour is 100% unchanged** regardless of `signature_pq`.
    3. If `Some(pq_pk)` AND `platform.signature_pq` is `Some(sig_pq)`: verify ML-DSA-65 over `RELEASE_TAG_V1 || version || \0 || filename || \0 || sha256`. Any failure is fatal (`DownloadError::Fatal`, delete `.part`, refuse install).
    4. If `Some(pq_pk)` AND `platform.signature_pq` is `None`: log a warning and accept while `const REQUIRE_PQ_RELEASE: bool = false` (Phase 1 rollout); flip `REQUIRE_PQ_RELEASE = true` at cutover once CI signs all platforms with the owner's PQ key.
  - Provide a tiny signing helper (e.g. `pqsig::release_signing_input(version, filename, &sha256)`) and document a small owner-only keygen/sign CLI command so the owner can generate the offline ML-DSA-65 release key, commit its base64url pubkey to `crates/update/pubkey_pq.txt`, and wire `THEUTH_UPDATE_PQ_KEY` into `.github/workflows/release.yml` & `scripts/release-dev.sh`.
- **Tauri desktop updater — what we CAN and CANNOT change**:
  - **Cannot change** (owned by upstream `tauri-plugin-updater 2.14.1`): `tauri.conf.json` `plugins.updater.pubkey` MUST stay Ed25519 minisign; `latest.json` MUST keep `platforms[target].signature` as Ed25519 minisign; `Update::download` internally verifies only Ed25519.
  - **Can change** (in [crates/desktop/src/update.rs#L405-L470](crates/desktop/src/update.rs#L405-L470)): Right after `update.download(...)` returns `bytes: Vec<u8>` (both primary and fallback paths), inspect `update.raw_json["platforms"][&update.target]["signature_pq"].as_str()`, compute `sha2::Sha256::digest(&bytes)`, and call `pqsig::verify_release_pq(include_str!("../../update/pubkey_pq.txt"), &update.version, update.download_url.as_str(), &digest, sig_pq)?` before storing `(update, bytes)` in `Pending`. Desktop therefore enforces full hybrid Ed25519 + ML-DSA-65 without forking `tauri-plugin-updater` or linking `crates/update`.
- **Docker / `theuth-install.sh`**: Keep `minisign -Vq` in [deploy/computer/Dockerfile#L41](deploy/computer/Dockerfile#L41) and [deploy/computer/theuth-install.sh#L97](deploy/computer/theuth-install.sh#L97) (preserving [crates/sandbox/src/docker.rs#L469](crates/sandbox/src/docker.rs#L469)); subsequent self-updates inside the container run through `crates/update`'s hybrid verifier.

---

## 4. File-Disjoint Builder Lanes & Shared Contract

### Phase 0 — Foundation Contract (land first, ~150 LOC, zero behavioral change)

**Owned files**:
- `Cargo.toml` (add `ml-dsa` & `pqsig` to `[workspace.dependencies]`)
- `crates/pqsig/Cargo.toml`
- `crates/pqsig/src/lib.rs`
- Dependency-only 1-line additions (`pqsig = { workspace = true }`) in `crates/mesh/Cargo.toml`, `crates/share-proto/Cargo.toml`, `crates/share/Cargo.toml`, `crates/share-edge/Cargo.toml`, `crates/a2a/Cargo.toml`, `crates/update/Cargo.toml`, `crates/sandbox/Cargo.toml`, `crates/desktop/Cargo.toml` (plus `sha2 = { workspace = true }` in `crates/update/Cargo.toml` and `crates/sandbox/Cargo.toml`).

**Shared Contract exported by `pqsig`**:
```rust
pub const SEED_LEN: usize = 32;
pub const PK_LEN: usize = 1952;
pub const SIG_LEN: usize = 3309;

pub const BIND_ED25519_TAG: &[u8] = b"theuth/mesh/pq-bind/ed25519/1\0";
pub const BIND_MLDSA65_TAG: &[u8] = b"theuth/mesh/pq-bind/mldsa65/1\0";
pub const RELEASE_TAG_V1: &[u8]   = b"theuth/release/ml-dsa-65/1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SigAlg {
    Ed25519,
    #[serde(rename = "ml-dsa-65")]
    MlDsa65,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PqError { InvalidSeedLength, InvalidPublicKey, InvalidSignature, VerifyFailed, InvalidEncoding }

pub struct SigningKey(/* ZeroizeOnDrop */);
impl SigningKey {
    pub fn generate() -> Self;
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Self;
    pub fn to_seed(&self) -> zeroize::Zeroizing<[u8; SEED_LEN]>;
    pub fn verifying_key(&self) -> VerifyingKey;
    pub fn sign(&self, msg: &[u8]) -> Signature;                        // FIPS 204 det, ctx = b""
    pub fn sign_tagged(&self, tag: &[u8], body: &[u8]) -> Signature;    // sign(tag || body)
}

#[derive(Clone, PartialEq, Eq)]
pub struct VerifyingKey(/* ... */);
impl VerifyingKey {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqError>;
    pub fn to_bytes(&self) -> [u8; PK_LEN];
    pub fn to_b64url(&self) -> String;
    pub fn from_b64url(s: &str) -> Result<Self, PqError>;
    pub fn sha256(&self) -> [u8; 32];
    pub fn verify(&self, msg: &[u8], sig: &Signature) -> Result<(), PqError>;
    pub fn verify_tagged(&self, tag: &[u8], body: &[u8], sig: &Signature) -> Result<(), PqError>;
}

#[derive(Clone, PartialEq, Eq)]
pub struct Signature(/* [u8; SIG_LEN] */);
impl Signature {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqError>;
    pub fn to_bytes(&self) -> [u8; SIG_LEN];
    pub fn to_b64url(&self) -> String;
    pub fn from_b64url(s: &str) -> Result<Self, PqError>;
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IdentityBinding {
    pub v: u8,                     // = 1
    pub ed25519_pk: String,        // base64url 32 B
    pub mldsa_pk: String,          // base64url 1952 B
    pub sig_ed25519: String,       // base64url 64 B
    pub sig_mldsa: String,         // base64url 3309 B
}
impl IdentityBinding {
    pub fn create(
        ed25519_pk: &[u8; 32],
        ed_sign: impl FnOnce(&[u8]) -> [u8; 64],
        pq_sk: &SigningKey,
    ) -> Self;
    pub fn verify(
        &self,
        expected_ed25519_pk: &[u8; 32],
        ed_verify: impl FnOnce(&[u8], &[u8; 64]) -> bool,
    ) -> Result<VerifyingKey, PqError>;
}

pub fn parse_release_pubkey(raw: &str) -> Result<Option<VerifyingKey>, PqError>;
pub fn release_signing_input(version: &str, filename: &str, sha256: &[u8; 32]) -> Vec<u8>;
pub fn verify_release_optional(
    pubkey_txt: &str,
    version: &str,
    url_or_filename: &str,
    sha256: &[u8; 32],
    sig_pq_b64: Option<&str>,
    require_when_pubkey_set: bool,
) -> Result<(), PqError>;
```

### Parallel File-Disjoint Builder Lanes (run concurrently after Phase 0)

| Lane | Scope | Owned Files (strictly disjoint) | Cross-Lane Seam |
|---|---|---|---|
| **Lane 1: Mesh Identity (Surface A)** | `identity-mldsa`, `IdentityBinding`, `peer_pq_keys`, `Msg::PqIdentity`, `PairHello`/`PairAck` optional binding, `Net::sign_pq` / `pq_public` / `pq_binding` / `peer_pq_key` | `crates/mesh/src/identity.rs`, `crates/mesh/src/store.rs`, `crates/mesh/src/net.rs`, `crates/mesh/src/net_ios.rs`, `crates/mesh/src/lib.rs` | Exposes `Net::sign_pq(&self, msg: &[u8]) -> Vec<u8>`, `Net::pq_public(&self) -> pqsig::VerifyingKey`, `Net::pq_binding(&self) -> pqsig::IdentityBinding`, `Net::peer_pq_key(&self, id: &str) -> Option<pqsig::VerifyingKey>`. |
| **Lane 2: Share Protocol (Surface B)** | `mesh/share_key_mldsa`, `Signed`/`SignedRekey` v2 + tags `/2\0`, `Info.sig_algs`, holder/rekey/edge hybrid sign+verify, `meshes.mesh_pq`, edge `iroh*.mldsa.key` | `crates/secrets/src/vault.rs`, `crates/mesh/src/share.rs`, `crates/share-proto/src/**`, `crates/share/src/**`, `crates/share-edge/src/**`, `crates/share-edge/migrations/0005_mesh_pq.sql`, `crates/share-edge/tests/**` | Zero overlap with Lane 1 (`crates/mesh/src/share.rs` only touches `secrets::Vault` + `pqsig`, never `identity.rs`/`net.rs`). |
| **Lane 3: A2A Cards & Rosters (Surface C)** | `JWS_ALG_PQ = "ML-DSA-65"`, `EXT_PQ_IDENTITY`, dual-JWS `sign_card`/`verify_card`, `CARD_MARGIN` bump, `contact_pq_keys` pinning, roster `alg_pq`/`sig_pq`/`pq_bindings` + `PQ_SIGS_CARRIED_MAX` | `crates/a2a/src/contacts.rs`, `crates/a2a/src/contacts/offers.rs`, `crates/a2a/src/contacts/ceremony.rs`, `crates/a2a/src/contacts/rosters.rs`, `crates/a2a/src/contacts/members.rs`, `crates/a2a/src/contacts/records.rs`, `crates/a2a/src/contacts/e2e_tests/**` | Core `sign_card`/`verify_card`/`rosters` accept closures (`&dyn Fn(&[u8]) -> Vec<u8>`) so all unit/protocol tests run standalone during parallel build; final 3-line integration hookup in `contacts.rs#L947`, `offers.rs#L365`, `members.rs#L124` calls Lane 1's `net.sign_pq` / `net.pq_public()` once Lane 1 merges. |
| **Lane 4: Release Signatures (Surface D)** | `crates/update/pubkey_pq.txt` (empty), `Platform.signature_pq`, streaming SHA-256 + additive ML-DSA-65 verify in `update`, `sandbox::release`, and `desktop::update` (`raw_json`); doc update in `docs/design/39-update.md` | `crates/update/pubkey_pq.txt`, `crates/update/src/lib.rs`, `crates/sandbox/src/release.rs`, `crates/desktop/src/update.rs`, `docs/design/39-update.md` | 100% independent of Lanes 1–3; uses only `pqsig` from Phase 0. |

---

## 5. Risks & Mitigations

1. **Wire compatibility with deployed `theuth-share-edge` instances**:
   - *Risk*: Deployed v1 edges reject `Delegation.v == 2` with `403 bad_delegation` ([signed.rs#L185-L187](crates/share-proto/src/signed.rs#L185-L187)) and require `Signed.sig` (`[u8; 64]`).
   - *Mitigation*: Clients MUST check `GET /v1/info`'s `sig_algs` before constructing `POST /v1/hello` or `POST /v1/mesh/rekey`, emitting pure v1 records against v1 edges and v2 hybrid records only against edges advertising `ml-dsa-65`. Similarly, `share_delegate` RPC carries optional `sig_v2: Option<bool>` (defaults to `false`) so upgraded lease holders serve old peers and old edges seamlessly.
2. **Wire compatibility with remote A2A contacts on old builds**:
   - *Risk*: Old contacts only inspect `card.signatures[0]` ([contacts.rs#L696-L700](crates/a2a/src/contacts.rs#L696-L700)) and fail if `protected.alg != "EdDSA"`.
   - *Mitigation*: Always place `"EdDSA"` at `card.signatures[0]` and `"ML-DSA-65"` at `card.signatures[1]`, mark `EXT_PQ_IDENTITY` `required: false`, keep Ed25519 `sig` over `DOMAIN` unchanged on roster `Copy`/`Sig`, and omit `alg_pq`/`sig_pq` when `None`.
3. **Signature & key sizes vs. protocol budgets, tickets, URLs, and mDNS**:
   - **ML-DSA-65 sizes**: 1,952 B pubkey (~2,603 base64url / ~3,124 base32 chars) + 3,309 B sig (~4,412 base64url chars).
   - **Never put PQ keys or sigs in tickets/URLs/mDNS**:
     - `mesh` pairing strings (`1.<base32>`, [pairing.rs#L137](crates/mesh/src/pairing.rs#L137)), `a2a` `InviteTicket` (`theuth-contact:1.`, [ceremony.rs#L60](crates/a2a/src/contacts/ceremony.rs#L60)), and `ShareEdgeTicket` (`theuthedge...`, [ticket.rs#L94](crates/share-proto/src/ticket.rs#L94)) MUST stay compact (for paste/QR/config); at most carry a 32-byte SHA-256 fingerprint (~52 base32 chars) if pinning is needed out-of-band.
     - Nearby mDNS TXT records have a hard 255-byte limit ([nearby.rs#L65](crates/mesh/src/nearby.rs#L65)); PQ keys travel exclusively in-band over QUIC.
   - **A2A `CARD_MARGIN` overflow**: Today `CARD_MARGIN = 4 KiB` ([offers.rs#L35](crates/a2a/src/contacts/offers.rs#L35)), which is smaller than a single ML-DSA-65 JWS (~4.5 KB) + `EXT_PQ_IDENTITY` (~2.7 KB). Must bump `CARD_MARGIN` to `16 KiB` so trimmed cards never exceed `CARD_BYTES_MAX = 256 KiB`.
   - **A2A roster payload explosion**: `CARRIED (8) × SIGS_MAX (16) × 4.5 KB` ≈ **576 KiB**, exceeding `NOTICE_BYTES_MAX = 192 KiB` and `CARD_BYTES_MAX = 256 KiB` ([rosters.rs#L24-L34](crates/a2a/src/contacts/rosters.rs#L24-L34)). Mitigate via `PQ_SIGS_CARRIED_MAX = 4` per version on the wire (keeping up to 16 Ed25519 co-signers) + updating `rosters::trim` to account for `pq_bindings` byte size.
   - **Share control API `MAX_JSON_BODY = 64 KiB`**: v2 `Hello` (~7.5 KB) and v2 `SignedRekey` (~14.8 KB) fit comfortably within 64 KiB, but `Rekey.revoke` with many engines should be size-tested against 64 KiB.
4. **Downgrade attacks during hybrid transition**:
   - *Risk*: An attacker with a future quantum break on Ed25519 could strip the PQ signature and replay/forge a v1 record.
   - *Mitigation*: Enforce **sticky pinning** on every surface (`peer_pq_keys` in mesh, `meshes.mesh_pq` on share-edge, `contact_pq_keys` in a2a): once a peer/mesh/contact presents a verified PQ key, Ed25519-only downgrades and silent PQ key swaps are permanently rejected. Complete protection arrives when v1 fallback is disabled at each surface's cutover.
5. **SQLite rollback safety**:
   - *Risk*: Numbered sqlx migrations in `mesh.sqlite` or `sessions.sqlite` break rollback to older builds (`VersionMissing`, [crates/mesh/src/store.rs#L98-L101](crates/mesh/src/store.rs#L98-L101)).
   - *Mitigation*: Create `peer_pq_keys` and `contact_pq_keys` via idempotent `CREATE TABLE IF NOT EXISTS` in store open (matching `peer_docs_seen`). Only `share-edge` (standalone server, not rolled back across clients) uses `0005_mesh_pq.sql`.
6. **Desktop updater & Docker/shell bootstrap limits**:
   - `tauri-plugin-updater` itself verifies Ed25519 only; desktop achieves hybrid security via post-download verification on `Update::raw_json` + `bytes` before `install()`.
   - `deploy/computer/Dockerfile` and `theuth-install.sh` still rely on apt's Ed25519-only `minisign` for initial container bootstrap until Ubuntu ships PQ-capable `minisign` or `theuth-install.sh` invokes a baked `t` verifier.
   - iroh's QUIC TLS handshake itself remains Ed25519-authenticated (iroh only accepts Ed25519 `EndpointId`s); hybrid signatures protect application-layer identities, delegations, cards, rosters, and releases independently of iroh's transport authentication.

---

## 6. Checks (Gate Commands per Lane)

Every lane must pass `cargo clippy` (workspace denies all clippy warnings, [Cargo.toml#L514-L515](Cargo.toml#L514-L515), and warns on `missing_docs`, [#L508](Cargo.toml#L508)) plus targeted unit/interop tests:

- **Phase 0 (`pqsig`)**:
  - `cargo test -p pqsig`
  - `cargo clippy -p pqsig --all-targets`
  - Must test: 32 B seed round-trip, 1,952 B pk / 3,309 B sig lengths, `IdentityBinding` dual-sig happy path + Ed25519 tamper + ML-DSA tamper + key mismatch, `parse_release_pubkey("") == Ok(None)`, `verify_release_optional` no-op when pubkey empty vs strict verify when pubkey + sig present.
- **Lane 1 (`mesh` — Surface A)**:
  - `cargo test -p mesh`
  - `cargo clippy -p mesh --all-targets`
  - Must test: `identity-mldsa` 32 B `0600` create/load stability without altering `first_seen_ms`; `Msg::PqIdentity` exchange on connect; `PairHello`/`PairAck` backward-compat decode without `pq_binding`; `peer_pq_keys` rejects key swap once pinned.
- **Lane 2 (`secrets` + `share-proto` + `share` + `share-edge` — Surface B)**:
  - `cargo test -p share-proto`
  - `cargo test -p share-edge`
  - `cargo test -p share`
  - `cargo test -p secrets mesh_share_key`
  - `cargo clippy -p share-proto -p share -p share-edge --all-targets`
  - Must test: v1 `Signed`/`SignedRekey`/`Retire` JSON round-trip unchanged; v2 hybrid `Delegation`/`Rekey`/`Retire` verify (both sigs required, tampering either fails, tag cross-domain fails); edge rejects v1 downgrade once `meshes.mesh_pq` is set; client falls back to v1 when `Info.sig_algs` is empty and upgrades to v2 when `MlDsa65` is advertised; v2 `Hello` and `SignedRekey` JSON well under `MAX_JSON_BODY`.
- **Lane 3 (`a2a` — Surface C)**:
  - `cargo test -p a2a`
  - `cargo clippy -p a2a --all-targets`
  - Must test: dual-signed card has `signatures[0].alg == "EdDSA"` and `signatures[1].alg == "ML-DSA-65"` (legacy v1 verifier reading `signatures[0]` still accepts it); tampering either JWS fails hybrid verify; pinned contact rejects EdDSA-only downgrade and PQ key swap; roster `Copy` with `alg_pq`/`sig_pq` verifies hybrid AND, degrades cleanly to Ed25519 on old deserializer, and stays under `CARD_BYTES_MAX` / `NOTICE_BYTES_MAX` with `CARD_MARGIN = 16 KiB` and `PQ_SIGS_CARRIED_MAX = 4`.
- **Lane 4 (`update` + `sandbox` + `desktop` — Surface D)**:
  - `cargo test -p update`
  - `cargo test -p sandbox release`
  - `cargo test -p sandbox docker` (confirms [crates/sandbox/src/docker.rs#L469](crates/sandbox/src/docker.rs#L469) stays green)
  - `cargo test -p desktop update`
  - `cargo clippy -p update -p sandbox -p desktop --all-targets`
  - Must test: with empty `pubkey_pq.txt`, all existing `update` and `sandbox::release` tests pass unchanged with or without `signature_pq`; with a test ML-DSA-65 pubkey + valid `signature_pq`, download succeeds; with bad `signature_pq` or version/filename mismatch, download fails fatally and leaves existing exe untouched; `desktop::update` rejects bad `signature_pq` extracted from `Update.raw_json` before staging.
- **Final integration gate (after all lanes merge)**:
  - `cargo test -p pqsig -p mesh -p share-proto -p share -p share-edge -p a2a -p update -p sandbox -p desktop`
  - `cargo clippy -p pqsig -p mesh -p share-proto -p share -p share-edge -p a2a -p update -p sandbox -p desktop --all-targets`

---

## 7. Review fixes (2026-12-05)

Post-integration security review fixes landed on `pq/sig`:

1. **A2A proof-path PQ pinning deferred until verification & adoption** (`crates/a2a/src/contacts/members.rs`): `fetch_path` returns `(verified, learned)` without mutating pins; `paths`/`bootstrap`/`diverge`/`round_fetches` pin newly learned ML-DSA-65 keys only after `rosters::verify_path`, adoption/corroboration, and state writes succeed, filtered to signers and members of the accepted path.
2. **Prevented PQ roster signature downgrade past `PQ_SIGS_CARRIED_MAX`** (`crates/a2a/src/contacts/rosters.rs`): `entries()` never emits a PQ-signed copy with `alg_pq`/`sig_pq` stripped (omitting excess PQ co-signers instead), and `sig_rank()` prioritizes pinned signers ahead of unpinned previous members so contacts pinned to rank-5+ mesh engines still verify.
3. **Crash-resumable lockstep PQ rekey & settled PQ check** (`crates/share/src/rekey.rs`): `RekeyState::Writing` checks independently whether `mesh/share_key_mldsa` still equals `old_pq` when `k.public() == pending.public()` and finishes `replace_pq` before `Settling`; `replace_pq` CAS misses (`Ok(None)`) re-read the winning PQ key and reconcile `pending` in `rekey.stash`; `Settling` and `settled()` verify that the PQ share key rotated away from `old_pq`.
4. **Mesh pairing PQ enforcement & control connection teardown** (`crates/mesh/src/net.rs`): `PairHello` and `PairAck` verify `pq_binding` before `learn()`/`adopt_pairing()`, failing pairing (`PairReject`/bail) when a provided binding fails verification/anti-swap or when a binding is omitted for an already-pinned peer; `pq_identity_frame` closes the control connection on a failed or key-swapping remote binding.
5. **Share-edge `/v1/hello` `mesh_pq` TOCTOU closure** (`crates/share-edge/src/store.rs`, `crates/share-edge/src/control.rs`): `attach_tx` checks any stored `meshes.mesh_pq` inside `BEGIN IMMEDIATE` before consuming invites or mutating `meshes`/`mesh_engines`, returning `AttachOutcome::BadPqPin` → `403 bad_delegation` on mismatch or downgrade.
6. **Key material zeroization & atomic offline keygen** (`crates/share-edge/src/lib.rs`, `crates/share/src/rekey.rs`): wrapped read/decoded seed buffers and arrays in `Zeroizing`, implemented `Drop` + `ZeroizeOnDrop` on `StashEntry`/`StashFile` and `Zeroizing` around `Stash::load` buffers, and made `share_edge::keygen` refuse an existing `*.mldsa.key` and remove `out` on sibling write error.
7. **Release scripts PQ signing & verification gate** (`scripts/release-s3.sh`, `scripts/release-dev.sh`, `crates/pqsig/examples/release_verify.rs`): when `crates/update/pubkey_pq.txt` has non-comment content, both scripts require `PQSIG_RELEASE_SEED` and verify every generated `signature_pq` via `pqsig --example release_verify` before uploading `latest.json` / `latest-dev.json`.
   - Accompanying review nits: `PqPins::load` backs up corrupt files to `.corrupt-<ts>` and logs at error while `pin_pq_key` propagates save failures; `chain_copies_with_net` verifies own-mesh copies' `sig_pq` against `net.pq_public()`/`net.peer_pq_key()`; `desktop::update::extract_signature_pq` matches `download_url` first and only uses `platforms[target]` when its `url` matches; `DialedEdges::attach` and `supports_pq` call `verify_edge_pq_binding(&info)?`; `Ctx::pin` rejects a card lacking PQ identity for an already PQ-pinned eid; `pqsig::release_signing_input` replaces `.expect` on `u32::try_from` with `Result<Vec<u8>, PqError>` (`InvalidEncoding`).
