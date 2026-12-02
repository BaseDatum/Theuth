// Hand-written wire types & RPC helpers for secret_show + batched secret-read approvals (Plan §2.1 frozen contract).
// Narrow and self-contained so Lane 1's regenerated OpenRPC bindings can replace the imports here cleanly.

import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { queryKeys } from '@/lib/rpc'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import type { MethodMap } from '@/rpc/bindings/client'
import { RpcError, type RpcClient } from '@/rpc/client'
import { supports, UnsupportedCapability } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

/** Secret backend / source classification (tools::secrets::SecretSourceKind). */
export type SecretSourceKind = 'vault' | 'bw' | 'aws' | 'external'

/** Canonical reference to a secret read by a tool call (tools::secrets::SecretReadRef). Never carries a value or length. */
export interface SecretReadRef {
  /** Canonical dedup key: "vault:<name>", "aws/<conn>/<name>", or "bw/<conn>/<item-id>". */
  id: string
  /** Human chip label. */
  label: string
  source: SecretSourceKind
  conn: string | null
}

/** Additive secret-read metadata carried on `tools.approval-requested@1` (`ApprovalRequested`). */
export type ApprovalWithSecrets = ApprovalRequested & {
  secret_reads?: SecretReadRef[]
  root_session?: string | null
  deadline_ms?: number | null
}

/** Kind of a displayable field on a `SecretShowCardView`. */
export type SecretShowFieldKind = 'plain' | 'secret' | 'totp'

export interface SecretShowField {
  key: string
  label: string
  kind: SecretShowFieldKind
}

/** Non-secret metadata for a `secret_show` card returned by `secret_show_card(card_id)`. */
export interface SecretShowCardView {
  id: string
  session: string
  title: string
  subtitle: string
  source_kind: SecretSourceKind
  source_badge: string
  reason: string
  fields: SecretShowField[]
  created_ms: number
  expires_ms: number
  expired: boolean
  approved_by_you: boolean
  allow_reveal: boolean
  reveal_timeout_secs: number
  clipboard_clear_secs: number
}

export interface SecretShowTotp {
  period_secs: number
  remaining_secs: number
}

/** Sensitive value payload returned ONLY by `secret_show_reveal` on an explicit owner press. Never cache or log. */
export interface SecretShowReveal {
  value: string
  totp: SecretShowTotp | null
}

export type SecretShowRevealPurpose = 'reveal' | 'copy' | 'totp'

/** Harness-wide `secrets.ux` settings (crates/secrets/src/settings.rs `SecretUxSettings`). */
export interface SecretUxSettings {
  allow_vault_show: boolean
  reveal_timeout_secs: number
  clipboard_clear_secs: number
  card_ttl_secs: number
  batch_approvals_enabled: boolean
  batch_idle_secs: number
  batch_max_secs: number
  allow_session_remember: boolean
}

/** Safe defaults matching Rust `SecretUxSettings::default()`. */
export const SECRET_UX_DEFAULTS: SecretUxSettings = {
  allow_vault_show: true,
  reveal_timeout_secs: 15,
  clipboard_clear_secs: 30,
  card_ttl_secs: 600,
  batch_approvals_enabled: true,
  batch_idle_secs: 5,
  batch_max_secs: 30,
  allow_session_remember: true,
}

export interface ApprovalBatchDecision {
  id: string
  decision: 'allow' | 'deny'
  reason: string | null
}

export interface SessionSecretAllow {
  root_session: string
  secret_ids: string[]
}

export interface ApprovalBatchResult {
  resolved: string[]
  already_resolved: string[]
  remembered_secrets: number
}

export const SECRET_SHOW_METHODS = [
  'secret_show_card',
  'secret_show_reveal',
  'get_secret_ux_settings',
  'set_secret_ux_setting',
  'resolve_approval_batch',
] as const

export type SecretShowMethod = (typeof SECRET_SHOW_METHODS)[number]

/** Typed RPC wrapper over the raw `RpcClient.call`, using exact Plan §2.1 positional params. */
export interface SecretShowApi {
  secretShowCard(cardId: string): Promise<SecretShowCardView | null>
  secretShowReveal(cardId: string, field: string | null, purpose: SecretShowRevealPurpose): Promise<SecretShowReveal>
  getSecretUxSettings(): Promise<SecretUxSettings>
  setSecretUxSetting(key: keyof SecretUxSettings, value: SecretUxSettings[keyof SecretUxSettings]): Promise<null>
  resolveApprovalBatch(decisions: ApprovalBatchDecision[], sessionAllow: SessionSecretAllow | null): Promise<ApprovalBatchResult>
}

export function secretShowApi(client: Pick<RpcClient, 'call'>): SecretShowApi {
  const call = <T>(method: SecretShowMethod, params: unknown[]) => client.call<T>(method, params)
  return {
    secretShowCard: (cardId) => call<SecretShowCardView | null>('secret_show_card', [cardId]),
    secretShowReveal: (cardId, field, purpose) => call<SecretShowReveal>('secret_show_reveal', [cardId, field, purpose]),
    getSecretUxSettings: () => call<SecretUxSettings>('get_secret_ux_settings', []),
    setSecretUxSetting: (key, value) => call<null>('set_secret_ux_setting', [key, value]),
    resolveApprovalBatch: (decisions, sessionAllow) => call<ApprovalBatchResult>('resolve_approval_batch', [decisions, sessionAllow]),
  }
}

/** Connected engine's secret-show / batch-approval RPC wrapper (`null` while disconnected or in isolated tests). */
export function useSecretShowApi(): SecretShowApi | null {
  const client = useConnection((s) => s.client)
  return useMemo(() => (client ? secretShowApi(client) : null), [client])
}

/** Whether the connected engine advertises a secret-show / batch method (or runs in legacy mode). */
export function useSecretShowMethod(method: SecretShowMethod): boolean {
  return useConnection(
    (s) => s.discovery.phase === 'legacy' || supports(s.discovery, { methods: [method as unknown as keyof MethodMap] }),
  )
}

/** True when an engine lacks one of the new RPC methods (discovery mismatch or JSON-RPC -32601). */
export const isSecretShowUnsupported = (e: unknown): boolean =>
  e instanceof UnsupportedCapability || (e instanceof RpcError && e.code === -32601)

/** Query `secrets.ux` settings with safe defaults. Only fetches non-secret settings (never secret values). */
export function useSecretUxSettings(): { settings: SecretUxSettings; loaded: boolean; isPending: boolean } {
  const api = useSecretShowApi()
  const can = useSecretShowMethod('get_secret_ux_settings')
  const q = useQuery({
    enabled: can && api !== null,
    queryKey: queryKeys.secretUxSettings,
    queryFn: () => api!.getSecretUxSettings(),
    retry: false,
  })
  return {
    settings: q.data ?? SECRET_UX_DEFAULTS,
    loaded: q.data !== undefined,
    isPending: q.isPending,
  }
}

/** Receipt marker emitted by `secret_show` tool output: `[secret_show:<card-uuid>]`. */
const RECEIPT_RE = /\[secret_show:([0-9a-fA-F-]+)\]/

/** Extract the card id from `secret_show`'s non-secret text receipt, or `null` if absent. */
export function parseSecretShowReceipt(output: string): string | null {
  const m = RECEIPT_RE.exec(output)
  return m?.[1] ?? null
}
