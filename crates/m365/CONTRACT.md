# crates/m365 — contract

Microsoft 365 tools for agents: read tools for calendar, people, mail, files and Teams, and,
when the owner turns write access on (`m365.writes`), seven write tools that draft, send, reply,
forward, create events, answer invitations and post to Teams chats (§3.1). Two ways to sign in,
chosen in Settings › Integrations › Microsoft 365 (`m365.backend`, §7):

- **browser** (default): no app registration. The theuth desktop app loads Outlook on the web in
  a hidden web view, the user's SSO signs it in (the window is shown only when interaction is
  needed), and the desktop captures the bearer tokens OWA itself sends to Microsoft Graph,
  Outlook REST and Teams presence. These tokens live in memory only — never on disk, in logs,
  transcripts or tool output.
- **direct**: theuth signs in itself (OAuth 2.0 authorization code + PKCE, loopback redirect, the
  system browser) as the public client "Microsoft Graph Command Line Tools"
  (`14d82eec-204b-4c2f-b7e8-296a70dab67e`), which the tenant admin approved. Microsoft Graph
  only; the refresh token is kept in theuth's encrypted vault, access tokens in memory.

Neither backend ever starts an interactive sign-in on its own: after a failed sign-in the engine
latches (§7.3) and only the user's press (Settings, the Attention item) signs in again.

This file is the contract every m365 lane codes to. Changes after the skeleton commit are
additive only (design 255 changed the scope from read-only to "read + gated writes", the owner's
2026-12-17 choice).

## 1. Tokens (`src/token.rs`)

```rust
pub enum Resource { Graph, Outlook, Presence, Teams }   // serde: "graph" | "outlook" | "presence" | "teams"
pub enum TokenError {
    NotSignedIn(String), NoHost, Unavailable(Resource), Other(String),
    // additive (fix plan F5/F6): a latched sign-in failure; final for the agent (§7.3)
    SigninFailed { reason: String, retry_after_s: Option<u64> },
}
#[async_trait] pub trait TokenSource: Send + Sync {
    async fn token(&self, resource: Resource) -> Result<String, TokenError>;   // no "Bearer " prefix
    fn invalidate(&self, resource: Resource);
    // A 401; `claims_challenge` = CAE `insufficient_claims`. Default: invalidate(resource).
    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool);
}
pub fn jwt_exp(token: &str) -> Option<u64>;   // `exp` claim, unverified
pub fn jwt_aud(token: &str) -> Option<String>;
pub fn jwt_scp(token: &str) -> Option<String>;      // delegated scopes, for 403 diagnostics
pub fn jwt_account(token: &str) -> Option<String>;  // "<tid>:<oid>"
pub fn audience_match(resource: Resource, aud: &str) -> AudienceMatch; // Matches | Contradicts | Unknown
```

`audience_match` treats URL and first-party app-id audiences alike (Graph
`00000003-0000-0000-c000-000000000000`, Outlook `00000002-0000-0ff1-ce00-000000000000`); an
unknown audience is accepted, only one naming another of our resources is refused.

The engine's implementation is `host::EngineTokenSource` (§4). Tests implement `TokenSource`
with a fixed token. Since design 255 a `TokenSource` reaches the client through the backend seam
(§7.1): `TokenBackend<T: TokenSource>` adapts it, unchanged on the wire.

## 2. Client (`src/client.rs`)

