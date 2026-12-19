# Microsoft 365 sign-in: the Okta 403 window storm — root cause and fix plan

Status: **plan, not implemented · 2026-12-18.** Written against `main` `d1e1256ba` ("release: v2.50.2"). Documents only:
no code was changed, built or tested. Every `path#Lx-Ly` below was read at that commit.

## 1. What happened (from the logs, not from memory)

On 2026-12-18 at 22:47:40 UTC one `m365_mail_search` call asked the engine for an `outlook` token. The engine published
**one** request; the desktop claimed it; nothing else on the engine side retried. Everything that followed happened
inside the desktop shell's hidden sign-in window.

`~/.theuth/logs/desktop.log.2026-12-18`, lines 99–218 (abridged):

```
22:47:40.261  engine: token request id=01a28b56-efe4-… resource="outlook"
22:47:40.280  loading Outlook on the web  load=1  url=https://outlook.office.com
22:47:40.676  page loaded  page=https://outlook.cloud.microsoft
22:47:44.311  refused a top-level page load  to=https://tradeweb.okta.com
22:47:44.484  page loaded  page=https://outlook.cloud.microsoft
22:47:46.156  refused a top-level page load  to=https://tradeweb.okta.com
   … the same pair every 0.4–1.9 s …
22:48:00.279  no token 20 s after load → showing the sign-in window
22:48:01.353  refused a top-level page load  to=https://tradeweb.okta.com
22:48:01.353  a link opens in the system browser  to=https://tradeweb.okta.com
   … refused + "opens in the system browser" every 0.4–2 s …
22:48:22.617  a link opens in the system browser  to=https://tradeweb.okta.com
22:48:24.103  page loaded  page=https://login.microsoftonline.com      (loop ends by itself)
22:48:25.281  no token yet; waiting for the user to sign in  wait_s=555
22:53:03.434  sign in (Settings) → showing the sign-in window
22:53:09–12   sign-in continues at tradeweb.okta.com → tradeweb.kerberos.okta.com → tradeweb.okta.com
22:53:14.632  captured a token resource="outlook" → answering with a token
```

Counts in that window: **37** refused top-level loads of `https://tradeweb.okta.com`, **22** of them handed to the system
browser (one new browser tab/window each). The log records only the origin; the user's screenshot shows the full URL,
`https://tradeweb.okta.com/login/agentlessDsso/auth`, with Okta's "403 Access Forbidden".

`~/.theuth/logs/theuth.log.2026-12-18`, lines 34262–34279: one request (`01a28b56-efe4-…`), claimed at 22:47:40,
`signin_required` at 22:48:00, token received at 22:53:14, Attention item cleared. The parent session shows the agent's
Python cell "cancelled by user", but the engine's token request stayed open until 22:53:14: the cancel did not reach it
(§2.4), and it is not what stopped the storm (the storm stopped at 22:48:22 on its own).

