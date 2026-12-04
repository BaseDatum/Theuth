/**
 * 232 §13.4, §16.3, §23.2 & §25: Environments RPC client.
 * Prefers the enclosing connection's `api` (which inside `MachineScope` is the `forEngine(...)`
 * forwarding proxy for the picked machine), falling back to raw `client` for tests.
 */
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useMemo } from 'react'
import { useDraftTarget, useDrafts } from '@/lib/drafts'
import { forEngine, isEngineCallError, namedParams } from '@/lib/engine-call'
import { lastProject, MAIN_ID } from '@/lib/lens'
import { usePanes } from '@/lib/panes'
import { queryKeys, useApi } from '@/lib/rpc'
import { createWorkspacesApi, type NewItemDefaults } from '@/lib/workspaces-api'
import type { Api } from '@/rpc/bindings/client'
import { RpcError, type RpcClient } from '@/rpc/client'
import { supports, UnsupportedCapability, type Requirements } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type {
  AccessRequest,
  AccessRequestDecision,
  ActiveEnvSummary,
  AddEnvAllowPatternResult,
  CheckEnvironmentLoginsResult,
  CheckReport,
  DeleteEnvironmentResult,
  EnvAllowPattern,
  Environment,
  EnvironmentSummary,
  ExplainResult,
  ExplainTarget,
  LoginOutcome,
  MachineInventory,
  ProjectEnvMode,
  ProjectEnvironmentsResult,
  RevokeEnvAllowPatternResult,
  SessionEnvironmentsState,
  TestEnvironmentOptions,
  ToggleOffWhen,
} from './types'

export const ENVIRONMENT_METHODS = [
  'list_environments',
  'get_environment',
  'put_environment',
  'approve_environment',
  'delete_environment',
  'archive_environment',
  'unarchive_environment',
  'test_environment',
  'explain_environment',
  'run_environment_login',
  'check_environment_logins',
  'get_machine_inventory',
  'put_machine_inventory',
  'get_project_environments',
  'set_project_environments',
  'add_env_allow_pattern',
  'list_env_allow_patterns',
  'revoke_env_allow_pattern',
  'list_access_requests',
  'resolve_access_request',
  'extend_session_environment',
] as const

export const SESSION_ENVIRONMENT_METHODS = [
  'get_session_environments',
  'set_session_environments',
] as const

import { environmentsRequirements } from './requirements'
export { environmentsRequirements }

export const sessionEnvironmentsRequirements: Requirements = {
  methods: ['get_session_environments', 'set_session_environments'],
  topics: [],
}

export const projectEnvironmentsRequirements: Requirements = {
  methods: ['get_project_environments', 'set_project_environments'],
  topics: [],
}

export const allowPatternsRequirements: Requirements = {
  methods: ['add_env_allow_pattern', 'list_env_allow_patterns', 'revoke_env_allow_pattern'],
  topics: [],
}

export const machineInventoryRequirements: Requirements = {
  methods: ['get_machine_inventory'],
  topics: [],
}

export const accessRequestsRequirements: Requirements = {
  methods: ['list_access_requests', 'resolve_access_request'],
  topics: [],
}

export interface EnvironmentsApi {
  list_environments(): Promise<EnvironmentSummary[]>
  get_environment(name: string): Promise<Environment>
  put_environment(env: Environment): Promise<Environment>
  approve_environment(name: string): Promise<Environment>
  delete_environment(name: string): Promise<DeleteEnvironmentResult>
  archive_environment(name: string): Promise<Environment>
  unarchive_environment(name: string): Promise<Environment>
  test_environment(name: string, opts?: TestEnvironmentOptions): Promise<CheckReport>
  explain_environment(name: string, target: ExplainTarget): Promise<ExplainResult>
  run_environment_login(name: string, login: string, session?: string | null): Promise<LoginOutcome>
  check_environment_logins(name: string): Promise<CheckEnvironmentLoginsResult>
  get_machine_inventory(): Promise<MachineInventory>
  put_machine_inventory(inventory: MachineInventory): Promise<MachineInventory>
  get_project_environments(project: string): Promise<ProjectEnvironmentsResult>
  set_project_environments(
    project: string,
    env: string,
    on: boolean,
    mode?: ProjectEnvMode,
  ): Promise<ProjectEnvironmentsResult>
  add_env_allow_pattern(
    session: string,
    env: string,
    prefix: string,
    ttl_secs: number,
  ): Promise<AddEnvAllowPatternResult>
  list_env_allow_patterns(session: string): Promise<EnvAllowPattern[]>
  revoke_env_allow_pattern(session: string, id: string): Promise<RevokeEnvAllowPatternResult>
  get_session_environments(session: string): Promise<SessionEnvironmentsState>
  set_session_environments(
    session: string,
    name: string,
    on: boolean,
    when?: ToggleOffWhen,
  ): Promise<SessionEnvironmentsState>
  list_access_requests(
    session?: string | null,
    status?: 'pending' | 'all',
  ): Promise<AccessRequest[]>
  resolve_access_request(
    id: string,
    decision: AccessRequestDecision,
    note?: string | null,
  ): Promise<AccessRequest>
  extend_session_environment(
    session: string,
    env: string,
    minutes?: number | null,
  ): Promise<ActiveEnvSummary[]>
}

