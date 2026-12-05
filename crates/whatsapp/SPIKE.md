# WhatsApp Channel Transport Spike (`crates/whatsapp`)

Pure-Rust WhatsApp Web transport spike over `whatsapp-rust` `0.8.0` behind a backend-neutral `WhatsAppTransport` trait designed to also host Go's `whatsmeow` (`-buildmode=c-archive`) via a JSON C ABI.

## 1. SQLite Conflict Investigation & Resolution

**Case:** Hybrid of **(b) conflict under defaults** resolved cleanly to **(a) shared `libsqlite3-sys 0.36.0`** without writing a custom storage backend.

### Evidence

- Root `Cargo.toml` patches `libsqlite3-sys` to `vendor/libsqlite3-sys` (`0.36.0`, SQLCipher compiled against BoringSSL) shared by `presage-store-sqlite`, `sqlx 0.9`, and `rusqlite 0.38`.
- `whatsapp-rust 0.8.0`'s **default** features include `sqlite-storage-bundled`, which activates `whatsapp-rust-sqlite-storage/bundled-sqlite`. In `storages/sqlite-storage/Cargo.toml` (v0.8.0):
  ```toml
  [features]
  default = ["bundled-sqlite"]
  bundled-sqlite = ["libsqlite3-sys/bundled"]
  [dependencies]
  diesel = { workspace = true } # 2.4.x
  libsqlite3-sys = { version = "0.40.0", default-features = false, optional = true }
  ```
  Enabling `whatsapp-rust` with default features pulls `libsqlite3-sys 0.40.0`, which conflicts with the workspace's `0.36.0` on `links = "sqlite3"`.
- However, `whatsapp-rust`'s `sqlite-storage` feature depends on `whatsapp-rust-sqlite-storage` with `default-features = false`, leaving `whatsapp-rust-sqlite-storage`'s direct `libsqlite3-sys 0.40.0` dependency **inactive**. Its only remaining SQLite dependency is `diesel 2.4.1` (`features = ["sqlite", ...]`), whose `Cargo.toml` specifies:
  ```toml
  libsqlite3-sys = { version = ">=0.17.2, <0.41.0", optional = true, features = ["bundled_bindings"] }
  ```
  That version range accepts `0.36.0`.

### Resolution

In root `Cargo.toml` `[workspace.dependencies]`:

```toml
whatsapp-rust = { version = "0.8.0", default-features = false, features = ["sqlite-storage", "tokio-transport", "tokio-runtime", "ureq-client", "tokio-native"] }
libsqlite3-sys = { version = "0.36", default-features = false, features = ["bundled"] }
```

- `cargo tree -p whatsapp -i libsqlite3-sys` resolves to **one** `libsqlite3-sys`:
  ```text
  libsqlite3-sys v0.36.0 (vendor/libsqlite3-sys)
  ├── diesel v2.4.1
  │   └── whatsapp-rust-sqlite-storage v0.8.0
  │       └── whatsapp-rust v0.8.0
  │           └── whatsapp v2.38.0
  └── whatsapp v2.38.0
  ```
- When unified into the full `theuth` binary alongside `presage-store-sqlite`, `bundled-sqlcipher` (`["bundled", "boring-sys"]`) is a strict superset of `bundled` on the exact same `libsqlite3-sys 0.36.0`.
- **Runtime verification:** Unit test `wa_rs::tests::sqlite_store_opens_and_migrates_against_vendored_libsqlite3_sys` opens a fresh SQLite DB via `SqliteStore::open` and runs all `whatsapp-rust-sqlite-storage` Diesel migrations cleanly against `vendor/libsqlite3-sys 0.36.0`.

## 2. `whatsapp-rust` Features Exercised vs Only Compiled

### Exercised in unit tests (`cargo test -p whatsapp --lib`)

