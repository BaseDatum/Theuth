# 251 — Chat share, as built

Companion to `docs/design/251-chat-share.md` (the contract). This file describes what the code in
`crates/chatshare` and `crates/share/src/chat.rs` does today, and which test proves each security
property. Where the code and the contract differ, the code is described and the difference is
listed under "Known gaps" / "Discrepancies".

## Transport

- One `Source::Chat` mount per engine on the share edge, reserved sub-label `chat`
  (`share::chat::CHAT_LABEL`), host `chat.<name>.<domain>`, link `https://chat.<name>.<domain>/c/#<token>`.
- The mount is `Access::Public` with no interstitial and no expiry of its own; each chat share
  carries its own token, key and expiry. It is published on the first creation under that
  creation's consent (`ensure`), released when the last share ends (`release`), and on resume
  waits up to `RESUME_WAIT = 60 s` for a `ChatHandler` and keeps running only if `has_live()`.
- `share_publish` refuses `Source::Chat` and the `chat` label (`share::engine`); only the chat
  mount path creates it.
- Every mount stop (switch off, Stop all, edge kill, user) reaches `ChatHandler::on_stopped`.
- Why not the relay: the engine dials the edge outbound (no NAT work); blind TLS passthrough means
  no edge deploy; guest content renders on its own origin, never on `relay.theuth.io` where
  paired-device keys live; the engine serves the guest bundle it ships with; the share switch,
  terms, Stop all and consent apply unchanged; guests never reach jsonrpsee.

## Data model

- `<data_dir>/chatshare.sqlite` (`store.rs`): one row per share — id, session, mode
  (`observe`/`interact`), ceiling, `expires_ms`, `sha256(token)`, argon2id PHC of the key (or
  none), `bad_tries`, `locked_ms`, ended/ended_by.
- Token: 16 CSPRNG bytes, base64url (22 chars). Only `sha256(bytes)` is stored and looked up. The
  raw token is kept in the local vault (`vault_name(id)`) so the owner can re-copy the link; it is
  deleted when the share ends.
- Key: `KEY_LEN = 8` chars of `KEY_ALPHABET = ABCDEFGHJKLMNPQRSTUVWXYZ23456789` (40 bits, uniform
  draw), shown `ABCD-EFGH`, normalised before check, stored as argon2id PHC.
- Grant: 32 CSPRNG bytes, base64url (43 chars). In memory only, keyed by `sha256(grant)`; holds
  share, guest id (`g_…`), name, ip bucket. Restart drops all grants.
- Names: `clean_name` trims to 1–40 scalars and strips control and bidi-override characters;
  `LABEL_MAX = 60` for share labels.
- Each live share has a `Live` with a `CancellationToken`; every socket selects on it.
- Events: `chatshare.changed` (`ChatShareChanged`), `chatshare.presence` (`ChatSharePresence`),
  both `Exposure::Private`.

## Owner surface

RPC (`rpc.rs`, audience owner): `chat_share_create`, `chat_share_list`, `chat_share_revoke`,
`chat_share_link`, `chat_share_rotate_key`, `chat_share_presence`.

Tools (`tools.rs`):

| tool | risk | notes |
|---|---|---|
| `chat_share` | Destructive, `HUMAN_ONLY`, `APPROVAL_PREVIEW`, `DIRECT` | shares the calling session; body requires `share::engine::Consent::of_call()`; card shows mode, ceiling, expiry, key on/off; returns `{id, url, mode, expires_ms, key_required}`, never the key |
| `chat_share_list` | ReadOnly | rows of this engine's chat shares |
| `chat_share_revoke` | Mutating | ends a share, closes its sockets |

All three are listed in the `shares` tool group in `crates/tools/src/builtins.rs`.

## Guest HTTP (engine API for lane 2)

`http.rs` is not built yet. The engine exposes what it will call:

- `Engine::api_open(token, ip)` → `200 {share, mode, key, title, expires_ms}`, `404 {"error":"gone"}`
  for unknown, malformed, ended and expired alike, or `429 {"error":"locked"}` for a locked share.
- `Engine::api_join(token, key, name, ip)` → `200 {grant, guest, expires_ms}`,
  `401 {"error":"bad_key","left":k}`, `429 {"error":"locked"|"rate_limited"|"busy","retry_ms"}`,
  `400 {"error":"bad_name"}`, `404 gone`.