export function environmentsApi(client: Pick<RpcClient, 'call'>): EnvironmentsApi {
  return {
    list_environments: () => client.call<EnvironmentSummary[]>('list_environments', []),
    get_environment: (name: string) => client.call<Environment>('get_environment', [name]),
    put_environment: (env: Environment) => client.call<Environment>('put_environment', [env]),
    approve_environment: (name: string) => client.call<Environment>('approve_environment', [name]),
    delete_environment: (name: string) => client.call<DeleteEnvironmentResult>('delete_environment', [name]),
    archive_environment: (name: string) => client.call<Environment>('archive_environment', [name]),
    unarchive_environment: (name: string) => client.call<Environment>('unarchive_environment', [name]),
    test_environment: (name: string, opts?: TestEnvironmentOptions) =>
      client.call<CheckReport>('test_environment', [
        name,
        opts?.commands ?? null,
        opts?.deny_paths ?? null,
        opts?.deny_hosts ?? null,
      ]),
    explain_environment: (name: string, target: ExplainTarget) =>
      client.call<ExplainResult>('explain_environment', [name, target]),
    run_environment_login: (name: string, login: string, session?: string | null) =>
      client.call<LoginOutcome>('run_environment_login', [name, login, session ?? null]),
    check_environment_logins: (name: string) =>
      client.call<CheckEnvironmentLoginsResult>('check_environment_logins', [name]),
    get_machine_inventory: () => client.call<MachineInventory>('get_machine_inventory', []),
    put_machine_inventory: (inventory: MachineInventory) =>
      client.call<MachineInventory>('put_machine_inventory', [inventory]),
    get_project_environments: (project: string) =>
      client.call<ProjectEnvironmentsResult>('get_project_environments', [project]),
    set_project_environments: (project: string, env: string, on: boolean, mode?: ProjectEnvMode) =>
      client.call<ProjectEnvironmentsResult>('set_project_environments', [project, env, on, mode ?? null]),
    add_env_allow_pattern: (session: string, env: string, prefix: string, ttl_secs: number) =>
      client.call<AddEnvAllowPatternResult>('add_env_allow_pattern', [session, env, prefix, ttl_secs]),
    list_env_allow_patterns: (session: string) =>
      client.call<EnvAllowPattern[]>('list_env_allow_patterns', [session]),
    revoke_env_allow_pattern: (session: string, id: string) =>
      client.call<RevokeEnvAllowPatternResult>('revoke_env_allow_pattern', [session, id]),
    get_session_environments: (session: string) =>
      client.call<SessionEnvironmentsState>('get_session_environments', [session]),
    set_session_environments: (session: string, name: string, on: boolean, when?: ToggleOffWhen) =>
      client.call<SessionEnvironmentsState>(
        'set_session_environments',
        when === undefined ? [session, name, on] : [session, name, on, when],
      ),
    list_access_requests: (session?: string | null, status?: 'pending' | 'all') =>
      client.call<AccessRequest[]>('list_access_requests', [session ?? null, status ?? null]),
    resolve_access_request: (id: string, decision: AccessRequestDecision, note?: string | null) =>
      client.call<AccessRequest>('resolve_access_request', [id, decision, note ?? null]),
    extend_session_environment: (session: string, env: string, minutes?: number | null) =>
      client.call<ActiveEnvSummary[]>('extend_session_environment', [session, env, minutes ?? null]),
  }
}