- `whatsapp-rust-sqlite-storage`: `SqliteStore::open` + schema migrations against `vendor/libsqlite3-sys 0.36.0`.
- `wacore-binary::jid::Jid`: parsing & round-tripping direct (`@s.whatsapp.net`) and group (`@g.us`) JIDs to/from neutral `whatsapp::Jid`.
- `waproto::whatsapp` + `wacore::proto_helpers::{MessageExt, MessageBuilderExt}`: `ImageMessage` media-ref extraction (`extract_media_ref`) and `ContextInfo` quoted-reply extraction (`extract_reply_to`).
- `WaRsTransport`: initial `LinkState::Unlinked` state and `TransportError::NotOpen` guard before `connect()`.
- `MockTransport` contract suite: `Jid` validation, full `TransportEvent` JSON round-trip (proving C-ABI schema fidelity), link-state transitions (`Unlinked -> Pairing -> Linked -> Disconnected -> Unlinked`), QR + pair-code ordering, send echo, reactions, receipts, typing, and media download.

- **Companion device name & platform:** `Bot::builder().with_device_props(DevicePropsOverride::new().with_os(device_name).with_platform_type(wa::device_props::PlatformType::DESKTOP))` sets the companion device name (default `"theuth"`, from `WhatsAppConfig.device_name` / `WHATSAPP_DEVICE_NAME`) and desktop platform type instead of WhatsApp's default `UNKNOWN` ("Other device").
- **LID ⇄ phone-number resolution:** `Client::get_lid_pn_entry(&wa_jid)` (cache-aside over `SqliteStore`) backs `WhatsAppTransport::resolve_phone`, `resolve_lid`, and `canonical_jid`, and populates `sender_alt` on `InboundMessage`, `InboundReaction`, and `InboundReceipt`.
- **Receipt kinds:** `ReceiptType::Delivered`, `Read`, `ReadSelf`, `Played`/`PlayedSelf`, and `Sent`/`Sender`/`Inactive` (`ReceiptKind::ServerAck`) are all mapped explicitly.

### Wired & compiled (not exercised against live WhatsApp servers)

The spike intentionally did not perform live pairing or network I/O; these paths are implemented in `crates/whatsapp/src/wa_rs.rs`, type-checked, clippy-clean, and linked into `examples/pair`:

- `Bot::builder().with_backend(store).on_event(...).build().await` and `BotHandle::{spawn, shutdown}`.
- QR pairing (`Event::PairingQrCode`, `Event::PairingQrCodesExhausted`, `Event::PairSuccess`) and phone-number pair code (`Client::pair_with_code`, `Event::PairingCode`, `Event::PairingCodeError`, `Event::PairingCodeRefresh`).
- Connection/auth lifecycle (`Event::Connected`, `Event::Disconnected`, `Event::LoggedOut`, `Event::ConnectFailure`, `Event::StreamReplaced`, `Event::ClientOutdated`).
- Outbound messaging: `Client::send_text`, quoted replies via `wa::Message::text_with_context` + `Client::send_message`, media upload (`Client::upload`) & message builders for all 5 kinds (`Image`, `Video`, `Audio`/PTT, `Document`, `Sticker`), `Client::send_reaction_raw`, `Client::mark_as_read`, `Client::chatstate().send(...)`, and `Client::logout()` + `Client::store_release()` + SQLite file cleanup in `unlink()`.
- Inbound events: `Event::Messages` (text, captions, quoted replies, media refs, reactions), `Event::Receipt`, and `Client::subscribe_chatstate_handler` (typing/recording indicators).
- Lazy media download: `DownloadParams::encrypted` + `Client::download(..., DownloadLimits::default())`.

## 3. Binary Size, Crate Count & Workspace Dependency Impact

- **`pair` debug binary size (`target-whatsapp/debug/examples/pair`):** **79 MiB** (`83,276,184` bytes, unoptimized + debuginfo, macOS arm64).
- **Crate counts (`cargo tree -p whatsapp -e normal --prefix none | sort -u | wc -l`):**
  - Default features (`backend-whatsapp-rust`): **213** unique normal crates in `whatsapp`'s transitive graph.
  - `--no-default-features --features backend-whatsmeow`: **50** unique normal crates (trait + serde + tokio + futures only).
