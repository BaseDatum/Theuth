import type {
  AccessRequestItem,
  AccessRequestScope,
  AccessRequestStatus,
  ActiveEnvSummary,
  CheckItem,
  EnvColor,
  EnvDraftReceipt,
  EnvLoginReceipt,
  EnvRequestAccessReceipt,
  EnvRequestParsedArgs,
  EnvRequestReceipt,
  Environment,
  EnvironmentSummary,
  ExplainResult,
  Fence,
  GuardMode,
  InventoryItem,
  PolicyRules,
  Primitive,
  PrimitiveCounts,
} from './types'

export type PrimitiveKind = Primitive['kind']

export const PRIMITIVE_KIND_ORDER: readonly PrimitiveKind[] = [
  'var',
  'secret',
  'file',
  'path',
  'host',
  'mcp',
  'login',
  'socket',
  'keychain',
] as const

export const PRIMITIVE_KIND_META: Record<PrimitiveKind, { label: string; singular: string; plural: string }> = {
  var: { label: 'Variables', singular: 'var', plural: 'vars' },
  secret: { label: 'Secrets', singular: 'secret', plural: 'secrets' },
  file: { label: 'Files', singular: 'file', plural: 'files' },
  path: { label: 'Paths', singular: 'path', plural: 'paths' },
  host: { label: 'Hosts', singular: 'host', plural: 'hosts' },
  mcp: { label: 'MCP servers', singular: 'MCP', plural: 'MCP' },
  login: { label: 'Sign-ins', singular: 'sign-in', plural: 'sign-ins' },
  socket: { label: 'Sockets', singular: 'socket', plural: 'sockets' },
  keychain: { label: 'Keychain', singular: 'keychain', plural: 'keychain' },
}

export const ENV_COLORS: readonly EnvColor[] = ['neutral', 'blue', 'green', 'orange', 'red', 'purple'] as const

export const ENV_COLOR_DOT: Record<EnvColor, string> = {
  neutral: 'bg-fg-tertiary',
  blue: 'bg-blue-600 dark:bg-blue-400',
  green: 'bg-emerald-600 dark:bg-emerald-400',
  orange: 'bg-orange-600 dark:bg-orange-400',
  red: 'bg-red-600 dark:bg-red-400',
  purple: 'bg-purple-600 dark:bg-purple-400',
}

export const POLICY_RULES_LABEL: Record<PolicyRules, string> = {
  normal: 'normal',
  ask_writes: 'ask writes',
  ask_all: 'ask all',
  read_only: 'read only',
}

export const GUARD_MODE_LABEL: Record<GuardMode, string> = {
  off: 'Not sandboxed',
  sandboxed: 'Sandboxed — a chat with this on is confined to it',
  vm: 'VM — a chat with this on runs inside a sandbox VM',
}

export const GUARD_MODE_SHORT: Record<GuardMode, string> = {
  off: 'Not sandboxed',
  sandboxed: 'Sandboxed',
  vm: 'VM',
}

/** 232 §20.2: Network fence dial order, labels, and one-line explanations. */
export const FENCE_ORDER: readonly Fence[] = ['open', 'standard', 'strict'] as const

export const FENCE_META: Record<
  Fence,
  { label: string; dialLabel: string; shortLabel: string; description: string }
> = {
  open: {
    label: 'normal',
    dialLabel: 'Network: normal',
    shortLabel: 'network: normal',
    description:
      'Normal network access. Unlisted credential locations on this machine stay hidden from the chat.',
  },
  standard: {
    label: 'public only (no LAN)',
    dialLabel: 'Network: public only (no LAN)',
    shortLabel: 'network: public only (no LAN)',
    description:
      'Public internet allowed; private LAN/Tailscale and cloud metadata are blocked unless listed. Unlisted credentials stay hidden.',
  },
  strict: {
    label: 'listed hosts only',
    dialLabel: 'Network: listed hosts only',
    shortLabel: 'network: listed hosts only',
    description:
      'Allow-list only: only listed hosts are reachable, and only listed paths (plus repo & toolchain caches) are accessible.',
  },
}

export function resolveFence(fence: Fence | null | undefined): Fence {
  if (fence === 'standard' || fence === 'strict') return fence
  return 'open'
}

const FENCE_RANK: Record<Fence, number> = { open: 0, standard: 1, strict: 2 }
const RULES_RANK: Record<PolicyRules, number> = { normal: 0, ask_writes: 1, ask_all: 2, read_only: 3 }

export function fenceRank(fence: Fence): number {
  return FENCE_RANK[fence]
}

export function rulesRank(rules: PolicyRules): number {
  return RULES_RANK[rules]
}

/** Allowed fences for a child narrowing `parentFence` (§20.1: fence >= parent). */
export function allowedChildFences(parentFence: Fence): Fence[] {
  const min = fenceRank(parentFence)
  return FENCE_ORDER.filter((f) => fenceRank(f) >= min)
}

export const POLICY_RULES_ORDER: readonly PolicyRules[] = ['normal', 'ask_writes', 'ask_all', 'read_only'] as const

/** Allowed policy rules for a child narrowing `parentRules` (§20.1: rules >= parent). */
export function allowedChildRules(parentRules: PolicyRules): PolicyRules[] {
  const min = rulesRank(parentRules)
  return POLICY_RULES_ORDER.filter((r) => rulesRank(r) >= min)
}

