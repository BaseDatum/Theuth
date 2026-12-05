# 241 — theuth on post-quantum cryptography

*Survey and migration plan · 2026-12-05 · theuth v2.39.5 (`e85a490b4`) · read-only investigation, nothing changed*
*Status: Phase 0 landed on branch pq/p0; Phases 1–2 in progress.*

## 1. Bottom line

- **Key exchange is mostly there already, by accident.** Every rustls link on aws-lc-rs — iroh mesh, relay, share visitor TLS, outbound HTTPS — offers and prefers **X25519MLKEM768**. That's only because the AWS SDK switches on rustls' `prefer-post-quantum` feature through feature unification; our own crates all set `default-features = false`. One explicit feature line makes it deliberate.
- **The one key exchange that is not post-quantum is our own Noise channel** (`theuth-link-1`, X25519) between phones, browsers and engines. It carries long-lived confidential traffic, so harvest-now-decrypt-later applies to it. It is the most urgent real work.
- **Signatures are the long pole.** An engine's identity *is* its Ed25519 key. Share delegations hardcode `sig: [u8; 64]`, A2A cards pin `alg: "EdDSA"`, and update signatures are minisign/Ed25519. These are not exposed to harvest-now-decrypt-later, so they run on the NIST clock: deprecated after 2030, disallowed after 2035. They do need protocol changes, and the formats to carry those changes are not in place yet.
- **Symmetric crypto needs nothing.** The vault (XChaCha20-Poly1305 + Argon2id), HMAC-SHA256, SHA-256, BLAKE3 and PKCE are all post-quantum adequate.
- **Already post-quantum via upstream:** Signal (PQXDH + SPQR triple ratchet in the linked libsignal) and sandbox SSH (russh 0.65 offers `mlkem768x25519-sha256` first).
- **Found on the way, not a post-quantum issue:** SQLCipher is compiled in, but **no database is keyed**. `replica.sqlite` and the Signal `presage.db` sit in plaintext.

## 2. Where we stand, by surface

| Surface | Key exchange | Authentication | Status | Owner of the fix |
|---|---|---|---|---|
| Engine↔engine mesh (iroh/noq QUIC, all `theuth/*` ALPNs) | X25519MLKEM768 ✅ (accidental) | Ed25519 raw public key ❌ | KEX done, auth classical | us (pin) + iroh (auth) |
| iroh relay path | aws-lc-rs hybrid ✅ to our relays; n0 public relays still X25519 ⚠️ | Ed25519 | partial | us (self-host) / n0 |
| Phone/browser pairing `Noise_IKpsk2`, sessions `Noise_IK`, uplink `Noise_NK` | X25519 ❌ | X25519 statics ❌ | **classical, HNDL-exposed** | us |
| Relay TLS (`--tls`, axum-server) | hybrid ✅ (accidental) | WebPKI cert | KEX done | us (pin) |
| Public share: visitor TLS on engine | hybrid ✅ (accidental) | ECDSA P-256 cert ❌ | KEX done | us + Let's Encrypt MTC |
| Share edge↔engine control (`theuth/share/1`) | via mesh ✅ | Ed25519 delegations, `sig:[u8;64]` ❌ | auth classical, hard format | us |
| A2A agent cards / rosters | n/a | JWS EdDSA ❌ | classical, single alg | us |
| Self-update, sandbox and docker install | n/a | minisign Ed25519 ❌ | classical | us + minisign-verify / Tauri |
| Outbound HTTPS (Slack, Telegram, OAuth, web…) | hybrid where server supports ✅ | WebPKI | fine | — |
| Sandbox SSH (russh) | mlkem768x25519 ✅ | host keys classical | KEX done | — |
| Signal (presage → libsignal) | PQXDH + SPQR ✅ | XEdDSA | done upstream | Signal |
| WhatsApp (wacore) | Curve25519 ❌ | classical | classical | upstream only |
| Vault, mesh keyring, link PSKs, web logins | XChaCha20-Poly1305 / Argon2id ✅ | — | adequate | — |
| `replica.sqlite`, `presage.db` | **unencrypted** | — | not a PQ issue | us |

## 3. Threat model in one paragraph

A quantum adversary does two different kinds of damage. **Key exchange** is attacked retroactively: traffic recorded today is decrypted once a CRQC exists (harvest-now-decrypt-later). Every confidential channel without a post-quantum KEM is therefore already exposed, however far away the CRQC is. **Signatures** are attacked only live: forging needs the quantum computer at the moment of the attack. Signatures follow the regulatory clock — NIST IR 8547 (final, Oct 2026) deprecates RSA/ECDSA/EdDSA after 2030 and disallows them after 2035; the EO 14412 / OMB M-26-15 targets are post-quantum key establishment by 2030-12-31 and post-quantum signatures by 2031-12-31. **Symmetric** primitives with 256-bit keys lose half their strength to Grover and stay adequate; NIST does not expect a transition.

