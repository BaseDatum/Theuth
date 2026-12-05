# 240 – WhatsApp: a linked-device channel for the daemon

Status: design + initial implementation · 2026-12-04 · extends `00-architecture.md` §4, §7;
`09-signal.md` (template contract); `164-channel-pictures.md`; `172-channel-origin.md`;
`188-settings-full-page.md`; `crates/whatsapp/SPIKE.md`.

WhatsApp is a first-class daemon channel alongside Signal, Slack, and Telegram.
The daemon runs on **its own dedicated WhatsApp account** (e.g. `+1 409 223 0336`),
linked as a companion device by QR code (or 8-character pairing code) from that
dedicated phone. The owner messages theuth's number from their personal phone,
and `whatsapp.owner` / `whatsapp.allowed` hold the personal E.164 numbers
permitted to talk to it. Inbound messages from those numbers become agent
sessions; tool approvals, `ask_user` prompts, and `message_user(via="whatsapp")`
deliveries go back to the phone; and the channel appears in
**Settings › Channels › WhatsApp** and onboarding.

### Dedicated-number trust rules

- **Every `from_me` message is ignored by default** (including "Message
  Yourself" / self-chat and any message sent manually from theuth's phone). An
  internal `SelfChat` switch (`SelfChat::Ignore` default vs `SelfChat::Accept`,
  not exposed in config yet) retains the self-chat code path for a future
  personal-account mode.
- **theuth's own linked number is never an allowed sender**, even if someone
  puts it into `whatsapp.allowed`.

Like Signal, it runs **only in the daemon** (`t --headless`); terminal UI and
`-p` mode never open the WhatsApp store and report `DaemonOnly`.

## 1. Contract: Signal as the template

Signal (`09-signal.md`) and WhatsApp share the same operational model: linked
companion device, QR pairing, E.164 owner + allowlist, per-contact threads,
reaction/code approvals, voice-note transcription, and diagram pictures.

Every public identifier, RPC method, wire event, config key, tool name, and UI
surface mirrors Signal with `signal → whatsapp` / `Signal → WhatsApp` /
`SIGNAL → WHATSAPP`:

| Surface | Signal | WhatsApp |
|---|---|---|
| Crate & plugin | `crates/signal`, `signal::SignalPlugin` | `crates/whatsapp`, `whatsapp::WhatsAppPlugin` |
| Actor name | `SIGNAL_ACTOR = "signal"` | `WHATSAPP_ACTOR = "whatsapp"` |
| Config section | `signal:` (`SignalConfig`) | `whatsapp:` (`WhatsAppConfig`) |
| Store | `<data_dir>/signal/presage.db` | `<data_dir>/whatsapp/wa.db` |
| Threads & inbox | `<data_dir>/signal/{threads.json,inbox/}` | `<data_dir>/whatsapp/{threads.json,inbox/}` |
| RPC methods | `signal_status`, `signal_link`, `signal_allow`, `signal_remove_allowed`, `signal_unlink` | `whatsapp_status`, `whatsapp_link`, `whatsapp_allow`, `whatsapp_remove_allowed`, `whatsapp_unlink` |
| Bus topic & event | `signal.events@1` (`SignalEvent`) | `whatsapp.events@1` (`WhatsAppEvent`) |
| Agent tools | `signal_status`, `signal_link` | `whatsapp_status`, `whatsapp_link` |
| `message_user` target | `via: "signal"` | `via: "whatsapp"` |
| Channel origin | `ChannelVia::Signal` (`"signal"`) | `ChannelVia::Whatsapp` (`"whatsapp"`) |
| CLI one-shot link | `t --link-signal` | `t --link-whatsapp` |
| Slash command | `/signal [status\|link\|allow\|rm\|unlink]` | `/whatsapp [status\|link\|allow\|rm\|unlink]` |

Where WhatsApp genuinely differs from Signal, those differences are explicit in
§§3–7 below: backend-neutral transport + `whatsmeow` fallback, LID ⇄ phone
identity resolution, SQLite store unification, linked device name/platform, and
unofficial-client ToS/ban risk.

## 2. Crate architecture & tiers

`crates/whatsapp` is split cleanly into two tiers so the protocol backend can
be swapped without touching channel supervision, approvals, RPC, or UI:

```text
crates/whatsapp/
  Cargo.toml
  SPIKE.md
  examples/
    pair.rs           standalone pairing + send/receive smoke binary
  src/
    # Tier 1: Protocol / Transport (zero theuth runtime deps in trait)
    transport.rs      WhatsAppTransport trait + JSON-safe owned wire types
    media.rs          backend-neutral outbound media routing & format conversion
    wa_rs.rs          pure-Rust backend over whatsapp-rust 0.8 (feature: backend-whatsapp-rust)
    whatsmeow.rs      Go whatsmeow C-ABI FFI stub (feature: backend-whatsmeow)
    mock.rs           in-memory MockTransport test double

    # Tier 2: theuth Channel / Plugin (mirrors crates/signal)
    lib.rs            WhatsAppPlugin, WHATSAPP_ACTOR, WhatsAppConfig, WhatsAppEvent,
                      WhatsAppStatus, tools (whatsapp_status, whatsapp_link), link_oneshot
    rpc_messaging.rs  jsonrpsee RPC methods (whatsapp_*)
    channel.rs        link/connect supervisor, LID⇄PN resolution, inbound/outbound routing
    commands.rs       /help, /status, /whatsapp, /approve, /deny, /share, etc.
    approvals.rs      👍/👎 reactions and 4-char approval codes
    asks.rs           ask_user prompts and reply routing
    user.rs           message_user(via="whatsapp") text & attachment delivery
    sharing.rs        public share owner notices & /share stop
    text.rs           markdown_to_plain / chunk_text re-exports
```

### 2.1 Backend-neutral `WhatsAppTransport` trait

`crates/whatsapp/src/transport.rs` defines `WhatsAppTransport` over owned,
JSON-serializable Rust types (`Jid`, `MessageId`, `LinkState`, `QrCode`,
`PairCode`, `InboundMessage`, `InboundReaction`, `InboundReceipt`,
`TypingEvent`, `MediaRef`, `MediaAttachment`, `ReplyTo`, `MessageTarget`, and
`TransportEvent`).

Key design constraints of the trait boundary:

- **Zero backend types leak out.** Neither `wacore` nor `waproto` types appear
  in `transport.rs` or Tier 2.
- **Externally tagged JSON events.** `TransportEvent` derives
  `Serialize, Deserialize` with `#[serde(tag = "type", rename_all = "snake_case")]`,
  matching the exact JSON lines returned by a C-ABI shim.
- **Lazy media download (`MediaRef`).** Inbound messages carry CDN metadata
  (direct path, URL, base64 encryption key, plaintext/ciphertext SHA-256)
  rather than eager byte buffers, so callers fetch media only when needed and a
  C-ABI bridge never shoves megabyte payloads through a JSON event queue.
- **Two Cargo features:**
  - `backend-whatsapp-rust` (default): compiles `wa_rs.rs` against
    `whatsapp-rust 0.8.0` (pure Rust, ~29 net new workspace crates).
  - `backend-whatsmeow`: compiles `whatsmeow.rs` with only the trait, serde,
    tokio, and futures (~50 transitive crates, no `whatsapp-rust` or `diesel`).

### 2.2 The `whatsmeow` fallback

WhatsApp's Web protocol is undocumented and changes periodically. While
`whatsapp-rust` keeps the build pure Rust, Go's `whatsmeow` has the largest
community and fastest turnaround on breaking protocol updates.

`crates/whatsapp/src/whatsmeow.rs` keeps a low-friction escape hatch open via a
7-function C ABI (`-buildmode=c-archive` static library built from a small Go
shim):

```c
uint64_t wa_open(const char *store_path, char **err_out);
char    *wa_pair(uint64_t handle, const char *phone_or_null, char **err_out);
char    *wa_send(uint64_t handle, const char *req_json, char **err_out);
char    *wa_next_event(uint64_t handle, uint32_t timeout_ms);
int      wa_unlink(uint64_t handle, char **err_out);
void     wa_close(uint64_t handle);
void     wa_free(char *ptr);
```

Design notes for activating `whatsmeow` if ever needed:

1. A `sync.Map` keyed by `WaHandle` owns `*whatsmeow.Client`,
   `*sqlstore.Container`, a bounded JSON event channel, and a `CancelFunc`.
2. Rust polls `wa_next_event(handle, 500)` on a single `spawn_blocking` task,
   deserializes each JSON string straight into `TransportEvent`, frees the
   buffer via `wa_free`, and forwards into the trait's `events()` stream.
3. **Critical SQLite symbol rule:** the Go shim **must** use a pure-Go or
   wazero SQLite driver (`modernc.org/sqlite` or `ncruces/go-sqlite3`), **not**
   `mattn/go-sqlite3`, so the Go static archive does not export a second C
   `sqlite3_*` symbol set that collides with `vendor/libsqlite3-sys`
   (SQLCipher).

## 3. Identity: LID ⇄ phone number resolution

WhatsApp identifies users with two distinct JID forms:

- **Phone-number (PN) JID:** `<digits>@s.whatsapp.net` (e.g.
  `14092230336@s.whatsapp.net`), optionally carrying a `:device` suffix that
  `Jid::to_bare()` strips.
- **Linked Identity (LID) JID:** `<digits>@lid` (e.g.
  `11163324698812@lid`), an opaque per-account identifier that modern WhatsApp
  clients increasingly emit on messages, reactions, and receipts.

During the live spike smoke test, an outbound message sent to
`14092230336@s.whatsapp.net` produced a delivery/read receipt from
`11163324698812@lid`. Without normalization, the owner and allowlist would fail
to match, or a single person would split into two threads and fail approval
ownership checks.

### Resolution invariant

- **Configuration and UI stay E.164.** `whatsapp.owner` and `whatsapp.allowed`
  store normalized E.164 phone numbers (`+14092230336`), identical to Signal.
- **Canonical key per user.** One person always maps to **one** E.164 key,
  **one** allowlist entry, and **one** thread binding in `threads.json`.
- **Transport-backed LID ⇄ PN resolution.**
  1. When an inbound event arrives with an `@s.whatsapp.net` JID, its bare user
     digits normalize directly to `+<digits>`.
  2. When an inbound event arrives with an `@lid` JID, the channel resolves it
     to its PN JID via the transport's LID-to-PN mapping (seeded from
     `sender_alt` on inbound protocol envelopes and persisted in `wa.db`'s
     LID/PN store table).
  3. Both directions (`lid -> pn` and `pn -> lid`) are cached in memory and
     updated whenever the transport observes a pairing (`sender` +
     `sender_alt`, contact sync, or receipt correlation).
  4. Outbound messages, reactions, read receipts, and typing indicators target
     the resolved peer JID (or the most recently observed reply JID for that
     contact), while internal thread routing, approval verification, and
     allowlist checks always compare canonical E.164s.
  5. Unresolvable `@lid` senders that cannot be mapped to an allowed E.164 are
     dropped safely (logged once, never auto-allowed).