export const MACHINE_ENV_NAME = 'machine'

export function isReservedEnvName(name: string): boolean {
  return name.trim().toLowerCase() === MACHINE_ENV_NAME
}

export function parentDisplayName(parent: string | null | undefined): string {
  if (!parent || parent === MACHINE_ENV_NAME) return 'Machine'
  return parent
}

/** 232 §20.1 & §23.1: Canonical order and human labels for Machine inventory kinds. */
export const INVENTORY_KIND_ORDER: readonly string[] = [
  'aws_profile',
  'kube_context',
  'ssh_key',
  'gcloud_config',
  'azure',
  'docker_auth',
  'git_host',
  'env_secret',
  'mcp_server',
  'other',
] as const

export const INVENTORY_KIND_LABEL: Record<string, string> = {
  aws_profile: 'AWS profiles',
  kube_context: 'Kubernetes contexts',
  ssh_key: 'SSH keys',
  gcloud_config: 'Google Cloud configs',
  azure: 'Azure',
  docker_auth: 'Docker & registries',
  git_host: 'Git hosts',
  env_secret: 'Environment secrets',
  mcp_server: 'MCP servers',
  other: 'Other',
}

export function inventoryKindLabel(kind: string): string {
  return INVENTORY_KIND_LABEL[kind] ?? kind.replace(/_/g, ' ')
}

export interface InventoryGroup {
  kind: string
  label: string
  items: { index: number; item: InventoryItem }[]
}

/** Group Machine inventory items by kind in canonical order, preserving original indices. */
export function groupInventoryItems(items: readonly InventoryItem[]): InventoryGroup[] {
  const buckets = new Map<string, { index: number; item: InventoryItem }[]>()
  items.forEach((item, index) => {
    const k = item.kind || 'other'
    const list = buckets.get(k)
    if (list) list.push({ index, item })
    else buckets.set(k, [{ index, item }])
  })
  const orderedKinds = [
    ...INVENTORY_KIND_ORDER.filter((k) => buckets.has(k)),
    ...[...buckets.keys()].filter((k) => !INVENTORY_KIND_ORDER.includes(k)).sort(),
  ]
  return orderedKinds.map((kind) => ({
    kind,
    label: inventoryKindLabel(kind),
    items: buckets.get(kind) ?? [],
  }))
}

/** Convert kept Machine inventory items into initial child primitives without ever reading secret values. */
export function inventoryItemsToPrimitives(items: readonly InventoryItem[]): Primitive[] {
  const primitives: Primitive[] = []
  const seenPaths = new Set<string>()
  const seenMcps = new Set<string>()
  const seenHosts = new Set<string>()

  for (const item of items) {
    if (item.kind === 'mcp_server') {
      if (item.name && !seenMcps.has(item.name)) {
        seenMcps.add(item.name)
        primitives.push({ kind: 'mcp', server: item.name })
      }
    }
    if (item.paths.length > 0) {
      for (const rawPath of item.paths) {
        const glob = rawPath.trim()
        if (!glob || seenPaths.has(glob)) continue
        seenPaths.add(glob)
        primitives.push({ kind: 'path', glob, access: 'read' })
      }
    } else if (item.kind === 'git_host' && item.name) {
      const host = item.name.trim()
      if (host && !seenHosts.has(host)) {
        seenHosts.add(host)
        primitives.push({ kind: 'host', rule: host })
      }
    }
  }
  return primitives
}

/** Ready-to-paste prompt for Settings › Environments › Machine "Ask agent to rescan". */
export const RESCAN_MACHINE_PROMPT =
  'Scan this machine for available credentials, profiles, kube contexts, SSH keys, and MCP servers (metadata only — never read or print secret values) and update the Machine environment inventory with env_inventory_put.'

/** Canonical comparison key for a primitive when diffing child vs parent environments (§20.1). */
export function primitiveKey(p: Primitive): string {
  switch (p.kind) {
    case 'var':
      return `var:${p.key}=${p.value}`
    case 'secret':
      return `secret:${p.key}:${p.ref}`
    case 'file':
      return `file:${p.filename}:${p.env ?? ''}`
    case 'path':
      return `path:${normalizePathForMatch(p.glob)}:${p.access}`
    case 'host':
      return `host:${p.rule.trim().toLowerCase()}`
    case 'mcp':
      return `mcp:${p.server}`
    case 'login':
      return `login:${p.name}`
    case 'socket':
      return `socket:${p.path}`
    case 'keychain':
      return 'keychain'
  }
}

function normalizePathForMatch(p: string): string {
  return p.trim().replace(/\/\*\*$/, '').replace(/\/+$/, '')
}

export interface EnvParentDiff {
  /** Keys of child primitives that were inherited from the parent environment. */
  inheritedKeys: Set<string>
  /** Keys of child primitives that exist in the child but not in the parent. */
  addedKeys: Set<string>
  /** Parent primitives that were removed in the child environment. */
  removed: Primitive[]
}

