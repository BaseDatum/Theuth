// Wire types & RPC helpers for Design 239 (Explained & Grouped Approvals),
// backed by the generated OpenRPC bindings in `src/rpc/bindings/**`.

import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { queryKeys } from '@/lib/rpc'
import type { Api, MethodMap } from '@/rpc/bindings/client'
import type { DoubleAnswered } from '@/rpc/bindings/event.double_2eanswered.output'
import type { DoublePredicted, GroupMemberChoice } from '@/rpc/bindings/event.double_2epredicted.output'
import type {
  ApprovalExplained,
  ApprovalExplainState,
  ApprovalOutlier,
} from '@/rpc/bindings/event.tools_2eapproval_2dexplained.output'
import type {
  ExplainApprovalsRequest,
  ExplainRequestMode,
} from '@/rpc/bindings/method.agent.input'
import type { ApprovalGroupDescriptor } from '@/rpc/bindings/method.dreaming.input'
import type {
  ApprovalExplainMode,
  ApprovalUxSettings,
} from '@/rpc/bindings/method.tools.output'
import { RpcError } from '@/rpc/client'
import { supports, UnsupportedCapability } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

export type {
  ApprovalExplained,
  ApprovalExplainMode,
  ApprovalExplainState,
  ApprovalGroupDescriptor,
  ApprovalOutlier,
  ApprovalUxSettings,
  ExplainApprovalsRequest,
  ExplainRequestMode,
  GroupMemberChoice,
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

/** Additive group fields on `DoublePredicted` (Contract §7.4; now generated directly on `DoublePredicted`). */
export type DoublePredictedWithGroup = DoublePredicted

/** Additive group fields on `DoubleAnswered` (Contract §7.4; now generated directly on `DoubleAnswered`). */
export type DoubleAnsweredWithGroup = DoubleAnswered

export const APPROVAL_UX_METHODS = [
  'get_approval_ux_settings',
  'set_approval_ux_settings',
  'explain_approvals',
  'double_evaluate_group',
] as const

export type ApprovalUxMethod = (typeof APPROVAL_UX_METHODS)[number]

/** Typed RPC wrapper over the generated `Api` client. */
export interface ApprovalUxApi {
  getApprovalUxSettings(): Promise<ApprovalUxSettings>
  setApprovalUxSettings(settings: ApprovalUxSettings): Promise<ApprovalUxSettings>
  explainApprovals(req: ExplainApprovalsRequest): Promise<boolean>
  doubleEvaluateGroup(group: ApprovalGroupDescriptor): Promise<DoublePredictedWithGroup | null>
}

export function approvalUxApi(
  api: Pick<Api, 'get_approval_ux_settings' | 'set_approval_ux_settings' | 'explain_approvals' | 'double_evaluate_group'>,
): ApprovalUxApi {
  return {
    getApprovalUxSettings: () => api.get_approval_ux_settings(),
    setApprovalUxSettings: (settings) => api.set_approval_ux_settings(settings),
    explainApprovals: (req) => api.explain_approvals(req),
    doubleEvaluateGroup: (group) => api.double_evaluate_group(group),
  }
}

/** Connected engine's approval UX RPC wrapper (`null` while disconnected or in isolated tests). */
export function useApprovalUxApi(): ApprovalUxApi | null {
  const api = useConnection((s) => s.api)
  return useMemo(() => (api ? approvalUxApi(api) : null), [api])
}

/** Whether the connected engine advertises an approval-ux RPC method (or runs in legacy mode). */
export function useApprovalUxMethod(method: ApprovalUxMethod): boolean {
  return useConnection(
    (s) => s.discovery.phase === 'legacy' || supports(s.discovery, { methods: [method as keyof MethodMap] }),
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
