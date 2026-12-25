import { type QueryClient, useQueryClient } from '@tanstack/react-query'
import { useEffect } from 'react'
import { type Api, makeApi } from '@/rpc/bindings/client'
import type { PairCeremony } from "@/rpc/bindings/method.a2a.output"
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import type { SessionMemory } from "@/rpc/bindings/method.agent.output"
import type { EndlessProgress } from "@/rpc/bindings/event.agent_2eendless_2dprogress.output"
import type { TerminalHistoryReadReq, TerminalListFilter } from '@/rpc/bindings/method.agent.input'
import type { SearchCategory } from '@/rpc/bindings/method.rpc_2dcompose.input'
import { queueing } from '@/lib/outbox'
import { RpcError } from '@/rpc/client'
import { type ConnectionApi, useConnection } from '@/store/connection'
import { useScope } from '@/store/engine-scope'
import { on, onTopic } from '@/store/sessions'
import { applyApprovalsChanged } from '@/components/chat/approvals-level'
import { isPopout, openPopout } from '@/lib/popout'
import { isIos } from '@/lib/platform'
import { closeAuthBrowser } from '@/lib/tauri'
import { applySandboxEvent } from '@/store/sandboxes'
import { subscribeCloudEvents } from '@/components/cloud/events'
import { useUnlockRequests } from '@/store/unlock-requests'
import { endlessFixture } from '@/dev/endless-fixture'
import { localFixture } from '@/dev/local-fixture'

/** Records `c` in the `meshPair` map (or a contact's in `contactPair`) under its id: a second ceremony never replaces an open one's. */
export const putPair = (qc: QueryClient, c: PairCeremony, key: readonly string[] = queryKeys.meshPair) =>
  qc.setQueryData<Record<string, PairCeremony>>(key, (m) => ({ ...m, [c.id]: c }))

const deferredApis = new WeakMap<ConnectionApi, Api>()

/**
 * Stable `Api` wrapper for the window between router mount on cold launch and `boot()` wiring `client`/`api`:
 * queued additive writes (`lib/outbox`) hold until the socket opens and then dispatch through the live `client`;
 * reads fail with the standard transport error (and React Query queries stay paused via `followConnection`).
 */
function deferredApi(conn: ConnectionApi): Api {
  let api = deferredApis.get(conn)
  if (!api) {
    api = makeApi(
      queueing(conn, {
        call: async <T>(method: string, params: unknown[]): Promise<T> => {
          const client = conn.getState().client
          if (!client) throw new RpcError(-32300, 'not connected')
          return client.call<T>(method, params)
        },
      }),
    )
    deferredApis.set(conn, api)
  }
  return api
}

/** The active engine's `Api`. Falls back to a deferred queueing wrapper while the engine is still connecting on cold launch. In dev the 137 and 177 fixtures may answer the endless and local-server methods (`dev/endless-fixture.ts`, `dev/local-fixture.ts`). */
export function useApi(): Api {
  const { connection } = useScope()
  const api = useConnection((s) => s.api) ?? deferredApi(connection)
  return import.meta.env.DEV ? localFixture(endlessFixture(api)) : api
}