/** Compute inherited vs removed primitives between a child environment and its parent environment (§20.1). */
export function computeEnvParentDiff(
  childPrimitives: readonly Primitive[],
  parentPrimitives: readonly Primitive[],
): EnvParentDiff {
  const parentKeySet = new Set(parentPrimitives.map(primitiveKey))
  const childKeySet = new Set(childPrimitives.map(primitiveKey))
  const inheritedKeys = new Set<string>()
  const addedKeys = new Set<string>()

  for (const p of childPrimitives) {
    const k = primitiveKey(p)
    if (parentKeySet.has(k)) inheritedKeys.add(k)
    else addedKeys.add(k)
  }

  const removed = parentPrimitives.filter((p) => !childKeySet.has(primitiveKey(p)))
  return { inheritedKeys, addedKeys, removed }
}

export interface MachineParentDiff {
  /** Indices in `childPrimitives` that correspond to kept items from the Machine inventory. */
  inheritedPrimitiveIndices: Set<number>
  /** Machine inventory items kept by this environment. */
  keptItems: InventoryItem[]
  /** Machine inventory items removed (not kept) by this environment. */
  removedItems: InventoryItem[]
}

/** Compute kept vs removed items between a child environment and the Machine inventory (§20.1). */
export function computeMachineParentDiff(
  childPrimitives: readonly Primitive[],
  inventoryItems: readonly InventoryItem[],
): MachineParentDiff {
  const inheritedPrimitiveIndices = new Set<number>()
  const keptItems: InventoryItem[] = []
  const removedItems: InventoryItem[] = []

  const pathIndices = new Map<string, number[]>()
  const mcpIndices = new Map<string, number[]>()
  const hostIndices = new Map<string, number[]>()

  childPrimitives.forEach((p, idx) => {
    if (p.kind === 'path') {
      const norm = normalizePathForMatch(p.glob)
      const list = pathIndices.get(norm)
      if (list) list.push(idx)
      else pathIndices.set(norm, [idx])
    } else if (p.kind === 'mcp') {
      const list = mcpIndices.get(p.server)
      if (list) list.push(idx)
      else mcpIndices.set(p.server, [idx])
    } else if (p.kind === 'host' && !p.rule.startsWith('!')) {
      const norm = p.rule.trim().toLowerCase()
      const list = hostIndices.get(norm)
      if (list) list.push(idx)
      else hostIndices.set(norm, [idx])
    }
  })

  for (const item of inventoryItems) {
    let matched = false
    if (item.kind === 'mcp_server') {
      const idxs = mcpIndices.get(item.name)
      if (idxs && idxs.length > 0) {
        matched = true
        for (const i of idxs) inheritedPrimitiveIndices.add(i)
      }
    }
    if (item.paths.length > 0) {
      for (const rawPath of item.paths) {
        const norm = normalizePathForMatch(rawPath)
        const idxs = pathIndices.get(norm)
        if (idxs && idxs.length > 0) {
          matched = true
          for (const i of idxs) inheritedPrimitiveIndices.add(i)
        }
      }
    } else if (item.kind === 'git_host' && item.name) {
      const idxs = hostIndices.get(item.name.trim().toLowerCase())
      if (idxs && idxs.length > 0) {
        matched = true
        for (const i of idxs) inheritedPrimitiveIndices.add(i)
      }
    }

    if (matched) keptItems.push(item)
    else removedItems.push(item)
  }

  return { inheritedPrimitiveIndices, keptItems, removedItems }
}

const MULTI_LEVEL_CLIS = new Set(['aws', 'gcloud', 'az'])
const PLAIN_SUBCMD_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]*$/
const ENV_ASSIGN_RE = /^[A-Za-z_][A-Za-z0-9_]*=/

/**
 * 232 §17.4 L6 & §23.2: Extract a safe exact argv-prefix from a `shell` or `start` tool call
 * for the "Allow `<prefix>` in `<env>` for 1 h" button.
 * Returns `null` for non-shell/start tools or commands without a clean command prefix.
 */