## 4. Groups (`@g.us`)

Group chats use `<id>@g.us` JIDs (`Jid::is_group()`). Matching Signal's current
policy (`09-signal.md` §1), **group messages are ignored** in v0 so the trust
model stays a flat E.164 allowlist (one contact = one thread). `Jid::is_group`,
`ChatKind::Group`, and participant `sender` fields are already modeled in
`transport.rs` and `ChannelOrigin` (`originLabel` renders `WhatsApp · <title>`
or `WhatsApp · group`) so future opt-in group allowlisting requires no wire or
UI schema break.

## 5. Store & SQLite unification (`wa.db`)

Persistent state lives under `<data_dir>/whatsapp/`:

```text
~/.theuth/whatsapp/
  wa.db          whatsapp-rust SQLite store (device keys, Noise/Signal sessions, LID⇄PN map)
  threads.json   { "+15551234567": { "session": "<uuid>", ... }, ... }
  inbox/         downloaded inbound media, <timestamp>-<name>
```

### Shared `libsqlite3-sys 0.36.0` resolution

Root `Cargo.toml` patches `libsqlite3-sys` to `vendor/libsqlite3-sys` (`0.36.0`,
SQLCipher compiled against BoringSSL), shared by `presage-store-sqlite`,
`sqlx 0.9`, and `rusqlite 0.38`.

