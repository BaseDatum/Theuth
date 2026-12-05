# 241 — theuth-link-2 lane contract (post-quantum hybrid Noise)

*Planner report by agy gemini-4-neon, 2026-12-05. Frozen contract for the link-2 builder lanes; section 4.1 is normative. Part of design 241 (post-quantum).*

# `theuth-link-2` Post-Quantum Hybrid Noise Plan

---

## 1. Findings — How `theuth-link-1` Works End-to-End Today

### 1.1 Cryptography & Protocol Constants
- **Suite & protocol name:** Every link handshake uses Noise suite `25519_AESGCM_SHA256` and subprotocol/prologue prefix `"theuth-link-1"` ([crates/link/src/identity.rs#L11-L14](crates/link/src/identity.rs#L11-L14), [crates/relay/src/relay.rs#L25-L27](crates/relay/src/relay.rs#L25-L27), [crates/desktop/ui/src/link/pairing.ts#L24](crates/desktop/ui/src/link/pairing.ts#L24)).
- **Prologue:** Always `"theuth-link-1" ‖ base64url_nopad(responder_x25519_pub)` (13 + 43 = 56 ASCII bytes) ([crates/link/src/identity.rs#L62-L68](crates/link/src/identity.rs#L62-L68), [crates/link/src/initiator.rs#L14-L20](crates/link/src/initiator.rs#L14-L20), [crates/relay/src/relay.rs#L482-L484](crates/relay/src/relay.rs#L482-L484), [crates/desktop/ui/src/link/noise.ts#L217-L218](crates/desktop/ui/src/link/noise.ts#L217-L218)).
- **Noise crate & JS engine:** Rust uses `snow = "0.10"` (`0.10.0` in [Cargo.lock#L23399-L23413](Cargo.lock#L23399-L23413)); devices (browser, desktop, iOS WKWebView, Android WebView) share one TypeScript WebCrypto-only Noise initiator in [crates/desktop/ui/src/link/noise.ts#L1-L218](crates/desktop/ui/src/link/noise.ts#L1-L218). There is **no** native Swift or Kotlin Noise implementation.

### 1.2 Roles, Patterns, and PSK Sources

| Flow | Pattern | Initiator | Responder | PSK Source | Wire Framing |
|---|---|---|---|---|---|
| **Relay uplink registration** (engine & mesh uplinks) | `Noise_NK_25519_AESGCM_SHA256` | **Relay** ([crates/relay/src/relay.rs#L485-L490](crates/relay/src/relay.rs#L485-L490)) | **Engine / Hub** ([crates/link/src/uplink.rs#L198-L212](crates/link/src/uplink.rs#L198-L212), [crates/link/src/mesh_uplink.rs#L217-L231](crates/link/src/mesh_uplink.rs#L217-L231)) | None | `OP_HELLO (0x00), conn=0` |
| **Pairing** (engine, mesh, cloud claim, `nodes`) | `Noise_IKpsk2_25519_AESGCM_SHA256` | **Device** ([crates/desktop/ui/src/link/pairing.ts#L155-L163](crates/desktop/ui/src/link/pairing.ts#L155-L163)) or **Parent harness** ([crates/link/src/initiator.rs#L43-L54](crates/link/src/initiator.rs#L43-L54)) | **Engine / Hub** ([crates/link/src/conn.rs#L187-L210](crates/link/src/conn.rs#L187-L210)) | Random 32B one-time secret (5 min TTL): in-memory `State.pairing` for engine/claim ([crates/link/src/pairing.rs#L21-L28](crates/link/src/pairing.rs#L21-L28), [crates/link/src/claim.rs#L348-L352](crates/link/src/claim.rs#L348-L352)), or replicated `link.sqlite` `pending` table sealed with the mesh vault key ([crates/link/src/devices.rs#L386-L421](crates/link/src/devices.rs#L386-L421)) | `OP_DATA (0x02)` (opaque through relay) |
| **Device / Node / Guest sessions** (modes 0 RPC, 1 ACP, 2 guest, 3 desktop VNC, 4 window) | `Noise_IK_25519_AESGCM_SHA256` | **Device** ([transport.ts#L239](crates/desktop/ui/src/link/transport.ts#L239), [desktop-channel.ts#L253](crates/desktop/ui/src/link/desktop-channel.ts#L253), [window-channel.ts#L273](crates/desktop/ui/src/link/window-channel.ts#L273)) or **Parent harness** ([crates/link/src/initiator.rs#L58-L67](crates/link/src/initiator.rs#L58-L67)) | **Engine / Hub** ([crates/link/src/conn.rs#L144-L183](crates/link/src/conn.rs#L144-L183)) | None | `OP_DATA (0x02)` (opaque through relay) |

### 1.3 Relay's Role (Crucial Architectural Property)
- **Terminates `NK` only, and discards transport keys:** In [crates/relay/src/relay.rs#L477-L548](crates/relay/src/relay.rs#L477-L548), the relay initiates `Noise_NK` against the 32-byte X25519 public key decoded from the URL `/h/<id>?role=harness` ([crates/relay/src/main.rs#L346-L392](crates/relay/src/main.rs#L346-L392)), exchanges a 1-byte capability mask (`CAP_PUSH` / `CAP_PUSH_GONE`), verifies `hs.is_handshake_finished()`, and drops `hs` without calling `into_transport_mode()`. Subsequent uplink frames (`OPEN`, `DATA`, `CLOSE`, `PUSH`, `PUSH_GONE`) travel over TLS/WSS.
- **`IK` and `IKpsk2` are strictly end-to-end device↔engine through the relay:** On device sockets (`/h/<id>` without `?role=harness`), the relay never runs Noise; it sends `PRESENCE`, allocates a `conn: u32`, sends `OPEN` (empty payload) to the uplink, and copies `OP_DATA` payload bytes verbatim up to `MAX_PAYLOAD = 65_535` ([crates/relay/src/relay.rs#L654-L705](crates/relay/src/relay.rs#L654-L705), [crates/relay/src/frame.rs#L29-L32](crates/relay/src/frame.rs#L29-L32)).
- **Subprotocol enforcement:** The relay requires `Sec-WebSocket-Protocol` to match `[relay::PROTOCOL]` (`"theuth-link-1"`) on both uplink and device upgrades ([crates/relay/src/main.rs#L369-L380](crates/relay/src/main.rs#L369-L380)), and does **not** forward the device's selected subprotocol to the engine.

### 1.4 Pairing String & Enrollment Flow
- **Format:** `https://<relay-host>[:port]/link#1.<b64url(x25519_pub ‖ secret)>.<b64url(name)>[.<b64url(pending_id)>]` (or bare `1.<…>` without URL). 3 parts = engine identity (`State.pairing`); 4 parts = mesh identity (`pending` row id in `link.sqlite`) ([crates/link/src/pairing.rs#L44-L132](crates/link/src/pairing.rs#L44-L132), [crates/desktop/ui/src/link/pairing.ts#L36-L74](crates/desktop/ui/src/link/pairing.ts#L36-L74)).
- **Responder trial-decrypt & mid-handshake `set_psk`:** `conn::respond()` ([crates/link/src/conn.rs#L133-L211](crates/link/src/conn.rs#L133-L211)) tries `IK` first (known static → `Session`; unknown static → `Guest` on modes `0 | 2`, or `CLOSE 3` if revoked on mesh). If `IK` fails AEAD decryption, it builds an `IKpsk2` responder with placeholder `[0u8; 32]`, calls `hs.read_message(msg1)` to decrypt `PairHello { name, platform, pending }`, selects the PSK using `hello.pending`, calls `hs.set_psk(2, &psk)` mid-handshake, and writes `msg2` (`PairAccept`). The device is only enrolled in `devices` after its **first transport record** decrypts under the PSK-derived keys ([crates/link/src/conn.rs#L578-L588](crates/link/src/conn.rs#L578-L588), [#L1827-L1900](crates/link/src/conn.rs#L1827-L1900)).
- **Two identities per engine:**
  1. **Engine identity:** `<data_dir>/link/identity` (32B raw X25519 scalar, mode 0600) — used by `uplink.rs`, `nodes` plugin, engine pairings, and phone-only cloud claims ([crates/link/src/identity.rs#L29-L50](crates/link/src/identity.rs#L29-L50), [crates/nodes/src/lib.rs#L696](crates/nodes/src/lib.rs#L696)).
  2. **Mesh identity:** Vault row `mesh/device_key` (base64url of 32B scalar, replicated & sealed under the mesh key, rotated by `Vault::rotate_device_key`) — served by whichever engine holds the hub lease via `mesh_uplink.rs` ([crates/secrets/src/vault.rs#L588-L688](crates/secrets/src/vault.rs#L588-L688), [crates/secrets/src/vault/rotation.rs#L872-L915](crates/secrets/src/vault/rotation.rs#L872-L915), [crates/link/src/follow.rs#L199-L251](crates/link/src/follow.rs#L199-L251)).
- **Device key storage:** IndexedDB DB `link`, object store `identity`, keys `'device'` (engine pairings + guest) and `<meshId>` (per-mesh unlinkable keys); stored as `{ pkcs8: ArrayBuffer, pub: Uint8Array }` (or legacy `CryptoKey`), paired engines stored in store `harnesses` under key `'state'` ([crates/desktop/ui/src/link/idb.ts#L4-L42](crates/desktop/ui/src/link/idb.ts#L4-L42), [crates/desktop/ui/src/link/keys.ts#L44-L87](crates/desktop/ui/src/link/keys.ts#L44-L87), [crates/desktop/ui/src/link/engines.ts#L12-L54](crates/desktop/ui/src/link/engines.ts#L12-L54)).

---

## 2. Key Code to Change

### 2.1 Rust

| File | Exact Symbols / Lines | Planned Change |
|---|---|---|
| [Cargo.toml#L232-L233](Cargo.toml#L232-L233), [#L447-L451](Cargo.toml#L447-L451) | `[workspace.dependencies]` | Promote `ml-kem = { version = "0.3.4", features = ["getrandom", "zeroize"] }` (already in [Cargo.lock#L14760-L14772](Cargo.lock#L14760-L14772)) to workspace deps. Reuse existing `hmac = "0.13"` + `sha2 = "0.11"` for RFC 5869 HKDF-SHA256 (or promote `hkdf = "0.13"`, already in [Cargo.lock#L10436-L10442](Cargo.lock#L10436-L10442)). |
| [crates/secrets/src/vault.rs#L588-L688](crates/secrets/src/vault.rs#L588-L688), [crates/secrets/src/vault/rotation.rs#L872-L915](crates/secrets/src/vault/rotation.rs#L872-L915), [crates/secrets/src/lib.rs#L1193-L1213](crates/secrets/src/lib.rs#L1193-L1213) | `MESH_DEVICE_KEY`, `mesh_device_key*`, `rotate_device_key` | Add sibling reserved vault row `MESH_DEVICE_MLKEM_KEY = "mesh/device_mlkem_key"` (64-byte FIPS 203 seed, base64url = 86 chars), `mesh_device_mlkem_key_if_set()`, `mesh_device_mlkem_key()` (`set_if_version(None)` CAS), runtime wrappers, and rotate it in `rotate_device_key()` alongside `mesh/device_key`. |
| [crates/link/Cargo.toml#L9-L48](crates/link/Cargo.toml#L9-L48) | `[dependencies]` | Add `ml-kem = { workspace = true }`. |
| [crates/link/src/identity.rs#L11-L107](crates/link/src/identity.rs#L11-L107) | `PROTOCOL`, `Identity`, `load_or_create`, `from_private`, `prologue` | Add `PROTOCOL_V2 = "theuth-link-2"`, ML-KEM-768 constants (`MLKEM768_PK_LEN = 1184`, `MLKEM768_CT_LEN = 1088`, `MLKEM768_SEED_LEN = 64`), `Identity.mlkem: Option<MlKemIdentity>` (holding `Zeroizing<[u8; 64]>` seed + `DecapsulationKey768` + `[u8; 1184]` pub), load/create sibling `<dir>/identity.mlkem` (0600), `from_private_and_mlkem()`, `prologue_v2()`, and `hkdf_sha256_32(salt, ikm, info)`. |
| [crates/link/src/pairing.rs#L19-L132](crates/link/src/pairing.rs#L19-L132) | `Pending::new`, `build`, `Parsed`, `parse` | Add `build_v2` (or optional `mlkem_pub: Option<&[u8; 1184]>` parameter on `build`), extend `Parsed` with `version: u8` and `mlkem_pub: Option<[u8; 1184]>`, parse both `#1.…` (3/4 parts) and `#2.…` (4/5 parts). |
| [crates/link/src/conn.rs#L48-L211](crates/link/src/conn.rs#L48-L211), [#L1827-L1900](crates/link/src/conn.rs#L1827-L1900) | `PairHello`, `SessionHello`, `Handshake`, `respond`, `commit_pairing`, `commit_mesh_pairing` | Extend `PairHello` with optional `mlkem_pub: Option<String>` (device's static ML-KEM pub, stored in `devices`); extend `SessionHello` with optional `mlkem_pub: Option<&'a str>` (opportunistic link-1→link-2 upgrade); update `respond()` to try `theuth-link-2` `IKpsk2` first (guarded by `identity.mlkem.is_some() && msg1.len() >= 1185`), dispatch `kind` byte `0x01` (session) vs `0x02` (pairing), decapsulate `ct`, derive `handshake_psk`, call `hs.set_psk(2, &handshake_psk)`, while preserving raw `pairing_psk` in `Handshake::Pair.psk` for `commit_pairing`/`claim::consumed`. |
| [crates/link/src/initiator.rs#L12-L76](crates/link/src/initiator.rs#L12-L76) | `prologue_for`, `pair`, `session`, `finish` | Add `prologue_v2_for(harness_pub, mlkem_pub)`, `pair_v2(...)`, `session_v2(...)` (encapsulating to responder's `mlkem_pub`, deriving `handshake_psk`, embedding `kind ‖ ct ‖ body` in msg 1 payload, setting `psk(2, &handshake_psk)`). |
| [crates/link/src/uplink.rs#L150-L219](crates/link/src/uplink.rs#L150-L219), [crates/link/src/mesh_uplink.rs#L174-L240](crates/link/src/mesh_uplink.rs#L174-L240) | `run_once` | Offer `Sec-WebSocket-Protocol: theuth-link-2, theuth-link-1` (when `identity.mlkem.is_some()`); inspect response `Sec-WebSocket-Protocol`; if `theuth-link-2`, send pre-HELLO `[0x02] ‖ mlkem_pub[1184]` and run `NKpsk2` responder; if `theuth-link-1`, run existing `NK`. |
| [crates/link/src/lib.rs#L82-L91](crates/link/src/lib.rs#L82-L91), [#L182-L214](crates/link/src/lib.rs#L182-L214), [#L314-L348](crates/link/src/lib.rs#L314-L348), [#L519-L566](crates/link/src/lib.rs#L519-L566), [crates/link/src/follow.rs#L103-L126](crates/link/src/follow.rs#L103-L126) | `qr`, `load_mesh_identity`, `existing_mesh_identity`, `Pair`, `DevicePairStart`, `SecretsEvent` handler | Load/mint `mesh/device_mlkem_key` alongside `mesh/device_key`; emit v2 pairing strings when ML-KEM key is present; use `EcLevel::L` in `qr()`; watch `mesh/device_mlkem_key` changes alongside `mesh/device_key` in `follow.rs`. |
| [crates/link/migrations/0004_device_mlkem.sql](crates/link/migrations) (new), [crates/link/src/devices.rs#L80-L100](crates/link/src/devices.rs#L80-L100), [crates/link/src/store.rs#L147-L257](crates/link/src/store.rs#L147-L257) | `Row`, `Store::devices`, `Op::PutDevice` | Add nullable `mlkem_pub TEXT` column to `devices` (satisfies `replica::attach` nullable-column rule from [0001_link.sql#L1-L3](crates/link/migrations/0001_link.sql#L1-L3)). |
| [crates/relay/Cargo.toml#L13-L43](crates/relay/Cargo.toml#L13-L43), [crates/relay/src/main.rs#L369-L392](crates/relay/src/main.rs#L369-L392), [crates/relay/src/relay.rs#L25-L28](crates/relay/src/relay.rs#L25-L28), [#L377-L387](crates/relay/src/relay.rs#L377-L387), [#L474-L548](crates/relay/src/relay.rs#L474-L548) | `socket`, `PROTOCOL`, `NOISE`, `uplink`, `hello` | Add `ml-kem` dep; accept `.protocols([PROTOCOL_V2, PROTOCOL])`; pass `v2: bool` to `relay::uplink`; add `hello_v2` (`Noise_NKpsk2_25519_AESGCM_SHA256`, reading pre-HELLO `[0x02] ‖ mlkem_pk[1184]`, encapsulating `ct` into msg 1 payload, resizing `buf` from `128` to `2048` bytes). |
| [crates/nodes/src/store.rs#L13-L41](crates/nodes/src/store.rs#L13-L41), [crates/nodes/src/conn.rs#L62-L137](crates/nodes/src/conn.rs#L62-L137), [crates/nodes/src/dialer.rs#L21-L64](crates/nodes/src/dialer.rs#L21-L64), [crates/nodes/src/lib.rs#L278-L330](crates/nodes/src/lib.rs#L278-L330), [#L431-L505](crates/nodes/src/lib.rs#L431-L505) | `Row`, `open`, `handshake`, `pair`, `NodeDialer`, `session`, `add`, `fresh_rpc` | Persist optional `mlkem_pub` (`base64url`, `#[serde(default)]`) in `nodes.yaml`; offer `theuth-link-2, theuth-link-1` in `conn::open`; use `initiator::pair_v2` / `session_v2` when `mlkem_pub` is known; learn `mlkem_pub` from `SessionHello` on link-1 reconnects. |

### 2.2 TypeScript (`crates/desktop/ui/`)

| File | Exact Symbols / Lines | Planned Change |
|---|---|---|
| [crates/desktop/ui/package.json#L14-L96](crates/desktop/ui/package.json#L14-L96) | `dependencies` | Add `@noble/post-quantum` (pure JS FIPS 203 `ml_kem768`, zero WASM). |
| [crates/desktop/ui/src/link/keys.ts#L4-L87](crates/desktop/ui/src/link/keys.ts#L4-L87) | `Identity`, `StoredIdentity`, `generateIdentity`, `getIdentity`, `load` | Extend `Identity` with `mlkemPub: Uint8Array<ArrayBuffer>` (1184B) and `mlkemSecret: Uint8Array<ArrayBuffer>` (2400B, derived from 64B `mlkemSeed`). Lazily generate & persist 64B `mlkemSeed` beside existing `pkcs8`/`pub` (or in sibling IDB key `mlkem:<key>` for legacy non-extractable `CryptoKey` rows) without altering existing X25519 keys. |
| [crates/desktop/ui/src/link/noise.ts#L36-L53](crates/desktop/ui/src/link/noise.ts#L36-L53), [#L171-L218](crates/desktop/ui/src/link/noise.ts#L171-L218) | `hkdf`, `handshakeIK`, `handshakeIKpsk2`, `prologue` | Export `hkdfSha256(salt, ikm, info)` (RFC 5869 32B via WebCrypto HMAC-SHA256), `prologueV2(engineId, mlkemPub)`, `handshakeV2Session(...)`, `handshakeV2Pair(...)` using `ml_kem768.encapsulate()` (with optional deterministic `kemSeed` test seam) and `Noise_IKpsk2_25519_AESGCM_SHA256`. |
| [crates/desktop/ui/src/link/pairing.ts#L10-L197](crates/desktop/ui/src/link/pairing.ts#L10-L197) | `PairingKey`, `SUBPROTOCOL`, `parsePairingKey`, `openSocket`, `pair` | Add `SUBPROTOCOL_V2 = 'theuth-link-2'`, `SUBPROTOCOLS = [SUBPROTOCOL_V2, SUBPROTOCOL]`; parse `#2.…` (4 or 5 parts) into `PairingKey.mlkemPub`; use `handshakeV2Pair` when `k.mlkemPub` is present (else link-1 `handshakeIKpsk2`); include `mlkem_pub: b64url(identity.mlkemPub)` in `PairHello`; persist `mlkemPub: b64url(k.mlkemPub)` on the stored `Engine` row. |
| [crates/desktop/ui/src/link/engines.ts#L12-L29](crates/desktop/ui/src/link/engines.ts#L12-L29) | `Engine` | Add optional `mlkemPub?: string` (1579-char base64url ML-KEM-768 encapsulation key; existing IDB rows without it stay valid and use link-1 until upgraded). |
| [crates/desktop/ui/src/link/transport.ts#L28](crates/desktop/ui/src/link/transport.ts#L28), [#L210-L241](crates/desktop/ui/src/link/transport.ts#L210-L241), [#L265-L284](crates/desktop/ui/src/link/transport.ts#L265-L284) | `SessionHello`, `#open`, `#frame` | Offer `SUBPROTOCOLS` in `new WS(url, SUBPROTOCOLS)`; run `handshakeV2Session` when `this.engine.mlkemPub` is present (else link-1 `handshakeIK`); if `hello.mlkem_pub` arrives on a link-1 `SessionHello` (valid 1184B), persist it on the `Engine` row so subsequent reconnects automatically use `theuth-link-2`. |
| [crates/desktop/ui/src/link/desktop-channel.ts#L194](crates/desktop/ui/src/link/desktop-channel.ts#L194), [#L250-L260](crates/desktop/ui/src/link/desktop-channel.ts#L250-L260) & [window-channel.ts#L214](crates/desktop/ui/src/link/window-channel.ts#L214), [#L270-L280](crates/desktop/ui/src/link/window-channel.ts#L270-L280) | `#open`, `#frame` | Offer `SUBPROTOCOLS` and use `handshakeV2Session` with `mode = 3` / `4` when `this.engine.mlkemPub` is set. |
| [crates/desktop/ui/src/components/link/PairScreen.tsx#L14-L20](crates/desktop/ui/src/components/link/PairScreen.tsx#L14-L20), [#L163](crates/desktop/ui/src/components/link/PairScreen.tsx#L163) | `takeHashKey`, placeholder | Match both `#1.` and `#2.` in `takeHashKey()`. |
| [crates/desktop/ui/src/components/settings/Link.tsx#L238](crates/desktop/ui/src/components/settings/Link.tsx#L238), [crates/desktop/ui/src/components/onboarding/LinkPhoneDialog.tsx#L123-L125](crates/desktop/ui/src/components/onboarding/LinkPhoneDialog.tsx#L123-L125) | `<QRCodeSVG>` | Increase rendered size (`280–300px`) and explicitly set `level="L"` so denser v2 QR codes scan reliably on mobile cameras. |

---

## 3. Proposed Design — `theuth-link-2`

### 3.1 Verification of `snow` 0.10 PSK Timing (Why `ct` Fits Directly Inside Msg 1 Payload)
Inspecting `snow` 0.10.0 directly (`snow-0.10.0/src/params/patterns.rs#L534-L545`, `handshakestate.rs#L246-L269,#L372-L403,#L457-L467`, `builder.rs#L254-L264`):
- `apply_psk_modifier(patterns, 2)` pushes `Token::Psk(2)` to the **end of message 2** (`patterns.2[1]`), **not** message 1:
  - `Noise_IKpsk2`: msg 1 = `e, es, s, ss` (`mix_key(e)` enabled because `is_psk()` is true) → `encrypt_and_mix_hash(payload1)`; msg 2 = `e, ee, se, psk2` → `encrypt_and_mix_hash(payload2)`.
  - `Noise_NKpsk2`: msg 1 = `e, es` (`mix_key(e)` enabled) → `encrypt_and_mix_hash(payload1)`; msg 2 = `e, ee, psk2` → `encrypt_and_mix_hash(payload2)`.
- `Builder::build_responder()` does **not** require PSK slot 2 to be populated up front, and `HandshakeState::set_psk(2, &key)` sets `self.psks[2] = Some(...)` cleanly mid-handshake (already exercised in [crates/link/src/conn.rs#L192-L200](crates/link/src/conn.rs#L192-L200)).
- **Consequence:** For all three patterns, the **1,088-byte ML-KEM-768 ciphertext `ct` travels inside Noise message 1's payload** — no pre-frame and no extra RTT for `IKpsk2` pairing or sessions. `ct` is classically encrypted on the wire under `es`/`ss` and **automatically bound into Noise's handshake hash `h`** by `encrypt_and_mix_hash` / `decrypt_and_mix_hash`. Message 2 and **all transport records** are encrypted under keys mixing `ee + se + psk2` (full hybrid classical + post-quantum confidentiality).

### 3.2 Exact HKDF-SHA256 & Prologue Construction
- **Prologue (all three v2 handshakes, 88 bytes):**
  ```
  prologue_v2 = b"theuth-link-2" (13B) ‖ base64url_nopad(responder_x25519_pub) (43B) ‖ SHA-256(responder_mlkem_pub) (32B)
  ```
  Including `"theuth-link-2"` prevents any cross-version transcript confusion with link-1; including `SHA-256(responder_mlkem_pub)` binds the exact ML-KEM-768 public key into `h` from msg 1 onwards.
- **RFC 5869 HKDF-SHA256 (`L = 32`):**
  ```
  PRK = HMAC-SHA256(key = b"theuth-link-2", msg = ikm)
  PSK = HMAC-SHA256(key = PRK, msg = info ‖ 0x01)   // 32 bytes
  ```
  | Pattern | `ikm` | `info` |
  |---|---|---|
  | Pairing (`IKpsk2`) | `pairing_psk (32B) ‖ mlkem_ss (32B)` (64B) | `b"pair"` |
  | Session (`IKpsk2`) | `mlkem_ss (32B)` | `b"session"` |
  | Uplink (`NKpsk2`) | `mlkem_ss (32B)` | `b"uplink"` |

### 3.3 Message Flows & Wire Layouts for All Three Patterns

#### A. Pairing (`Noise_IKpsk2_25519_AESGCM_SHA256`, 1 RTT)
1. **Pairing string v2:**
   - Engine pairing (4 parts): `https://<relay>/link#2.<b64url(x25519_pub ‖ pairing_psk)>.<b64url(name)>.<b64url(mlkem_pub)>`
   - Mesh pairing (5 parts): `https://<relay>/link#2.<b64url(x25519_pub ‖ pairing_psk)>.<b64url(name)>.<b64url(pending_id)>.<b64url(mlkem_pub)>`
   - Parser requires `parts[0] == "2"`, `keys.len() == 64`, `mlkem_pub.len() == 1184` (validated via `EncapsulationKey768::new` / FIPS 203 check), and for 5 parts non-empty `pending_id`.
2. **Initiator (device / `nodes`):**
   - Encapsulates `(ct, mlkem_ss) = ML-KEM-768.Encaps(responder_mlkem_pub)`.
   - Derives `handshake_psk = HKDF-SHA256("theuth-link-2", pairing_psk ‖ mlkem_ss, "pair")`.
   - Builds `Noise_IKpsk2_25519_AESGCM_SHA256` initiator with `prologue_v2` and `psk(2, handshake_psk)`.
   - Sends `OP_DATA` carrying msg 1 with payload:
     ```
     payload1 = 0x02 (1B kind = Pair) ‖ ct (1088B) ‖ utf8(JSON(PairHello))
     ```
     where `PairHello` adds optional `mlkem_pub?: b64url(device_mlkem_pub)`.
3. **Responder (`crates/link/src/conn.rs`):**
   - `respond()` sees `identity.mlkem.is_some() && msg1.len() >= 1185`; attempts `Noise_IKpsk2` responder with `prologue_v2`.
   - `hs.read_message(msg1)` decrypts `payload1`; reads `kind == 0x02`, `ct = payload1[1..1089]`, `hello: PairHello` from `payload1[1089..]`.
   - Decapsulates `mlkem_ss = dk.decapsulate(&ct)` (infallible, implicit rejection).
   - Looks up raw `pairing_psk = psk(hello.pending.as_deref())?`.
   - Derives `handshake_psk = HKDF-SHA256("theuth-link-2", pairing_psk ‖ mlkem_ss, "pair")`.
   - Calls `hs.set_psk(2, &handshake_psk)`, writes msg 2 (`PairAccept { name }`), returns `Handshake::Pair { ..., psk: pairing_psk, ... }` (**storing raw `pairing_psk`**, so `commit_pairing` and `claim::consumed` still match `Pending.secret`).
4. **Enrollment:** Unchanged — first transport record (`info`) decrypts under the hybrid keys, proving the device held both `pairing_psk` and `mlkem_ss`.

#### B. Sessions (`Noise_IKpsk2_25519_AESGCM_SHA256`, 1 RTT, modes `0 | 1 | 3 | 4`)
1. **Initiator (device / `nodes`):** When `Engine.mlkemPub` / `Row.mlkem_pub` is known:
   - Fresh encapsulation per connection: `(ct, mlkem_ss) = ML-KEM-768.Encaps(responder_mlkem_pub)`.
   - Derives `handshake_psk = HKDF-SHA256("theuth-link-2", mlkem_ss, "session")`.
   - Builds `Noise_IKpsk2_25519_AESGCM_SHA256` initiator with `prologue_v2` and `psk(2, handshake_psk)`.
   - Sends `OP_DATA` carrying msg 1 (`1185` (mode 0) or `1186` bytes total) with payload:
     ```
     payload1 = 0x01 (1B kind = Session) ‖ ct (1088B) ‖ ([] for mode 0, else [mode: u8])
     ```
2. **Responder (`crates/link/src/conn.rs`):**
   - Same single `Noise_IKpsk2` trial decrypt! Sees `kind == 0x01`, extracts `ct = payload1[1..1089]` and `mode` from `payload1[1089..]` (`[] => 0`, `[m] => m`, longer => reject).
   - Checks `known(&key)` (and `matches!(mode, 0 | 2)` if unknown guest; revoked on mesh → `CLOSE 3`).
   - Decapsulates `mlkem_ss = dk.decapsulate(&ct)`, derives `handshake_psk = HKDF-SHA256("theuth-link-2", mlkem_ss, "session")`, calls `hs.set_psk(2, &handshake_psk)`, writes msg 2 (`SessionHello { name, version, mlkem_pub: None }`).
   - **Per-session PQ secrecy:** Every reconnect generates a fresh ML-KEM encapsulation + fresh X25519 ephemeral `e`.

#### C. Engine/Hub → Relay Uplink (`Noise_NKpsk2_25519_AESGCM_SHA256`, 1.5 RTT)
Because the relay is stateless and only learns `x25519_pub` from `/h/<id>?role=harness` ([crates/relay/src/main.rs#L346-L356](crates/relay/src/main.rs#L346-L356)), it must receive the harness's 1,184-byte `mlkem_pub` before initiating `NKpsk2`. A WebSocket binary pre-HELLO frame avoids URL/header proxy limits and preserves URI-hash routing on `/h/<id>` ([deploy/relay/README.md#L17](deploy/relay/README.md#L17)):
1. **Upgrade:** Engine offers `Sec-WebSocket-Protocol: theuth-link-2, theuth-link-1`. Relay accepts `[PROTOCOL_V2, PROTOCOL]`.
   - If selected protocol is `"theuth-link-1"` (unupgraded relay or unupgraded engine): run existing link-1 `Noise_NK` unchanged.
   - If selected protocol is `"theuth-link-2"`:
2. **Engine → Relay (pre-HELLO):** `OP_HELLO (0x00), conn = 0, payload = [0x02] ‖ mlkem_pub (1184B)` (1,185B payload; 10s `HELLO_TIMEOUT` on relay).
3. **Relay → Engine (`NKpsk2` msg 1):** Relay validates `EncapsulationKey768::new(&mlkem_pub)`, encapsulates `(ct, mlkem_ss)`, derives `psk = HKDF-SHA256("theuth-link-2", mlkem_ss, "uplink")`, builds `Noise_NKpsk2_25519_AESGCM_SHA256` initiator with `remote_public_key(&id)`, `prologue_v2`, `psk(2, &psk)`, writes msg 1 with payload `ct (1088B) ‖ [relay_caps: u8]` (1,137B Noise message), sends `OP_HELLO (0x00), conn = 0`.
4. **Engine → Relay (`NKpsk2` msg 2):** Engine reads msg 1 with `Noise_NKpsk2` responder, extracts `ct` and `relay_caps`, decapsulates `mlkem_ss`, derives `psk`, calls `hs.set_psk(2, &psk)`, writes msg 2 with payload `[CAP_PUSH_GONE]`, sends `OP_HELLO (0x00), conn = 0`.
5. **Relay verifies** msg 2 (buffer ≥ `2048` bytes, replacing `[0u8; 128]` at [crates/relay/src/relay.rs#L498](crates/relay/src/relay.rs#L498)), reads `engine_caps`, and registers the uplink.

### 3.4 Version Negotiation & Backwards Compatibility Matrix
- **Three independent negotiation points:**
  1. **WebSocket `Sec-WebSocket-Protocol`:** Upgraded clients/engines offer `theuth-link-2, theuth-link-1`. `axum 0.8.9`'s `WebSocketUpgrade::protocols` splits comma-separated lists and picks the first server-supported match — so upgraded relay selects `theuth-link-2`, while an unupgraded deployed relay selects `theuth-link-1` and succeeds.
  2. **Pairing string version tag (`#1.` vs `#2.`):** Upgraded engines emit `#2.…`; upgraded devices accept both `#2.…` (PQ hybrid pairing) and `#1.…` (classical pairing with unupgraded engines).
  3. **Responder `conn::respond()` framing & opportunistic upgrade:** Because the relay forwards `OP_DATA` opaquely, **upgraded devices and engines run `theuth-link-2` end-to-end even through an unupgraded `theuth-link-1` relay**. `conn::respond()` tries `link-2 IKpsk2` first iff `identity.mlkem.is_some() && msg1.len() >= 1185` (zero DH overhead for link-1 `IK` 96–97B sessions/guests and short link-1 pairings), then falls back to link-1 `IK` → link-1 `IKpsk2`.
  4. **Existing paired devices (no re-pair required):** On a link-1 `IK` session, an upgraded engine includes `mlkem_pub: Some(b64(mlkem_pub))` in `SessionHello` (authenticated by existing X25519 `IK`). Upgraded devices/nodes validate and save `mlkemPub` on the `Engine`/`Row` record; every subsequent reconnect automatically uses `theuth-link-2`.
  5. **Document guests (`/d#1.…` / `/d#2.…`):** Share URLs carry only 32B engine/mesh ids and stay on link-1 `IK` (mode 2) seamlessly.

### 3.5 Persistence & Key Migration (Zero Breaking Changes)
- **Engine static key (`crates/link/src/identity.rs`):** Keep `<data_dir>/link/identity` as 32 bytes untouched. Store the independent 64-byte FIPS 203 ML-KEM-768 seed in a sibling owner-only file `<data_dir>/link/identity.mlkem` (mode `0600` via `platform::files::create_private`). On existing installs, `Identity::load_or_create()` loads existing `identity` (preserving `harness_id`) and lazily generates `identity.mlkem`.
- **Mesh static key (`crates/secrets`):** Store an **independent** 64-byte FIPS 203 seed in a new reserved vault row `mesh/device_mlkem_key` (base64url, 86 chars). **Do NOT derive `mesh/device_mlkem_key` from `mesh/device_key`:** `mesh/device_key` is the X25519 scalar, which a quantum attacker running Shor's algorithm on `X25519_pub` would recover up to 5 clamping bits (32 guesses), completely breaking any key derived from it. `mesh/device_mlkem_key` uses the same `MESH_PREFIX` (`"mesh/"` — already reserved/non-expandable in [crates/secrets/src/vault.rs#L280-L320](crates/secrets/src/vault.rs#L280-L320)), `set_if_version(None)` race-safe minting, and rotates atomically with `mesh/device_key` in `Vault::rotate_device_key()`.
- **Paired device registry (`crates/link/migrations/0004_device_mlkem.sql`):** `ALTER TABLE devices ADD COLUMN mlkem_pub TEXT;` (nullable, replica-compatible) to store optional `PairHello.mlkem_pub`.
- **Nodes registry (`crates/nodes/src/store.rs`):** Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub mlkem_pub: Option<String>` to `Row` in `nodes.yaml`.
- **Device IndexedDB (`crates/desktop/ui/src/link/keys.ts` & `engines.ts`):**
  - Extend `StoredIdentity` with `mlkemSeed?: Uint8Array<ArrayBuffer>` (64B from `crypto.getRandomValues`) and `mlkemPub?: Uint8Array<ArrayBuffer>` (1184B). On load of an existing `{ pkcs8, pub }` row lacking `mlkemSeed`, generate & persist it in place (preserving X25519 key). For legacy non-extractable `CryptoKey` rows ([keys.ts#L79](crates/desktop/ui/src/link/keys.ts#L79)), store `{ mlkemSeed, mlkemPub }` under sibling IDB key `mlkem:<key>` in the `identity` store so legacy iOS/browser pairings are never lost.
  - Extend `Engine` (`harnesses`/`state`) with optional `mlkemPub?: string`.

---

## 4. File-Disjoint Builder Lanes & Shared Contract

### 4.1 Shared Contract (Freeze Before Parallel Builds)

All three lanes must agree byte-for-byte on these constants and layouts:

```text
Subprotocols:
  PROTOCOL_V1 = "theuth-link-1"
  PROTOCOL_V2 = "theuth-link-2"
  Client offer order: ["theuth-link-2", "theuth-link-1"]

ML-KEM-768 (FIPS 203):
  SEED_LEN = 64  (d ‖ z)
  PK_LEN   = 1184
  CT_LEN   = 1088
  SS_LEN   = 32

Noise patterns:
  Pairing v2: "Noise_IKpsk2_25519_AESGCM_SHA256"
  Session v2: "Noise_IKpsk2_25519_AESGCM_SHA256"
  Uplink  v2: "Noise_NKpsk2_25519_AESGCM_SHA256"

Prologue v2 (88 bytes):
  b"theuth-link-2" (13B) ‖ ASCII(base64url_nopad(resp_x25519_pub)) (43B) ‖ SHA-256(resp_mlkem_pub) (32B)

HKDF-SHA256 (RFC 5869, 32-byte output):
  salt = b"theuth-link-2"
  Pairing: ikm = pairing_psk(32B) ‖ mlkem_ss(32B), info = b"pair"
  Session: ikm = mlkem_ss(32B),                    info = b"session"
  Uplink:  ikm = mlkem_ss(32B),                    info = b"uplink"

IKpsk2 v2 msg 1 payload:
  Session: 0x01 ‖ ct[1088] ‖ ([] if mode == 0 else [mode: u8])
  Pairing: 0x02 ‖ ct[1088] ‖ UTF8(JSON(PairHello))
  Min msg1 wire length (v2): 32(e) + 48(enc s) + 16(tag) + 1(kind) + 1088(ct) = 1185 bytes

NKpsk2 v2 uplink HELLO (conn = 0):
  Engine -> Relay pre-HELLO:  0x02 ‖ resp_mlkem_pub[1184]        (1185B)
  Relay  -> Engine msg1:      NKpsk2 msg1, payload = ct[1088] ‖ [relay_caps: u8]
  Engine -> Relay  msg2:      NKpsk2 msg2, payload = [CAP_PUSH_GONE: u8]

Pairing string v2:
  Engine (4 parts): https://<host>/link#2.<b64url(x25519_pub‖secret)>.<b64url(name)>.<b64url(mlkem_pub)>
  Mesh   (5 parts): https://<host>/link#2.<b64url(x25519_pub‖secret)>.<b64url(name)>.<b64url(pending_id)>.<b64url(mlkem_pub)>

JSON extensions (all optional, serde skip_serializing_if = Option::is_none):
  PairHello:    { name, platform, pending?, mlkem_pub? }
  SessionHello: { name, version, mlkem_pub? }
```

### 4.2 Disjoint Lanes

| Lane | Scope | Owned Files (Strictly Disjoint) |
|---|---|---|
| **Lane 1: Rust Core (`secrets` + `link` + `relay` + `nodes`)** | ML-KEM-768 keys, vault persistence, v2 `IKpsk2`/`NKpsk2` handshakes, subprotocol negotiation, `nodes` initiator & YAML store | `Cargo.toml`, `Cargo.lock`, `crates/secrets/src/lib.rs`, `crates/secrets/src/vault.rs`, `crates/secrets/src/vault/rotation.rs`, `crates/link/Cargo.toml`, `crates/link/migrations/0004_device_mlkem.sql`, `crates/link/src/{identity,pairing,conn,initiator,uplink,mesh_uplink,devices,store,follow,lib}.rs`, `crates/relay/Cargo.toml`, `crates/relay/src/{main,relay}.rs`, `crates/nodes/src/{conn,dialer,store,lib}.rs` |
| **Lane 2: TypeScript Device / UI** | `@noble/post-quantum` ML-KEM-768 keys & IndexedDB migration, v2 Noise initiator, pairing parser, session/desktop/window channels, QR sizing & `#2.` hash handling | `crates/desktop/ui/package.json`, `crates/desktop/ui/bun.lock`, `crates/desktop/ui/src/link/{keys,noise,pairing,engines,transport,desktop-channel,window-channel}.ts`, `crates/desktop/ui/src/link/{noise,pairing,desktop-channel,window-channel,transport-status}.test.ts`, `crates/desktop/ui/src/components/link/PairScreen.tsx`, `crates/desktop/ui/src/components/settings/Link.tsx`, `crates/desktop/ui/src/components/onboarding/LinkPhoneDialog.tsx` |
| **Lane 3: Cross-Language Interop & Integration Tests** | Shared deterministic Rust↔TS test vectors (JSON fixture) + full relay v1/v2 downgrade & e2e integration tests | `crates/link/tests/fixtures/link2_vectors.json`, `crates/link/tests/link2_vectors.rs`, `crates/desktop/ui/src/link/link2-interop.test.ts`, `crates/relay/tests/link2_uplink.rs` |

*(If desired, Lane 1 can be split into 1A `secrets`+`link`+`nodes` and 1B `relay` cleanly because `relay` does not depend on `link`.)*

---

## 5. Risks & Mitigations

1. **Deployed relay compatibility:**
   - *Risk:* Production `relay.theuth.io` currently rejects upgrades unless `Sec-WebSocket-Protocol` matches `"theuth-link-1"` ([crates/relay/src/main.rs#L370-L380](crates/relay/src/main.rs#L370-L380)).
   - *Mitigation:* Always send `theuth-link-2, theuth-link-1` together; unupgraded relays select `theuth-link-1`, engine falls back to link-1 `NK`, while **device↔engine `IKpsk2` still runs `theuth-link-2` end-to-end** through the unupgraded relay because `OP_DATA` is opaque (limit 65,535B).
   - *Risk (phone-only cloud claims):* [crates/relay/src/claim.rs#L43-L50](crates/relay/src/claim.rs#L43-L50) deserializes `{ engine, name, mac }` and strips unknown JSON fields on unupgraded relays.
   - *Mitigation:* Keep `/claim/<id>` on link-1 pairing; upgraded phones auto-upgrade to link-2 on their very first `SessionHello`. Do not fold `mlkem` into `Claim::mac` until relays are upgraded.
   - *Risk (`NKpsk2` relay buffer & stateless auth limit):* [crates/relay/src/relay.rs#L498](crates/relay/src/relay.rs#L498) has a fixed `[0u8; 128]` scratch buffer (will fail `snow::Error::Input` on 1,137B `NKpsk2` msg 1 unless raised to ≥ 2048B). Also note a fundamental cryptographic limit: because `/h/<id>` only encodes `x25519_pub` and the relay is stateless, `NKpsk2` gives **passive PQ confidentiality** on the uplink handshake, but cannot stop an *active* quantum attacker from presenting their own `mlkem_pk` to squat `/h/<id>` unless a future v3 URL id commits to `H(x25519_pub ‖ mlkem_pub)`. (Such a squatter still cannot impersonate the harness to any paired device because devices pin the harness's true `mlkem_pub`.)

2. **QR code density & terminal width:**
   - *Risk:* A 1,184B ML-KEM-768 public key encodes to 1,579 base64url chars, making v2 pairing strings **~1,750–1,800 chars** (QR Version 32–36, ~145–161 modules/side). At `size={220}` ([Link.tsx#L238](crates/desktop/ui/src/components/settings/Link.tsx#L238), [LinkPhoneDialog.tsx#L124](crates/desktop/ui/src/components/onboarding/LinkPhoneDialog.tsx#L124)), modules shrink to ~1.4 px, and `link::qr()` ([crates/link/src/lib.rs#L84](crates/link/src/lib.rs#L84), default `EcLevel::M`) renders ~155×78 terminal cells (overflowing 80-col terminals).
   - *Mitigation:* Use `level="L"` + `size={280..320}` in the UI, `QrCode::with_error_correction_level(text, EcLevel::L)` in Rust, keep Copy/Paste key prominent (note [LinkPhoneDialog.tsx#L152](crates/desktop/ui/src/components/onboarding/LinkPhoneDialog.tsx#L152) already notes iOS currently pairs by paste), and consider a future hash-pinned pairing option (carrying `SHA-256(mlkem_pub)` in the QR and fetching `mlkem_pub` before encapsulating) if field QR scanning proves too dense.

3. **iOS & Android apps:**
   - *iOS:* Tauri v2 (`minimumSystemVersion: "17.4"`, [crates/desktop/tauri.ios.conf.json#L10](crates/desktop/tauri.ios.conf.json#L10)) runs the shared TS bundle in WKWebView + embedded Rust engine ([crates/desktop/src/ios_engine.rs](crates/desktop/src/ios_engine.rs)). `ml-kem` 0.3.4 is pure Rust (`#![no_std]` + `alloc`), so `aarch64-apple-ios` builds cleanly with no C/native deps. Preserve the raw-bytes IndexedDB strategy in [keys.ts#L52-L87](crates/desktop/ui/src/link/keys.ts#L52-L87) (storing `mlkemSeed` as `Uint8Array`, not `CryptoKey`) so keys survive WKWebView relaunches.
   - *Android:* Old Android System WebViews already gate on `checkWebCryptoX25519()` ([PairScreen.tsx#L23-L32](crates/desktop/ui/src/components/link/PairScreen.tsx#L23-L32)); pure-JS `@noble/post-quantum` requires only `Uint8Array` + `crypto.getRandomValues` and adds no extra platform requirement.

4. **Browsers & CSP:**
   - *Risk:* [crates/relay/src/web.rs#L17](crates/relay/src/web.rs#L17) enforces strict CSP without `'wasm-unsafe-eval'`.
   - *Mitigation:* `@noble/post-quantum` is pure TypeScript/JS (no WASM), so it works unmodified under existing CSP. Use the existing WebCrypto HMAC-based HKDF pattern from [noise.ts#L36-L53](crates/desktop/ui/src/link/noise.ts#L36-L53) to avoid Safari/WebKit's `importKey('raw', …, 'HKDF')` edge cases.

5. **`snow` 0.10 API & security nuances:**
   - `psk2` mixes at msg 2, so msg 1's payload (`kind`, `ct`, `mode` or `PairHello`) has classical X25519 confidentiality only; no secret material is placed in msg 1's payload.
   - Do **not** use `snow`'s experimental `hfs` Cargo feature — it implements draft Kyber/HFS tokens rather than FIPS 203 ML-KEM-768 and does not interoperate with WebCrypto.
   - Mixed-version mesh failover: if Engine A (upgraded) mints `mesh/device_mlkem_key` and pairs a device on v2, and the hub lease later moves to Engine B (unupgraded, v1-only), Engine B will reject v2 `IKpsk2` msg 1 with `CLOSE 3`. Document that all engines in a mesh should upgrade before relying on v2 failover, or allow devices to fall back only when explicitly re-paired (never silent downgrade on a v2-pinned key, which would enable active downgrade attacks!).

---

## 6. Checks & Interop Test Plan

### 6.1 Gate Commands per Lane

- **Lane 1 (Rust Core: `secrets`, `link`, `relay`, `nodes`):**
  ```bash
  cargo test -p secrets --lib -- mesh_device_mlkem rotate_device_key
  cargo test -p link
  cargo test -p relay
  cargo test -p nodes
  cargo clippy -p secrets -p link -p relay -p nodes --all-targets -- -D warnings
  cargo deny check licenses
  ```
- **Lane 2 (TypeScript Device / UI):**
  ```bash
  cd crates/desktop/ui && bun run check
  cd crates/desktop/ui && bun run test src/link/noise.test.ts src/link/pairing.test.ts src/link/desktop-channel.test.ts src/link/window-channel.test.ts src/link/transport-status.test.ts src/link/engines.test.ts src/link/frames.test.ts src/link/guest.test.ts src/link/nodes.test.ts
  cd crates/desktop/ui && bun run build
  ```
- **Lane 3 (Interop & Relay Integration):**
  ```bash
  cargo test -p link --test link2_vectors
  cargo test -p relay --test link2_uplink
  cd crates/desktop/ui && bun run test src/link/link2-interop.test.ts
  ```

### 6.2 Rust ↔ TypeScript Interop Test Plan
1. **Deterministic shared fixture (`crates/link/tests/fixtures/link2_vectors.json`):**
   Fix all randomness inputs so both Rust (`ml-kem` 0.3.4 + `snow` 0.10.0) and TypeScript (`@noble/post-quantum` `ml_kem768` + WebCrypto `noise.ts`) must produce **byte-identical** outputs:
   - `resp_x25519_priv` (32B), `resp_mlkem_seed` (64B) → verify `resp_mlkem_pub` (1,184B) matches in both `DecapsulationKey768::from_seed` and `ml_kem768.keygen(seed)`.
   - `init_x25519_priv` (32B), `init_x25519_eph` (32B), `resp_x25519_eph` (32B) (using `snow::Builder::fixed_ephemeral_key_for_testing_only` on Rust and `HandshakeInput.ephemeral` on TS).
   - `kem_encap_rand` (`m`, 32B) → verify `ct` (1,088B) and `mlkem_ss` (32B) match between Rust `EncapsulationKey768::encapsulate_deterministic(&m)` (`encapsulation_key.rs#L45`) and TS `ml_kem768.encapsulate(pk, m)`.
   - `pairing_psk` (32B), `pending_id`, `name`, `platform`.
2. **Five golden vectors verified on both sides:**
   - **V1 — Pairing (`IKpsk2` v2):** Exact `pairing_string` (4-part engine and 5-part mesh), `prologue_v2`, `handshake_psk`, `msg1`, `msg2`, `handshake_hash`, plus two bidirectional transport ciphertexts.
   - **V2 — Session mode 0 & mode 3 (`IKpsk2` v2):** Exact `prologue_v2`, `handshake_psk`, `msg1` (1,184B and 1,185B), `msg2`, `handshake_hash`, and bidirectional transport ciphertexts.
   - **V3 — Tamper / negative cases:** Flip 1 bit in `ct` → implicit rejection yields wrong `mlkem_ss` → wrong `psk2` → initiator rejects `msg2` AEAD tag (and responder never enrolls); wrong `pairing_psk` → initiator rejects `msg2`; cross-version replay (link-2 `msg1` fed to link-1-only responder or link-1 `msg1` with modified prologue) → refused.
   - **V4 — Link-1 regression + opportunistic upgrade:** Link-1 `IK` session returns `SessionHello { mlkem_pub: Some(...) }`; TS `LinkTransport` persists `mlkemPub` and reconnects using v2 `IKpsk2`.
   - **V5 — Relay `NKpsk2` & fallback (`crates/relay/tests/link2_uplink.rs`):** Upgraded engine ↔ upgraded relay negotiates `theuth-link-2` (`NKpsk2`); upgraded engine ↔ v1-only mock relay falls back to `theuth-link-1` (`NK`) while upgraded device ↔ upgraded engine still completes `theuth-link-2` `IKpsk2` end-to-end through that v1-only relay.

---

## 7. Review fixes (2026-12-05)

1. **Atomic device-key rotation (`crates/secrets/src/vault/rotation.rs`):** `rotate_device_key()` verifies both `mesh/device_key` and `mesh/device_mlkem_key` versions and writes both rows in a single `BEGIN IMMEDIATE` transaction, refreshing the in-memory cache and emitting one change notification after commit. `finish_device_reset()` clears `device_reset_pending` in the same transaction so retries and post-commit restarts never rotate `mesh/device_key` twice.
2. **MeshUplink restart race (`crates/link/src/state.rs`, `crates/link/src/mesh_uplink.rs`):** Added monotonic `State::mesh_uplink_gen` carried by each `MeshUplink`; `set_connected()` and frame handlers are no-ops unless the caller's generation still owns `State::mesh_uplink_gen`, preventing a stopping uplink's teardown from clobbering a replacement uplink's state or draining its conns.
3. **`cache_mesh_identity` regression (`crates/link/src/lib.rs`):** Preserves the existing cached `Identity` when `existing.private == id.private && existing.mlkem.is_some() && id.mlkem.is_none()`.
4. **Responder-side anti-downgrade (`crates/link/migrations/0005_device_v2_confirmed.sql`, `crates/link/src/{devices,store,follow,conn}.rs`):** Added nullable `v2_confirmed_ms INTEGER` on `devices` (replica-compatible), stamped when a device commits a v2 pairing (`0x02`) or completes its first v2 session (`0x01`). `conn::respond()` refuses link-1 `IK` (`CLOSE 3`) whenever `identity.mlkem.is_some()` and `v2_confirmed_ms` is set, while unconfirmed devices with `mlkem_pub` still receive link-1 + `SessionHello.mlkem_pub`. Unified `mlkem_pub` and `v2_confirmed_ms` onto `devices::Row`, removing unused `Devices::mlkem_pub` / `Store::device_mlkem_pub` accessors.
5. **Atomic `identity.mlkem` creation & corrupt recovery (`crates/link/src/identity.rs`):** Writes the 64-byte seed to a sibling `0600` temp file, fsyncs, and publishes via `hard_link(tmp, path)` + `remove_file(tmp)` (preserving `AlreadyExists` race semantics without exposing a 0-byte file). Existing 0-byte or wrong-length `identity.mlkem` files are logged with a warning and atomically regenerated via temp + fsync + rename.
6. **Cloud phone-only claim master password upgrade (`crates/desktop/ui/src/components/cloud/phoneLink.ts`):** When `linkNode()` connects without `mlkemPub` and the first `LinkTransport` connect learns `mlkem_pub` from `SessionHello`, it closes and reconnects once over `theuth-link-2` before calling `vaultApi(c).addPassword(null, password)` (unupgraded nodes stay on link-1).