```rust
pub struct GraphClient { .. }
impl GraphClient {
    pub fn new(tokens: Arc<dyn TokenSource>) -> Self;     // GRAPH_BASE / OUTLOOK_BASE / PRESENCE_BASE
    pub fn with_base(tokens: Arc<dyn TokenSource>, graph_base: &str, outlook_base: &str) -> Self;
    pub fn with_presence_base(self, presence_base: &str) -> Self;
    pub fn with_teams_base(self, teams_base: &str) -> Self;   // additive (teams lane)
    pub async fn get_json(&self, res: Resource, path_or_url: &str) -> Result<Value, GraphError>;
    pub async fn get_json_with(&self, res, path_or_url, headers: &[(&str, &str)]) -> Result<Value, GraphError>;
    pub async fn post_json(&self, res: Resource, path: &str, body: &Value) -> Result<Value, GraphError>;
    pub async fn post_json_read_only(&self, res: Resource, path: &str, body: &Value) -> Result<Value, GraphError>; // query POSTs
    pub async fn get_bytes(&self, res: Resource, path_or_url: &str, accept: &str) -> Result<(String, Vec<u8>), GraphError>;
    pub async fn paged(&self, res: Resource, path: &str, max_items: usize) -> Result<Paged, GraphError>;
    pub async fn paged_with(&self, res, path, max_items, headers: &[(&str, &str)]) -> Result<Paged, GraphError>;
}
pub struct Paged { pub items: Vec<Value>, pub truncated: bool }
pub enum GraphError {
    Token(TokenError),
    Http { status: u16, code: Option<String>, message: String, request_id: Option<String> },
    Other(String),
    Throttled { retry_after_s: u64 },   // Retry-After > 30 s
}
impl GraphError { pub fn status(&self) -> Option<u16>; pub fn user_message(&self) -> String; }

// additive (design 255 §6.2): which API a tool family uses on the client's backend
impl GraphClient { pub fn route(&self, family: Family) -> Route; }
pub enum Route { Graph, OutlookRest }
pub enum Family { Mail, Calendar, PeopleSearch, Presence, TeamsFiles, Transcripts }
```

Routes per backend (`BackendKind::route`): browser → `OutlookRest` for `Mail`, `Calendar` and
`PeopleSearch` (Outlook on the web's Graph token carries no `Mail.*` / `Calendars.*` scope),
`Graph` for the rest; direct → `Graph` for every family (`/me/messages`, `/me/mailFolders`,
`/me/calendarView`, `/me/events`, `/me/people`, `/users`, `POST
/communications/getPresencesByUserId`, `/me/onlineMeetings/{id}/transcripts`). Each family
normalises both routes to the same tool output, plus a `backend` field (`"browser"` |
`"direct"`): ids from one backend are not valid on the other.

A `GraphError::Token(TokenError::SigninFailed { .. })` is final: `user_message` says not to call
Microsoft 365 tools again now and names Settings › Integrations › Microsoft 365, and
`tools::finish` adds `structured: {"error": "m365_signin_failed", "retryable": false,
"retry_after_s": N | null}`.

Bases are API roots: `https://graph.microsoft.com/v1.0`, `https://outlook.office.com/api/v2.0`,
`https://presence.teams.microsoft.com`, `https://substrate.office.com` (Teams). A relative `path`
is appended to the root of `res` (`/me/calendars?$top=100`). An absolute URL must be on the root's
own origin or https on one of the resource's known hosts (Graph: `graph.microsoft.com`; Outlook:
`outlook.office.com`, `outlook.office365.com`, `outlook.cloud.microsoft`; Presence:
`presence.teams.microsoft.com`; Teams: `substrate.office.com`; subdomains included) — anything
else is refused before a token is attached.

Behaviour:
- Every request sends `Authorization: Bearer <token>` (marked sensitive) and
  `Prefer: outlook.timezone="UTC"` (Graph: `outlook.timezone="UTC", IdType="ImmutableId"`, so ids
  survive folder moves); times come back in UTC and tools convert them with
  `tools::local_time` / `tools::local_time_obj`. Extra `Prefer` values (e.g.
  `outlook.body-content-type="text"`) go through `get_json_with` / `paged_with` and are joined
  into the same single `Prefer` header (`, `-separated). In wiremock tests match it with
  `headers("prefer", vec![...])` (wiremock splits on commas).
- 401 → parse `WWW-Authenticate`, `TokenSource::invalidate_after_rejection(res, claims_challenge)`
  and one retry with a new token (one 401 cycle per request).
- 403 → never invalidated or retried: a missing permission of the token OWA holds, not a sign-in
  problem. The message (and the `warn` log) carries the token's `scp`.
- 429 (any method) and 503 / 504 (GET and `post_json_read_only` only: anything else may already
  have acted) → wait `Retry-After` (seconds or HTTP date; default 2 s, 4 s), at most 2 retries; a
  `Retry-After` over 30 s is not waited out but returned as `GraphError::Throttled`. A GET is resent
  once after a transport error (not a timeout).
