// Frozen wire types & RPC helpers for Design 239 (Explained & Grouped Approvals).
// Narrow and self-contained so regenerated OpenRPC bindings in `src/rpc/bindings/**` can replace imports cleanly.

import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { queryKeys } from '@/lib/rpc'
import type { MethodMap } from '@/rpc/bindings/client'
import type { DoubleAnswered } from '@/rpc/bindings/event.double_2eanswered.output'
import type { DoublePredicted } from '@/rpc/bindings/event.double_2epredicted.output'
import type { Risk } from '@/rpc/bindings/method.agent.output'
import { RpcError, type RpcClient } from '@/rpc/client'
import { supports, UnsupportedCapability } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

/** Lifecycle state of a single or group approval explanation (Contract §7.1). */
export type ApprovalExplainState = 'explaining' | 'ready' | 'obvious' | 'failed' | 'cancelled'

/** One outlier call picked out by a group explanation (Contract §7.1). */
export interface ApprovalOutlier {
  /** 0-based index into the requested `approval_ids` slice. */
  index: number
  /** Exact approval id of the flagged call. */
  approval_id: string
  /** One-sentence plain-language explanation of what this outlier does. */
  text: string
  /** Optional short caution prefix (e.g. "Public", "Production", "Deletes", "Outside this repo", "Network"). */
  caution?: string | null
}

/** Wire event on topic `tools.approval-explained@1` (Contract §7.1). */
export interface ApprovalExplained {
  type: 'ApprovalExplained'
  /** Single approval UUID OR group id (`group:<root>:<tool>:<risk>:<seq>`). */
  id: string
  /** Owning (or root) session for stream filtering and mesh relay. */
  session: string
  /** Set when this event explains a group; absent/null for a single approval. */
  group_id?: string | null
  /** Lifecycle state (maps to single-card states 1-6). */
  state: ApprovalExplainState
  /** One plain-language sentence (present when `state === 'ready'`). */
  text?: string | null
  /** Optional caution prefix. */
  caution?: string | null
  /** Short error text when `state === 'failed'` (e.g. "model timed out"). */
  error?: string | null
  /** Source label shown muted on the card (e.g. "title model" or "title model · 1 call"). */
  source?: string | null
  /** Group explanations only: outlier calls that don't fit the group's pattern. */
  outliers?: ApprovalOutlier[]
}

/** How `explain_approvals` should explain the requested approvals (Contract §7.2). */
export type ExplainRequestMode = 'group' | 'each'

/** Request payload for `explain_approvals` RPC (Contract §7.2). */
export interface ExplainApprovalsRequest {
  /** Pending approval UUIDs to explain (in display order; outlier indices refer to this order). */
  approval_ids: string[]
  /** When `mode === 'group'`, the group id that `ApprovalExplained.id` / `group_id` will carry. */
  group_id?: string | null
  /** `'group'` (one call + outliers) or `'each'` (one call per id). */
  mode?: ExplainRequestMode
  /** When `true` (Retry or explicit "Explain" button), bypass `skip_obvious` and any cached failure. */
  force?: boolean
}

/** Explain mode setting (Contract §7.3). */
export type ApprovalExplainMode = 'group' | 'each' | 'off'

/** `tools.approval_ux` config section & RPC wire struct (Contract §7.3). */
export interface ApprovalUxSettings {
  /** Group pending approvals of the same tool & risk tier (read_only / mutating only). Default: true. */
  group_similar: boolean
  /** Minimum calls required to form a group (2..=20). Default: 3. */
  min_group_size: number
  /** Collect window in milliseconds, shared with secret-read batching (0..=30_000). Default: 1500. */
  collect_window_ms: number
  /** Collapse groups larger than this many calls (2..=50). Default: 5. */
  collapse_after: number
  /** When to call the title model: `group` | `each` | `off`. Default: `group`. */
  explain_mode: ApprovalExplainMode
  /** Whether calls flagged as outliers by a group explanation get their own sentence. Default: true. */
  explain_flagged: boolean
  /** Skip model calls for obvious calls (single-path reads/writes, ls, git status, etc.). Default: true. */
  skip_obvious: boolean
}

/** Safe defaults matching Rust `ApprovalUxSettings::default()`. */
export const APPROVAL_UX_DEFAULTS: ApprovalUxSettings = {
  group_similar: true,
  min_group_size: 3,
  collect_window_ms: 1500,
  collapse_after: 5,
  explain_mode: 'group',
  explain_flagged: true,
  skip_obvious: true,
}