export function environmentsApiFromRpcApi(rpcApi: Api): EnvironmentsApi {
  const invoke = <T>(method: keyof Api, args: unknown[]) =>
    (rpcApi[method] as (...a: unknown[]) => Promise<T>)(...args)
  return {
    list_environments: () => invoke<EnvironmentSummary[]>('list_environments', []),
    get_environment: (name: string) => invoke<Environment>('get_environment', [name]),
    put_environment: (env: Environment) => invoke<Environment>('put_environment', [env]),
    approve_environment: (name: string) => invoke<Environment>('approve_environment', [name]),
    delete_environment: (name: string) => invoke<DeleteEnvironmentResult>('delete_environment', [name]),
    archive_environment: (name: string) => invoke<Environment>('archive_environment', [name]),
    unarchive_environment: (name: string) => invoke<Environment>('unarchive_environment', [name]),
    test_environment: (name: string, opts?: TestEnvironmentOptions) =>
      invoke<CheckReport>('test_environment', [
        name,
        opts?.commands ?? null,
        opts?.deny_paths ?? null,
        opts?.deny_hosts ?? null,
      ]),
    explain_environment: (name: string, target: ExplainTarget) =>
      invoke<ExplainResult>('explain_environment', [name, target]),
    run_environment_login: (name: string, login: string, session?: string | null) =>
      invoke<LoginOutcome>('run_environment_login', [name, login, session ?? null]),
    check_environment_logins: (name: string) =>
      invoke<CheckEnvironmentLoginsResult>('check_environment_logins', [name]),
    get_machine_inventory: () => invoke<MachineInventory>('get_machine_inventory', []),
    put_machine_inventory: (inventory: MachineInventory) =>
      invoke<MachineInventory>('put_machine_inventory', [inventory]),
    get_project_environments: (project: string) =>
      invoke<ProjectEnvironmentsResult>('get_project_environments', [project]),
    set_project_environments: (project: string, env: string, on: boolean, mode?: ProjectEnvMode) =>
      invoke<ProjectEnvironmentsResult>('set_project_environments', [project, env, on, mode ?? null]),
    add_env_allow_pattern: (session: string, env: string, prefix: string, ttl_secs: number) =>
      invoke<AddEnvAllowPatternResult>('add_env_allow_pattern', [session, env, prefix, ttl_secs]),
    list_env_allow_patterns: (session: string) =>
      invoke<EnvAllowPattern[]>('list_env_allow_patterns', [session]),
    revoke_env_allow_pattern: (session: string, id: string) =>
      invoke<RevokeEnvAllowPatternResult>('revoke_env_allow_pattern', [session, id]),
    get_session_environments: (session: string) =>
      invoke<SessionEnvironmentsState>('get_session_environments', [session]),
    set_session_environments: (session: string, name: string, on: boolean, when?: ToggleOffWhen) =>
      invoke<SessionEnvironmentsState>(
        'set_session_environments',
        when === undefined ? [session, name, on] : [session, name, on, when],
      ),
    list_access_requests: (session?: string | null, status?: 'pending' | 'all') =>
      invoke<AccessRequest[]>('list_access_requests', [session ?? null, status ?? null]),
    resolve_access_request: (id: string, decision: AccessRequestDecision, note?: string | null) =>
      invoke<AccessRequest>('resolve_access_request', [id, decision, note ?? null]),
    extend_session_environment: (session: string, env: string, minutes?: number | null) =>
      invoke<ActiveEnvSummary[]>('extend_session_environment', [session, env, minutes ?? null]),
  }
}

/** Raw `RpcClient` adapter forwarding every call to `engine` via `engine_call` (227 + 232 §25). */
function environmentsApiForEngineClient(client: Pick<RpcClient, 'call'>, engine: string): EnvironmentsApi {
  return environmentsApi({
    call: <T>(method: string, params: unknown[] = []) =>
      client.call<T>('engine_call', [engine, method, namedParams(method, params)]),
  })
}

export function useOptionalEnvironmentsApi(engine?: string | null): EnvironmentsApi | null {
  const rpcApi = useConnection((s) => s.api)
  const client = useConnection((s) => s.client)
  return useMemo(() => {
    if (rpcApi && typeof (rpcApi as unknown as Record<string, unknown>).list_environments === 'function') {
      const targetApi = engine ? forEngine(rpcApi, engine, '') : rpcApi
      return environmentsApiFromRpcApi(targetApi)
    }
    if (!client) return null
    return engine ? environmentsApiForEngineClient(client, engine) : environmentsApi(client)
  }, [rpcApi, client, engine])
}