- At most 4 requests per resource in flight (Exchange's per-mailbox budget is shared with the
  user's own Outlook tab).
- Query times are UTC instants with `Z` (`tools::query_time`); `tools::enc` percent-encodes `+`
  and spaces. Collections are read with an explicit `$top` and `@odata.nextLink`; never combine
  `$search` with `$orderby`/`$filter`/`$skip` on Outlook REST; time windows use `calendarView`,
  not `/events`.
- No cookie store; reqwest drops `Authorization` on a cross-host redirect.
- `ConsistencyLevel: eventual` when the query has `$search` or `$count` (or the path ends in `/$count`).
- `paged` follows `@odata.nextLink` only on the same scheme+host+port that served the page; a
  foreign link stops paging with `truncated: true`. `truncated` is also set when the cap cut items.
- Errors parse `{"error":{"code","message","innerError":{"request-id"}}}` and the `request-id`
  header.
- Logging (`target: "m365"`): `warn` on every failed request with resource, method, URL path (no
  query string; segments with `@` or longer than 40 characters become `…`), status, error code,
  request id; `info` on 401 retries and throttling; `debug` on
  success with elapsed ms. Never the token, never request bodies.

## 3. Tools (`src/tools/`)

`ToolSpec` is the engine's native tool type:

```rust
pub type ToolSpec = ::tools::DynTool;   // Arc<dyn tools::ErasedTool>; any `impl tools::Tool` coerces
```

One module per family — `calendar.rs`, `people.rs`, `mail.rs`, `files.rs`, `teams.rs` — each with

```rust
pub fn tools() -> Vec<ToolSpec>   // e.g. vec![Arc::new(CalendarViewTool), ...]
```

`tools::all()` concatenates the families and `M365Plugin::start` registers every tool on the
engine's `ToolRegistry` (`RegisterTool`), plus the prompt block `m365::PROMPT`. Adding a tool to
a family's `tools()` list is the only wiring needed.

Pattern for a tool (see `tools/calendar.rs`):

```rust
#[derive(Deserialize, JsonSchema)] pub struct FooArgs { .. }      // doc comments = what the model reads
pub struct FooTool;
#[async_trait]
impl tools::Tool for FooTool {
    const NAME: &'static str = "m365_foo";
    const RISK: Risk = Risk::ReadOnly;                              // read tools; write tools: §3.1
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FooArgs;
    fn description(&self) -> String { .. }
    async fn call(&self, args: FooArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        // `run` fetches the client, records this tool + session for the sign-in item, and finishes.
        Ok(super::run(&cx, Self::NAME, |c| async move { foo(&c, args).await }).await)
    }
}
pub async fn foo(c: &GraphClient, args: FooArgs) -> Result<Value, GraphError> { .. }  // tested with wiremock
```

Runtime access: `tools::client() -> Result<Arc<GraphClient>, GraphError>` returns the client the
plugin installed (`m365::install` / `m365::client_handle`). Tests never touch the global: they
build `GraphClient::with_base(Arc::new(FixedToken), &server.uri(), &server.uri())` and call the
family's `async fn` directly.

Helpers in `tools/mod.rs`: `run` (the `call` body above), `finish` (JSON text + `structured`, or `GraphError::user_message`),
`local_time`, `local_time_obj`, `parse_time_arg` (RFC 3339 / local date-time / local date),
`query_time`, `enc` (percent-encoding), `odata_str` (quoted OData literal), `local_zone_name`.

Output rules: compact JSON with only useful fields; times RFC 3339 in the user's local zone with
offset; web links / join URLs included; lists carry `truncated` and, when true, a `hint` telling
the model how to narrow. Errors say what the user must do (`GraphError::user_message`).

Tool names start with `m365_` (`m365_calendar_view`, `m365_person`, `m365_meeting_*`, ...); the
`m365` tool category covers the prefix.

### 3.1 Write tools (design 255 §3, §4)

Registered only while `m365.writes` is on (`tools::apply_writes(&registry, writes,
always_ask_sends)`, at the plugin's start and live from `m365_writes_set`; `tools::write_tools()`,
`tools::WRITE_TOOLS`, `tools::SEND_TOOLS`). They work on both backends, each on its route (§2).

| Tool | Risk | Approval card |
|---|---|---|
| `m365_mail_draft` | `Mutating` | none (like `mail_draft`) |
| `m365_mail_send` | `Destructive`, `APPROVAL_PREVIEW` | from, recipients, subject, attachments, body (first 400 chars) |
| `m365_mail_reply` (`reply_all`, `draft` default **true**) | `Destructive`, preview | mode, from, recipients, subject, attachments |
| `m365_mail_forward` (`draft` default **true**) | `Destructive`, preview | mode, from, recipients, subject, attachments |
| `m365_calendar_create_event` | `Destructive`, preview | subject, when, attendees ("No invitations (only your calendar)"), teams_meeting, calendar |
| `m365_calendar_respond` | `Destructive`, preview | event, organizer, when, response, comment, send_response |
| `m365_chat_send` | `Destructive`, preview | chat, text (first 400 chars), importance |

- Every write goes through `post_json` (never resent after a 503/504; a 429 is resent).
- `tools::SEND_TOOLS` are the six `Destructive` ones. With `m365.always_ask_sends` on (default)
  they are in the harness-wide `tools.always_ask` (`tools::set_send_always_ask`, the registry's
  `SetAlwaysAsk { session: None, .. }`), so they ask even under `tools.approvals: false`. Turning
  writes on adds them to always-ask before registering the tools (fail closed). `mail_*` and
  `m365_mail_draft` are never forced into always-ask (owner ruling 255 §11.1.3).

## 4. Engine ↔ desktop token round trip

Engine → desktop requests are events on the engine's wire feed (same shape as
`WebViewCallRequested` / `answer_web_view_call`); the desktop answers with an RPC method. Both
events are `Exposure::Internal` and carry no token.

