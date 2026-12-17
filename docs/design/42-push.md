# 42 — Push: wake a suspended phone when the engine has news

Status: design v3 · 2026-12-01 (verified against `fc1e75f57`; v2 · 2026-11-27 against `46f35e084`, v1 · 2026-11-23, v0 · 2026-09-17) ·
extends `31-link.md` §4.2 (relay frames), §5 (relay), §6 (link plugin), §7.7 (containers),
§8.2 (phone behaviour), §8.3 (iOS packaging), §10 (threat model); `69-devices.md` decision 3
(device registry); `155-activity.md` §7 (alerts); `25-desktop.md` §6 (notifications); and
coordinates with `224` (cloud nodes), `225` (sealed vault), `226` (lean engines), `227`
(per-machine settings), `228` (private relay bridge), `230` (harness integration) and `231`
(webhook events). §12 lists the amendments to 31 and the other designs. Build contract for
parallel lanes: [`42-push-contract.md`](./42-push-contract.md). Nothing here is built yet:
`rg -i 'apns|fcm|push_upstream|OP_PUSH'` over `crates/relay`, `crates/link` and
`crates/desktop/src` finds nothing (2026-12-01).

Vocabulary follows `fd784d083`: **engine** is a running theuth (v0 said "harness");
**harness** now means an ACP coding agent and does not appear here.

## Notifications are engine-only (2026-12-01)

Owner ruling (supersedes the per-engine mobile local-notification fallback in §0.5 and §8.2):

- **Engine-only notifications.** Client apps no longer raise their own notifications. Notifications originate from the engine as pushes through the relay, and only for items that land in the inbox/attention (`crates/roster/src/attention.rs` items carrying an `alert`, fed into `link` by `crates/rpc-compose/src/bootstrap.rs` `push_feed`).
- **Phones (iOS and Android).** No local notifications at all — only pushes delivered through the relay.
- **Per-device `turns` flag.** Turn-finished pushes (`AlertClass::Finished` → `EVENT_RESPONSE_READY` / `EVENT_TURN_FAILED`) stay enabled by default, and each device can switch them off via `PushRegistration.turns` (`None` or `Some(true)` delivers them; `Some(false)` suppresses them while `NeedsYou` events still deliver). Stored per device in `devices.push_turns` (`0003_device_push_turns.sql`, `INTEGER NOT NULL DEFAULT 1`) and updated on re-registration.
- **Desktop local fallback.** Desktops (the Tauri app on macOS/Windows/Linux and the macOS/Windows companions) keep a local fallback notification, strictly for attention items carrying an `alert` (the same set the engine pushes), until desktop push exists.
- **Silent when push is unavailable.** If no relay is connected or the relay does not advertise `CAP_PUSH`, `device_push_register` still succeeds and stores the registration, and the engine carries on silently (dropping pushes at debug level only — no warnings, caller errors, or retries).

## Changes since v2 (2026-11-27 → 2026-12-01, verified against `fc1e75f57`)

| # | What changed | Why |
|---|---|---|
| W1 | Owner decisions (2026-12-01) locked: `relay.theuth.io` serves `--push-serve open`; Android id `io.theuth.android` Play-only first (family 3 UnifiedPush stays reserved in wire format, no sender built now); owner owns Firebase project & APNs key on operator relay; 225 `UnsealPrompt` wakes deferred to post-foundation notification pass (§0.6, §5.5, §7.3–7.5, §10, §13 opens 5/7/8/12) | Owner sign-off; scopes this build to phases 1–8 (iOS + Android Play/FCM + relay + engine + UI + deploy/docs) |
| W2 | Production deploy target moved from k8s (`deploy/relay/k8s`, now rollback-only) to DigitalOcean droplet Docker Compose: `deploy/do/host/compose.yaml`, `deploy/do/host/.env.example`, `deploy/do/scripts/deploy.sh`, `deploy/do/README.md` (plus `deploy/relay/compose.yaml` for self-hosters) (§2.1, §5.5, §10 phase 5) | Production relay, iroh-relay and share edge now run on the DO droplet behind HAProxy (TCP SNI + PROXY v2) → Caddy (TLS, 1 XFF hop → `--proxy-hops 1`), with host secrets in `/srv/theuth/secrets/` (uid `65532:65532`, `0400`, mounted `:ro`) |
| W3 | Engine RPC & peer refinements: add `RpcPeer::open_remote_device([u8; 32])` (leaving `RpcPeer::open_remote()` untouched) and `link_set_push(enabled: bool)` in `nodes::NetworkApi` alongside `device_push_register` (§2.2, §4.2, §6.2) | Keeping `open_remote()` avoids churning 6 unrelated crates (`share`, `cells`, `plugins`, `theuth`, `rpc-compose`); `link_set_push` toggles `link.push` live without touching `ConfigFlagKey` (which is duplicated in `ios_engine.rs`) |
| W4 | `crates/link`, `crates/relay`, `crates/nodes` and `crates/roster` anchors re-verified after 335 commits (`656be3fcf`, `470ee3634`, `1380fd246`, `2869e040b`, `dab367b0d`) (§2.1–2.3, §6.4) | `link` added mode 3 desktop tunnel (`conn.rs:521-524`), `Reassembler` caps, non-blocking `try_send` pings (`uplink.rs:209-228`, `mesh_uplink.rs:242-253`); `roster::attention` moved `gather()` off-mailbox to `gather_snapshot()` (`:1756`) and already wakes immediately in `Message<RegisterSource>` (`:3506-3513`), leaving `SecretsEvent` subscription + `GetExternals::unlock_requests()` (`secrets/src/connections.rs:612`) for Phase 3 |
| W5 | `crates/tauri-plugin-push` surface aligned with tree conventions: commands `plugin:push|register`, `unregister`, `status`, events `push-token`, `push-tapped`; CI-safe rule enforced (no `aps-environment` or `google-services.json` committed) (§7.1–7.4, §8.1) | Matches hyphenated event names used across `crates/desktop` (`ios-engine-ready`, `auth-browser-dismissed`, `hardware-keyboard`); conditional Gradle plugin in `gen/android/app/build.gradle.kts` and deferred `aps-environment` guarantee CI passes before owner portal setup |
| W6 | UI & settings anchors re-verified after settings reorg (`88c4c0a91`, `4eb993f16`, `1fde9cee9`) and iOS pinch-zoom (`16740661a`) (§2.4, §7.3, §8.1–8.4) | Settings files live at `ui/src/components/settings/{registry.ts,scope.ts,SettingsPage.tsx,categories/general.tsx}` (`TAB_IDS` enforced by `registry.test.ts`); `Link.tsx:54-80` `DevicesTab` now gates `<NodeSide />` on `useQuerySupport(['link_status'])` (`bare` moved to `<Reachable />` `:312`); pinch-zoom (`isIosDevice()`) stays iOS-only; `App.tsx` anchors shifted (`:95`, `:472`, `:623`, `:880-894`) |
| W7 | Designs 228, 230, 231 checked for interactions (§2.2–2.3, §12) | 228 confirms `theuth-relay` is independent of `iroh-relay` and LAN-only engines never hold the hub lease; 230 harness turns emit standard `TurnFinished` → `roster` alerts; 231 unapproved webhook endpoints file attention cards that flow through `roster::attention` automatically |

## Changes since v1 (2026-11-23 → 2026-11-27, verified against `46f35e084`)

| # | What changed | Why |
|---|---|---|
| V1 | iOS now embeds a 14-plugin loopback engine (`hasLocal() === true`, `ios_engine.rs`, `3201514e8`) with TN2277 socket suspend/rebind (`986416f11`) and a second `UIBackgroundTask` (`SUSPEND_TIMEOUT = 20 s`) (§0.1, §2.4, §3, §7.2) | The embedded iOS engine intentionally omits `link`, `roster`, `mesh`, and relay uplinks, so `LOCAL` ("This iPhone") freezes on background and cannot send remote pushes; remote pushes come only from paired remote engines, mesh hubs, and 224 cloud nodes |
| V2 | Local notifications retire **per active engine**, not globally on iOS; `primeNotifications()` defers on mobile until a remote/cloud engine is paired or opted in (§0.5, §8.1–8.2) | `notify.ts` became the 217 status-bar notice helper; system notifications moved to `os-notify.ts:7-21`. Blanket iOS retirement would silence `LOCAL` during its ≤ 20 s background drain and silence remote engines without push support |
| V3 | Uplink dispatch sends on `mesh_uplink` when connected, else falls back to engine `uplink` (§0.11, §4.2, §6.3–6.4) | 224 phone-only cloud nodes (224 §16.12) run a single-node mesh (hub) yet pair via `device_pair_claim` against the engine identity and never mint `mesh/device_key`, leaving `mesh_uplink` as `None` (`follow.rs:168-170`); v1's rule would drop every push from them |
| V4 | Multi-engine registration on every `LinkTransport` `open` (skipping `LOCAL`) and zero-metadata tap-to-open auto-switch (§8.1, §8.4, §13 open 3) | `App.tsx:827-843` keeps a `LinkTransport` for every paired remote engine (QR meshes, multi-mesh, and 224 phone-only cloud nodes via `phoneLink.ts`). Tapping a push when the phone was left on `LOCAL` scans paired engines' pending alerts and auto-switches when exactly one engine has a fresh unread alert |
| V5 | 225 Sealed Vault, 226 Lean Engines, and 227 Per-Machine Settings integration (§2.2, §2.4, §4.2, §6.2–6.3, §8.3, §9) | `link/identity` and `link.sqlite` stay readable while sealed whereas `mesh/device_key` waits for unseal; `link`/`roster` are ungated (`subsystems.rs:73-82`); `device_push_register` MUST NEVER enter `SETTINGS_FORWARDABLE` (`rpc_machines.rs:68-107`); mobile push Settings move out of `Settings › General › App` (`scope: 'machine'`, hidden on iOS `LOCAL`) into a mobile-only `scope: 'device'` Notifications tab under "This `<device>`", with phone-side disclosure outside `<NodeSide />` (`Link.tsx:54`) |
| V6 | Alert & attention coverage updated: `AttentionKind::Plugin`, 210/219 approvals, immediate wake + 221 `UnlockRequested` in Phase 3, 225 `UnsealPrompt` & 224 `CloudEvent` tracked (§2.3, §6.4, §10, §13 open 12) | `roster/src/alert.rs:76` added `plugin:` (`NeedsYou`) / `plugin-notify:` (silent); `RegisterSource` (`attention.rs:3067-3073`) and `SecretsEvent::Requested` lacked immediate wake (up to 60 s delay) and 221 `UnlockRequested` was missing from `gather()`; 225 `UnsealPrompt` has no bus event (deferred cleanly to §13 open 12) |
| V7 | Relay, deploy & `crates/link` baselines updated to current tree (§2.1–2.2, §5.1, §5.4–5.5, §6.1–6.2, §10) | `crates/relay` already depends on `reqwest`/`serde`/`serde_json`/`sha2`/`hmac`/`hex`/`base64`/`rustls[aws-lc-rs]`; `deploy/relay/Dockerfile` already ships `ca-certificates.crt` + `ENV SSL_CERT_FILE`; k8s base is `replicas: 1` and `rwx-dev/secret.yaml` is deleted; `--proxy-hops` also fixes `/oauth/digitalocean/*` and `/claim/{id}`; `devices.yaml` is deleted (`remove_legacy`), schema is `0001_link.sql` → `0002_device_push.sql`, rows delete via `Op::DeleteDevice`/`Op::Purge`, and `NetworkApi` edits need `just ts-desktop` + `just wire-schema-accept` |
| V8 | TestFlight CI hard sequencing rule added (§2.4, §7.2, §10 phase 1) | `.github/workflows/release.yml:1155-1315` (`publish-ios`, `THEUTH_IOS_CLOUD_SIGN=1`) builds and uploads on every `v*` tag; enabling Push Notifications on App ID `io.theuth.ios` in Apple Developer Portal MUST precede committing `aps-environment` to `desktop_iOS.entitlements`, or `publish-ios` CI breaks |

## Changes since v0

| # | What changed | Why |
|---|---|---|
| C1 | The token is registered with an RPC (`device_push_register`), not a tail on the `IK` message-1 payload (§0.4, §4.2) | The engine still refuses any msg1 payload longer than one byte (`link/src/conn.rs:148-151`), so a v0 device would be refused by every engine that predates push, and the device cannot learn the engine's version before msg1 (`SessionHello` is msg2). Meanwhile every link conn dispatches through its own `RpcPeer` (`conn.rs:486`, `:767-771`); one new field ties a call to the device's Noise static |
| C2 | Tokens live in the replicated `devices` table of `link.sqlite`, not `devices.yaml` (§6.1) | 69 decision 3: `devices.yaml` is unconditionally deleted on boot (`link/src/devices.rs:24-43`); revoke sets `revoked_ms` (`store.rs:205-211`) and rows delete via `Op::DeleteDevice` / `Op::Purge` |
| C3 | The trigger is the roster's per-episode alert (155 §7), not raw `TurnFinished`/`ApprovalRequested` with a hand-kept subagent set (§0.3, §6.4) | 155 D6 built the engine-side "should this alert" rule: needs-you and finished classes, an episode id, a 2 s settle delay (`roster/src/alert.rs`, `config.rs:31,46`). The bridge broadcast v0 subscribed to is gone (`wire::RuntimeWire::wire_feed`, `wire/src/lib.rs:402,477,564-566`) |
| C4 | Pushes go out on `mesh_uplink` when connected, else fall back to engine `uplink` (§0.11, §6.3) | 69 decisions 2 and 4 added the hub's mesh uplink (`link/src/mesh_uplink.rs:1-14`); 224 §16.12 phone-only cloud nodes leave `mesh_uplink` as `None` (`follow.rs:168-170`) and serve on engine `uplink` |
| C5 | Android is a target: FCM HTTP v1 to Firebase Installation IDs, notification messages, channels; UnifiedPush for phones without Google Play services (§0.6, §4.6–4.7, §7.3–7.5) | Asked for. §13 open 4 of v0 is closed |
| C6 | The PUSH frame carries a versioned **record** with separate `event`, `family`, `app` and `flags` fields; a `tag` echoes back (§4.3) | v0 used one byte called `kind` for two things: the notification kind in the frame (§4.1) and the token family in the row (§6.1). The `app` field routes a self-built app's tokens to the self-hoster's own key and the published app's tokens upstream |
| C7 | Upstream is a contract, `POST /push/v1`: versioned path, binary record, signed by a self-generated relay key, open by default with a registered-only switch, per-caller/IP/token limits, a status table, `GET /push/v1` discovery, chaining with a hop limit (§4.4) | v0 had "forward the same bytes to `/push`, no auth" and returned nothing useful downstream. v0 open 5 is revisited |
| C8 | Dead tokens come back down: upstream `410` → relay `PUSH_GONE` frame → engine clears the row (§4.1, §6.5) | v0 decided "the harness does not learn" and left a dead token until the phone's next launch; FCM additionally expires registrations inactive for 270 days ([Manage registrations](https://firebase.google.com/docs/cloud-messaging/manage-tokens)) |
| C9 | Capabilities ride the NK payloads both ways (relay caps in msg1, engine caps in msg2) instead of an unauthenticated plaintext trailer (§4.1) | Both payloads are empty today and the receivers already discard them (`relay/src/relay.rs:402,428-429`; `link/src/uplink.rs:190-191`), so old peers ignore the byte; msg1's payload is encrypted to the engine static |
| C10 | The relay signs with `aws-lc-rs` (ES256, RS256, Ed25519), not `p256` (§5.4) | `aws-lc-rs` is already in the relay's graph through `rustls[aws-lc-rs]` (`relay/Cargo.toml:39`) and the Dockerfile already installs its build deps (`deploy/relay/Dockerfile:49`); RS256 is needed for the Google OAuth assertion |
| C11 | `--apns-sandbox` is gone; the record's `flags` bit 0 picks the APNs host per push (§4.5) | One `.p8` key signs for both environments, and a relay serving debug and TestFlight installs at once needs both |
| C12 | The event set is *Response ready*, *Needs you*, *Turn failed*; a cancelled turn does not push (§4.3) | "Needs you" covers approvals, asks, secrets, decisions, reviews and plugin cards (155 §7.2 class `NeedsYou`), which closes v0 open 2. A cancel is the user's own act |
| C13 | The upstream's per-IP limit keys on a configured proxy depth (`--proxy-hops`), not the first `X-Forwarded-For` hop (§5.1, §9) | `client_ip` takes the first XFF hop (`relay/src/main.rs:265-271`). Behind a proxy that appends, the client sets that hop itself [INFERENCE: haproxy-ingress appends by default] |

## 0. Decisions in one screen

