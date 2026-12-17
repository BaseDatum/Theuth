# Teams tokens: reaching meeting transcripts without an app registration

This is the research behind the Teams tools (`src/tools/teams.rs`) and behind the `teams` token
resource, which the teams lane added to the contract. Nobody here had access to a tenant. Claims
marked **[INFERENCE]** have not been observed on a live tenant.

## Bottom line

- **Microsoft Graph transcripts are out of reach.** Graph serves transcripts only with
  `OnlineMeetingTranscript.Read.All` [2]. No public Outlook or Teams first-party client is
  pre-authorized for that scope [7].
- **Teams on the web can read them, through Substrate.** Teams on the web holds a bearer token
  for `substrate.office.com`. With it, the Substrate `WorkingSetFiles` API returns each meeting
  recording with its transcript embedded as JSON. m0nkmaster/msteams-mcp (MIT, Dec 2026) uses this
  in production for its transcript tool [16].
- **The tools are built against that route.** They read by the meeting's chat id, as
  `Resource::Teams`, and fall back to Graph by `meeting_id`.
- **The desktop side is still missing.** The `m365-token` lane has to capture the Bearer header
  that a pinned Teams-on-the-web page sends to `substrate.office.com` (spec below).

## 1. What each route needs

### Microsoft Graph (an Outlook-on-the-web token, `Resource::Graph`)

| Tool | Graph call | Delegated permission | In OWA's pre-authorized set? [7] |
|---|---|---|---|
| `m365_meeting_lookup` | `GET /me/onlineMeetings?$filter=JoinWebUrl eq '…'` | `OnlineMeetings.Read` [1] | yes |
| `m365_meeting_transcripts` / `_transcript` (by `meeting_id`) | `GET /me/onlineMeetings/{id}/transcripts[/{tid}/content]` | `OnlineMeetingTranscript.Read.All`, nothing else accepted [2] | **no** |
| `m365_meeting_recordings` (by `meeting_id`) | `GET /me/onlineMeetings/{id}/recordings` | `OnlineMeetingRecording.Read.All` [3] | **no** |
| `m365_meeting_attendance` | `GET /me/onlineMeetings/{id}/attendanceReports[/{rid}/attendanceRecords]` | `OnlineMeetingArtifact.Read.All` [4] | yes |
| `m365_chats` | `GET /me/chats` | `Chat.ReadBasic` / `Chat.Read` [5] | yes (`Chat.Read`) |
| `m365_chat_messages` | `GET /me/chats/{id}/messages` | `Chat.Read` [6] | yes |

A tenant administrator can also switch off Graph access to transcripts. The API then answers
`403 Forbidden` with inner code `GraphAccessToTranscriptsDisabled` [2]. The tools report that case
on its own.

### Teams on the web (`Resource::Teams`)

| Tool | Call (base `https://substrate.office.com`) |
|---|---|
| `m365_meeting_transcripts` / `_transcript` / `m365_meeting_recordings` (by `chat_id`) | `GET /api/beta/me/WorkingSetFiles/?$filter=ItemProperties/Default/MeetingThreadId eq '<19:meeting_…@thread.v2>'&$orderby=FileCreatedTime desc&$select=SharePointItem,Visualization,ItemProperties/Default/{MeetingCallId,DriveId,RecordingStartDateTime,RecordingEndDateTime,DocumentLink,TranscriptJson}` with header `Prefer: substrate.flexibleschema,outlook.data-source="Substrate",exchange.behavior="SubstrateFiles"` |