| Direction | Name | Payload |
|---|---|---|
| engine → desktop (event) | topic `m365.token-request` (`wire::M365TokenRequest`) | `{ "type": "M365TokenRequest", "id": "<uuid>", "resource": "graph"\|"outlook"\|"presence"\|"teams", "timeout_ms": 600000, "after_rejection": false, "claims_challenge": false }` |
| engine → desktop (event) | topic `m365.token-invalidate` (`wire::M365TokenInvalidate`) | `{ "type": "M365TokenInvalidate", "resource": "graph" }` |
| engine → desktop (event) | topic `m365.signin-show` (`wire::M365SigninShow`) | `{ "type": "M365SigninShow", "machine": "Sky's MacBook" \| null }` — raise and focus the sign-in window (ignore when `machine` names another machine) |
| engine → desktop (event, additive) | topic `m365.token-cancel` (`wire::M365TokenCancel`) | `{ "type": "M365TokenCancel", "id": "<uuid>", "resource": "outlook" }` — the tool call that made request `id` was dropped (fix plan F8): drop its waiter; stop the load when nothing waits and the window is hidden |
| engine → listeners (event, additive) | topic `m365.signed-in` (`wire::M365SignedIn`) | `{ "type": "M365SignedIn" }` — the user signed in explicitly and the latch was lifted (§7.3); re-read `m365_status` |
| desktop → engine (RPC, owner) | `m365_signin_show(machine?) -> bool` | the Attention item's "Show sign-in window" action; publishes `m365.signin-show` |
| desktop → engine (RPC, owner, additive) | `m365_signin_reset() -> bool` | the desktop calls it from its explicit sign-in entry points (Settings Sign in, Switch account, the Inbox action): lifts the latch, drops the timed-out Attention item, publishes `m365.signed-in` |
| desktop → engine (RPC, owner) | `m365_token_answer(id, answer) -> bool` | `answer` is one of `{ "kind": "claimed", "client": "<install id>" }`, `{ "kind": "signin_required", "machine": "<host name>" }`, `{ "kind": "token", "token": "<jwt>", "expires_at_ms": 1800000000000, "origin": "https://graph.microsoft.com", "account": "<tid>:<oid>" }`, `{ "kind": "failed", "error": "not_signed_in"\|"unavailable"\|"other", "message": "..." }` |

Semantics (`host.rs`):
- The engine publishes `m365.token-request` and waits `CLAIM_WAIT` (3 s) for an answer. A
  desktop that has a fresh token answers `token` at once. One that needs longer (web view
  loading, the user has to sign in) answers `claimed` first; the engine then waits `timeout_ms`
  from the claim (`m365.signin_wait_secs`, default 600 s = 10 minutes).
- `signin_required {machine}`: send it the moment the sign-in window is shown. It keeps the claim
  (and claims an unclaimed request for this connection, restarting the wait) and raises the
  Attention item of §4.1. The first `claimed` wins and binds the request to that connection
  (later claims get `false`); `token` / `failed` are taken from the claimer, or from anyone
  while unclaimed.
