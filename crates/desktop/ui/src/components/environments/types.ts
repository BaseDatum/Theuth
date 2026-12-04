/**
 * 232 §13.2, §13.4, §19.1, §20, §21, §22, §23.1 & §23.2: TypeScript contract for Environments.
 * Hand-written to match `crates/environments/src/model.rs` and the RPC shapes
 * until `just ts-desktop` regenerates the OpenRPC bindings.
 */

export type EnvColor = 'neutral' | 'blue' | 'green' | 'orange' | 'red' | 'purple'

export type EnvStatus = 'draft' | 'approved' | 'archived'

export type PolicyRules = 'normal' | 'ask_writes' | 'ask_all' | 'read_only'

export type Fence = 'open' | 'standard' | 'strict'

export type GuardMode = 'off' | 'sandboxed' | 'vm'

export type PathAccess = 'read' | 'readwrite'

export interface LoginGrant {
  glob: string
  access: PathAccess
}

export type Primitive =
  | { kind: 'var'; key: string; value: string }
  | { kind: 'secret'; key: string; ref: string }
  | { kind: 'file'; filename: string; content: string; env?: string | null; mode?: number | null }
  | { kind: 'path'; glob: string; access: PathAccess }
  | { kind: 'host'; rule: string }
  | { kind: 'mcp'; server: string; env?: Record<string, string> }
  | {
      kind: 'login'
      name: string
      command: string
      check?: string | null
      device_code?: boolean
      interactive?: boolean
      grants?: LoginGrant[]
    }
  | { kind: 'socket'; path: string }
  | { kind: 'keychain' }

export interface EnvPolicy {
  rules: PolicyRules
  fence?: Fence
  guard: GuardMode
  auto_off: string | null
  inherit_to_subagents: boolean
  presets?: string[]
  allow_listen?: number[]
  upstream_proxy?: string | null
  allow_host_automation?: boolean
  discoverable?: boolean
}

export type CheckKind = 'command' | 'deny_path' | 'deny_host'

export interface CheckItem {
  kind: CheckKind
  target: string
  ok: boolean
  detail: string
}

export interface CheckReport {
  ran_at: string
  passed: boolean
  items: CheckItem[]
}

export interface Environment {
  name: string
  title: string
  parent?: string
  color: EnvColor
  status: EnvStatus
  created_by: string
  primitives: Primitive[]
  policy: EnvPolicy
  checks: CheckReport | null
  revision?: number
  approved_revision?: number | null
  /** Effective derived guard mode on this machine (`off` | `sandboxed`). */
  guard?: GuardMode
  /** Credential/data locations hidden from chats using this environment (`~/…`, `"theuth data"`). */
  hidden_paths?: string[]
}

export type ExplainTarget =
  | { kind: 'host'; target: string }
  | { kind: 'path'; target: string; write?: boolean }

export type AccessDecision = 'allow' | 'deny'

export interface ExplainResult {
  decision: AccessDecision
  rule: string | null
  reason: string
}

export interface ActiveEnvSummary {
  name: string
  title: string
  parent?: string
  color: EnvColor
  rules: PolicyRules
  fence?: Fence
  guard: GuardMode
  expires_at_ms: number | null
  needs_login?: boolean
  login_expires_at_ms?: number | null
  archived?: boolean
  paused?: boolean
}

export interface PrimitiveCounts {
  var: number
  secret: number
  file: number
  path: number
  host: number
  mcp: number
  login?: number
  socket?: number
  keychain?: number
}

export interface EnvironmentSummary {
  name: string
  title: string
  parent?: string
  color: EnvColor
  status: EnvStatus
  rules: PolicyRules
  fence?: Fence
  guard: GuardMode
  hidden_paths?: string[]
  auto_off: string | null
  primitive_counts: PrimitiveCounts
  checks_passed: boolean | null
  active_sessions: string[]
  needs_login?: boolean
  archived?: boolean
  paused?: boolean
}

export type ToggleOffWhen = 'now' | 'after_jobs'

export interface SessionEnvironmentsState {
  active: ActiveEnvSummary[]
  inherited: string[]
  pending_off?: string[]
  running_jobs?: Record<string, number>
  available?: string[]
}

/** 232 §23.1: Machine inventory item (metadata only, never secret values). */
export type InventoryItemKind =
  | 'aws_profile'
  | 'kube_context'
  | 'ssh_key'
  | 'gcloud_config'
  | 'azure'
  | 'docker_auth'
  | 'git_host'
  | 'env_secret'
  | 'mcp_server'
  | 'other'
  | (string & {})

export interface InventoryItem {
  kind: InventoryItemKind
  name: string
  detail: string
  paths: string[]
}