export function useEnvironmentsApi(engine?: string | null): EnvironmentsApi {
  const api = useOptionalEnvironmentsApi(engine)
  if (!api) throw new Error('useEnvironmentsApi before the connection opened')
  return api
}

/**
 * 232 §25: resolve the remote owner engine id for a session (or draft `targetEngine`), or `null`
 * when the session runs on the connected engine (`row.here` or no remote target).
 * Mirrors `useModels` in `components/chat/ModelMenu.tsx`.
 */
export function useSessionOwnerEngine(
  session: string | null | undefined,
  targetEngine?: string | null,
): string | null {
  let hookApi: Api | null = null
  try {
    hookApi = typeof useApi === 'function' ? useApi() : null
  } catch {
    hookApi = null
  }
  const connApi = useConnection((s) => s.api)
  const rpcApi = connApi ?? hookApi
  const client = useConnection((s) => s.client)
  const hasApiList =
    !!rpcApi && typeof (rpcApi as unknown as Record<string, unknown>).list_sessions === 'function'
  const canListSessions = useConnection(
    (s) =>
      !!session &&
      (s.discovery.phase === 'legacy' || supports(s.discovery, { methods: ['list_sessions'], topics: [] })) &&
      (hasApiList || s.client !== null),
  )
  const { data: rows } = useQuery({
    queryKey: queryKeys.sessions,
    queryFn: () => {
      if (hasApiList) {
        return rpcApi!.list_sessions()
      }
      return client!.call<Array<{ id: string; here?: boolean; owner?: string }>>('list_sessions', [])
    },
    enabled: canListSessions,
  })
  const draft = useDraftTarget((s) => (session ? null : s.engine))
  if (session) {
    const row = Array.isArray(rows) ? rows.find((r) => r.id === session) : undefined
    return row && row.here === false && row.owner ? row.owner : null
  }
  const picked = targetEngine !== undefined ? targetEngine : draft
  return picked || null
}

export function useEnvironmentsSupport(): boolean {
  return useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, environmentsRequirements))
}

export function useSessionEnvironmentsSupport(): boolean {
  return useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, sessionEnvironmentsRequirements))
}

export function useProjectEnvironmentsSupport(): boolean {
  return useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, projectEnvironmentsRequirements))
}

export function useAllowPatternsSupport(): boolean {
  return useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, allowPatternsRequirements))
}

export function useMachineInventorySupport(): boolean {
  return useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, machineInventoryRequirements))
}

export function useAccessRequestsSupport(): boolean {
  return useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, accessRequestsRequirements))
}

export function useNewItemDefaultsSupport(): boolean {
  return useConnection(
    (s) => s.discovery.phase === 'legacy' || supports(s.discovery, { methods: ['new_item_defaults'], topics: [] }),
  )
}

export const isEnvUnsupported = (e: unknown): boolean =>
  e instanceof UnsupportedCapability || (e instanceof RpcError && e.code === -32601)

/** Tooltip / notice for environment actions gated on a direct human press (`NEEDS_PRESS` / `-32054`). */
export function remotePressTooltip(machineName?: string | null): string {
  return machineName
    ? `Requires a direct connection to ${machineName} — open Settings or this chat on that machine.`
    : 'Requires a direct connection to that machine — open Settings or this chat directly on it.'
}

/** Human-readable error text for environment RPCs, handling remote `-32054 NEEDS_PRESS` errors clearly. */
export function formatEnvError(e: unknown, machineName?: string | null): string {
  if (isEngineCallError(e, 'needsPress')) return remotePressTooltip(machineName)
  return e instanceof Error ? e.message : String(e)
}

/** Resolve a display label for a remote engine id from the cached mesh roster (never throws when disconnected). */
export function useRemoteMachineLabel(engine: string | null): string | null {
  const qc = useQueryClient()
  if (!engine) return null
  const mesh = qc.getQueryData<{ peers?: readonly { id: string; name?: string }[] }>(['mesh'])
  const peer = mesh?.peers?.find((p) => p.id === engine)
  return peer?.name?.trim() || engine
}

export const machineInventoryQueryKey = ['environments', 'machine-inventory'] as const
export const projectEnvironmentsQueryKey = (project: string) => ['environments', 'project', project] as const
export const envAllowPatternsQueryKey = (session: string) => ['environments', 'allow-patterns', session] as const
export const accessRequestsQueryKey = ['environments', 'access-requests'] as const
export const newItemDefaultsQueryKey = (
  workspace: string | null,
  project: string | null,
  lastProj: string | null,
  engine: string | null,
) => ['environments', 'new-item-defaults', workspace ?? MAIN_ID, project ?? '', lastProj ?? '', engine ?? ''] as const

