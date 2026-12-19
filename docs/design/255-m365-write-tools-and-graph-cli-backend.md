# 255 — Microsoft 365 write tools and a Graph command-line backend

Status: **draft for owner sign-off · 2026-12-18.** Design only. Nothing in the engine, the desktop shell or the UI changes
until the owner rules on §11. Written against `main` `d1e1256ba` ("release: v2.50.2").

Builds on: the as-built Microsoft 365 contract `crates/m365/CONTRACT.md` (2026-12-17; there is no numbered design doc
for it, see §2.2), `crates/m365/TEAMS-TOKENS.md`, 219 (always-ask approvals), 188 (Settings), and the companion fix plan
[`docs/m365-login-retry-fix-plan.md`](../m365-login-retry-fix-plan.md), which this design depends on (§7).

The owner's ask (2026-12-18, parent chat "M365 write tools and CLI backend"):
- agents can **draft, send, reply, reply-all and forward** Outlook mail, **create calendar events**, **accept, tentatively
  accept or decline** invitations, and **post to a Teams chat**. Draft first by default; sending asks the user, the way
  `mail_send` / `mail_reply` / `mail_forward` do;
- a second way to reach Microsoft 365, chosen in Settings: "Browser sign-in (desktop app)" or "Graph CLI". The owner
  has corporate approval for "the Graph API CLI".

## 0. Decisions in one screen (proposed; the owner rules on §11)

1. **Seven new agent tools**: `m365_mail_draft`, `m365_mail_send`, `m365_mail_reply` (with `reply_all`),
   `m365_mail_forward`, `m365_calendar_create_event`, `m365_calendar_respond`, `m365_chat_send` (§3).
2. **Same approval machinery as `mail_*`.** Drafts are `Risk::Mutating`. Everything that reaches another person is
   `Risk::Destructive` with `APPROVAL_PREVIEW` cards. **Finding:** the owner's config has `tools.approvals: false`, so
   today `mail_send` does *not* ask either, unless a chat pins approvals on. To make "sending asks" true, the send-type
   tools go into `tools.always_ask` (219), behind a Settings switch "Always ask before anything is sent as me", on by
   default (§4).
3. **"Graph CLI" cannot mean `mgc`.** Microsoft deprecated the Microsoft Graph CLI on 2025-09-01 and retired it on
   **2026-08-28**; the repository was archived on 2025-08-29 (§5.1). Microsoft's named successor is the **Microsoft
   Graph PowerShell SDK** (`Connect-MgGraph`, `Invoke-MgGraphRequest`), which signs in as the Entra app "Microsoft Graph
   Command Line Tools". Azure CLI tokens cannot carry Mail/Calendar/Chat scopes. **Recommended second backend: Graph
   PowerShell.** The owner must confirm with whoever approved "the Graph API CLI" which tool or Entra app the approval
   covers (§5.6, Q1).
4. **One internal seam.** Every m365 tool, read and write, calls `GraphClient`. `GraphClient` gets its authenticated
   HTTP from a `M365Backend` trait with two implementations: the existing desktop token capture, and Graph PowerShell.
   Each tool family declares a *route* (Graph or Outlook REST) per backend (§6).
5. **The browser backend keeps Outlook REST for mail and calendar.** Outlook on the web's Graph token carries no
   `Mail.*`/`Calendars.*` scope (`crates/m365/tests/it/teams.rs#L67-L68`, `TEAMS-TOKENS.md#L83`). The Graph PowerShell
   backend gets only Graph tokens, so mail, calendar and people-search tools gain Graph routes (§6.3).
6. **No automatic interactive sign-in on either backend.** The fix plan's latch, cooldown and typed "do not retry"
   error live in the backend-neutral layer. The Graph PowerShell backend never starts a sign-in itself; only the user's
   button does (§7).

## 1. Summary

Today the m365 tools are read-only by construction: every tool is `Risk::ReadOnly`
(`crates/m365/CONTRACT.md#L131`), the plugin prompt tells agents "they are read-only"
(`crates/m365/src/lib.rs#L67-L71`), and the only token source is the desktop shell's capture of the bearer tokens that
Outlook on the web sends (`crates/m365/CONTRACT.md#L1-L7`, `crates/desktop/src/m365/mod.rs#L1-L31`). Sending mail is
possible only through `mail_*`, which uses accounts configured in theuth's own mail settings
(`crates/mail/src/tools.rs#L1200-L1332`), not the Microsoft 365 sign-in.

This design adds the write tools on the existing transport, then adds a second, sanctioned transport. Graph PowerShell
uses a documented Microsoft client and documented delegated scopes, and its sign-in is visible to and revocable by the
tenant admin. It also replaces the hidden window, which caused today's Okta window storm.

## 2. What exists, and the read-only question

### 2.1 As built (2026-12-17)

| Piece | Where |
|---|---|
| Tool contract, risk, helpers | `crates/m365/CONTRACT.md` §3 (`#L105-L158`); `crates/m365/src/tools/mod.rs#L26-L78` |
| Token trait | `TokenSource` (`crates/m365/src/token.rs#L69-L84`); errors `TokenError` (`#L52-L67`) |
| HTTP client (401 cycle, 403 no-retry, 429/503 policy, 4 in flight) | `crates/m365/src/client.rs`; behaviour in `CONTRACT.md#L72-L91` |
| Engine token source (cache, single-flight per resource, desktop round trip) | `crates/m365/src/host.rs#L141-L395` |
| Desktop capture (hidden OWA/Teams windows, broker) | `crates/desktop/src/m365/{mod,broker,engine,origins}.rs` |
| Config | `m365:` → `M365Config { enabled, graph_base, outlook_base, signin_wait_secs }` (`crates/m365/src/lib.rs#L41-L64`) |
| Settings | Settings › Tools › Browser › Microsoft 365: `crates/desktop/ui/src/components/settings/Microsoft365.tsx`, mounted desktop-only by `BrowserProfile.tsx#L166` |
| Resources per family | mail and calendar: **Outlook REST v2.0** (`tools/mail.rs#L325`, `#L364`, …; `tools/calendar.rs#L259`, `#L301`, `#L338`, `#L370`); people: Graph, plus Outlook's suggestions API (`tools/people.rs#L540-L581`) and Teams presence (`#L292`); files: Graph; Teams: Graph, plus Substrate (`tools/teams.rs#L807-L850`) |