- **Net new crates added to workspace `Cargo.lock` vs `main`:** **29** external crates (+ `whatsapp` itself = 30 entries):
  - **11 WhatsApp stack crates (`0.8.0`):** `whatsapp-rust`, `whatsapp-rust-sqlite-storage`, `whatsapp-rust-tokio-transport`, `whatsapp-rust-ureq-http-client`, `wacore`, `wacore-appstate`, `wacore-binary`, `wacore-derive`, `wacore-libsignal`, `wacore-noise`, `waproto`.
  - **8 Diesel/r2d2 SQLite crates:** `diesel 2.4.1`, `diesel_derives 2.4.1`, `diesel_attribute_parser 0.1.0`, `diesel_table_macro_syntax 0.4.0`, `dsl_auto_type 0.3.0`, `r2d2 0.8.10`, `scheduled-thread-pool 0.2.8`, `sqlstate 0.2.0`.
  - **7 duplicate/target-specific crates** (details below): `parking_lot 0.13.0`, `parking_lot_core 0.10.0`, `lock_api 0.5.0`, `redox_syscall 0.9.5`, plus `jiff 1.1.0`, `jiff-core 1.1.0`, `jiff-static 1.1.0` (optional/locked under `diesel`, not built on native targets).
  - **3 small leaf crates:** `serde-big-array 0.5.1`, `smoothutf8 0.2.3`, `gloo-timers 0.4.1` (wasm-only target dep, not compiled on native).

### Duplicate Major Version Audit (workspace-wide vs `main`)

| Crate | Status in workspace after adding `whatsapp` | Notes |
| --- | --- | --- |
| `libsqlite3-sys` | **Single version (`0.36.0`)** | Shared via `vendor/libsqlite3-sys` (SQLCipher). |
| `rustls` | **Single version (`0.23.46`)** | Shared. Note: `whatsapp-rust-tokio-transport` enables `rustls/ring`; `ring 0.17.14` was already present in `main`'s `Cargo.lock`, so no new crypto crate was added, though `theuth::main` installs `aws-lc-rs` as the process default `CryptoProvider` (see Gaps). |
| `tokio-tungstenite` | **No duplicate added** | `whatsapp-rust-tokio-transport` uses `tokio-websockets 0.13.3`, which was already present in `main`'s `Cargo.lock`. |
| `prost` | **No duplicate added** | `waproto 0.8.0` generates self-contained protobuf codecs over `bytes` + `hashbrown` (no `prost` dependency). |
| `ureq` | **No duplicate added** | `whatsapp-rust-ureq-http-client` uses `ureq 3.5.0`, which was already present in `main`'s `Cargo.lock`. |
| `parking_lot` | **New duplicate (`0.13.0` alongside `0.12.5`)** | Pulled by `scheduled-thread-pool = "=0.2.8"` inside `whatsapp-rust-sqlite-storage`, also adding `lock_api 0.5.0` and `parking_lot_core 0.10.0`. |
| `jiff` | **Locked only (`1.1.0` alongside `0.2.38`)** | Present in `Cargo.lock` via `diesel 2.4.1`, not activated in `whatsapp`'s compiled graph. |
| `base64` / `hashbrown` | **No new duplicates** | `base64 0.22.1`/`0.23.1` and `hashbrown 0.15.5`/`0.17.1` were already present in `main`'s `Cargo.lock`. |

## 4. Plugging In a `whatsmeow` Backend

`crates/whatsapp/src/whatsmeow.rs` (gated on `--features backend-whatsmeow`) proves the trait boundary requires zero `whatsapp-rust` types and zero borrowing callbacks. Every inbound and outbound type in `crates/whatsapp/src/transport.rs` derives `Serialize` + `Deserialize`, and `TransportEvent` is externally tagged (`#[serde(tag = "type", rename_all = "snake_case")]`) for direct JSON framing across FFI.