## 4. Inventory — transport

| # | Use | Code | Primitive | Post-quantum today? |
|---|---|---|---|---|
| T1 | Mesh endpoint | `crates/mesh/src/net.rs#L604-L614` (`presets::Minimal`, no kx override) | TLS 1.3 via aws-lc-rs; auth Ed25519 RPK (`iroh-1.4.1/src/tls/verifier.rs#L17-L24` accepts only Ed25519) | KEX yes, auth no |
| T2 | rustls group order | `rustls-0.23.46/src/crypto/aws_lc_rs/mod.rs#L250-L262` | `X25519MLKEM768` first **iff** `prefer-post-quantum` | yes — feature on via `aws-smithy-http-client/rustls-aws-lc` |
| T3 | Process provider | `crates/theuth/src/main.rs#L1952-L1955`, `crates/desktop/src/ios_engine.rs#L425`, guarded installs in relay/slack/telegram/share-edge | aws-lc-rs | yes |
| T4 | Link Noise suite | `crates/link/src/identity.rs#L11-L14` (`SUITE = "25519_AESGCM_SHA256"`, `PROTOCOL = "theuth-link-1"`), patterns `crates/link/src/conn.rs#L144-L211`, `crates/link/src/uplink.rs#L198-L212`, `crates/relay/src/relay.rs#L25-L27` | X25519, AES-256-GCM, SHA-256 | **no** |
| T5 | Device side of Noise | `desktop/ui/src/link/noise.ts#L1-L2`, `desktop/ui/src/link/keys.ts#L27-L33` | WebCrypto X25519 (no ML-KEM in WebCrypto) | **no** |
| T6 | Share visitor TLS | `crates/share/src/visitor.rs#L154-L166` | `builder_with_provider(aws_lc_rs::default_provider())` | KEX yes; cert P-256 (`crates/share/src/keys.rs#L39-L46`) |
| T7 | Share delegations | `crates/share-proto/src/signed.rs#L14-L30` | Ed25519, `sig: [u8; 64]`, tags `theuth/share/delegation/1\0` etc. | no |
| T8 | A2A cards, rosters | `crates/a2a/src/contacts.rs#L63-L64`, `#L708`; `crates/a2a/src/contacts/rosters.rs#L1-L15` | JWS EdDSA, Ed25519 over JCS | no |
| T9 | Sandbox SSH | `crates/sandbox/src/ssh.rs#L155-L183` (no kex override); russh order `russh-0.65.0/src/negotiation.rs#L162-L176` | mlkem768x25519-sha256 first | KEX yes |
| T10 | No transport crypto | `crates/rpc/src/lib.rs#L90-L95` (loopback + token), `crates/guard/src/proxy.rs#L758-L760` (blind CONNECT) | — | n/a |

Design decisions that constrain the plan: `docs/design/31-link.md#L27-L37` chose the Noise suite *"so the device side is pure WebCrypto"*; `docs/design/67-agents.md#L115` — *"An engine's identity is its iroh `EndpointId` (an Ed25519 public key)"*.

## 5. Inventory — at rest and signatures

| # | Use | Code | Primitive | Verdict |
|---|---|---|---|---|
| R1 | Vault DEK envelope | `crates/secrets/src/envelope.rs#L7-L16`, `#L103-L106`, `#L170-L196` | Argon2id (64 MiB, t=3) → XChaCha20-Poly1305; keychain and device KEKs via SHA-256 | adequate; `version: 1` lets us add a KEM wrap later |
| R2 | Vault rows, mesh key, link PSKs, web logins, doc meta | `crates/secrets/src/vault.rs#L1632-L1655`, `crates/link/src/store.rs#L32`, `crates/webprofile/src/store.rs#L411`, `crates/document/src/meta.rs#L317` | `nonce ‖ XChaCha20-Poly1305` | adequate; **no version byte** |
| R3 | Mesh identity | `crates/mesh/src/identity.rs#L1-L3`, `#L152-L170` | raw 32-byte Ed25519 secret, 0600, outside the vault | **no**, and the hardest to change |
| R4 | Update signatures | `crates/update/src/lib.rs#L58-L61` (`include_str!("../pubkey.txt")`), verify `#L1253-L1309`; `crates/sandbox/src/release.rs#L87`, `crates/sandbox/src/docker.rs#L469` | minisign Ed25519, one `signature` per platform | no |
| R5 | SQLite stores | `crates/replica/src/store.rs#L25-L38`, `crates/signal/src/presage.rs#L346-L354` | SQLCipher linked, never keyed | **unencrypted** |
| R6 | Webhooks, plugin hashes, PKCE, share passwords, contact files | `crates/webhooks/src/verify.rs#L18-L19`, `crates/plugins/src/manifest.rs#L1623-L1627`, `crates/oauth/src/lib.rs#L328-L345`, `crates/share/src/gate.rs#L106-L118`, `crates/a2a/src/contacts/files.rs#L909-L921` | HMAC-SHA256, SHA-256, Argon2id, BLAKE3 | adequate |