`whatsapp-rust 0.8.0`'s default `sqlite-storage-bundled` feature pulls
`libsqlite3-sys 0.40.0`, which conflicts on `links = "sqlite3"`. Enabling
`whatsapp-rust` with `default-features = false` and `features = ["sqlite-storage", ...]`
leaves `whatsapp-rust-sqlite-storage`'s direct `libsqlite3-sys 0.40.0`
dependency inactive; Diesel `2.4.1` accepts `>=0.17.2, <0.41.0` and unifies
cleanly onto the single workspace `vendor/libsqlite3-sys 0.36.0` (verified in
`crates/whatsapp/SPIKE.md` §1).

### Follow-ups noted from the spike

- **Store encryption at rest:** `SqliteStore::open` currently opens a plaintext
  SQLite file via Diesel. Encrypting `wa.db` with a vault-held SQLCipher key
  (`PRAGMA key = ...`) requires either a custom `r2d2::CustomizeConnection` or
  implementing `whatsapp-rust`'s `Backend` storage trait directly over the
  workspace's `sqlx` pool (which would also drop the 8 Diesel/r2d2 crates and
  the `parking_lot 0.13` duplicate).
- **Rustls `CryptoProvider`:** `whatsapp-rust-tokio-transport` enables
  `rustls/ring` while `theuth::main` installs `aws-lc-rs` as the process
  default; the transport must use the active provider without panicking on
  `install_default`.