The successful sign-ins the same day (21:50:01 and 22:53:03) go through a **visible** `login.microsoftonline.com` page
first, then `tradeweb.okta.com`, `tradeweb.kerberos.okta.com` (Okta's agentless desktop SSO, Kerberos), and back to
Outlook. Inside the sign-in window, desktop SSO works.

## 2. Root cause

### 2.1 The navigation pin decides "is a sign-in in progress" from page-load *Started* events, and on macOS those fire at commit, after server redirects

The sign-in window may load Outlook, Teams, Microsoft sign-in pages and `about:` at any time, and **any https page only
while a sign-in is in progress** (`crates/desktop/src/m365/mod.rs#L861-L865`, `top_level_allowed`). "In progress" is the
flag `SiteState::signing_in`, recomputed on every top-level `PageLoadEvent::Started`
(`crates/desktop/src/m365/mod.rs#L945-L951`): it becomes true on a Microsoft sign-in URL, stays true on any https page
reached *from* one, and becomes false on an Outlook/Teams page.

wry raises `PageLoadEvent::Started` on macOS from `webView:didCommitNavigation:`
(`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wry-0.57.1/src/wkwebview/navigation.rs#L17-L26`). A commit
happens once per navigation, **after** WebKit has followed every HTTP redirect of it. When Microsoft's login service
already knows the account is federated (its own cookies from the earlier sign-in), Outlook's navigation to
`login.microsoftonline.com` is answered with an HTTP redirect straight to the IdP. The whole chain
`outlook.cloud.microsoft → login.microsoftonline.com (302) → tradeweb.okta.com/…` then commits once, at the Okta URL. The
`login.microsoftonline.com` hop is never seen as Started, so `signing_in` is still `false` from the Outlook page, and
`top_level_allowed(cloud, false, okta)` is false.

Evidence that this is what happened: in the failing run there is no `page loaded … login.microsoftonline.com` between the
Outlook load (22:47:40.676) and the first refusal (22:47:44.311); in both successful runs there is
(desktop.log lines 53 and 203).

(Inference, not verified: the `302` is a server redirect. A client-side redirect from a `login.microsoftonline.com`
page would have committed that page and been logged. The log shows no such commit.)

### 2.2 A refused load navigates back to Outlook, which redirects again: an unbounded loop

On a refused top-level load, `on_page_load` navigates the window back to the site's page when it is loaded
(`crates/desktop/src/m365/mod.rs#L925-L944`, `log_err(w.navigate(back), …)` at `#L942`). The site's page is Outlook,
which runs the same redirect chain, which is refused again. Nothing counts these refusals, so there is no cap, no backoff
and no stop. The engine's 600 s claimed wait (`crates/m365/src/host.rs#L224-L231`) and the desktop's 10-minute
`finish` (`crates/desktop/src/m365/mod.rs#L345-L399`) let it run up to 10 minutes. This run stopped after 40 s, by
chance (at 22:48:24 a navigation committed at `login.microsoftonline.com`, which set `signing_in`). Why the login
service stopped short-circuiting at that point is **not confirmed**.

### 2.3 Once the window is visible, every refusal also opens the system browser

After 20 s without a token, the load's prompt timer shows the window (`crates/desktop/src/m365/mod.rs#L686-L713`).
From then on, each refusal also calls `open_outside` (`#L939-L941`), which hands the URL to the default browser
(`#L847-L859`, `app.opener().open_url`). That produced 22 browser tabs/windows in 21 s. The URL handed over is a
mid-flow Okta hop (`/login/agentlessDsso/auth`) that only means something inside the flow that produced it. Opened alone
in another browser, without that flow's state and outside the Kerberos context, Okta answers 403 (**inference**: the
cause of the 403 page in the system browser is not confirmed). `open_outside` is also called without any limit from
`on_new_window` (`#L632-L643`), and on Windows from `on_navigation` (`#L895-L900`).

### 2.4 Contributing gaps on the error path (no single one caused the storm)

- **Nothing remembers a failed sign-in.** After the claimed wait ends, the engine returns
  `TokenError::NotSignedIn` (`crates/m365/src/host.rs#L266-L273`). The next tool call starts a new request at once
  (`#L369-L380`), and the desktop reloads Outlook (`crates/desktop/src/m365/mod.rs#L668-L685`). An agent that retries
  restarts the storm. The broker's `block` (a latched failure until an explicit sign-in,
  `crates/desktop/src/m365/broker.rs#L378-L392`) exists, but only unsupported clouds use it
  (`crates/desktop/src/m365/mod.rs#L869-L878`). Also, the **automatic** 20 s/45 s prompt lifts the latch:
  `show_for_sign_in` calls `allow_retry` unconditionally (`#L744-L748`), although the doc comment says only an explicit
  sign-in should (`broker.rs#L389-L392`).
- **Cancelling a tool call does not cancel the token request.** `EngineTokenSource::fetch` cleans up (`alert.resolve`,
  `host.done`) only when it returns (`crates/m365/src/host.rs#L280-L284`). If the future is dropped, the pending entry
  stays in the request map, the Attention item can stay up, and the desktop is never told. The wire has no cancel
  message (CONTRACT §4, `crates/m365/CONTRACT.md#L166-L172`), and the desktop's `serve` keeps waiting
  (`crates/desktop/src/m365/engine.rs#L295-L353`).
