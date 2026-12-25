# 258 — Native Built-In iMessage Channel (`crates/imessage`)

Status: Implemented  
Date: 2026-12-24  
Owner directive: *"I don't want a plugin repo, I want it built into theuth, send the Gemini agents to do it."* (2026-12-24 23:43)

## 1. Context & Licence Decision

Previously, iMessage support was prototyped as an external plugin repository (`/Users/sky/Develop/skymoore/theuth-imessage-plugin`, `main` `8353a9a`) on top of [`ehmo/imsg`](https://github.com/ehmo/imsg) pinned at commit `2c7ceb08d1b92a948482287bc84cfdd64715e891`.

`ehmo/imsg` is licensed under **MITNC-1.0** (*MIT + NO CLAUDE License*), whose Section 2 requires the exclusion clause to flow down verbatim into all derivative works.

### Recorded Decisions

| # | Decision | Rationale |
|---|---|---|
| D1 | **Compile `ehmo/imsg` directly into `theuth` on macOS** (`crates/imessage`), accepting MITNC-1.0 flow-down. | Owner explicitly accepted MITNC-1.0 on 2026-12-24 and ordered native integration rather than an external plugin repo. All implementation and maintenance of this code is performed exclusively by non-Anthropic agents. |
| D2 | **Preserve MITNC-1.0 Section 2 flow-down verbatim** in `NOTICE`, `THIRD-PARTY-NOTICES`, `crates/imessage/NOTICE`, `scripts/third-party-notices.hbs`, `README.md`, and Settings › Licences. | Satisfies MITNC-1.0 notice and flow-down requirements clearly for downstream distributors. Also records the owner's 2026-12-24 note that the `imsg` author granted the owner permission for review by Claude/Anthropic tools. |
| D3 | **Explicit per-crate licence exceptions only** (`deny.toml` `[[licenses.exceptions]]` + `[[licenses.clarify]]`, `about.toml` `[imsg]` + `[imsg.clarify]`). | Never add `LicenseRef-MITNC-1.0` to any global allowlist; only `imsg` is accepted, referencing the owner's 2026-12-24 decision. |
| D4 | **macOS-only cfg-gate + Cargo feature `imessage`** (default ON in `theuth` `full`, OFF in `lite`, `--no-default-features`, Linux, Windows, iOS). | `imsg` is added under `[target.'cfg(target_os = "macos")'.dependencies]` in `crates/imessage/Cargo.toml`, and `imessage` is added under `[target.'cfg(target_os = "macos")'.dependencies]` in `crates/theuth/Cargo.toml` and `crates/rpc-compose/Cargo.toml`. All Rust hooks are gated with `#[cfg(all(target_os = "macos", feature = "imessage"))]`. Non-macOS builds and `--no-default-features` builds omit `imsg` completely and require neither `imsg` nor `protoc`. |
| D5 | **Native vault namespace `imessage.*`** (`imessage.apple_id`, `imessage.password`, `imessage.twofa`, `imessage.state.bundle`). | Replaces the external plugin's `plugin.imessage.*` namespace with first-class built-in vault keys. `imessage.password` and `imessage.twofa` are ephemeral (5-minute TTL on the card, deleted immediately after SRP-6a/2FA completion or failure). |
| D6 | **Native masked `SecretRequestCard` only — never a password `<Input>` in UI**. | `RuntimeHostBridge::secret_request` raises a `secrets::Request` in a dedicated headless system session (`"imessage: setup"`, `Risk::ReadOnly`). `IMessage.tsx` renders pending `imessage.*` `SecretRequestCard` instances inline directly inside **Settings › Channels › iMessage**, guaranteeing Apple ID passwords and 2FA codes never pass through Settings forms, RPC arguments, or chat transcripts. |
| D7 | **Globally unique wire event tag `IMessageStateChanged`** on topic `imessage.events` (`STRIP = &["IMessageStateChanged.handle"]`). | `rpc_compose::client_mirror` demultiplexes events by JSON `"type"` tag. Using `IMessageStateChanged` avoids tag collisions with `SignalEvent` and `WhatsAppEvent` (`Connected`, `Disconnected`, `DaemonOnly`), while stripping the active handle on the public wire satisfies `wire_exposure.rs`. |
| D8 | **Keep generic external plugin-channel support intact** (Design 257). | `crates/plugins` channel/secret/settings-placement plumbing remains untouched for third-party channel plugins. |
| D9 | **Test/demo mock switch (`imessage.mock: true` or `THEUTH_IMESSAGE_MOCK=1`)**. | Enables deterministic offline verification and isolated live daemon demos (`imessage_status` + `message_user via=imessage` writing to `<data_dir>/imessage/mock_ops.jsonl`) without touching Apple servers. |
| D10 | **Cross-platform wire exposure test guard**. | `crates/theuth/tests/wire_exposure.rs` filters out `imessage.events` when compiled with `#[cfg(not(all(target_os = "macos", feature = "imessage")))]` so Linux/Windows CI checks remain green against the tracked macOS-exported baseline. |
| D11 | **Vendor `ml-kem 0.2.1` under `[patch.crates-io]`** (`vendor/ml-kem`, Apache-2.0 OR MIT). | `ehmo/imsg` pinned at `2c7ceb08d1b92a948482287bc84cfdd64715e891` depends on `ml-kem = "0.2"`, whose `kem 0.3.0-pre.0` dependency conflicts in Cargo with `kem 0.3.0` required by `crates/link`'s `ml-kem 0.3.8`. Inlining the two `Encapsulate`/`Decapsulate` traits in `vendor/ml-kem` (keeping `version = "0.2.1"` so Cargo only patches `0.2.x` and leaves `0.3.8` untouched) keeps `ehmo/imsg` at the exact required pin with zero changes to `crates/link`. |

## 2. Architecture

`crates/imessage` mirrors `crates/whatsapp` and `crates/signal`:

- **`src/contract.rs`**: Wire/status structs (`IMessageStatus`, `ChannelState`, `DoctorReport`, `ThreadBinding`, `IMessageOwner`), config (`IMessageConfig`), vault key constants (`imessage.*`), `IMessageTransport` trait, `HostBridge` trait, and `ChannelDeliver*` DTOs.
- **`src/state.rs`**: Handle normalization (`mailto:<lowercase>` / `tel:+<digits>`), Apple ID masking (`a***@example.com`), allowlist & owner persistence (`<data_dir>/imessage/config.json` and `threads.json`, atomic writes at mode `0600`), bounded `SentIds` FIFO echo suppression (512 GUIDs).
- **`src/auth.rs`**: `AuthFlow` orchestrating vault hydration/sync (`imessage.state.bundle`, strict allowlist of 10 runtime filenames, directory `0700` / files `0600`), SRP-6a login + 2FA via `secret_request` cards with `Zeroizing` buffers and immediate ephemeral secret deletion, SEP BAA `register_and_connect`, and `sign_out`.
- **`src/imsg_transport.rs`**: macOS `ehmo/imsg` transport (`#[cfg(all(target_os = "macos", feature = "backend-imsg"))]`) driving ClearADI, GrandSlam SRP-6a, MME, IDS `authenticateDS`, SEP BAA `id-register` + fail-closed `id-query`, APNs packed courier, `status=5032` retry, and MMCS attachments.
- **`src/mock_transport.rs`**: Deterministic offline `MockTransport` with optional JSONL ops log (`<data_dir>/imessage/mock_ops.jsonl`) for tests and isolated live demos.
- **`src/channel.rs`**: `ChannelRouter` (inbound auth & echo checks, `/new`, `/status`, `/help`, Markdown stripping & 4,000-char chunking, `agent.events` streaming, prompt notices without secret values, `6005`/`6009` detection), `RuntimeHostBridge` (backing `HostBridge` via `chat_common::port`, `agent::Agents`, and `secrets::SecretsActor`), `Bus` subscriber, and `imessage-courier` poll/reconnect loop (`2s..=300s` backoff; halts on `6005`/`6009`).
- **`src/user.rs`**: `impl agent::UserSink for channel::Handle` (`via="imessage"`), supporting bound-session delivery and owner fallback with file attachments.
- **`src/rpc_messaging.rs`**: Owner-audience JSON-RPC API (`imessage_status`, `imessage_sign_in`, `imessage_submit_twofa`, `imessage_register`, `imessage_verify`, `imessage_sign_out`, `imessage_owner_set`, `imessage_allow`, `imessage_remove_allowed`, `imessage_baa_signer_set`).
- **`src/lib.rs`**: `IMessage` kameo actor (persisting `owner`, `allowed`, and BAA signer to `config.yaml` live), `IMessagePlugin` (`channel: true` on the headless hub, `channel: false` control-only elsewhere), and 5 agent tools:
  - `imessage_status` (`ReadOnly`)
  - `imessage_sign_in` (`Mutating`, optional `owner`)
  - `imessage_owner_set` (`Mutating`)
  - `imessage_allow` (`Mutating`)
  - `imessage_remove_allowed` (`Mutating`)

### Engine & Desktop Integration

- **Channel identity**: `ChannelVia::IMessage` (`"imessage"`) in `crates/agent/src/communication.rs`; `imessage` listed in `crates/agent/src/user.rs` and `crates/agent/src/streams.rs`.
- **Subsystems**: `imessage` registered in `crates/theuth/src/subsystems.rs` (`RULES` as `Need::Hub` and `CHANNELS`), `engine_plugins`, `hub_subsystem`, `rpc_composition`, and `--acp`.
- **RPC mirror**: `IMessageMessagingApiClient` and `IMessageEvent` wired in `crates/rpc-compose`.
- **Desktop UI**: **Settings › Channels › iMessage** (`crates/desktop/ui/src/components/settings/IMessage.tsx`) mirrors `WhatsApp.tsx` with:
  - Account status + certificate health badges (IDS Auth, APNs Push, Madrid IDS) + sent/received/thread counts
  - Inline `SecretRequestCard` rendering for pending `imessage.*` requests (zero password fields in `IMessage.tsx`)
  - Sign in / Enter 2FA code / Register device (BAA) / Verify / Sign out (`AlertDialog` confirmation)
  - Activation block (`6005`/`6009`) warning banner linking to `https://apple.co/IMFT-mac`
  - SEP BAA signer configuration row (`imessage_baa_signer_set`)
  - Owner handle row accepting email or E.164 phone (`imessage_owner_set`)
  - Allowed handles list (`AllowList` backed by `imessage_allow` / `imessage_remove_allowed`)
  - Automatic capability hiding on non-macOS engines via `required: { methods: [...], topics: ['imessage.events@1'] }`

## 3. Owner Setup Guide

### 3.1 Build Prerequisite (`protoc`)

Building `theuth` on macOS with the default `imessage` feature compiles `ehmo/imsg`, which uses `prost-build` and requires `protoc`:

```bash
brew install protobuf
which protoc
```

Non-macOS targets and builds with `--no-default-features` (or `--no-default-features --features lite`) do not compile `imsg` and do not need `protoc`.

### 3.2 Sign In + 2FA in Settings › Channels › iMessage

1. Start the daemon (`t --headless` or open the macOS desktop app).
2. Open **Settings › Channels › iMessage**.
3. Click **Sign in with Apple ID**.
   - A native masked **Secret Request Card** (`Sign in to iMessage (Apple ID)`, 5-minute expiry) appears inline on the tab.
   - Enter a **dedicated secondary Apple ID** email and password and click **Save**.
   - The password is read once into a `Zeroizing` buffer for SRP-6a authentication and deleted immediately afterward (never logged, never stored in `config.yaml`).
4. When Apple sends a 6-digit trusted-device 2FA code, click **Enter 2FA code** and submit the code in the native masked card (`iMessage two-factor verification`). Both `imessage.twofa` and `imessage.password` are deleted immediately after submission.
5. Encrypted protocol credentials are synced into the vault under `imessage.state.bundle` and hydrated into `~/.theuth/imessage/runtime/` (`0700` dir / `0600` files) on startup.

### 3.3 SEP BAA Signer (~90-Day Registration Renewal)

Apple requires a Secure Enclave Processor (SEP) BAA-signed `id-register` payload once for initial device registration and roughly once every **~90 days** when the Madrid IDS certificate nears expiry. Configure one of three options in the **BAA signer** row (or `imessage.baa_signer_cmd` / `imessage.baa_signer_url` in `config.yaml`):

- **Option A — Local helper binary (`baa_signer_cmd`)**: point to a local executable that reads the `imsg` BAA signing request JSON on stdin and writes the signed response JSON on stdout (e.g. `/usr/local/bin/baa-signer`).
- **Option B — Remote HTTPS signer (`baa_signer_url`)**: point to a trusted Apple-silicon Mac or macOS VM running a BAA signing service over HTTPS (e.g. `https://baa.internal/sign`).
- **Option C — Local macOS SEP via `ehmo/imsg`**: leave the BAA signer field empty to use `imsg`'s built-in macOS signer when running on eligible Apple hardware.

Once configured, click **Register device (BAA)** (optionally selecting a handle). Theuth registers the device, runs fail-closed `id-query` verification, persists the updated state bundle to the vault, and connects to Apple's APNs packed courier.

### 3.4 Owner & Allowed Handles

- **Owner handle** (`imessage.owner`): set in **Settings › Channels › iMessage** or via `imessage_owner_set`. Accepts email (`alice@example.com` → `mailto:alice@example.com`) or E.164 phone (`+15551234567` → `tel:+15551234567`). Receives `owner`-scope sessions and out-of-band `message_user via=imessage` fallback deliveries.
- **Allowed handles** (`imessage.allowed`): add/remove in Settings or via `imessage_allow` / `imessage_remove_allowed`. Each allowed handle gets isolated sessions. Unknown senders are silently dropped (debug-logged only).

### 3.5 Apple Activation Block (`6005` / `6009`)

If Apple returns IDS status `6005` or `6009`, the channel transitions immediately to `blocked` and **halts all retries** so it does not worsen the block. Request reinstatement at `https://apple.co/IMFT-mac`, then click **Sign out** and sign in again once reinstated.

## 4. Configuration Reference (`config.yaml`)

```yaml
subsystems:
  imessage: auto            # auto (hub-only) | on | off

imessage:
  enabled: true             # start channel on macOS hub when signed in
  owner: ""                 # owner email or E.164 phone
  allowed: []               # additional allowed email or E.164 handles
  baa_signer_cmd: ~         # optional local SEP BAA signer binary
  baa_signer_url: ~         # optional remote SEP BAA signer HTTP(S) URL
```

Environment overrides follow standard Figment rules (`THEUTH_IMESSAGE__OWNER`, `THEUTH_IMESSAGE__MOCK=1`, or `THEUTH_IMESSAGE_MOCK=1`).