const EMPTY_NAMES: readonly string[] = []
const EMPTY_NEW_ITEM_DEFAULTS: NewItemDefaults = { project: null, environments: [], available: [] }

export function useNewItemDefaults(
  workspace: string | null,
  project: string | null,
  lastProj: string | null,
  enabled = true,
  engine?: string | null,
) {
  const rpcApi = useConnection((s) => s.api)
  const client = useConnection((s) => s.client)
  const supported = useNewItemDefaultsSupport()
  const hasScope = workspace !== null || Boolean(project?.trim())
  const hasTransport =
    (rpcApi !== null && typeof (rpcApi as unknown as Record<string, unknown>).new_item_defaults === 'function') ||
    client !== null
  return useQuery({
    enabled: enabled && supported && hasScope && hasTransport,
    queryKey: newItemDefaultsQueryKey(workspace, project, lastProj, engine ?? null),
    queryFn: async (): Promise<NewItemDefaults> => {
      let raw: NewItemDefaults | null | undefined
      if (rpcApi && typeof (rpcApi as unknown as Record<string, unknown>).new_item_defaults === 'function') {
        const target = engine ? forEngine(rpcApi, engine, '') : rpcApi
        raw = await target.new_item_defaults(workspace, project, lastProj)
      } else if (client) {
        raw = engine
          ? await client.call<NewItemDefaults>('engine_call', [
              engine,
              'new_item_defaults',
              namedParams('new_item_defaults', [workspace, project, lastProj]),
            ])
          : await createWorkspacesApi(client).new_item_defaults(workspace, project, lastProj)
      }
      if (!raw || typeof raw !== 'object') return EMPTY_NEW_ITEM_DEFAULTS
      return {
        project: raw.project ?? null,
        environments: Array.isArray(raw.environments) ? raw.environments : [],
        available: Array.isArray(raw.available) ? raw.available : [],
        ...(Array.isArray(raw.skipped_environments) ? { skipped_environments: raw.skipped_environments } : {}),
      }
    },
    retry: false,
  })
}

/**
 * Draft (pre-first-message) environment selection state for a new chat:
 * - Preloads Space/project defaults from `new_item_defaults` so defaults show as ON and can be untoggled.
 * - Persists explicit overrides in `useDrafts.settings.create.environments` (per-Space isolated, spent on first send).
 * - Clears the override back to `undefined` when toggled back to match defaults so untouched drafts keep
 *   today's `new_session()` / default-inheritance behaviour.
 */
export function useDraftEnvironments(
  session: string | null | undefined,
  draftProject?: string | null,
  targetEngine?: string | null,
  enabled = true,
) {
  const isDraft = !session
  const ownerEngine = useSessionOwnerEngine(session, targetEngine)
  const activeWorkspaceId = usePanes((s) => s.activeWorkspaceId)
  const workspace = activeWorkspaceId && activeWorkspaceId !== MAIN_ID ? activeWorkspaceId : null
  const storeCreate = useDrafts((s) => s.settings.create)
  const explicitEnvs = storeCreate?.environments
  const effectiveProject =
    draftProject !== undefined
      ? (draftProject?.trim() || null)
      : (storeCreate?.project?.trim() || null)
  const hasExplicitProject =
    draftProject !== undefined || (storeCreate !== undefined && 'project' in storeCreate)
  const lastProj = workspace && !hasExplicitProject ? lastProject(activeWorkspaceId) : null

  const defaults = useNewItemDefaults(
    workspace,
    effectiveProject,
    lastProj,
    enabled && isDraft,
    ownerEngine,
  )

  const defaultOnNames = defaults.data?.environments ?? EMPTY_NAMES
  const availableNames = defaults.data?.available ?? EMPTY_NAMES
  const activeNames = explicitEnvs !== undefined ? (explicitEnvs ?? EMPTY_NAMES) : defaultOnNames

  const toggleDraftEnv = (name: string, nextOn: boolean) => {
    const base = explicitEnvs !== undefined ? (explicitEnvs ?? []) : [...defaultOnNames]
    const next = nextOn
      ? (base.includes(name) ? base : [...base, name])
      : base.filter((n) => n !== name)
    const sameAsDefault =
      next.length === defaultOnNames.length &&
      next.every((n) => defaultOnNames.includes(n))
    useDrafts.getState().setEnvironments(sameAsDefault ? undefined : next)
  }

  return {
    activeNames,
    availableNames,
    defaultOnNames,
    isExplicit: explicitEnvs !== undefined,
    toggleDraftEnv,
  }
}

