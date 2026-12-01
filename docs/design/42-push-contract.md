# 42 — Push Build Contract

Status: build contract v1 · 2026-12-01 (base commit `fc1e75f57`, implements [`42-push.md`](./42-push.md) v3)

Six parallel builder lanes (A–F) code against this document without talking to each other. Every wire byte, HTTP header, CLI flag, SQL column, Rust type, Tauri command, TypeScript API, file ownership boundary, and gate command is pinned here. Where existing code conventions differ from v2 prose, this contract follows the tree and calls it out.

All existing file/symbol references are verified against `fc1e75f57`; anything marked **(NEW)** does not exist yet and is created by its owning lane.

---

## 1. Scope

### In scope (v3 §10 phases 1–8)
- **Relay (`crates/relay`):** binary push record codec, NK HELLO `caps` exchange, `0x05 PUSH` uplink handler, `0x06 PUSH_GONE` downlink sender, APNs HTTP/2 sender (ES256 JWT via `aws-lc-rs`), FCM HTTP v1 sender (RS256 OAuth via `aws-lc-rs`, `fid` target), `/push/v1` GET discovery + POST signed forwarding server & client (Ed25519 self-generated caller key, chaining ≤ 3 hops, buckets, error budget), `--proxy-hops` XFF fix across WS/OAuth/claim/push, `/metrics` push counters, `theuth-relay push send` CLI subcommand, debug-only `--apns-host`/`--fcm-host` test overrides.
- **Engine (`crates/rpc-core`, `crates/link`, `crates/nodes`, `crates/rpc-compose`, `crates/roster`):** `RpcPeer::open_remote_device` + `device()`, SQL migration `0002_device_push.sql`, `Op::SetPush` + push-column clearing in `Op::Revoke`, `device_push_register` + `link_set_push` RPCs (excluded from `SETTINGS_FORWARDABLE`), NK HELLO `caps` + `UplinkHandle` on engine & mesh uplinks, `mesh_uplink` → engine `uplink` fallback dispatch, `PUSH_GONE` handling, `rpc-compose` `push_feed`, `roster::attention` `SecretsEvent` subscription + 221 `GetExternals::unlock_requests()` `NeedsYou` source, per-device rate cap (30/h), restart/failover alert seeding.
- **Shell plugin (`crates/tauri-plugin-push` + `crates/desktop` wiring):** new workspace plugin crate (`plugin:push|register`, `unregister`, `status`; events `push-token`, `push-tapped`), iOS objc2 delegate + `UNUserNotificationCenter`, Android Kotlin `FirebaseMessagingService` + notification channels, desktop stub, CI-safe without committed secrets/entitlements.
- **Android scaffold:** `crates/desktop/tauri.android.conf.json` (`io.theuth.android`, `minSdkVersion 26`), hand-written `crates/desktop/gen/android/**` (conditional Firebase Gradle plugin), `scripts/package-android.sh`, `.env.signing.example` Android keys.
- **UI (`crates/desktop/ui`):** `src/lib/push.ts`, deferred `primeNotifications()`/`primePush()`, registration on every `LinkTransport` open (skipping `LOCAL`), per-engine `os-notify.ts` gating, `'android'` in `platform.ts` + `isIos` branch audit + WebCrypto X25519 check, mobile-only `scope: 'device'` Notifications settings tab, Network › Devices (`Link.tsx`, `DeviceList.tsx`) updates, tap routing + multi-engine auto-switch.
- **Deploy & docs:** DigitalOcean droplet compose (`deploy/do/host/compose.yaml`, `.env.example`, `scripts/deploy.sh`, `README.md`), self-hosted compose (`deploy/relay/compose.yaml`, `deploy/relay/README.md`), `docs/push-setup.md` (owner Apple + Google checklist), §12 amendments to design docs.

### Out of scope (owner decisions 2026-12-01)
- **Family 3 (UnifiedPush):** reserved in wire/schema numbering only. No RFC 8030/8291 engine sender, no Android UnifiedPush connector, no `foss` Gradle flavor. Engine `device_push_register` rejects `family == 3` with `INVALID_PARAMS` (`"unifiedpush not supported"`).
- **Encrypted push payloads / NSE / `AndroidConfigV2`:** pushes carry zero metadata (fixed title `theuth` + 3 fixed bodies).
- **225 `UnsealPrompt` remote wakes:** deferred to the post-foundation notification pass.
- **Kubernetes manifests (`deploy/relay/k8s/**`):** rollback-only; do NOT modify.
- **Committing `aps-environment` or `google-services.json`:** forbidden (hard CI rule, §6.5).

---

## 2. Wire Protocol

All multi-byte integers are **little-endian**. Existing relay frame header (`crates/relay/src/frame.rs`, `crates/link/src/uplink.rs`): `op:u8 ‖ conn:u32 LE ‖ payload`.

### 2.1 Relay Uplink Frame Opcodes (`conn == 0` required for `0x00`, `0x05`, `0x06`)

| Op | Constant (relay / link) | Dir | `conn` | Payload | Notes |
|---|---|---|---|---|---|
| `0x00` | `HELLO` / `OP_HELLO` | both | `0` | Noise NK msg1 / msg2 | Existing; now carries 1-byte `caps` inside NK payload (§2.2) |
| `0x01` | `OPEN` / `OP_OPEN` | down | `!= 0` | empty | Existing |
| `0x02` | `DATA` / `OP_DATA` | both | `!= 0` | ciphertext | Existing |
| `0x03` | `CLOSE` / `OP_CLOSE` | both | `!= 0` | `reason:u8` | Existing (`0..=5`) |
| `0x04` | `PRESENCE` / `OP_PRESENCE` | device | n/a | `online:u8` | Existing (device socket only) |
| `0x05` | `PUSH` / `OP_PUSH` **(NEW)** | **up** (engine → relay) | `0` | `tag[8] ‖ record` | Sent iff `relay_caps & 0x01 != 0`. Non-zero `conn` → relay closes `PROTOCOL` (`1002`). Unparsable record → count `push_rejected`, keep uplink open. |
| `0x06` | `PUSH_GONE` / `OP_PUSH_GONE` **(NEW)** | **down** (relay → engine) | `0` | `tag[8] ‖ reason:u8` (exact 9 bytes) | Sent iff `engine_caps & 0x01 != 0`. Non-zero `conn` or `len != 9` → engine logs & ignores (do not kill uplink). |

- Neither `0x05` nor `0x06` ever appears on a device WebSocket.
- **`tag[8]`:** first 8 bytes of `SHA-256(device_id.as_bytes() ‖ token.as_bytes())`, where `device_id` is the 8-char `Row.id` (`base64url(static_pub)[..8]`) and `token` is the stored string (`Row.push.token`: 64 lowercase hex chars for APNs, ASCII FID for FCM). Relay echoes `tag` verbatim in `PUSH_GONE` without persisting it.
- **`PUSH_GONE` `reason:u8` codes:**

| Code | Constant | Meaning | Triggered by |
|---|---|---|---|
| `1` | `GONE_UNREGISTERED` | Token expired or app uninstalled | APNs `410 Unregistered`/`ExpiredToken`, FCM `404 UNREGISTERED`, upstream `410 unregistered` |
| `2` | `GONE_BAD_TOKEN` | Malformed token or sandbox flag mismatch | APNs `400 BadDeviceToken`, FCM `400 INVALID_ARGUMENT` (target field), upstream `410 bad_token` |
| `3` | `GONE_WRONG_APP` | Token does not belong to `app` / sender | APNs `400 DeviceTokenNotForTopic`/`TopicDisallowed`, FCM `403 SENDER_ID_MISMATCH`, upstream `410 wrong_app` |

### 2.2 NK HELLO Capability Negotiation (`Noise_NK_25519_AESGCM_SHA256`)

Prologue stays `b"theuth-link-1" ‖ base64url(id)` (`relay.rs:385-387`, `uplink.rs:184`).

| NK Message | Direction | Plaintext Payload | Bit Definitions | Back-Compat Rule |
|---|---|---|---|---|
| msg1 | relay → engine (`relay.rs:402`, `uplink.rs:190`, `mesh_uplink.rs:213`) | `[caps:u8]` (1 byte) | Bit `0` (`0x01`): `CAP_PUSH` — set iff relay has ≥ 1 local route **or** `upstream.is_some()`. Bits `1..=7` = `0`. | Empty payload (`[]`) from old relay → engine treats `caps = 0`. Unknown bits ignored. |
| msg2 | engine → relay (`uplink.rs:191`, `mesh_uplink.rs:214`, `relay.rs:429`) | `[caps:u8]` (1 byte) | Bit `0` (`0x01`): `CAP_PUSH_GONE` — engine sets `0x01`. Bits `1..=7` = `0`. | Empty payload (`[]`) from old engine → relay treats `caps = 0` (never sends `PUSH_GONE`). Unknown bits ignored. |

Note: `buf` in `relay.rs:401` is `[0u8; 128]`; Noise NK msg1 with 1-byte payload is `32 (e) + 1 (payload) + 16 (tag) = 49` bytes and msg2 is `32 (e) + 1 (payload) + 16 (tag) = 49` bytes — both fit comfortably.

### 2.3 Versioned Push Record (shared by `0x05 PUSH` and `POST /push/v1`)