export const queryKeys = {
  sessions: ['sessions'] as const,
  /** `agents_list()` — the Agents page roster (`components/tasks/queries` `keys.agents` aliases it); refreshed with `sessions` (100 D5). */
  roster: ['roster'] as const,
  session: (id: string) => ['session', id] as const,
  /** `session_orphans(id)` (68 §4.3); dropped on `SessionOwnerChanged`. */
  sessionOrphans: (id: string) => ['session-orphans', id] as const,
  /** 183 §6.8: `mesh_nearby()`, patched in place by `MeshEvent.nearby`; under `mesh` so a peer change refetches it. */
  meshNearby: ['mesh', 'nearby'] as const,
  /** 183 §6.8: every `PairCeremony` by id, from `mesh_pair_nearby` and each `MeshEvent.pair` (no fetch of its own). */
  meshPair: ['mesh-pair'] as const,
  /** 183 §12.9: `vault_rotation()`, patched in place by `SecretsRotation`. */
  vaultRotation: ['vault-rotation'] as const,
  /** `sessions_status()` (68 §10): Settings → Network → Advanced → Sessions. */
  sessionsStatus: ['sessions-status'] as const,
  /** `list_project_styles()` (51 §3 as-built); the style dialog invalidates it after `set_project_style`. */
  projectStyles: ['project-styles'] as const,
  /** Prefix of every unified-search page (49 §4.2); invalidated by `useInvalidateOn` and the reconnect/`Lagged` reload. */
  searchAll: ['search'] as const,
  /**
   * One `search` request (49 §5.3): engine scope comes from the per-engine QueryClient; `categories` is the
   * canonical selected set; `gen` is the dialog-open generation, so a reopen never adopts a prior open's fetch.
   */
  search: (q: string, categories: readonly SearchCategory[], limit: number, gen = 0) =>
    ['search', q, categories, limit, gen] as const,
  models: ['models'] as const,
  mcp: (s: string | null) => ['mcp', s] as const,
  /** 206: `list_builtins(session)`; every builtins switch invalidates it for the session and for `null`. */
  builtins: (s: string | null) => ['builtins', s] as const,
  toolCategories: (session: string | null) => ['tool-categories', session] as const,
  /** `session_effective_tools(session, draft)`: unified effective state + reasons per group and MCP server. */
  effectiveTools: (session: string | null, draftKey?: string) =>
    draftKey !== undefined ? (['effective-tools', session, draftKey] as const) : (['effective-tools', session] as const),
  /** 219: `get_always_ask(session)`; prefix `['always-ask']` covers every chat (children inherit, the global list is everyone's). */
  alwaysAsk: (s: string | null) => ['always-ask', s] as const,
  skills: ['skills'] as const,
  skill: (name: string) => ['skill', name] as const,
  logins: ['logins'] as const,
  providers: ['providers'] as const,
  /** 256: `model_catalog_status()` — live models.dev cache status; invalidated on `ModelCatalogChanged`. */
  modelCatalog: ['model-catalog'] as const,
  /** 177: `provider_models(name)`, the limits editor of a provider row; under `providers` so a provider change refetches it. */
  providerModels: (name: string) => ['providers', 'models', name] as const,
  /** 177: `local_servers_probe()` — fetched on Find running servers only; the rows stay through a re-probe. */
  localServers: ['local-servers'] as const,
  awsProfiles: ['aws-profiles'] as const,
  acp: ['acp'] as const,
  acpRegistry: ['acp', 'registry'] as const,
  /** `profiles_list()`: every saved profile with its measured token size; `profile_put` / `profile_delete` invalidate it. */
  profiles: ['profiles'] as const,
  /** `profile_offers_list()`: pending suggested profiles from plugins / MCP servers; `profile_offer_accept` / `profile_offer_dismiss` invalidate it (and `profiles` on accept). */
  profileOffers: ['profile-offers'] as const,
  /** `list_tools()`: the registered tool catalog (names feed the profile tool picker). */
  listTools: ['list-tools'] as const,
  agents: (id: string) => ['agents', id] as const,
  /** `session_cost(id)` (51 §6.5); invalidated by `ModelUsageChanged`. */
  sessionCost: (id: string) => ['session-cost', id] as const,
  /** `usage_limits()` (160 §5); invalidated by `ModelUsageChanged` (matches `LIMITS_KEY`). */
  usageLimits: ['costs', 'limits'] as const,
  /** `advisor_status(id)` (125 §8.1); patched in place by `AdvisorChanged`. */
  advisorStatus: (id: string) => ['advisor-status', id] as const,
  /** `session_knowledge_harvester(id)`: the chat's own knowledge harvester pick; the setter's reply replaces it. */
  sessionKnowledgeHarvester: (id: string) => ['session-knowledge-harvester', id] as const,
  terminals: (id: string) => ['terminals', id] as const,
  /** 234 §7: terminal history list, record metadata, transcript pages, commands, and events. */
  terminalHistory: ['terminal-history'] as const,
  terminalHistoryList: (filter?: TerminalListFilter) => ['terminal-history', 'list', filter ?? {}] as const,
  terminalHistoryRecord: (id: string) => ['terminal-history', 'record', id] as const,
  terminalHistoryRead: (id: string, req?: Omit<TerminalHistoryReadReq, 'id'>) => ['terminal-history', 'read', id, req ?? {}] as const,
  terminalHistoryCommands: (id: string) => ['terminal-history', 'commands', id] as const,
  terminalHistoryEvents: (id: string) => ['terminal-history', 'events', id] as const,
  jobs: (id: string) => ['jobs', id] as const,
  jobHistory: (id: string, mode: 'page' | 'infinite') => ['jobs', id, 'history', mode] as const,
  prompt: (id: string) => ['prompt', id] as const,
  contextView: (id: string) => ['context-view', id] as const,
  /** 212 §2: `file_view_read(session, path)` of a `show_file` tile or card; refetched only by its Refresh. */
  fileView: (session: string, path: string) => ['file-view', session, path] as const,
  /** 212 §2: `diff_view_read(session, spec)` of a `show_diff` tile or card; refetched only by its Refresh. */
  diffView: (session: string, spec: unknown) => ['diff-view', session, spec] as const,
  knowledge: ['knowledge'] as const,
  knowledgeList: ['knowledge', 'list'] as const,
  knowledgeDoc: (id: string) => ['knowledge', 'doc', id] as const,
  /** Prefix of every `knowledgeHistory` page; commits are immutable, so revisions are keyed apart and never invalidated. */
  knowledgeHistories: ['knowledge', 'history'] as const,
  knowledgeHistory: (id: string | null, limit: number) =>
    ['knowledge', 'history', id, limit] as const,
  knowledgeRevision: (commit: string, id: string | null) =>
    ['knowledge', 'revision', commit, id] as const,
  knowledgeSearch: (q: string) => ['knowledge', 'search', q] as const,
  /** `knowledge_read_revision`: commits are immutable, so never invalidated. */
  knowledgeReadRevision: (id: string, commit: string) =>
    ['knowledge', 'read-revision', id, commit] as const,
  artifacts: ['artifacts'] as const,
  artifact: (callId: string) => ['artifacts', 'get', callId] as const,
  artifactSearchMatch: (callId: string, q: string) => ['artifacts', 'match', callId, q] as const,
  /** `doc_list(note)` (59 §7.3); invalidated by `DocumentChanged`. */
  notes: ['notes'] as const,
  info: ['info'] as const,
  titleModel: ['title-model'] as const,
  /** `title_effort()` (194); refetched with `titleModel` (a model change may drop it). */
  titleEffort: ['title-effort'] as const,
  /** `subagent_model()`; Settings › Models › Defaults sets it (148 R2: native subagents' default). */
  subagentModel: ['subagent-model'] as const,
  /** `subagent_effort()` (194 row 3); the Subagents row's chips set it, a subagent model change refetches it. */
  subagentEffort: ['subagent-effort'] as const,
  /** `theuth_agent_model()` (148 R3); Settings › Models › Defaults and the Agents page's theuth tab set it. */
  theuthAgentModel: ['theuth-agent-model'] as const,
  /** `theuth_agent_effort()` (194 rows 4–5); the theuth agent pickers' chips set it, a theuth model change refetches it. */
  theuthAgentEffort: ['theuth-agent-effort'] as const,
  /** `vision_model()` (52 §3.2); slash setters and the General dropdown invalidate this same key. */
  visionModel: ['vision-model'] as const,
  /** `vision_effort()` (194); refetched with `visionModel`. */
  visionEffort: ['vision-effort'] as const,
  /** `escalate_model()` (57 §0.9); the Agent loop dropdown and `/escalate` set it. */
  escalateModel: ['escalate-model'] as const,
  /** `escalate_effort()` (194); refetched with `escalateModel`. */
  escalateEffort: ['escalate-effort'] as const,
  /** `approval_model()` (239); Settings › Models › Helpers Approval explainer row. */
  approvalModel: ['approval-model'] as const,
  /** `approval_effort()` (239); refetched with `approvalModel`. */
  approvalEffort: ['approval-effort'] as const,
  /** `knowledge_harvester_model()`: the knowledge harvester's default (Settings › Models › Helpers). */
  knowledgeHarvesterModel: ['knowledge-harvester-model'] as const,
  /** `knowledge_harvester_effort()`; refetched with `knowledgeHarvesterModel` (a model change may drop it). */
  knowledgeHarvesterEffort: ['knowledge-harvester-effort'] as const,
  signal: ['signal'] as const,
  slack: ['slack'] as const,
  /** `slack_manifest()` (170 D1): static per engine build; not under `slack` so channel events never refetch it. */
  slackManifest: ['slack-manifest'] as const,
  telegram: ['telegram'] as const,
  whatsapp: ['whatsapp'] as const,
  imessage: ['imessage'] as const,
  computer: ['computer'] as const,
  /** `web_profile_sites()` (209 §6): Settings › Browser; refreshed on `WebProfileChanged`. */
  webProfileSites: ['web-profile-sites'] as const,
  /** `web_profile_status()` (209 §4.4): Settings › Browser's Sharing row. */
  webProfileStatus: ['web-profile-status'] as const,
  secrets: ['secrets'] as const,
  /** 221 §6.3: `list_secret_connections()`. */
  secretConnections: ['secret-connections'] as const,
  /** 221 §9.1: `list_external_secrets(conn, { query, deleted })` pages; `secretExternal` alone matches every connection. */
  secretExternal: ['secret-external'] as const,
  secretExternalList: (conn: string, query: string, deleted: boolean) => ['secret-external', conn, query, deleted] as const,
  /** 221 §12.4: `list_sends(conn)`. */
  secretSends: (conn: string) => ['secret-sends', conn] as const,
  /** 221 D20: `get_external_settings()`. */
  secretExternalSettings: ['secret-external-settings'] as const,
  /** `get_secret_ux_settings()` (`secrets.ux`: display card timeouts & batched approval window). */
  secretUxSettings: ['secret-ux-settings'] as const,
  /** `get_approval_ux_settings()` (`tools.approval_ux`: explanations & same-tool approval grouping). */
  approvalUxSettings: ['approval-ux-settings'] as const,
  updateStatus: ['update-status'] as const,
  voice: ['voice'] as const,
  /** `get_communication(session)`; `null` is the global switch. Prefix `['communication']` covers every session (children inherit, so any change invalidates all). */
  communication: (session: string | null) => ['communication', session] as const,
  peers: (session: string, query: string | null) => ['peers', session, query] as const,
  // Plain pages and InfiniteData must never share a cache entry; the session prefix invalidates both.
  peerMessages: (session: string, pendingOnly: boolean, mode: 'page' | 'infinite') =>
    ['peer-messages', session, pendingOnly, mode] as const,
  peerMessage: (session: string, id: string) => ['peer-message', session, id] as const,
  /** 199: `contact_file(holder, id)` and `contact_file_thumbnail(holder, id)`, answered by the holder. */
  contactFile: (holder: string, id: string) => ['contact-file', holder, id] as const,
  contactFileThumbnail: (holder: string, id: string) => ['contact-file-thumbnail', holder, id] as const,
  a2a: ['a2a'] as const,
  /** 183 §12.7: `contact_list()`, under `a2a` so `A2aChanged` refetches it. */
  contacts: ['a2a', 'contacts'] as const,
  /** 183 §7.6: `a2a_exports()`, under `a2a`. */
  exports: ['a2a', 'exports'] as const,
  /** 183: `contact_first_waiting()`, under `a2a` so `A2aChanged` refetches it. */
  waiting: ['a2a', 'waiting'] as const,
  /** 183 §7.1: `contact_nearby()`, patched in place by `ContactEvent` `contact_nearby`. */
  contactNearby: ['a2a', 'nearby'] as const,
  /** 183 §7.4: every contact `PairCeremony` by id, from `contact_pair` and each `contact_pair` event (no fetch of its own). */
  contactPair: ['contact-pair'] as const,
  /** 213 §2: every `sharing_list(kinds)`; refetched on `share.changed@1`, `a2a.changed@1`, `document.changed@1`, `document.sharing@1`. */
  sharing: ['sharing'] as const,
  /** 231 §5: Settings › Sharing › Events — receiver status, endpoints list, and recent event log. */
  events: ['events'] as const,
  eventsReceiver: ['events', 'receiver'] as const,
  eventsEndpoints: ['events', 'endpoints'] as const,
  eventsLog: (endpoint: string | null) => ['events', 'log', endpoint] as const,
  // 53 (03 §3): `meetings` is the prefix of the list and every `meeting(id)`; status/topics are the current recording.
  meetings: ['meetings'] as const,
  meeting: (id: string) => ['meetings', id] as const,
  meetingStatus: ['meeting-status'] as const,
  meetingBriefs: (id: string) => ['meeting-briefs', id] as const,
  meetingLive: (id: string) => ['meeting-live', id] as const,
  meetingProcesses: ['meeting-processes'] as const,
  meetingPermissions: ['meeting-permissions'] as const,
  // 53 (04 §7): the transcript of record and the summary of one meeting; the enrolled speaker profiles.
  meetingTranscript: (id: string) => ['meeting-transcript', id] as const,
  meetingSummary: (id: string) => ['meeting-summary', id] as const,
  meetingSpeakers: ['meeting-speakers'] as const,
  /** `meeting_templates()` (158 §11.1): Settings › Meetings' Template select and Templates list, the start form's select. */
  meetingTemplates: ['meeting-templates'] as const,
  /** `meeting_suggest_speakers(id)` (158 §10.3): fetched only when Review's *Suggest names* asks; Accept/Not them edit the cached list. */
  meetingSuggestions: (id: string) => ['meeting-suggestions', id] as const,
  /** `search_settings_get()` (16 §8): Settings › Search providers and defaults. */
  searchSettings: ['search-settings'] as const,
  /** `search_status()` (16 §8): per-engine health from the last calls. */
  searchStatus: ['search-status'] as const,
  /** `meeting_live_diarization()` (07 §6): the Settings › Meetings switch. */
  meetingLiveDiarization: ['meeting-live-diarization'] as const,
  // 57 §3.4 / §7.1: the decision oracle — `decision_mode(prefix)` (Labs switches, the Meetings pointer, the island's
  // mode badge), `decision_training(prefix)` (Labs capture/share rows), `decision_stats()` (Labs counters).
  decisionMode: (prefix: string) => ['decision-mode', prefix] as const,
  decisionTraining: (prefix: string) => ['decision-training', prefix] as const,
  decisionStats: ['decision-stats'] as const,
  /** `decision_loaded()` (57 §2.1): the Labs header's "Decision models loaded now" line. */
  decisionLoaded: ['decision-loaded'] as const,
  // 126 §10: Settings › Double — `double_status()`, `double_classes()`, `double_class(key)`, `double_settings_get()`.
  doubleStatus: ['double', 'status'] as const,
  doubleClasses: ['double', 'classes'] as const,
  doubleClass: (key: string) => ['double', 'class', key] as const,
  doubleSettings: ['double', 'settings'] as const,
  /** Prefix of every double query; a `DoubleTrainingState` / `DoubleVersionActivated` invalidates all of it. */
  doubleAll: ['double'] as const,
  // 53 (05 §7): the brief cache — `briefs` prefixes every list/search page; a `BriefChanged` invalidates all of it.
  briefs: ['briefs'] as const,
  briefsList: (tag: string | null) => ['briefs', 'list', tag] as const,
  briefsSearch: (q: string) => ['briefs', 'search', q] as const,
  briefTags: ['briefs', 'tags'] as const,
  /** 137 §11.2 `session_memory(id)`: the header's ∞ badge and the Memory panel; refetched on `EndlessProgress`. */
  sessionMemory: (id: string) => ['session-memory', id] as const,
  /** 137 §11.1 `endless_settings_get()`: Settings → Memory and the New chat ∞ switch's initial state. */
  endlessSettings: ['endless-settings'] as const,
  /** `peer_chain_limit()`: the live agent-to-agent hand-off limit (0 = none), Settings › Agent › Loop. */
  peerChainLimit: ['peer-chain-limit'] as const,
  // 216 §12.2: Settings › Plugins — `plugin_list()` under `plugins`, `plugin_get(name)` and `plugin_logs(name)` under it,
  // so a `PluginState` / `PluginsChanged` refetches every plugin query at once.
  plugins: ['plugins'] as const,
  plugin: (name: string) => ['plugins', name] as const,
  pluginLogs: (name: string) => ['plugins', 'logs', name] as const,
  /** `list_prompt_sections()`: Settings › Prompt › System. */
  promptSections: ['prompt-sections'] as const,
  /** 232: `list_environments()`, `get_environment(name)`, and `get_session_environments(session)`. */
  environments: ['environments'] as const,
  environment: (name: string) => ['environments', 'detail', name] as const,
  sessionEnvironments: (session: string) => ['session-environments', session] as const,
}