The response is a collection (`value`, or `Items` in msteams-mcp's typing). Each item is one
recording file. `ItemProperties.Default.TranscriptJson` is a JSON **string**:
`{"entries":[{"startOffset":"00:00:03.0200000","endOffset":"…","speakerDisplayName":"…","text":"…"}, …]}`.
Offsets are in 100 ns units. The tools turn the entries into `[hh:mm:ss] Speaker: text` lines or
WebVTT. Source: msteams-mcp `src/api/transcript-api.ts` (constants `WORKING_SET_FILES_URL`,
`WORKING_SET_SELECT`, and the `Prefer` header) and `src/types/api-responses.ts:189-209` [16].

The meeting chat id (`chatInfo.threadId`) comes from Graph's `onlineMeeting`, or, when Graph
refuses, from the join URL itself: `…/l/meetup-join/19%3ameeting_X%40thread.v2/0?…` decodes to
`19:meeting_X@thread.v2`. So `m365_meeting_lookup` always returns a `chat_id`.

**Limits:**
- WorkingSetFiles indexes only the user's own working set. A recording kept in another
  organizer's OneDrive and never shared with or opened by the user does not appear. msteams-mcp
  commit `29f649e` (2026-11-06) says so and falls back to the chat route below [16].
- Only recorded and transcribed meetings appear: a transcript lives next to its recording file.
  A transcription without a recording is **[INFERENCE]** probably not indexed.

### Fallback not built: the meeting chat's `amsTranscript` link

In Teams' own chat service, the meeting chat's recording message carries
`<item type="amsTranscript" uri="…">`. That URI serves the WebVTT from the Teams async media
gateway when called with `Authorization: skype_token <skypetoken>` (msteams-mcp
`getTranscriptFromMeetingChat`, `src/utils/parsers-html.ts:16`) [16]. Two things keep it out of
this lane:
- The skype token is not an Entra bearer token. It is minted by
  `teams.microsoft.com/api/authsvc/v1.0/authz` from an `api.spaces.skype.com` token [9].
- chatsvc needs a per-user region from `DISCOVER-REGION-GTM` (msteams-mcp `55c3b55`).

Graph's view of that chat (`m365_chat_messages`) shows the recording notice
(`callRecordingEventMessageDetail` with the OneDrive URL) but not the transcript link.

## 2. Which web app holds which token

ROADtools `firstpartyscopes.json` records the pre-authorized scopes of about 500 first-party apps
[7]. EntraScopes is a browsable front end to it [8]. The rows that matter:

| Client (app id) | Graph scopes that matter | Substrate / Teams resources |
|---|---|---|
| **One Outlook Web** `9199bf20-a13f-4107-85dc-02114787ef48` | `Chat.Read`, `Chat.ReadWrite`, `OnlineMeetings.Read(Write)`, `OnlineMeetingArtifact.Read.All`; **not** `OnlineMeetingTranscript.Read.All` / `OnlineMeetingRecording.Read.All` | `66a88757-…` (= `https://substrate.office.com/search`, `https://outlook.office.com/search`): `SubstrateSearch-Internal.ReadWrite`. Also `038187f5-…` (= `https://MsaiMeetingIntelligence.substrate.office.com`): `MeetingArtifacts-Internal.Read`. Also `cc15fd57-…` (= `https://api.spaces.skype.com`): `user_impersonation` |
| **Microsoft Teams Web Client** `5e3ce6c0-2b1f-4285-8d4b-75ee78787346` | no `Chat.Read`, no `OnlineMeetings.*`, no transcript scopes | `MeetingArtifacts-Internal.Read` (`038187f5-…`), `api.spaces.skype.com` (`cc15fd57-…`), plus many internal Teams resources |
| Microsoft Teams desktop/mobile `1fec8e78-bce4-4aaf-ab1b-5451cc387264` | same Graph gaps as the web client | same family |

In the whole dataset only two apps carry `OnlineMeetingTranscript.Read.All`:
`SalesConversationIntelligenceProd` (`373aedd7-…`) and `SalesInsightsWebApp` (`b20d0d3a-…`). Both
are Dynamics confidential clients, so a web page cannot get their tokens. To reproduce:
`jq '.apps["9199bf20-a13f-4107-85dc-02114787ef48"].scopes["00000003-0000-0000-c000-000000000000"]' firstpartyscopes.json`.

The Substrate token msteams-mcp uses is the MSAL entry whose scope (`target`) contains
`SubstrateSearch`. The known forms (`src/auth/token-extractor.ts:102-115`) [16]:
- `substrate.office.com/SubstrateSearch-Internal.ReadWrite` (current)
- `substrate.office.com/search/SubstrateSearch` (older)
- `outlook.office.com/search/SubstrateSearch-Internal.ReadWrite` (some enterprise tenants)

It refreshes the token as `https://substrate.office.com/.default` (`src/auth/token-refresh-http.ts`).
New Teams keeps it on `teams.cloud.microsoft` while `teams.microsoft.com` is present and holds
nothing (`8f0d378`, 2026-07-14).

**[INFERENCE]** One Outlook Web is pre-authorized for the same `SubstrateSearch-Internal.ReadWrite`
scope. OWA's own search sends that token to `outlook.office.com/search/api/…`. Because the
enterprise-tenant form above is an `outlook.office.com/search` audience used against
`substrate.office.com`, a token captured from OWA's search requests may also be accepted by
WorkingSetFiles. That would satisfy `teams` without loading Teams at all. Worth one probe on a
live tenant before building a second web view.

## 3. Capture spec for the `m365-token` lane (`Resource::Teams`, serde `"teams"`)

- **Page to load (hidden; shown only when interaction is needed):** `https://teams.cloud.microsoft/`.
  It may redirect to `teams.microsoft.com`; pin both. New Teams keeps the Substrate token on
  `teams.cloud.microsoft` [16]. Navigation allowlist: `teams.cloud.microsoft`,
  `teams.microsoft.com`, plus the existing sign-in hosts. Pin only top-level navigation, the same
  as for Outlook.
- **Requests to read:** an `Authorization: Bearer …` header on requests from that pinned page to
  `https://substrate.office.com/*`. Teams' search and people calls go there, for example
  `substrate.office.com/search/api/v1/suggestions` [9]. Choose by request host, not by `aud`,
  because the audience varies (see above). Prefer the newest token whose `scp` contains
  `SubstrateSearch` when several are seen.
- **Try OWA first (optional):** a Bearer header OWA sends to `outlook.office.com/search/api/*` may
  work as well (the inference in §2). If the desktop offers it as `teams`, the engine's 401 retry
  (`after_rejection`) tells it to move to the Teams page.
- **Answer `failed`/`unavailable`** when the Teams page is up but no Substrate call has gone out
  within the "unavailable" delay. Lessons 1–5 and 7 of the prior-art review apply as they do for
  OWA: fresh capture only, reload to make the page send requests, survive MFA, pin the account.
- **Engine side** (already in this branch): `Resource::Teams`, `client::TEAMS_BASE =
  "https://substrate.office.com"`, known host `substrate.office.com`, and
  `GraphClient::with_teams_base` for tests. `Resource::ALL` includes `Teams`, so `host.rs` gets an
  in-flight lock for it.

## 4. Options considered

| Option | Transcripts? | Cost / risk |
|---|---|---|
| Graph with OWA's token only | No (403, explained) | none |
| **Teams on the web → Substrate WorkingSetFiles** (built, engine side) | Yes, for recorded+transcribed meetings in the user's working set | A second hidden web view (Teams) unless OWA's search token works (§2). The API is internal (`/api/beta`) but in production use. |
| Teams skype token → chatsvc `amsTranscript` | Yes, including other organizers' recordings | Non-bearer token, authsvc exchange, region discovery, internal message format |
| SharePoint token → Stream `…/media/transcripts` [12][13] | Yes, recorded meetings | Per-tenant SharePoint hosts, undocumented |
| MSAI meeting intelligence (`038187f5-…`) | Probably (recap) | Fully undocumented |

## Sources

1. Get onlineMeeting: https://learn.microsoft.com/en-us/graph/api/onlinemeeting-get?view=graph-rest-1.0
2. List transcripts (delegated `OnlineMeetingTranscript.Read.All` only;
   `GraphAccessToTranscriptsDisabled`): https://learn.microsoft.com/en-us/graph/api/onlinemeeting-list-transcripts?view=graph-rest-1.0
3. List recordings: https://learn.microsoft.com/en-us/graph/api/onlinemeeting-list-recordings?view=graph-rest-1.0
4. List meetingAttendanceReports: https://learn.microsoft.com/en-us/graph/api/meetingattendancereport-list?view=graph-rest-1.0
5. List chats: https://learn.microsoft.com/en-us/graph/api/chat-list?view=graph-rest-1.0
6. List chat messages: https://learn.microsoft.com/en-us/graph/api/chat-list-messages?view=graph-rest-1.0
7. ROADtools first-party pre-authorized scopes:
   https://github.com/dirkjanm/ROADtools/blob/master/roadtx/roadtools/roadtx/firstpartyscopes.json
8. EntraScopes: https://entrascopes.com/
9. AADInternals `Teams.ps1` (Skype token from `api.spaces.skype.com`; `substrate.office.com/search/api/v1/suggestions`):
   https://www.powershellgallery.com/packages/AADInternals/0.6.6/Content/Teams.ps1
10. Microsoft Q&A, `chatsvcagg` vs `api.spaces.skype.com` tokens:
    https://learn.microsoft.com/en-us/answers/questions/381064/azure-authentication-get-authorization-token-for-r
11. MS Teams native API end-points: https://digitalworkplace365.wordpress.com/2021/01/04/using-the-ms-teams-native-api-end-points/
12. Meeting and SharePoint-saved transcripts (`_api/v2.1/…/media/transcripts`):
    https://www.linkedin.com/pulse/how-get-meeting-sharepoint-saved-transcripts-matthew-meyer-dmaie
13. Stream API (`media/transcripts/{id}/streamContent`):
    https://techcommunity.microsoft.com/discussions/microsoft-clipchamp-discussions/stream-api/3667910
14. opencalendarcompanion `M365Origins.cs`: https://github.com/shanselman/opencalendarcompanion/blob/main/src/Companion.Core/M365Origins.cs
15. Teams pre-authorized client ids: https://microsoft.github.io/teams-sdk/cli/guides/user-authentication-setup/
16. m0nkmaster/msteams-mcp (MIT), at `619321b` (2026-12-07): `src/api/transcript-api.ts`,
    `src/auth/token-extractor.ts`, `src/auth/token-refresh-http.ts`, `src/types/api-responses.ts`,
    commits `29f649e`, `8f0d378`, `55c3b55`: https://github.com/m0nkmaster/msteams-mcp