- **Errors do not tell the agent to stop.** `GraphError::user_message` for `NotSignedIn`/`Other` ends in "then retry"
  (`crates/m365/src/client.rs#L100-L111`). Nothing in the tool result
  (`crates/m365/src/tools/mod.rs#L69-L78`) marks it as not retryable.
- **Single-flight is per resource, not per sign-in.** `flights` serialises requests per `Resource`
  (`crates/m365/src/host.rs#L150-L151`, `#L374`). `graph`, `outlook` and `presence` all come from the same Outlook
  window, so two concurrent tools can have two engine requests in flight. The desktop merges them: `load` happens only
  when nothing of the site is pending (`broker.rs#L197`), and a load joins a visible sign-in (`mod.rs#L673-L679`). So
  this is not a cause today, but it should be one sign-in flight by design.

**Root cause in one sentence:** on macOS the sign-in window's navigation pin misses a server-side redirect from
Microsoft sign-in to the federated IdP, refuses the Okta page, navigates back to Outlook (which redirects again) with
no loop limit, and, once the window is shown, sends every refused URL to the system browser
(`crates/desktop/src/m365/mod.rs#L925-L951`, `#L686-L713`, `#L847-L859`).

## 3. Fix plan

The fixes go in this order: the first three stop the storm, the rest make failure loud and final. Each names where it
goes and the test that proves it.

### F1. Recognise a federated hop that arrives by server redirect (desktop, macOS/Linux)

`crates/desktop/src/m365/mod.rs#L910-L951`. Take the decision out of `on_page_load` into a pure function, so it can be
tested:

```rust
enum TopLevel { Allow { signing_in: bool }, Refuse }
fn top_level_decision(cloud: &Cloud, site: Site, st: &NavState, url: &Url) -> TopLevel
```

`NavState` carries `signing_in`, `pending > 0`, `visible`, the previous committed top-level URL, and the set of IdP
origins learned this session (below). Rules, in order:

1. `cloud.may_navigate(url)` → allow (unchanged).
2. https and `signing_in` → allow (unchanged).
3. **New:** https, the previous committed page was the site's own page (`cloud.is_page(site, prev)`), and a token
   request is pending or the window is visible → allow and set `signing_in = true`. Outlook does not navigate the top
   level to a third-party https page on its own (assumption, see §5). A top-level move away from Outlook while we wait
   for a token is a sign-in, wherever it lands. Token capture is still pinned to Outlook/Teams pages by
   `Cloud::classify`, so an IdP page can never supply a token.
4. **New:** the origin is in the learned IdP set → allow and set `signing_in = true`. An IdP origin is learned when a
   sign-in that passed through it ends in a captured token. Today that would be `tradeweb.okta.com` and
   `tradeweb.kerberos.okta.com`. The set is kept in `SiteState` for the process lifetime. Persisting it next to the
   window's data store is optional and deferred to the owner (§5 Q1).
5. Otherwise refuse.

Also log the committed URL's path for IdP pages (origin + path, no query). A future incident then shows
`/login/agentlessDsso/auth` in the log without a screenshot.

Tests (`crates/desktop/src/m365/mod.rs`, `mod tests`, next to `federated_identity_providers_load_only_during_a_sign_in`
at `#L1113-L1128`):
- `an_idp_reached_by_server_redirect_from_outlook_counts_as_a_sign_in`: prev = `https://outlook.cloud.microsoft/mail/`,
  url = `https://sso.contoso.test/login/agentlessDsso/auth`, pending → `Allow { signing_in: true }`.
- `an_idp_after_outlook_is_refused_when_nothing_waits`: same, not pending and not visible → `Refuse`.
- `a_learned_idp_origin_is_allowed_without_a_microsoft_hop`.
- `http_idp_pages_are_still_refused`.

### F2. A loop breaker on refusals (desktop, all platforms)

`crates/desktop/src/m365/mod.rs#L925-L944` and `#L881-L901`. Count refusals per site and per load epoch
(`SiteState::refusals: u32`, reset in `load()`). On the **second** refusal of the same origin within one load, or the
third refusal of any origin within 30 s:

- do **not** navigate back to the site's page; navigate to `about:blank`;
- end every wait of the site with `broker.block(Failure::Other(msg))` (`broker.rs#L378-L387`), where `msg` names the
  origin: *"Microsoft 365 sign-in was redirected to tradeweb.okta.com, which theuth's sign-in window could not follow.
  Open theuth Settings › Tools › Browser › Microsoft 365 and press Sign in."* The block keeps every later request from
  reloading until the user signs in explicitly;
- `emit_status` with a new `Status.error` field (F7), and log one `warn`.

F1 should make this unreachable for Okta. F2 is the guarantee for the next IdP that behaves differently.

Tests (`mod.rs` `mod tests`, again on a pure helper `fn note_refusal(&mut SiteState, origin, now) -> RefusalVerdict`):
- `a_second_refusal_of_the_same_origin_in_one_load_stops_the_loop`
- `three_refusals_in_thirty_seconds_stop_the_loop`
- `a_new_load_resets_the_refusal_count`

Plus `broker.rs` tests: `a_loop_block_fails_every_wait_and_refuses_new_ones`. This extends
`block_fails_every_wait_and_refuses_until_an_explicit_retry` (`broker.rs#L738`).

### F3. Never send a redirect to the system browser; rate-limit the rest (desktop)

- Remove `open_outside` from the refused-page-load path (`mod.rs#L939-L941`). A refused page load is the page
  navigating itself (redirect or script), not the user clicking. Do the same for the Windows `on_navigation` path
  (`#L895-L900`) when WebView2 reports the navigation as a redirect or as not user-initiated. *To verify:* whether wry
  exposes `IsRedirected`/`IsUserInitiated` through `on_navigation`; if not, drop `open_outside` there as well.
- Keep `open_outside` for `on_new_window` (a pop-up the user can see), but through one limiter in `Inner`: at most one
  open per origin per 60 s and three per minute in total. Anything over the limit is logged and dropped.

Test (`mod.rs` `mod tests`, pure `OpenLimiter`): `the_system_browser_opens_once_per_origin_per_minute`,
`at_most_three_system_browser_opens_per_minute`.

### F4. Only an explicit sign-in lifts a block (desktop)

Move `inner.broker.allow_retry()` out of `show_for_sign_in` (`mod.rs#L747`) into the explicit entry points:
`m365_sign_in` (`#L1031-L1034`), `m365_switch_account` (`#L1054-L1059`) and the Inbox action `show_waiting`
(`#L774-L788`, reached through `engine.rs#L198-L201`). The automatic prompts at `#L711` and `#L377` then show the
window without lifting a block.

Test (`broker.rs` `mod tests` plus a pure check in `mod.rs`): `an_automatic_prompt_does_not_lift_a_block`.

### F5. Engine-side latch with cooldown: a failed sign-in is not retried automatically (engine)

`crates/m365/src/host.rs`. Add `last_failure: Mutex<Option<Latched>>` to `EngineTokenSource`, with
`Latched { at, reason, kind, cooldown }`. The latch is set when `fetch` ends with `NotSignedIn`, `Other` from the
desktop, or a claimed timeout. `Unavailable` and `NoHost` do not set it: those are not a failed sign-in.

- While latched and within `cooldown`, `token()` returns at once with the new error (F6) and publishes **nothing**: no
  desktop request, no window, no browser.
- Cooldown: 60 s after the first failure, doubling on each consecutive failure, capped at 15 min. A success resets it.
- An explicit sign-in clears the latch at once. The desktop already knows about one: Settings › Sign in, Switch account,
  or the Inbox action. Add an owner RPC `m365_signin_reset()` that the desktop shell calls from those three places,
  plus an additive event (`m365.signed-in`, no token) for engines that only listen. Both are additive per
  `crates/m365/CONTRACT.md#L9-L10`.
- The latch is global, not per resource: `graph`, `outlook` and `presence` share the Outlook sign-in. Teams shares the
  data store (CONTRACT §6, `#L296-L304`), so it latches too.

Make the in-flight serialisation one sign-in flight. Keep `flights` per resource for the cache check, and add one
`signin_flight: tokio::sync::Mutex<()>` that `fetch` holds whenever it publishes a request. Then concurrent calls for
different resources produce at most one interactive request at a time across the engine.