/** One `list_sessions` row with `SessionOwnerChanged` applied; the list is returned as is when the session is not in it. */
export function withOwner(
  rows: readonly SessionSummary[] | undefined,
  e: { session: string; owner: string; epoch: number; here: boolean },
): SessionSummary[] | undefined {
  if (!rows?.some((s) => s.id === e.session)) return rows as SessionSummary[] | undefined
  return rows.map((s) => (s.id === e.session ? { ...s, owner: e.owner, epoch: e.epoch, here: e.here } : s))
}

const SESSIONS_DEBOUNCE_MS = 500

/** 183 W-7: a replicated commit is how a remote session's running state reaches this engine's `list_sessions`, so it refetches the list too. */
export function onContextChanged(search: () => void, sessions: () => void): () => void {
  return on("agent.events@1", 'ContextChanged', (e) => {
    search()
    if (e.reason === 'replicated') sessions()
  })
}

/**
 * 137 §11.2: the compactor advanced (throttled server-side to 2 Hz); the ∞ badge and Memory panel re-read the view.
 * 137F: the event's `stalled` lands in the cache at once (the refetch follows), so the failing row appears and clears with it.
 */
export function applyEndlessProgress(qc: QueryClient, e: EndlessProgress): void {
  qc.setQueryData<SessionMemory>(queryKeys.sessionMemory(e.session), (m) => m && { ...m, stalled: e.stalled ?? null })
  void qc.invalidateQueries({ queryKey: queryKeys.sessionMemory(e.session) })
}