### C ABI Surface (`crates/whatsapp/src/whatsmeow.rs`)

```rust
pub type WaHandle = u64;

unsafe extern "C" {
    pub fn wa_open(store_path: *const c_char, err_out: *mut *mut c_char) -> WaHandle;
    pub fn wa_pair(handle: WaHandle, phone_or_null: *const c_char, err_out: *mut *mut c_char) -> *mut c_char;
    pub fn wa_send(handle: WaHandle, req_json: *const c_char, err_out: *mut *mut c_char) -> *mut c_char;
    pub fn wa_next_event(handle: WaHandle, timeout_ms: u32) -> *mut c_char;
    pub fn wa_unlink(handle: WaHandle, err_out: *mut *mut c_char) -> c_int;
    pub fn wa_close(handle: WaHandle);
    pub fn wa_free(ptr: *mut c_char);
}
```

### Go Shim & Build Outline

1. **Handle table & event queue (`go/whatsmeow-shim/main.go`):** Each `WaHandle` indexes a `sync.Map` entry owning `*whatsmeow.Client`, `*sqlstore.Container`, a bounded `chan string` for serialized `TransportEvent` JSON payloads, and a `context.CancelFunc`. `client.AddEventHandler(...)` maps `events.Message`, `events.Receipt`, `events.ChatPresence`, `events.Connected`, `events.Disconnected`, `events.LoggedOut`, and `events.PairSuccess` into JSON matching `TransportEvent`.
2. **Pairing:** `wa_pair(handle, NULL, &err)` acquires `client.GetQRChannel(ctx)`, calls `client.Connect()`, and pumps QR strings into the same event queue as `{"type":"qr_code",...}` (or connects directly if `client.Store.ID != nil`). Passing a phone number calls `client.PairPhone(...)` and returns `{"code":"...","timeout_secs":180}`.
3. **Outbound commands:** `wa_send` accepts a single JSON command envelope (`send_text`, `send_media`, `download_media`, `send_reaction`, `mark_read`, `typing`) with base64 media payloads and returns a JSON reply (`{"message_id":"..."}` or `{"bytes_b64":"..."}`).
4. **Rust event pump:** `WhatsmeowTransport` runs a single `tokio::task::spawn_blocking` loop polling `wa_next_event(handle, 500)`, deserializing each JSON string with `serde_json::from_str::<TransportEvent>`, freeing it via `wa_free`, and pushing it into the `mpsc` channel backing `events()` / `qr_codes()`.
5. **Linking (`build.rs`):** Builds `CGO_ENABLED=1 go build -buildmode=c-archive -o $OUT_DIR/libwhatsmeow_shim.a` and links it statically plus platform runtime libs (`CoreFoundation`, `Security`, `resolv` on macOS; `pthread`, `dl`, `m` on Linux).
   - **Critical SQLite note for Go:** Use a pure-Go or wazero SQLite driver (`modernc.org/sqlite` or `ncruces/go-sqlite3`) inside `sqlstore`, **not** `mattn/go-sqlite3`, so the Go archive does not export a second C `sqlite3_*` symbol set that collides with `vendor/libsqlite3-sys` (SQLCipher).

## 5. Known Gaps & Follow-Ups