- `socket::run(engine, ip, rx, tx)` with `socket::channel()`; `Engine::file(handle)` → `Served{path, name, mime, inline}`.

Join checks, in order: per-ip-bucket `ATTEMPTS_PER_MIN = 10` across `/c/api/*`; share live and not
locked; per-(share, bucket) failures < `BUCKET_FAILURES = 5`, else locked for `BUCKET_LOCK = 1 h`;
argon2 verify under `HASHING = 2` concurrent with `HASH_QUEUE = 16` waiters (beyond → `busy`).
On failure, `bad_tries` increments; at `GLOBAL_CAP = 50` the share gets `locked_ms`, its sockets
close `locked`, and only `chat_share_rotate_key` reopens it. IP bucket: IPv6 by /64, IPv4 by address.

## Guest socket

Client frames (`#[serde(tag="t", deny_unknown_fields)]`): `hello{grant, after}`, `history{before, limit}`,
`send{id, text}`, `name{name}`, `ping`. Server frames: `welcome`, `history`, `event`, `presence`,
`sent`, `error`, `closed`, `pong`.

| constant | value | effect |
|---|---|---|
| `HELLO_WITHIN` | 5 s | no valid `hello` in time, or anything else first → close 4401; binary → 1003 |
| `IDLE` | 60 s | silence → close 4408 |
| `MAX_IN` | 64 KiB | larger inbound text frame refused |
| `MAX_OUT` | 1 MiB | larger outbound frame replaced by `error{too_large}` |
| `OUT_QUEUE` | 256 | full queue or broadcast lag → close 4409 |
| `MAX_REFUSALS` | 3 | third `bad_frame`/`not_allowed`/`too_large` → close 4400 |
| `PAGE_MAX` | 50 | history page cap |
| `TEXT_MAX` | 16 KiB | `send` text 1..16384 bytes |
| `GUEST_QUEUE` | 3 | a guest's outstanding sends; beyond → `sent{rejected, busy}` |
| frame bucket | 20/s, burst 40 | exceeded → close 4429 |
| send bucket | 0.5/s, burst 3 | exceeded → `error{rate_limited}` |
| `SOCKETS_PER_SHARE` | 20 | beyond → close 4503 |
| `SOCKETS_PER_BUCKET` | 4 per (share, ip bucket) | beyond → close 4429 |
| `SOCKETS_PER_ENGINE` | 200 | beyond → close 4503 |

Per frame, after `hello`: the grant is still in the map and the share's token not cancelled (else
`closed{revoked}` + 4001); `send` requires `mode == interact` (else `not_allowed`, a refusal).
Close codes: 4001 revoked, 4002 expired, 4003 locked, 4004 switch_off/stopped, 4005 session_deleted,
each preceded by `{"t":"closed","reason":…}`.

Close paths: revoke, rotate (grants of the share dropped), global-cap lock, `SessionDeleted`
(bus tap in `lib.rs`), `end_all` from `on_stopped`, and expiry via `sweeper::run`, which sleeps
until the earliest `expires_ms` (at most `MAX_SLEEP = 300 s`, re-armed on change).

## Projection and redaction (`project.rs`)

Exhaustive matches, no wildcard arm: new `HistoryEntry`/`AgentEvent` variants fail to compile.

- History: `User` → text, author (owner / guest / external), files; `Assistant` → text;
  `Reasoning` dropped; `Tool` → card with args (redacted, ≤ `ARGS_MAX = 4 KiB`) and result
  (≤ `RESULT_MAX = 8 KiB`), `mcp_app` → placeholder; tools named `secret_*`/`vault_*` → `redacted`
  card labelled "Secret shown to the owner" with no args/result/files; `Compacted` without summary;
  `Error` → fixed `ERROR_TEXT`; `Interrupted`; `Advisory`/`Moved` dropped.
- Live: no raw deltas. Assistant text is accumulated, scrubbed whole, and sent as a full
  replacement at most every `TEXT_EVERY = 100 ms` and at the end. Reasoning → `status: thinking`.
  Tool pending/started/finished upserted by call id; progress dropped. Input events only for this
  guest's own ids, others as `queue{count}`. Title scrubbed. Subagent spawn → name only.