1. **A push service is the only wake-up on both phones for remote engines.** iOS
   suspends the process seconds after it leaves the screen. `beginBackgroundTask`
   buys about 30 s and is already used in two places: `desktop/src/lib.rs:254-295`
   (`mobile::background`, keeping remote WS connections alive across brief switches)
   and `desktop/src/ios_engine.rs:2767-2829` (`on_did_enter_background`, running
   `agent::suspend_engine` with `SUSPEND_TIMEOUT = 20 s` / `drain_secs = 10` and
   closing the loopback TCP listener per TN2277 before iOS reclaims it). iOS now
   embeds a slim 14-plugin loopback engine (`hasLocal() === true`, `127.0.0.1:0`)
   with **no** `link`, `roster`, `mesh`, or relay uplink: it freezes in the
   background and cannot send remote pushes. Apple's other background strategies
   are either system-scheduled, transfer-only or a push
   ([Choosing Background Strategies](https://developer.apple.com/documentation/backgroundtasks/choosing-background-strategies-for-your-app)).
   Android keeps a backgrounded process alive longer, but Doze defers its network
   until a high-priority FCM message wakes it
   ([message priority](https://firebase.google.com/docs/cloud-messaging/android-message-priority)).
   Rejected: VoIP/audio/location modes; a persistent socket held by an Android
   foreground service (battery cost and a declared service type for no gain); Web Push in WKWebView.
2. **The push carries nothing.** The title is `theuth` and the body is one of three
   fixed strings, chosen by an event byte. There is no session id, no title and no
   text. This holds on every family: APNs alert, FCM notification message,
   UnifiedPush (encrypted, but the plaintext is still only the event byte). A tap
   opens the app and the existing foreground path reconnects, reloads, and when the
   phone was left on `LOCAL` or another engine, scans paired engines' pending alerts
   to auto-switch if exactly one has a fresh unread alert (§8.4).
3. **The engine decides with the 155 alert, once per episode.** The roster already
   computes `Alert { id, class, why, at_ms }` per attention item, with a 2 s settle
   delay so a self-resolving ask never alerts (`roster/src/alert.rs:31-80`,
   `config.rs:31,46`). rpc-compose, which composes roster and link, forwards each new
   alert to link (§6.4). Link pushes once per `alert.id`. Subagents never produce a
   `finished` item, so v0's hand-kept children set goes away.
4. **The token is registered with an RPC bound to the device's Noise static.**
   `RpcPeer` gains `device: Option<[u8; 32]>`, set from the authenticated static
   when a session conn opens (`conn.rs:486`). `device_push_register` reads it, and
   MUST NEVER be added to `SETTINGS_FORWARDABLE` (`rpc_machines.rs:68-107`). An
   engine without the method answers "method not found" and the phone keeps local
   notifications, so no version negotiation is needed. The token is stored in new
   nullable columns of the replicated `devices` table (`0002_device_push.sql`).
5. **Push to every registered token, always; the OS hides it in the foreground;
   local notifications retire per active engine.** A suspended iOS socket can look
   open for up to 45 s (relay ping 30 s + pong 15 s, `relay.rs:27-28`), so "only
   when offline" loses exactly the events that matter.
   - iOS does not show a remote notification while its app is in the foreground
     unless a `willPresent` delegate says so; we install none.
   - Android gets an FCM *data* message (2026-12: was a notification message).
     `TheuthMessagingService.onMessageReceived` posts the notification itself with
     the fixed title and body, the `needs_you` / `turns` channel, a tap intent that
     carries `session` / `turn` / `attention` / `engine` / `category`, and the same
     "Call me" (`needs_you`) and "Read aloud" (`response_ready`) actions as iOS.
     It posts nothing while the app is in the foreground, so a foreground push is
     silent. Risk: FCM may deprioritize high-priority messages that end without a
     notification; only foreground arrivals do.
   - Local `os-notify.ts` `notifyIfHidden` (`notify.ts` is now the 217 status-bar notice helper)
     retires **per active engine** (`isMobile && active !== LOCAL &&
     pushState[active]?.relay_push === true` with `reg` set), NOT globally on iOS.
     That keeps local notifications working for iOS `LOCAL` (during its ≤ 20 s
     suspend drain) and for any remote engine whose relay lacks push support, while
     preventing duplicates on push-enabled remote engines (on iOS during the grace
     window, and on Android for as long as the WebView runs).
6. **Token families (`1` APNs, `2` FCM built now; `3` UnifiedPush reserved).**
   - `1` APNs and `2` FCM (Firebase Installation ID): sent by a relay that holds the
     publisher's credential (owned by the operator on `relay.theuth.io`).
   - `3` UnifiedPush: reserved in the wire format and schema for a future phase (for
     phones without Google Play services). **Not built now** (owner decision 2026-12-01:
     Android ships Play-only first as `io.theuth.android`, no `foss` flavor, no
     UnifiedPush sender or connector in this build).
7. **A relay is a set of routes `(family, app) → sender`, else upstream, else drop.**
   - Apple only accepts pushes signed by the team that published the bundle id, and
     FCM only from the Firebase project the app registered with. So one published
     app means one upstream for every self-hosted relay (the Matrix Sygnal / ntfy /
     Nextcloud shape).
   - The record names the app. A self-hoster with their own build configures their
     own key for their own bundle id/package and still forwards the official app's
     tokens upstream. Mixed fleets work.
8. **Upstream is `POST /push/v1`, signed, served `--push-serve open` on `relay.theuth.io`, switchable to registered-only.**
   - Every request is signed with the forwarding relay's Ed25519 key. The key is
     self-generated, so there is zero config and nothing to register.
   - `relay.theuth.io` runs `--push-serve open` (owner decision 2026-12-01). It
     rate-limits per caller key, per source IP and per token, and suspends callers
     whose tokens are mostly dead.
   - The operator can require listed keys (`--push-serve registered`) without a
     protocol change, and every downstream relay already signs (§4.4).
9. **Dead tokens flow back.** A `410` from upstream, or a gone/bad-token answer
   from a local sender, becomes a `PUSH_GONE` frame to the engine, which clears the
   row. A relay that forges `PUSH_GONE` can only stop pushes, which it can already
   do by dropping frames.
10. **Capabilities are in the NK payloads.** The relay's msg1 payload is
    `caps:u8` (bit 0: accepts `PUSH`); the engine's msg2 payload is `caps:u8`
    (bit 0: accepts `PUSH_GONE`). Both are empty and discarded today, so old peers
    are unaffected. No `PUSH` reaches an old relay, which would close the uplink
    (`relay.rs:365`), and no `PUSH_GONE` reaches an old engine, which would drop it
    (`uplink.rs:264`).
11. **The engine that serves the device sends, preferring `mesh_uplink` and falling
    back to engine `uplink`.** A token remembers the relay id the device registered
    through (`push_via`). An engine serves rows matching its own engine id always,
    and rows matching the mesh id only while it holds the hub lease. When sending,
    it writes to `mesh_uplink` if connected, else falls back to engine `uplink`.
    That fallback is essential for 224 phone-only cloud nodes (single-node hubs
    paired via `device_pair_claim` that never mint `mesh/device_key`, leaving
    `mesh_uplink` `None` at `follow.rs:168-170`) and for 225 sealed hubs whose
    engine `uplink` is up before `mesh/device_key` is unsealed. Tokens replicate
    with the row, so a new hub can send at once; pushes in the ~30 s of a hub
    failover are lost (69 §0.6).
12. **No Swift; Kotlin only where Android requires it.** iOS registration stays
    objc2 (`class_addMethod` on tao's app delegate). On Android, FID registration
    arrives in `FirebaseMessagingService.onRegistered`, a Kotlin override with no
    Rust route. Both sides live in one in-repo Tauri plugin crate,
    `crates/tauri-plugin-push`, with commands `plugin:push|register`, `unregister`,
    and `status`, and events `push-token` and `push-tapped`.
13. **The relay grows three signers and reuses its existing HTTP stack.**
    - `crates/relay` already depends on `reqwest` (rustls, http2), `serde`,
      `serde_json`, `sha2`, `hmac`, `hex`, `base64` and `rustls[aws-lc-rs]`. Adding
      direct `aws-lc-rs` supplies ES256 (APNs JWT), RS256 (Google OAuth assertion)
      and Ed25519 (upstream signatures).
    - No queue and no retry: APNs and FCM are at-most-once to us, and the next
      event is the retry.


## 1. Why

31 §8.2 stops at the 30 s grace period. Its line at `31-link.md:850-853` says "No push
service: APNs via the relay would need the relay to see something; it cannot." The
second half is wrong: the relay needs to see a *token*, an *app id* and an *event
byte*, and it can carry all three without seeing the traffic. 31 §15 (`:1192`) adds
"the relay cannot know when to push"; it doesn't need to, because the engine tells it.
The use is the one 31 was built for: send a message from the phone, pocket it, get
told when the answer or a question is waiting. Today that works only if the answer
arrives within about 30 s on iOS. On Android there is no shell at all yet.

130 (`130-companion.md:30,136,634-637,1006`) and 134 (`:310-311`) defer phone push to
"W5, a separate design". This is that design. 67's escalations
(`67-loose-ends.md:25`) need nothing extra: an escalation is an attention item whose
alert class is `NeedsYou`.

The constraint is the platform owners'. Pushes to the store build of
`io.theuth.ios` can only be signed with the publisher's key. Pushes to the Play
build of `io.theuth.android` can only go through the publisher's Firebase project.
"Anyone can run a relay" therefore cannot mean "anyone can push". It means any
relay can *forward* to the one that can, and the forwarded bytes must be worthless
to read (§0.2, §9).

## 2. Facts relied on (recon 2026-12-01, HEAD `fc1e75f57`; "v0 cited …" / "v2 cited …" marks an anchor that moved)

### 2.1 Relay (`crates/relay`)

- **Frame ops are unchanged.** Uplink frame `op:u8 · conn:u32 LE · payload`; ops
  `HELLO 0x00`, `OPEN 0x01`, `DATA 0x02`, `CLOSE 0x03`, `PRESENCE 0x04`
  (`frame.rs:10-18`); `MAX_PAYLOAD 65_535` (`:21`). `0x05` and `0x06` are free; no
  other design claims them (184's "frames" are mesh-protocol frames, not relay ops).
  Close reason `HUB_MOVED = 5` (`frame.rs:41`).
- **An unknown op still closes the uplink.** The uplink read loop (`relay.rs:345-373`)
  handles `DATA` and `CLOSE` and closes with `PROTOCOL` on any other op (`:365`).
  The engine is just as strict in the other direction (`link/src/uplink.rs:278`,
  `mesh_uplink.rs:302`; v2 cited `264`/`276`).
- **NK HELLO carries no capabilities.**
  - Relay side: `hello()` (`relay.rs:384-445`) writes msg1 with an empty payload
    (`:402`, buffer 128 bytes). It accepts msg2 when it reads and finishes the
    handshake, and discards msg2's payload (`:428-430`).
  - Engine side: it reads msg1, ignores the payload, and replies with an empty
    payload (`uplink.rs:190-191`, `mesh_uplink.rs:213-214`; v2 cited `204-205`).
  - Prologue `theuth-link-1` + id; `Noise_NK_25519_AESGCM_SHA256` (`relay.rs:24-25`).
  - **v0's "trailer after the Noise message" is replaced by these payloads (C9).**
- **Per-uplink state is unchanged.** `Uplink { tx, conns, next, gone }`
  (`relay.rs:101-106`); nothing is retained past NK. `Relay { uplinks, parked,
  buckets, metrics, max_conns, shutdown }` (`:151-162`) has no static key of its own
  (NK's initiator is anonymous).
- **CLI & routes.** `Cli` (`main.rs:43-77`) carries `THEUTH_DO_OAUTH_*` (`:66-76`)
  alongside `THEUTH_RELAY_COOKIE_SECRET` (`:63`). `App` (`:81-87`) carries `relay`,
  `web`, `oauth`, and `claims`. The router (`:140-148`) serves `/h/{id}`, `/healthz`,
  `/metrics`, merges `oauth_do::routes()` (`/oauth/digitalocean/*`) and
  `claim::routes()` (`/claim/{id}`), and falls back to `web::pages`, plus the second
  listener for `--site` (`:158-162`).
- **Rate limit and client IP.**
  - Per-IP bucket: `relay.allow(ip)`, 10/s, burst 30 (`relay.rs:32-33,178`), called
    on the WS upgrade (`main.rs:219`), DigitalOcean OAuth (`oauth_do.rs:380`, v2
    cited `:244`) and claim routes (`claim.rs:94`).
  - `client_ip` takes the **first** `X-Forwarded-For` hop, else the peer
    (`main.rs:265-271`). That is spoofable behind an appending proxy (C13); fixing
    it with `--proxy-hops` fixes WS, OAuth, claim and `/push/v1` together.
- **Timers.**
  - Relay: `PING_EVERY 30 s`, `PONG_TIMEOUT 15 s`, `DEVICE_IDLE 600 s`
    (`relay.rs:27-29`), so §0.5's 45 s still holds (also 31 §7.8, `31-link.md:802`).
  - The engine pings its uplinks every 20 s with a 10 s pong timeout using
    non-blocking `out.try_send(Message::Ping(...))` (`470ee3634`, `uplink.rs:54-56,
    209-228`, `mesh_uplink.rs:45-46, 242-253`).
- **`/metrics` is plain `name value` lines.** `render_metrics()` (`relay.rs:207`) emits
  `sockets uplinks conns parked frames_total bytes_total close_reason_0..5
  rate_limited cookie_rejected`.
- **Deps.**
  - `crates/relay/Cargo.toml` already depends on `reqwest = { workspace = true }`
    (`:34`), `serde` (`:35`), `serde_json` (`:36`), `sha2` (`:30`), `hmac` (`:31`),
    `hex` (`:32`), `base64` (`:24`) and `rustls[aws-lc-rs]` (`:39`).
    `oauth_do.rs:163-165` (v2 cited `:105`) already installs
    `rustls::crypto::aws_lc_rs::default_provider()` in `DoOauth::new`.
  - Root `Cargo.toml` pins `reqwest` (`rustls json form query http2 stream`),
    `serde_yaml = "0.9"` (`:241`) and workspace license `GPL-3.0-or-later`.
    `aws-lc-rs 1.19.0` is already in `Cargo.lock` and passes `deny.toml`; adding
    direct `aws-lc-rs = "1"` (and `serde_yaml = { workspace = true }` for
    `--push-callers`) in `crates/relay/Cargo.toml` needs no root `Cargo.toml` edit.
- **Docker.**
  - `deploy/relay/Dockerfile` builds `-p relay` musl-static `FROM scratch` (`:66`).
    It installs `ca-certificates` alongside `cmake`/`perl` (`:49`), copies
    `/etc/ssl/certs/ca-certificates.crt` (`:70`) and sets `ENV
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt` (`:71`).
  - It rewrites the workspace to `members = ["crates/relay", "crates/platform"]` and
    drops `[patch.crates-io]` (`:54-55`). **New relay deps must be crates.io crates
    or `platform`.**
- **Production deploy — DigitalOcean droplet (`deploy/do/`, changed since v2).**
  - Production `relay`, `iroh-relay`, `tunzip-site`, and `share-edge` now run under
    Docker Compose on a DigitalOcean droplet (`deploy/do/host/compose.yaml`, deployed
    by `deploy/do/scripts/deploy.sh`, documented in `deploy/do/README.md`).
  - Traffic path (`haproxy.cfg:25,36-37`, `Caddyfile:18-24,40-43`): HAProxy
    (`172.30.0.10`) runs `mode tcp` and passes SNI `relay.theuth.io`/`app.theuth.io`
    to Caddy (`172.30.0.11`) with `send-proxy-v2`; Caddy terminates TLS and
    `reverse_proxy`s to `relay` (`172.30.0.12:8787`), appending **one**
    `X-Forwarded-For` hop → `--proxy-hops 1` on the droplet.
  - `relay` uses `*hardening` (`user: "65532:65532"`, `read_only: true`,
    `cap_drop: [ALL]`, `no-new-privileges:true`, `compose.yaml:15-20,68-84`).
    Persistent host secrets live under `/srv/theuth/secrets/` (mode `0400`, owner
    `65532:65532`, matching `tunzip-dns.json` at `deploy.sh:71-73`), mounted
    read-only. `deploy.sh` writes `/srv/theuth/app/.env` (`umask 077`) from
    `deploy/do/host/.env.example` + caller environment variables.
  - `deploy/relay/k8s` is **rollback-only** and is not modified for push.
- **Self-hosted compose.**
  - `deploy/relay/compose.yaml` runs `relay` with `--listen 0.0.0.0:8787 --web /web`,
    `THEUTH_RELAY_COOKIE_SECRET` and `THEUTH_DO_OAUTH_*` (`:26-29`), behind Caddy
    (1 hop → `--proxy-hops 1` optional) and beside `iroh-relay`.

### 2.2 Link plugin (`crates/link`) and cross-cutting engine rules (224–228)

- **The device registry is a replicated sqlite table.**
  - It lives in `<data_dir>/link.sqlite` (`store.rs:22`), with schema in
    `crates/link/migrations/0001_link.sql:12-29` (`devices(id, name, platform,
    static_pub, paired_ms, last_seen_ms, revoked_ms, hlc)`, 69 decision 3; SELECT
    at `store.rs:138-141`). The next migration is `0002_device_push.sql`.
  - `Row { id, key, name, platform, paired_at_ms, last_seen_ms, revoked_ms }`
    (`devices.rs:47-62`). Revoke is `Op::Revoke` (`store.rs:48-53,209-215`). Rows
    delete via `Op::DeleteDevice` (`store.rs:74,250-255`; `Devices::delete` at
    `devices.rs:245-258` revokes first then deletes) and `Op::Purge`
    (`store.rs:77-80,256-266`, run every 3 s at `follow.rs:252-262`, purging rows
    revoked ≥ `REVOKED_TTL_MS` = 30 d, `devices.rs:22`). Clearing `push_*` inside
    `Op::Revoke` covers `device_revoke`, `device_delete`, and `ResetDevices`.
  - `devices.yaml` is unconditionally deleted at boot (`remove_legacy`,
    `devices.rs:30-43`, called at `link/src/lib.rs:586`). Other engines re-read the
    table every `REFRESH_EVERY` = 3 s (`follow.rs:34`). At most 16 devices per engine
    (`types.rs:23,34`).
- **`platform` comes from `PairHello.platform`.** `PairHello { name, platform, pending }`,
  which tolerates unknown fields (`conn.rs:44-55`). Values include `theuth`
  (engine-to-engine rows, `types.rs:87`) and now `android` alongside `ios`.
- **The `IK` responder is `respond()` (`conn.rs:133`, v2 cited `:128`).**
  - The msg1 payload is `[] → 0`, `[mode] → mode`, anything longer → `None`
    (refused, `:153-157`). Modes: `0` API (`:516`), `1` ACP (`:517`), `2` guest
    (`:158`), and `3` remote desktop tunnel (`656be3fcf`, `:521-524`). The phone
    sends an empty payload (`desktop/ui/src/link/transport.ts:238-240`).
  - An unknown static that completes `IK` is a **guest** (`Handshake::Guest`,
    `conn.rs:177`, handled `:466-502`). Guests get `GUEST_METHODS` only, a 10/min
    handshake bucket, and 5 s to join a document.
  - Message 2 is `SessionHello { name, version }` (`conn.rs:65-68`).
- **Dispatch.**
  - Mode 0 runs `run_api` (`conn.rs:538`, called `:516`; v2 cited `:477`/`:459`). It
    opens `RpcPeer::open_remote()` with **no device key** (`:547`, v2 cited `:486`)
    and dispatches `raw_json_request` on a per-conn clone of `Methods` whose
    extensions carry that peer (`peer_methods`, `:1109`, v2 cited `:767-771`), with
    `Reassembler::with_limit(MAX_AUTH_MSG)` (`:227,557`) and `MAX_AUTH_INFLIGHT = 64`
    (`:231,556`, `470ee3634`).
  - `RpcPeer { id, closed, remote, guest, internal }` (`rpc-core/src/peer.rs:14-21`,
    `open_remote` `:118`). Six other crates call `RpcPeer::open_remote()` (`share`,
    `cells`, `plugins`, `rpc-compose`, `theuth`), so we keep `open_remote()`
    unchanged (`device: None`) and add `RpcPeer::open_remote_device(device: [u8; 32])`
    for `conn.rs:547`.
- **Two uplinks — and 224/225/226/228 interactions.**
  - The engine uplink (`uplink.rs`, `OUT_QUEUE 4096` `:44,161`) and, on the hub-lease
    holder when `mesh/device_key` exists, the mesh uplink at `/h/<mesh device id>`
    (`mesh_uplink.rs:1-14`, `OUT_QUEUE 4096` `:40,184`), with `State.conns` and
    `State.mesh_conns`. `pub enum Uplink { Engine, Mesh }` (`conn.rs:338`, v2 cited
    `:281`); `mark_online(c, key, uplink)` (`:1016`, v2 cited `:674`); `State`
    (`state.rs:75-103`) holds no writer handle yet; `State::online(key)` covers both
    maps (`state.rs:150-152`).
  - **224 phone-only cloud nodes (224 §16.12):** run a single-node mesh (hub) yet
    pair via `device_pair_claim` against the **engine identity** and never mint
    `mesh/device_key`, so `mesh_uplink` is `None` (`follow.rs:168-170`) and ONLY the
    engine `uplink` is up.
  - **225 sealed vault:** `SecretsPlugin::start` defers `SECRETS_ACTOR` until unseal
    while `LinkPlugin::start` (`link/src/lib.rs:578-669`) starts immediately.
    Because `link/identity` and `link.sqlite` are unencrypted, a sealed phone-only
    cloud node keeps engine `uplink` + push tokens readable; a sealed mesh hub waits
    for unseal before `mesh_uplink` comes up (`mesh/device_key` is in the vault;
    `follow.rs:158-167` retries every 30 s).
  - **226 lean engines:** `crates/theuth/src/subsystems.rs` leaves `link` and
    `roster` ungated on all desktop/CLI/cloud engines.
  - **227 per-machine settings:** `SETTINGS_FORWARDABLE`
    (`crates/agent/src/rpc_machines.rs:70-120+`) forwards machine-tab calls as an
    internal peer (`peer.device() == None`) and 227 §2 forbids forwarding credentials,
    tokens or device mutations. `device_push_register` MUST NEVER be listed there
    (nor `link_set_push`, matching `link_enable`).
  - **228 private relay bridge:** `theuth-relay` (`link.relay`) is separate from
    `iroh-relay` (`mesh.relay` / `mesh.private_relay`), and LAN-only engines never
    hold the public hub lease (`228-private-relay-bridge.md:11-16,248`), so pushes
    always originate from the public-homed hub on `link.relay` with no extra bridge
    wiring.
- **`frame(op, conn, payload) -> Message`** (`uplink.rs:59-65`).
- **`SetDispatch { methods, acp }`** (`types.rs:311-316`) is sent from
  `rpc-compose/src/bootstrap.rs:118-132`, which looks up `link::LINK_ACTOR` and
  `tell`s it. It is the one place that holds both rpc's runtime and link.
- **Revoke and delete.** `impl Message<Revoke>` (`lib.rs:392-419`), `DeleteDevice`
  (`:421-446`), and `ResetDevices` (`:450-490`).
- **UI shapes & events.** `Device { id, name, platform, paired_at_ms, last_seen_ms, online }`
  (`types.rs:43-56`); `DeviceInfo { …, revoked }` (`:82-97`); `LinkStatus { …,
  devices, mesh }` (`:129-147`). `LinkEvent` (`:153-198`) declares
  `const DROP = &["LinkPairing"]` (`:204`, 216 §7.3) — push tokens must never appear
  in `DeviceInfo` or `LinkEvent`.
  - `crates/link/Cargo.toml:9-46` already includes `sha2`, `hmac`, `hex`, `zeroize`
    and `reqwest`; still no `roster` dependency.
  - The link/device RPC methods live in `crates/nodes/src/rpc.rs` (`NetworkApi`,
    owner audience, `:16-143`, including `device_delete` `:54-55`,
    `device_pair_claim` `:69-70`, and recent `mesh_set_name` / `mesh_set_class` /
    `mesh_force_hub` `:102-109`). Adding `device_push_register` and `link_set_push`
    requires regenerating schemars TS bindings (`ui/src/rpc/bindings/client.ts`,
    `method.nodes.*.ts`) and OpenRPC wire snapshots (`crates/theuth/tests/fixtures/wire/`)
    via `just wire-schema-accept` + `just ts-desktop` (additive-only).

### 2.3 Events and alerts

- **Agent, tools, harness, and webhook events.**
  - `AgentEvent::TurnFinished { session, turn, stop_reason, usage, context }` still
    has no `parent`. 230 harness sessions (Claude Code, Codex, OMP, Antigravity)
    emit the same `TurnFinished` and approval/ask events, so they flow into
    `roster::attention` with no special push code.
  - `ApprovalRequested` (`tools/src/approval.rs`) carries `human_only` (210) and
    `always_ask` / `always_ask_why` (219); both flow into `AttentionKind::Approval`
    → `NeedsYou`.
  - `AskRequested` (`tools/src/ask.rs`) and `SecretsEvent::Requested`
    (`secrets/src/lib.rs:331-356`) exist, plus `SecretsEvent::UnlockRequested`
    (`ExternalUnlockRequested`, `:372-384`, 221) and `UnlockResolved` (`:386-392`).
    Open unlock requests are already queryable via `secrets::GetExternals`
    (`secrets/src/connections.rs:612`) → `Externals::unlock_requests()`
    (`secrets/src/external.rs:626`, returning `Vec<UnlockRequestView>`).
  - 231 webhook events (`231-webhook-events.md:85`) file attention cards for
    unapproved endpoint files; these ride `roster::attention` automatically.
- **The event broadcast** is `wire::RuntimeWire::wire_feed() ->
  broadcast::Sender<Arc<WireFrame>>`, capacity 1024 (`wire/src/lib.rs`).
- **The alert (155 §7, built).**
  - `AttentionItem.alert: Option<Alert>` (`roster/src/attention.rs`);
    `Alert { id: "<item id>@<at_ms>", class: NeedsYou | Finished, why, at_ms }`
    (`roster/src/alert.rs:31-41`).
  - `class_of` (`alert.rs:48-80`) maps Approval, Decision, Hire, Blocked, Review,
    Handoff, Secret, Ask, Home, ContactFirst, Resume, paused Budget and
    `K::Plugin => own("plugin:")` (`:76`, `NeedsYou`; `plugin-notify:` returns `None`)
    to `NeedsYou`, and `finished:*` to `Finished`.
  - A `finished` item exists only for root/desk sessions (`StopOutcome`: `Failed`,
    `TimedOut`, `Cancelled`, `Finished`; `alert.rs:115-134`).
  - The alert appears only once the item has survived `roster.alert_delay_ms` (2000).
  - `AttentionChanged { …, alerts_changed }` (`attention.rs:508-536`) carries items
    with `alert: None`. The alerts come from `ask(ListAttention)` (`:627`, served
    from `Attention`'s cached snapshot at `:3218`).
- **Attention state at `fc1e75f57` (§6.4, §10 phase 3, §13):**
  1. **Already fixed since v2 (`1380fd246`):** `Message<RegisterSource>`
     (`roster/src/attention.rs:3506-3513`) now calls
     `self.schedule_gather(ctx.actor_ref().clone(), None)` immediately, and gathering
     runs off-mailbox in `gather_snapshot()` (`:1756`).
  2. **Still needed in Phase 3:** `Attention::spawn` (`attention.rs:2343-2351`) still
     does **not** subscribe to `SecretsEvent` (causing up to a 60 s `RescoreTick`
     delay for `SecretsEvent::Requested` / `UnlockRequested` / `UnlockResolved`).
     Phase 3 adds the subscription.
  3. **Still needed in Phase 3:** 221 `SecretsEvent::UnlockRequested` (Bitwarden /
     external vault locked during a tool call) is not yet queried in
     `gather_snapshot()` (`attention.rs:1756-1870`). Phase 3 queries
     `secrets_actor.ask(secrets::GetExternals).await?.unlock_requests()` alongside
     `secrets::ListRequests` and maps each pending `UnlockRequestView` to an
     `AttentionKind::Secret` item with id `secret:unlock:<id>` → `NeedsYou` (never
     including secret values; `roster` already depends on `secrets` at
     `crates/roster/Cargo.toml:24`, so `crates/secrets` needs no edits).
  4. **Deferred (owner decision 2026-12-01):** 225 `UnsealPrompt` (`vault_peer_ask`
     with `auto=false`) stays deferred until the post-foundation notification pass
     (§13 open 12). 224 `CloudEvent` stays excluded from `roster::attention`.
- **`link` does not depend on `roster`** (`link/Cargo.toml:9-46`). `rpc-compose`
  depends on both (`rpc-compose/Cargo.toml:28,35`).

### 2.4 Phone shells (`crates/desktop`)

- **Plugins.**
  - Shared: opener and notification (`lib.rs:81-82`).
  - Mobile: barcode-scanner, deep-link, haptics and `tauri-plugin-ink` (`lib.rs:134-139`;
    `Cargo.toml:68-72`). On iOS, `lib.rs:140-141` manages `IosEngine::new()` and
    `.setup` starts `ios_engine::init(app.handle())` (`:188-189`). Mobile commands
    (`:143-186`) include `connection`, `page_put`/`page_drop`, `wb_capture`, and
    iOS-only `ios_auth::*`, `ios_webview::*`, `apple_tile::wb_capture`,
    `ios_keyboard::hardware_keyboard_connected`.
  - Mobile emits hyphenated lowercase Tauri events (`ios-engine-ready`,
    `auth-browser-dismissed`, `hardware-keyboard`). `tauri-plugin-push` follows this
    convention (`push-token`, `push-tapped`).
- **Embedded on-device iOS engine (`3201514e8`) & TN2277 (`986416f11`).**
  - `hasLocal()` is `true` on iOS (`ui/src/link/engines.ts:168-169`, boots into
    `LOCAL` "This iPhone"). `ios_engine.rs` runs a slim 14-plugin loopback engine on
    `127.0.0.1:0` with no `link`, `roster`, `mesh`, or relay uplink, so it cannot
    send remote pushes.
  - **Two independent `UIBackgroundTask`s:**
    1. `lib.rs:238-256` (`on_event`) maps `Suspended | Focused(false)` →
       `background::hold()` and `Resumed | Focused(true)` → `release()`
       (`mod background` at `lib.rs:267-307`; stale comment at `:261-265`, non-iOS
       mobile `on_event` no-op at `:258-259`).
    2. `ios_engine.rs:2767-2829` (`on_did_enter_background`, `SUSPEND_TIMEOUT = 20 s`
       at `:73`) suspends the loopback engine and closes its listener per TN2277;
       `on_resume` (`:2831`) rebinds and emits `ios-engine-ready` (`:109`).
- **iOS bindings.** `objc2 0.6`, `block2 0.6`, `objc2-ui-kit 0.3`, `objc2-foundation`,
  `objc2-web-kit` plus ~40 embedded iOS engine crates (`Cargo.toml:112-162`). No
  `objc2-user-notifications` in `crates/desktop` (lives in `crates/tauri-plugin-push`
  if needed, or uses `UNUserNotificationCenter` via `objc2::msg_send!` /
  `objc2-user-notifications`).
- **Native source & packaging.**
  - `gen/apple/Sources/desktop/main.mm` is the only native source; Xcode project is
    committed (`scripts/package-ios.sh:10`: "Do not `tauri ios init` over it").
  - `gen/apple/desktop_iOS/desktop_iOS.entitlements:1-10` holds only
    `associated-domains = applinks:relay.theuth.io`; **no `aps-environment`**.
  - Bundle `io.theuth.ios`, team `8H548FVL95`; `tauri.ios.conf.json:10` says iOS
    17.4, `project.yml:5` says 17.0.
  - `.github/workflows/release.yml:1402,1456` (`publish-ios`,
    `THEUTH_IOS_CLOUD_SIGN=1`) uploads an IPA on every `v*` tag. **Hard CI rule:**
    do NOT commit `aps-environment` to `desktop_iOS.entitlements` during the build;
    the owner enables Push Notifications on App ID `io.theuth.ios` first and then
    adds the one-line key (§7.2, `docs/push-setup.md`).
- **Android: still none.**
  - No `gen/android`, no `tauri.android.conf.json`, no `scripts/package-android.sh`.
  - `ui/src/lib/platform.ts:4-18`: `Container` is still
    `'macos' | 'linux' | 'windows' | 'ios' | 'web'`. `/Linux/` is tested at `:15`
    and `navigator.maxTouchPoints > 1` at `:17`, so `/Android/` must precede both.
  - `hasLocal()` is `false` on Android (`engines.ts:168-169`). `tauri-plugin-ink`
    (`Cargo.toml:72`, `capabilities/mobile.json:18`) is `#[cfg(target_os = "ios")]`-gated
    in `crates/tauri-plugin-ink/src/mobile.rs:7-20` (no-op on Android), as are all
    `ios_*.rs` / `apple_*.rs` modules and `wb_capture` (`lib.rs:63-68,184-185`).
  - Pinch-zoom (`16740661a`, `ui/src/lib/ios-zoom-guard.ts`, `pinch-zoom.tsx`) is
    intentionally gated to iOS (`isIosDevice()`) and stays iOS-only.
  - The phone's Noise is WebCrypto X25519 (`ui/src/link/noise.ts:3,30-34`).
- **UI notifications & foreground path.**
  - `ui/src/lib/notify.ts` is the 217 status-bar notice helper; system notifications
    live in `ui/src/lib/os-notify.ts:7-21` (`notifyIfHidden`, `primeNotifications`),
    called from `useTauri()` (`App.tsx:472`, v2 cited `:441`) and `AlertNotifier`
    (`ui/src/lib/alerts.ts:15`, `App.tsx:623`, v2 cited `:592`).
    `cells/store.ts:6,101` and `PublicShareHost.tsx:8,53,57` also call `notifyIfHidden`.
  - `RpcClient.#foreground` (`ui/src/rpc/client.ts:360-372`, v2 cited `:344-356`)
    redials or probes; `watchDrops` (`store/connection.ts:78-122`);
    `useForegroundReseed` (`App.tsx:218-228`).
  - `App.tsx:880-894` (v2 cited `:827-843`) opens a `LinkTransport` client for every
    paired remote engine (QR meshes, multi-mesh, 224 cloud nodes).
  - `App.tsx:95` sets `CLIENT_TAG` (`isIos() ? 'ios-main' : 'desktop-main'`; Android
    adds `'android-main'`).
- **Device identity is per mesh.** `getIdentity(meshId?)` (`ui/src/link/keys.ts`)
  in IDB `link` (`idb.ts`, stores `identity`, `harnesses`).
- **Settings & Link UI (227 + reorg `88c4c0a91`, `4eb993f16`, `1fde9cee9`).**
  - Settings files live at `ui/src/components/settings/`: `registry.ts` (15
    categories including `Network` (`machine, mesh, devices, messaging`), `Compute`
    (`vms`), `Security` (`vault, external-secrets`); `TAB_IDS` at `:38-54` is
    enforced by `registry.test.ts:22-25`), `scope.ts` (`deviceKind()` at `:44-50`),
    `SettingsPage.tsx:169-280`, and `categories/general.tsx:12-16` (`appearance`,
    `app`, `shortcuts`).
  - `Settings › General › App` (`categories/general.tsx:14`) is `scope: 'machine'`
    and requires `documents_status` + `update_status` (holds the `1fde9cee9` update
    channel), so it is hidden on iOS `LOCAL`. Adding a mobile-only `notifications`
    tab with `scope: 'device'` in `categories/general.tsx` + `TAB_IDS` renders it
    under **"This `<device>`"** via `deviceTabs()` (`registry.ts:97`).
  - Settings › Network › Devices (`components/settings/Link.tsx:54-80`): `DevicesTab`
    now gates `<NodeSide />` on `useQuerySupport(['link_status'])` (not
    `if (!hasLocal() || isIos())`, which now lives inside `<Reachable />` at `:312`
    as `bare = !hasLocal() || isIos()`). On iOS `LOCAL` (`link_status` unsupported),
    only "Pair with a mesh" + `<Reachable />` render; when scoped to a paired remote
    engine/hub, `<NodeSide />` (relay disclosure at `:158-162`, `DeviceList` at
    `:236-243`) renders too. `DeviceList.tsx:20` maps `PLATFORM` labels (needs
    `android: 'Android'`).

## 3. Shape

```
 phone                        relay A (self-hosted)            relay B (relay.theuth.io,          Apple / Google
 (iOS or Android)             routes: none                     routes: APNs io.theuth.ios,
                              upstream: B                      FCM io.theuth.android)
 ─────────────                ─────────────────────            ──────────────────────────         ──────────────
 register → token/FID
 RPC device_push_register ──── DATA (Noise, opaque) ──────────────────────────────────▶ engine (hub / cloud node)
                                                                                         devices row: push_* columns
                                                                                         roster alert → rpc-compose → link
                              ◀── PUSH tag·record ─────────────────────────────────── link (relay caps bit 0)
                              no route → POST /push/v1 ───────▶ verify sig, buckets
                                (signed by A's key)              route → APNs / FCM ───────────────▶
                              ◀── 204 / 410 … ─────────────────
                              410 → PUSH_GONE tag·reason ─────────────────────────────▶ link clears the row
 banner "theuth · Response ready" ◀──────────────────────────────────────────────────────────────────────────
 tap → app foregrounds → RpcClient reconnects → reload() [+ auto-switch if 1 engine has fresh alert]

 family 3 (UnifiedPush): engine ── RFC 8030 POST, RFC 8291 body ──▶ the user's push server ──▶ distributor ──▶ app
```

On iOS, the embedded `LOCAL` loopback engine (`127.0.0.1:0`, `ios_engine.rs`) sits outside
this diagram: it has no `link`, `roster`, or relay uplink, freezes when iOS suspends the
app, and relies on local notifications during its ≤ 20 s background drain (§8.2). Remote
pushes originate from paired remote engines, mesh hubs, and 224 phone-only cloud nodes.

Roles: the engine knows *when* (it has the alert and the token). The relay knows
*how* (an Internet route and, on the upstream, the credential). Apple and Google
know *whom* (the token). No party gains what another has.

## 4. Protocol

### 4.1 Relay layer additions (31 §4.2)

**Capabilities** live in the existing NK handshake (`conn = 0`, op `HELLO`):

| message | direction | payload today | payload now |
|---|---|---|---|
| msg1 | relay → engine | empty (`relay.rs:402`) | `caps:u8`. Bit 0: the relay accepts `PUSH`. Set when it has a route or an upstream |
| msg2 | engine → relay | empty (`uplink.rs:191`) | `caps:u8`. Bit 0: the engine accepts `PUSH_GONE` |

The payloads are AEAD-protected under the handshake: msg1's payload is encrypted to
the engine static. A missing byte means `caps = 0`. Unknown bits are ignored.

**Uplink** (engine → relay) and **downlink** (relay → engine), always `conn = 0`:

| op | dir | payload | meaning |
|---|---|---|---|
| `0x05 PUSH` | up | `tag[8] · record` (§4.3) | deliver one notification; fire and forget. Sent only if relay caps bit 0 |
| `0x06 PUSH_GONE` | down | `tag[8] · reason:u8` | the token behind `tag` will never work: `1` unregistered, `2` bad token, `3` wrong app. Sent only if engine caps bit 0 |

- `tag` is chosen by the engine: the first 8 bytes of `SHA-256(device id ‖ token)`.
  The relay holds it only for the life of the send task; nobody keeps state.
- A record the relay cannot parse is counted (`push_rejected`), not closed on. An
  unknown `event` or `family` is dropped and counted, so a newer engine never kills
  an older relay.
- The ops never appear on the device socket (whose ops are `DATA`, `CLOSE` and
  `PRESENCE`).

### 4.2 Registration (replaces v0's channel-layer tail)

New RPCs in `nodes::NetworkApi` (`crates/nodes/src/rpc.rs`), owner audience:

```rust
/// 42 §4.2: register (Some) or clear (None) this device's push target. The caller must be a paired
/// device on a link session (RpcPeer::device()); local sockets, guests and forwarded calls get UNAUTHORIZED.
#[method(name = "device_push_register", with_extensions)]
async fn device_push_register(&self, reg: Option<link::PushRegistration>) -> RpcResult<link::PushState>;

/// 42 §6.4: enable or disable outbound push sending on this engine (persisted as `link.push`, live without restart).
#[method(name = "link_set_push")]
async fn link_set_push(&self, enabled: bool) -> RpcResult<()>;

pub struct PushRegistration {
    pub family: u8,                 // 1 APNs, 2 FCM (FID); 3 UnifiedPush reserved (rejected in v3)
    pub token: String,              // 1: 64 hex; 2: the FID (1..=512 printable ASCII)
    pub app: String,                // bundle id / Android package (1, 2): [A-Za-z0-9._-]{1,155}
    pub sandbox: bool,              // 1 only: a development-signed install
    #[serde(default)]
    pub keys: Option<WebPushKeys>,  // reserved for family 3 (must be None in v3)
}
pub struct PushState {
    pub enabled: bool,       // link.push on this engine
    pub relay_push: bool,    // the active push uplink (mesh_uplink if connected, else engine uplink) has caps bit 0
}
```

- **Binding & 227 non-forwarding.** `RpcPeer` gains `device: Option<[u8; 32]>`,
  `RpcPeer::open_remote_device(device: [u8; 32])`, and `pub fn device(&self) -> Option<[u8; 32]>`.
  `RpcPeer::open_remote()` stays unchanged (`device: None`) so other crates need no
  churn; `conn.rs:547` calls `RpcPeer::open_remote_device(*key)`. Guests, local
  sockets, and forwarded mesh-settings calls leave `device` as `None`.
  `device_push_register` **MUST NEVER** be added to `SETTINGS_FORWARDABLE`
  (`crates/agent/src/rpc_machines.rs:70-120+`): forwarded calls run as an internal
  peer with `peer.device() == None`, and 227 §2 forbids forwarding credentials,
  tokens, or device mutations. This also closes 155's "RpcPeer carries no device id"
  (`155-activity.md:30`).
- **Effect.**
  - The method `ask`s link `SetPush { key, reg }`. Link resolves the row by
    static, sets `push_via` to the id of the uplink the device's live conn is on
    (`State.conns` → engine id, `State.mesh_conns` → mesh id; 224 phone-only cloud
    nodes pair via `device_pair_claim` against the engine identity and therefore land
    on `State.conns` → engine id), and writes the columns (§6.1) only when they
    changed.
  - It returns `PushState`, computing `relay_push` against the uplink that will send
    (`mesh_uplink` when connected, else engine `uplink`, §6.3). The phone shows
    "This relay can't send notifications" when `relay_push` is false.
- **Old engine.** The answer is "method not found": the phone keeps local
  notifications and retries after the next reconnect to an engine whose
  `SessionHello.version` changed.
- **Pairing** (`IKpsk2` and 224 `device_pair_claim`) is unchanged. The first session
  after pairing registers.
- **Validation.**
  - Family 1: 64 hex chars, `keys` absent. Family 2: 1–512 printable ASCII (`0x21..=0x7e`), `keys` absent.
  - Family 3: reserved in wire format; returns `INVALID_PARAMS` ("unifiedpush not supported") until a future phase ships the sender.
  - `app`: `[A-Za-z0-9._-]{1,155}` for families 1 and 2.
  - Anything else → `INVALID_PARAMS`, nothing stored.


### 4.3 The push record (shared by the frame and `/push/v1`)

```
ver      u8          1
event    u8          1 response ready · 2 needs you · 3 turn failed
family   u8          1 APNs · 2 FCM (FID)            (3 never leaves the engine)
flags    u8          bit 0: APNs development environment; bits 1–7 MUST be 0 in v1
app_len  u8 · app    1..=155 bytes, [A-Za-z0-9._-]   APNs topic / FCM restricted_package_name
tok_len  u16 LE · token  1..=512 bytes                APNs: 32 raw bytes; FCM: the FID, ASCII
```

- Maximum 674 bytes. All integers are little-endian, like the frame header.
- A new meaning is a new `ver`, never a reinterpreted field.
- Bodies by event: `1` *Response ready*, `2` *Needs you*, `3` *Turn failed*. Title
  `theuth`.
- Event from alert:
  - `NeedsYou` → 2.
  - `Finished` whose outcome is failed or timed out → 3.
  - `Finished` finished → 1.
  - `Finished` cancelled → no push.

### 4.4 Upstream contract (`/push/v1`)

**Discovery.** `GET /push/v1` returns:

```json
{"versions":[1],"serve":"open","max_hops":3,
 "routes":[{"family":1,"app":"io.theuth.ios","sandbox":true},{"family":2,"app":"io.theuth.android"}]}
```

`serve` is `open` or `registered`. A relay that does not serve answers `404`. A
downstream relay fetches this at start and hourly. It logs once when its upstream
lacks a route it is asked for, and exports `push_upstream_ok 0|1`.

**Request.**

```
POST /push/v1                                   HTTP/2 preferred, TLS required (http:// only to a loopback host)
content-type: application/vnd.theuth.push.v1
theuth-push-key:  <base64url Ed25519 public key of the caller relay>
theuth-push-time: <unix seconds>
theuth-push-hops: <1..=3>                       1 = the relay that received the PUSH frame
theuth-push-sig:  <base64url Ed25519 signature over SIGNED>
body: one record (§4.3)

SIGNED = "theuth-push/1\n" ‖ lowercase(host) ‖ "\n" ‖ time ‖ "\n" ‖ hops ‖ "\n" ‖ SHA-256(body)
```

- The upstream rejects `|now − time| > 300 s`.
- Binding the host means a request signed for one upstream is useless at another.
- Replay inside the window resends the same push to the same token. TLS prevents
  observing it, and the per-token bucket bounds it.

**Caller identity.** The key is self-generated; no registration flow exists.

| source | when |
|---|---|
| `--push-key` / `THEUTH_RELAY_PUSH_KEY` (path or base64url 32-byte seed) | a stable reputation, required to be listed as `registered` |
| `HMAC-SHA256(cookie_secret, "theuth-push-key/1")` as the seed | `--cookie-secret` is set and `--push-key` is not (stable across restarts with zero extra config) |
| random per process, logged once | neither is set. Every restart starts a fresh, unlisted caller |

**Policy on the serving relay** (`--push-serve`):

| mode | who may call |
|---|---|
| `off` (default) | nobody; `/push/v1` is `404` |
| `open` | any valid signature; listed keys get their own quota |
| `registered` | only keys in `--push-callers`; others `403 registration_required` |

`--push-callers` is a YAML file: `- { key: <b64url>, name: acme-relay, per_hour: 20000 }`.
It is re-read on SIGHUP.

**Limits** (defaults on the serving relay; buckets are in memory, evicted after 1 h idle):

| bucket | default | answer |
|---|---|---|
| per caller key (unlisted) | 600/h, burst 60 | `429 caller` |
| per caller key (listed) | its `per_hour`, burst `per_hour/10` | `429 caller` |
| per source IP, all keys (`--proxy-hops`, §5.1) | 1800/h, burst 120 | `429 ip` |
| per token (keyed by SHA-256 of token) | 60/h, burst 10 | `429 token` |
| caller error budget: ≥ 20 sends in the last hour and > 50 % of them gone/bad-token | suspended 1 h | `403 suspended` |
| whole relay | `--push-max-per-sec 200` | `503 overloaded` |

The error budget protects the operator's provider standing. APNs closes connections
sooner on `BadDeviceToken`, and FCM may deny-list noisy senders
([APNs responses](https://developer.apple.com/documentation/usernotifications/handling-notification-responses-from-apns),
[FCM error codes](https://firebase.google.com/docs/reference/fcm/rest/v1/ErrorCode)).

**Responses.** Every status except `204` carries `{"reason":"…"}`. Every `429` and
`503` carries `retry-after`.

| status | reason | meaning | downstream does |
|---|---|---|---|
| `204` | — | the provider accepted it | count `push_sent` |
| `400` | `malformed`, `version` | unparsable record, unknown `ver`, flag bits set | count `push_rejected`; log once/h (version skew or a bug) |
| `401` | `signature`, `clock` | bad signature; skew > 300 s | count; log once/h (`clock` names the skew) |
| `403` | `registration_required`, `blocked`, `suspended` | policy | count; stop forwarding for `retry-after` or 10 min; log the reason once |
| `404` | `no_route` | no sender for `(family, app)` here | count `push_no_route`; skip that route for 1 h |
| `410` | `unregistered`, `bad_token`, `wrong_app` | the token will never work | **`PUSH_GONE`** to the engine (§4.1 reasons 1/2/3) |
| `413` | `too_large` | body over 674 bytes | count |
| `429` | `caller`, `ip`, `token`, `provider` | rate-limited | count; no retry. For `caller`/`ip`, stop forwarding until `retry-after` |
| `502` | `provider` | APNs/FCM 5xx, timeout, or the operator's own credential rejected | count `push_failed`; no retry |
| `503` | `overloaded`, `shutting_down` | the upstream itself | count; stop forwarding until `retry-after` |
| `508` | `loop` | `hops` over `max_hops`, or the caller key is the serving relay's own | count; log once (misconfigured chain) |

**Provider → status mapping** (applied by the relay that holds the credential, and by
a local sender before it sends `PUSH_GONE` itself):

| provider answer | becomes |
|---|---|
| APNs `410 Unregistered`, `410 ExpiredToken` | `410 unregistered` |
| APNs `400 BadDeviceToken` | `410 bad_token` (the sandbox bit is in the record, so an environment mismatch is a lying flag) |
| APNs `400 DeviceTokenNotForTopic`, `400 TopicDisallowed` | `410 wrong_app` |
| APNs `429 TooManyRequests` | `429 provider` |
| APNs `403 *ProviderToken*`, `429 TooManyProviderTokenUpdates`, `5xx` | `502 provider` (the operator's problem; logged loudly) |
| FCM `404 UNREGISTERED` | `410 unregistered` |
| FCM `400 INVALID_ARGUMENT` whose `BadRequest` field is the target (`message.fid`/`message.token`) | `410 bad_token` |
| FCM `403 SENDER_ID_MISMATCH` | `410 wrong_app` |
| FCM `429 QUOTA_EXCEEDED` | `429 provider` |
| FCM `401 THIRD_PARTY_AUTH_ERROR`, other `400`, `500 INTERNAL`, `503 UNAVAILABLE` | `502 provider` |

**Chaining.**
- A relay with `--push-serve open|registered` that has no local route for a record
  forwards it to its own `--push-upstream`. It re-signs with **its own** key and
  sends `hops + 1`. Main sees only the last hop.
- That hop is accountable for what it forwards, so it applies the same limits to
  its callers.
- `max_hops` is 3. A relay refuses its own key (`508 loop`).
- A relay that does not serve (`off`) still forwards PUSH frames from its *own*
  engines; it just does not accept `/push/v1` from other relays. That is the
  normal self-hosted case: A → main is one hop.
- A → B → main is for an organisation whose relays may not reach the Internet
  except through one egress relay.

**What upstream learns, and logs.**
- **Learns:** per request it sees the caller key, the source IP, the time, family,
  app, event, token and hops. It does **not** see an engine id, a device id, or any
  relay before the last hop.
- **Keeps:** buckets keyed by caller key, IP and `SHA-256(token)`, plus per-caller
  counters, all in memory and gone after 1 h idle.
- **Logs** never contain a token. Tokens appear as 4 hex of their hash; caller keys
  as 8 chars, only on policy events.
- **`/metrics`** counts per family and outcome, plus `push_callers` (distinct keys in
  the last hour).
- §9 has the threat rows.

**Opting out, and publishing your own app.**
- `--push-upstream none` forwards nothing. Push is then local routes or `push_dropped`.
- A self-hoster who publishes their own build sets `--apns-topic com.example.theuth`
  with their own `.p8`, and/or `--fcm-package com.example.theuth` with their own
  service account. Their app's records route locally. The official app's records
  (other `app`) still go upstream unless they also set `none`.
- The engine needs nothing: the `app` in the record comes from the device.

### 4.5 APNs request

```
POST https://api.push.apple.com/3/device/<hex token>     (api.sandbox.push.apple.com when flags bit 0)
authorization: bearer <JWT>          ES256, header {alg, kid}, claims {iss: team, iat}; reissued after 50 min
apns-topic: <record app>             must be one of --apns-topic
apns-push-type: alert
apns-priority: 10
apns-expiration: now + 3600          unreachable for an hour → drop; a stale "response ready" is noise
apns-collapse-id: e<event>           three banners at most, the latest of each event wins

{"aps":{"alert":{"title":"theuth","body":"Response ready"},"sound":"default","thread-id":"theuth"}}
```

- No `content-available`, no `mutable-content`, no custom keys.
- Apple wants the provider token refreshed no more than once per 20 minutes and no
  less than once per 60 ([token-based connection](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns));
  50 minutes sits between the two.
- One `.p8` key per team serves every topic of that team and both environments.

### 4.6 FCM request (HTTP v1)

**Access token.** Mint an RS256 JWT from the service-account JSON (`client_email`,
`private_key`, `token_uri`, `project_id`) with claims `{iss: client_email,
scope: "https://www.googleapis.com/auth/firebase.messaging", aud: token_uri, iat,
exp: iat+3600}`. Exchange it with `POST token_uri` using
`grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer&assertion=<JWT>`. Cache the
`access_token` until `expires_in − 300 s`
([service-account OAuth](https://developers.google.com/identity/protocols/oauth2/service-account),
[FCM v1 auth](https://firebase.google.com/docs/cloud-messaging/send/v1-api)).
Use a service account with only *Firebase Cloud Messaging API Admin*
(`roles/firebase.messagingAdmin`), not the project's default Admin SDK account.

```
POST https://fcm.googleapis.com/v1/projects/<project_id>/messages:send
authorization: Bearer <access token>

{"message":{
  "fid":"<record token>",
  "notification":{"title":"theuth","body":"Response ready"},
  "android":{
    "priority":"HIGH","ttl":"3600s","collapse_key":"e1","restricted_package_name":"<record app>",
    "notification":{"channel_id":"turns","tag":"e1","icon":"ic_stat_theuth","sound":"default"}}}}
```

- **Target.** The `fid` target is the forward path: `token` is marked deprecated
  in favour of Firebase Installation IDs, and both are co-supported
  ([Message](https://firebase.google.com/docs/reference/fcm/rest/v1/projects.messages),
  [Manage registrations](https://firebase.google.com/docs/cloud-messaging/manage-tokens)).
- **Message type.** It is a *notification message*: shown by the system in the
  background and silent in the foreground (§0.5). It has no `data`.
- **Collapse and replace.** `collapse_key` and `tag` both carry the event: at most
  three pending messages are kept, and the drawer entry is replaced, mirroring
  `apns-collapse-id`.
- **Channel.** `channel_id` is `needs_you` for event 2 and `turns` for events 1 and 3 (§7.4).
- **Priority.** `HIGH`, because every message results in a visible notification.
  High-priority messages that produce no notification get deprioritized (same
  priority doc). If the user has turned notifications off, the phone unregisters
  (§8.3) rather than leaving us to send into the void.
- **Not used.** `AndroidConfigV2` (`android_v2.remote_notification`) is a preview
  with an EAP client SDK ([v2 API](https://firebase.google.com/docs/cloud-messaging/send/v2-api)).
  §13 open 6 tracks it.

### 4.7 UnifiedPush (family 3, reserved — deferred past v3)

> **v3 scope note (owner decision 2026-12-01):** Family `3` remains reserved in the
> wire/schema numbering, and the design below is preserved as the future spec, but
> no UnifiedPush engine sender, Android connector, or `foss` Gradle flavor is built
> in this cycle. Android ships Play-only (`io.theuth.android`, FCM) first.

```
POST <endpoint>                          https only; no redirects
content-encoding: aes128gcm              RFC 8291 to the device's p256dh/auth, fixed 64-byte padded plaintext
ttl: 3600
urgency: high
topic: e<event>                          RFC 8030 §5.4: replaces an undelivered message with the same topic
body: ECE(record-less plaintext {"v":1,"e":<event>})
```

- The **engine** sends it (link, `reqwest`), not the relay. No credential exists
  for a relay to add, and the relay would only gain an SSRF surface.
- The endpoint is a capability URL (UnifiedPush spec). Following the project's own
  advice ([security](https://unifiedpush.org/news/20250513_push_security_privacy/)):
  - private and loopback addresses are refused unless `link.push_private_endpoints: true`;
  - redirects are not followed;
  - `404`/`410` clears the registration like `PUSH_GONE`.
- No VAPID in v1 (§13 open 4). A distributor that answers `VAPID_REQUIRED` leaves
  the phone on local notifications.

## 5. Relay changes (`crates/relay`)

### 5.1 CLI

```
theuth-relay … [--apns-key <AuthKey.p8|PEM> --apns-key-id <KID> --apns-team <TEAM> --apns-topic <bundle id>[,…]]
               [--fcm-credentials <service-account.json|JSON> --fcm-package <package>[,…]]
               [--push-upstream <https://host | none>]            default https://relay.theuth.io
               [--push-serve <off|open|registered>]               default off
               [--push-callers <callers.yaml>] [--push-key <path|seed>] [--push-max-per-sec <n>]
               [--proxy-hops <n>]                                 default 0 (peer address)
```

- **Env.** `THEUTH_RELAY_APNS_KEY`, `_APNS_KEY_ID`, `_APNS_TEAM`, `_APNS_TOPICS`,
  `_FCM_CREDENTIALS`, `_FCM_PACKAGES`, `_PUSH_UPSTREAM`, `_PUSH_SERVE`,
  `_PUSH_CALLERS`, `_PUSH_KEY`, `_PROXY_HOPS`.
- **Grouping.** clap `requires_all` groups the four APNs flags and the two FCM flags.
- **Upstream default.** `--push-upstream` defaults to the operator's relay in the
  binary, not only in compose, so a bare `theuth-relay` behaves like the compose one.
  The serving relay itself sets `none`.
- **Startup line.** At start the relay logs its routes, its upstream, its serve mode
  and its caller key's first 8 chars.
- **`--proxy-hops n`.** Use the n-th `X-Forwarded-For` entry from the right (the
  hop the last trusted proxy appended). 0 means the TCP peer. It applies to
  `/push/v1` and, as a fix in the same change, to `client_ip` (`main.rs:265-271`)
  for the existing WS (`/h/{id}`, `main.rs:219`), DigitalOcean OAuth
  (`/oauth/digitalocean/*`, `oauth_do.rs:244`) and claim (`/claim/{id}`,
  `claim.rs:94`) buckets.

### 5.2 Module `push.rs`

```rust
pub struct Push {
    routes: HashMap<(u8 /*family*/, String /*app*/), Sender>,
    upstream: Option<Upstream>,                  // url, caller key, reqwest::Client, route cache from GET /push/v1
    serve: Serve,                                // Off | Open | Registered(Callers)
    limits: Limits,                              // DashMaps of buckets: caller, ip, token-hash, error budget
}
enum Sender { Apns(Arc<Apns>), Fcm(Arc<Fcm>) }
struct Apns { http: reqwest::Client /* http2 */, team: String, kid: String,
              key: aws_lc_rs::signature::EcdsaKeyPair /* P-256, fixed */, jwt: Mutex<(Instant, String)> }
struct Fcm  { http: reqwest::Client, project: String, email: String, token_uri: String,
              key: aws_lc_rs::signature::RsaKeyPair, access: Mutex<(Instant, String)> }

impl Push {
    /// From the uplink: never blocks the read loop; spawns, one attempt, 10 s timeout, counts;
    /// a gone answer sends PUSH_GONE on `back` when the engine's caps allow it.
    pub fn from_uplink(&self, tag: [u8; 8], record: Record, back: Option<mpsc::Sender<UpOut>>, m: &Metrics);
    /// From POST /push/v1: verify, limit, route (local sender or chained upstream), map (§4.4).
    pub async fn serve(&self, req: Signed<Record>, ip: IpAddr, m: &Metrics) -> (StatusCode, Reason);
}
```

- `record.rs` holds the codec (§4.3), shared by the frame arm and `/push/v1`, with
  table-driven tests for every length bound and flag.
- `Apns::jwt()` and `Fcm::access()` cache as §4.5–4.6. A `403
  ExpiredProviderToken` or FCM `401` invalidates the cache once.
- One `reqwest::Client` per process, HTTP/2, kept warm by the pool; Apple asks for
  long-lived connections. `oauth_do.rs:105` already installs the `aws-lc-rs` rustls
  crypto provider at startup, and `deploy/relay/Dockerfile:70-71` already ships
  `/etc/ssl/certs/ca-certificates.crt` with `ENV SSL_CERT_FILE`.
- `UpOut` gains `PushGone([u8; 8], u8)`. The uplink writer encodes it as op `0x06`
  on `conn 0`.

### 5.3 Wiring

- `Relay` gains `push: Push` and `caps: u8` (bit 0 set when `routes` or `upstream`
  is non-empty).
- `hello()` writes `caps` as the msg1 payload (`relay.rs:402`) and reads the
  engine's caps from msg2 (`:428-429`). `Uplink` gains `caps: u8`.
- The uplink loop (`relay.rs:348-365`) gains a `PUSH` arm. It requires `conn == 0`,
  then calls `relay.push.from_uplink(tag, record, (uplink.caps & 1).then(||
  uplink.tx.clone()), …)`. Anything else stays a `PROTOCOL` close.
- The router (`main.rs:141-145`) gains `GET`/`POST /push/v1`, served when
  `serve != Off`. The body is capped at 1 KiB; the record is checked before the
  signature is verified, and the signature before any bucket is touched.
- `/metrics` gains `push_frames`, `push_sent_apns`, `push_sent_fcm`, `push_gone`,
  `push_failed`, `push_dropped`, `push_rejected`, `push_no_route`, `push_forwarded`,
  `push_rate_limited`, `push_served_<status>`, `push_callers` and `push_upstream_ok`.
  There are no per-token or per-key rows.

### 5.4 Deps

- `crates/relay/Cargo.toml` **already** depends on `reqwest = { workspace = true }`
  (`:34`), `serde` (`:35`), `serde_json` (`:36`), `sha2` (`:30`), `hmac` (`:31`),
  `hex` (`:32`), `base64` (`:24`) and `rustls[aws-lc-rs]` (`:39`).
- Only direct `aws-lc-rs` (already in `Cargo.lock` and passing `deny.toml` under
  `GPL-3.0-or-later`) — and `serde_yaml` (`Cargo.toml:239`) if used for
  `--push-callers` — remain to add to `crates/relay/Cargo.toml`.
- All are crates.io crates, so the Dockerfile's two-member workspace rewrite keeps
  working (`Dockerfile:54-55`). Nothing links OpenSSL, and `Dockerfile:49,70-71`
  already bundles `/etc/ssl/certs/ca-certificates.crt` with `SSL_CERT_FILE`.

### 5.5 Deploy

- **Production — DigitalOcean droplet (`deploy/do/`, replaces k8s).**
  - `deploy/do/host/compose.yaml`: the `relay` service (behind HAProxy TCP SNI +
    PROXY v2 → Caddy TLS with 1 XFF hop) runs with args:
    `--listen 0.0.0.0:8787 --web /web --site /site --site-listen 0.0.0.0:8788
    --push-serve open --push-upstream none --proxy-hops 1` plus optional
    `THEUTH_RELAY_APNS_KEY=/run/secrets/theuth-relay/apns.p8`,
    `THEUTH_RELAY_APNS_KEY_ID`, `THEUTH_RELAY_APNS_TEAM`,
    `THEUTH_RELAY_APNS_TOPICS=io.theuth.ios`,
    `THEUTH_RELAY_FCM_CREDENTIALS=/run/secrets/theuth-relay/fcm.json`,
    `THEUTH_RELAY_FCM_PACKAGES=io.theuth.android`, and `THEUTH_RELAY_PUSH_KEY`
    (all optional/empty-safe: if APNs or FCM key files or env vars are absent,
    that route is simply not mounted and `relay` still starts cleanly).
  - Secret files live on the droplet volume at `/srv/theuth/secrets/apns.p8` and
    `/srv/theuth/secrets/fcm.json` (mode `0400`, owner `65532:65532`, matching
    `tunzip-dns.json`), mounted read-only at `/run/secrets/theuth-relay/`
    (`read_only: true` stays).
  - `deploy/do/host/.env.example` adds empty-default entries for
    `THEUTH_RELAY_APNS_KEY_ID`, `THEUTH_RELAY_APNS_TEAM`,
    `THEUTH_RELAY_APNS_TOPICS`, `THEUTH_RELAY_FCM_PACKAGES`, and
    `THEUTH_RELAY_PUSH_KEY`.
  - `deploy/do/scripts/deploy.sh` optionally ships `THEUTH_RELAY_APNS_KEY_FILE`
    and `THEUTH_RELAY_FCM_CREDENTIALS_FILE` (paths on the operator's laptop) to
    `/srv/theuth/secrets/{apns.p8,fcm.json}` with `umask 077`, `chown 65532:65532`,
    `chmod 0400` (never in git, never in Terraform state, never on argv).
  - `deploy/do/README.md` documents the push env vars and secret files;
    `deploy/relay/k8s` is rollback-only and untouched.
- **Self-hosted compose (`deploy/relay/compose.yaml:24-29`).**
  - Pass `THEUTH_RELAY_PUSH_UPSTREAM: ${PUSH_UPSTREAM:-https://relay.theuth.io}`
    (set `none` to opt out), `THEUTH_RELAY_PUSH_KEY: ${PUSH_KEY:-}`, and
    `THEUTH_RELAY_PROXY_HOPS: ${PROXY_HOPS:-1}` (behind Caddy). The header comment
    documents opting out and self-built app overrides.
- **`deploy/relay/README.md`** gets a "Push" section: what is forwarded and to
  whom, how to opt out, how to serve your own app.
- **`docs/push-setup.md` (NEW):** step-by-step owner checklist for Apple Developer
  Portal (App ID push capability → one-line `aps-environment` commit → `.p8` APNs
  key), Google Firebase Console (`io.theuth.android`, `google-services.json`,
  `roles/firebase.messagingAdmin` service account), and `deploy/do/scripts/deploy.sh`.

## 6. Engine changes (`crates/link`, `crates/rpc-core`, `crates/nodes`, `crates/rpc-compose`, `crates/roster`)

### 6.1 Data

- **Migration.** `crates/link/migrations/0002_device_push.sql` (following
  `0001_link.sql:12-29`) adds nullable columns to `devices`:
  `push_family INTEGER, push_token TEXT, push_app TEXT, push_flags INTEGER,
  push_keys TEXT /* family 3: JSON {p256dh, auth} */, push_via TEXT, push_at_ms
  INTEGER`.
- **Replication.** They replicate like every other column (last writer wins per
  column, 69 decision 3), so a new hub has the tokens.
- **Writes.** New `Op::SetPush { id, push: Option<PushReg>, at_ms }`. `Op::Revoke`
  (`store.rs:46,205-211`) also clears the push columns; because `Devices::delete`
  (`devices.rs:245-258`) revokes before `Op::DeleteDevice` (`store.rs:72,246-251`),
  and `Op::Purge` (`store.rs:75-78,252-262`) deletes rows 30 d after revoke, clearing
  in `Op::Revoke` covers `device_revoke`, `device_delete` and `ResetDevices`.
- **Rust and UI shapes.** `Row.push: Option<PushReg>`. `Device` and `DeviceInfo`
  gain `push: bool` (never the token itself) for Network › Devices. Respect
  `LinkEvent::DROP` (`types.rs:204`, 216 §7.3) and never expose push tokens in
  `DeviceInfo` or `LinkEvent`.

### 6.2 RPC peer and method

- `rpc-core/src/peer.rs`: `device: Option<[u8; 32]>`, `pub fn open_remote_device(device: [u8; 32]) -> (Self, RpcPeerGuard)`,
  and `pub fn device(&self) -> Option<[u8; 32]>`. Existing `RpcPeer::open_remote()` stays unchanged (`device: None`),
  avoiding churn across `share`, `cells`, `plugins`, `rpc-compose`, and `theuth`. `link/src/conn.rs:547` calls
  `RpcPeer::open_remote_device(*key)`.
- `nodes/src/rpc.rs`: `device_push_register` (§4.2) → `link.ask(SetPush { key, reg })`,
  rejecting `peer.guest().is_some()`, `peer.is_internal()`, and `peer.device().is_none()`;
  and `link_set_push(enabled: bool)` → `link.ask(SetPushEnabled { enabled })`
  (persists `link.push` to `config.yaml` and updates `State.cfg.push` live).
- **227 non-forwarding invariant:** `device_push_register` (and `link_set_push`)
  MUST NOT be added to `SETTINGS_FORWARDABLE` (`crates/agent/src/rpc_machines.rs:70-120+`).
- **Wire schema & TS bindings:** Adding `device_push_register`, `link_set_push`,
  `Device.push`, `DeviceInfo.push`, and `LinkStatus.push` to `NetworkApi` / `link`
  is additive-only and regenerated at integration via `just wire-schema-accept` +
  `just ts-desktop`.

### 6.3 Uplink handles, fallback dispatch, and 224/225/226

- Each uplink stores a handle `UplinkHandle { out: mpsc::Sender<Message>, caps: u8 }`
  in `State` when its HELLO completes (`uplink.rs:190-195`, `mesh_uplink.rs:204-210`)
  and clears it on disconnect: `State.uplink` and `State.mesh_uplink`.
- At HELLO the engine reads `caps` from msg1's payload and writes its own `caps =
  1` as msg2's payload.
- Both demuxes (`uplink.rs:230-264`, `mesh_uplink.rs:245-276`) gain a `PUSH_GONE` arm
  on `conn 0` → `ctx.tell(PushGone { tag, reason })`.
- **Dispatch & 224 fallback.** `State::push(tag, record)` builds `frame(OP_PUSH, 0,
  tag ‖ record)` and `try_send`s it on **`mesh_uplink` when connected, else falls
  back to engine `uplink`**. A full queue drops and counts it; it never blocks.
  - Because `PUSH` rides `conn 0` and carries no engine/mesh id in the record, any
    connected uplink to a push-capable relay can deliver it.
  - This fixes 224 phone-only cloud nodes (224 §16.12): they run a single-node mesh
    (hub) yet pair via `device_pair_claim` against the engine identity and never
    mint `mesh/device_key`, leaving `mesh_uplink` as `None` (`follow.rs:168-170`)
    while engine `uplink` is up.
- **225 sealed-boot behaviour.** Because `link/identity` and `link.sqlite` are
  unencrypted while `SecretsPlugin::start` (`secrets/src/lib.rs:1264-1278`) defers
  `SECRETS_ACTOR` until unseal, a sealed phone-only cloud node keeps its engine
  `uplink` up and push tokens readable immediately. A sealed mesh hub waits for
  unseal before `mesh_uplink` comes up (`mesh/device_key` is in the vault;
  `follow.rs:158-167` retries every 30 s), while its engine `uplink` is already up
  and usable as fallback.
- **226 lean engines.** `link` and `roster` are ungated in
  `crates/theuth/src/subsystems.rs:73-82`, so every desktop/CLI/cloud engine runs
  this path; `mesh::hub_watch()` (226 §3) is available for reactive hub-lease
  transitions.

### 6.4 The alert feed and the push decision

**rpc-compose** (`bootstrap.rs`, beside the `SetDispatch` spawn at `:117-127`) spawns
`push_feed`:

```rust
// subscribe to roster::attention::AttentionChanged; on start and whenever alerts_changed:
let items: Vec<AttentionItem> = roster.ask(ListAttention).await?;
let alerts = items.iter().filter_map(|i| {
    let a = i.alert.as_ref()?;
    let event = match a.class { NeedsYou => 2, Finished => match outcome(i) { Failed | TimedOut => 3, Cancelled => return None, Finished => 1 } };
    Some(link::AlertNote { id: a.id.clone(), event })
}).collect();
link.tell(link::Alerts(alerts)).await;
```

`outcome(i)` reads the same stop record `alert.rs` `why_of` reads. Link keeps no
roster dependency.

**roster** (`crates/roster/src/attention.rs`, Phase 3 wiring):
- `AttentionKind::Plugin` (`plugin:` → `NeedsYou`, `plugin-notify:` silent,
  `roster/src/alert.rs:76`) and 210 (`human_only`) / 219 (`always_ask`) approvals
  already flow through `alert.rs` into `push_feed`.
- **Immediate wake:** `Message<RegisterSource>` (`attention.rs:3506-3513`) already
  calls `self.schedule_gather(...)` as of `1380fd246`. Phase 3 subscribes
  `Attention` (`attention.rs:2343-2351`) to `SecretsEvent` and handles
  `Requested` / `Resolved` / `UnlockRequested` / `UnlockResolved` by calling
  `self.schedule_gather(ctx.actor_ref().clone(), None)` so secret and unlock
  requests push after the 2 s settle delay instead of waiting up to 60 s for
  `RescoreTick`.
- **221 external vault unlock:** in `gather_snapshot()` (`attention.rs:1756-1870`),
  query `secrets_actor.ask(secrets::GetExternals).await?.unlock_requests()`
  (`secrets/src/connections.rs:612`, `external.rs:626`) alongside
  `secrets::ListRequests`, mapping each pending `UnlockRequestView` to an
  `AttentionItem` with `id = format!("secret:unlock:{}", req.id)`,
  `kind = AttentionKind::Secret` → `NeedsYou` (never including secret values;
  no `crates/secrets` edits needed).
- **Explicit non-sources in v3:** 225 `UnsealPrompt` (`vault_peer_ask` with
  `auto=false`) stays deferred per owner decision 2026-12-01 (§13 open 12).
  224 `CloudEvent` stays excluded from `roster::attention`.

**link** handles `Alerts`:
- **Dedupe.** `pushed: HashSet<String>` holds alert ids. The first `Alerts` after
  start, and the first after gaining the hub lease, only **seeds** the set, so a
  restart or a failover never re-pushes what was already alerting. Ids that leave
  the list are dropped from the set.
- **Who.** For each new id, every row with `push_*` set, `revoked_ms` unset, and a
  `push_via` this engine serves: its own engine id always, the mesh id only while
  it holds the lease (`follow.rs` / `mesh::hub_watch()`).
- **Send.** Families 1 and 2 go as a `PUSH` frame on the active uplink (`mesh_uplink`
  if connected, else engine `uplink`, §6.3) if that relay's caps bit 0 is set.
  Otherwise the engine counts and logs once per uplink: `push: relay <url> does not
  forward pushes`. Family 3 is a §4.7 POST from a spawned task.
- **Per-device cap.** 30 pushes/h; beyond it, drop and count. A mesh of busy
  agents should not buzz a phone 200 times an hour.
- **Focus is ignored**, as in §0.5. A phone's zombie conn (§0.5's 45 s) still
  holds focus on the session it was showing, so focus-based suppression would
  drop exactly the push this design exists for. §13 open 2 is the desktop-focus
  variant.
- **Config.** `link.push: bool` (default true). When off, nothing is sent and
  `device_push_register` returns `enabled: false`.

### 6.5 Revoke, rotation, gone

- **Revoke & delete** clear the token with `revoked_ms` (§6.1). The engine stops
  pushing to a revoked or deleted phone at once. The phone's own tap-through then
  fails `IK` with `CLOSE 3`, as today.
- **`PUSH_GONE`** (or a family-3 `404`/`410`) finds the row whose `SHA-256(id ‖
  token)[..8] == tag` and writes `Op::SetPush { push: None }`. It logs `push: <device
  name>'s token is gone (<reason>)` and publishes `DevicesChanged`.
- **Rotation.** The phone re-registers on every launch (§8.1), which covers iOS
  token rotation, FID reissue (restore to a new device, reinstall, clear data) and
  FCM's 270-day staleness.

## 7. Shell changes (`crates/desktop`, `crates/tauri-plugin-push`)

### 7.1 Plugin crate `crates/tauri-plugin-push`

- **JS surface.** Follows `crates/tauri-plugin-ink`'s layout (`links = "tauri-plugin-push"`,
  `permissions/default.toml`, `build.rs` using `tauri_plugin::Builder`).
  - Commands:
    - `plugin:push|register` → `PushRegistrationPayload | null` (`{ family, token, app, sandbox }`)
    - `plugin:push|unregister` → `void` (calls `unregisterForRemoteNotifications()` on iOS; deletes cached FID / clears local state on Android)
    - `plugin:push|status` → `{ supported: bool, permission: "granted" | "denied" | "prompt" | "unknown", registered: bool, token: PushRegistrationPayload | null }`
  - Events (matching `crates/desktop`'s hyphenated event convention):
    - `push-token` — payload `{ family, token, app, sandbox }`, emitted whenever APNs/FCM hands over a fresh or rotated token/FID.
    - `push-tapped` — payload `{}`, emitted when the user opens the app by tapping a push notification (so the UI can immediately run the multi-engine alert scan even if `visibilitychange` fired without a long gap).
- **Platforms.** iOS is Rust (objc2). Android is Kotlin under `android/`, built by
  the plugin's `build.rs` (`tauri_plugin::Builder::new(&["register", "unregister", "status"]).android_path("android")`).
  Desktop compiles a stub returning `null` / `{ supported: false, … }`.
- **Registration in the app.** `crates/desktop` registers `tauri_plugin_push::init()`
  in `mod mobile` (`lib.rs:134-139`), and `capabilities/mobile.json` gains `push:default`.
- **CI-safe build rule.** The repository MUST compile and CI MUST pass with **no**
  Apple `aps-environment` entitlement committed and **no** `google-services.json`
  committed (§7.2, §7.4).

### 7.2 iOS

- **Command.** `register` runs on the main thread (`run_on_main_thread`).
  1. `install_delegate_methods(app)` (idempotent).
  2. Request/check `UNUserNotificationCenter` authorization (alert + sound + badge) if not yet decided.
  3. `UIApplication::sharedApplication(mtm).registerForRemoteNotifications()`.
  4. Resolve with `{ family: 1, token, app, sandbox }` when `didRegister…` fires (and emit `push-token`), `null` on `didFail…` (logged; expected cleanly when built without `aps-environment`).
- **Delegate methods.** `install_delegate_methods` takes
  `UIApplication.sharedApplication.delegate`'s class and `class_addMethod`s
  `application:didRegisterForRemoteNotificationsWithDeviceToken:` (hex of the
  `NSData`) and `application:didFailToRegisterForRemoteNotificationsWithError:`.
  Optionally swizzles/installs a `UNUserNotificationCenterDelegate` `didReceiveNotificationResponse`
  hook to emit `push-tapped` without installing `willPresentNotification` (so foreground
  pushes remain silent per §0.5).
- **Scenes.** Both selectors stay on the *app* delegate under the scene lifecycle
  that `Info.plist`'s `UIApplicationSceneManifest` enables
  ([Registering your app with APNs](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)).
- **Coexistence with embedded iOS engine (`ios_engine.rs`) & TN2277.** Push
  registration touches neither `lib.rs:267-307`'s remote-WS `UIBackgroundTask` nor
  `ios_engine.rs:2767-2829`'s `agent::suspend_engine` `UIBackgroundTask`
  (`SUSPEND_TIMEOUT = 20 s` / `drain_secs = 10`) and TN2277 loopback socket
  suspend/rebind (`on_resume` `:2831` → `ios-engine-ready` →
  `RpcClient.updateLocalEndpoint`, `LOCAL_IOS_PROBE_MS = 1_000`, visibility-aware
  `watchDrops` in `store/connection.ts:78-122`). The embedded `LOCAL` engine has no
  `link` or relay uplink and never registers or sends remote pushes.
- **Unverified.** `[INFERENCE: tao's delegate class accepts class_addMethod after
  launch and UIKit's respondsToSelector: finds the new IMPs. Device testing verifies
  it; the fallback is a category on the delegate class by name in main.mm.]`
- **Fields.** `app` is `NSBundle.mainBundle.bundleIdentifier` (`io.theuth.ios`).
  `sandbox` is `cfg!(debug_assertions)`.
- **Entitlement & TestFlight CI hard sequencing rule.** Because
  `.github/workflows/release.yml:1402,1456` (`publish-ios`, `THEUTH_IOS_CLOUD_SIGN=1`
  via `scripts/package-ios.sh:20-22,52-62`) uploads an IPA on every `v*` tag, **no
  `aps-environment` key is committed in `desktop_iOS.entitlements` by the build.**
  After enabling Push Notifications on App ID `io.theuth.ios` in Apple Developer
  Portal (see `docs/push-setup.md`), the owner adds the two-line entry
  (`<key>aps-environment</key><string>production</string>`) to
  `crates/desktop/gen/apple/desktop_iOS/desktop_iOS.entitlements`.
- **Unchanged.** No `UIBackgroundModes`. `project.yml` and `scripts/package-ios.sh`
  stay as they are.
- **Comment.** Rewrite `lib.rs:261-265`'s "push … the relay cannot do without
  seeing plaintext" to point here.

### 7.3 Android prerequisite: an Android build at all

None of this exists today (§2.4). Phase 6 delivers it (Play-only, `io.theuth.android`,
owner decision 2026-12-01):

1. **Config.** `crates/desktop/tauri.android.conf.json`: identifier `io.theuth.android`,
   `minSdkVersion 26`. Channels need API 26, and Tauri's default is 24.
2. **Project scaffold.** Hand-written deterministic Gradle/Android project committed
   at `crates/desktop/gen/android/` (matching Tauri 2's layout and `gen/apple`'s
   "committed, do not `init` over it" discipline) + `scripts/package-android.sh`
   (AAB, upload-keystore signing). `.env.signing.example` gains `ANDROID_KEYSTORE`,
   `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`.
3. **Toolchain.** Android SDK/NDK, `rustup target add aarch64-linux-android
   x86_64-linux-android` (emulator).
4. **Rust cfgs.** Audit `cfg(mobile)` code for iOS-only calls. `lib.rs` already
   gates UIKit and `ios_engine` with `target_os = "ios"`, non-iOS mobile `on_event`
   is a no-op (`:258-259`), `wb_capture` has a non-Apple stub (`:63-68,184-185`),
   and `tauri-plugin-ink` is `#[cfg(target_os = "ios")]`-gated (`mobile.rs:7-20`).
5. **UI container.** `Container` (`ui/src/lib/platform.ts:4-18`) gains `'android'`.
   Test `/Android/` **before** `/Linux/` (`:15`) and before `maxTouchPoints > 1`
   (`:17`). Export `isAndroid()` and `isMobile()`. Update `deviceName()` (`:48-57`),
   `scope.ts:44-50` (`deviceKind()`), `App.tsx:95` (`CLIENT_TAG`), `QrScan.tsx:9`,
   `popout.ts:455`, `AttachChip.tsx:54`, `PairScreen.tsx:35`, and `DeviceList.tsx:20`.
   Keep `hasLocal() === false` (`engines.ts:169`) and pinch-zoom (`isIosDevice()`,
   `16740661a`) iOS-only.
6. **WebCrypto.** The phone's Noise uses WebCrypto X25519 (`noise.ts:30-34`).
   Check at start and show an actionable notice to update Android System WebView if
   unsupported.
7. **Permissions.** `CAMERA` (QR), `POST_NOTIFICATIONS` (Android 13+), `INTERNET`.

### 7.4 Android push (FCM, Play-only)

- **Firebase (owner, out-of-band).** Owner creates Firebase project (`theuth`) with
  Android app `io.theuth.android` and service account holding only
  `roles/firebase.messagingAdmin` (see `docs/push-setup.md`).
- **CI-safe Gradle wiring (hard rule).** `google-services.json` is **NOT committed**
  to git (and listed in `.gitignore` under `crates/desktop/gen/android/app/google-services.json`).
  `crates/desktop/gen/android/app/build.gradle.kts` applies
  `com.google.gms.google-services` **only when `file("google-services.json").exists()`**.
  Without it, the APK/AAB compiles and CI passes cleanly, and `plugin:push|register`
  returns `null` gracefully.
- **Plugin Kotlin (`crates/tauri-plugin-push/android/`):**
  - `TheuthMessagingService : FirebaseMessagingService`, overriding **only**
    `onRegistered(installationId)` (and `onNewToken` fallback if needed by SDK version),
    storing the FID in `SharedPreferences` and emitting `push-token`.
  - **No `onMessageReceived` override:** foreground messages are dropped (§0.5).
  - Meta-data: `firebase_messaging_installation_id_enabled = true`,
    `com.google.firebase.messaging.default_notification_channel_id = turns`,
    `default_notification_icon = @drawable/ic_stat_theuth` (monochrome vector drawable).
- **`register` / `unregister` / `status`.** `register` calls
  `FirebaseMessaging.getInstance().register()` (or returns cached FID), returning
  `null` cleanly when Play services or Firebase init are unavailable. `unregister`
  deletes the cached registration. `status` reports Android 13+ `POST_NOTIFICATIONS`
  permission and current registration state.
- **Channels.** Created on Android at launch (both in Kotlin on plugin load and/or
  via `@tauri-apps/plugin-notification` `createChannel`):
  - `needs_you` — name `"Needs you"`, importance `IMPORTANCE_HIGH` (4)
  - `turns` — name `"Finished"`, importance `IMPORTANCE_DEFAULT` (3)
- **Tap.** Opens `MainActivity` (launcher activity). `MainActivity.onNewIntent` /
  `onCreate` checks notification tap intent extras and notifies the plugin to emit
  `push-tapped`; WebView resume also triggers `visibilitychange` → `#foreground`.

### 7.5 Android push (UnifiedPush, family 3 — deferred)

> **v3 scope note (owner decision 2026-12-01):** Deferred past this build. No
> UnifiedPush connector, RFC 8291 engine sender, or `foss` flavor is built now;
> family `3` remains reserved in the protocol and schema for a future phase.

## 8. Device UI changes (`crates/desktop/ui`)

### 8.1 Token lifecycle (`src/lib/push.ts`)

```ts
/** The platform registration, or null when refused/unavailable; undefined until the shell answers. Persisted in IDB `link`. */
export const usePush = create<{ reg?: PushRegistration | null; off: boolean; states: Record<string, PushState | 'unsupported'> }>()

export async function primePush(): Promise<void> {
  if (!isMobile()) return
  await listen<PushRegistration>('push-token', (e) => usePush.setState({ reg: e.payload }))   // before invoke
  await listen('push-tapped', () => void onPushTapped())
  if (!usePush.getState().off && (await isPermissionGranted())) usePush.setState({ reg: await invoke('plugin:push|register') })
}
```

- **Deferred permission prompt.** Do **not** call `primeNotifications()`
  (`os-notify.ts:18-21`) unconditionally at cold boot on mobile (`App.tsx:472`), so
  local-only iPhone users are not hit with an OS notification prompt on first open.
  Instead, invoke `primeNotifications()` + `primePush()` once at least one remote
  or 224 cloud engine is paired (`engines.some((h) => h.pairedAt > 0)`), or when
  the user turns on Notifications in Settings (§8.3). On Android,
  `primeNotifications()` also prompts (`POST_NOTIFICATIONS`) and creates the two
  notification channels (`needs_you`, `turns`).
- **Register on every `LinkTransport` `open`, skipping `LOCAL`.** `App.tsx:880-894`
  opens a `LinkTransport` for every paired remote engine: QR-paired meshes, Shape A
  multi-mesh, and 224 phone-only cloud nodes paired via `CloudNodeWizard.tsx` +
  `phoneLink.ts`. On each `LinkTransport` `open` (inside `boot()`'s discovery-ready
  callback in `App.tsx:403-413`, guarded on `supports(discovery, { methods:
  ['device_push_register'] })`), call `device_push_register(off ? null : reg)` when
  `hash(reg, off)` differs from the hash stored for that engine/mesh id in the IDB
  `harnesses` store, and save the returned `PushState` in `states[engineId]`.
  Explicitly skip `LOCAL` (iOS's embedded loopback engine has no `link` plugin and
  never registers).
- **Why per engine.** Identities are per mesh/node (`keys.ts:69-87`), so each
  paired mesh or cloud node registers separately.
- **Old engine.** Missing discovery entry or "method not found" stores
  `'unsupported'` for that engine.

### 8.2 Local notifications retire per active engine (`ui/src/lib/os-notify.ts`)

`notify.ts` is the 217 status-bar notice helper; system notifications live in
`ui/src/lib/os-notify.ts:7-21`. `notifyIfHidden` retires **per active engine**, NOT
globally on iOS:

```ts
const active = useEngines.getState().active
const push = usePush.getState()
if (isMobile() && active !== LOCAL && push.reg && push.states[active] !== 'unsupported' && push.states[active]?.relay_push === true) return
```

- **iOS `LOCAL`** keeps local notifications working (e.g. a fast turn finishing
  during `ios_engine.rs`'s ≤ 20 s suspend drain window).
- **Remote engines without push** (`relay_push === false` or `'unsupported'`) also
  keep local notifications as fallback.
- **Push-enabled remote engines** (`active !== LOCAL && relay_push === true`)
  suppress `notifyIfHidden` so iOS (during the grace window) and Android (while the
  WebView runs in the background) never post duplicate banners.
- `cells/store.ts:6,101`'s job-exit notification and `PublicShareHost.tsx` stay on
  the local path.

### 8.3 Settings (227 device scope)

- **Mobile Notifications tab (`scope: 'device'`).** `Settings › General › App`
  (`components/settings/categories/general.tsx:14`) is `scope: 'machine'` and
  requires `documents_status` + `update_status`, so it is hidden on iOS `LOCAL`
  and wrong for a phone-local preference. Add a mobile-only **`notifications`** tab
  with `scope: 'device'` and `visible: () => isMobile()` in
  `components/settings/categories/general.tsx` (and add `'notifications'` to
  `TAB_IDS` in `components/settings/registry.ts:38-54`, verified by
  `registry.test.ts`), so it renders under **"This `<device>`"**
  (`SettingsPage.tsx:169-280`, `scope.ts:44-50`).
  - Contains the *Notifications* switch:
    - Off: `off = true`, calls `plugin:push|unregister`, and sends
      `device_push_register(null)` to every open `LinkTransport` (and on next open
      for offline paired engines).
    - On: `off = false`, calls `primeNotifications()` + `plugin:push|register` and
      re-registers paired engines.
    - Turning OS notification permission off has the same effect at the next launch
      (`isPermissionGranted()` false → `null`).
  - Lists per-engine push status for paired remote/cloud engines, showing *"This
    relay can't send notifications"* when `relay_push` is false (and noting that
    "This iPhone" runs locally and only notifies while awake/draining).
  - Carries the phone-side relay disclosure: *"When a turn finishes or something
    needs you on a paired node, its relay asks Apple or Google to wake this device.
    They and the relay learn that, and when — not what."*
- **Network › Devices (`components/settings/Link.tsx` & `DeviceList.tsx`).**
  - `Link.tsx:54-80` (`DevicesTab`) renders `<NodeSide />` whenever the scoped
    engine supports `link_status`, and always renders `<Reachable />` (`:306-383`,
    where `bare = !hasLocal() || isIos()` at `:312` becomes `!hasLocal() || isMobile()`).
    On mobile, show per-engine push status in `<Reachable />` rows alongside the
    device Notifications tab.
  - On `<NodeSide />` / `DeviceList.tsx`, show a bell icon on rows with `push: true`,
    add `android: 'Android'` to `PLATFORM` (`DeviceList.tsx:20`), add the push
    disclosure sentence to `Link.tsx:158-162`, and expose the machine-scoped
    `link.push` switch (`link_set_push`) in `<NodeSide />`'s Relay section.

### 8.4 Tap and multi-engine landing

- **Same resume path on both platforms.** No payload: the OS foregrounds the app,
  `visibilitychange` runs `RpcClient.#foreground` (`client.ts:360-372`), `onIosEngineReady`
  updates the rebound loopback endpoint (`App.tsx:868`), `watchDrops`
  (`store/connection.ts:78-122`) resumes its grace timer, and `useForegroundReseed`
  reseeds (`App.tsx:218-228`). `push-tapped` triggers the alert scan directly too.
- **Multi-engine auto-switch (preserving zero-metadata).** Because an iPhone user
  often leaves the app on `LOCAL` ("This iPhone") or Mesh A while a 224 cloud node
  or Mesh B pushes, landing blindly on `LOCAL` would hide the alert that woke the
  phone. On foreground after a hidden gap (or on `push-tapped`), check the
  background `LinkTransport` clients (`App.tsx:880-894`) for fresh unread alerts:
  if the active engine is `LOCAL` (or has no fresh unread alert) and **exactly one**
  paired remote engine has a fresh unread alert, auto-switch to that engine so
  `reload()` lands directly on its attention list. If multiple paired engines have
  fresh alerts, stay put and surface the engine switcher's unread indicators.
- **Landing.** `reload()` refetches and the attention list shows the item that
  alerted at the top. One more tap reaches the chat or the approval.
- §13 open 1 is the encrypted deep link; §13 open 3 tracks an optional
  device-chosen opaque `route_tag`.

## 9. Threat model (additions to 31 §10)

| threat | answer |
|---|---|
| Upstream operator reads pushes | there is nothing to read: fixed strings, a token meaningful only to Apple/Google, an event byte, an app id. Learns token, app, event, time, the last hop's caller key and IP |
| Upstream operator pushes at will | only the three fixed banners to tokens it has seen; the same power the local relay, Apple and Google have. Annoyance, not disclosure; §8.3 turns it off, revoke clears the token |
| Upstream correlates a token with a caller key over time | it learns "this install's engine uses relay X" — a relay, not a user or engine. Self-hosters who mind publish their own build (§4.4) or use family 3 |
| Leaked token used to buzz a phone | per-token bucket (60/h at the upstream, 30/h at the engine), per-caller and per-IP buckets; APNs/FCM throttle per device; the phone re-registers a fresh token on reinstall |
| Garbage tokens to burn the operator's provider standing | signature required, per-caller error budget (`403 suspended`), per-IP bucket on the right XFF hop (`--proxy-hops`), global cap |
| Sybil caller keys | keys are free, so the per-IP bucket is the real bound; `--push-serve registered` is the switch if metrics show abuse (§13 open 5) |
| Spoofed `X-Forwarded-For` | `--proxy-hops` reads the hop the trusted proxy appended; the default (0) trusts no header |
| Forwarding loop | `theuth-push-hops` ≤ 3 and self-key refusal → `508 loop`; a non-serving relay 404s `/push/v1` |
| Forged `PUSH_GONE` from a relay | clears a token, i.e. stops pushes — what dropping frames already does; the phone re-registers on next launch |
| Engine pushes to a revoked/deleted device | `Op::Revoke` clears the push columns (covering `device_revoke`, `device_delete` and `ResetDevices`) and revoked rows are skipped (§6.1, §6.5) |
| Cross-mesh settings forwarding registers or hijacks a device's push token (227) | `device_push_register` MUST NEVER be in `SETTINGS_FORWARDABLE` (`rpc_machines.rs:68-107`) and rejects `peer.device().is_none()` (§4.2, §6.2) |
| Push token leaks on the RPC/event wire | `Device` / `DeviceInfo` expose only `push: bool`; tokens never appear in `DeviceInfo` or `LinkEvent` (respecting `LinkEvent::DROP`, `types.rs:204`) |
| Tokens replicate to every mesh engine | they stay inside the owner's mesh, same as the device rows; only the serving engine sends |
| Correlating pushes to engine activity | already possible from uplink timing at the relay (31 §5.6); the upstream additionally learns "some engine behind relay A has news", with no engine id (`PUSH` is `conn 0`, the record has no id) |
| Tampered `caps` | inside the NK AEAD; even if suppressed, the effect is no pushes |
| APNs key or FCM service-account theft from the upstream | can push to every install of the app; rotate in the portal/console and redeploy. Kept in an out-of-band Secret, mounted read-only; the service account holds only `firebase.messagingAdmin` |
| Sandbox/production mismatch | the record's flag picks the host; a lying flag is `410 bad_token` and clears the row |
| UnifiedPush endpoint aims at the engine's LAN (SSRF) | only a paired device can register one; https only, private addresses refused unless configured, no redirects |
| UnifiedPush server learns | the engine's IP, timing and ciphertext of a fixed size; it is the push server the user chose |

## 10. Implementation phases

Each phase ends with one runnable acceptance check, not a test suite. **(user)** marks
a step only the user can do. Phases 1–5 ship iOS end to end on the operator's relay
and self-hosted relays. Phases 6–8 add Android. Phase 9 is the de-Googled path.

1. **iOS delegate spike (with TestFlight CI portal gate).**
   - *Hard sequencing gate **(user)**:* enable Push Notifications on App ID
     `io.theuth.ios` in Apple Developer Portal **before** committing
     `aps-environment` to `desktop_iOS.entitlements`, or `.github/workflows/release.yml:1402,1456`
     (`publish-ios`, `THEUTH_IOS_CLOUD_SIGN=1`) breaks on the next `v*` tag (§7.2).
     The build commits **no** `aps-environment`; the owner adds the one-line key
     after enabling the capability (`docs/push-setup.md`).
   - *Scope:* `crates/tauri-plugin-push` (iOS half: `register`, `unregister`,
     `status`, `install_delegate_methods`, `push-token`, `push-tapped`);
     `crates/desktop` registers it (`lib.rs:134-139`) and `capabilities/mobile.json`
     adds `push:default`.
   - *Depends on:* nothing for compile/CI; the portal gate above before live APNs device test.
   - *Mockable:* nothing for the live device check; compiles and returns `null` cleanly without `aps-environment`.
   - *User:* Push capability on the App ID (first), one-line entitlement commit, physical iPhone, dev build.
   - *Check:* the Web Inspector console shows `await invoke('plugin:push|register')`
     resolving `{family:1, token:<64 hex>, app:'io.theuth.ios', sandbox:true}` within
     2 s of granting permission. A second call does not crash. If the IMPs never
     fire, switch to the `main.mm` category before phase 4.
2. **Relay: record, APNs sender, `/push/v1`, upstream client.**
   - *Scope:* `crates/relay` `record.rs`, `push.rs`, direct `aws-lc-rs` dep (plus
     `serde_yaml` if used; `reqwest`, `serde_json`, `rustls[aws-lc-rs]` and the
     Dockerfile CA bundle at `Dockerfile:70-71` are already present), CLI (§5.1),
     router (`main.rs:141-145`) and metrics, `--proxy-hops` (fixing WS,
     `/oauth/digitalocean/*` and `/claim/{id}` too), plus a `theuth-relay push send
     --record <hex> --to <url>` subcommand that signs like a forwarding relay
     (operations and the checks below use it).
   - *Depends on:* nothing; it can run beside phase 1.
   - *Mockable:* APNs. A `--apns-host` override (debug builds) points at an
     in-test h2 stub that answers from a table, which covers the whole mapping
     table, signatures, buckets, `508` and chaining in `cargo test -p relay`.
   - *User:* the APNs `.p8`, Key ID and Team ID for the live part.
   - *Check:* relay B with `--push-serve open --apns-* --push-upstream none`; relay
     A with `--push-serve open --push-upstream http://localhost:<B>` and no routes.
     - `theuth-relay push send --to http://localhost:<B>/push/v1` with phase 1's
       token: *Response ready* appears on the phone; B `/metrics` `push_sent_apns 1`.
     - The same record sent `--to` A: the banner arrives again; B logs A's caller
       key with `hops 2`; A `/metrics` `push_forwarded 1`.
     - The same record with a zeroed token → `410 bad_token`.
     - Flag bit 1 set → `400 malformed`.
3. **Engine: registration, caps, PUSH/PUSH_GONE, alert feed & attention wakes.**
   - *Scope:* `rpc-core` `RpcPeer.device` + `open_remote_device`; `nodes`
     `device_push_register` + `link_set_push` (excluded from `SETTINGS_FORWARDABLE`,
     with orchestrator running `just wire-schema-accept` + `just ts-desktop`);
     `link` migration `0002_device_push.sql`, `Op::SetPush`, clearing push columns
     in `Op::Revoke`, `UplinkHandle`, NK payload caps on both uplinks, `PUSH` send
     with **`mesh_uplink` → engine `uplink` fallback**, `PUSH_GONE` arm, `Alerts`
     handler with seeding and the per-device cap; `rpc-compose` `push_feed`;
     `roster::attention` `SecretsEvent` subscription + 221 `GetExternals::unlock_requests()`
     `NeedsYou` source (`RegisterSource` already wakes immediately since `1380fd246`;
     225 `UnsealPrompt` stays deferred per owner decision 2026-12-01).
   - *Depends on:* 2 (frame and caps on the relay side).
   - *Mockable:* the phone. A Rust test client pairs and calls
     `device_push_register` with a fixed token. Relay B's stub APNs records the
     request. Roster alerts come from a real roster with a tool approval and a 221
     unlock request in test sessions.
   - *Check:* `cargo test -p link push_` drives approval → stub APNs sees
     `apns-collapse-id: e2` once; a second `AttentionChanged` with the same alert
     id sends nothing; a **224 phone-only cloud node** test (`mesh_uplink == None`,
     only engine `uplink` connected) delivers `PUSH` via engine `uplink`; the stub
     answering `410` clears `push_token` in `link.sqlite`; against a relay built
     from `main` today (no caps) the engine logs `push: relay … does not forward
     pushes` once and the uplink stays up.
4. **iOS end to end.**
   - *Scope:* UI `push.ts`, deferred `primeNotifications()` on mobile (`App.tsx:472`),
     registration on every `LinkTransport` `open` (skipping `LOCAL`), per-engine
     `os-notify.ts` `notifyIfHidden` gate, mobile-only `scope: 'device'`
     `notifications` tab under "This `<device>`" (§8.3), phone-side status/disclosure
     in `<Reachable />` + desktop/node `DeviceList` bell, `Link.tsx:158-162`
     disclosure and `link_set_push` toggle, multi-engine tap-to-open auto-switch
     (§8.4), and `lib.rs:261-265` comment rewrite.
   - *Depends on:* 1, 3; a relay from 2 reachable by the phone.
   - *Mockable:* none for the check.
   - *User:* a physical iPhone and an Xcode/TestFlight build.
   - *Check:*
     - Pair the phone to a desktop/mesh engine. `t link status` shows the device
       with `push`.
     - Send a prompt that takes over 90 s, lock the phone: *Response ready* arrives
       when the turn ends; the tap lands on a live list.
     - A mutating tool gives *Needs you*.
     - **224 phone-only cloud node:** provision a cloud node from iPhone `LOCAL`
       (`CloudNodeWizard` / `phoneLink.ts`), confirm `device_push_register`
       succeeds with `mesh_uplink == None`, leave the app on `LOCAL` and lock the
       phone: push arrives via engine `uplink`, and tapping auto-switches from
       `LOCAL` to the cloud node.
     - **`LOCAL` vs remote local notifications:** with remote push registered, a
       fast (< 10 s) turn on `LOCAL` still posts a local notification during its
       suspend drain, while a remote engine with `relay_push === true` suppresses
       local `notifyIfHidden` and shows only the single APNs banner.
     - With the Notifications switch off under "This iPhone", the row's `push`
       clears and no banner arrives.
     - On macOS nothing changed: no `register`, local notifications as before.
     - One TestFlight install confirms the `sandbox:false` path and that
       `publish-ios` CI passes with `aps-environment`.
5. **Ship: operator droplet relay and self-hosted defaults.**
   - *Scope:* `deploy/do/host/compose.yaml`, `deploy/do/host/.env.example`,
     `deploy/do/scripts/deploy.sh`, `deploy/do/README.md` (droplet relay args
     `--push-serve open --push-upstream none --proxy-hops 1`, `/srv/theuth/secrets/`
     read-only mount), `deploy/relay/compose.yaml` + `deploy/relay/README.md`
     (self-hosted defaults), `docs/push-setup.md` (owner Apple + Google checklist),
     and the §12 amendments to 31 and the other designs. (`deploy/relay/k8s` is
     rollback-only and untouched; `deploy/relay/Dockerfile:49,70-71` already ships
     the CA bundle.)
   - *Depends on:* 4.
   - *Mockable:* the provider (stub host) for the compose check.
   - *User:* providing `THEUTH_RELAY_APNS_KEY_FILE`, `THEUTH_RELAY_FCM_CREDENTIALS_FILE`,
     and env vars to `deploy/do/scripts/deploy.sh`.
   - *Check:* `deploy/relay/compose.yaml` with defaults logs `push: upstream
     https://relay.theuth.io` and `GET /push/v1` on `relay.theuth.io` lists
     `io.theuth.ios` and `io.theuth.android`. With `PUSH_UPSTREAM=none` the relay
     counts `push_dropped` for a test engine's push.
6. **Android build (no push).**
   - *Scope:* §7.3 items 1–7: `tauri.android.conf.json`, hand-written committed
     `gen/android`, `scripts/package-android.sh`, `.env.signing.example` Android
     signing vars, adding `'android'` to `container()` in `platform.ts:4-18`
     (before `/Linux/` and touch) + the `isIos()` branch audit (`hasLocal() === false`
     on Android), and the WebCrypto check.
   - *Depends on:* nothing in this design; it can start any time.
   - *Mockable:* an emulator for everything except the camera.
   - *User:* a physical Android phone; a Play Console app and upload keystore for
     distribution.
   - *Check:* on a phone, scan a pairing QR, chat with the engine, background the
     app for a minute, come back: the transcript resumes (31 §8.2 behaviour, no push).
7. **Relay: FCM sender.**
   - *Scope:* `push.rs` `Fcm` (service-account parse, RS256 assertion, token
     exchange, `messages:send`, error mapping), `--fcm-*` flags, droplet
     `/srv/theuth/secrets/fcm.json` mount.
   - *Depends on:* 2.
   - *Mockable:* both the OAuth token endpoint (`token_uri` comes from the JSON, so
     a test JSON points at a stub) and FCM (`--fcm-host` override in debug builds).
     The whole FCM row set of the mapping table runs in `cargo test -p relay`.
   - *User:* the Firebase project and service-account key for the live part.
   - *Check:* `theuth-relay push send` with family 2 and a FID taken from
     phase 8's spike (or Firebase console's test-device FID) shows *Needs you* on
     the phone. A random FID → `410` (`bad_token` or `unregistered`).
8. **Android push end to end.**
   - *Scope:* the plugin's Kotlin half (`TheuthMessagingService.onRegistered`,
     `register`, `unregister`, `status`, manifest meta-data, `ic_stat_theuth` icon),
     conditional Firebase Gradle wiring (no `google-services.json` committed),
     channel creation (`needs_you`, `turns`), UI `primePush` on Android.
   - *Depends on:* 3, 6, 7.
   - *Mockable:* none for the live check; Gradle/CI build passes without `google-services.json`.
   - *User:* Firebase project, `google-services.json` dropped locally before signed build, physical Android phone with Play services.
   - *Check:*
     - The long-turn check of phase 4 on Android, screen off and the device idle
       (`adb shell dumpsys deviceidle force-idle`): *Response ready* arrives.
     - With the app in the foreground no tray notification appears.
     - Long-press the notification → channel "Finished"; turning that channel off
       silences turn pushes while *Needs you* still arrives.
9. **UnifiedPush (family 3) — DEFERRED (out of scope for this build, owner decision 2026-12-01).**
   - Preserved for a future cycle: RFC 8030/8291 sender in `link`, `link.push_private_endpoints`,
     UnifiedPush connector in `tauri-plugin-push`, `foss` Gradle flavor, Settings choice.

## 11. Rejected

- **Push only to devices without a live conn.** Loses the 45 s window in which a
  suspended phone still looks online, which is the case that matters. iOS's and
  Android's foreground handling make "always" free of duplicates (§0.5).
- **Session id or title in the payload.** Turns a content-free wake into metadata
  the upstream, Apple and Google keep. A UUID alone is meaningless but titles are
  not, and the line is easier to hold at zero. §13 open 1 is the encrypted variant.
- **Token as a tail of the `IK` msg1 payload (v0 §0.4).** Every engine before this
  change refuses it (`conn.rs:148-151`), and the device cannot know the engine's
  version before msg1. The RPC is attributed just as strongly once `RpcPeer`
  carries the static (§4.2).
- **Token in `PairHello`.** It is extensible JSON (`conn.rs:44-55`), but it is sent
  once. Tokens rotate, and an unregister needs a session path anyway.
- **Pushing from raw `TurnFinished`/`ApprovalRequested` (v0 §6.4).** It duplicates
  155's alert rule badly: no settle delay, no root/desk filter, no
  ask/secret/decision coverage, and a hand-kept subagent set.
- **The relay sending UnifiedPush.** No credential to add, an SSRF surface on a
  public server, and the engine already makes outbound HTTPS.
- **FCM notification messages (the first build).** The system builds the
  notification, so it can carry no action buttons and a tap only foregrounds the
  app with the data map as launch extras. Replaced by data messages so Android
  gets "Call me" / "Read aloud" and tap routing like iOS (§0.5).
- **FCM for iOS too (one provider).** It routes Apple tokens through Google and
  adds the Firebase iOS SDK (Swift/CocoaPods). Apple tokens straight to APNs is
  what the batch-import deprecation itself recommends ([FCM deprecations](https://firebase.google.com/docs/cloud-messaging/troubleshooting#fcm-legacy-api-deprecations)).
- **Third-party Tauri push plugins** (`tauri-plugin-notifications` with swift-bridge
  APNs, noted in `130/recon-B-macos.md:48`; `tauri-plugin-remote-push`). They bring
  a Swift toolchain or Swift package on iOS, and we would track someone else's
  release cadence for about 150 lines of our own.
- **No caller identity on `/push/v1` (v0 open 5).** It leaves the operator no
  handle short of IP blocks when one relay misbehaves, and no way to give a known
  organisation a quota. Signing costs one Ed25519 signature per push and no
  configuration.
- **Operator-issued API keys only.** Breaks zero-config self-hosting.
  `registered` mode keeps it available as a switch.
- **A queue or retry in the relay.** APNs and FCM are at-most-once to us. A retry
  that lands after the user opened the app is worse than a miss; the next event is
  the retry.
- **Silent (`content-available`) pushes to reconnect in the background.** Apple
  throttles them ("the system decides when to launch"), and the UI would still
  need to notify. The alert push already is the notification.
- **Web Push for the browser container.** Different key model (VAPID), Safari
  home-screen apps only, no shared code; not asked for.

## 12. Amendments to other designs (same commit series)

**31-link.md**
- §4.2 (`:247`): op table gains `0x05 PUSH` (up) and `0x06 PUSH_GONE` (down); the
  NK msg1/msg2 `caps` payloads; close reason 5 `HUB_MOVED` (missing today).
- §4.3 (`:287`, `:316-323`): add mode 2 (guest) to the payload text. The payload
  stays `[]`/`[mode]`; push does not touch it.
- §5.2 (`:409`): `GET`/`POST /push/v1`. §5.3 (`:418`): the §5.1 flags and env.
  §5.6 (`:453-458`): *"…and, when a device asked to be woken, that an engine behind
  it had news for that device; a relay forwarding upstream also tells the
  operator's relay the token, app and event (42 §4.4)."*
- §6.2 (`:533-540`): `SetDispatch { methods, acp }` stays. Replace the
  `ConnectionId(0)` paragraph with `RpcPeer` (+ `device`, 42 §4.2).
- §6.3 (`:544-548`): `devices.yaml` → `link.sqlite` `devices` (`0001_link.sql` +
  `0002_device_push.sql`, 69) with the push columns.
- §7.7 (`:785`): `Container` includes `linux | windows | android`.
- §8.2 (`:850-853`): replace *"No push service…"* with a pointer here (noting iOS
  now also runs the embedded `LOCAL` loopback engine, which cannot push remotely).
  §8.3 (`:866`): `aps-environment`, the portal-before-entitlement CI rule, the APNs
  key names; a new §8.4 *Android packaging* pointing at 42 §7.3–7.5.
- §10 (`:911`): the §9 rows. §15 (`:1192`): drop *"Push notifications via the
  relay: the relay cannot know when to push"*. §16 open 5 (`:1207`, Android "not
  in scope until asked"): asked; see 42.

**Other designs**
- **69-devices.md** decision 3: `devices` gains the `push_*` columns (`0002_device_push.sql`)
  and `Op::SetPush`; `Op::Revoke` clears them (covering `device_revoke`,
  `device_delete` and `ResetDevices`).
- **155-activity.md** `:30` (C-g, "`RpcPeer` carries no device id"): resolved by
  `RpcPeer.device` (42 §4.2). §7's client list gains "phones: push (42)".
- **130-companion.md** `:30`, `:136`, `:634-637`, `:1006` (W5) and **134** `:310-311`:
  W5 is 42 v2. 130 D8's companion gate on `os-notify.ts` `notifyIfHidden` stays
  macOS-only; 42 §8.2's per-engine phone gate does not interact with it.
- **224 (cloud nodes, §16.12):** phone-only cloud nodes pair via `device_pair_claim`
  (`phoneLink.ts`) and run without `mesh/device_key` (`mesh_uplink == None`); they
  register on `LinkTransport` `open` and send pushes via the engine `uplink`
  fallback (42 §6.3, §8.1). `CloudEvent` stays outside `roster::attention` for v2.
- **225 (sealed vault):** `link/identity` and `link.sqlite` stay unencrypted so
  sealed phone-only cloud nodes keep engine `uplink` + push tokens active at boot,
  while sealed mesh hubs wait for unseal before `mesh_uplink` comes up (falling
  back to engine `uplink` in the meantime, 42 §6.3). `UnsealPrompt` remote wake
  is tracked in 42 §13 open 12.
- **226 (lean engines):** `link` and `roster` remain ungated (`subsystems.rs:73-82`);
  `mesh::hub_watch()` is available for hub-lease transitions (42 §6.3–6.4).
- **227 (per-machine settings):** `device_push_register` is explicitly excluded
  from `SETTINGS_FORWARDABLE` (`rpc_machines.rs:68-107`, 42 §4.2, §6.2); mobile
  push controls and disclosure live in a mobile-only `scope: 'device'`
  `notifications` tab under "This `<device>`" (42 §8.3), leaving `link.push`
  machine-scoped on desktop/node views.
- **228 (private relay bridge):** `theuth-relay` (`link.relay`) is separate from
  `iroh-relay`; LAN-only engines never hold the hub lease, so pushes always emit
  from the public-homed hub with no bridge changes.
- **230 (harness integration) & 231 (webhook events):** harness turn finishes and
  unapproved webhook endpoint attention cards flow through `roster::attention` into
  `push_feed` automatically.
- **70-as-built-MOBILE-FIXES.md** `:9,49`: `Container` gains `android` (42 phase 6).
- **67-loose-ends.md** `:25` / **67-as-built-H.md** `:61`: escalations push as
  *Needs you* once they are attention items with a `NeedsYou` alert; nothing extra.
- **142-as-built-SHOW-CARD-RELAY-OPEN.md** `:59-60`: phase 4's check is the device
  verification it lists as missing.
- **deploy/do/README.md**, **deploy/relay/README.md**, and **`docs/push-setup.md` (NEW)**:
  droplet push secrets, self-hosted push forwarding, and owner Apple/Google setup checklist (§5.5).

## 13. Open (and 2026-12-01 decisions)

| # | question | status / default |
|---|---|---|
| 1 | Encrypted payload (session id, title) sealed to the device static, so a tap deep-links and the banner can show the title (iOS Notification Service Extension; Android `AndroidConfigV2` `mutable_content`) | open (deferred): not in v3; revisit after foundation deploys. The seal is ~20 lines each side; the NSE (a second iOS target) and Android v2 SDK are the cost |
| 2 | Skip the push when a **desktop** connection focuses the session (155 focus), since the user is evidently watching elsewhere | open (deferred): no in v3; focus is per connection and a phone's zombie conn holds focus too (§6.4) |
| 3 | Distinguish meshes/cloud nodes on a phone with several (`thread-id`, title, channel, or exact tap routing when multiple engines alert simultaneously) | open (deferred): keep `theuth` fixed and zero-metadata in v3; §8.4's foreground alert scan auto-switches when exactly one paired engine has a fresh unread alert |
| 4 | VAPID (RFC 8292) for UnifiedPush, needed by distributors that answer `VAPID_REQUIRED` | open (deferred with family 3) |
| 5 | Operator relay serve mode: `--push-serve open` vs `registered` | **Decided (2026-12-01):** `relay.theuth.io` serves `--push-serve open`; flip to `registered` on metrics (`push_callers`, `push_served_403/429`) without protocol changes |
| 6 | `AndroidConfigV2` (`android_v2.remote_notification`) once GA | open (deferred): stay on `AndroidConfig` notification messages |
| 7 | Android identifier and distribution (`io.theuth.android`, Play-only vs `foss`/UnifiedPush flavor) | **Decided (2026-12-01):** `io.theuth.android`, Play-only first. No `foss` flavor now; family 3 (UnifiedPush) stays reserved in the wire format but is NOT built (no sender) |
| 8 | Ownership of Firebase project, Apple APNs key, and where credentials live | **Decided (2026-12-01):** the owner owns the Firebase project and Apple APNs key; credentials live on the operator's DigitalOcean droplet relay (`/srv/theuth/secrets/{apns.p8,fcm.json}`, mounted read-only via `deploy/do/host/compose.yaml`) |
| 9 | Alerts from non-hub engines reaching a mesh-paired phone | open (207/69's call): a phone is pushed what its serving engine's attention list shows |
| 10 | Pushes lost during a hub failover (~30 s, 69 §0.6) | accepted: the alert is still in the list when the phone opens |
| 11 | `--proxy-hops` also changes the existing IP bucket keys (`main.rs:219`, `oauth_do.rs:380`, `claim.rs:94`) | accepted: yes, in phase 2; droplet compose sets `--proxy-hops 1` (HAProxy TCP PROXY v2 → Caddy 1 XFF hop) |
| 12 | 225 `UnsealPrompt` (`vault_peer_ask` with `auto=false`, `secrets/src/seal.rs:775-813`) waking an away hub/owner phone | **Decided (2026-12-01):** deferred. A broader notification pass on the apps follows after this foundation is built, merged, and deployed |