Tests (`crates/m365/tests/it/host.rs`, beside `no_answer_is_no_host_and_a_silent_claim_is_not_signed_in` and
`failures_map_to_token_errors_and_expired_tokens_are_refused`):
- `a_failed_signin_latches_and_the_next_call_makes_no_request`: `FakeHost` scripted `Failed{NotSignedIn}`, second
  `token()` returns `SigninFailed` and `FakeHost` saw exactly one request.
- `the_latch_cools_down_and_doubles`: with paused tokio time.
- `an_explicit_signin_clears_the_latch`.
- `concurrent_calls_for_graph_and_outlook_make_one_interactive_request`.
- `unavailable_and_no_host_do_not_latch`.

### F6. A distinct, final error for the tool (engine)

Add `TokenError::SigninFailed { reason: String, retry_after_s: u64 }` (`crates/m365/src/token.rs#L52-L67`).
`GraphError::user_message` (`crates/m365/src/client.rs#L94-L111`) gets the text below. It says not to retry, which the
current texts do not:

> Microsoft 365 sign-in failed: {reason}. Do not call Microsoft 365 tools again now. Ask the user to open theuth
> Settings › Tools › Browser › Microsoft 365 and press Sign in; then try once.

`tools::finish` (`crates/m365/src/tools/mod.rs#L69-L78`) adds `structured: {"error": "m365_signin_failed",
"retryable": false, "retry_after_s": N}` to the error output, so agents and routines can branch on it.

Desktop failure reasons should be specific. They come from F2's message, F7's IdP error detection, `CANCELLED` and
`NEEDS_SIGN_IN` (`crates/desktop/src/m365/mod.rs#L153-L156`), and travel unchanged as `failed.message`.

**Adding an enum variant breaks exhaustive matches.** `grep -rn "TokenError::" crates/` across the whole workspace
before landing (the desktop does not link `m365`, but `briefing`, `theuth` and tests may match on it). Update
`CONTRACT.md` §1/§4 in the same change.

Tests: `crates/m365/tests/it/client.rs`, new `signin_failed_says_not_to_retry_and_names_settings`. Also a
`tools::finish` unit test in `crates/m365/src/tools/mod.rs` `mod tests`: `a_signin_failure_is_marked_not_retryable`.

### F7. Detect IdP and Microsoft error pages; report state to Settings (desktop)

- **URL-level errors (cheap, reliable).** On any committed top-level URL, a query with `error=` and
  `error_description=` (OAuth/OIDC error redirects, AADSTS codes) ends the waits with
  `Failure::Other("Microsoft sign-in returned <error>: <AADSTS code>")` and stops the load.
