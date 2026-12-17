# crates/m365 — contract

Read-only Microsoft 365 tools for agents. No app registration: the theuth desktop app loads
Outlook on the web in a hidden web view, the user's SSO signs it in (the window is shown only
when interaction is needed), and the desktop captures the bearer tokens OWA itself sends to
Microsoft Graph, Outlook REST and Teams presence. Tokens live in memory only — never on disk,
in logs, transcripts or tool output.

This file is the contract every m365 lane codes to. Changes after the skeleton commit are
additive only.

## 1. Tokens (`src/token.rs`)

```rust
pub enum Resource { Graph, Outlook, Presence, Teams }   // serde: "graph" | "outlook" | "presence" | "teams"
pub enum TokenError { NotSignedIn(String), NoHost, Unavailable(Resource), Other(String) }
#[async_trait] pub trait TokenSource: Send + Sync {
    async fn token(&self, resource: Resource) -> Result<String, TokenError>;   // no "Bearer " prefix
    fn invalidate(&self, resource: Resource);
}
pub fn jwt_exp(token: &str) -> Option<u64>;   // `exp` claim, unverified
pub fn jwt_aud(token: &str) -> Option<String>;
```

The engine's implementation is `host::EngineTokenSource` (§4). Tests implement `TokenSource`
with a fixed token.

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
    pub async fn get_bytes(&self, res: Resource, path_or_url: &str, accept: &str) -> Result<(String, Vec<u8>), GraphError>;
    pub async fn paged(&self, res: Resource, path: &str, max_items: usize) -> Result<Paged, GraphError>;
    pub async fn paged_with(&self, res, path, max_items, headers: &[(&str, &str)]) -> Result<Paged, GraphError>;
}
pub struct Paged { pub items: Vec<Value>, pub truncated: bool }
pub enum GraphError {
    Token(TokenError),
    Http { status: u16, code: Option<String>, message: String, request_id: Option<String> },
    Other(String),
}
impl GraphError { pub fn status(&self) -> Option<u16>; pub fn user_message(&self) -> String; }
```

Bases are API roots: `https://graph.microsoft.com/v1.0`, `https://outlook.office.com/api/v2.0`,
`https://presence.teams.microsoft.com`, `https://substrate.office.com` (Teams). A relative `path`
is appended to the root of `res` (`/me/calendars?$top=100`). An absolute URL must be on the root's
own origin or https on one of the resource's known hosts (Graph: `graph.microsoft.com`; Outlook:
`outlook.office.com`, `outlook.office365.com`, `outlook.cloud.microsoft`; Presence:
`presence.teams.microsoft.com`; Teams: `substrate.office.com`; subdomains included) — anything
else is refused before a token is attached.

Behaviour:
- Every request sends `Authorization: Bearer <token>` (marked sensitive) and
  `Prefer: outlook.timezone="UTC"`; times come back in UTC and tools convert them with
  `tools::local_time` / `tools::local_time_obj`. Extra `Prefer` headers (e.g.
  `outlook.body-content-type="text"`) go through `get_json_with` / `paged_with`.
- 401 → `TokenSource::invalidate(res)` and one retry with a fresh token.
- 429 / 503 → wait `Retry-After` (seconds or HTTP date; default 2 s, 4 s), each wait capped at
  30 s, at most 2 retries.
- `ConsistencyLevel: eventual` when the query has `$search` or `$count` (or the path ends in `/$count`).
- `paged` follows `@odata.nextLink` only on the same scheme+host+port that served the page; a
  foreign link stops paging with `truncated: true`. `truncated` is also set when the cap cut items.
- Errors parse `{"error":{"code","message","innerError":{"request-id"}}}` and the `request-id`
  header.