## 6. Device name, pairing & unlink lifecycle

- **Device name & platform:** `whatsapp.device_name` defaults to `"theuth"`.
  During pairing, `wa_rs.rs` sets the companion device properties to report
  `device_name` with a **desktop** platform type (e.g. macOS/Desktop client
  descriptor rather than `UNKNOWN`/`Other`), so WhatsApp › **Linked devices**
  on the phone displays **theuth** instead of *"Other device"*.
- **QR rotation & exhaustion:** WhatsApp issues up to 6 rotating QR refs
  (~60 s for the first, ~20 s for subsequent refs, ~160 s total). When
  exhausted without a scan, `whatsapp-rust` shuts down that `Client` instance
  (`Event::PairingQrCodesExhausted`). The channel supervisor mirrors Signal's
  retry loop: construct a fresh `Client` and emit the new `WhatsAppEvent::LinkUrl`
  on `whatsapp.events@1` (slowing down after repeated unscanned cycles).
- **Phone-number pair code:** `WhatsAppTransport::request_pair_code` supports
  WhatsApp's 8-character Crockford Base32 pairing code as a CLI/transport
  alternative when scanning a QR is inconvenient.
- **Unlink:** **Unlink** in Settings, `/whatsapp unlink`, `whatsapp_unlink`, or
  removing the device on the phone calls `Client::logout()`, releases the store
  handle, deletes `wa.db`, emits `WhatsAppEvent::Unlinked`, and returns to
  unlinked state while preserving `threads.json` and existing sessions.
- **Wire redaction (216 §7.3):** `WhatsAppEvent` applies the same plugin-bus
  protections as `SignalEvent` — `DROP = &["LinkUrl"]` (a pairing QR links the
  account) and `STRIP = &["Linked.number"]` (owner phone number redacted on
  public streams).

## 7. Desktop UI, companion & onboarding