| Offset | Field | Type | Size | Constraints / Values |
|---|---|---|---|---|
| `0` | `ver` | `u8` | 1 | Must be `1`. Any other value → malformed / `400 version`. |
| `1` | `event` | `u8` | 1 | `1` = Response ready, `2` = Needs you, `3` = Turn failed. Any other value → `400 malformed` (HTTP) or drop + `push_rejected` (frame). |
| `2` | `family` | `u8` | 1 | `1` = APNs, `2` = FCM (FID). (`3` UnifiedPush reserved, never valid on wire → `400 malformed` / `push_rejected`). |
| `3` | `flags` | `u8` | 1 | Bit `0` (`0x01`): APNs sandbox (`api.sandbox.push.apple.com`). Must be `0` when `family == 2`. Bits `1..=7` MUST be `0` in `ver == 1` → else `400 malformed`. |
| `4` | `app_len` | `u8` | 1 | `1..=155`. |
| `5` | `app` | `[u8]` | `app_len` | ASCII bytes matching `[A-Za-z0-9._-]+`. APNs `apns-topic` / FCM `restricted_package_name`. |
| `5 + app_len` | `tok_len` | `u16 LE` | 2 | Family `1` (APNs): **exact `32`** (raw device token bytes, decoded from 64 hex chars by the engine). Family `2` (FCM): `1..=512` (printable ASCII `0x21..=0x7e`, the FID). |
| `7 + app_len` | `token` | `[u8]` | `tok_len` | Raw bytes (APNs) or ASCII UTF-8 bytes (FCM). Exact length: no trailing bytes allowed (`total_len == 7 + app_len + tok_len`). |

- **Maximum record size:** `7 + 155 + 512 = 674` bytes.
- **Exact wire test vector (APNs, event 1, sandbox=true, `io.theuth.ios`, token `0xaa * 32`):**
  - Header bytes: `[0x01, 0x01, 0x01, 0x01, 0x0d]` (`ver=1, event=1, family=1, flags=1, app_len=13`)
  - `app`: `b"io.theuth.ios"` (13 bytes)
  - `tok_len`: `[0x20, 0x00]` (`32u16.to_le_bytes()`)
  - `token`: `[0xaa; 32]` (32 bytes)
  - Total: `52` bytes.
- **Notification text mapping (title always `"theuth"`):**

| `event` | Title | Body | APNs `apns-collapse-id` | FCM `collapse_key` / `tag` | FCM `channel_id` |
|---|---|---|---|---|---|
| `1` | `theuth` | `Response ready` | `e1` | `e1` | `turns` |
| `2` | `theuth` | `Needs you` | `e2` | `e2` | `needs_you` |
| `3` | `theuth` | `Turn failed` | `e3` | `e3` | `turns` |

---

## 3. HTTP Contract (`/push/v1`) and Provider Senders

### 3.1 `GET /push/v1` (Discovery)
- Served iff `--push-serve` is `open` or `registered`; returns `404` when `off`.
- Response `200 OK`, `content-type: application/json`, `cache-control: no-store`:
```json
{
  "versions": [1],
  "serve": "open",
  "max_hops": 3,
  "routes": [
    {"family": 1, "app": "io.theuth.ios", "sandbox": true},
    {"family": 2, "app": "io.theuth.android"}
  ]
}
```
- `sandbox: true` is included on APNs routes (one `.p8` serves both sandbox and production).
- Downstream relay fetches `GET <upstream>/push/v1` at startup and every 1 hour; sets gauge `push_upstream_ok` to `1` on valid 200 JSON containing `1` in `versions`, else `0`; logs once when a requested `(family, app)` is missing from cached routes.

### 3.2 `POST /push/v1` (Forwarding)
- **Transport:** TLS (`https://`) required; `http://` permitted ONLY when host is loopback (`localhost`, `127.0.0.1`, `::1`, for tests).
- **Body limit:** 1024 bytes (`> 674` bytes returns `413 {"reason":"too_large"}`).
- **Headers:**

| Header | Format | Validation |
|---|---|---|
| `content-type` | `application/vnd.theuth.push.v1` | Required; mismatch → `400 {"reason":"malformed"}` |
| `theuth-push-key` | base64url (no pad) of 32-byte Ed25519 public key (43 chars) | Required; invalid → `401 {"reason":"signature"}`; equals server's own public key → `508 {"reason":"loop"}` |
| `theuth-push-time` | Decimal Unix seconds (u64) | Required; `\|now - time\| > 300` → `401 {"reason":"clock"}` |
| `theuth-push-hops` | Decimal `1..=3` | Required; `0` or non-integer → `400 {"reason":"malformed"}`; `> 3` → `508 {"reason":"loop"}` |
| `theuth-push-sig` | base64url (no pad) of 64-byte Ed25519 signature (86 chars) | Required; verified over `SIGNED` below using `aws_lc_rs::signature::ED25519` |

- **Canonical `SIGNED` bytes:**
  ```text
  SIGNED = "theuth-push/1\n" ‖ lowercase(host_without_default_port) ‖ "\n" ‖ time_str ‖ "\n" ‖ hops_str ‖ "\n" ‖ lowercase_hex(SHA-256(body))
  ```
  - `host` is the HTTP `Host` header (or `:authority` under HTTP/2), ASCII-lowercased (keep explicit non-default port such as `127.0.0.1:8787`, strip `:443` for `https` / `:80` for `http`). Both signer and verifier normalize identically!
  - `SHA-256(body)` is encoded as **64 lowercase hex characters** (unambiguous, UTF-8 safe).