- Logging (`target: "m365"`): `warn` on every failed request with resource, method, URL path (no
  query string), status, error code, request id; `info` on 401 retries and throttling; `debug` on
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
    const RISK: Risk = Risk::ReadOnly;                              // every m365 tool is read-only
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FooArgs;
    fn description(&self) -> String { .. }
    async fn call(&self, args: FooArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(match super::client() {
            Ok(c) => super::finish(foo(&c, args).await),
            Err(e) => super::finish(Err(e)),
        })
    }
}
pub async fn foo(c: &GraphClient, args: FooArgs) -> Result<Value, GraphError> { .. }  // tested with wiremock
```

Runtime access: `tools::client() -> Result<Arc<GraphClient>, GraphError>` returns the client the
plugin installed (`m365::install` / `m365::client_handle`). Tests never touch the global: they
build `GraphClient::with_base(Arc::new(FixedToken), &server.uri(), &server.uri())` and call the
family's `async fn` directly.

Helpers in `tools/mod.rs`: `finish` (JSON text + `structured`, or `GraphError::user_message`),
`local_time`, `local_time_obj`, `parse_time_arg` (RFC 3339 / local date-time / local date),
`query_time`, `enc` (percent-encoding), `odata_str` (quoted OData literal), `local_zone_name`.

Output rules: compact JSON with only useful fields; times RFC 3339 in the user's local zone with
offset; web links / join URLs included; lists carry `truncated` and, when true, a `hint` telling
the model how to narrow. Errors say what the user must do (`GraphError::user_message`).

Tool names are `m365_<family>_<verb>` (`m365_calendar_view`, `m365_people_search`, ...). The
`m365` tool category covers the `m365_` prefix.

## 4. Engine ↔ desktop token round trip

Engine → desktop requests are events on the engine's wire feed (same shape as
`WebViewCallRequested` / `answer_web_view_call`); the desktop answers with an RPC method. Both
events are `Exposure::Internal` and carry no token.

| Direction | Name | Payload |
|---|---|---|
| engine → desktop (event) | topic `m365.token-request` (`wire::M365TokenRequest`) | `{ "type": "M365TokenRequest", "id": "<uuid>", "resource": "graph"\|"outlook"\|"presence"\|"teams", "timeout_ms": 180000, "after_rejection": false }` |
| engine → desktop (event) | topic `m365.token-invalidate` (`wire::M365TokenInvalidate`) | `{ "type": "M365TokenInvalidate", "resource": "graph" }` |
| desktop → engine (RPC, owner) | `m365_token_answer(id, answer) -> bool` | `answer` is one of `{ "kind": "claimed", "client": "<install id>" }`, `{ "kind": "token", "token": "<jwt>", "expires_at_ms": 1800000000000, "origin": "https://graph.microsoft.com" }`, `{ "kind": "failed", "error": "not_signed_in"\|"unavailable"\|"other", "message": "..." }` |

Semantics (`host.rs`):
- The engine publishes `m365.token-request` and waits `CLAIM_WAIT` (3 s) for an answer. A
  desktop that has a fresh token answers `token` at once. One that needs longer (web view
  loading, the user has to sign in) answers `claimed` first; the engine then waits `timeout_ms`
  (180 s) from the claim. The first `claimed` wins and binds the request to that connection
  (later claims get `false`); `token` / `failed` are taken from the claimer, or from anyone
  while unclaimed.
- Nothing within `CLAIM_WAIT` → `TokenError::NoHost`. Claimed but no answer in time →
  `TokenError::NotSignedIn`. `failed` maps `not_signed_in` → `NotSignedIn(message)`,
  `unavailable` → `Unavailable(resource)`, `other` → `Other(message)`.
- `after_rejection: true` means Microsoft rejected the previous token for that resource with a
  401: answer with a token captured after the rejection, not the same one.
- `m365.token-invalidate` follows every 401: drop the cached token for `resource`.
- The engine caches each token in memory until 2 minutes before its JWT `exp` (falls back to
  `expires_at_ms`, then 5 minutes). Concurrent tool calls share one in-flight request per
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

Logs (`target: "m365"`, info): each request (id, resource, after_rejection), the claim (client),
each token received (resource, origin, `aud`, seconds to expiry), each failure (error class,
message), timeouts. Never the token.

## 5. Wiring and config

- Crate feature: `theuth` has a default-on feature `m365` (`dep:m365`); `M365Plugin` is in both
  engine plugin lists and `m365::rpc_module` in the RPC composition behind it. iOS
  (`desktop/src/ios_engine.rs`) does not include it.
- Config section `m365:` (all optional): `enabled` (default `true`), `graph_base`,
  `outlook_base`.