- Approvals: `approval_wait{call_id, tool}` and `approval_done{call_id, allowed}`; args, risk,
  `secret_reads` and `always_ask_why` never sent.
- `Scrubber::scrub`, on every outgoing string including user text: vault redaction for the
  session scope → `{{secret:…}}` replaced by `[secret hidden]` → `[secret_show:<uuid>]` replaced →
  the share's token and live grants stripped. `scrub_markdown` also rewrites local image/link paths
  to file handles if exposed, else removes them.
- `secrets.events` is never subscribed; the bus tap takes `agent.events` and the two approval events.

Files (`files.rs`): 128-bit handles only for files of projected entries (and images referenced by
projected markdown), canonical path re-checked at serve time, `MAX_BYTES = 25 MiB`, inline only for
png/jpeg/gif/webp/avif, everything else (SVG included) attachment, dropped when the share ends.

## Guest turns

`socket.rs` builds `GuestMessage{session, share, guest, name, text, ceiling (default read_only), client_id}`
and calls `Engine::send_guest` → `Sessions::send`. `turns::AgentSessions::send` currently bails
("guest messages are not available on this engine yet"), so every interact send answers
`sent{rejected, busy}`. The capped turn, wrapper, attribution, deny set and approval routing in
contract §5 are not in the agent yet.

## Threat model