export function extractAllowPatternPrefix(tool: string, args: unknown): string | null {
  if (tool !== 'shell' && tool !== 'start') return null
  if (typeof args !== 'object' || args === null || Array.isArray(args)) return null
  const raw = (args as Record<string, unknown>).command
  if (typeof raw !== 'string') return null

  const firstLine = raw.trim().split('\n', 1)[0]?.trim() ?? ''
  if (!firstLine) return null

  // Stop before shell control operators / redirections.
  const segment = firstLine.split(/\s*(?:&&|\|\||[;|><`])\s*/, 1)[0]?.trim() ?? ''
  if (!segment) return null

  const tokens = segment.split(/\s+/).filter(Boolean)
  let i = 0
  while (i < tokens.length && ENV_ASSIGN_RE.test(tokens[i]!)) i++
  if (i >= tokens.length) return null

  const bin = tokens[i]!
  // Reject bare quotes, subshells, variables, or flags as command name.
  if (!bin || bin.startsWith('-') || bin.startsWith('$') || bin.startsWith('(') || bin.startsWith('"') || bin.startsWith("'")) {
    return null
  }

  // Strip path prefix on binary only for lookup, keep exact argv token for prefix matching.
  const baseBin = bin.includes('/') ? (bin.split('/').pop() ?? bin) : bin
  const maxTokens = MULTI_LEVEL_CLIS.has(baseBin) ? 3 : 2
  const out: string[] = [bin]

  for (let k = i + 1; k < tokens.length && out.length < maxTokens; k++) {
    const tok = tokens[k]!
    if (!PLAIN_SUBCMD_RE.test(tok)) break
    out.push(tok)
  }

  return out.join(' ')
}

export interface ExplainDetails {
  /** Loopback relay port if the explain reason reports an exact-host relay (`localhost:N` / `127.0.0.1:N`). */
  relayPort: number | null
  /** Display label `"via localhost:N (exact host)"` when a relay is present. */
  relayLabel: string | null
  /** True when the explain reason indicates port-wide enforcement rather than exact-host. */
  isPortWide: boolean
}

/** 232 §23.3: Extract relay info and port-wide warning signals from `ExplainResult.reason`. */
export function parseExplainDetails(res: ExplainResult): ExplainDetails {
  const reason = res.reason || ''
  const isPortWide = /port[\s-]?wide/i.test(reason)
  const relayMatch = /(?:relay\s+(?:via\s+)?|via\s+)?(?:localhost|127\.0\.0\.1):(\d{2,5})/i.exec(reason)
  const mentionsRelay = /relay|exact[\s-]?host|via\s+(?:localhost|127\.0\.0\.1):/i.test(reason)
  const relayPort = relayMatch && mentionsRelay ? Number(relayMatch[1]) : null
  const relayLabel =
    relayPort !== null && Number.isFinite(relayPort) && relayPort > 0
      ? `via localhost:${relayPort} (exact host)`
      : null
  return { relayPort, relayLabel, isPortWide }
}

/** 232 D11 / §13.1: `^[a-z0-9][a-z0-9-]{0,47}$`. */
const ENV_NAME_RE = /^[a-z0-9][a-z0-9-]{0,47}$/

export function isValidEnvName(name: string): boolean {
  return ENV_NAME_RE.test(name)
}

/**
 * Compact live countdown for an active environment's `auto_off` deadline.
 * - `<= 0 ms`: `"expiring"`
 * - `< 60 s`: `"42s"`
 * - `< 5 min`: `"3:42"`
 * - `< 60 min`: `"58m"`
 * - `>= 60 min`: `"1h 12m"` (or `"2h"` when minutes = 0)
 */
export function formatAutoOffCountdown(expiresAtMs: number, nowMs: number): string {
  const remainingMs = expiresAtMs - nowMs
  if (remainingMs <= 0) return 'expiring'
  const totalSeconds = Math.ceil(remainingMs / 1000)
  if (totalSeconds < 60) return `${totalSeconds}s`
  if (totalSeconds < 300) {
    const mins = Math.floor(totalSeconds / 60)
    const secs = totalSeconds % 60
    return `${mins}:${String(secs).padStart(2, '0')}`
  }
  const totalMinutes = Math.ceil(totalSeconds / 60)
  if (totalMinutes < 60) return `${totalMinutes}m`
  const hours = Math.floor(totalMinutes / 60)
  const mins = totalMinutes % 60
  return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`
}

export interface PrimitiveGroup<K extends PrimitiveKind = PrimitiveKind> {
  kind: K
  label: string
  items: { index: number; primitive: Extract<Primitive, { kind: K }> }[]
}

/** Group primitives by `kind` in canonical display order while retaining each primitive's original index. */
export function groupPrimitives(primitives: readonly Primitive[]): PrimitiveGroup[] {
  const buckets = new Map<PrimitiveKind, { index: number; primitive: Primitive }[]>()
  for (const kind of PRIMITIVE_KIND_ORDER) buckets.set(kind, [])
  primitives.forEach((primitive, index) => {
    buckets.get(primitive.kind)?.push({ index, primitive })
  })
  return PRIMITIVE_KIND_ORDER.map((kind) => ({
    kind,
    label: PRIMITIVE_KIND_META[kind].label,
    items: (buckets.get(kind) ?? []) as PrimitiveGroup<typeof kind>['items'],
  })).filter((g) => g.items.length > 0)
}

export function countPrimitives(primitives: readonly Primitive[]): PrimitiveCounts {
  const counts: PrimitiveCounts = {
    var: 0,
    secret: 0,
    file: 0,
    path: 0,
    host: 0,
    mcp: 0,
    login: 0,
    socket: 0,
    keychain: 0,
  }
  for (const p of primitives) {
    counts[p.kind] = (counts[p.kind] ?? 0) + 1
  }
  return counts
}

export function totalPrimitives(counts: PrimitiveCounts): number {
  return (
    counts.var +
    counts.secret +
    counts.file +
    counts.path +
    counts.host +
    counts.mcp +
    (counts.login ?? 0) +
    (counts.socket ?? 0) +
    (counts.keychain ?? 0)
  )
}

/** Compact one-line summary of non-zero primitive counts, e.g. `"2 vars · 2 secrets · 1 file · 4 hosts · 2 MCP"`. */
export function summarizePrimitiveCounts(counts: PrimitiveCounts): string {
  const parts: string[] = []
  for (const kind of PRIMITIVE_KIND_ORDER) {
    const n = counts[kind] ?? 0
    if (n <= 0) continue
    const meta = PRIMITIVE_KIND_META[kind]
    parts.push(`${n} ${n === 1 ? meta.singular : meta.plural}`)
  }
  return parts.length > 0 ? parts.join(' · ') : 'no primitives'
}

/** Find the most relevant check item for a primitive (if any check target mentions the primitive). */
export function matchCheckForPrimitive(primitive: Primitive, items: readonly CheckItem[] | undefined): CheckItem | null {
  if (!items?.length) return null
  const needles: string[] = []
  switch (primitive.kind) {
    case 'var':
      needles.push(primitive.key)
      break
    case 'secret':
      needles.push(primitive.key, primitive.ref)
      break
    case 'file':
      needles.push(primitive.filename)
      if (primitive.env) needles.push(primitive.env)
      break
    case 'path':
      needles.push(primitive.glob.replace(/\/\*\*$/, ''))
      break
    case 'host':
      needles.push(primitive.rule.replace(/^!/, ''))
      break
    case 'mcp':
      needles.push(primitive.server)
      break
    case 'login':
      needles.push(primitive.name)
      if (primitive.check) needles.push(primitive.check)
      break
    case 'socket':
      needles.push(primitive.path)
      break
    case 'keychain':
      needles.push('keychain')
      break
  }
  for (const needle of needles) {
    if (!needle) continue
    const hit = items.find((item) => item.target.includes(needle) || item.detail.includes(needle))
    if (hit) return hit
  }
  return null
}

/** Parse `env_draft` tool args and output receipt safely. */
export function parseEnvDraftResult(args: unknown, output: string | undefined): EnvDraftReceipt {
  const argObj = typeof args === 'object' && args !== null ? (args as Record<string, unknown>) : {}
  const argNames = Array.isArray(argObj.names) ? argObj.names.filter((n): n is string => typeof n === 'string') : []
  const argSummary = typeof argObj.summary === 'string' ? argObj.summary : undefined

  if (output) {
    try {
      const parsed: unknown = JSON.parse(output)
      if (typeof parsed === 'object' && parsed !== null) {
        const rec = parsed as Record<string, unknown>
        const names = Array.isArray(rec.names)
          ? rec.names.filter((n): n is string => typeof n === 'string')
          : argNames
        const drafts = Array.isArray(rec.drafts)
          ? (rec.drafts.filter((d): d is EnvironmentSummary => typeof d === 'object' && d !== null && typeof (d as Record<string, unknown>).name === 'string'))
          : []
        const summary = typeof rec.summary === 'string' ? rec.summary : argSummary
        return { names: names.length > 0 ? names : drafts.map((d) => d.name), drafts, summary }
      }
    } catch {
      // Fall back to args if output isn't JSON (e.g. pending or plain-text error).
    }
  }

  return { names: argNames, drafts: [], summary: argSummary }
}

/** Parse `env_login` tool args and output receipt safely (§16.3). */
export function parseEnvLoginResult(args: unknown, output: string | undefined): EnvLoginReceipt {
  const argObj = typeof args === 'object' && args !== null ? (args as Record<string, unknown>) : {}
  const argEnv = typeof argObj.env === 'string' ? argObj.env : ''
  const argLogin = typeof argObj.login === 'string' ? argObj.login : ''
  const argReason = typeof argObj.reason === 'string' ? argObj.reason : undefined

  if (output) {
    try {
      const parsed: unknown = JSON.parse(output)
      if (typeof parsed === 'object' && parsed !== null) {
        const rec = parsed as Record<string, unknown>
        return {
          requested: typeof rec.requested === 'boolean' ? rec.requested : true,
          card_id: typeof rec.card_id === 'string' ? rec.card_id : '',
          env: typeof rec.env === 'string' && rec.env ? rec.env : argEnv,
          login: typeof rec.login === 'string' && rec.login ? rec.login : argLogin,
          reason: typeof rec.reason === 'string' ? rec.reason : argReason,
        }
      }
    } catch {
      // Fall back to args while pending or if output is plain text.
    }
  }

  return { requested: false, card_id: '', env: argEnv, login: argLogin, reason: argReason }
}

/**
 * 232 §20.2 / §23.1 (M10): Derive the wire `guard` field for an environment save payload.
 * Enforcement is derived server-side, but the UI must never send `'off'` for any non-Machine environment.
 */
export function derivedGuardForEnv(name: string): GuardMode {
  return isReservedEnvName(name) ? 'off' : 'sandboxed'
}

/**
 * 232 §20.2 / §23.1 (M10): Normalize an `Environment` right before sending `put_environment`,
 * guaranteeing every non-Machine environment saves `guard: 'sandboxed'` and a valid `fence`.
 */
export function normalizeEnvForSave(env: Environment): Environment {
  return {
    ...env,
    policy: {
      ...env.policy,
      fence: resolveFence(env.policy.fence),
      guard: derivedGuardForEnv(env.name),
    },
  }
}

/** Parse `env_request` (or `env.activate`) tool arguments safely (§13.5, §9). */
export function parseEnvRequestArgs(args: unknown): EnvRequestParsedArgs {
  if (!args || typeof args !== 'object' || Array.isArray(args)) {
    return { names: [], reason: '' }
  }
  const obj = args as Record<string, unknown>
  const seen = new Set<string>()
  const names: string[] = []
  const addName = (raw: unknown) => {
    if (typeof raw !== 'string') return
    const trimmed = raw.trim()
    if (!trimmed || seen.has(trimmed)) return
    seen.add(trimmed)
    names.push(trimmed)
  }
  if (Array.isArray(obj.names)) {
    for (const item of obj.names) addName(item)
  }
  addName(obj.environment)
  addName(obj.name)
  const reason = typeof obj.reason === 'string' ? obj.reason.trim() : ''
  return { names, reason }
}

function parseBracketList(raw: string): string[] {
  return raw
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0)
}

/** Parse `env_request` tool args + output receipt (JSON or `"activated: [...]; denied: [...]"`). */
export function parseEnvRequestResult(
  args: unknown,
  output: string | undefined,
): EnvRequestReceipt {
  const parsedArgs = parseEnvRequestArgs(args)
  let activated: string[] = []
  let denied: string[] = []

  if (typeof output === 'string' && output.trim().length > 0) {
    const trimmed = output.trim()
    if (trimmed.startsWith('{')) {
      try {
        const rec = JSON.parse(trimmed) as Record<string, unknown>
        if (Array.isArray(rec.activated)) {
          activated = rec.activated.filter((n): n is string => typeof n === 'string' && n.trim().length > 0)
        }
        if (Array.isArray(rec.denied)) {
          denied = rec.denied.filter((n): n is string => typeof n === 'string' && n.trim().length > 0)
        }
      } catch {
        // Fall through to text parser.
      }
    } else {
      const m = /activated:\s*\[([^\]]*)\]\s*;\s*denied:\s*\[([^\]]*)\]/i.exec(trimmed)
      if (m) {
        activated = parseBracketList(m[1] ?? '')
        denied = parseBracketList(m[2] ?? '')
      }
    }
  }

  const names =
    parsedArgs.names.length > 0
      ? parsedArgs.names
      : Array.from(new Set([...activated, ...denied]))

  return {
    names,
    reason: parsedArgs.reason,
    activated,
    denied,
  }
}