- **Validation order (cheapest first, before touching buckets):**
  1. `serve == Off` → `404`
  2. Body > 674 bytes → `413 too_large`
  3. `content-type` + `record::decode(body)` → `400 version` (if `body[0] != 1`) or `400 malformed`
  4. `theuth-push-hops` parse → `400 malformed` (`0`/bad) or `508 loop` (`> 3`)
  5. `theuth-push-key`, `theuth-push-time`, `theuth-push-sig` parse + self-key check (`508 loop`) + clock check (`401 clock`) + Ed25519 verify (`401 signature`)
  6. Policy check (`--push-serve registered` & unlisted → `403 registration_required`; suspended caller → `403 suspended`)
  7. Rate limit buckets (global → IP → caller → token-hash) → `503 overloaded` / `429 ip|caller|token`
  8. Route lookup: local sender `(family, app)` → else chained upstream (re-signed with this relay's own key, `hops + 1`, rejected with `508 loop` if `hops + 1 > 3`) → else `404 no_route`.

### 3.3 Caller Identity Key Derivation (Ed25519 via `aws-lc-rs`)
32-byte seed source priority:
1. `--push-key` / `THEUTH_RELAY_PUSH_KEY`: if the value points to an existing file, read & trim it; parse as 43-char base64url (no pad) of 32 bytes (or 64-char hex fallback? Pin to **base64url no-pad of 32 bytes** per v2 §4.4).
2. Else if `--cookie-secret` / `THEUTH_RELAY_COOKIE_SECRET` is set (non-empty): `seed = HMAC-SHA256(key = decoded_cookie_secret_bytes, msg = b"theuth-push-key/1")`.
3. Else: 32 random bytes from `rand::rng()`, logged once at startup (first 8 chars of base64url public key).
Construct `Ed25519KeyPair::from_seed_unchecked(&seed)`. Public key = `base64url_nopad(kp.public_key().as_ref())`.

### 3.4 Responses, Provider Mapping & Rate Limits
- Every non-`204` response returns `content-type: application/json` with `{"reason":"<reason>"}`.
- Every `429` and `503` includes `retry-after: <seconds>` (integer ≥ 1).

| HTTP Status | `reason` | Downstream relay action |
|---|---|---|
| `204` | *(empty body)* | Count `push_sent_apns`/`push_sent_fcm` (or `push_forwarded`) |
| `400` | `malformed`, `version` | Count `push_rejected`; rate-limited warn log (1/h) |
| `401` | `signature`, `clock` | Count `push_failed`; rate-limited warn log (1/h) |
| `403` | `registration_required`, `blocked`, `suspended` | Count `push_failed`; pause forwarding to upstream for `retry-after` or 600 s; log once |
| `404` | `no_route` | Count `push_no_route`; skip `(family, app)` for 3600 s |
| `410` | `unregistered`, `bad_token`, `wrong_app` | Count `push_gone`; send `0x06 PUSH_GONE` (`1`/`2`/`3`) if engine `caps & 1 != 0` |
| `413` | `too_large` | Count `push_rejected` |
| `429` | `caller`, `ip`, `token`, `provider` | Count `push_rate_limited`; no retry; for `caller`/`ip`, pause forwarding until `retry-after` |
| `502` | `provider` | Count `push_failed`; no retry |
| `503` | `overloaded`, `shutting_down` | Count `push_failed`; pause forwarding until `retry-after` |
| `508` | `loop` | Count `push_rejected`; log once |

**Provider → Status mapping (used by both `/push/v1` and local `from_uplink`):**

| Provider Response | Internal Outcome | HTTP Status + `reason` | `PUSH_GONE` `reason:u8` |
|---|---|---|---|
| APNs `200` | Sent | `204` | — |
| APNs `410` (`Unregistered` or `ExpiredToken`) | Gone(1) | `410 unregistered` | `1` |
| APNs `400` (`BadDeviceToken`) | Gone(2) | `410 bad_token` | `2` |
| APNs `400` (`DeviceTokenNotForTopic` or `TopicDisallowed`) | Gone(3) | `410 wrong_app` | `3` |
| APNs `429` (`TooManyRequests`) | RateLimited | `429 provider` | — |
| APNs `403` (`*ProviderToken*`), `429` (`TooManyProviderTokenUpdates`), `5xx`, timeout | ProviderError (invalidate JWT once on `403 ExpiredProviderToken`) | `502 provider` | — |
| FCM `200` | Sent | `204` | — |
| FCM `404` (`UNREGISTERED`) | Gone(1) | `410 unregistered` | `1` |
| FCM `400` (`INVALID_ARGUMENT` with `BadRequest.fieldViolations` naming `message.fid` or `message.token`) | Gone(2) | `410 bad_token` | `2` |
| FCM `403` (`SENDER_ID_MISMATCH`) | Gone(3) | `410 wrong_app` | `3` |
| FCM `429` (`QUOTA_EXCEEDED`) | RateLimited | `429 provider` | — |
| FCM `401` (`THIRD_PARTY_AUTH_ERROR`), other `400`, `500`, `503`, timeout | ProviderError (invalidate OAuth token once on `401`) | `502 provider` | — |

**Rate limits (in-memory `DashMap`, entries evicted after 1 h idle):**

| Bucket | Default | Answer |
|---|---|---|
| Global relay | `--push-max-per-sec 200` (burst `200`) | `503 overloaded` |
| Per source IP (`--proxy-hops`) | `1800/h`, burst `120` | `429 ip` |
| Per caller key (unlisted) | `600/h`, burst `60` | `429 caller` |
| Per caller key (listed in `--push-callers`) | `per_hour`, burst `max(1, per_hour / 10)` | `429 caller` |
| Per token (`SHA-256(token)`) | `60/h`, burst `10` | `429 token` |
| Caller error budget | ≥ 20 sends in rolling 1 h AND > 50% resulted in `410` (gone/bad_token/wrong_app) → suspend 1 h | `403 suspended` |

- `--push-callers` YAML format: sequence of `{ key: String, name: String, per_hour: u32 }`. Reloaded on `SIGHUP` (Unix `tokio::signal::unix::SignalKind::hangup`).

### 3.5 APNs & FCM Outbound Wire Formats
- **APNs:**
  - URL: `https://api.push.apple.com/3/device/<64-hex>` (or `https://api.sandbox.push.apple.com/3/device/<64-hex>` when `flags & 1 != 0`; in debug builds overridden by `--apns-host`).
  - JWT: ES256 (`ECDSA_P256_SHA256_FIXED_SIGNING` from PKCS#8 `.p8` PEM), header `{"alg":"ES256","kid":"<kid>"}`, claims `{"iss":"<team>","iat":<unix_secs>}`, cached 50 min.
  - Headers: `authorization: bearer <jwt>`, `apns-topic: <app>`, `apns-push-type: alert`, `apns-priority: 10`, `apns-expiration: <now + 3600>`, `apns-collapse-id: e<event>`.
  - Body: `{"aps":{"alert":{"title":"theuth","body":"<body_for_event>"},"sound":"default","thread-id":"theuth"}}`.
  - Timeout: 10 s.
- **FCM HTTP v1:**
  - Service account JSON fields: `client_email`, `private_key` (PKCS#8 PEM), `token_uri`, `project_id`.
  - OAuth assertion: RS256 (`RSA_PKCS1_SHA256`), header `{"alg":"RS256","typ":"JWT"}`, claims `{"iss":client_email,"scope":"https://www.googleapis.com/auth/firebase.messaging","aud":token_uri,"iat":now,"exp":now+3600}`.
  - Exchange: `POST <token_uri>` form `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer&assertion=<jwt>`; cache `access_token` until `expires_in - 300 s`.
  - Send URL: `https://fcm.googleapis.com/v1/projects/<project_id>/messages:send` (overridden by `--fcm-host` in debug builds).
  - Body:
    ```json
    {"message":{
      "fid":"<record.token>",
      "notification":{"title":"theuth","body":"<body_for_event>"},
      "android":{
        "priority":"HIGH","ttl":"3600s","collapse_key":"e<event>","restricted_package_name":"<record.app>",
        "notification":{"channel_id":"<turns|needs_you>","tag":"e<event>","icon":"ic_stat_theuth","sound":"default"}
      }
    }}
    ```
  - Timeout: 10 s.

### 3.6 `/metrics` Counter Names (plain `<name> <value>\n`, appended in `Relay::render_metrics()`)
`push_frames`, `push_sent_apns`, `push_sent_fcm`, `push_gone`, `push_failed`, `push_dropped`, `push_rejected`, `push_no_route`, `push_forwarded`, `push_rate_limited`, `push_served_204`, `push_served_400`, `push_served_401`, `push_served_403`, `push_served_404`, `push_served_410`, `push_served_413`, `push_served_429`, `push_served_502`, `push_served_503`, `push_served_508`, `push_callers` (distinct caller keys seen in last hour), `push_upstream_ok` (`0` or `1`). Never emit per-token or per-key lines.

---

## 4. Relay CLI, Environment Variables, Subcommand & Droplet Mounts

### 4.1 CLI Flags & Env Vars (`crates/relay/src/main.rs`)

| CLI Flag | Env Var | Type | Default | Notes |
|---|---|---|---|---|
| `--apns-key` | `THEUTH_RELAY_APNS_KEY` | `Option<String>` | `None` | File path OR inline PEM (`-----BEGIN PRIVATE KEY-----`); `hide_env_values = true`. If path does not exist and value is empty, treated as `None` (so droplet starts cleanly before owner drops `/srv/theuth/secrets/apns.p8`). |
| `--apns-key-id` | `THEUTH_RELAY_APNS_KEY_ID` | `Option<String>` | `None` | 10-char Apple Key ID |
| `--apns-team` | `THEUTH_RELAY_APNS_TEAM` | `Option<String>` | `None` | 10-char Apple Team ID (`8H548FVL95`) |
| `--apns-topic` | `THEUTH_RELAY_APNS_TOPICS` | `Vec<String>` (`value_delimiter = ','`) | `[]` | Bundle IDs (`io.theuth.ios`) |
| `--fcm-credentials` | `THEUTH_RELAY_FCM_CREDENTIALS` | `Option<String>` | `None` | File path OR inline service-account JSON; `hide_env_values = true`. Empty/absent path → route disabled with warning. |
| `--fcm-package` | `THEUTH_RELAY_FCM_PACKAGES` | `Vec<String>` (`value_delimiter = ','`) | `[]` | Android packages (`io.theuth.android`) |
| `--push-upstream` | `THEUTH_RELAY_PUSH_UPSTREAM` | `String` | `"https://relay.theuth.io"` | URL or `"none"` (case-insensitive) to disable forwarding |
| `--push-serve` | `THEUTH_RELAY_PUSH_SERVE` | `ServeMode` (`off\|open\|registered`) | `off` | Controls `GET`/`POST /push/v1` |
| `--push-callers` | `THEUTH_RELAY_PUSH_CALLERS` | `Option<PathBuf>` | `None` | YAML caller allowlist/quotas; reloaded on `SIGHUP` |
| `--push-key` | `THEUTH_RELAY_PUSH_KEY` | `Option<String>` | `None` | Path or base64url 32-byte Ed25519 seed; `hide_env_values = true` |
| `--push-max-per-sec` | `THEUTH_RELAY_PUSH_MAX_PER_SEC` | `u32` | `200` | Global `/push/v1` rate cap |
| `--proxy-hops` | `THEUTH_RELAY_PROXY_HOPS` | `usize` | `0` | Trusted appending proxies. `0` = TCP peer; `n > 0` = `n`-th IP from right in `X-Forwarded-For` (falls back to peer if fewer than `n` valid IPs). Fixes `client_ip` for `/h/{id}`, `/oauth/digitalocean/*`, `/claim/{id}`, and `/push/v1`. |
| `--apns-host` *(debug only)* | `THEUTH_RELAY_APNS_HOST` | `Option<String>` | `None` | `#[cfg(debug_assertions)]`, `hide = true`. Overrides APNs base URL for tests. |
| `--fcm-host` *(debug only)* | `THEUTH_RELAY_FCM_HOST` | `Option<String>` | `None` | `#[cfg(debug_assertions)]`, `hide = true`. Overrides FCM base URL for tests. |

- **Grouping / optional-start semantics:** If **any** of `--apns-key`, `--apns-key-id`, `--apns-team`, `--apns-topic` is non-empty, require all four to enable the APNs route; if the key path is configured (e.g. `/run/secrets/theuth-relay/apns.p8`) but the file does not exist yet on disk, log a clear warning and start without the APNs route (same for FCM `fcm.json`) so the droplet compose boots cleanly even before credentials are provisioned. Clap `requires_all` applies when explicit CLI flags are passed, while empty env strings (`""`) are normalized to `None` (matching `oauth_do.rs:68`).

### 4.2 Subcommand: `theuth-relay push send`
Add optional clap subcommand `#[command(subcommand)] cmd: Option<Cmd>` on `Cli`:
```text
theuth-relay push send --to <url> [--record <hex> | --family <1|2> --app <id> --token <hex|fid> --event <1|2|3> [--sandbox]] [--push-key <path|seed>] [--hops <1..=3>]
```
- Signs the record identically to a forwarding relay (`POST <to>` — appends `/push/v1` if path is empty/root) and prints `<status> <body>`, exiting `0` on `204` and non-zero otherwise.

### 4.3 Droplet Compose & Secret Mounts (`deploy/do/`)
- **Host path on DO volume:** `/srv/theuth/secrets/` (same directory as `/srv/theuth/secrets/tunzip-dns.json`).
  - `/srv/theuth/secrets/apns.p8` (`0400`, `65532:65532`)
  - `/srv/theuth/secrets/fcm.json` (`0400`, `65532:65532`)
- **Container mount in `deploy/do/host/compose.yaml` (`relay` service):**
  - Mount the directory read-only: `/srv/theuth/secrets:/run/secrets/theuth-relay:ro` (avoids Docker creating empty directories when a single file doesn't exist yet!). Note: if `tunzip-dns.json` also lives in `/srv/theuth/secrets/`, mount a dedicated subdirectory `/srv/theuth/secrets/relay:/run/secrets/theuth-relay:ro` so `relay` CANNOT read `tunzip-dns.json`! (**Least privilege:** `deploy.sh` runs `mkdir -p /srv/theuth/secrets/relay && chown 65532:65532 /srv/theuth/secrets/relay && chmod 0700 /srv/theuth/secrets/relay`, then places `apns.p8` and `fcm.json` inside `/srv/theuth/secrets/relay/` with `0400`.)
- **`relay` command in `deploy/do/host/compose.yaml`:**
  ```yaml
  command:
    - "--listen"
    - "0.0.0.0:8787"
    - "--web"
    - "/web"
    - "--site"
    - "/site"
    - "--site-listen"
    - "0.0.0.0:8788"
    - "--push-serve"
    - "open"
    - "--push-upstream"
    - "none"
    - "--proxy-hops"
    - "1"
  ```
- **`relay` env additions in `deploy/do/host/compose.yaml` + `deploy/do/host/.env.example`:**
  - `THEUTH_RELAY_APNS_KEY: /run/secrets/theuth-relay/apns.p8`
  - `THEUTH_RELAY_APNS_KEY_ID: ${THEUTH_RELAY_APNS_KEY_ID:-}`
  - `THEUTH_RELAY_APNS_TEAM: ${THEUTH_RELAY_APNS_TEAM:-}`
  - `THEUTH_RELAY_APNS_TOPICS: ${THEUTH_RELAY_APNS_TOPICS:-io.theuth.ios}`
  - `THEUTH_RELAY_FCM_CREDENTIALS: /run/secrets/theuth-relay/fcm.json`
  - `THEUTH_RELAY_FCM_PACKAGES: ${THEUTH_RELAY_FCM_PACKAGES:-io.theuth.android}`
  - `THEUTH_RELAY_PUSH_KEY: ${THEUTH_RELAY_PUSH_KEY:-}`
- **`deploy/do/scripts/deploy.sh`:**
  - Always ensures `/srv/theuth/secrets/relay` exists (`0700`, `65532:65532`) so the compose bind mount never fails.
  - When `THEUTH_RELAY_APNS_KEY_FILE` is set in caller's env, streams it over stdin to `/srv/theuth/secrets/relay/apns.p8` (`umask 077`, `chown 65532:65532`, `chmod 0400`, atomic `mv`).
  - When `THEUTH_RELAY_FCM_CREDENTIALS_FILE` is set in caller's env, streams it identically to `/srv/theuth/secrets/relay/fcm.json`.
- **Self-hosted `deploy/relay/compose.yaml`:**
  - Adds env: `THEUTH_RELAY_PUSH_UPSTREAM: ${PUSH_UPSTREAM:-https://relay.theuth.io}`, `THEUTH_RELAY_PUSH_KEY: ${PUSH_KEY:-}`, `THEUTH_RELAY_PROXY_HOPS: ${PROXY_HOPS:-1}`.

---

## 5. Engine Contract (`crates/rpc-core`, `crates/link`, `crates/nodes`, `crates/rpc-compose`, `crates/roster`)

### 5.1 SQL Migration (`crates/link/migrations/0002_device_push.sql`, NEW)
All columns nullable so `replica::attach` (last-writer-wins per column, 69 decision 3) works cleanly:
```sql
-- 42 §6.1: per-device push notification registration (replicated with the device row).
ALTER TABLE devices ADD COLUMN push_family INTEGER;   -- 1 APNs, 2 FCM (3 UnifiedPush reserved)
ALTER TABLE devices ADD COLUMN push_token  TEXT;      -- 1: 64 lowercase hex; 2: FCM FID
ALTER TABLE devices ADD COLUMN push_app    TEXT;      -- bundle id / Android package
ALTER TABLE devices ADD COLUMN push_flags  INTEGER;   -- bit 0: APNs sandbox
ALTER TABLE devices ADD COLUMN push_keys   TEXT;      -- reserved for family 3 JSON {p256dh, auth}
ALTER TABLE devices ADD COLUMN push_via    TEXT;      -- relay registration id (engine id or mesh id)
ALTER TABLE devices ADD COLUMN push_at_ms  INTEGER;   -- Unix ms of last registration write
```

### 5.2 Store Ops & Row Types (`crates/link/src/{store,devices,types}.rs`)
- **`PushReg` (`crates/link/src/devices.rs` or `types.rs`):**
  ```rust
  #[derive(Clone, Debug, PartialEq, Eq)]
  pub struct PushReg {
      pub family: u8,
      pub token: String,
      pub app: String,
      pub flags: u8,
      pub keys: Option<String>, // reserved for family 3
      pub via: String,          // engine_id or mesh_id
      pub at_ms: u64,
  }
  ```
- `Row` (`devices.rs:47`) gains `pub push: Option<PushReg>`.
- `Store::devices()` (`store.rs:138`) selects all 7 `push_*` columns; constructs `Some(PushReg)` iff `push_family`, `push_token`, `push_app`, `push_via` are all non-null.
- **`Op::SetPush` (`store.rs`):**
  ```rust
  SetPush {
      id: String,
      push: Option<PushReg>,
  }
  ```
  - `Some(p)`: `UPDATE devices SET push_family=?, push_token=?, push_app=?, push_flags=?, push_keys=?, push_via=?, push_at_ms=? WHERE id=?`
  - `None`: `UPDATE devices SET push_family=NULL, push_token=NULL, push_app=NULL, push_flags=NULL, push_keys=NULL, push_via=NULL, push_at_ms=NULL WHERE id=?`
- **`Op::Revoke` (`store.rs:209`):** updated to ALSO clear all 7 `push_*` columns to `NULL` (`UPDATE devices SET revoked_ms = ?, push_family = NULL, push_token = NULL, push_app = NULL, push_flags = NULL, push_keys = NULL, push_via = NULL, push_at_ms = NULL WHERE id = ?`), and `Devices::remove()` (`devices.rs:230`) sets `row.push = None`. This covers `device_revoke`, `device_delete`, and `ResetDevices`.
- **`Op::PutDevice` (`store.rs:191`):** preserves existing `push_*` columns on `ON CONFLICT(id) DO UPDATE` (or writes `d.push`), and re-pairing a revoked device starts with `push: None`.
- **Wire-visible types (`crates/link/src/types.rs`):**
  - `LinkConfig` (`:15`): add `#[serde(default = "default_true")] pub push: bool` (default `true`).
  - `Device` (`:43`): add `#[serde(default)] pub push: bool` (`row.push.is_some()`). **Never expose the token.**
  - `DeviceInfo` (`:82`): add `#[serde(default)] pub push: bool` (`row.push.is_some()`). **Never expose the token.**
  - `LinkStatus` (`:129`): add `#[serde(default = "default_true")] pub push: bool` (`self.cfg.push`).
  - Add exported structs (with `Serialize, Deserialize, schemars::JsonSchema` and `#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]`):
    ```rust
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    pub struct WebPushKeys {
        pub p256dh: String,
        pub auth: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    pub struct PushRegistration {
        pub family: u8,
        pub token: String,
        pub app: String,
        #[serde(default)]
        pub sandbox: bool,
        #[serde(default)]
        pub keys: Option<WebPushKeys>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    pub struct PushState {
        pub enabled: bool,
        pub relay_push: bool,
    }
    ```

### 5.3 `RpcPeer` Device Binding (`crates/rpc-core/src/peer.rs`, `crates/link/src/conn.rs`)
- In `crates/rpc-core/src/peer.rs`:
  - Add field `device: Option<[u8; 32]>` to `RpcPeer` (`:14`).
  - **Keep `RpcPeer::open_remote()` unchanged** (sets `device: None`) so `share`, `cells`, `plugins`, `rpc-compose`, and `theuth` tests require zero edits.
  - Add `pub fn open_remote_device(device: [u8; 32]) -> (Self, RpcPeerGuard)` setting `remote: true, guest: None, internal: false, device: Some(device)`.
  - Add `pub fn device(&self) -> Option<[u8; 32]> { self.device }`.
  - All other constructors (`open`, `open_remote`, `open_guest`, `internal`) set `device: None`.
- In `crates/link/src/conn.rs:547` (`run_api`):
  - Replace `RpcPeer::open_remote()` with `RpcPeer::open_remote_device(*key)`.

### 5.4 RPC Methods (`crates/nodes/src/rpc.rs`, `NetworkApi`)
Owner crate: **`nodes`** (`crates/nodes/src/rpc.rs`, where all `device_*` and `link_*` methods live).
1. **`device_push_register`:**
   ```rust
   #[method(name = "device_push_register", with_extensions)]
   async fn device_push_register(&self, reg: Option<link::PushRegistration>) -> RpcResult<link::PushState>;
   ```
   - **Params JSON:** `[null]` (clear) or `[{"family":1,"token":"<64 hex>","app":"io.theuth.ios","sandbox":true}]` (register).
   - **Result JSON:** `{"enabled":true,"relay_push":true}`.
   - **Auth check (exact):**
     ```rust
     let peer = ext.get::<rpc_core::RpcPeer>();
     let Some(device) = peer.and_then(|p| (!p.is_internal() && p.guest().is_none()).then(|| p.device()).flatten()) else {
         return Err(ErrorObjectOwned::owned(UNAUTHORIZED, "device_push_register requires a paired device session", None::<()>));
     };
     ```
   - **Non-forwarding rule:** MUST NEVER appear in `SETTINGS_FORWARDABLE` (`crates/agent/src/rpc_machines.rs:70+`).
   - **Validation (in `link` handler `SetPush`, returning `INVALID_PARAMS` `-32602` on bad input):**
     - `family == 1` (APNs): `token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())`, `keys.is_none()`, `app` matches `^[A-Za-z0-9._-]{1,155}$`. Normalize `token` to lowercase hex. `flags = u8::from(reg.sandbox)`.
     - `family == 2` (FCM): `1..=512` bytes, all `0x21..=0x7e`, `sandbox == false`, `keys.is_none()`, `app` matches `^[A-Za-z0-9._-]{1,155}$`. `flags = 0`.
     - `family == 3`: reject with `INVALID_PARAMS` (`"unifiedpush not supported"`).
     - Any other `family`: reject with `INVALID_PARAMS`.
   - **Row lookup & `push_via`:** resolve active row by `device` static key (if revoked/unknown → `UNAUTHORIZED`). Determine `push_via`: if `device` has a live conn in `State.mesh_conns` → `mesh_identity.id`, else if in `State.conns` → `identity.id`, else fall back to `mesh_identity.id` or `identity.id`. Write `Op::SetPush` only when `(family, token, app, flags, via)` actually changed (avoid redundant replica writes on reconnect). Publish `LinkEvent::DevicesChanged` if changed.
   - **Return `PushState`:** `enabled = st.cfg.push`, `relay_push = st.active_push_uplink().is_some_and(|u| u.caps & 1 != 0)`.
2. **`link_set_push`:**
   ```rust
   #[method(name = "link_set_push")]
   async fn link_set_push(&self, enabled: bool) -> RpcResult<()>;
   ```
   - Sends `link::SetPushEnabled { enabled }` to `link` actor; writes `link.push` via `self.write("push", ...)` (`link/src/lib.rs:117`) and updates `st.cfg.push = enabled` live. NOT in `SETTINGS_FORWARDABLE`.

### 5.5 Actor Messages & Cross-Crate Types
- **`crates/link/src/types.rs` (NEW messages handled by `LinkActor`):**
  ```rust
  /// `ask` → `Result<PushState, PushRegisterError>` (or `Result<PushState, (i32, String)>`): register/clear push for device static `key`.
  pub struct SetPush { pub key: [u8; 32], pub reg: Option<PushRegistration> }
  /// `ask` → `Result<(), String>`: toggle `link.push` in config.yaml and live state.
  pub struct SetPushEnabled { pub enabled: bool }
  /// One alert from `rpc-compose::push_feed`.
  #[derive(Clone, Debug, PartialEq, Eq)]
  pub struct AlertNote { pub id: String, pub event: u8 } // event: 1=ResponseReady, 2=NeedsYou, 3=TurnFailed
  /// `tell` from `rpc-compose::push_feed`: current full set of alert-bearing items.
  #[derive(Clone, Debug)]
  pub struct Alerts(pub Vec<AlertNote>);
  /// `tell` from `uplink` / `mesh_uplink` on receiving `0x06 PUSH_GONE`.
  #[derive(Clone, Debug)]
  pub struct PushGone { pub tag: [u8; 8], pub reason: u8 }
  ```
- **`crates/rpc-compose/src/bootstrap.rs` (beside `SetDispatch` spawn at `:118-132`):**
  - Spawn `push_feed(rt.clone())`: waits for `link::LINK_ACTOR` and `roster::attention::ATTENTION_ACTOR` via `lookup_when`, subscribes to `roster::attention::AttentionChanged` (using a lightweight subscriber actor or bus receiver), queries `roster.ask(roster::attention::ListAttention).await` on start and whenever `alerts_changed` is `true`, maps each item with `item.alert`:
    - `AlertClass::NeedsYou` → `event = 2`
    - `AlertClass::Finished` → match `item.stop.as_ref().map(|s| s.outcome)`:
      - `Some(StopOutcome::Failed | StopOutcome::TimedOut)` → `event = 3`
      - `Some(StopOutcome::Cancelled)` → skip (return `None`)
      - `Some(StopOutcome::Finished) | None` → `event = 1`
    - Tells `link.tell(link::Alerts(notes)).await`.
- **`crates/roster/src/attention.rs` (Phase 3 attention wakes):**
  - `Message<RegisterSource>` (`:3506-3513`) ALREADY calls `self.schedule_gather(...)` — do not duplicate.
  - In `Attention::spawn` (`:2343-2351`): add `rt.subscribe::<Self, secrets::SecretsEvent>(&actor).await;` and implement `Message<secrets::SecretsEvent> for Attention` calling `self.schedule_gather(ctx.actor_ref().clone(), None)` on `Requested { .. } | Resolved { .. } | UnlockRequested { .. } | UnlockResolved { .. }`.
  - In `gather_snapshot` (`:1756-1870`): alongside `secrets_fut` (`secrets::ListRequests`), query `unlock_fut`:
    ```rust
    let unlocks_fut = async {
        match &secrets_actor {
            Some(s) => s.ask(secrets::GetExternals).await.ok().map(|ext| ext.unlock_requests()).unwrap_or_default(),
            None => vec![],
        }
    };
    ```
    Map each `u: secrets::external::UnlockRequestView` to an `AttentionItem` with `id = format!("secret:unlock:{}", u.id)`, `kind = AttentionKind::Secret`, `title = format!("Unlock {} ({})", u.conn, u.account)`, `detail = Some(u.reason)` (never secret values!). Because `id` starts with `"secret:"` and `kind` is `AttentionKind::Secret`, `alert::class_of` (`alert.rs:61`) automatically assigns `AlertClass::NeedsYou`!

### 5.6 Uplink Handles, Selection, Dedupe, Rate Cap & `PUSH_GONE` (`crates/link`)
- **`UplinkHandle` (`crates/link/src/state.rs`):**
  ```rust
  #[derive(Clone)]
  pub struct UplinkHandle {
      pub out: mpsc::Sender<Message>,
      pub caps: u8,
      pub relay_url: String,
      pub warned_no_push: Arc<AtomicBool>,
  }
  ```
  `State` gains `pub uplink: Option<UplinkHandle>` and `pub mesh_uplink: Option<UplinkHandle>`.
  - Set inside `uplink::run_once` / `mesh_uplink::run_once` right after NK HELLO completes (storing `caps` parsed from msg1 payload's first byte, defaulting to `0`); cleared inside `set_connected(ctx, false, ...)` on disconnect.
  - Both uplinks write `&[0x01]` as NK msg2 payload (`CAP_PUSH_GONE`).
  - Both demux loops (`uplink.rs:244-279`, `mesh_uplink.rs:269-303`) add `OP_PUSH_GONE` (`0x06`): if `id == 0 && payload.len() == 9`, extract `tag: [u8; 8]` and `reason: u8` and `tell` `LinkActor` `PushGone { tag, reason }` (via `ActorRef::<LinkActor>::lookup(LINK_ACTOR)`).
- **Uplink selection rule (`State::active_push_uplink`):**
  `self.mesh_uplink.as_ref().or(self.uplink.as_ref())` — prefers `mesh_uplink` when connected, else falls back to engine `uplink` (handles 224 phone-only cloud nodes and 225 sealed mesh hubs).
- **Serving check:** for each active device row with `row.push = Some(p)`, this engine sends iff:
  - `st.cfg.push` is `true`, AND
  - `p.via == engine_id` (always served by this engine) OR (`p.via == mesh_id` AND `self.mesh_ready && self.follower.holding`).
- **Dedupe & seeding (on `LinkActor`):**
  - `pushed: HashSet<String>`, `push_seeded: bool = false`.
  - First `Alerts` after boot sets `pushed = incoming_ids`, `push_seeded = true` and sends NOTHING.
  - When `lease_changed(Some(true))` fires (hub lease gained), set `push_seeded = false` so the next `Alerts` seeds without re-pushing already-active alerts.
  - On subsequent `Alerts`: retain only ids still present in `incoming_ids`; for each `note` whose `note.id` is not in `pushed`, insert it and push to eligible devices.
- **Per-device rate cap:** in-memory sliding window / token bucket per `device.id`: **30 pushes/hour** (burst 30, refill 30/3600 s). Excess pushes are dropped and logged at debug level.
- **Sending:** encode record (§2.3), compute `tag = sha256(row.id ‖ p.token)[..8]`, call `uplink.out.try_send(frame(OP_PUSH, 0, &[tag, record].concat()))` iff `uplink.caps & 1 != 0`. If `uplink.caps & 1 == 0`, log `warn!("push: relay {} does not forward pushes", uplink.relay_url)` once per uplink connection (`warned_no_push.swap(true, Relaxed)`). Never block if `out` is full.
- **`PUSH_GONE` handler:** scan active rows for matching `sha256(row.id ‖ p.token)[..8] == m.tag`; clear `row.push = None`, queue `Op::SetPush { id, push: None }`, log `info!("push: {}'s token is gone ({})", row.name, reason_name(m.reason))`, and publish `LinkEvent::DevicesChanged`.

---

## 6. Shell Plugin Contract (`crates/tauri-plugin-push`, NEW)

Modeled strictly on `crates/tauri-plugin-ink/` (`links`, `build.rs`, `permissions/default.toml`, `src/{lib,desktop,mobile,models}.rs`).

### 6.1 Crate Layout
```text
crates/tauri-plugin-push/
  Cargo.toml              # name = "tauri-plugin-push", links = "tauri-plugin-push"
  build.rs                # tauri_plugin::Builder::new(&["register", "unregister", "status"]).android_path("android").try_build()
  permissions/
    default.toml          # allow-register, allow-unregister, allow-status
    autogenerated/        # generated by build.rs (or checked in after build)
    schemas/              # generated by build.rs
  src/
    lib.rs                # pub fn init<R: Runtime>() -> TauriPlugin<R>
    models.rs             # PushTokenPayload, PushStatusPayload
    desktop.rs            # #[cfg(desktop)] stubs
    mobile.rs             # #[cfg(mobile)] dispatches to ios.rs (target_os="ios") or Android plugin handle (target_os="android")
    ios.rs                # #[cfg(target_os = "ios")] objc2 delegate + UNUserNotificationCenter
  android/
    build.gradle.kts      # Android library module; depends on firebase-bom + firebase-messaging
    src/main/
      AndroidManifest.xml # declares TheuthMessagingService + meta-data
      java/io/theuth/push/
        PushPlugin.kt             # @TauriPlugin: register, unregister, status, channel setup, push-token & push-tapped events
        TheuthMessagingService.kt # extends FirebaseMessagingService, overrides onRegistered(installationId) ONLY
```

### 6.2 Commands & JSON Schemas

| Tauri Command | Input | Output JSON |
|---|---|---|
| `plugin:push\|register` | `{}` (none) | `PushTokenPayload \| null`: `{"family": 1\|2, "token": "<hex\|fid>", "app": "io.theuth.ios"\|"io.theuth.android", "sandbox": true\|false}` or `null` when permission denied, unsupported, or missing entitlement/Firebase config |
| `plugin:push\|unregister` | `{}` (none) | `null` (`()`) |
| `plugin:push\|status` | `{}` (none) | `{"supported": bool, "permission": "granted"\|"denied"\|"prompt"\|"unknown", "registered": bool, "token": PushTokenPayload \| null}` |

### 6.3 Events (emitted via Tauri app handle / plugin `trigger`)

| Event Name | Payload JSON | When Emitted |
|---|---|---|
| `push-token` | `{"family": 1\|2, "token": "<hex\|fid>", "app": "<id>", "sandbox": bool}` | Whenever APNs `didRegisterForRemoteNotificationsWithDeviceToken` or FCM `onRegistered` delivers a token/FID (initial or rotated). |
| `push-tapped` | `{}` | When the user launches/foregrounds the app by tapping a push notification. |

### 6.4 Platform Implementations
- **Desktop (`src/desktop.rs`):** `register` → `Ok(None)`, `unregister` → `Ok(())`, `status` → `Ok(PushStatusPayload { supported: false, permission: "unknown", registered: false, token: None })`.
- **iOS (`src/ios.rs`, `#[cfg(target_os = "ios")]`, pure Rust `objc2`, NO Swift):**
  - Dependencies in `crates/tauri-plugin-push/Cargo.toml` under `[target.'cfg(target_os = "ios")'.dependencies]`: `objc2 = "0.6"`, `block2 = "0.6"`, `objc2-foundation`, `objc2-ui-kit` (same versions as `crates/desktop/Cargo.toml:113-116`), `tokio = { workspace = true, features = ["sync", "time"] }`.
  - `register`: runs on main thread (`app.run_on_main_thread`).
    1. Idempotently installs IMPs on `UIApplication.sharedApplication.delegate`'s runtime class using `objc2::ffi::class_addMethod`:
       - `application:didRegisterForRemoteNotificationsWithDeviceToken:` → hex-encodes `NSData` (64 lowercase hex), builds `PushTokenPayload { family: 1, token, app: bundle_id, sandbox: cfg!(debug_assertions) }`, caches it, resolves any pending `oneshot`, emits `push-token`.
       - `application:didFailToRegisterForRemoteNotificationsWithError:` → logs error (`tracing::warn!`), resolves pending `oneshot` with `None` (cleanly handles builds without `aps-environment`).
    2. Checks `UNUserNotificationCenter.currentNotificationCenter` authorization status (via `objc2::msg_send!` or `objc2-user-notifications`, requesting alert|sound|badge if `NotDetermined`); installs a `UNUserNotificationCenterDelegate` implementing ONLY `userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:` (emits `push-tapped`, calls completion handler) — **do NOT implement `willPresentNotification`** so foreground remote pushes remain silent!
    3. Calls `UIApplication::sharedApplication(mtm).registerForRemoteNotifications()`.
    4. Awaits `oneshot` with a 10 s timeout, returning `Ok(token)` or `Ok(None)`.
  - `unregister`: calls `UIApplication::sharedApplication(mtm).unregisterForRemoteNotifications()` on main thread and clears cached token.
  - `status`: reads `UNUserNotificationCenter` authorization status + cached token.
- **Android (`android/`, Kotlin):**
  - `crates/tauri-plugin-push/src/mobile.rs` (`#[cfg(target_os = "android")]`): `api.register_android_plugin("io.theuth.push", "PushPlugin")?`, forwarding `register`, `unregister`, `status` via `PluginHandle::run_mobile_plugin(...)`.
  - `PushPlugin.kt`:
    - On `load(webView)`: creates the two Android notification channels (`API >= 26`, idempotent):
      - Channel 1: id `"needs_you"`, name `"Needs you"`, importance `NotificationManager.IMPORTANCE_HIGH`
      - Channel 2: id `"turns"`, name `"Finished"`, importance `NotificationManager.IMPORTANCE_DEFAULT`
    - Checks launch intent (`onNewIntent` / `load`) for push tap extras (`google.message_id` or `from`) and calls `trigger("push-tapped", JSObject())`.
    - `register`: verifies `FirebaseApp.getApps(activity).isNotEmpty()` (if empty — e.g. built without `google-services.json` — returns `null` cleanly without crashing!), calls `FirebaseMessaging.getInstance().register()` (or `FirebaseInstallations.getInstance().id` / `token` fallback if Play SDK requires; wait: pin to `FirebaseMessaging.getInstance().register()` + `SharedPreferences` cache populated by `TheuthMessagingService.onRegistered(fid)`), returns `{ family: 2, token: fid, app: activity.packageName, sandbox: false }`.
    - `unregister`: clears `SharedPreferences` cached FID and invokes `FirebaseMessaging.getInstance().deleteToken()` safely inside `runCatching`.
    - `status`: checks `POST_NOTIFICATIONS` permission (API 33+, else `"granted"` if `NotificationManagerCompat.areNotificationsEnabled()`), returns `supported = FirebaseApp.getApps(activity).isNotEmpty()`, `registered`, `token`.
  - `TheuthMessagingService.kt`: extends `FirebaseMessagingService`, overrides **ONLY** `onRegistered(installationId: String)` (stores FID in `SharedPreferences`, notifies `PushPlugin` singleton to emit `push-token`). **MUST NOT override `onMessageReceived`** so foreground notification messages stay silent!
  - `AndroidManifest.xml` (plugin): declares `<service android:name="io.theuth.push.TheuthMessagingService" android:exported="false"><intent-filter><action android:name="com.google.firebase.MESSAGING_EVENT" /></intent-filter></service>` plus `<meta-data>` for `firebase_messaging_installation_id_enabled = true`, `com.google.firebase.messaging.default_notification_channel_id = turns`, `com.google.firebase.messaging.default_notification_icon = @drawable/ic_stat_theuth`.
- **Wiring in `crates/desktop`:**
  - Root `Cargo.toml` (`[workspace.dependencies]`, line ~417 beside `tauri-plugin-ink`): `tauri-plugin-push = { path = "crates/tauri-plugin-push" }`. (`members = ["crates/*"]` already includes it automatically.)
  - `crates/desktop/Cargo.toml` (`[target.'cfg(any(target_os = "ios", target_os = "android"))'.dependencies]`): `tauri-plugin-push = { workspace = true }`.
  - `crates/desktop/src/lib.rs:134-139`: add `.plugin(tauri_plugin_push::init())` inside `mod mobile::configure`, and update the stale doc comment at `lib.rs:261-265` to reference design 42.
  - `crates/desktop/capabilities/mobile.json`: add `"push:default"` to `permissions`.

### 6.5 Hard CI-Safe Build Rule (Non-Negotiable)
1. **iOS:** Do **NOT** edit `crates/desktop/gen/apple/desktop_iOS/desktop_iOS.entitlements`. `publish-ios` CI (`THEUTH_IOS_CLOUD_SIGN=1`) must keep passing untouched. After enabling Push Notifications on App ID `io.theuth.ios` in Apple Developer Portal, the owner adds these exact two lines inside `<dict>` in `desktop_iOS.entitlements`:
   ```xml
   <key>aps-environment</key>
   <string>production</string>
   ```
2. **Android:** Do **NOT** commit `crates/desktop/gen/android/app/google-services.json`. Add `crates/desktop/gen/android/app/google-services.json` to `.gitignore`. In `crates/desktop/gen/android/app/build.gradle.kts`, apply the Google Services plugin **conditionally**:
   ```kotlin
   if (file("google-services.json").exists()) {
       apply(plugin = "com.google.gms.google-services")
   }
   ```
   Without `google-services.json`, the Gradle build succeeds cleanly and `PushPlugin.register` returns `null`.

---

## 7. Android Scaffold Contract

- **Decision (hand-written vs `cargo tauri android init`):** **Hand-written deterministic project committed at `crates/desktop/gen/android/**`**, matching `gen/apple`'s committed discipline (`scripts/package-ios.sh:10` warns never to run `tauri ios init` over it). This guarantees reproducible Gradle config (`minSdk = 26`, conditional `google-services` plugin, `ic_stat_theuth` drawable, `MainActivity` intent forwarding) and allows Lane D to complete without requiring Android SDK/NDK during parallel planning/building.
- **`crates/desktop/tauri.android.conf.json` (NEW):**
  ```json
  {
    "$schema": "https://schema.tauri.app/config/2",
    "identifier": "io.theuth.android",
    "app": {
      "windows": [],
      "trayIcon": null
    },
    "bundle": {
      "android": {
        "minSdkVersion": 26
      }
    },
    "plugins": {
      "deep-link": {
        "mobile": [
          {
            "host": "relay.theuth.io",
            "pathPrefix": ["/link"]
          }
        ]
      }
    }
  }
  ```
- **`crates/desktop/gen/android/**` (NEW):**
  - `settings.gradle`: includes `:app` and applies `tauri.settings.gradle` (wiring workspace Tauri plugins including `tauri-plugin-push`).
  - `build.gradle.kts`: Android Gradle Plugin `8.7.x`, Kotlin `2.0.x`, `com.google.gms:google-services:4.4.2` classpath (`apply false`).
  - `gradle.properties`, `gradle/wrapper/gradle-wrapper.properties` (Gradle `8.11.1`).
  - `app/build.gradle.kts`: `namespace = "io.theuth.android"`, `applicationId = "io.theuth.android"`, `minSdk = 26`, `targetSdk = 35`, `compileSdk = 35`, release signing block reading `ANDROID_KEYSTORE` / `ANDROID_KEYSTORE_PASSWORD` / `ANDROID_KEY_ALIAS` / `ANDROID_KEY_PASSWORD` env vars when present, conditional `if (file("google-services.json").exists()) { apply(plugin = "com.google.gms.google-services") }`.
  - `app/src/main/AndroidManifest.xml`: `INTERNET`, `CAMERA`, `POST_NOTIFICATIONS` permissions; `MainActivity` with `launchMode="singleTask"`, `android:exported="true"`, launcher intent-filter, and `https://relay.theuth.io/link` App Link intent-filter.
  - `app/src/main/java/io/theuth/android/MainActivity.kt`: extends `TauriActivity`, calls `enableEdgeToEdge()`, forwards `onNewIntent` to `super.onNewIntent(intent)`.
  - `app/src/main/res/drawable/ic_stat_theuth.xml`: monochrome white vector notification icon (24dp).
  - `app/src/main/res/values/{strings.xml,styles.xml}`: `app_name = theuth`, `main_activity_title = theuth`.
  - `app/proguard-rules.pro`, `app/tauri.properties`.
- **`scripts/package-android.sh` (NEW, executable):** mirrors `scripts/package-ios.sh` (sources `scripts/load-signing-env.sh`, checks Android SDK/NDK + `aarch64-linux-android` target + committed `gen/android`, supports `THEUTH_SKIP_BUN_INSTALL=1` and `THEUTH_SKIP_TS_BINDINGS=1`, runs `cargo tauri android build --config tauri.android.conf.json --aab`, signs with `ANDROID_KEYSTORE*` when set, refuses if `google-services.json` is missing unless `THEUTH_ANDROID_ALLOW_NO_FCM=1`).
- **`.env.signing.example`:** append commented Android upload-keystore block (`ANDROID_KEYSTORE`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`).
- **`container()` detection order (`crates/desktop/ui/src/lib/platform.ts`, owned by Lane E):**
  ```ts
  export type Container = 'macos' | 'linux' | 'windows' | 'ios' | 'android' | 'web'
  export function container(): Container {
    if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return 'web'
    const ua = navigator.userAgent
    if (/iPhone|iPad/.test(ua)) return 'ios'
    if (/Android/.test(ua)) return 'android'       // MUST precede /Linux/ and maxTouchPoints!
    if (/Windows NT/.test(ua)) return 'windows'
    if (/Linux/.test(ua)) return 'linux'
    return navigator.maxTouchPoints > 1 ? 'ios' : 'macos'
  }
  export const isAndroid = (): boolean => container() === 'android'
  export const isMobile = (): boolean => { const c = container(); return c === 'ios' || c === 'android' }
  ```
  - `deviceName()` returns `'Android'` for `'android'`.

---

## 8. UI Contract (`crates/desktop/ui/src/**`)

### 8.1 `crates/desktop/ui/src/lib/push.ts` (NEW)
```ts
export type PushRegistration = {
  family: 1 | 2
  token: string
  app: string
  sandbox: boolean
}

export type PushState = {
  enabled: boolean
  relay_push: boolean
}

export type PushStatusPayload = {
  supported: boolean
  permission: 'granted' | 'denied' | 'prompt' | 'unknown'
  registered: boolean
  token: PushRegistration | null
}

export type PushStore = {
  /** Platform token; null = unavailable/denied; undefined = not yet queried. */
  reg: PushRegistration | null | undefined
  /** User's device-local Notifications switch (persisted in IDB `link` store `identity` under key `'push:prefs'`). */
  off: boolean
  /** Per-engine registration outcome keyed by engineId. */
  states: Record<string, PushState | 'unsupported'>
  /** Last registered hash(reg, off) per engineId, persisted in IDB `harnesses` or `identity` under `'push:hashes'`. */
  hashes: Record<string, string>
}

export const usePush: UseBoundStore<StoreApi<PushStore>>
export function hydratePushPrefs(): Promise<void>
export function primePush(): Promise<void>
export function setPushEnabled(on: boolean): Promise<void>
export function syncEnginePush(engineId: string, client: RpcClient, discovery: Discovery, force?: boolean): Promise<void>
export function scanAndSwitchOnForeground(): Promise<void>
```
- **IDB persistence:** reuses existing `idbGet`/`idbPut` in `src/link/idb.ts` (`'identity'` store, keys `'push:prefs'` `{ off: boolean }` and `'push:hashes'` `Record<string, string>` — no IDB version bump required!).
- **Calling `device_push_register` before `just ts-desktop`:** use `client.call<PushState>('device_push_register', [payload])` (already public on `RpcClient` at `src/rpc/client.ts:201,401`) guarded by `supports(discovery, { methods: ['device_push_register'] })`. If `supports` is false (or call fails with `-32601`), set `states[engineId] = 'unsupported'`. Same pattern for `client.call<void>('link_set_push', [enabled])` in `Link.tsx` and `(d as DeviceInfo & { push?: boolean }).push` in `DeviceList.tsx`, so `bunx tsc --noEmit` passes in Lane E before bindings regeneration.
- **When `syncEnginePush` runs:**
  - Called in `App.tsx`'s `boot()` inside `client.onDiscovery` (`App.tsx:403-413`) whenever `ready(discovery)` becomes true for **every** non-`LOCAL` scope (`if (st.id !== LOCAL) void syncEnginePush(st.id, client!, discovery)`). Explicitly skips `LOCAL`!
  - Also re-runs for all currently open non-`LOCAL` scopes whenever `usePush`'s `reg` or `off` changes (so toggling Notifications off/on or receiving a rotated `push-token` immediately updates every open `LinkTransport`).
  - Deduplicates via `hash = JSON.stringify([off, reg?.family, reg?.token, reg?.app, reg?.sandbox])`: skips RPC when `hashes[engineId] === hash && states[engineId]` is already known (unless `force === true`).
- **Deferred permission prompt (`App.tsx:472`):**
  - Remove unconditional `void primeNotifications()` from `useTauri()`.
  - Instead, run a `useEffect` in `Main()` watching `hydrated`, `engines`, and `usePush((s) => s.off)`: on mobile (`isMobile()`), once `hydrated && !off && engines.some((h) => h.pairedAt > 0)`, call `primeNotifications()` followed by `primePush()`.
  - `primePush()` registers `listen('push-token', ...)` and `listen('push-tapped', ...)` **before** invoking `plugin:push|register`.

### 8.2 Per-Engine Local Notification Gate (`crates/desktop/ui/src/lib/os-notify.ts`)
- In `notifyIfHidden(title, body)`:
  ```ts
  if (!isTauri()) return
  const active = useEngines.getState().active
  const push = usePush.getState()
  const engineState = push.states[active]
  if (isMobile() && active !== LOCAL && !push.off && push.reg && engineState && engineState !== 'unsupported' && engineState.relay_push) {
    return
  }
  ```
- In `primeNotifications()`:
  - Runs on `isMobile()` (both `'ios'` and `'android'`).
  - On `'android'`, after permission check/request, creates the two channels via `@tauri-apps/plugin-notification` `createChannel` (wrapped in `try/catch` for browser/test safety):
    - `{ id: 'needs_you', name: 'Needs you', importance: Importance.High }`
    - `{ id: 'turns', name: 'Finished', importance: Importance.Default }`

### 8.3 Settings & Link UI
- **Mobile Notifications tab (`crates/desktop/ui/src/components/settings/Notifications.tsx`, NEW):**
  - Registered in `crates/desktop/ui/src/components/settings/categories/general.tsx`:
    ```ts
    { id: 'notifications', scope: 'device', copyable: false, visible: () => isMobile(), label: 'Notifications', icon: Bell, Component: Notifications },
    ```
  - Add `'notifications'` to `TAB_IDS` in `crates/desktop/ui/src/components/settings/registry.ts:39` (right after `'shortcuts'`), and update `crates/desktop/ui/src/components/settings/registry.test.ts` if any test asserts exact General tab count/ids.
  - Because `scope: 'device'`, `deviceTabs()` (`registry.ts:97`) automatically lists it under **"This `<device>`"** in `SettingsPage.tsx:266-280`.
  - Contains:
    1. *Push notifications* switch (`!off` → calls `setPushEnabled(v)`).
    2. Per-engine status rows for paired remote/cloud engines (`relay_push === true` → "Active", `relay_push === false` → "This relay can't send notifications", `'unsupported'` → "Update engine for push notifications"), plus on iOS a quiet note that "This iPhone" runs locally and only notifies while awake/draining.
    3. Phone-side relay disclosure: *"When a turn finishes or something needs you on a paired node, its relay asks Apple or Google to wake this device. They and the relay learn that, and when — not what."*
- **`crates/desktop/ui/src/components/settings/scope.ts:44-50`:** `deviceKind()` adds `if (c === 'android') return 'Android'`.
- **`crates/desktop/ui/src/components/settings/Link.tsx`:**
  - `<Reachable />` (`:312`): `const bare = !hasLocal() || isMobile()`. Show a subtle per-engine push status badge on mobile rows (linking to `/settings/notifications`).
  - `<NodeSide />` (`:119-163`): add machine-scoped *Push notifications* switch calling `client.call('link_set_push', [v])` (read from `(s as LinkStatus & { push?: boolean }).push ?? true`, hidden if `link_set_push` is unsupported); append the push disclosure sentence to `:158-162`.
- **`crates/desktop/ui/src/components/settings/DeviceList.tsx`:**
  - `PLATFORM` (`:20`): add `android: 'Android'`.
  - In `DeviceRow`: render a subtle `<Bell className="size-3.5 text-fg-tertiary" aria-label="Push enabled" />` when `(d as DeviceInfo & { push?: boolean }).push` is true.

### 8.4 Android UI Audit, WebCrypto Check & Tap Auto-Switch
- **Android `isIos` audit (all owned by Lane E):**
  - `src/App.tsx:95`: `CLIENT_TAG = ISLAND ? 'island' : POPOUT ? 'popout' : isIos() ? 'ios-main' : isAndroid() ? 'android-main' : 'desktop-main'`.
  - `src/components/link/QrScan.tsx:9`: `scannerAvailable = (): boolean => isMobile()`.
  - `src/lib/popout.ts:455`: `canPopout = (): boolean => !isMobile()`.
  - `src/components/chat/AttachChip.tsx:54`: `container() === 'web' || isMobile()`.
  - `src/components/link/PairScreen.tsx:35`: keep QR scanning enabled on Android via `canScan`; keep WebCrypto X25519 capability check (`crypto.subtle.generateKey({ name: 'X25519' }, ...)`) showing a banner to update Android System WebView if unsupported.
  - Keep **iOS-only**: `hasLocal()` (`engines.ts:169`), `ios-zoom-guard.ts` / `pinch-zoom.tsx` (`16740661a`), `ios_engine` / `openAuthBrowser` / `hardware_keyboard` / `web-view-native`.
- **Tap routing & multi-engine auto-switch (`scanAndSwitchOnForeground`):**
  - Triggered by `push-tapped` event AND by `visibilitychange` → `'visible'` on mobile after a hidden gap (`> 5_000 ms`).
  - Queries `attention_list` on each currently open paired remote scope (`App.tsx` `links` map / `scope(h.id)`). Counts engines with ≥ 1 item carrying a non-null `alert` whose `at_ms >= hiddenAt - 5_000` (or unread alert).
  - If the active engine is `LOCAL` (or has no fresh alert) AND **exactly one** paired remote engine has a fresh alert, calls `useEngines.getState().setActive(targetId)` so `reload()` lands directly on that engine's attention list. If 0 or ≥ 2 engines have fresh alerts, stays on the current engine.

---

## 9. Lanes and File Ownership

Six strictly disjoint lanes. **A lane may ONLY create or edit files inside its OWNED globs.**

| Lane | Role | OWNED Paths (exclusive) | Key Assumptions About Other Lanes |
|---|---|---|---|
| **A** | Relay | `crates/relay/**` | Uses §2–§4 byte/HTTP/CLI contracts verbatim. Pins `aws-lc-rs = "1"` and `serde_yaml = { workspace = true }` directly in `crates/relay/Cargo.toml` (does NOT edit root `Cargo.toml`). |
| **B** | Engine | `crates/rpc-core/**`, `crates/link/**`, `crates/nodes/**`, `crates/rpc-compose/**`, `crates/roster/**` | Uses §2 & §5 contracts verbatim. Does NOT edit `crates/secrets/**` (`GetExternals` is already public), `crates/agent/**` (`device_push_register` stays out of `SETTINGS_FORWARDABLE`), `crates/share/**`, `crates/cells/**`, `crates/plugins/**`, `crates/theuth/**` (orchestrator regenerates `crates/theuth/tests/fixtures/wire/**`), or root `Cargo.toml`. |
| **C** | Shell plugin | `crates/tauri-plugin-push/**`, `Cargo.toml` (ONLY adding `tauri-plugin-push = { path = "crates/tauri-plugin-push" }` in `[workspace.dependencies]`), `crates/desktop/Cargo.toml`, `crates/desktop/src/lib.rs`, `crates/desktop/capabilities/mobile.json` | Uses §6 contract verbatim. Does NOT edit `crates/desktop/gen/apple/**` (no `aps-environment`), `crates/desktop/gen/android/**`, or `crates/desktop/ui/**`. |
| **D** | Android scaffold | `crates/desktop/gen/android/**`, `crates/desktop/tauri.android.conf.json`, `scripts/package-android.sh`, `.env.signing.example`, `.gitignore` (ONLY adding `crates/desktop/gen/android/app/google-services.json`) | Uses §7 contract verbatim. Assumes Lane C provides `crates/tauri-plugin-push/android/` and Lane E provides `'android'` in `platform.ts`. Does NOT edit `crates/desktop/ui/**` or `crates/desktop/Cargo.toml`. |
| **E** | UI | `crates/desktop/ui/src/**` (EXCEPT `crates/desktop/ui/src/rpc/bindings/**`, which only the orchestrator regenerates) | Uses §6.2–§6.3 & §8 contracts verbatim. Calls `device_push_register` and `link_set_push` via `client.call(...)` and narrows `DeviceInfo`/`LinkStatus` with `& { push?: boolean }` so `tsc --noEmit` passes before `just ts-desktop`. Owns `platform.ts` `'android'` detection. |
| **F** | Deploy + docs | `deploy/do/**`, `deploy/relay/compose.yaml`, `deploy/relay/README.md`, `docs/push-setup.md` **(NEW)**, `docs/design/31-link.md`, `docs/design/69-devices.md`, `docs/design/155-activity.md`, `docs/design/130-companion.md` | Uses §4.3 & §6.5 contracts verbatim. Does NOT edit `deploy/relay/k8s/**`, `docs/design/42-push.md`, or `docs/design/42-push-contract.md`. |

### Explicit Conflict Resolutions
1. **Root `Cargo.toml`:** `members = ["crates/*"]` already auto-discovers `crates/tauri-plugin-push`. Only Lane C adds one line under `[workspace.dependencies]` (`tauri-plugin-push = { path = "crates/tauri-plugin-push" }`). Lane A pins `aws-lc-rs = "1"` directly in `crates/relay/Cargo.toml` (matching `rustls` at line 39).
2. **`crates/desktop/Cargo.toml` & `crates/desktop/src/lib.rs`:** owned exclusively by Lane C (Lane D needs zero Rust edits in `crates/desktop`).
3. **`crates/desktop/ui/src/lib/platform.ts`:** owned exclusively by Lane E (not Lane D).
4. **Generated wire fixtures (`crates/theuth/tests/fixtures/wire/**`) & TS bindings (`crates/desktop/ui/src/rpc/bindings/**`):** owned by **NO parallel lane** — regenerated by the orchestrator during integration (§10.2).
5. **`.env.signing.example` & `.gitignore`:** owned exclusively by Lane D (Lane F documents the env var names in `docs/push-setup.md` and `deploy/do/README.md`).

---

## 10. Gate Commands

### 10.1 Per-Lane Gate Commands (crate-level / targeted only; no full-workspace builds)

| Lane | Gate Commands |
|---|---|
| **A (Relay)** | `cargo test -p relay` (must cover record codec vectors, NK caps, APNs + FCM stub error mapping table, Ed25519 sign/verify, clock skew, buckets, error-budget suspension, `508 loop`, chaining, `--proxy-hops`, `push send`) |
| **B (Engine)** | `cargo test -p rpc-core` && `cargo test -p link` (migration `0002`, `SetPush`, `Revoke` clears push, NK caps, `PUSH` via `mesh_uplink` + 224 engine `uplink` fallback, `PUSH_GONE`, dedupe/seeding, 30/h cap) && `cargo check -p nodes -p rpc-compose` && `cargo test -p roster attention::` (incl. `SecretsEvent` wake + 221 `UnlockRequested` item) |
| **C (Shell plugin)** | `cargo check -p tauri-plugin-push` && `cargo test -p tauri-plugin-push` && `cargo check -p desktop --lib` (verify desktop compiles cleanly and `desktop_iOS.entitlements` is untouched) |
| **D (Android scaffold)** | `bash -n scripts/package-android.sh` && `python3 -m json.tool crates/desktop/tauri.android.conf.json >/dev/null` && verify `crates/desktop/gen/android/app/google-services.json` is absent and gitignored (if Android SDK/Gradle is available on host: `cd crates/desktop/gen/android && ./gradlew tasks` or `:app:compileDebugKotlin`) |
| **E (UI)** | `cd crates/desktop/ui && bunx tsc --noEmit && bunx vitest run src/lib/platform.test.ts src/lib/push.test.ts src/lib/os-notify.test.ts src/components/settings/registry.test.ts src/components/settings/ScopeTag.test.ts` (Lane E adds `push.test.ts` and `os-notify.test.ts`) |
| **F (Deploy + docs)** | `bash -n deploy/do/scripts/deploy.sh` && `docker compose -f deploy/relay/compose.yaml config --quiet` (with dummy `RELAY_HOST=relay.example.com`) && `docker compose -f deploy/do/host/compose.yaml config --quiet` (with dummy env vars) |

### 10.2 Orchestrator Integration & Final Verification Gates (run after merging lanes A–F)
1. **Regenerate wire snapshots & TS bindings (additive-only check):**
   ```sh
   just wire-schema-accept
   just ts-desktop
   ```
   Verify `git diff crates/theuth/tests/fixtures/wire/methods.json` adds ONLY `device_push_register` and `link_set_push`.
2. **Cross-lane Rust checks:**
   ```sh
   cargo test -p relay -p rpc-core -p link -p nodes -p roster
   cargo test -p theuth --test wire_schema_snapshot
   cargo check -p desktop --lib
   ```
3. **UI full typecheck + tests against regenerated bindings:**
   ```sh
   cd crates/desktop/ui && bunx tsc --noEmit && bunx vitest run src/lib/platform.test.ts src/lib/push.test.ts src/lib/os-notify.test.ts src/components/settings/registry.test.ts src/components/settings/Network.test.ts
   ```
4. **Mobile target compile checks (where toolchains are installed):**
   - iOS: `cargo check -p desktop --lib --target aarch64-apple-ios` (and verify `git diff crates/desktop/gen/apple/desktop_iOS/desktop_iOS.entitlements` is empty!)
   - Android: `cargo check -p desktop --lib --target aarch64-linux-android` (and verify `crates/desktop/gen/android/app/google-services.json` is absent!)
5. **Confirm CI-safe invariants:**
   - `rg aps-environment crates/desktop/gen/apple/` returns nothing.
   - `test ! -e crates/desktop/gen/android/app/google-services.json`.
   - `git status --short deploy/relay/k8s` is empty.