- Nothing within `CLAIM_WAIT` → `TokenError::NoHost`. Claimed but no answer in time →
  `TokenError::NotSignedIn`. `failed` maps `not_signed_in` → `NotSignedIn(message)`,
  `unavailable` → `Unavailable(resource)`, `other` → `Other(message)`.
- `after_rejection: true` means Microsoft rejected the previous token for that resource with a
  401: answer with a token captured after the rejection, not the same one. `claims_challenge:
  true` means the 401 was a CAE claims challenge (revoked mid-life): if a reload serves the same
  token again, show the window for an interactive sign-in instead of answering.
- `account` (`tid:oid`, no personal data; default read from the token) pins the account: when it
  changes the engine drops every cached token (logged as a short hash, never the ids).
- The engine refuses an opaque (non-JWT) token as a personal Microsoft account (unsupported), and
  a token whose `aud` names another of our resources; it accepts unknown audiences.
- `m365.token-invalidate` follows every 401: drop the cached token for `resource`.
- The engine caches each token in memory until 5 minutes before its JWT `exp`. Concurrent tool calls share one in-flight request per
  resource.
- The desktop must answer only with tokens captured from a pinned Outlook page to a known host
  of that resource (`M365Origins.Classify` in opencalendarcompanion).
- `teams` (added by the teams lane, additive): a bearer token a pinned **Teams on the web** page
  (`teams.cloud.microsoft`, `teams.microsoft.com`) sends to `substrate.office.com` — Teams' own
  Substrate calls (MSAL caches it under scope `https://substrate.office.com/SubstrateSearch-Internal.ReadWrite`;
  msteams-mcp refreshes it as `https://substrate.office.com/.default`). Pick it by request host,
  not by `aud`. Used for the Substrate `WorkingSetFiles` API (meeting recordings with their
  transcripts). A desktop that does not capture Teams answers `failed` / `unavailable`; the
  tools then say so and fall back to Graph. Evidence: `TEAMS-TOKENS.md`.
- An engine with no desktop app connected (headless server, iOS) answers every tool with
  "Open the theuth desktop app and sign in to Microsoft 365 when prompted".

### 4.1 The "Sign in to Microsoft 365" Attention item (`src/alert.rs`)

- Raised on the first `signin_required`: ONE item (`id` `m365_signin`, kind `blocked`, no task)
  however many requests/resources wait; title "Sign in to Microsoft 365"; detail names the
  machine, the waiting tool (`m365::tools::run` records tool + session in the task-local
  `alert::WAITER`) and how many more requests wait; `session` is the waiting session. One action
  "Show sign-in window" → RPC `m365_signin_show {machine}` → event `m365.signin-show`.
- Cleared when every waiting request got its token, or failed (the window was closed: answer
  `failed` / `not_signed_in`).
- When the wait times out the item becomes `m365_signin_failed:<ms>` "Microsoft 365 sign-in timed
  out" with the retry hint, no action, leaving the inbox after 1 hour.
- Registered as a `roster::attention::Source`; each change asks the inbox to re-gather
  (`ForceRecheck`). An engine without the Attention actor shows no item (logged).

### 4.2 Platforms (desktop side, lane m365-token)

macOS (WKWebView), Windows (WebView2) and Linux (WebKitGTK via wry: an initialization script
that reports the `Authorization` header of requests to known hosts, and a persistent per-window
data directory so the SSO session survives restarts). Platform code is behind
`cfg(target_os)`. iOS does not link this crate. Any capability a platform cannot provide is
listed here by the desktop lane.

Logs (`target: "m365"`, info): each request (id, resource, after_rejection), the claim (client),
each token received (resource, origin, `aud`, seconds to expiry), each failure (error class,
message), timeouts. Never the token.

### 4.3 Non-goals

Browser backend: header capture only, memory only. The desktop never scrapes MSAL's localStorage
cache (MSAL v4 encrypts it) and nobody replays OWA's refresh tokens (SPA refresh tokens need a
spoofed `Origin`, die after 24 h, and would put a long-lived credential on disk). No device-code
fallback. (The direct backend's refresh token is its own, from its own sign-in, kept in the vault:
§7.2.)

## 5. Wiring and config

- Crate feature: `theuth` has a feature `m365` (`dep:m365`), part of the default `full` (not `lite`); `M365Plugin` is in both
  engine plugin lists and `m365::rpc_module` in the RPC composition behind it. iOS
  (`desktop/src/ios_engine.rs`) does not include it.