Outlook REST v2.0 has been progressively shut off for apps since 2024-03-31, except for Outlook add-ins
([Microsoft 365 Developer Blog](https://devblogs.microsoft.com/microsoft365dev/final-reminder-outlook-rest-api-v2-0-and-beta-endpoints-decommissioning/)).
It still answers Outlook on the web's own first-party token: the read tools work. That can change without notice, and it
is one more reason for a Graph route per family (§6.3).

### 2.2 Who decided "read-only"?

- **No numbered design doc exists for the m365 tools.** `docs/design/` runs to 254. Apart from a version-string note in
  253 (`docs/design/253-build-speed.md#L373`), none mentions Microsoft 365, OWA or `m365`. The governing document is the
  as-built contract `crates/m365/CONTRACT.md`. Its line 3 reads "Read-only Microsoft 365 tools for agents", and its
  tool template fixes `RISK = Risk::ReadOnly // every m365 tool is read-only` (`#L131`).
- **The owner's recorded choice was not read-only.** In the chat "Microsoft Graph integration plan" (session
  `01a2816d-6e3d-7243-bf0d-51611a178fde`, 2026-12-17 00:41) the owner answered two questions:
  `token_route: option A` (capture Outlook on the web's token) and **`scope_v1: Read + gated writes`**. The plan's
  diagram drew "Write tools — send, accept, create" as "phase 2, approval".
- No later owner message choosing read-only was found: the sessions search for 2026-12-16 onwards, the knowledge base
  (no `decisions/*m365*` concept), and `docs/`. The read-only scope appears first in `CONTRACT.md` itself.
  **Not confirmed:** who wrote that line and when. The build sessions did not come up in search, and `git log`/`blame`
  could not be run (no shell in this session).

So this design restores the owner's 2026-12-17 choice ("Read + gated writes"). It is not a reversal of an owner
decision.

## 3. A — the write tools

Common rules for all seven:
- **Name prefix `m365_`**, registered by `tools::all()` (`crates/m365/src/tools/mod.rs#L26-L33`) in a new
  family file `tools/write.rs` (or per family: `mail_write.rs`, `calendar_write.rs`, `chat_write.rs`).
- **Ids** are the ones the read tools return. Graph requests already send `IdType="ImmutableId"`
  (`CONTRACT.md#L73-L76`). Outlook REST ids and Graph ids differ in format. A tool given an id from the other route
  converts it with `POST /me/translateExchangeIds` (Graph; `Mail.ReadBasic` or higher) or fails with "this id came
  from the other Microsoft 365 backend; search again". The read tools' output gains a `backend` field, so the model
  never mixes them silently.
- **Never retried after a send.** The client already resends only GETs and read-only POSTs on 503/504
  (`CONTRACT.md#L84-L87`). A 429 means "not processed", so resending is safe (`#L84`). Every write tool goes
  through `post_json`, never `post_json_read_only`.
- **Bodies.** `body` is plain text by default (`body_type: "text"`); `"html"` is passed through. Attachments: local
  absolute paths, inline `fileAttachment` up to 3 MB each. Larger files fail with "attach files over 3 MB from Outlook
  itself" in v1; an upload session is a follow-up.
- **Output**: compact JSON plus `structured`, as `tools::finish` does today (`tools/mod.rs#L69-L78`).

Endpoints below are Microsoft Graph v1.0. The scopes are the **least privileged delegated** permission in each API's
Microsoft Learn page (read 2026-12-18; links in §12). The "Outlook REST (browser)" column is the route the browser
backend uses, because OWA's Graph token lacks `Mail.*`/`Calendars.*`.

### 3.1 Mail

| Tool | Args | Graph | Outlook REST v2.0 (browser) | Scope | Risk |
|---|---|---|---|---|---|
| `m365_mail_draft` | `to[]`, `cc[]?`, `bcc[]?`, `subject`, `body`, `body_type?`, `importance?`, `attachments[]?` | `POST /me/messages` | `POST /me/messages` | `Mail.ReadWrite` | Mutating |
| `m365_mail_send` | either `draft_id`, or the compose args of `m365_mail_draft` plus `save_to_sent?` (default true) | `POST /me/messages/{draft_id}/send`, or `POST /me/sendMail` `{message, saveToSentItems}` | `POST /me/messages/{id}/send`, `POST /me/sendmail` | `Mail.Send` | Destructive + preview |
| `m365_mail_reply` | `id`, `body`, `body_type?`, `reply_all?` (false), `cc[]?` (added), `attachments[]?`, `draft?` (**true**) | `POST /me/messages/{id}/createReply` or `/createReplyAll` `{comment}` → `PATCH` (cc, attachments) → if not draft, `POST …/{new}/send` | `createreply`/`createreplyall` → `PATCH` → `send` | `Mail.ReadWrite` (draft); + `Mail.Send` (send) | Destructive + preview |
| `m365_mail_forward` | `id`, `to[]`, `comment?`, `include_attachments?` (true), `draft?` (**true**) | `POST /me/messages/{id}/createForward` `{toRecipients, comment}` → if not draft, `send` | `createforward` → `send` | `Mail.ReadWrite`; + `Mail.Send` | Destructive + preview |

Why reply and forward always go through a draft (create → send) rather than one-shot `/reply`, `/forward`: the draft
returns the new message's id, so the tool can report what was sent and the user can find it. It also lets attachments
and added CCs be set with `PATCH`, which one-shot `/reply` cannot do. The cost is that sending needs both
`Mail.ReadWrite` and `Mail.Send`; with only `Mail.Send` the tool falls back to one-shot `/reply`, `/replyAll`,
`/forward` (`Mail.Send`, per Learn), and the result says no id is available.

**`draft` defaults to `true`** on reply and forward. That is the owner's "draft-first", and stricter than `mail_reply`,
which sends unless `draft` is true (`crates/mail/src/tools.rs#L1270-L1274`). `m365_mail_send` is the only tool whose
purpose is sending; its description says, as `mail_send`'s does, "Sending cannot be undone: use `m365_mail_draft` when
the user has not clearly asked to send" (`crates/mail/src/tools.rs#L1234-L1239`).

`reply_all` is a flag, not a separate tool, mirroring `mail_reply` (`crates/mail/src/tools.rs#L1271-L1272`). Both
`createReply` and `createReplyAll` are reachable through it.

Returns: `{ "id", "web_link", "conversation_id", "subject", "to", "cc", "status": "draft" | "sent", "backend" }`.
For a sent message the id is the draft's, which Exchange keeps on send. **Not confirmed** for ImmutableId on every
mailbox: verify in rollout step 2.

Error cases, each mapped in `GraphError::user_message` (`crates/m365/src/client.rs#L94-L150`) plus these:
`ErrorInvalidRecipients` (400) → "a recipient address is invalid: …"; `ErrorSendAsDenied` (403) → "this mailbox cannot
send as that address"; `ErrorItemNotFound` (404) → "the message no longer exists (moved or deleted); search again";
`ErrorMessageSizeExceeded` / 413 → "attachments too large"; 403 with a missing `Mail.Send` scope → "Microsoft 365
allows reading but not sending for this sign-in" (the `scp` diagnostic already exists, `CONTRACT.md#L82-L83`); and
the fix plan's `SigninFailed` (do not retry).

### 3.2 Calendar

| Tool | Args | Graph | Outlook REST v2.0 (browser) | Scope | Risk |
|---|---|---|---|---|---|
| `m365_calendar_create_event` | `subject`, `start`, `end` (as `parse_time_arg`, `tools/mod.rs#L113`), `all_day?`, `time_zone?` (default the engine's zone, `local_zone_name`), `location?`, `body?`, `attendees[]?` `{email, type: required\|optional\|resource}`, `teams_meeting?` (false), `calendar_id?`, `show_as?`, `reminder_minutes?` | `POST /me/events` or `/me/calendars/{id}/events`; `isOnlineMeeting: true, onlineMeetingProvider: "teamsForBusiness"` when `teams_meeting` | `POST /me/events` / `/me/calendars/{id}/events` | `Calendars.ReadWrite` | Destructive + preview |
| `m365_calendar_respond` | `event_id`, `response: accept\|tentative\|decline`, `comment?`, `send_response?` (true), `proposed_start?`/`proposed_end?` (tentative/decline only) | `POST /me/events/{id}/accept` \| `/tentativelyAccept` \| `/decline` `{comment, sendResponse, proposedNewTime?}` | `…/accept` \| `/tentativelyaccept` \| `/decline` `{Comment, SendResponse}` | `Calendars.ReadWrite` | Destructive + preview |

Why `create_event` is Destructive even without attendees: risk is a per-tool constant (`Tool::RISK`). With attendees
the call sends invitations, which cannot be recalled without a cancellation mail. The preview card says "No invitations
(only your calendar)" when `attendees` is empty, so the approval is cheap in that case.

Returns: create → `{ "id", "web_link", "subject", "start", "end", "attendees", "join_url"?, "backend" }` (times local
with offset, `tools::local_time`). Respond → `{ "event_id", "response", "sent_to_organizer": bool }`.

Error cases: "you are the organizer; organizers do not respond" (400 from the respond actions); "the organizer did not
request responses" (`responseRequested: false`: answer without sending, and say so); occurrence vs series: an
occurrence id answers that occurrence only, and the description says so; `proposedNewTime` when the organizer disallows
new-time proposals → pass Microsoft's message through; `ErrorItemNotFound`.

### 3.3 Teams chat

| Tool | Args | Graph | Browser route | Scope | Risk |
|---|---|---|---|---|---|
| `m365_chat_send` | `chat_id` (from `m365_chats`), `text`, `content_type?` (`text` \| `html`), `importance?` (`normal` \| `high` \| `urgent`) | `POST /chats/{chat_id}/messages` `{body: {contentType, content}, importance}` | same Graph call: OWA's Graph token carries `Chat.ReadWrite` (`TEAMS-TOKENS.md#L83`; `tests/it/teams.rs#L67-L68`) | `ChatMessage.Send` (least); `Chat.ReadWrite` also accepted | Destructive + preview |

Returns `{ "id", "chat_id", "created", "web_url" }`. Errors: 403 "you are not a member of this chat"; 404 unknown chat;
400 when `html` is not allowed content; `SigninFailed`.

Channel posts (`/teams/{id}/channels/{id}/messages`, `ChannelMessage.Send`) are out of scope. The owner asked for
chats.

### 3.4 Consent and admin-approval implications

From Microsoft's permissions reference (`concepts/permissions-reference.md`, read 2026-12-18), the delegated
"admin consent required" flag:

| Scope | Admin consent (delegated) | Used by |
|---|---|---|
| `Mail.ReadWrite`, `Mail.Send` | No | mail write tools; mail reads on Graph |
| `Calendars.ReadWrite` | No | calendar write tools; calendar reads on Graph |
| `ChatMessage.Send`, `Chat.ReadWrite`, `Chat.Read` | No | `m365_chat_send`, chat reads |
| `People.Read`, `User.Read`, `User.ReadBasic.All`, `Presence.Read.All` | No | people tools |
| `Files.Read.All`, `Sites.Read.All` | No | file tools |
| `OnlineMeetings.Read`, `OnlineMeetingArtifact.Read.All` | No | meeting lookup/attendance |
| `OnlineMeetingTranscript.Read.All`, `OnlineMeetingRecording.Read.All` | **Yes** | transcripts/recordings on Graph |

"No" means a user *may* consent, **if the tenant allows user consent**. Many enterprise tenants turn user consent off
or limit it to low-risk scopes. Then every scope above needs an admin to grant it to the Entra enterprise app
"Microsoft Graph Command Line Tools" (app id `14d82eec-204b-4c2f-b7e8-296a70dab67e`,
[Practical365](https://practical365.com/secure-internet-access-microsoft-graph-powershell-sdk/)) in Tradeweb's tenant.
`Mail.Send` and `Mail.ReadWrite` are what security teams usually look at hardest. Ask for the minimum set (§5.5) and
add write scopes only when the owner turns writes on.

The browser backend asks for no consent at all. It uses whatever Outlook on the web's first-party client is
pre-authorized for. That is invisible to admins, which is why the owner chose it on 2026-12-17. **Unknown:** whether
OWA's Outlook-audience token carries `Mail.Send` and `Calendars.ReadWrite`. Rollout step 1 checks the captured token's
`scp` (logged as scopes only, never the token, as the 403 diagnostic already does).

## 4. Approval: reuse the `mail_*` mechanism, and make it actually ask

**The mechanism.** `mail_send`, `mail_reply` and `mail_forward` are `Risk::Destructive` with `APPROVAL_PREVIEW = true`
(`crates/mail/src/tools.rs#L1228-L1232`, `#L1264-L1268`, `#L1301-L1305`). The registry computes the card's fields
before asking through `approval_preview` (`crates/tools/src/lib.rs#L582-L600`). The card shape is `from`,
`recipients`, `subject`, `attachments` (`send_card`, `crates/mail/src/tools.rs#L980-L996`). `mail_draft` is
`Risk::Mutating` without a card (`#L1205-L1206`). The default policy asks for both (`crates/tools/src/lib.rs#L1031-L1038`).

The new tools copy that exactly:

| Tool | Risk | Preview card fields |
|---|---|---|
| `m365_mail_draft` | Mutating | (none, like `mail_draft`) |
| `m365_mail_send` | Destructive | `from`, `recipients`, `subject`, `attachments`, `body` (first 400 chars) |
| `m365_mail_reply` | Destructive | `mode` ("draft only, nothing is sent" / "send"), `from`, `recipients` (resolved from the original), `subject`, `attachments` |
| `m365_mail_forward` | Destructive | `mode`, `from`, `recipients`, `subject`, `attachments` ("original's N attachments") |
| `m365_calendar_create_event` | Destructive | `subject`, `when` (local), `attendees` ("No invitations (only your calendar)" when empty), `teams_meeting`, `calendar` |
| `m365_calendar_respond` | Destructive | `event`, `organizer`, `when`, `response`, `comment`, `send_response` |
| `m365_chat_send` | Destructive | `chat` (topic, or member names), `text` (first 400 chars), `importance` |

Previews that resolve something (the original message, the chat's members) make one read call. A preview error refuses
the call before any card (`lib.rs#L586-L591`).

**The finding.** The owner's `~/.theuth/config.yaml` has `tools.approvals: false` (with `policy.destructive: ask`).
Under approvals off, a chat with no pin asks **only for `tools.always_ask` entries**. The registry test
`approvals_off_with_no_pin_asks_only_for_always_ask_entries` (`crates/tools/src/registry.rs#L1304-L1317`) pins this,
and the owner's `always_ask` today is the Bitwarden entries plus `secret_delete`. So **`mail_send` does not ask today
either**, unless the chat pins approvals on. "Ask exactly as `mail_send` does" would mean "do not ask".

**Proposal.** Settings › Tools › Microsoft 365 gets a switch **"Always ask before anything is sent as me"**, on by
default. On, it writes `m365_mail_send`, `m365_mail_reply`, `m365_mail_forward`, `m365_calendar_create_event`,
`m365_calendar_respond` and `m365_chat_send` into `tools.always_ask` through the existing harness-wide always-ask
writer (219 §3.1; `SetAlwaysAsk`, `crates/tools/src/registry.rs#L1237-L1250`). Off, it removes them. `m365_mail_draft` stays policy-gated. The same switch
could cover `mail_send`/`mail_reply`/`mail_forward`; that is Q3.

The agent prompt (`crates/m365/src/lib.rs#L67-L71`) changes from "they are read-only" to: *"Draft first. Use
`m365_mail_draft` (or `draft: true`) unless the user clearly asked to send; sends, replies, forwards, invitations,
responses and chat messages ask the user first. If a tool says the sign-in failed, tell the user what it says and stop:
do not call Microsoft 365 tools again until they have signed in."*

## 5. B — a second backend: research and choice

### 5.1 The Microsoft Graph CLI (`mgc`) is retired

- Announcement (issue #579 in `microsoftgraph/msgraph-cli`, 2025-07-08): "The deprecation of the Microsoft Graph CLI is
  effective immediately … Customers are encouraged to migrate … to Microsoft Graph PowerShell." The repository page:
  "archived by the owner on Aug 29, 2025. It is now read-only."
  <https://github.com/microsoftgraph/msgraph-cli/issues/579>
- Microsoft 365 Developer Blog, "Microsoft Graph CLI retirement" (2025-08-29): deprecation phase from
  **2025-09-01**, **full retirement 2026-08-28**; no features, only critical security fixes until then; "We recommend
  that all CLI users transition to the Microsoft Graph PowerShell SDK."
  <https://devblogs.microsoft.com/microsoft365dev/microsoft-graph-cli-retirement/>

As of today (2026-12-18) `mgc` is past retirement. Building on it would put an unsupported binary with no security
fixes on a managed device.

### 5.2 The options

| Option | Status | Token for Mail/Calendar/Chat scopes? | Sign-in | Entra identity the admin sees | Dependency on this Mac |
|---|---|---|---|---|---|
| **A. Microsoft Graph CLI `mgc`** | **Retired 2026-08-28**, repo archived | was yes | browser / device code | (not verified) | not installed |
| **B. Microsoft Graph PowerShell SDK** (`Connect-MgGraph`, `Invoke-MgGraphRequest`) | Supported; Microsoft's named successor | **Yes**: dynamic delegated scopes via `-Scopes` | interactive (system browser) or `-UseDeviceCode`; `-ContextScope CurrentUser` persists the sign-in across sessions ([Connect-MgGraph](https://learn.microsoft.com/en-us/powershell/module/microsoft.graph.authentication/connect-mggraph?view=graph-powershell-1.0)) | "Microsoft Graph Command Line Tools" `14d82eec-…` | `pwsh` 7 + `Microsoft.Graph.Authentication` (not installed on 2026-12-17: "no `az`, `pwsh` or `dotnet`") |
| **C. Azure CLI** `az account get-access-token --resource https://graph.microsoft.com`, `az rest` | Supported | **No.** The Azure CLI app's pre-authorized Graph scopes are fixed. One report shows `scp: AuditLog.Read.All Directory.AccessAsUser.All Group.ReadWrite.All User.ReadWrite.All`, and asking for more fails with AADSTS65002 ("Consent between first party applications and resources must be configured via preauthorization") ([azure-cli#12986](https://github.com/Azure/azure-cli/issues/12986)); only `--resource`/single scope is supported ([azure-cli#30878](https://github.com/Azure/azure-cli/issues/30878)) | `az login` | "Microsoft Azure CLI" `04b07795-…` | not installed |
| **D. CLI for Microsoft 365** (PnP, community) | Maintained by the community; Microsoft names it as a community alternative (#579) | Depends on the Entra app it signs in with (**not verified**: its docs site was unreachable from this machine) | device code / browser (not verified) | its own or a tenant-registered app (not verified) | Node.js |
| **E. Native sign-in with the "Microsoft Graph Command Line Tools" client id** (theuth's own `crates/oauth`: loopback + PKCE, `crates/oauth/src/lib.rs#L6-L8`, `#L366-L384`) | No external tool | Yes, same app and scopes as B | system browser, loopback | same as B | none |

Option C's scope list dates from 2020; the mechanism (first-party pre-authorization, AADSTS65002) is what rules it out,
and that has not changed as far as the sources show.

### 5.3 Recommendation: B, Microsoft Graph PowerShell

B is the only option that is (1) supported by Microsoft today, (2) the documented successor to "the Graph CLI",
(3) able to carry every scope in §3.4, and (4) an identity a tenant admin can see, consent to, restrict and revoke.

E is technically the cleanest: no PowerShell, refresh token in theuth's vault, the same Entra app as B. But it is theuth
presenting itself as Microsoft's command-line client. Whether the owner's approval covers that is exactly Q1, so it is
listed as a possible follow-up, not the recommendation.

### 5.4 How the Graph PowerShell backend works

**Detection** (engine, on Settings open and on backend switch; never in a tool call):
1. `pwsh` from `m365.graph_powershell.pwsh`, else `PATH`, else `/opt/homebrew/bin/pwsh`, `/usr/local/bin/pwsh`,
   `/usr/local/microsoft/powershell/7/pwsh`; on Windows `pwsh.exe`, then `powershell.exe` 5.1 (the SDK supports 5.1;
   **not verified** for every cmdlet used).
2. `pwsh -NoLogo -NoProfile -NonInteractive -Command "(Get-Module -ListAvailable Microsoft.Graph.Authentication |
   Sort-Object Version -Descending | Select-Object -First 1).Version.ToString()"`, with a 20 s timeout.
3. Signed-in state: `… -Command "Get-MgContext | Select-Object Account,TenantId,ClientId,Scopes,ContextScope | ConvertTo-Json"`.
   `null` → not signed in. This never prompts.

Status values: `not_installed` (no pwsh) · `module_missing` (with the install line
`Install-Module Microsoft.Graph.Authentication -Scope CurrentUser`, shown, not run) · `signed_out` · `signed_in
{account, tenant, scopes}` · `missing_scopes {missing[]}` · `error {message}` · `latched {reason, until}` (fix plan F5).

**Sign-in (only by the user's press).** Settings › Microsoft 365 › "Sign in with Graph PowerShell" opens a terminal tile
that the user watches and can type into (the desktop's existing PTY tile), running:

```
pwsh -NoLogo -NoProfile -Command "Connect-MgGraph -Scopes '<scopes, comma-separated>' -ContextScope CurrentUser -NoWelcome [-TenantId <tid>] [-UseDeviceCode]; Get-MgContext | Select Account,TenantId,Scopes | ConvertTo-Json"
```

- Default: interactive, which opens the **user's own browser**, where Tradeweb's Okta desktop SSO works. "Device code"
  is the alternative in Settings. Many Conditional Access setups block the device-code flow; whether Tradeweb's does
  is **not known**.
- One attempt per press. When the PTY exits, theuth re-reads `Get-MgContext`. Nothing retries, and nothing re-opens the
  terminal or the browser.
- New scopes later (the user turns writes on): the same button with the larger `-Scopes`, which gives Microsoft's
  incremental consent screen.

**Getting tokens: three ways compared.**

| | (i) Export a token, call Graph with theuth's HTTP client | (ii) Shell out per call (`Invoke-MgGraphRequest`) | (iii) Long-lived `pwsh` worker proxying requests |
|---|---|---|---|
| Latency per call | ~0 (cached token; one `pwsh` start ≈ 1–4 s per refresh, about hourly; estimate, not measured) | `pwsh` start + module import per call, ≈ 2–5 s (estimate) | one start, then ≈ 50–200 ms per call (estimate) |
| Reuses `GraphClient` (paging, 401 cycle, 429, `$top`, origin pinning, streaming downloads, 4-in-flight cap) | **yes, all of it** | no: re-implemented around a subprocess | partly: paging stays in Rust, the transport is a pipe |
| Binary downloads (`m365_file_download`, VTT) | native streaming | through temp files (`-OutputFilePath`) | through temp files |
| Documented? | **No.** No cmdlet returns the token. The known technique reads the `Authorization` header from `Invoke-MgGraphRequest -OutputType HttpResponseMessage` (`$r.RequestMessage.Headers.Authorization.Parameter`); community-known, **not verified here** | yes | yes (same cmdlet) |
| Token in theuth's memory | yes (as today with the browser backend) | no | no |
| Failure blast radius | one refresh process | every call spawns | one process to supervise |

**Choice: (i) export, with (iii) as the fallback** if a future SDK version stops exposing the header. (ii) is too
slow for list-then-read tool chains and duplicates the client.

The export script (run by the engine, `-NonInteractive`, 30 s timeout, child killed on timeout or drop):

```powershell
$ErrorActionPreference = 'Stop'
$ctx = Get-MgContext
if (-not $ctx) { @{ state = 'signed_out' } | ConvertTo-Json -Compress; exit 0 }
$r = Invoke-MgGraphRequest -Method GET -Uri 'https://graph.microsoft.com/v1.0/me?$select=id' -OutputType HttpResponseMessage
@{ state = 'ok'; token = $r.RequestMessage.Headers.Authorization.Parameter;
   account = $ctx.Account; tenant = $ctx.TenantId; scopes = $ctx.Scopes } | ConvertTo-Json -Compress
```

stdout is read into memory and never logged, never written to disk. It is parsed into the same `accept()` path the
desktop answer uses (`crates/m365/src/host.rs#L287-L359`: JWT required, `exp`, audience check, account pin).
**Must test before building on it (§10 Q4):** whether `Invoke-MgGraphRequest` under `-NonInteractive` can ever open a
browser when the cached refresh token is dead. If it can, the export runs only when `Get-MgContext` shows a non-expired
context, and a silent-refresh failure is reported as `signed_out` without calling Graph.

**Caching and expiry.** Unchanged from today's engine source: the token is held in memory until 5 minutes before `exp`
(`host.rs#L200-L207`, `REFRESH_BEFORE`), one refresh in flight (§7). On a 401 the client invalidates and refreshes
once (`CONTRACT.md#L80-L81`); a second 401 is a sign-in failure (latched). The long-lived credential stays in the Graph
PowerShell SDK's own MSAL cache under `-ContextScope CurrentUser`. theuth never reads or copies it. **Not verified:**
how that cache is protected on macOS.

### 5.5 Scopes requested (default set)

Read: `User.Read People.Read User.ReadBasic.All Mail.Read Calendars.Read Chat.Read Files.Read.All Sites.Read.All
OnlineMeetings.Read OnlineMeetingArtifact.Read.All Presence.Read.All`. Writes (only when the owner turns writes on):
`Mail.ReadWrite Mail.Send Calendars.ReadWrite ChatMessage.Send`. Transcripts/recordings
(`OnlineMeetingTranscript.Read.All`, `OnlineMeetingRecording.Read.All`) are opt-in, because they always need admin
consent. Settings shows which scopes the context lacks (`missing_scopes`), and each tool's 403 names the scope
(existing `scp` diagnostic).

### 5.6 Flag for the owner

**Confirm what the approval covers before any of §5 is built.** "The Graph API CLI" could mean (a) `mgc`, which is now
retired, so the approval may predate 2025-09; (b) the Microsoft Graph PowerShell SDK; or (c) the Entra app "Microsoft
Graph Command Line Tools", which is the name the tenant's sign-in logs and consent screens show for both (a, not
verified) and (b). If (c), options B and E are both covered. If it covers `mgc` only, a new approval is needed for B.

## 6. One seam for both backends

### 6.1 The trait

Today `GraphClient` owns the HTTP and asks a `TokenSource` for bearer strings (`CONTRACT.md#L37-L53`). That works for
any backend that yields tokens (the browser capture; Graph PowerShell export). It does not work for option (iii), and
it cannot say which resources a backend serves. Add one trait above it:

```rust
#[async_trait]
pub trait M365Backend: Send + Sync {
    fn kind(&self) -> BackendKind;                       // Browser | GraphPowerShell
    /// Resources this backend can authenticate: Browser = {Graph, Outlook, Presence, Teams}; GraphPowerShell = {Graph}.
    fn resources(&self) -> &'static [Resource];
    /// Granted delegated scopes when known (PowerShell: Get-MgContext; Browser: the captured token's `scp`).
    fn scopes(&self, resource: Resource) -> Option<Vec<String>>;
    async fn status(&self) -> BackendStatus;             // Settings and m365_status
    /// One authenticated HTTP exchange. Token backends implement it with reqwest + their TokenSource;
    /// a proxy backend implements it over its worker.
    async fn send(&self, req: AuthedRequest) -> Result<RawResponse, GraphError>;
    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool);
}
```

`GraphClient` keeps everything policy-shaped: base URLs, origin pinning, `Prefer` headers, 401/429/503 rules, paging,
the 4-in-flight semaphore. It calls `backend.send` for the wire. `TokenBackend<T: TokenSource>` is the adapter both
current-style backends use, so the browser path's behaviour is byte-for-byte what it is now. Tests that build
`GraphClient::with_base(Arc::new(FixedToken), …)` (`CONTRACT.md#L144-L147`) keep working through a
`TokenBackend<FixedToken>` constructor.

The installed client becomes swappable (`ArcSwap<GraphClient>` behind `client_handle()`, `crates/m365/src/lib.rs#L113`),
so a backend switch in Settings takes effect without restarting the engine. Calls in flight finish on the old backend.

### 6.2 Routing: each family picks Graph or Outlook REST per backend

```rust
pub enum Route { Graph, OutlookRest }
impl GraphClient { pub fn route(&self, family: Family) -> Route }   // Family: Mail, Calendar, PeopleSearch, Presence, TeamsFiles
```

| Family | Browser backend | Graph PowerShell backend |
|---|---|---|
| Mail read + write | Outlook REST (as today) | **Graph** `/me/messages`, `/me/mailFolders`, `$search`/`$filter` |
| Calendar read + write | Outlook REST (as today) | **Graph** `/me/calendarView`, `/me/events`, `/me/calendars` |
| People search | Outlook suggestions (as today) | **Graph** `/me/people?$search=` (`People.Read`), then `/users?$search=` (`User.ReadBasic.All`, header `ConsistencyLevel: eventual`) |
| Presence | Teams presence host | **Graph** `POST /communications/getPresencesByUserId` (`Presence.Read.All`) |
| Me, org, files, chats, meetings | Graph (as today) | Graph (as today) |
| Recordings/transcripts via Substrate | Substrate (as today) | Graph `/me/onlineMeetings/{id}/transcripts` with admin-consented scopes, else the existing "not available" fallback (`CONTRACT.md#L200-L206`) |

Graph and Outlook REST differ in casing (`toRecipients` vs `ToRecipients`), id format and a few field names. Each
family module gets a small `normalize_*` per route, so tool output is identical whichever route served it, plus the
`backend` field (§3).

### 6.3 Work this implies for the existing read tools

Mail (`tools/mail.rs`: `#L325`, `#L364`, `#L496`, `#L539`, `#L600`, `#L671`, `#L723`, `#L820`, `#L835`, `#L857`,
`#L875`), calendar (`tools/calendar.rs#L259`, `#L301`, `#L338`, `#L370`), people (`tools/people.rs#L292`, `#L540-L581`)
and one Teams call (`tools/teams.rs#L664`) gain Graph routes. The `wiremock` tests in `crates/m365/tests/it/{mail,
calendar,people}.rs` gain a second case per tool for the Graph route.

## 7. The retry-spam fix on both backends

The fix plan's engine-side pieces move into the backend-neutral layer, so they hold for any backend:

- **Latch + cooldown (fix plan F5).** A `Latched<B: M365Backend>` wrapper sits in front of whichever backend is
  installed. After a sign-in failure it refuses for 60 s, doubling to 15 min, without calling the backend. An explicit
  sign-in (either backend's button), or a backend switch, clears it.
- **Typed final error (F6).** `TokenError::SigninFailed { reason, retry_after_s }` with "Do not call Microsoft 365 tools
  again now…", plus `structured.retryable = false`.
- **One sign-in flight (F5).** One in-flight acquisition per backend (desktop round trip, or one `pwsh` export
  process), shared by all resources and concurrent tools.
- **Cancellation (F8).** Dropping a tool call publishes `m365.token-cancel` (browser), or kills the `pwsh` child
  (`kill_on_drop`) for PowerShell.
- **No automatic interactive sign-in.** The browser backend keeps its window, with the fix plan's loop breaker (F2), no
  system-browser hand-off from redirects (F3), and explicit-only block lifting (F4). The PowerShell backend has
  *no* automatic interactive path at all: a missing or expired sign-in is `signed_out`, a latched failure, and a
  sentence telling the user to press "Sign in with Graph PowerShell". The only process theuth starts on its own is the
  `-NonInteractive` export, with a timeout and at most one at a time.

## 8. Settings and config

**Config** (`m365:` section; new keys are optional, defaults keep today's behaviour):

```yaml
m365:
  backend: browser            # browser | graph_powershell
  writes: false               # registers the seven write tools; Settings flips it
  always_ask_sends: true      # mirrors the switch in §4 into tools.always_ask
  graph_powershell:
    pwsh: null                # path; default: PATH and the usual install locations
    tenant_id: null           # passed as -TenantId when set
    login: browser            # browser | device_code
    scopes: null              # null = the §5.5 default set for the current `writes`
```

`M365Config` (`crates/m365/src/lib.rs#L41-L54`) gains these fields. Writing them from the UI uses dedicated RPCs:
`m365_backend_set {backend}`, `m365_writes_set {on}`, `m365_status` (engine-side, backend-neutral),
`m365_graph_powershell_signin` (returns the PTY job id the desktop shows). They use the single-key config writer
`runtime::write_config_value`, the one 188's `config_flag_set` uses. `backend` is an enum, not a boolean, so it does not
fit `config_flag_*`. Both switches apply live (§6.1), with no restart banner.

**Settings UI.** The section lives today at Settings › Tools › Browser › Microsoft 365, rendered only in the desktop app
(`crates/desktop/ui/src/components/settings/BrowserProfile.tsx#L166`, `isDesktop()`), because only the desktop shell
can sign in there. With an engine-side backend it must show on every client. Proposed: its own entry **Settings › Tools
› Microsoft 365**, with these rows:

1. **Sign-in method:** radio "Browser sign-in (desktop app)" / "Graph PowerShell (Microsoft Graph Command Line Tools)".
2. **Account:** dot + text from `m365_status`: signed in as …, scopes, or the latched failure reason with "Sign in
   again". For the browser method: today's Sign in / Switch account / Sign out buttons, shown in the desktop app only.
   For Graph PowerShell: "Sign in with Graph PowerShell" (opens the terminal tile), "Use device code", the detected
   `pwsh` and module version, or the install hint.
3. **Write access:** switch, off by default. Explains which scopes it asks for (Graph PowerShell) or whether the
   captured tokens carry them (browser).
4. **Always ask before anything is sent as me:** switch (§4).

The browser method's desktop-only rows keep today's component
(`crates/desktop/ui/src/components/settings/Microsoft365.tsx#L17-L66`), extended with the fix plan's `error` field.

## 9. Rollout

1. **Land the fix plan first** (F1–F4 desktop, F5/F6/F8 engine). Nothing here ships on top of the window storm.
2. **Write tools on the browser backend.** Check the captured Outlook token's `scp` for `Mail.Send` /
   `Calendars.ReadWrite`, logged as scopes only. Build `m365_mail_draft` first (Mutating, reversible), then
   `m365_chat_send` (Graph, `Chat.ReadWrite` known present), then the send/reply/forward/calendar tools on Outlook REST.
   Off by default (`m365.writes: false`). The owner turns it on and tries one draft, then one send to himself.
3. **The seam (§6.1)** with `TokenBackend` wrapping today's source, and no behaviour change. Proof: the existing `it/`
   suites pass unchanged.
4. **Graph routes** for mail, calendar and people (§6.3), selectable by a test-only override, proven by wiremock
   suites per route.
5. **Graph PowerShell backend**, after Q1 is answered: detection, terminal sign-in, export, status. Live proof on the
   owner's Mac: install `pwsh` and the module (the owner runs the install), sign in once, then `m365_me`,
   `m365_mail_search`, one draft. Expect no window or browser to open without a press.
6. **Settings page** (§8) with the switches. Update `CONTRACT.md` (scope, routes, trait) and the plugin prompt.

Shared-machine rule for implementers: gate per crate (`-p m365`, `-p desktop`, `-p tools`), one build at a time,
coordinated per the machine's build protocol.

## 10. Tests

| Where | Test |
|---|---|
| `crates/m365/tests/it/mail_write.rs` (new) | `draft_posts_to_messages_and_returns_id`; `send_with_draft_id_posts_send`; `reply_defaults_to_draft`; `reply_all_uses_create_reply_all`; `reply_sends_via_create_patch_send`; `reply_falls_back_to_one_shot_reply_without_readwrite` (403 on createReply); `forward_keeps_attachments_unless_told`; `invalid_recipient_maps_to_a_clear_message`; `send_is_never_resent_after_503` |
| same, Outlook REST variants | the same cases against `/api/v2.0` paths with PascalCase bodies |
| `crates/m365/tests/it/calendar_write.rs` (new) | `create_event_without_attendees_says_no_invitations`; `teams_meeting_sets_online_meeting_provider`; `respond_maps_tentative_to_tentatively_accept`; `respond_passes_comment_and_send_response`; `organizer_cannot_respond_message` |
| `crates/m365/tests/it/teams.rs` | `chat_send_posts_body_and_importance`; `chat_send_403_names_chat_message_send` |
| `crates/m365/src/tools/*` unit | each tool's `approval_preview` returns the card fields of §4; preview errors refuse |
| `crates/m365/tests/it/backend.rs` (new) | `token_backend_is_byte_identical_to_today` (golden requests); `route_picks_graph_for_mail_on_powershell`; `outlook_only_resource_on_powershell_is_unavailable_not_signin` |
| `crates/m365/src/pwsh.rs` unit (new) | `parses_signed_out`; `parses_ok_without_logging_token`; `missing_module_yields_install_hint`; `timeout_kills_child`; `export_never_runs_twice_concurrently` (fake `pwsh` script on `PATH`) |
| `crates/m365/tests/it/host.rs` | the fix plan's latch tests, run against both backends through `Latched` |
| `crates/tools` | `m365_send_tools_ask_under_approvals_off_when_always_ask_on` (extends `approvals_off_with_no_pin_asks_only_for_always_ask_entries`) |
| `crates/desktop/ui/src/components/settings/Microsoft365.test.tsx` (new) | renders both methods; Graph PowerShell rows on web/phone; latched reason shown |

## 11. Open questions for the owner

1. **Which tool does the approval cover?** `mgc` (retired 2026-08-28), the Graph PowerShell SDK, or the Entra app
   "Microsoft Graph Command Line Tools"? (§5.6) This decides whether B can be built, and whether E is allowed.
2. **Write access on the browser backend too, or only on Graph PowerShell?** The browser route sends through Outlook
   REST v2.0 with OWA's first-party token. It works without consent, but it is officially decommissioned for apps and
   invisible to admins.
3. **Should "Always ask before anything is sent as me" also cover `mail_send`, `mail_reply`, `mail_forward`?** Today
   they do not ask under `tools.approvals: false`.
4. **Graph PowerShell login default: system browser (recommended) or device code?**
5. **Transcripts on Graph PowerShell:** request the admin-consent scopes (`OnlineMeetingTranscript.Read.All`,
   `OnlineMeetingRecording.Read.All`), or keep transcripts browser-only?
6. **Move the Settings section** to its own Settings › Tools › Microsoft 365 entry (proposed), or keep it under Browser?

### 11.1 Owner's rulings (2026-12-18 23:35)

1. **Approval scope:** the Entra app "Microsoft Graph Command Line Tools". Options B (Graph PowerShell) and E (native
   sign-in with that client id) are both covered.
2. **Write tools on both backends:** browser (Outlook REST with OWA's token) and Graph PowerShell.
3. **`mail_send` / `mail_reply` / `mail_forward` are not forced into always-ask.** Owner: "always ask is turned on by
   the user and this isn't high enough risk to force it." The switch covers only the new m365 send-type tools.
4. **Graph PowerShell login default:** system browser.
5. **Transcripts on both backends.** Assume the admin-consent scopes (`OnlineMeetingTranscript.Read.All`,
   `OnlineMeetingRecording.Read.All`) are granted for the build, even if they can't be tested.
6. **Settings location:** Settings › Integrations › Microsoft 365.

## 12. Sources and what could not be confirmed

Sources (read 2026-12-18):
- Graph CLI retirement: <https://devblogs.microsoft.com/microsoft365dev/microsoft-graph-cli-retirement/>;
  <https://github.com/microsoftgraph/msgraph-cli/issues/579>
- Outlook REST v2.0 decommissioning: <https://devblogs.microsoft.com/microsoft365dev/final-reminder-outlook-rest-api-v2-0-and-beta-endpoints-decommissioning/>
- Graph PowerShell: <https://learn.microsoft.com/en-us/powershell/module/microsoft.graph.authentication/connect-mggraph?view=graph-powershell-1.0>,
  <https://learn.microsoft.com/en-us/powershell/module/microsoft.graph.authentication/invoke-mggraphrequest?view=graph-powershell-1.0>,
  <https://learn.microsoft.com/en-us/powershell/microsoftgraph/authentication-commands?view=graph-powershell-1.0>;
  app id: <https://practical365.com/secure-internet-access-microsoft-graph-powershell-sdk/>
- Azure CLI limits: <https://github.com/Azure/azure-cli/issues/12986>, <https://github.com/Azure/azure-cli/issues/30878>
- Graph API permissions: [sendMail](https://learn.microsoft.com/en-us/graph/api/user-sendmail?view=graph-rest-1.0),
  [message send](https://learn.microsoft.com/en-us/graph/api/message-send?view=graph-rest-1.0),
  [create message](https://learn.microsoft.com/en-us/graph/api/user-post-messages?view=graph-rest-1.0),
  [reply](https://learn.microsoft.com/en-us/graph/api/message-reply?view=graph-rest-1.0),
  [replyAll](https://learn.microsoft.com/en-us/graph/api/message-replyall?view=graph-rest-1.0),
  [createReply](https://learn.microsoft.com/en-us/graph/api/message-createreply?view=graph-rest-1.0),
  [forward](https://learn.microsoft.com/en-us/graph/api/message-forward?view=graph-rest-1.0),
  [create event](https://learn.microsoft.com/en-us/graph/api/user-post-events?view=graph-rest-1.0),
  [accept](https://learn.microsoft.com/en-us/graph/api/event-accept?view=graph-rest-1.0),
  [tentativelyAccept](https://learn.microsoft.com/en-us/graph/api/event-tentativelyaccept?view=graph-rest-1.0),
  [decline](https://learn.microsoft.com/en-us/graph/api/event-decline?view=graph-rest-1.0),
  [chat send message](https://learn.microsoft.com/en-us/graph/api/chat-post-messages?view=graph-rest-1.0);
  admin-consent flags from <https://github.com/microsoftgraph/microsoft-graph-docs-contrib/blob/main/concepts/permissions-reference.md>

Not confirmed:
1. Who wrote "Read-only" into `CONTRACT.md` (no shell for `git log`; the build sessions were not found by search).
2. Whether OWA's Outlook-audience token carries `Mail.Send` / `Calendars.ReadWrite` (rollout step 2 checks).
3. The token-export technique (`-OutputType HttpResponseMessage` → `Authorization` header): community-known, not run
   here; and whether `Invoke-MgGraphRequest -NonInteractive` can open a browser on a dead refresh token.
4. How the Graph PowerShell SDK protects its `CurrentUser` token cache on macOS.
5. `mgc`'s client id (whether it also used "Microsoft Graph Command Line Tools").
6. CLI for Microsoft 365 (option D) details: its docs site was unreachable from this machine.
7. Whether Tradeweb's Conditional Access blocks device-code sign-in, and whether user consent is enabled in the tenant.
8. That the draft id survives `send` as the sent item's id under ImmutableId.
9. Latency figures in §5.4 are estimates, not measurements (nothing was run: shared machine, documents-only brief).