| # | threat | mitigation (as built) | test that proves it | status |
|---|---|---|---|---|
| T1 | Token enumeration | 128-bit token; lookup by `sha256` index; unknown/ended/expired/locked all answer `404 gone`; 10/min per ip bucket | `crates/chatshare/tests/e2e.rs::open_unknown_ended_expired_identical` | engine-level; header byte-equality pending: `http.rs` |
| T2 | Key brute force | 40-bit key, argon2id, 5 failures per (share, bucket) → 1 h; 50 total → share locked until rotate | `e2e.rs::wrong_key_locks_out_per_ip_and_global_cap`, `e2e.rs::rotate_unlocks`, `limits.rs::key_alphabet_and_normalisation` | covered |
| T3 | Timing on key compare | `argon2::PasswordVerifier`; token only via hash lookup | code review (`auth::verify_key`) | review only |
| T4 | XSS in guest origin | guest markdown sanitised, links `https:`/`mailto:` only; CSP planned in `http.rs` | `crates/desktop/ui/src/chat-guest/__tests__/` `guest_markdown_strips_script_and_js_urls`; CSP: `crates/share/tests/chat_mount.rs::chat_mount_headers` | renderer covered; CSP pending: `http.rs` |
| T5 | Cross-share access in one origin | grant bound to one share; `hello` subscribes only that share's session; no cookies | `e2e.rs::grant_for_a_cannot_hello_b` | covered |
| T6 | CSRF / cross-site WS | no ambient credential (grant in body / first frame); Origin + `Sec-Fetch-Site` checks planned | `chat_mount.rs::chat_mount_headers` (planned `cross_origin_post_403`, `cross_origin_ws_403`) | pending: `http.rs` |
| T7 | Token leakage | token in fragment; scrubber strips token and grants; UI drops fragment | `redaction.rs::token_and_grant_stripped`, UI `token_never_leaves_the_fragment`; planned `no_token_in_logs`, `referrer_policy_header` | scrub + UI covered; headers/logs pending: `http.rs` |
| T8 | Revocation lag / grant replay | share token cancelled → sockets close; grants dropped; every frame re-checks live state; sweeper for expiry | `e2e.rs::revoke_closes_socket_within_1s`, `e2e.rs::expiry_closes_socket_within_1s` | covered |
| T9 | Guest calls other RPC | no jsonrpsee on the chat host; five-frame `deny_unknown_fields` allowlist; 3 refusals → 4400; hello-first | `e2e.rs::guest_cannot_call_other_rpc`, `allowlist_fuzz.rs::allowlist_fuzz_arbitrary_json`, `allowlist_fuzz_binary_and_oversized`, `allowlist_fuzz_before_hello`, UI `guest_bundle_never_imports_rpc_bindings` | covered except one finding: `{"t":"ping",<extra fields>}` is answered `pong` (serde ignores `deny_unknown_fields` on the unit variant), so `guest_cannot_call_other_rpc` fails |
| T10 | Interact used to run tools | observe refuses `send`; ceiling carried in `GuestMessage`; send rate and queue caps | `e2e.rs::observe_cannot_send`, `limits.rs::send_rate_and_queue_caps`, `e2e.rs::ceiling_holds`, `e2e.rs::guest_turn_approval_goes_to_owner`, UI `approval_renders_as_waiting_card` | socket side covered; the capped guest turn, deny set use and approval routing are pending `agent::GuestInput` (`tools::SetTurnCap`/`SetTurnDeny` exist, with lane 1 unit tests) |
| T11 | Prompt injection by guests | wrapper + `neutralise_delimiters` planned | `e2e.rs::interact_send_is_attributed` | pending: `agent::GuestInput` (send bails) |
| T12 | Secret exfiltration via view | scrubber on every string; secret tool cards redacted; whole-text redaction of accumulated streamed text; reasoning dropped; approval args never sent; no `secrets.events` | `e2e.rs::secret_cards_and_values_redacted`, `redaction.rs::secret_value_in_tool_output_not_in_guest_frames`, `secret_show_card_redacted`, `split_secret_across_deltas_redacted`, `reasoning_never_projected`, `approval_args_never_sent`, `local_paths_removed_unless_exposed` | finding: a secret split across two deltas leaks its first half, because the first delta is flushed before the second arrives and nothing is held back (`split_secret_across_deltas_redacted` fails). The final text is redacted. |
| T13 | DoS | socket caps 20/4/200, frame 20/s burst 40, `MAX_IN`, `MAX_OUT`, `OUT_QUEUE`, `PAGE_MAX`, per-IP `/c/api/*` budget, argon2 semaphore + queue | `limits.rs::socket_caps_enforced`, `frame_flood_closes_4429`, `send_rate_and_queue_caps`, `history_page_capped_at_50`, `api_budget_per_ip`, `name_rules` | covered |
| T14 | File exfiltration via `/c/f` | handles only for projected files; canonical re-check; attachment for non-images | planned `file_handle_only_for_projected_files`, `path_traversal_refused` | pending: `http.rs` route (engine `files.rs` has unit tests only) |
| T15 | Agent shares without owner | `chat_share` HUMAN_ONLY + Destructive + APPROVAL_PREVIEW; `Consent::of_call()` required; in `DENIED_GUARDED_TOOLS` (`guard_gate.rs`) and the `approval_explain` invariant; key never returned | lane 1 unit tests in `tools`/`agent`; planned `chat_share_tool_without_consent_refused` | no lane-5 test (needs a running tool registry) |
| T16 | Switch off / Stop all | `on_stopped` → `end_all` closes sockets; creation re-runs `precheck`; `share_publish` refuses the `chat` label and `Source::Chat` | `e2e.rs::switch_off_ends_chat_shares`, `chat_mount.rs::stop_all_drops_chat_sockets`, `chat_mount.rs::share_publish_refuses_chat_label` | engine and mount stop covered. Finding: `publish_preview` does not refuse `Source::Chat` with no label, so `share_publish_refuses_chat_label` fails. Plugin wiring pending: no `ChatHandler` is installed yet. |
| T17 | Cookie scoping | no cookies issued by chatshare; `Source::Chat` dispatches before the share gate | `chat_mount.rs::chat_mount_headers` (a chat mount set to password + interstitial still reaches the handler with no `Set-Cookie`; with no handler the answer is 503) | proxy side covered; `http.rs` headers pending |

## Known gaps

- No `crates/chatshare/src/http.rs`: no router, no CSP/Referrer-Policy/nosniff headers, no
  Origin/`Sec-Fetch-Site` checks, no `/c/f` route, no guest bundle served.
- No `ChatHandler` installed and the plugin uses `NoMount`: `chat_share_create` refuses with
  "needs the share edge's chat host". The edge mount is untestable end to end.
- `turns::AgentSessions::send` bails: no `agent::GuestInput`, wrapper or capped guest turn yet.
  `PeerOrigin.guest` / `agent::ChatGuest` and `tools::SetTurnDeny` exist; `ApprovalRequested` has no
  `requested_by` field yet, and the `double` refusal is not in.
- No per-share queue cap of 10 (only `GUEST_QUEUE = 3` per socket).
- `hello.after` accepted and ignored; resumed guests re-read history.