Post-quantum crates already in `Cargo.lock`. All of them arrive transitively, and **no theuth source calls any of them**: `libcrux-ml-kem`, `spqr`, `hpke-rs` and `aes-gcm-siv` (via presage → libsignal); `ml-kem` and `sha3` (via russh); `ml-dsa` (via bitwarden-crypto).

## 6. Migration blockers

1. **Identity = Ed25519 public key.** Engine ids, pairing strings, tickets, delegation fields and the A2A `kid` are all that key. iroh's verifier accepts only Ed25519.
2. **Fixed-size wire structs.** `Signed { sig: [u8; 64] }` is positional postcard with no algorithm field. Link statics are `[u8; 32]`.
3. **Single-algorithm verifiers.** `protected.alg != JWS_ALG` rejects everything that is not EdDSA.
4. **WebCrypto has no ML-KEM.** A post-quantum pairing handshake means shipping a JS KEM to every browser and WebView.
5. **Unversioned ciphertexts.** Every `nonce ‖ ct` blob except `vault-keys.json` has no version byte. That doesn't matter for post-quantum (symmetric is fine), but any future cipher change means re-encrypting.
6. **Update chain.** Shipped clients carry one minisign key. Old clients must keep verifying until a cut-off we haven't defined.

## 7. Plan

### Phase 0 — make the accident deliberate (days)

- [ ] Workspace `Cargo.toml`: add `rustls = { version = "0.23", default-features = false, features = ["aws-lc-rs", "prefer-post-quantum", "std", "tls12", "logging"] }` as a workspace dep, and switch the eight per-crate `rustls` lines to `workspace = true`.
- [ ] Test: an iroh endpoint pair and a rustls loopback pair assert `negotiated_key_exchange_group() == X25519MLKEM768`. Fail CI if it regresses (catches the AWS SDK leaving or a `ring` provider sneaking in).
- [ ] Expose the negotiated group per mesh peer in engine stats, so posture is measured instead of inferred.
- [ ] Check the iOS endpoint (`crates/mesh/src/net_ios.rs#L19-L22`) and the relay image's build features use aws-lc-rs.
- [ ] Self-host relays, or note that n0's public relays still negotiate X25519 for the relay hop. Mesh payloads stay end-to-end QUIC, so this is metadata exposure only.

### Phase 1 — post-quantum pairing channel `theuth-link-2` (weeks; the urgent item)

Recommended shape — the hybrid uses the PSK slot, as snow's maintainer recommends ([snow #223](https://github.com/mcginty/snow/issues/223)), Rosenpass-style:

1. Keep the Noise patterns and suite. Add an ML-KEM-768 keypair to each side's static identity.
2. **Pairing (`IKpsk2`):** the initiator encapsulates to the responder's ML-KEM public key, carried in the pairing string or QR code. The handshake PSK becomes `HKDF(pairing_psk ‖ mlkem_shared_secret)`. The session is then secure if *either* X25519 or ML-KEM holds.
3. **Sessions (`IK`) and uplink (`NK`):** move to `IKpsk2`/`NKpsk0`, with the PSK = a fresh ML-KEM encapsulation sent in a pre-message frame, so every session gets fresh post-quantum forward secrecy.
4. Advertise `theuth-link-2` alongside `-1`; refuse `-1` after one release once all paired devices have upgraded.
5. Device side: ML-KEM-768 in JS (e.g. `@noble/post-quantum`, audited) for browsers and WebViews; CryptoKit ML-KEM on iOS/macOS 26 native code paths.

Alternative: wait for PQNoise / an `hfs` pattern. Not recommended — snow's `hfs` is Kyber1024 (not ML-KEM), and the Noise spec (rev 34) has no hybrid modifier.

### Phase 2 — signatures with a format that can carry them (1–2 quarters)