- Config section `m365:` (all optional): `enabled` (default `true`), `graph_base`,
  `outlook_base`, `signin_wait_secs` (default 600), and (design 255 §8):

  ```yaml
  m365:
    backend: browser          # browser | direct
    writes: false             # registers the write tools (§3.1)
    always_ask_sends: true    # tools::SEND_TOOLS in tools.always_ask
    direct:
      tenant_id: null         # null: the "organizations" authority
      scopes: null            # null: the default set for the current `writes` (§7.2)
  ```

  `M365Config { backend: BackendKind, writes: bool, always_ask_sends: bool, direct: DirectConfig
  { tenant_id: Option<String>, scopes: Option<Vec<String>> }, .. }`. The plugin keeps the live copy
  (`m365::config()`, `m365::update_config`); Settings writes single keys with
  `runtime::write_config_value` and applies them live (§7.4), with no restart.

## 6. Desktop side (`crates/desktop/src/m365`)

- Served by the desktop **shell in Rust**, not the UI: it opens its own owner WebSocket to the
  **local engine only** (`launch::Launch::peek`, the engine this app launched or found on this
  machine), `subscribe_topics(["m365.token-request", "m365.token-invalidate", "m365.signin-show",
  "m365.token-cancel"])`, and answers `m365_token_answer` on that socket. Reconnects with backoff (1 s doubling to 30 s) and
  subscribes again after an engine restart. An engine the UI is linked to on another machine gets no
  answer from this app (→ `NoHost` there). Tokens never pass through the UI's JavaScript.
- Answers: a usable cached token of its page's current load → `token` at once. Otherwise `claimed`
  (within 3 s), then the pinned Outlook URL is reloaded in the hidden `m365` window (never while a
  sign-in is on screen or in progress: the request joins it) and only a token captured **after** the
  request began answers it. While a claimed request waits, every time the sign-in window comes on
  screen the desktop sends `{ "kind": "signin_required", "machine": "<hostname>" }` for it (the claim
  stays). The wait is the request's `timeout_ms`: no token 20 s after the load, or a sign-in page that
  needs the user, shows the window; a load that captured other tokens but none for this resource (and
  nobody signing in) answers `unavailable` at 45 s. Closing the window answers `not_signed_in`.
- **Additive answer field** `token.account`: `"<tid>:<oid>"` of the token's account (ids, no names),
  when readable. The desktop pins tenant **and** `oid` from the first token and refuses others until
  Switch account / Sign out (which clear the window's data store).
- `m365.signin-show` (any payload): the desktop shows, raises and focuses the sign-in window.
- `after_rejection`, `claims_challenge` (additive request flag, read if present) and
  `m365.token-invalidate`: the desktop drops its token for the resource and refuses that same token
  string if OWA sends it again; if OWA does resend it while a request waits, the sign-in window is
  shown (only an interactive sign-in replaces a revoked token).
- `expires_at_ms` is the JWT `exp` × 1000 (45 min from capture when the JWT has no `exp`); `origin`
  is the request origin the token was captured from. Non-JWT (opaque, personal-account) tokens are
  never answered.
- Fails fast with `other` and a sentence for the user (until the next explicit sign-in) when the
  window's top-level page lands on: a Defender for Cloud Apps proxy (`*.mcas.ms`), a US Government
  cloud (`*.office365.us`, `login.microsoftonline.us`, `webmail.apps.mil`), 21Vianet
  (`*.outlook.cn`, `login.partner.microsoftonline.cn`), or a personal account (`outlook.live.com`).
- Capture per platform: every platform injects a document-start script in the main frame that wraps
  `fetch` / `XMLHttpRequest` on Outlook pages, logs a probe for requests without `Authorization`,
  and makes `window.close()` a no-op (Microsoft sign-in calls it at MFA). A `window.open` to a
  Microsoft sign-in or Outlook page loads in place; anything else opens in the system browser.
  - Windows (WebView2): additionally `WebResourceRequested` with source kinds `ALL`, which sees
    dedicated/shared workers and service workers. Service workers stay on.
  - macOS (WKWebView) and Linux (WebKitGTK): wry exposes no request interception, and page hooks do
    not see worker or service-worker fetches, so the script refuses service-worker registration in
    this window (and removes existing ones): OWA then calls its APIs from the page. A token OWA sends
    only from a dedicated Worker is not seen there (`unavailable`).
- Sign-in loop guards (fix plan F1–F4, F7, F8):
  - **Navigation (F1).** A top-level https page outside the pinned Outlook/Teams pages loads only while a
    sign-in is in progress, when it follows the site's own page while a request waits or the window is
    visible (an IdP reached by server redirect), or when its origin is a learned IdP origin (one visited
    during a sign-in that stored a token; process lifetime, cleared by Switch account and Sign out).
    Plain http pages are always refused. IdP hops are logged as origin + path, never the query.
  - **Loop stop (F2).** The second refusal of one origin within a load, or the third refusal within
    30 s, stops the sign-in: the broker is blocked with "Microsoft 365 sign-in was redirected to
    <host>, which theuth's sign-in window could not follow. Open theuth Settings › Integrations ›
    Microsoft 365 and press Sign in.", the window is hidden and unloaded.
  - **No system browser for refused loads (F3).** Only a page's `window.open` to another site opens in
    the system browser, at most once per origin and three times in total per 60 s.
  - **Explicit-only unblock (F4).** A block is lifted only by Settings Sign in, Switch account or the
    Inbox action; each also calls the engine RPC `m365_signin_reset` (params `[]`). An automatic prompt
    never lifts it.
  - **OAuth error redirects (F7).** `error` / `error_description` in a committed top-level URL's query
    or fragment stop the sign-in with "Microsoft sign-in returned <error>: AADSTSnnnn"
    (`interaction_required`, `login_required`, `consent_required` excepted).
  - **Cancel (F8).** `m365.token-cancel { id }` drops that request's waiter without an answer and unloads
    the window when nothing else waits and it is hidden.
  - **Status.** The desktop's `m365_status` / `m365-status` payload carries `error: string | null` (the
    block reason) and `blocked_until_sign_in: bool`; Settings › Integrations › Microsoft 365 shows them
    with a red dot.
  - Not done: detecting an IdP's 403 page by its content (needs a security review).