- **Okta agentless DSSO.** With F1, the `/login/agentlessDsso/auth` hop loads in the window, where Kerberos worked at
  22:53. If it fails, Okta normally falls back to its own sign-in page (**not confirmed** for Tradeweb's tenant). That
  page is a sign-in page that needs the user, so the existing settle rule shows the window
  (`mod.rs#L959-L975`). Nothing extra is needed unless the window itself shows a 403.
- **Page-level 403 (needs an API check).** wry gives no HTTP status. Two candidates, *to verify against the tauri/wry
  versions in `Cargo.lock` (wry 0.58.2)*: a document-title hook on the webview builder, or extending the
  document-start script to report `document.title` plus a marker on non-Microsoft pages. The second needs
  `capabilities/m365.json` to grant `plugin:m365|capture` (or a new narrow `report` command) to IdP origins, which is a
  security widening and needs review. If either is available: a title or body matching "403" / "Access Forbidden" on an
  IdP page for longer than `SIGN_IN_SETTLE` → show the window (if hidden) and block with
  `"<origin> refused the sign-in (403)"`.
- **Status to Settings.** Extend `Status` (`mod.rs#L987-L999`) with `error: Option<String>` (the block reason) and
  `blocked_until_sign_in: bool`. `crates/desktop/ui/src/components/settings/Microsoft365.tsx#L8-L14` then shows "Sign-in failed: … Press
  Sign in to try again", and the dot turns red.

Tests: `mod.rs` `mod tests`: `an_oauth_error_redirect_names_the_aadsts_code`.
`crates/desktop/ui/src/components/settings/Microsoft365.test.tsx` (new, vitest, beside the component):
`accountText shows the block reason`.

### F8. Cancellation reaches the desktop (engine + desktop, additive wire)

- Engine: a drop guard in `fetch` (`crates/m365/src/host.rs#L209-L285`) that, on drop without completion, calls
  `alert.resolve(id)` and `host.done(id)` and publishes `M365TokenCancel { id }` (new internal event, topic
  `m365.token-cancel`, `crates/m365/src/wire.rs`).
- Desktop: subscribe to the topic (`crates/desktop/src/m365/engine.rs#L29`), drop that request's waiter. When nothing
  of the site is pending any more and the window is not visible, stop the load (navigate `about:blank`). If the window
  is visible, leave it: the user may be mid-sign-in.

Tests: `crates/m365/tests/it/host.rs` `a_dropped_call_publishes_cancel_and_clears_its_pending_entry`;
`crates/desktop/src/m365/broker.rs` `a_cancelled_last_wait_leaves_nothing_pending`.

## 4. How the pieces fit (after the fix)

```mermaid
sequenceDiagram
    participant T as m365 tool
    participant E as EngineTokenSource
    participant D as desktop broker / window
    T->>E: token(outlook)
    alt latched (F5)
        E-->>T: SigninFailed{reason, retry_after} (F6), no request
    else
        E->>D: m365.token-request (one sign-in flight, F5)
        D->>D: load Outlook; IdP hop allowed by F1
        alt token captured
            D-->>E: token
            E-->>T: Ok
        else refusal loop / error page / window closed / timeout
            D->>D: F2/F7 block, no navigate-back, no system browser (F3)
            D-->>E: failed{message}
            E->>E: latch + cooldown (F5)
            E-->>T: SigninFailed (do not retry)
        end
    end
    Note over D,E: Settings › Sign in → allow_retry (F4) + m365_signin_reset clears the latch (F5)
```

## 5. What could not be confirmed

1. **wry version.** `Cargo.lock` pins wry **0.58.2**. Only 0.55.1 and 0.57.1 are in the local cargo registry. The
   commit-time `Started` behaviour was read in 0.57.1 and is assumed unchanged.
2. **That Microsoft answered with an HTTP redirect.** Inferred from the missing `login.microsoftonline.com` commit in
   the log. No HTTP trace exists.
3. **Why the loop stopped at 22:48:24.** Something made a navigation commit at `login.microsoftonline.com`. Possibly
   Microsoft stopped short-circuiting after repeated requests; unknown.
4. **The cause of the Okta 403 in the system browser.** Probably the mid-flow DSSO URL opened without its flow state and
   outside the Kerberos context; not verified. The Zscaler/network zone was not checked either.
5. **F1 rule 3's assumption** that Outlook on the web never navigates the top level to a non-Microsoft https page except
   for sign-in. Check the "refused a top-level" log lines across all desktop logs before landing.
6. **Windows behaviour.** On Windows a refused navigation is cancelled in `on_navigation` without navigating back
   (`mod.rs#L881-L901`), so this exact loop probably does not occur there. Whether WebView2 reports the redirect hop
   as a separate `NavigationStarting` (which would keep `signing_in` right) is not verified.
7. **When the user's cancel happened.** The parent session shows the Python cell "cancelled by user" with no time. The
   engine request stayed open until 22:53:14.
8. **APIs F3/F7 rely on** (`IsRedirected` via wry, a document-title hook) need checking against the locked tauri/wry
   versions.

## 6. Rollout

1. F3 + F4 + F2 in one desktop change: they stop the storm even if F1's rule is wrong. Ship in the next desktop release.
2. F1 with its tests. Then a live check on the owner's Mac: sign out in Settings, then call `m365_me` once. Expect at
   most one visible window, an in-window Okta hop, zero "opens in the system browser" lines.
3. F5 + F6 + F8 in the engine, with `CONTRACT.md` updated in the same commit. The wire additions
   (`m365.token-cancel`, `m365.signed-in`, `m365_signin_reset`) are ignored by an older desktop, which keeps today's
   behaviour.
4. F7 last, after the API checks in §5.8.

Machine rule for whoever implements this: coordinate builds per the shared-machine protocol. Gate per crate
(`-p desktop`, `-p m365`), not the workspace.