export function useEnvironmentsList(enabled = true, engine?: string | null) {
  const api = useOptionalEnvironmentsApi(engine)
  const supported = useEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null,
    queryKey: engine ? ([...queryKeys.environments, engine] as const) : queryKeys.environments,
    queryFn: () => api!.list_environments(),
    retry: false,
  })
}

export function useEnvironment(name: string, enabled = true, engine?: string | null) {
  const api = useOptionalEnvironmentsApi(engine)
  const supported = useEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null && name.length > 0 && name !== 'machine',
    queryKey: engine ? ([...queryKeys.environment(name), engine] as const) : queryKeys.environment(name),
    queryFn: () => api!.get_environment(name),
    retry: false,
  })
}

export function useMachineInventory(enabled = true, engine?: string | null) {
  const api = useOptionalEnvironmentsApi(engine)
  const supported = useMachineInventorySupport()
  return useQuery({
    enabled: enabled && supported && api !== null,
    queryKey: engine ? ([...machineInventoryQueryKey, engine] as const) : machineInventoryQueryKey,
    queryFn: () => api!.get_machine_inventory(),
    retry: false,
  })
}

export function useProjectEnvironments(project: string, enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useProjectEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null && project.length > 0,
    queryKey: projectEnvironmentsQueryKey(project),
    queryFn: () => api!.get_project_environments(project),
    retry: false,
  })
}

export function useEnvAllowPatterns(session: string | null | undefined, enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useAllowPatternsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null && !!session,
    queryKey: envAllowPatternsQueryKey(session ?? ''),
    queryFn: () => api!.list_env_allow_patterns(session!),
    retry: false,
  })
}

export function useSessionEnvironments(session: string | null | undefined, enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useSessionEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null && !!session,
    queryKey: queryKeys.sessionEnvironments(session ?? ''),
    queryFn: () => api!.get_session_environments(session!),
    retry: false,
  })
}

export function useEnvironmentLogins(name: string, enabled = true, engine?: string | null) {
  const api = useOptionalEnvironmentsApi(engine)
  const supported = useEnvironmentsSupport()
  // `check_environment_logins` is press-gated on the engine (`needs_press`) and always fails over `engine_call`.
  return useQuery({
    enabled: enabled && supported && api !== null && !engine && name.length > 0 && name !== 'machine',
    queryKey: engine
      ? (['environments', name, 'logins', engine] as const)
      : (['environments', name, 'logins'] as const),
    queryFn: () => api!.check_environment_logins(name),
    retry: false,
  })
}

export function useAccessRequests(
  opts: { session?: string | null; status?: 'pending' | 'all'; enabled?: boolean; engine?: string | null } = {},
) {
  const engine = opts.engine ?? null
  const api = useOptionalEnvironmentsApi(engine)
  const supported = useAccessRequestsSupport()
  const enabled = opts.enabled ?? true
  const session = opts.session ?? null
  const status = opts.status ?? 'all'
  return useQuery({
    enabled: enabled && supported && api !== null,
    queryKey: engine
      ? ([...accessRequestsQueryKey, session, status, engine] as const)
      : ([...accessRequestsQueryKey, session, status] as const),
    queryFn: () => api!.list_access_requests(session, status),
    retry: false,
  })
}

export function useInvalidateEnvironments() {
  const qc = useQueryClient()
  return (name?: string, session?: string, project?: string) => {
    void qc.invalidateQueries({ queryKey: queryKeys.environments })
    void qc.invalidateQueries({ queryKey: accessRequestsQueryKey })
    void qc.invalidateQueries({ queryKey: ['environments', 'new-item-defaults'] })
    if (name === 'machine') {
      void qc.invalidateQueries({ queryKey: machineInventoryQueryKey })
    } else if (name) {
      void qc.invalidateQueries({ queryKey: queryKeys.environment(name) })
      void qc.invalidateQueries({ queryKey: ['environments', name, 'logins'] })
    }
    if (session) {
      void qc.invalidateQueries({ queryKey: queryKeys.sessionEnvironments(session) })
      void qc.invalidateQueries({ queryKey: envAllowPatternsQueryKey(session) })
    }
    if (project) {
      void qc.invalidateQueries({ queryKey: projectEnvironmentsQueryKey(project) })
    }
  }
}