/**
 * 232 mock §4: Format the primary one-press activation button label on the `env_request` card:
 * `'Turn on <env> · <auto_off>'` when a single env has an auto-off timer, else `'Turn on <env>'`
 * (or `'Turn on N environments'` for multi-env requests).
 */
export function formatEnvRequestAllowLabel(
  names: readonly string[],
  summaries?: readonly Pick<EnvironmentSummary, 'name' | 'title' | 'auto_off'>[],
): string {
  if (names.length === 0) return 'Turn on environment'
  const byName = new Map((summaries ?? []).map((s) => [s.name, s]))
  if (names.length === 1) {
    const name = names[0]!
    const summary = byName.get(name)
    const label = summary?.title || name
    return summary?.auto_off ? `Turn on ${label} · ${summary.auto_off}` : `Turn on ${label}`
  }
  const autoOffs = new Set(
    names.map((n) => byName.get(n)?.auto_off ?? null).filter((v): v is string => Boolean(v)),
  )
  const suffix = autoOffs.size === 1 ? ` · ${[...autoOffs][0]}` : ''
  return `Turn on ${names.length} environments${suffix}`
}

/** Construct a blank draft `Environment` for creation dialogs (parent `"machine"`, fence `"open"`, default `toolchain-caches` preset). */
export function emptyEnvironment(
  name: string,
  title: string,
  overrides?: Partial<Pick<Environment, 'parent' | 'color' | 'primitives'>> & {
    policy?: Partial<Environment['policy']>
  },
): Environment {
  const fence = resolveFence(overrides?.policy?.fence)
  return {
    name,
    title: title || name,
    parent: overrides?.parent ?? MACHINE_ENV_NAME,
    color: overrides?.color ?? 'neutral',
    status: 'draft',
    created_by: 'human',
    primitives: overrides?.primitives ?? [],
    policy: {
      rules: overrides?.policy?.rules ?? 'normal',
      fence,
      guard: derivedGuardForEnv(name),
      auto_off: overrides?.policy?.auto_off ?? null,
      inherit_to_subagents: overrides?.policy?.inherit_to_subagents ?? false,
      presets: overrides?.policy?.presets ?? ['toolchain-caches'],
      allow_listen: overrides?.policy?.allow_listen ?? [],
      upstream_proxy: overrides?.policy?.upstream_proxy ?? null,
      allow_host_automation: overrides?.policy?.allow_host_automation ?? false,
    },
    checks: null,
    revision: 0,
    approved_revision: null,
  }
}