/** Per-member choice within a group-level Double prediction (Contract §7.4). */
export interface GroupMemberChoice {
  approval_id: string
  choice: string
  p: number
}

/** Group descriptor submitted to the double for group-level prediction (Contract §7.4). */
export interface ApprovalGroupDescriptor {
  /** Stable group id (`group:<root>:<tool>:<risk>:<seq>`). */
  group_id: string
  /** Root session of the group. */
  session: string
  /** Shared tool name. */
  tool: string
  /** Shared risk tier (`read_only` or `mutating`; destructive is ignored). */
  risk: Risk
  /** All pending member approval ids in this group. */
  member_ids: string[]
  /** Subset of `member_ids` flagged as outliers by the group explanation. */
  flagged_ids?: string[]
}

/** Additive group fields on `DoublePredicted` (Contract §7.4). */
export type DoublePredictedWithGroup = DoublePredicted & {
  group_id?: string | null
  member_ids?: string[]
  member_choices?: GroupMemberChoice[]
}

/** Additive group fields on `DoubleAnswered` (Contract §7.4). */
export type DoubleAnsweredWithGroup = DoubleAnswered & {
  group_id?: string | null
  member_ids?: string[]
}

export const APPROVAL_UX_METHODS = [
  'get_approval_ux_settings',
  'set_approval_ux_settings',
  'explain_approvals',
  'double_evaluate_group',
] as const

export type ApprovalUxMethod = (typeof APPROVAL_UX_METHODS)[number]

/** Typed RPC wrapper over raw `RpcClient.call` using exact Contract §7 positional params. */
export interface ApprovalUxApi {
  getApprovalUxSettings(): Promise<ApprovalUxSettings>
  setApprovalUxSettings(settings: ApprovalUxSettings): Promise<ApprovalUxSettings>
  explainApprovals(req: ExplainApprovalsRequest): Promise<boolean>
  doubleEvaluateGroup(group: ApprovalGroupDescriptor): Promise<DoublePredictedWithGroup | null>
}

export function approvalUxApi(client: Pick<RpcClient, 'call'>): ApprovalUxApi {
  const call = <T>(method: ApprovalUxMethod, params: unknown[]) => client.call<T>(method, params)
  return {
    getApprovalUxSettings: () => call<ApprovalUxSettings>('get_approval_ux_settings', []),
    setApprovalUxSettings: (settings) => call<ApprovalUxSettings>('set_approval_ux_settings', [settings]),
    explainApprovals: (req) => call<boolean>('explain_approvals', [req]),
    doubleEvaluateGroup: (group) => call<DoublePredictedWithGroup | null>('double_evaluate_group', [group]),
  }
}

/** Connected engine's approval UX RPC wrapper (`null` while disconnected or in isolated tests). */
export function useApprovalUxApi(): ApprovalUxApi | null {
  const client = useConnection((s) => s.client)
  return useMemo(() => (client ? approvalUxApi(client) : null), [client])
}

/** Whether the connected engine advertises an approval-ux RPC method (or runs in legacy mode). */
export function useApprovalUxMethod(method: ApprovalUxMethod): boolean {
  return useConnection(
    (s) => s.discovery.phase === 'legacy' || supports(s.discovery, { methods: [method as unknown as keyof MethodMap] }),
  )
}

/** True when an engine lacks one of the new RPC methods (discovery mismatch or JSON-RPC -32601). */
export const isApprovalUxUnsupported = (e: unknown): boolean =>
  e instanceof UnsupportedCapability || (e instanceof RpcError && e.code === -32601)

/** Query `tools.approval_ux` settings with safe defaults. */
export function useApprovalUxSettings(): { settings: ApprovalUxSettings; loaded: boolean; isPending: boolean } {
  const api = useApprovalUxApi()
  const can = useApprovalUxMethod('get_approval_ux_settings')
  const q = useQuery({
    enabled: can && api !== null,
    queryKey: queryKeys.approvalUxSettings,
    queryFn: () => api!.getApprovalUxSettings(),
    retry: false,
  })
  return {
    settings: q.data ?? APPROVAL_UX_DEFAULTS,
    loaded: q.data !== undefined,
    isPending: q.isPending,
  }
}
