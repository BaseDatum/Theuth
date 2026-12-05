# 241 — theuth-link-3 lane contract (post-quantum hybrid authentication: X25519 + ML-DSA-65 over link-2)

*Planner report by agy gemini-4-neon, 2026-12-05. Frozen contract for the link-3 builder lanes; §3 (normative contract block) is binding. Part of design 241.*


---

## 1. Findings

### 1.1 Current `theuth-link-2` Message Flow & Cryptographic Posture
- **Protocol & suite:** `theuth-link-2` runs `Noise_IKpsk2_25519_AESGCM_SHA256` for device↔engine pairings and sessions, and `Noise_NKpsk2_25519_AESGCM_SHA256` for engine↔relay uplinks ([crates/link/src/identity.rs#L17-L42](crates/link/src/identity.rs#L17-L42), [crates/relay/src/relay.rs#L25-L38](crates/relay/src/relay.rs#L25-L38)).
- **Prologue v2 (88 B):** `b"theuth-link-2" (13B) ‖ ASCII(b64url(resp_x25519_pub)) (43B) ‖ SHA-256(resp_mlkem_pub) (32B)` ([crates/link/src/identity.rs#L211-L222](crates/link/src/identity.rs#L211-L222), [crates/desktop/ui/src/link/noise.ts#L249-L267](crates/desktop/ui/src/link/noise.ts#L249-L267)).
- **Current 1-RTT `IKpsk2` flow (both Pairing and Session):**
  1. **Initiator → Responder (`OP_DATA` msg1):** Encapsulates `(ct[1088], mlkem_ss[32])` to responder's `mlkem_pub`, derives `psk2 = HKDF-SHA256("theuth-link-2", ikm, "pair"|"session")`, embeds `kind (0x01 session | 0x02 pair) ‖ ct[1088] ‖ body` in `IKpsk2` msg1 payload ([crates/link/src/initiator.rs#L65-L124](crates/link/src/initiator.rs#L65-L124), [crates/desktop/ui/src/link/noise.ts#L316-L343](crates/desktop/ui/src/link/noise.ts#L316-L343)).
  2. **Responder trial-decrypt (`conn::respond()`):** While holding `State` mutex ([crates/link/src/conn.rs#L519-L574](crates/link/src/conn.rs#L519-L574)), tries link-2 `IKpsk2` first iff `identity.mlkem.is_some() && msg1.len() >= 1185` ([crates/link/src/conn.rs#L165-L246](crates/link/src/conn.rs#L165-L246)), then link-1 `IK` (refusing `v2_confirmed` devices when `identity.mlkem.is_some()`, [crates/link/src/conn.rs#L270-L276](crates/link/src/conn.rs#L270-L276)), then link-1 `IKpsk2` ([crates/link/src/conn.rs#L305-L331](crates/link/src/conn.rs#L305-L331)).
  3. **Responder → Initiator (`OP_DATA` msg2):** Sets `hs.set_psk(2, &handshake_psk)`, writes `msg2` carrying `SessionHello { name, version, mlkem_pub? }` or `PairAccept { name }` ([crates/link/src/conn.rs#L198-L241](crates/link/src/conn.rs#L198-L241)).
  4. **Transport (`OP_DATA`, `flags ‖ chunk`, FIN = `0x01`):** Modes 0 (`run_api`), 1 (`run_acp`), 3 (`run_desktop`), 4 (`run_window`) start immediately after sending `msg2` ([crates/link/src/conn.rs#L633-L660](crates/link/src/conn.rs#L633-L660)). Pairing commits and `v2_confirmed_ms` is stamped only after the first transport record from the initiator decrypts ([crates/link/src/conn.rs#L700-L719](crates/link/src/conn.rs#L700-L719), [#L920-L927](crates/link/src/conn.rs#L920-L927), [#L1017-L1023](crates/link/src/conn.rs#L1017-L1023), [#L1435-L1441](crates/link/src/conn.rs#L1435-L1441)).
- **Authentication gap:** `IKpsk2` gives hybrid PQ confidentiality (X25519 + ML-KEM-768), but session authentication rests purely on X25519 static keys (`es`/`ss`/`se`) — a real-time quantum adversary deriving `s_i` or `rs` can impersonate a device to an engine (and, if `mlkem_sk` were ever exposed, impersonate an engine).
- **Relay opacity & limits:** The relay only runs Noise on `?role=harness` uplinks (`NK` or `NKpsk2`); on device sockets it forwards `OP_DATA` opaquely up to `MAX_PAYLOAD = 65_535` bytes (`MAX_MESSAGE = 65_540`) ([crates/relay/src/frame.rs#L29-L32](crates/relay/src/frame.rs#L29-L32), [crates/relay/src/main.rs#L369-L392](crates/relay/src/main.rs#L369-L392)).

### 1.2 Exact Availability of Handshake Hash `h` in `snow` 0.10.0 and `noise.ts`
- **`snow` 0.10.0 (`HandshakeState` vs `TransportState`):**
  - `HandshakeState::get_handshake_hash(&self) -> &[u8]` ([snow-0.10.0/src/handshakestate.rs#L484-L486](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/snow-0.10.0/src/handshakestate.rs#L484-L486)) returns `self.symmetricstate.handshake_hash()` (32 bytes for SHA-256).
  - **`TransportState` has NO `get_handshake_hash()` method:** `TransportState::new` consumes `HandshakeState` and drops `symmetricstate` ([snow-0.10.0/src/transportstate.rs#L16-L35](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/snow-0.10.0/src/transportstate.rs#L16-L35)). Callers **must** copy `hs.get_handshake_hash()` **before** calling `hs.into_transport_mode()` (exactly as `conn::respond()` already does for `Handshake::Guest` at [crates/link/src/conn.rs#L216-L217](crates/link/src/conn.rs#L216-L217) and [#L296](crates/link/src/conn.rs#L296)).
  - **Crucial `write_message` atomicity constraint:** `HandshakeState::write_message(&mut self, payload, message)` processes all tokens (`e, ee, se, psk2`) AND `encrypt_and_mix_hash(payload)` in a single call ([snow-0.10.0/src/handshakestate.rs#L232-L324](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/snow-0.10.0/src/handshakestate.rs#L232-L324)). Therefore:
    - **Before `write_message(msg2)`:** `hs.get_handshake_hash()` is **`h1`** (post-msg1 hash — does **not** cover responder ephemeral `e_r`, `psk2`, or `payload2`).
    - **After `write_message(msg2)` (responder) / `read_message(msg2)` (initiator), before `into_transport_mode()`:** `hs.get_handshake_hash()` is **`h2`** (the final Noise §11.2 channel-binding hash covering `prologue`, `rs`, `e_i`, `s_i`, `ct`, `payload1`, `e_r`, `psk2`, and `payload2`).
- **`noise.ts` (TypeScript initiator):**
  - Already returns the final post-msg2 handshake hash **`h2`** as `Session.handshakeHash: Uint8Array<ArrayBuffer>` ([crates/desktop/ui/src/link/noise.ts#L179](crates/desktop/ui/src/link/noise.ts#L179), [#L229-L231](crates/desktop/ui/src/link/noise.ts#L229-L231)) — zero change to `ik()` required to read `h2`!

### 1.3 Verified ML-DSA-65 Compatibility (`crates/pqsig` vs `@noble/post-quantum@0.7.1`)
- **Rust (`crates/pqsig`, wrapping `ml-dsa 0.1.2`):**
  - Already in workspace `[workspace.dependencies]` as `pqsig = { path = "crates/pqsig" }` ([Cargo.toml#L84-L85](Cargo.toml#L84-L85)) with zero internal crate deps ([crates/pqsig/src/lib.rs#L1-L22](crates/pqsig/src/lib.rs#L1-L22)).
  - Constants: `SEED_LEN = 32`, `PK_LEN = 1952`, `SIG_LEN = 3309` ([crates/pqsig/src/lib.rs#L25-L31](crates/pqsig/src/lib.rs#L25-L31)).
  - `SigningKey::from_seed(&[u8; 32])` implements FIPS 204 Algorithm 6 (`SHAKE256(seed || [6, 5], 128)`) ([ml-dsa-0.1.2/src/signing.rs#L57-L94](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L57-L94)).
  - `SigningKey::sign_tagged(tag, body)` calls `multipart_sign(&[tag, body])` → `raw_sign_deterministic(&[tag, body], &[])`, which forms `M' = 0x00 ‖ 0x00 ‖ tag ‖ body` (`ctx = b""`), computes `mu = SHAKE256(tr ‖ M', 64)`, and signs deterministically with `rnd = [0u8; 32]` ([crates/pqsig/src/lib.rs#L132-L136](crates/pqsig/src/lib.rs#L132-L136), [ml-dsa-0.1.2/src/lib.rs#L164-L191](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/lib.rs#L164-L191), [ml-dsa-0.1.2/src/signing.rs#L194-L198](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L194-L198), [#L456-L463](file:///Users/sky/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ml-dsa-0.1.2/src/signing.rs#L456-L463)).
- **TypeScript (`@noble/post-quantum@0.7.1`, already in [crates/desktop/ui/package.json#L28](crates/desktop/ui/package.json#L28)):**
  - `import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js'` — **zero new npm dependencies**.
  - **Keygen from 32-byte seed:** `ml_dsa65.keygen(seed)` uses `K = 6, L = 5` (`PARAMS[3]`), expands `SHAKE256(seed || [6, 5], 128)`, and returns `{ publicKey: Uint8Array(1952), secretKey: Uint8Array(4032) }` — byte-identical to `pqsig::SigningKey::from_seed` ([ml-dsa.js#L62-L64](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L62-L64), [#L363-L416](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L363-L416)).
  - **Signing default is HEDGED (randomized), deterministic option verified:**
    - `ml_dsa65.sign(msg, secretKey)` calls `getMessage(msg, EMPTY)` (prepending `[0x00, 0x00]`, [utils.js#L410-L416](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/utils.js#L410-L416)) and defaults `extraEntropy = undefined` → `rnd = randomBytes(32)` ([ml-dsa.js#L449-L455](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L449-L455), [#L650-L661](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L650-L661)).
    - Passing **`{ extraEntropy: false }`** sets `rnd = new Uint8Array(32)` (all zeros, [ml-dsa.js#L450-L451](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L450-L451), [utils.d.ts#L174-L177](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/utils.d.ts#L174-L177)), producing **byte-identical** FIPS 204 Algorithm 2 signatures to `pqsig::SigningKey::sign_tagged` with `ctx = b""`.
    - Production TS signing can safely use default hedged signing (FIPS 204 §3.4 recommended against fault attacks; `pqsig::VerifyingKey::verify_tagged` verifies both hedged and deterministic signatures identically), with a `deterministic?: boolean` test seam that passes `{ extraEntropy: false }` for golden interop vector tests.
  - **Verification caveat:** `ml_dsa65.verify(sig, msg, pk)` returns `false` on wrong `sig.length` or invalid hints/norms ([ml-dsa.js#L590-L640](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L590-L640)), **but throws** on wrong `pk.length !== 1952` (`publicCoder.decode` → `abytes_`, [ml-dsa.js#L588](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L588)). TS verification helpers must check `pk.length === 1952 && sig.length === 3309` and catch exceptions returning `false`.

---

## 2. Proposed Design — `theuth-link-3`

### 2.1 Core Architectural Decision: Pipelined Transport Record #0 Over Final `h` (`h2`) — Zero Extra RTTs
Rather than putting the engine's signature inside `msg2` over the incomplete post-msg1 hash `h1` (which omits `e_r`, `psk2`, and `payload2` — allowing an adversary who breaks X25519 and compromises `mlkem_sk` to transplant `engine_sig(h1)` into a forged `msg2'` with a substituted `e_r'`), **`theuth-link-3` sends both ML-DSA-65 authentication messages as pipelined Noise Transport Record #0 (nonce 0 in each direction), both signing the final post-msg2 Noise handshake hash `h` (`h2`)**:

- **Flight 1 (Device → Engine):** `OP_DATA` = `IKpsk2` `msg1` (with `prologue_v3`, `ct[1088]`, and `mode` or `PairHello` carrying `mldsa_pub`).
- **Flight 2 (Engine → Device, back-to-back in one flight — 0 extra RTT):**
  1. `OP_DATA` = `IKpsk2` `msg2` (`PairAccept` or `SessionHello`). Responder extracts `h = hs.get_handshake_hash()` before `hs.into_transport_mode()`.
  2. `OP_DATA` = Encrypted Noise Transport Record #0 (responder nonce 0): **`EngineAuth`** signing `ENGINE_AUTH_TAG_V3 ‖ h` (plus `engine_mldsa_pk` during pairing).
- **Flight 3 (Device → Engine, back-to-back in one flight — 0 extra RTT):**
  1. Device verifies `msg2` (`hs.finish(msg2)` → `h`), decrypts `EngineAuth` (responder nonce 0), checks `SHA-256(engine_mldsa_pk) == expected_hash` (on pairing), and verifies `engine_sig` over `ENGINE_AUTH_TAG_V3 ‖ h`. **If verification fails, abort immediately — never emit `'open'`, never send `DeviceAuth` or any application bytes.**
  2. `OP_DATA` = Encrypted Noise Transport Record #0 (initiator nonce 0): **`DeviceAuth`** signing `DEVICE_AUTH_TAG_V3 ‖ h` (plus `device_mldsa_pk` on TOFU upgrade when `SessionHello.need_mldsa_pub === true`).
  3. `OP_DATA` = Encrypted Noise Transport Record #1+ (initiator nonce 1+): First application record (`info` RPC / ACP / `DesktopOpenRequest` / `WindowOpenReq`), pipelined immediately without waiting!
- **Responder gate in `conn::serve()`:** Before calling `mark_online`, committing pairing, or dispatching to `run_api` / `run_acp` / `run_desktop` / `run_window` ([crates/link/src/conn.rs#L636-L659](crates/link/src/conn.rs#L636-L659)), `serve()` reads Transport Record #0 within `HANDSHAKE_DEADLINE` (10 s), decrypts it (consuming initiator nonce 0), and verifies `DeviceAuth` over `DEVICE_AUTH_TAG_V3 ‖ h`. Any failure closes with `CLOSE 3` (`CLOSE_REFUSED`) before any mode handler starts.

**Why this is strictly superior:**
1. **True orthogonal hybrid authentication:** `h` binds `prologue_v3`, `rs`, `e_i`, `s_i`, `ct`, `payload1`, `e_r`, `psk2`, and `payload2` (`SessionHello`/`PairAccept`). Authentication holds if **either** X25519 **or** ML-DSA-65 holds, completely independent of ML-KEM-768 secrecy.
2. **Same 1-RTT latency** as link-1 and link-2 before the first app request reaches the engine.
3. **Uniform across all modes (0, 1, 3, 4) and pairing:** `DeviceAuth` verification lives once in `conn::serve()`, and `EngineAuth` verification lives once per initiator (`pairing.ts`, `transport.ts`, `desktop-channel.ts`, `window-channel.ts`, `nodes::conn::complete_v3`).
4. **No `State` mutex contention:** `conn::respond()` returns `handshake_hash: [u8; 32]` and drops the lock; ML-DSA signing/verification runs outside `Mutex<State>`.

### 2.2 `prologue_v3`, Key Schedule & Domain Tags
- **`prologue_v3` (120 bytes):**
  ```text
  b"theuth-link-3" (13 B)
  ‖ ASCII(base64url_nopad(resp_x25519_pub)) (43 B)
  ‖ SHA-256(resp_mlkem_pub) (32 B)
  ‖ SHA-256(resp_mldsa_pub) (32 B)
  ```
  Because only `SHA-256(resp_mldsa_pub)` (32 B) is needed, `#3.` pairing strings carry only the 32-byte hash (43 base64url chars) yet still bind the exact responder ML-DSA-65 key into `h` from byte 0.
- **HKDF-SHA256 (`L = 32`):** Same RFC 5869 construction as link-2 ([crates/link/src/identity.rs#L226-L238](crates/link/src/identity.rs#L226-L238)) with distinct salt `b"theuth-link-3"`:
  - Pairing: `ikm = pairing_psk (32 B) ‖ mlkem_ss (32 B)`, `info = b"pair"`
  - Session: `ikm = mlkem_ss (32 B)`, `info = b"session"`
- **ML-DSA-65 Domain Tags (`ctx = b""`, FIPS 204 Algorithm 2):**
  - Engine → Device: `ENGINE_AUTH_TAG_V3 = b"theuth-link-3/engine-auth\0"` (26 B) → signs `ENGINE_AUTH_TAG_V3 ‖ h` (58 B).
  - Device → Engine: `DEVICE_AUTH_TAG_V3 = b"theuth-link-3/device-auth\0"` (26 B) → signs `DEVICE_AUTH_TAG_V3 ‖ h` (58 B).

### 2.3 Exact Wire Layouts & Flows

#### A. Pairing (`#3.` string, `IKpsk2` v3, 1 RTT)
- **Pairing string `#3.` (only +44 chars vs `#2.`, ~1,758–1,781 chars total — stays well under QR v40-L 2,953-byte binary cap):**
  - Engine (5 parts): `https://<host>/link#3.<b64url(x25519_pub‖psk)>.<b64url(name)>.<b64url(mlkem_pub)>.<b64url(sha256(mldsa_pub))>`
  - Mesh (6 parts): `https://<host>/link#3.<b64url(x25519_pub‖psk)>.<b64url(name)>.<b64url(pending_id)>.<b64url(mlkem_pub)>.<b64url(sha256(mldsa_pub))>`
- **Msg1 payload:** `0x02 ‖ ct[1088] ‖ UTF8(JSON(PairHello))` where `PairHello` **must** carry `mldsa_pub: b64url(device_mldsa_pub)` (2,603 chars; `conn::respond()` refuses v3 pairing if absent or invalid `pqsig::VerifyingKey`).
- **Msg2 payload:** `PairAccept { name }`.
- **`EngineAuth` (Responder Transport Record #0, `flags = 0x01` `PK_PRESENT`):**
  `0x03 ‖ 0x01 ‖ engine_mldsa_pk[1952] ‖ engine_mldsa_sig[3309]` (5,263 B plaintext / 5,279 B encrypted).
  Initiator verifies `SHA-256(engine_mldsa_pk) == parsed.mldsa_hash` AND `verify_tagged(ENGINE_AUTH_TAG_V3, h, engine_mldsa_sig)`.
- **`DeviceAuth` (Initiator Transport Record #0, `flags = 0x00`):**
  `0x03 ‖ 0x00 ‖ device_mldsa_sig[3309]` (3,311 B plaintext / 3,327 B encrypted).
  Responder verifies `device_mldsa_sig` against `PairHello.mldsa_pub` over `DEVICE_AUTH_TAG_V3 ‖ h`, then immediately commits pairing in `serve()` with `mldsa_pub = Some(...)`, `v2_confirmed_ms = Some(now)`, `v3_confirmed_ms = Some(now)`. Initiator pipelines `FIRST_REQUEST` (`info`) as Transport Record #1 and persists `Engine { mlkemPub, mldsaPub }` (or `nodes::Row { mlkem_pub, mldsa_pub }`).

#### B. Steady-State Sessions (Modes `0 | 1 | 3 | 4`, `IKpsk2` v3, 1 RTT)
- **Msg1 payload:** `0x01 ‖ ct[1088] ‖ ([] if mode == 0 else [mode: u8])` (`1,185` or `1,186` B wire).
- **Unknown statics refused on v3:** If `!known(&key)` on v3 session, `conn::respond()` returns `None` (`CLOSE 3`) so revoked devices on either uplink immediately see `CLOSE_REFUSED` instead of falling into guest mode.
- **Msg2 payload:** `SessionHello { name, version }` (omitting `mlkem_pub`, `mldsa_pub`, `need_mldsa_pub`).
- **`EngineAuth` (Responder Transport Record #0, `flags = 0x00`):** `0x03 ‖ 0x00 ‖ engine_mldsa_sig[3309]` (3,327 B encrypted). Verified against pinned `engine.mldsaPub`.
- **`DeviceAuth` (Initiator Transport Record #0, `flags = 0x00`):** `0x03 ‖ 0x00 ‖ device_mldsa_sig[3309]` (3,327 B encrypted). Verified against pinned `devices.Row.mldsa_pub`.
- Application records (`flags ‖ chunk`) follow starting at nonce 1 in both directions.

#### C. Opportunistic Upgrade from Link-2 / Link-1 (Zero Re-Pairing, Zero Deadlock)
1. **Step 1 — Device pins `engine.mldsaPub` (over existing authenticated link-2 or link-1 session):**
   - A pre-v3 device connects over link-2 (if it has `mlkemPub`) or link-1 (if it has neither).
   - Because `v3_confirmed(&key)` is `false`, the upgraded engine allows the link-2 (or link-1 if `!v2_confirmed(&key)`) handshake and includes `mldsa_pub: Some(identity.mldsa.public_b64())` in `SessionHello` (plus `mlkem_pub` on link-1).
   - The upgraded device/node validates `mldsa_pub` (exact 1,952 B) and pins `mldsaPub` once onto `Engine` / `nodes::Row` (never overwriting an already-pinned key). Old clients ignore the unknown JSON field.
2. **Step 2 — Engine pins `device.mldsa_pub` (on the device's very next reconnect, over `theuth-link-3`):**
   - Device now has both `mlkemPub` and `mldsaPub`, so it initiates `theuth-link-3`.
   - If the engine already has `devices.Row.mldsa_pub == Some(pk)` (e.g., from a `#1.`/`#2.` `PairHello`), `SessionHello` omits `need_mldsa_pub`, device sends `DeviceAuth(flags = 0x00)`, engine verifies against `pk` and stamps `v3_confirmed_ms`.
   - If the engine has `devices.Row.mldsa_pub == None` (pre-v3 paired device), `SessionHello` includes `"need_mldsa_pub": true` (authenticated by `EngineAuth` via `h`). Device sends `DeviceAuth(flags = 0x01, PK_PRESENT)` carrying `device_mldsa_pk[1952] ‖ device_mldsa_sig[3309]`. Engine decodes `VerifyingKey::from_bytes`, verifies `device_mldsa_sig`, and atomically pins `mldsa_pub` + `v3_confirmed_ms` (+ `v2_confirmed_ms` if null) via `Devices::confirm_v3`.
3. **Anti-downgrade enforcement (both sides, once pinned/confirmed):**
   - **Initiator:** If `mldsaPub` is set, **must** run `theuth-link-3` only (malformed `mldsaPub` or missing `mlkemPub` fails closed; never downgrades to v2/v1). In `crates/nodes/src/lib.rs`, `CLOSE 3` with `mlkem_pub.is_some() || mldsa_pub.is_some()` maps to `Ended::RefusedPinned` (5 minutes backoff, never silent downgrade or permanent revocation on mixed-version hub failover).
   - **Responder:** When `identity.mlkem.is_some() && identity.mldsa.is_some()` and `v3_confirmed(&key)` is `true`, `conn::respond()` refuses **both** link-2 `IKpsk2` and link-1 `IK` with `None` (`CLOSE 3`). Gating on `v3_confirmed_ms` (not `mldsa_pub`) mirrors link-2 review fix 4 ([docs/design/241-link2-contract.md#L308](docs/design/241-link2-contract.md#L308)) so a device that sent `mldsa_pub` in a `#1.`/`#2.` `PairHello` can still complete its one-time upgrade session to learn `engine.mldsaPub`.

#### D. Guests (Mode 2, `/d#1.…` & `/d#2.…`) & Cloud Phone-Only Claims (`claim.rs`, `phoneLink.ts`)
- **Guests (`/d`):** Share URLs ([crates/desktop/ui/src/link/guest.ts#L26-L35](crates/desktop/ui/src/link/guest.ts#L26-L35)) carry only 32-byte X25519 engine/mesh IDs and authenticate via 256-bit `HMAC-SHA256(SHA-256(secret), handshakeHash ‖ guestPub)` ([guest.ts#L93-L100](crates/desktop/ui/src/link/guest.ts#L93-L100), already PQ-safe under Grover). Guests remain on link-1 `IK` mode 2 unchanged.
- **Cloud phone-only claims (`crates/link/src/claim.rs`, `crates/relay/src/claim.rs`, `crates/desktop/ui/src/components/cloud/phoneLink.ts`):**
  - Deployed relays strip unknown fields from `PUT/GET /claim/<id>` `{ engine, name, mac }` ([crates/relay/src/claim.rs#L43-L50](crates/relay/src/claim.rs#L43-L50)), so `/claim/<id>` stays on `#1.` pairing (protected by the 256-bit random claim PSK).
  - Upgraded phones send `mlkem_pub` + `mldsa_pub` in `PairHello`; on the first session after pairing, an upgraded cloud node returns BOTH `mlkem_pub` and `mldsa_pub` in link-1 `SessionHello`.
  - Update [crates/desktop/ui/src/components/cloud/phoneLink.ts#L60-L68](crates/desktop/ui/src/components/cloud/phoneLink.ts#L60-L68) to reconnect once when `(!engine.mlkemPub && upgraded?.mlkemPub) || (!engine.mldsaPub && upgraded?.mldsaPub)` — jumping directly from link-1 to mutually PQ-authenticated **`theuth-link-3`** before calling `vaultApi(c).addPassword(null, password)`!

#### E. Relay Subprotocol & Engine→Relay Uplink Recommendation
- **Relay subprotocol:** Accept `[PROTOCOL_V3, PROTOCOL_V2, PROTOCOL]` in [crates/relay/src/main.rs#L370](crates/relay/src/main.rs#L370). Device sockets forward `OP_DATA` opaquely as before (so upgraded devices ↔ upgraded engines also work end-to-end through **unupgraded** v2 or v1 relays!).
- **Recommendation — Engine→Relay uplink ML-DSA auth is OUT OF SCOPE:**
  - The relay is stateless; its sole trust anchor is `/h/<x25519_pub>?role=harness` ([crates/relay/src/main.rs#L354](crates/relay/src/main.rs#L354)). Without replacing `/h/<id>` with a hash committing to `mldsa_pub` (which would break all existing `Engine.id`s, `/d` links, `nodes.yaml`, and push `via` tags), a quantum attacker who breaks X25519 could simply present their own `mldsa_pk` + valid signature to the stateless relay.
  - Even if an attacker squatted `/h/<id>`, they cannot impersonate the engine to any link-3 device (every device pins `engine_mldsa_pub`), and uplink confidentiality is already hybrid PQ (`X25519MLKEM768` TLS + `NKpsk2`).
  - Therefore, treat `selected == PROTOCOL_V3 || selected == PROTOCOL_V2` identically on the uplink (`hello_v2` `NKpsk2`) in both `crates/relay` and `crates/link/src/uplink.rs`.

### 2.4 Size Budget per Message (Relay `MAX_PAYLOAD = 65,535 B`, `MAX_MSG = 65,535 B`)

| Message | Direction | Plaintext | Wire (`OP_DATA` payload) | % of 65,535 B |
|---|---|---:|---:|---:|
| Session `msg1` (mode 0 / mode 1,3,4) | D → E | 1,089 / 1,090 B | 1,185 / 1,186 B | 1.8% |
| Pairing `msg1` (`PairHello` w/ `mlkem_pub` + `mldsa_pub`) | D → E | ~5,409 B | ~5,505 B | 8.4% |
| Session `msg2` (v3) / Pairing `msg2` (v3) | E → D | ~60–100 B | ~108–148 B | 0.2% |
| Link-2 upgrade `msg2` (`SessionHello` w/ `mldsa_pub`) | E → D | ~2,670 B | ~2,718 B | 4.1% |
| Link-1 upgrade `msg2` (`SessionHello` w/ `mlkem_pub` + `mldsa_pub`) | E → D | ~4,270 B | ~4,318 B | 6.6% |
| `EngineAuth` (`PK_PRESENT = 0`, session) | E → D | 3,311 B | 3,327 B | 5.1% |
| `EngineAuth` (`PK_PRESENT = 1`, pairing) | E → D | 5,263 B | 5,279 B | 8.1% |
| `DeviceAuth` (`PK_PRESENT = 0`, session / pairing) | D → E | 3,311 B | 3,327 B | 5.1% |
| `DeviceAuth` (`PK_PRESENT = 1`, TOFU upgrade) | D → E | 5,263 B | 5,279 B | 8.1% |

---

## 3. Normative Contract (Freeze Before Parallel Builds)

```text
Subprotocols:
  PROTOCOL_V1 = "theuth-link-1"
  PROTOCOL_V2 = "theuth-link-2"
  PROTOCOL_V3 = "theuth-link-3"
  Client/Uplink offer order: ["theuth-link-3", "theuth-link-2", "theuth-link-1"]
  Relay uplink behavior: PROTOCOL_V3 and PROTOCOL_V2 both run existing NKpsk2 (hello_v2)

ML-DSA-65 (FIPS 204; Rust `crates/pqsig` / `ml-dsa 0.1.2`, TS `@noble/post-quantum` `ml_dsa65`):
  MLDSA65_SEED_LEN = 32
  MLDSA65_PK_LEN   = 1952    (base64url_nopad = 2603 ASCII chars)
  MLDSA65_SK_LEN   = 4032    (in-memory expanded key; never persisted)
  MLDSA65_SIG_LEN  = 3309    (base64url_nopad = 4412 ASCII chars)
  Context string   = b""     (empty FIPS 204 pure ML-DSA context)
  Deterministic option (TS interop vectors): ml_dsa65.sign(msg, sk, { extraEntropy: false })

Noise pattern (v3 Pairing & Session):
  "Noise_IKpsk2_25519_AESGCM_SHA256"

Prologue v3 (120 bytes):
  b"theuth-link-3" (13B)
  ‖ ASCII(base64url_nopad(resp_x25519_pub)) (43B)
  ‖ SHA-256(resp_mlkem_pub) (32B)
  ‖ SHA-256(resp_mldsa_pub) (32B)

HKDF-SHA256 (RFC 5869, 32-byte output):
  salt = b"theuth-link-3"
  Pairing: ikm = pairing_psk(32B) ‖ mlkem_ss(32B), info = b"pair"
  Session: ikm = mlkem_ss(32B),                    info = b"session"

IKpsk2 v3 msg1 payload (unchanged kind bytes, domain-separated by prologue_v3):
  Session: 0x01 ‖ ct[1088] ‖ ([] if mode == 0 else [mode: u8])
  Pairing: 0x02 ‖ ct[1088] ‖ UTF8(JSON(PairHello))   // PairHello.mldsa_pub REQUIRED on v3 pairing
  Min msg1 wire length: 1185 bytes (V2_MIN_MSG1_LEN)

Domain tags for ML-DSA-65 channel binding over final post-msg2 Noise handshake hash `h` (32B):
  ENGINE_AUTH_TAG_V3 = b"theuth-link-3/engine-auth\0"   (26B; signing input = tag ‖ h = 58B)
  DEVICE_AUTH_TAG_V3 = b"theuth-link-3/device-auth\0"   (26B; signing input = tag ‖ h = 58B)

Auth transport frames (raw Noise Transport Record #0, nonce 0 in each direction; NOT `flags ‖ chunk`):
  AUTH_VERSION_V3    = 0x03
  AUTH_FLAG_PK       = 0x01   (bits 1..7 MUST be 0; receivers MUST reject non-zero reserved bits)

  EngineAuth (Responder -> Initiator, responder nonce 0):
    Session:  0x03 ‖ 0x00 ‖ engine_mldsa_sig[3309]                              (3311B pt / 3327B ct)
    Pairing:  0x03 ‖ 0x01 ‖ engine_mldsa_pk[1952] ‖ engine_mldsa_sig[3309]      (5263B pt / 5279B ct)
    Strict rules:
      - Pairing MUST have flags == 0x01; initiator checks SHA-256(pk) == pairing.mldsa_hash before verify.
      - Session MUST have flags == 0x00; initiator verifies against pinned Engine.mldsaPub / Row.mldsa_pub.

  DeviceAuth (Initiator -> Responder, initiator nonce 0):
    Normal session or Pairing:  0x03 ‖ 0x00 ‖ device_mldsa_sig[3309]                          (3311B pt / 3327B ct)
    TOFU upgrade session:       0x03 ‖ 0x01 ‖ device_mldsa_pk[1952] ‖ device_mldsa_sig[3309]  (5263B pt / 5279B ct)
    Strict rules:
      - Pairing: MUST have flags == 0x00; verified against PairHello.mldsa_pub.
      - Session with devices.Row.mldsa_pub == Some(pk): MUST have flags == 0x00; verified against pk.
      - Session with devices.Row.mldsa_pub == None: responder sets SessionHello.need_mldsa_pub = true;
        initiator MUST send flags == 0x01; responder verifies sig under pk, then atomically pins
        mldsa_pub + v3_confirmed_ms (+ v2_confirmed_ms if null).

Pairing string v3:
  Engine (5 parts): https://<host>/link#3.<b64url(x25519_pub‖secret)>.<b64url(name)>.<b64url(mlkem_pub)>.<b64url(sha256(mldsa_pub))>
  Mesh   (6 parts): https://<host>/link#3.<b64url(x25519_pub‖secret)>.<b64url(name)>.<b64url(pending_id)>.<b64url(mlkem_pub)>.<b64url(sha256(mldsa_pub))>
  (Bare `3.<...>` accepted; sha256(mldsa_pub) must decode to exactly 32 bytes.)

JSON extensions (all optional, serde skip_serializing_if = Option::is_none):
  PairHello:    { name, platform, pending?, mlkem_pub?, mldsa_pub? }
  SessionHello: { name, version, mlkem_pub?, mldsa_pub?, need_mldsa_pub? }

Storage & Migrations:
  Engine disk key:   <data_dir>/link/identity.mldsa   (32B raw seed, mode 0600, atomic temp+fsync+hard_link)
  Mesh vault row:    "mesh/device_mldsa_key"          (base64url_nopad of 32B seed = 43 chars; rotated atomically
                                                       with "mesh/device_key" & "mesh/device_mlkem_key" in one
                                                       BEGIN IMMEDIATE tx in Vault::rotate_device_key_tx)
  SQLite migration:  crates/link/migrations/0006_device_mldsa.sql
                     ALTER TABLE devices ADD COLUMN mldsa_pub TEXT;
                     ALTER TABLE devices ADD COLUMN v3_confirmed_ms INTEGER;
  nodes.yaml Row:    mldsa_pub?: string  (base64url_nopad, #[serde(default, skip_serializing_if = "Option::is_none")])
  IndexedDB:         store `identity` key `device` / `<meshId>` adds optional `mldsaSeed?: Uint8Array`, `mldsaPub?: Uint8Array`
                     (legacy CryptoKey rows use sibling key `mldsa:<key>`); existing X25519 & ML-KEM keys untouched.
                     store `harnesses` key `state` Engine adds optional `mldsaPub?: string`.
```

---

## 4. File-Disjoint Builder Lanes & Interop Vector Fixture

### 4.1 Disjoint Lanes

| Lane | Scope | Owned Files (Strictly Disjoint) |
|---|---|---|
| **Lane 1: Rust Core (`secrets` + `link` + `nodes` + `link3` fixture)** | `mesh/device_mldsa_key` vault row & atomic 3-key rotation; `identity.mldsa` atomic creation; `prologue_v3`, `#3.` pairing strings, `conn::respond()` v3 + `serve()` `EngineAuth`/`DeviceAuth` & anti-downgrade, `0006_device_mldsa.sql`, `follow`/`mesh_uplink` watch; `nodes` v3 initiator & `nodes.yaml` `mldsa_pub`; `link3_vectors.json` fixture + Rust tests | `crates/secrets/src/{vault.rs,vault/rotation.rs,lib.rs}`, `crates/link/Cargo.toml`, `crates/link/migrations/0006_device_mldsa.sql` (new), `crates/link/src/{identity,pairing,conn,initiator,uplink,mesh_uplink,devices,store,follow,lib}.rs`, `crates/link/tests/link3.rs` (new), `crates/link/tests/fixtures/link3_vectors.json` (new), `crates/nodes/Cargo.toml`, `crates/nodes/src/{store,conn,dialer,lib}.rs` |
| **Lane 2: Relay (`crates/relay`)** | Add `PROTOCOL_V3 = "theuth-link-3"`, accept `[PROTOCOL_V3, PROTOCOL_V2, PROTOCOL]`, route v3 uplinks to `hello_v2` (`NKpsk2`), test opaque forwarding of 5,279 B frames & subprotocol negotiation | `crates/relay/src/{main,relay}.rs` |
| **Lane 3: TypeScript Device / UI (`crates/desktop/ui`)** | `@noble/post-quantum` `ml_dsa65` keygen/sign/verify & IndexedDB migration; `prologueV3`, `handshakeV3Pair`/`Session`, `EngineAuth`/`DeviceAuth` codecs; `#3.` pairing parser & `PairScreen` hash; `LinkTransport`, `LinkDesktopChannel`, `LinkWindowChannel` v3 & anti-downgrade; `phoneLink.ts` link-1→link-3 reconnect; `link3-interop.test.ts` | `crates/desktop/ui/src/link/{keys,noise,pairing,engines,transport,desktop-channel,window-channel}.ts`, `crates/desktop/ui/src/link/{keys,noise,pairing,engines,desktop-channel,window-channel,transport-status}.test.ts`, `crates/desktop/ui/src/link/link3-interop.test.ts` (new), `crates/desktop/ui/src/components/link/PairScreen.tsx`, `crates/desktop/ui/src/components/cloud/{phoneLink.ts,phoneLink.test.ts}` |

*(Note: `Cargo.toml`, `Cargo.lock`, `crates/desktop/ui/package.json`, and `bun.lock` need **zero** edits — both `pqsig` and `@noble/post-quantum` `0.7.1` are already present!)*

### 4.2 Deterministic Cross-Language Interop Fixture (`crates/link/tests/fixtures/link3_vectors.json`)
Mirroring [crates/link/tests/link2.rs#L858-L1154](crates/link/tests/link2.rs#L858-L1154) and [crates/desktop/ui/src/link/link2-interop.test.ts](crates/desktop/ui/src/link/link2-interop.test.ts), **Lane 1** generates and checks in `crates/link/tests/fixtures/link3_vectors.json` (regenerable via `LINK3_VECTORS_WRITE=1`) with fixed seeds:
- **Fixed inputs:** `resp_x25519_priv` (32 B), `resp_mlkem_seed` (64 B), `resp_mldsa_seed` (32 B), `init_x25519_priv` (32 B), `init_mlkem_seed` (64 B), `init_mldsa_seed` (32 B), `init_x25519_eph` (32 B), `resp_x25519_eph` (32 B), `m` (32 B), `pairing_psk` (32 B).
- **Verified primitives:** `resp_mldsa_pub` (1,952 B), `resp_mldsa_hash` (32 B), `init_mldsa_pub` (1,952 B), `prologue_v3` (120 B), `handshake_psk_session`, `handshake_psk_pair`, 5-part engine `#3.` & 6-part mesh `#3.` pairing strings.
- **Four full handshake + auth vectors (byte-identical msg1, msg2, `handshake_hash`, `engine_auth_pt`, `engine_auth_ct`, `device_auth_pt`, `device_auth_ct`, plus nonce-1 bidirectional app `pt`/`ct`):**
  1. `pair`: v3 pairing (`EngineAuth` `PK_PRESENT = 1`, `DeviceAuth` `PK_PRESENT = 0`).
  2. `session_mode0`: v3 steady-state mode 0 (`EngineAuth` `PK_PRESENT = 0`, `DeviceAuth` `PK_PRESENT = 0`).
  3. `session_mode3`: v3 steady-state mode 3 (`EngineAuth` `PK_PRESENT = 0`, `DeviceAuth` `PK_PRESENT = 0`).
  4. `session_tofu_upgrade`: v3 first upgrade session (`SessionHello.need_mldsa_pub = true`, `EngineAuth` `PK_PRESENT = 0`, `DeviceAuth` `PK_PRESENT = 1` carrying `init_mldsa_pub`).
- **Lane 3** (`link3-interop.test.ts`) loads `link3_vectors.json`, derives keys via `ml_dsa65.keygen(seed)`, signs `DeviceAuth` with `{ extraEntropy: false }`, and asserts byte-for-byte equality on every hex field — plus negative tests (1-bit flip in `engine_mldsa_sig`, wrong `mldsa_hash`, wrong `PK_PRESENT` flag, reserved flag bit set, cross-tag replay of `engine_sig` as `device_sig`).

---

## 5. Risks & Mitigations

1. **`@noble/post-quantum` vs RustCrypto `ml-dsa 0.1.2` determinism:**
   - *Risk:* `ml_dsa65.sign(msg, sk)` defaults to hedged/randomized signing (`randomBytes(32)`), which would break byte-identical vector checks if called without options.
   - *Mitigation:* Verified in `ml-dsa.js#L449-L455` that `{ extraEntropy: false }` sets `rnd = new Uint8Array(32)`, matching `ml-dsa 0.1.2`'s `raw_sign_deterministic(..., &[])`. Expose a `deterministic?: boolean` seam on the TS signing helper (`true` in vector tests, hedged default in production) and prove byte-for-byte equivalence in `link3-interop.test.ts`.
2. **Pure-JS ML-DSA-65 latency & main-thread jank on older phones:**
   - *Risk:* Relay CSP forbids `'wasm-unsafe-eval'` ([crates/relay/src/web.rs#L17](crates/relay/src/web.rs#L17)), so ML-DSA-65 runs in pure JS inside WKWebView / Android WebView. Because `@noble/post-quantum` re-expands the `6×5` NTT matrix `A` per `sign()`/`verify()` call ([ml-dsa.js#L472-L480](file:///Users/sky/.bun/install/cache/@noble/post-quantum@0.7.1@@@1/ml-dsa.js#L472-L480)), an older iPhone (e.g., iPhone SE 2 / 11) will spend ~15–35 ms in `verify` and ~40–100 ms (p99 ~250 ms under rejection-sampling tails) in `sign` per reconnect (~60–150 ms total).
   - *Mitigation:* `keygen` runs once per launch (cached in `identities[key]`, [keys.ts#L109,L150-L153](crates/desktop/ui/src/link/keys.ts#L109-L153)). 60–300 ms is well under `HANDSHAKE_MS = 10_000`. Measure on target iOS WKWebView; if reconnect UI stutter is noticed, offload `sign`/`verify` to a dedicated Web Worker (zero wire-format impact).
3. **QR code size & old-client pairing compatibility:**
   - *Risk:* Embedding a raw 1,952-byte `mldsa_pub` in the QR would exceed QR Version 40-L binary capacity (2,953 B). Additionally, unupgraded link-2-only apps reject `#3.` pairing strings.
   - *Mitigation:* `#3.` carries only 32-byte `SHA-256(mldsa_pub)` (+44 chars → ~1,780 chars total, same QR density as `#2.`, already rendered at `size={300}` / `level="L"` in [Link.tsx#L238](crates/desktop/ui/src/components/settings/Link.tsx#L238) and [LinkPhoneDialog.tsx#L124](crates/desktop/ui/src/components/onboarding/LinkPhoneDialog.tsx#L124)). Existing paired devices never need to scan `#3.` (they upgrade via `SessionHello.mldsa_pub`); for fresh pairings, update the mobile app before scanning `#3.` codes.
4. **Mixed-version mesh failover:**
   - *Risk:* If Hub A (v3) mints `mesh/device_mldsa_key` and upgrades/pairs a device to v3, and the hub lease moves to Hub B (unupgraded v2-only), Hub B does not recognize `prologue_v3` and answers `CLOSE 3`.
   - *Mitigation:* Never silently downgrade a v3-pinned device! `nodes` treats `CLOSE 3` on a pinned key as `Ended::RefusedPinned` (5 minutes backoff retry), and mobile clients surface refusal / retry cleanly once all mesh engines upgrade. `cache_mesh_identity()` and `MeshUplink` generation guards prevent local upgrade races.
5. **Rollback safety (SQLite, IndexedDB, `nodes.yaml`):**
   - *Risk:* Rolling back an engine or browser app after upgrading.
   - *Mitigation:* `0006_device_mldsa.sql` adds only nullable columns (replica-compatible; note sqlx still tracks migration version on binary downgrade as with `0004`/`0005`). `nodes.yaml` uses `#[serde(default, skip_serializing_if = "Option::is_none")]`. IndexedDB stays at DB version 1 and never alters existing X25519 or ML-KEM fields (legacy `CryptoKey` rows use sibling `mldsa:<key>`).

---

## 6. Checks (Exact Gate Commands per Lane)

- **Lane 1 (Rust Core: `secrets`, `link`, `nodes`, interop fixture):**
  ```bash
  cargo test -p secrets --lib -- mesh_device_mldsa rotate_device_key
  cargo test -p link
  cargo test -p link --test link2
  cargo test -p link --test link3
  cargo test -p nodes
  cargo clippy -p secrets -p link -p nodes --all-targets -- -D warnings
  cargo deny check licenses
  ```
- **Lane 2 (Relay):**
  ```bash
  cargo test -p relay
  cargo clippy -p relay --all-targets -- -D warnings
  ```
- **Lane 3 (TypeScript Device / UI + Rust↔TS Interop):**
  ```bash
  cd crates/desktop/ui && bun run check
  cd crates/desktop/ui && bun run test \
    src/link/keys.test.ts \
    src/link/noise.test.ts \
    src/link/pairing.test.ts \
    src/link/engines.test.ts \
    src/link/desktop-channel.test.ts \
    src/link/window-channel.test.ts \
    src/link/transport-status.test.ts \
    src/link/guest.test.ts \
    src/link/nodes.test.ts \
    src/link/link2-interop.test.ts \
    src/link/link3-interop.test.ts \
    src/components/cloud/phoneLink.test.ts
  cd crates/desktop/ui && bun run build
  ```

---

## 7. Review fixes (2026-12-05)

1. **Revocation bypass during the 10 s `DeviceAuth` window:** After `verify_mldsa_tagged` succeeds in `crates/link/src/conn.rs`, re-check `st.devices.by_key(&key)` is active, call `confirm_v3` (treating `false` as `CLOSE_REFUSED`), and set `ConnHandle.device = Some(key)` under a single `c.ctx.lock()` acquisition before publishing `LinkDevice { online: true }` outside the lock. Track `ConnHandle.pending_key` from `msg1` through `DeviceAuth` and check it across `LinkActor::Revoke`, `DeleteDevice`, `ResetDevices`, and replicated revoke (`follow::reload_devices`), cancelling matching conns even when the device row is already inactive.
2. **Concurrent TOFU race:** In the same post-verify locked check and inside `Devices::confirm_v3`, refuse (`CLOSE_REFUSED`) if `row.mldsa_pub` is already `Some(existing)` and `existing` differs from the presented/used ML-DSA-65 key, ensuring at most one key pins under concurrent first-v3 sessions.
3. **TS `CLOSE_REFUSED` after `DeviceAuth` classification:** `LinkTransport` tracks `#awaitingFirstApp` on `theuth-link-3` until the first decrypted app frame arrives, treating `CLOSE_REFUSED` during that window as refusal (`#rejected`, `presence = 'refused'`, `sticky = 'revoked'`, no reconnect flap). `LinkDesktopChannel` and `LinkWindowChannel` remember v3 sessions so `CLOSE_REFUSED` before ack reports `"Desktop/Window connection refused by engine"` instead of `UPDATE_ENGINE_*_REASON`.
4. **Monotonic PQ confirmation across `Devices::reload`:** `Devices::stale` and `Devices::reload` preserve local monotonic `mldsa_pub`, `v2_confirmed_ms`, and `v3_confirmed_ms` when a polled row for the same active pairing generation still carries `NULL` before `Op::ConfirmV2`/`Op::ConfirmV3` commits.
5. **Contact QR filter for `#2.` / `#3.` pairing URLs:** `contactTarget` in `crates/desktop/ui/src/lib/contacts.ts` excludes `/^#[123]\./` pairing fragments (previously `#1.` only).
