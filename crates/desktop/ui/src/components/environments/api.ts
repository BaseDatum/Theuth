/**
 * 232 §13.4, §16.3 & §23.2: Environments RPC client over the connected engine's raw `RpcClient`,
 * matching the `components/vault/api.ts` pattern until OpenRPC TS bindings are regenerated.
 */
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useMemo } from 'react'
import { queryKeys } from '@/lib/rpc'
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

export const environmentsRequirements: Requirements = {
  methods: ['list_environments'],
  topics: [],
}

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

export function useOptionalEnvironmentsApi(): EnvironmentsApi | null {
  const client = useConnection((s) => s.client)
  return useMemo(() => (client ? environmentsApi(client) : null), [client])
}

export function useEnvironmentsApi(): EnvironmentsApi {
  const api = useOptionalEnvironmentsApi()
  if (!api) throw new Error('useEnvironmentsApi before the connection opened')
  return api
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

export const isEnvUnsupported = (e: unknown): boolean =>
  e instanceof UnsupportedCapability || (e instanceof RpcError && e.code === -32601)

export const machineInventoryQueryKey = ['environments', 'machine-inventory'] as const
export const projectEnvironmentsQueryKey = (project: string) => ['environments', 'project', project] as const
export const envAllowPatternsQueryKey = (session: string) => ['environments', 'allow-patterns', session] as const
export const accessRequestsQueryKey = ['environments', 'access-requests'] as const

export function useEnvironmentsList(enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null,
    queryKey: queryKeys.environments,
    queryFn: () => api!.list_environments(),
    retry: false,
  })
}

export function useEnvironment(name: string, enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null && name.length > 0 && name !== 'machine',
    queryKey: queryKeys.environment(name),
    queryFn: () => api!.get_environment(name),
    retry: false,
  })
}

export function useMachineInventory(enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useMachineInventorySupport()
  return useQuery({
    enabled: enabled && supported && api !== null,
    queryKey: machineInventoryQueryKey,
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

export function useEnvironmentLogins(name: string, enabled = true) {
  const api = useOptionalEnvironmentsApi()
  const supported = useEnvironmentsSupport()
  return useQuery({
    enabled: enabled && supported && api !== null && name.length > 0 && name !== 'machine',
    queryKey: ['environments', name, 'logins'] as const,
    queryFn: () => api!.check_environment_logins(name),
    retry: false,
  })
}

export function useAccessRequests(
  opts: { session?: string | null; status?: 'pending' | 'all'; enabled?: boolean } = {},
) {
  const api = useOptionalEnvironmentsApi()
  const supported = useAccessRequestsSupport()
  const enabled = opts.enabled ?? true
  const session = opts.session ?? null
  const status = opts.status ?? 'all'
  return useQuery({
    enabled: enabled && supported && api !== null,
    queryKey: [...accessRequestsQueryKey, session, status] as const,
    queryFn: () => api!.list_access_requests(session, status),
    retry: false,
  })
}

export function useInvalidateEnvironments() {
  const qc = useQueryClient()
  return (name?: string, session?: string, project?: string) => {
    void qc.invalidateQueries({ queryKey: queryKeys.environments })
    void qc.invalidateQueries({ queryKey: accessRequestsQueryKey })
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