/**
 * Wire events to query invalidation (25 §6.2): the session list debounced, the rest immediate. The agents roster
 * (`status`, `desk`) rides the same debounce (100 D5), so the Agents page's chips follow turns within ~0.5 s.
 */
export function useInvalidateOn(): void {
  const qc = useQueryClient()
  useEffect(() => {
    let timer: number | undefined
    const sessions = () => {
      clearTimeout(timer)
      timer = window.setTimeout(() => {
        void qc.invalidateQueries({ queryKey: queryKeys.sessions })
        void qc.invalidateQueries({ queryKey: queryKeys.roster })
      }, SESSIONS_DEBOUNCE_MS)
    }
    const search = () => void qc.invalidateQueries({ queryKey: queryKeys.searchAll })
    // The model inventory and both model settings depend on configured providers (52 §3.2): refetch
    // after an auth change and after a reconnect reload (`App.reload`), whose gap may have hidden one. A
    // settled resync (a context edit, 129's `Lagged`) touches one transcript only — nothing here.
    const models = (ev?: Event) => {
      if (ev instanceof CustomEvent && (ev.detail as { settled?: boolean } | null)?.settled) return
      void qc.invalidateQueries({ queryKey: queryKeys.models })
      void qc.invalidateQueries({ queryKey: queryKeys.titleModel })
      void qc.invalidateQueries({ queryKey: queryKeys.subagentModel })
      void qc.invalidateQueries({ queryKey: queryKeys.theuthAgentModel })
      void qc.invalidateQueries({ queryKey: queryKeys.visionModel })
      void qc.invalidateQueries({ queryKey: queryKeys.escalateModel })
      void qc.invalidateQueries({ queryKey: queryKeys.approvalModel })
    }
    window.addEventListener('theuth:reload-session', models)
    const offs = [
      on("agent.events@1", 'TurnStarted', sessions),
      on("agent.events@1", 'TurnFinished', () => {
        sessions()
        search()
      }),
      on("agent.events@1", 'SubagentSpawned', sessions),
      on("agent.events@1", 'StreamForked', sessions),
      on("agent.events@1", 'ObservedChildChanged', sessions),
      on("agent.events@1", 'TitleChanged', () => {
        sessions()
        search()
      }),
      on("agent.events@1", 'Compacted', search),
      // 183 W-7: a replicated commit is how a remote session's running state reaches this engine's `list_sessions`.
      onContextChanged(search, sessions),
      on("agent.events@1", 'SessionDeleted', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.sessions })
        void qc.invalidateQueries({ queryKey: queryKeys.roster })
        search()
        window.dispatchEvent(new CustomEvent('theuth:session-closing', { detail: e }))
      }),
      on("agent.events@1", 'SessionClosing', (e) => {
        window.dispatchEvent(new CustomEvent('theuth:session-closing', { detail: e }))
      }),
      on("agent.events@1", 'ModelUsageChanged', (e) => {
        void qc.invalidateQueries({ queryKey: ['session-cost', e.session] })
        void qc.invalidateQueries({ queryKey: queryKeys.usageLimits })
      }),
      on("agent.events@1", 'SessionMetadataChanged', () => {
        sessions()
        void qc.invalidateQueries({ queryKey: queryKeys.artifacts })
      }),
      // Ownership moved (68 §4.2): patch the cached rows at once so chips, header and menus follow live; the
      // debounced refetch settles the rest, and the session's orphans are re-asked.
      on("agent.events@1", 'SessionOwnerChanged', (e) => {
        qc.setQueryData<SessionSummary[]>(queryKeys.sessions, (rows) => withOwner(rows, e))
        void qc.invalidateQueries({ queryKey: queryKeys.sessionOrphans(e.session) })
        void qc.invalidateQueries({ queryKey: queryKeys.sessionsStatus })
        sessions()
      }),
      // A server that just connected may carry a `suggested_profile`: the engine records the offer on connect.
      on("tools.mcp-progress@1", 'McpProgress', () => {
        void qc.invalidateQueries({ queryKey: ['mcp'] })
        void qc.invalidateQueries({ queryKey: ['effective-tools'] })
        void qc.invalidateQueries({ queryKey: queryKeys.profileOffers })
      }),
      on("agent.login@1", 'LoginFinished', () => {
        if (isIos()) void closeAuthBrowser()
        void qc.invalidateQueries({ queryKey: queryKeys.logins })
        models()
      }),
      // 256: live catalog fetch, provider refresh, or external edit to models.dev.json / models.json.
      on("agent.events@1", 'ModelCatalogChanged', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.providers })
        void qc.invalidateQueries({ queryKey: queryKeys.modelCatalog })
        models()
      }),
      on("knowledge.changed@1", 'KnowledgeChanged', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.knowledgeList })
        void qc.invalidateQueries({ queryKey: queryKeys.knowledgeDoc(e.id) })
        void qc.invalidateQueries({ queryKey: queryKeys.knowledgeHistories })
        search()
      }),
      on("artifact.shown@1", 'ArtifactShown', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.artifacts })
        search()
      }),
      on("document.changed@1", 'DocumentChanged', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.notes })
        void qc.invalidateQueries({ queryKey: queryKeys.sharing })
      }),
      // 213 §4: a document's members or links changed (create, revoke, join, role change).
      onTopic('document.sharing@1', () => void qc.invalidateQueries({ queryKey: queryKeys.sharing })),
      onTopic('share.changed@1', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.sharing })
        void qc.invalidateQueries({ queryKey: queryKeys.eventsReceiver })
        void qc.invalidateQueries({ queryKey: queryKeys.eventsEndpoints })
      }),
      on("secrets.events@1", 'SecretsChanged', () => void qc.invalidateQueries({ queryKey: queryKeys.secrets })),
      on("secrets.events@1", 'SecretResolved', () => void qc.invalidateQueries({ queryKey: queryKeys.secrets })),
      // 221 §9.4: an agent's call waits on a locked connection; `UnlockHost` shows the card until it resolves.
      on("secrets.events@1", 'ExternalUnlockRequested', (e) => useUnlockRequests.getState().add(e)),
      on("secrets.events@1", 'ExternalUnlockResolved', (e) => {
        useUnlockRequests.getState().resolve(e.id)
        if (e.unlocked) void qc.invalidateQueries({ queryKey: queryKeys.secretConnections })
      }),
      // 183 §12.2: an approvals switch on the engine that applies it (relayed for a session owned elsewhere).
      on("tools.approvals-changed@1", 'ApprovalsChanged', (e) => {
        applyApprovalsChanged(qc, e)
        if (e.session == null) void qc.invalidateQueries({ queryKey: queryKeys.info })
      }),
      on("agent.communication@1", 'CommunicationChanged', () => {
        void qc.invalidateQueries({ queryKey: ['communication'] })
        void qc.invalidateQueries({ queryKey: ['peers'] })
        void qc.invalidateQueries({ queryKey: queryKeys.info })
      }),
      on("agent.peer-message@1", 'PeerMessageChanged', (e) => {
        void qc.invalidateQueries({ queryKey: ['peer-messages', e.session] })
        void qc.invalidateQueries({ queryKey: queryKeys.peerMessage(e.session, e.id) })
      }),
      on("a2a.changed@1", 'A2aChanged', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.a2a })
        void qc.invalidateQueries({ queryKey: queryKeys.sharing })
        void qc.invalidateQueries({ queryKey: ['communication'] })
        void qc.invalidateQueries({ queryKey: ['peers'] })
      }),
      // 125 §8.1: the event carries the whole status — written into the query, no refetch.
      on("agent.events@1", 'AdvisorChanged', (e) => qc.setQueryData(queryKeys.advisorStatus(e.session), e.status)),
      // Another client's knowledge harvester pick: the event carries the stored pick — written into the query, no refetch.
      on("agent.events@1", 'KnowledgeHarvesterChanged', (e) => qc.setQueryData(queryKeys.sessionKnowledgeHarvester(e.session), e.harvester)),
      // 53 (03 §3): the list and the current status follow the state machine; a title lands at `Summarized`.
      on("meeting.events@1", 'Started', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.meetings })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingStatus })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingPermissions })
        void qc.invalidateQueries({ queryKey: queryKeys.meeting(e.meeting) })
      }),
      on("meeting.events@1", 'State', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.meetings })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingStatus })
        void qc.invalidateQueries({ queryKey: queryKeys.meeting(e.meeting) })
      }),
      on("meeting.events@1", 'Deleted', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.meetings })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingStatus })
      }),
      on("meeting.events@1", 'ReviewReady', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.meeting(e.meeting) })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingTranscript(e.meeting) })
      }),
      on("meeting.events@1", 'Summarized', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.meetings })
        void qc.invalidateQueries({ queryKey: queryKeys.meeting(e.meeting) })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingSummary(e.meeting) })
        void qc.invalidateQueries({ queryKey: queryKeys.meetingTranscript(e.meeting) })
      }),
      // 156 D4: topic briefs publish only `TopicAdded` (the model's `meeting_topic`, the alias scan), so the page's brief
      // column re-reads `meeting_briefs` on every topic/brief event rather than listening for `Brief` alone.
      on("meeting.events@1", 'TopicAdded', (e) => void qc.invalidateQueries({ queryKey: queryKeys.meetingBriefs(e.meeting) })),
      on("meeting.events@1", 'TopicRemoved', (e) => void qc.invalidateQueries({ queryKey: queryKeys.meetingBriefs(e.meeting) })),
      on("meeting.events@1", 'Brief', (e) => void qc.invalidateQueries({ queryKey: queryKeys.meetingBriefs(e.meeting) })),
      on("meeting.briefs@1", 'BriefChanged', () => void qc.invalidateQueries({ queryKey: queryKeys.briefs })),
      // 158 §7.6 (W2): a source was added, removed, refreshed or errored, or a push landed — Settings › Calendar's
      // rows and every Upcoming / `[▾]` list re-read.
      on("meeting.calendar@1", 'SourcesChanged', () => {
        void qc.invalidateQueries({ queryKey: ['calendar-sources'] })
        void qc.invalidateQueries({ queryKey: ['calendar-events'] })
      }),
      // 79 §4.4: VM rows are patched in place; the bring-up log per name; `OpenDesktop` (the `sandbox_desktop` tool) pops
      // the window out of the main shell only — pop-outs receive the same stream. `Changed` is also a `ScheduleEvent`.
      on("sandbox.events@1", 'Changed', (e) => {
        if ('sandbox' in e) applySandboxEvent(qc, e)
      }),
      on("sandbox.events@1", 'Removed', (e) => applySandboxEvent(qc, e)),
      on("sandbox.events@1", 'Progress', (e) => applySandboxEvent(qc, e)),
      on("sandbox.events@1", 'OpenDesktop', (e) => {
        if (!isPopout()) void openPopout({ kind: 'vm', name: e.name })
      }),
      // 224: cloud node rows, progress and ready/failed notices stay live even when Settings is closed;
      // ref-counted with `useCloudEvents()` so mounting a cloud view never double-applies events.
      subscribeCloudEvents(qc),
      // 67 §4, bridged since 79: the Network page's peers and lease follow the bus instead of the poll alone.
      on("mesh.events@1", 'peer', () => void qc.invalidateQueries({ queryKey: ['mesh'] })),
      on("mesh.events@1", 'lease', () => void qc.invalidateQueries({ queryKey: ['mesh'] })),
      on("mesh.events@1", 'changed', () => void qc.invalidateQueries({ queryKey: ['mesh'] })),
      // 183 §6.8 / §12.9: Settings › Network's Nearby list, pair dialog and rotation banner carry the whole state.
      on("mesh.events@1", 'nearby', (e) => qc.setQueryData(queryKeys.meshNearby, e.data)),
      on("mesh.events@1", 'pair', (e) => {
        putPair(qc, e.data)
        if (e.data.state === 'paired') void qc.invalidateQueries({ queryKey: ['mesh'] })
      }),
      on("secrets.events@1", 'SecretsRotation', ({ type: _, ...state }) => qc.setQueryData(queryKeys.vaultRotation, state)),
      // 183 §7.4 / §7.1: Add contact's Nearby agents and the ceremony carry the whole state.
      on("a2a.contacts@1", 'contact_nearby', (e) => qc.setQueryData(queryKeys.contactNearby, e.data)),
      on("a2a.contacts@1", 'contact_pair', (e) => {
        putPair(qc, e.data, queryKeys.contactPair)
        if (e.data.state === 'paired') void qc.invalidateQueries({ queryKey: queryKeys.contacts })
      }),
      on("agent.endless-progress@1", 'EndlessProgress', (e) => applyEndlessProgress(qc, e)),
      // 216 §12.2: a lifecycle change or a changed set (placements, order, hidden flags, cards) re-reads Settings › Plugins.
      // An installed or changed plugin may carry a `suggested_profile`: the engine records the offer then.
      on("plugins.ui@1", 'PluginState', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.plugins })
        void qc.invalidateQueries({ queryKey: queryKeys.profileOffers })
      }),
      on("plugins.ui@1", 'PluginsChanged', () => {
        void qc.invalidateQueries({ queryKey: queryKeys.plugins })
        void qc.invalidateQueries({ queryKey: queryKeys.profileOffers })
      }),
      // 232 §9: environment CRUD/approval/test and per-session activation updates (`environments.changed@1`).
      onTopic('environments.changed@1', (e) => {
        // A login check publishes `LoginState`; invalidating ['environments'] here refetched the check, which published
        // again — the endless "Check status" spinner. Write the result in place and refetch nothing.
        if (e.type === 'LoginState') {
          qc.setQueryData(['environments', e.name, 'logins'], { logins: e.logins })
          return
        }
        void qc.invalidateQueries({
          queryKey: queryKeys.environments,
          predicate: (q) => q.queryKey[2] !== 'logins',
        })
        if (e.type === 'EnvironmentsChanged') {
          void qc.invalidateQueries({ queryKey: queryKeys.environment(e.name) })
        } else if (e.type === 'SessionEnvironmentsChanged') {
          void qc.invalidateQueries({ queryKey: queryKeys.sessionEnvironments(e.session) })
        } else {
          void qc.invalidateQueries({ queryKey: ['session-environments'] })
        }
      }),
    ]
    return () => {
      clearTimeout(timer)
      window.removeEventListener('theuth:reload-session', models)
      for (const off of offs) off()
    }
  }, [qc])
}