- **Settings › Channels › WhatsApp** (`crates/desktop/ui/src/components/settings/WhatsApp.tsx`):
  hub-scoped tab mirroring `Signal.tsx`, gated on `whatsapp_*` RPC methods and
  `whatsapp.events@1`. Displays Account status dot and state phrase, **Device**
  row showing the linked device name (`theuth` by default, or `device_name`
  when supplied), **Link** / **Unlink** (with confirmation dialog), QR card
  with copy button, **Owner** E.164, and editable **Allowed numbers** list.
- **Channel glyph & origin chips:** `WhatsAppIcon` in
  `components/icons/channels.tsx` (simple original 24×24 green speech-bubble +
  handset SVG), `originLabel` in `lib/channel-origin.ts` and the macOS
  companion (`TranscriptFilter.swift`), rendering `WhatsApp`, `WhatsApp · from <name>`,
  or `WhatsApp · <group>`.
- **Onboarding:** `lib/onboarding/checklist.ts` (`whatsappConnected`),
  `components/onboarding/Checklist.tsx`, `LinkPhoneDialog.tsx`, and
  `lib/onboarding/tours.ts` include WhatsApp alongside Slack, Telegram, and
  Signal so linking WhatsApp completes the optional *Connect a channel* item.

## 8. Configuration

In `~/.theuth/config.yaml` (env overrides `THEUTH_WHATSAPP__<KEY>`):

```yaml
whatsapp:
  enabled: true        # start the channel in t --headless when linked
  device_name: theuth  # shown in WhatsApp › Linked devices
  owner: ""            # owner E.164 (written by t --link-whatsapp --owner)
  allowed: []          # additional E.164 numbers allowed to talk
  pictures: true       # render json-render / mermaid / openui fences as PNGs
```

`subsystems.whatsapp` (`auto` | `on` | `off`, default `auto`) follows the mesh
hub lease identically to `subsystems.signal`: every linked engine stays
connected, and only the hub answers.

## 9. Risks: unofficial client, ToS, and account bans

Unlike Slack (official Socket Mode API) and Telegram (official Bot API),
personal WhatsApp has **no official API for linking an AI assistant**. Both
`whatsapp-rust` and `whatsmeow` speak WhatsApp's reverse-engineered Web
multi-device protocol.

Owners and contributors must understand and account for four operational risks:

1. **Terms of Service & account bans.** Meta's WhatsApp Terms of Service
   prohibit unauthorized automated clients and scraping. Accounts that exhibit
   bot-like bursts, unsolicited outreach, or anomalous device churn can be
   logged out, temporarily rate-limited, or **permanently banned** without
   recourse.
   - **Recommended setup:** use a **dedicated secondary number** (not your
     irreplaceable primary personal or business WhatsApp account) whenever
     possible.
   - **Built-in guardrails:** strict E.164 allowlist (strangers are dropped
     with zero reply — never send "not allowed" bounces to unknown numbers),
     no bulk/broadcast sending to arbitrary contacts, human-paced chunked
     replies, and desktop-accurate companion device metadata (`device_name`,
     desktop platform type).
2. **Protocol drift (`Event::ClientOutdated`).** WhatsApp rotates Web client
   versions and protobuf fields routinely. When a server rejects an older
   protocol version, the transport surfaces `ClientOutdated` / disconnect
   errors. Because Tier 1 is isolated behind `WhatsAppTransport`, remediation
   is either upgrading `whatsapp-rust` or flipping to the `whatsmeow` C-ABI
   backend without changing channel logic, RPCs, or UI.
3. **Linked-device session limits & expiry.** WhatsApp caps linked companion
   devices per account (4 devices on standard accounts) and logs out inactive
   companions after ~14 days of primary-phone inactivity. Re-linking requires a
   fresh QR scan; `threads.json` and sessions survive re-linking.
4. **History sync & offline backlog.** Upon first link or reconnect, WhatsApp
   replays recent messages (`BatchOrigin::OfflineDrain` / history sync). The
   channel must filter historical backlog so linking a device never triggers
   retroactive agent turns on old conversations.