/** Whether a policy uses orange warning styling (232 §10). */
export function isAskAll(rules: PolicyRules): boolean {
  return rules === 'ask_all'
}

/** Threshold under which a credential lifetime is considered expiring soon (15 minutes). */
export const LOGIN_EXPIRING_SOON_MS = 15 * 60_000

/** Compact remaining credential lifetime for an active environment's login (§17.3 A3). */
export function formatLoginRemaining(expiresAtMs: number, nowMs: number): string {
  const remainingMs = expiresAtMs - nowMs
  if (remainingMs <= 0) return 'expired'
  const totalSeconds = Math.ceil(remainingMs / 1000)
  if (totalSeconds < 60) return `${totalSeconds}s`
  const totalMinutes = Math.ceil(totalSeconds / 60)
  if (totalMinutes < 60) return `${totalMinutes}m`
  const totalHours = Math.floor(totalMinutes / 60)
  const mins = totalMinutes % 60
  if (totalHours < 24) return mins > 0 ? `${totalHours}h ${mins}m` : `${totalHours}h`
  const days = Math.floor(totalHours / 24)
  const remHours = totalHours % 24
  return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`
}

export type EnvChipVisualVariant = 'paused' | 'needs_login' | 'ask_all' | 'default'

export interface EnvChipState {
  /** Visual chip theme: paused (archived/deleted), amber when sign-in is required, orange for `ask_all`, else default. */
  variant: EnvChipVisualVariant
  /** True when the active environment is paused (archived or deleted while active; §21.3). */
  paused: boolean
  /** True when the environment is scheduled to turn off after running jobs finish (§17.4 L5). */
  pendingOff: boolean
  /** True when `needs_login` is set or `login_expires_at_ms` has passed. */
  needsLogin: boolean
  /** Whether to render the inline Sign in action button on the chip. */
  showSignIn: boolean
  /** Formatted `auto_off` countdown label, or null when no timer is active. */
  autoOffLabel: string | null
  /** Formatted login credential remaining-time label, or null when unknown. */
  loginExpiresLabel: string | null
  /** True when credential expiry is known and within 15 minutes (or already expired). */
  loginExpiringSoon: boolean
}

/** Derive visual styling, Sign in / paused visibility, and remaining-time labels for an active env chip (§16.3, §17.3 A3, §17.4 L5, §21.3). */
export function getEnvChipState(
  env: ActiveEnvSummary,
  nowMs: number,
  opts?: { pendingOff?: boolean },
): EnvChipState {
  const paused = Boolean(env.paused)
  const pendingOff = Boolean(opts?.pendingOff)
  const loginExpiresAt = env.login_expires_at_ms ?? null
  const loginExpired = loginExpiresAt !== null && loginExpiresAt <= nowMs
  const needsLogin = !paused && (Boolean(env.needs_login) || loginExpired)
  const loginExpiringSoon =
    loginExpiresAt !== null && loginExpiresAt - nowMs <= LOGIN_EXPIRING_SOON_MS
  const variant: EnvChipVisualVariant = paused
    ? 'paused'
    : needsLogin
      ? 'needs_login'
      : isAskAll(env.rules)
        ? 'ask_all'
        : 'default'

  return {
    variant,
    paused,
    pendingOff,
    needsLogin,
    showSignIn: needsLogin,
    autoOffLabel: env.expires_at_ms !== null ? formatAutoOffCountdown(env.expires_at_ms, nowMs) : null,
    loginExpiresLabel: loginExpiresAt !== null ? formatLoginRemaining(loginExpiresAt, nowMs) : null,
    loginExpiringSoon,
  }
}

// ---------------------------------------------------------------------------
// 232 §24: Access Request card & Attention inbox helpers
// ---------------------------------------------------------------------------

export const ACCESS_REQUEST_ATTENTION_PREFIX = 'env_access:'

/** Extract the underlying access request id from an Attention item id (`env_access:<id>`). */
export function accessRequestIdFromAttentionId(attentionId: string): string | null {
  if (!attentionId.startsWith(ACCESS_REQUEST_ATTENTION_PREFIX)) return null
  const rest = attentionId.slice(ACCESS_REQUEST_ATTENTION_PREFIX.length).trim()
  return rest.length > 0 ? rest : null
}

const ACCESS_KIND_LABELS: Record<string, string> = {
  vault_secret: 'Vault secret',
  external_secret: 'External secret',
  aws_profile: 'AWS profile',
  kube_context: 'Kube context',
  ssh_key: 'SSH key',
  gcloud_config: 'gcloud config',
  azure: 'Azure',
  docker_auth: 'Docker auth',
  git_host: 'Git host',
  env_secret: 'Env secret',
  mcp_server: 'MCP server',
  host: 'Host',
  path: 'Path',
  environment: 'Environment',
}

/** Human-readable badge label for an access-request item kind (§24.1). */
export function accessItemKindLabel(kind: string): string {
  const key = kind.trim().toLowerCase()
  return ACCESS_KIND_LABELS[key] ?? (key || 'Item')
}

/** Status badge metadata for an `AccessRequest` (§24.3). */
export function accessRequestStatusMeta(status: AccessRequestStatus): {
  label: string
  tone: 'pending' | 'success' | 'danger'
} {
  switch (status) {
    case 'added':
      return { label: 'added', tone: 'success' }
    case 'session':
      return { label: 'this session only', tone: 'success' }
    case 'denied':
      return { label: 'denied', tone: 'danger' }
    default:
      return { label: 'awaiting decision', tone: 'pending' }
  }
}

/**
 * Format the widening summary line shown on `AccessRequestCard` and Attention items (§24.2).
 * - Multi-level chain `['work-aws', 'prod-readonly']`: `"Adds to work-aws and its child prod-readonly"`
 * - Longer chain `['corp', 'work-aws', 'prod-readonly']`: `"Widens corp -> work-aws -> prod-readonly"`
 * - Single target env `['prod-readonly']`: `"Adds to prod-readonly"`
 * - Empty: `null`
 */
export function formatWidensLine(env: string, widens: readonly string[]): string | null {
  const clean = widens.map((w) => w.trim()).filter((w) => w.length > 0)
  if (clean.length === 0) return null
  if (clean.length === 1) return `Adds to ${clean[0]}`
  if (clean.length === 2) {
    return `Adds to ${clean[0]} and its child ${clean[1]}`
  }
  const target = env.trim()
  const suffix = target && clean[clean.length - 1] !== target ? ` -> ${target}` : ''
  return `Widens ${clean.join(' -> ')}${suffix}`
}

/** Compact metadata-only preview of a concrete primitive an access request will add (never values). */
export function formatAccessPrimitiveSummary(prim: Primitive): string {
  switch (prim.kind) {
    case 'secret':
      return `secret ${prim.key} = ${prim.ref}`
    case 'var':
      return `var ${prim.key}`
    case 'file':
      return prim.env ? `file ${prim.filename} (${prim.env})` : `file ${prim.filename}`
    case 'path':
      return `path ${prim.glob} (${prim.access})`
    case 'host':
      return `host ${prim.rule}`
    case 'mcp':
      return `mcp ${prim.server}`
    case 'login':
      return `login ${prim.name}`
    case 'socket':
      return `socket ${prim.path}`
    case 'keychain':
      return 'keychain'
  }
}

function normalizeRequestItems(raw: unknown): AccessRequestItem[] {
  if (!Array.isArray(raw)) return []
  const out: AccessRequestItem[] = []
  for (const entry of raw) {
    if (!entry || typeof entry !== 'object') continue
    const obj = entry as Record<string, unknown>
    const kind = typeof obj.kind === 'string' ? obj.kind.trim() : ''
    const name = typeof obj.name === 'string' ? obj.name.trim() : ''
    if (!kind || !name) continue
    out.push({
      kind,
      name,
      detail: typeof obj.detail === 'string' ? obj.detail : '',
    })
  }
  return out
}

function normalizeScope(raw: unknown): AccessRequestScope {
  return raw === 'session' ? 'session' : 'env'
}

function normalizeStatus(raw: unknown): AccessRequestStatus {
  if (raw === 'added' || raw === 'session' || raw === 'denied' || raw === 'pending') return raw
  return 'pending'
}

/**
 * Parse `env_request_access` tool args + output into an `EnvRequestAccessReceipt` for `AccessRequestCard`.
 * Falls back gracefully to the tool args while the call is pending or if output is plain text.
 */
export function parseAccessRequestToolResult(
  args: unknown,
  output: string | undefined,
): EnvRequestAccessReceipt {
  const argObj =
    args && typeof args === 'object' && !Array.isArray(args)
      ? (args as Record<string, unknown>)
      : {}
  const fallbackEnv = typeof argObj.env === 'string' ? argObj.env.trim() : ''
  const fallbackReason = typeof argObj.reason === 'string' ? argObj.reason.trim() : ''
  const fallbackItems = normalizeRequestItems(argObj.items)
  const fallbackScope = normalizeScope(argObj.scope)

  if (typeof output === 'string' && output.trim().startsWith('{')) {
    try {
      const parsed = JSON.parse(output) as Record<string, unknown>
      const requestId =
        typeof parsed.request_id === 'string'
          ? parsed.request_id
          : typeof parsed.id === 'string'
            ? parsed.id
            : ''
      const env = typeof parsed.env === 'string' ? parsed.env : fallbackEnv
      const items = normalizeRequestItems(parsed.items)
      const adds = Array.isArray(parsed.adds) ? (parsed.adds as Primitive[]) : []
      const widens = Array.isArray(parsed.widens)
        ? parsed.widens.filter((w): w is string => typeof w === 'string')
        : []
      const reason = typeof parsed.reason === 'string' ? parsed.reason : fallbackReason
      return {
        request_id: requestId,
        status: normalizeStatus(parsed.status),
        env,
        items: items.length > 0 ? items : fallbackItems,
        adds,
        widens,
        reason,
        scope: normalizeScope(parsed.scope ?? fallbackScope),
        note: typeof parsed.note === 'string' ? parsed.note : null,
        deduped: parsed.deduped === true,
      }
    } catch {
      // Fall through to plain-text / args fallback.
    }
  }

  // Plain-text denied fallback (`access request ar-... for \`env\` was denied by the user: ...`)
  const deniedMatch =
    typeof output === 'string'
      ? output.match(/access request\s+(\S+)\s+for\s+`([^`]+)`\s+was denied by the user(?::\s*(.*))?/i)
      : null
  if (deniedMatch) {
    return {
      request_id: deniedMatch[1] ?? '',
      status: 'denied',
      env: deniedMatch[2] ?? fallbackEnv,
      items: fallbackItems,
      adds: [],
      widens: [],
      reason: fallbackReason,
      scope: fallbackScope,
      note: deniedMatch[3]?.trim() || null,
      deduped: true,
    }
  }

  return {
    request_id: '',
    status: 'pending',
    env: fallbackEnv,
    items: fallbackItems,
    adds: [],
    widens: [],
    reason: fallbackReason,
    scope: fallbackScope,
    note: null,
    deduped: false,
  }
}