/** 232 §23.1: Per-engine discovered credential & tool inventory (`environments/machine.<engine>.inventory.yaml`). */
export interface MachineInventory {
  engine: string
  scanned_at_ms: number
  items: InventoryItem[]
}

/** 232 §22 & §23.2: Default environment mode on a project or workspace. */
export type ProjectEnvMode = 'on' | 'available'

export interface ProjectEnvironmentEntry {
  env: string
  mode: ProjectEnvMode
}

export interface ProjectEnvironmentsResult {
  environments: ProjectEnvironmentEntry[]
}

/** 232 §17.4 L6 & §23.2: Per-session, per-env temporary command allow-pattern. */
export interface EnvAllowPattern {
  id: string
  env: string
  prefix: string
  expires_at_ms: number
}

export interface AddEnvAllowPatternResult {
  id: string
  expires_at_ms: number
}

export interface RevokeEnvAllowPatternResult {
  revoked: boolean
}

export interface DeleteEnvironmentResult {
  deleted: boolean
  detached_sessions: string[]
}

export interface TestEnvironmentOptions {
  commands?: string[]
  deny_paths?: string[]
  deny_hosts?: string[]
}

export type LoginStatus = 'ok' | 'expired' | 'unknown' | 'running'

export interface DeviceCodeInfo {
  url: string
  code: string
}

export interface LoginState {
  name: string
  state: LoginStatus
  checked_at_ms: number | null
  detail: string
  expires_at_ms?: number | null
}

export interface CheckEnvironmentLoginsResult {
  logins: LoginState[]
}

export interface LoginOutcome {
  state: LoginStatus
  output_tail: string
  device: DeviceCodeInfo | null
  expires_at_ms?: number | null
  terminal_id?: string | null
}

/** Tool output of `env_draft` (§13.5). */
export interface EnvDraftReceipt {
  names: string[]
  drafts: EnvironmentSummary[]
  summary?: string
}

/** Tool arguments of `env_request` (§13.5) or `env.activate` (§9). */
export interface EnvRequestParsedArgs {
  names: string[]
  reason: string
}

/** Tool output of `env_request` (§13.5). */
export interface EnvRequestReceipt {
  names: string[]
  reason: string
  activated: string[]
  denied: string[]
}

/** Tool output of `env_login` (§16.3). */
export interface EnvLoginReceipt {
  requested: boolean
  card_id: string
  env: string
  login: string
  reason?: string
}

/** 232 §24.1: One metadata-only discovery hit from `env_search_access`. */
export interface AccessSearchResult {
  kind: string
  name: string
  detail: string
  source: string
  where: string[]
  in_session: boolean
}

/** 232 §24.3: One item requested inside an `AccessRequest`. */
export interface AccessRequestItem {
  kind: string
  name: string
  detail: string
}

/** 232 §24.2 / §24.3: Scope of an access request. */
export type AccessRequestScope = 'env' | 'session'

/** 232 §24.3: Lifecycle status of an access request. */
export type AccessRequestStatus = 'pending' | 'added' | 'session' | 'denied'

/** 232 §24.3: Human decision passed to `resolve_access_request`. */
export type AccessRequestDecision = 'add' | 'session' | 'deny'

/** 232 §24.3: Replicated access request record. */
export interface AccessRequest {
  id: string
  session: string
  env: string
  items: AccessRequestItem[]
  adds: Primitive[]
  widens: string[]
  reason: string
  scope: AccessRequestScope
  status: AccessRequestStatus
  created_ms: number
  resolved_ms?: number | null
  note?: string | null
}

/** 232 §24.2: Tool output of `env_request_access`. */
export interface EnvRequestAccessReceipt {
  request_id: string
  status: AccessRequestStatus
  env: string
  items: AccessRequestItem[]
  adds: Primitive[]
  widens: string[]
  reason: string
  scope: AccessRequestScope
  note?: string | null
  deduped?: boolean
}

/** Events on topic `environments.changed` (§9, §16.2). */
export type EnvironmentsEvent =
  | {
      type: 'EnvironmentsChanged'
      name: string
      kind: 'put' | 'approved' | 'deleted' | 'tested' | 'archived' | 'unarchived'
    }
  | { type: 'SessionEnvironmentsChanged'; session: string; active: ActiveEnvSummary[] }
  | {
      type: 'LoginState'
      name: string
      logins: LoginState[]
      needs_login: boolean
      login_expires_at_ms?: number | null
    }

/** Extension of `AlwaysAskWhy` for 232 §13.2 & §26.2 (`AlwaysAskWhy::Environment { name, envs }`). */
export type EnvironmentAlwaysAskWhy = { kind: 'environment'; name: string; envs?: string[] }