- Non-goals: no MSAL localStorage scraping, no refresh-token replay, nothing written to disk but the
  window's cookies (its own data store).
- Config: none needed. `THEUTH_M365_OWA_URL` (environment of the desktop app) may pick another Outlook
  on the web URL of the commercial cloud (`outlook.office365.com`, `outlook.cloud.microsoft`);
  anything else falls back to `https://outlook.office.com/mail/`.
- `teams` (TEAMS-TOKENS.md §3): a second hidden window `m365-teams` loads
  `https://teams.cloud.microsoft/` only when a `teams` token is requested; its pinned pages are
  `teams.cloud.microsoft` and `teams.microsoft.com`. The token is the `Authorization: Bearer` header
  that page sends to `substrate.office.com` (chosen by request host; audience not checked). A token
  whose `scp` names `SubstrateSearch` is preferred: once one is cached for the load, others do not
  replace it. Both windows share one data store, so one Microsoft sign-in serves Outlook and Teams;
  each window has its own load epoch, prompt, give-up and idle unload. `m365.signin-show` shows the
  window(s) a request waits on (Outlook when none). OWA's own search token is **not** offered as
  `teams` (unverified inference in TEAMS-TOKENS.md §2).

## 7. Backends, latch and Settings (design 255 §6–§8, owner rulings §11.1)

### 7.1 The seam (`src/backend/`)

```rust
pub enum BackendKind { Browser, Direct }            // serde: "browser" | "direct"; as_str(), route(Family)
#[async_trait] pub trait M365Backend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn resources(&self) -> &'static [Resource];      // browser: Graph, Outlook, Presence, Teams; direct: Graph
    fn scopes(&self, resource: Resource) -> Option<Vec<String>>;   // granted delegated scopes, when known
    async fn status(&self) -> BackendStatus;         // Settings and m365_status
    async fn send(&self, req: AuthedRequest<'_>) -> Result<RawResponse, GraphError>;   // one authenticated exchange
    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool);
}
pub struct BackendStatus {                           // Serialize + JsonSchema; never a token
    kind: BackendKind, signed_in: bool,
    account: Option<String>,                         // direct: preferred_username; browser: "<tid>:<oid>"
    scopes: Vec<String>, latched: Option<LatchInfo>,
    detail: Option<String>,                          // one sentence: what is missing / what to do
}
pub struct LatchInfo { reason: String, since_ms: i64, retry_after_ms: Option<i64> }   // src/latch.rs
```