- [ ] **Hybrid identity beside, not inside.** Keep the Ed25519 key as the iroh `EndpointId` (iroh requires it). Add `mesh/identity-mldsa` (ML-DSA-65) and bind it with a cross-signature published in the roster. The vault depends on the mesh identity, so the new key cannot live inside the vault.
- [ ] **`share-proto` `Signed` v2:** `{alg, body, sigs: Vec<(alg, Vec<u8>)>}` under new tags `…/delegation/2\0`. Verify **both** Ed25519 and ML-DSA-65 (hybrid AND). Accept v1 during the window.
- [ ] **A2A cards and rosters:** turn `JWS_ALG` into an accepted set. Add an ML-DSA-65 JWS signature (JOSE ML-DSA is IETF work, not yet an RFC — use the draft's `alg` name behind a version flag). Add `alg` to roster copies.
- [ ] **Updates:** dual-sign `latest.json` with minisign Ed25519 and SLH-DSA (minisign itself now defaults to SLH-DSA keys, `minisign2.pub`; 0.12 and earlier verifiers can't read them). Ship the new public key in a release signed by the old one. Accept either signature, then require the post-quantum one after a stated minimum version. **Check first:** whether `minisign-verify` 0.3 and `tauri-plugin-updater` can verify SLH-DSA. If not, verify that signature in `crates/update` ourselves with RustCrypto `slh-dsa`.

### Phase 3 — upstream-gated (track, don't build)

| Item | Waits on | Signal to watch |
|---|---|---|
| Post-quantum peer auth inside iroh's TLS | n0 ([iroh PQ handshakes](https://www.iroh.computer/blog/iroh-post-quantum-handshakes), [iroh, the NSA and PQC](https://www.iroh.computer/blog/iroh-the-nsa-and-pqc)) | ML-DSA endpoint identity in an iroh release |
| Browser/wasm mesh client post-quantum KEX | aws-lc-rs on wasm or ring ML-KEM ([iroh #4744](https://github.com/n0-computer/iroh/issues/4744)) | — |
| Post-quantum share certificates | Let's Encrypt Merkle Tree Certificates, GA targeted early Feb 2027 ([LE](https://letsencrypt.org/2026/06/03/pq-certs.html)) | instant-acme MTC/profile support |
| WhatsApp | Meta / wacore | any PQ announcement |
| HPKE with ML-KEM (if we ever seal to a public key) | X-Wing is available in hpke-rs today; `draft-ietf-hpke-pq` | RFC |

### Side quest — not post-quantum, but at rest

- [ ] Key `replica.sqlite` and `presage.db` with `PRAGMA key` derived from the vault DEK. `docs/design/67-replica-spike.md#L18` proved it works; the code never turned it on. Or remove the encrypted-SQLite claim from the docs.
- [ ] Add a version byte to new `nonce ‖ ct` blobs, so later cipher changes don't mean guessing.

## 8. Open questions

1. Does the built desktop artifact (not just `cargo tree` for the workspace) carry `prefer-post-quantum`? The Phase 0 test answers it.
2. Does `presage-store-sqlite` key the store internally? The call site passes no key.
3. Minimum-version policy for old clients, for both link-1 → link-2 and minisign → dual-sign.
4. Do the target WebViews have the performance headroom for JS ML-KEM? It is fast in practice; measure on the oldest supported iPad.
5. ML-DSA-65 vs SLH-DSA for identity: ML-DSA is small and fast; SLH-DSA has conservative hash-only assumptions but huge signatures. Recommendation: ML-DSA for identity and delegations, SLH-DSA for releases.

## 9. Evidence

- Code inventories (anchored, verbatim quotes): `~/.theuth/scratch/pq/at-rest.md`; the transport inventory is folded into §4 and §6 above.
- Ecosystem brief, 245 lines, primary sources and an UNCONFIRMED list: `~/.theuth/scratch/pq/ecosystem.md`.
- Feature resolution checked: `cargo tree --offline -e features -i rustls@0.23.46` shows `prefer-post-quantum` via `aws-smithy-http-client "rustls-aws-lc"`. iroh and iroh-relay enable only `tls-aws-lc-rs`.
- Key sources: [rustls defaults](https://rustls.dev/docs/rustls/manual/_05_defaults/index.html) · [NIST IR 8547](https://csrc.nist.gov/pubs/ir/8547/final) · [Signal PQXDH](https://signal.org/docs/specifications/pqxdh/) · [Signal SPQR](https://signal.org/blog/spqr/) · [OpenSSH PQ](https://www.openssh.org/pq.html) · [minisign](https://github.com/jedisct1/minisign) · [Apple quantum-secure crypto](https://support.apple.com/guide/security/quantum-secure-cryptography-apple-devices-secc7c82e533/web) · [X-Wing draft](https://www.ietf.org/archive/id/draft-connolly-cfrg-xwing-kem-07.txt)