1. **No live WhatsApp pairing run yet:** Per spike instructions, pairing was not executed by the agent; real-world QR scan, message send/receive, group participant routing, and media round-trip await the owner's smoke test.
2. **Rustls CryptoProvider unification:** `whatsapp-rust-tokio-transport` activates `rustls/ring`, whereas `theuth::main` installs `aws-lc-rs` as the global `rustls::crypto::CryptoProvider`. Verify during daemon integration that `TokioWebSocketTransportFactory` uses `ring` explicitly (or shares the installed provider) without panicking on `install_default`.
3. **Store encryption at rest:** `SqliteStore::open` opens a plaintext SQLite file via `diesel`. Because `vendor/libsqlite3-sys` builds SQLCipher when `bundled-sqlcipher` is unified in the full `theuth` binary, plain SQLite databases remain readable, but encrypting `wa.db` with a vault-held SQLCipher key (`PRAGMA key = ...`) would require a custom `r2d2::CustomizeConnection` or a `sqlx` backend.
4. **QR exhaustion auto-retry:** When WhatsApp's 6 QR refs expire (~160 s) with no pair code active, `whatsapp-rust` shuts down that `Client` instance permanently (`Event::PairingQrCodesExhausted { disconnected: true }`). A production channel supervisor (mirroring `crates/signal/src/channel.rs`) must call `connect()` again to construct a fresh `Client` for a new batch of QR refs.
5. **LID vs PN addressing & contact resolution:** Modern WhatsApp accounts increasingly deliver messages with `@lid` JIDs alongside `sender_alt` PN JIDs. `WaRsTransport` preserves raw JIDs; a full theuth channel will want allowlist matching across both PN and LID (and `sender_alt` exposure on `InboundMessage`).
6. **Media thumbnails & dimensions:** `send_media` populates audio `seconds`, `ptt`, and 64-byte `waveform` for Ogg/Opus voice notes (via `crates/whatsapp/src/media.rs`), while `jpeg_thumbnail`, `width`, and `height` for images/videos remain optional follow-ups.
7. **History sync / offline drain filtering:** `Event::Messages` delivers both `BatchOrigin::Live` and `BatchOrigin::OfflineDrain`; the channel layer will likely want an option to tag or suppress historical backlog on first link.
8. **`SendError::NoRecipientDevice` retry:** `whatsapp-rust` recommends retrying a DM send with `Freshness::Refresh` on `NoRecipientDevice`; not yet wired in `WaRsTransport::send_text`.
9. **Diesel + `parking_lot 0.13` weight:** If keeping `diesel` + `parking_lot 0.13` out of the `theuth` binary matters later, `whatsapp-rust`'s `Backend` storage trait can be implemented directly over the workspace's existing `sqlx 0.9` pool, dropping all 8 Diesel/r2d2 crates and the `parking_lot 0.13` duplicate.

## 6. How to Run the Pairing Smoke Test

From `/Users/sky/Develop/skymoore/theuth-whatsapp`:

```bash
export CARGO_BUILD_JOBS=4
export CARGO_INCREMENTAL=1
export CARGO_TARGET_DIR=/Users/sky/Develop/skymoore/theuth-whatsapp/target-whatsapp

# Pair (prints QR block art) and log inbound messages; type lines on stdin to send to argv[1]
cargo run -p whatsapp --example pair -- 15551234567@s.whatsapp.net
```

Optional environment variables:

- `WHATSAPP_STORE_PATH=/path/to/wa.db` — override the default `$HOME/.theuth/whatsapp-spike/wa.db`.
- `WHATSAPP_PAIR_PHONE=+15551234567` — also request an 8-character phone-number pairing code (alternative to scanning the QR).
- Omit `argv[1]` to run in receive-only mode while pairing and testing inbound logging.

## 7. Isolated Daemon Smoke Test

Run this branch's full `t` daemon against an isolated data directory so `~/.theuth`, the macOS Keychain, and any running daemon on `127.0.0.1:7777` are never touched. `t` overrides `~/.theuth` via `--data-dir <path>` or `THEUTH_DATA_DIR=<path>` (see `crates/theuth/src/main.rs` and `crates/theuth/harness.md`).

### 1. Build `t` from this worktree

```bash
cd /Users/sky/Develop/skymoore/theuth-whatsapp
export CARGO_BUILD_JOBS=4
export CARGO_INCREMENTAL=1
export CARGO_TARGET_DIR=/Users/sky/Develop/skymoore/theuth-whatsapp/target-whatsapp

mise exec -- cargo build -p theuth
```