`GraphClient` keeps everything policy-shaped (bases, origin pinning, `Prefer`, 401/429/503 rules,
paging, the per-resource cap) and calls `backend.send` for the wire. `TokenBackend<T: TokenSource>`
adapts any token source; the browser path through it is byte-for-byte what it was. A resource the
backend does not serve (Outlook on the direct backend) is `Unavailable`, never a sign-in.

The installed client is swappable: `m365::client_handle()` returns the current one;
`m365::set_backend(kind)` swaps to the prebuilt client of `kind` and clears the latch. Calls in
flight finish on the old backend. `m365::status()` is the installed backend's `BackendStatus`.

### 7.2 Direct sign-in (`src/backend/direct.rs`)

- Public client "Microsoft Graph Command Line Tools", client id
  `14d82eec-204b-4c2f-b7e8-296a70dab67e`; authority
  `https://login.microsoftonline.com/<m365.direct.tenant_id | "organizations">/oauth2/v2.0`;
  authorization code + PKCE (S256), loopback redirect on the engine's host, the system browser
  (5 minutes to finish). Admin consent for the app is granted in the tenant.
- Scopes (`m365.direct.scopes` overrides): `offline_access`, `User.Read People.Read
  User.ReadBasic.All Mail.Read Calendars.Read Chat.Read Files.Read.All Sites.Read.All
  OnlineMeetings.Read OnlineMeetingArtifact.Read.All Presence.Read.All
  OnlineMeetingTranscript.Read.All OnlineMeetingRecording.Read.All` (transcripts on both backends,
  ruling §11.1.5); with `m365.writes` also `Mail.ReadWrite Mail.Send Calendars.ReadWrite
  ChatMessage.Send`. `m365::set_writes(on)` changes the set the **next** sign-in asks for; until
  then `status().detail` lists the missing scopes.
- The refresh token lives in theuth's encrypted vault; access tokens in memory until 5 minutes
  before `exp`. Refresh is silent (`grant_type=refresh_token`, one in flight). A failed refresh
  (`invalid_grant`, revoked, consent withdrawn) latches and reports `signed_in: false`: the
  backend **never** opens a browser on its own.
- `m365::direct_sign_in() -> Result<BackendStatus, GraphError>` (the only interactive path; a
  newer call cancels an older one; success runs `host::signin_reset`) and
  `m365::direct_sign_out() -> Result<(), GraphError>` (forgets the vault entry and cached tokens).

### 7.3 Latch (`src/latch.rs`, fix plan F5/F6)

One latch per engine, in front of every backend: after a failed sign-in no acquisition starts
for 60 s, doubling per consecutive failure up to 15 minutes (or until an explicit sign-in, for
failures that need the user), and every call answers `TokenError::SigninFailed` at once without
publishing anything. A success resets it; an explicit sign-in (`m365_signin_reset`, a direct
sign-in, a backend switch) clears it. `Unavailable` and `NoHost` do not latch.

### 7.4 Settings › Integrations › Microsoft 365 (RPCs, `src/rpc.rs`)

Shown on every client (the direct backend is engine-side); the browser method's Sign in / Switch
account / Sign out buttons drive the desktop shell's window and show in the desktop app only.
Settings › Tools › Browser links to it. Owner connections only:

| RPC | Does |
|---|---|
| `m365_status() -> M365Settings` | `{ running, backend, writes, always_ask_sends, account: BackendStatus \| null, signing_in, signin_error }` |
| `m365_backend_set(backend) -> M365Settings` | writes `m365.backend`, `m365::set_backend` (live, clears the latch); starts no sign-in |
| `m365_writes_set(on) -> M365Settings` | `tools::apply_writes` on the running registry, then writes `m365.writes`, `m365::set_writes` |
| `m365_always_ask_sends_set(on) -> M365Settings` | `tools::set_send_always_ask`, then writes `m365.always_ask_sends` |
| `m365_direct_signin() -> M365Settings` | the user's press: starts `m365::direct_sign_in` in the background and answers `signing_in: true`; the outcome shows in `m365_status` (`signin_error` on failure) |
| `m365_direct_signout() -> M365Settings` | `m365::direct_sign_out` |
| `m365_signin_reset() -> bool` | §4 |

A setter whose live step fails leaves config.yaml unchanged. No sign-in starts anywhere except
`m365_direct_signin` and the desktop's own buttons.