### 2. Create an isolated data dir and `config.yaml`

theuth runs on its **own dedicated WhatsApp account (`+1 409 223 0336`)**. Set `whatsapp.owner` to **your personal phone's E.164 number** (not `+1 409 223 0336`):

```bash
export THEUTH_DATA_DIR=/tmp/theuth-wa-smoke
mkdir -p "$THEUTH_DATA_DIR"

cat > "$THEUTH_DATA_DIR/config.yaml" <<'EOF'
rpc:
  listen: 127.0.0.1:7799
secrets:
  key_store: file
signal:
  enabled: false
slack:
  enabled: false
telegram:
  enabled: false
whatsapp:
  enabled: true
  device_name: theuth-smoke
  owner: "+15551234567"   # replace with YOUR personal phone's E.164 number
  allowed: []
# Optional (needed for agent turns beyond slash commands):
# agent:
#   model: anthropic/claude-sonnet-4-5
EOF
```

### 3. Link theuth's dedicated WhatsApp phone (`+1 409 223 0336`)

**Option A — One-shot CLI link (recommended):**

```bash
"$CARGO_TARGET_DIR/debug/t" --data-dir "$THEUTH_DATA_DIR" \
  --link-whatsapp --owner "+15551234567" --device-name theuth-smoke
```

Scan the printed QR code from **theuth's dedicated WhatsApp phone (`+1 409 223 0336`)** via **WhatsApp › Settings › Linked devices › Link a device** (it should appear as **theuth-smoke**). Pass your personal phone's E.164 to `--owner`. The command writes `whatsapp.owner` and `whatsapp.device_name` into `$THEUTH_DATA_DIR/config.yaml`, stores the linked session in `$THEUTH_DATA_DIR/whatsapp/wa.db`, and exits.

**Option B — Link via JSON-RPC against the running daemon:**

Start the daemon in step 4 first, then trigger linking (and scan from theuth's dedicated WhatsApp phone `+1 409 223 0336`) and inspect status using `$THEUTH_DATA_DIR/token`:

```bash
TOKEN="$(cat "$THEUTH_DATA_DIR/token")"
curl -sS http://127.0.0.1:7799 \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"whatsapp_link","params":[]}'

curl -sS http://127.0.0.1:7799 \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":2,"method":"whatsapp_status","params":[]}'
```

### 4. Start the isolated daemon

```bash
# Export a provider key (e.g. ANTHROPIC_API_KEY) if testing live agent replies.
RUST_LOG=info,whatsapp=debug \
  "$CARGO_TARGET_DIR/debug/t" --data-dir "$THEUTH_DATA_DIR" --headless
```

### 5. What to send from your personal phone

From **your personal phone** (the `whatsapp.owner` number), message **theuth's dedicated WhatsApp number (`+1 409 223 0336`)**:

1. `/whatsapp status` — confirms `link: connected`, `number: +14092230336`, `device: theuth-smoke`, `owner` (your personal number), and thread count (no LLM call required).
2. `/help` — confirms slash-command parsing and monospace formatting.
3. `ping` (or any normal prompt, once `agent.model` + provider key are set) — confirms read receipt + 👀 reaction, typing indicator, LID⇄PN identity resolution, reply delivery, and thread persistence in `$THEUTH_DATA_DIR/whatsapp/threads.json`.
4. *(Optional)* Send an image or voice note — confirms lazy media download into `$THEUTH_DATA_DIR/whatsapp/inbox/` and Ogg/Opus PTT voice-note replies.
5. *(Cleanup)* Send `/whatsapp unlink` (or call `whatsapp_unlink` via RPC) to log the companion device out cleanly, stop the daemon (`Ctrl-C`), and `rm -rf "$THEUTH_DATA_DIR"`.
