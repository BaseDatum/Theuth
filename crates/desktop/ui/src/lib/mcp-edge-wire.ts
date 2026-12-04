// 237: Hand-written wire types, RPC wrapper & status hook for theuth MCP server over the public share edge.
// Narrow and self-contained so regenerated OpenRPC bindings can replace the types here cleanly.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useMemo } from 'react'
import type { MethodMap } from '@/rpc/bindings/client'
import { RpcError, type RpcClient } from '@/rpc/client'
import { supports, UnsupportedCapability } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'

export type McpEdgeState = 'off' | 'pending' | 'live' | 'offline'

export const MCP_EDGE_EXPIRIES = ['1h', '8h', '24h', '7d'] as const
export type McpEdgeExpiry = (typeof MCP_EDGE_EXPIRIES)[number]

export interface McpEdgeStatus {
  state: McpEdgeState
  host: string | null            // "mcp.sky.tun.zip"
  url: string | null             // "https://mcp.sky.tun.zip/mcp"
  engine: string | null          // hosting engine id
  share_id: string | null
  expires_ms: number | null      // unix ms; null when off or not live yet
  live_ms: number | null
  token_preview: string | null   // "thmcp_a1b2…" — never the full token
  last_call_ms: number | null    // newest audit line with transport "edge"
  sharing_enabled: boolean       // share_settings enabled
  edge_configured: boolean       // an edge is chosen
}

export interface McpEdgeEnabled {
  status: McpEdgeStatus
  token: string
}

export interface McpEdgeToken {
  token: string
  token_preview: string
}

export const MCP_EDGE_METHODS = [
  'mcp_edge_status',
  'mcp_edge_enable',
  'mcp_edge_disable',
  'mcp_edge_rotate_token',
  'mcp_edge_reveal_token',
] as const

export type McpEdgeMethod = (typeof MCP_EDGE_METHODS)[number]

export const MCP_EDGE_QUERY_KEY = ['mcp-edge-status'] as const
export const MCP_EDGE_LIVE_POLL_MS = 30_000

/** Typed RPC wrapper over the raw `RpcClient.call`, using exact design 237 positional params. */
export interface McpEdgeApi {
  status(): Promise<McpEdgeStatus>
  enable(expiry: McpEdgeExpiry | null, name?: string | null): Promise<McpEdgeEnabled>
  disable(): Promise<McpEdgeStatus>
  rotate(): Promise<McpEdgeToken>
  reveal(): Promise<McpEdgeToken>
}

export function mcpEdgeApi(client: Pick<RpcClient, 'call'>): McpEdgeApi {
  const call = <T>(method: McpEdgeMethod, params: unknown[]) => client.call<T>(method, params)
  return {
    status: () => call<McpEdgeStatus>('mcp_edge_status', []),
    enable: (expiry, name = null) => call<McpEdgeEnabled>('mcp_edge_enable', [expiry, name ?? null]),
    disable: () => call<McpEdgeStatus>('mcp_edge_disable', []),
    rotate: () => call<McpEdgeToken>('mcp_edge_rotate_token', []),
    reveal: () => call<McpEdgeToken>('mcp_edge_reveal_token', []),
  }
}

/** Connected engine's MCP-over-edge RPC wrapper (`null` while disconnected or in isolated tests). */
export function useMcpEdgeApi(): McpEdgeApi | null {
  const client = useConnection((s) => s.client)
  return useMemo(() => (client ? mcpEdgeApi(client) : null), [client])
}

/** Whether the connected engine advertises a given `mcp_edge_*` method (or runs in legacy mode). */
export function useMcpEdgeMethod(method: McpEdgeMethod = 'mcp_edge_status'): boolean {
  return useConnection(
    (s) => s.discovery.phase === 'legacy' || supports(s.discovery, { methods: [method as unknown as keyof MethodMap] }),
  )
}

/** True when an engine lacks the `mcp_edge_*` RPC methods (discovery mismatch or JSON-RPC -32601). */
export const isMcpEdgeUnsupported = (e: unknown): boolean =>
  e instanceof UnsupportedCapability || (e instanceof RpcError && e.code === -32601)

/**
 * Query `mcp_edge_status`, refetch on `share.changed@1` (for `source === "mcp"`) and `share.status@1`,
 * and poll every 30 s while `state === "live"` so expiry and `last_call_ms` stay fresh.
 */
export function useMcpEdgeStatus() {
  const api = useMcpEdgeApi()
  const supported = useMcpEdgeMethod('mcp_edge_status')
  const qc = useQueryClient()
  const enabled = supported && api !== null

  const query = useQuery({
    queryKey: MCP_EDGE_QUERY_KEY,
    queryFn: () => api!.status(),
    enabled,
    retry: false,
    refetchInterval: (q) => (q.state.data?.state === 'live' ? MCP_EDGE_LIVE_POLL_MS : false),
  })

  useEffect(() => {
    if (!enabled) return
    const offChanged = onTopic('share.changed@1', (e) => {
      if ((e.share.source as unknown) === 'mcp') {
        void qc.invalidateQueries({ queryKey: MCP_EDGE_QUERY_KEY })
      }
    })
    const offStatus = onTopic('share.status@1', () => {
      void qc.invalidateQueries({ queryKey: MCP_EDGE_QUERY_KEY })
    })
    return () => {
      offChanged()
      offStatus()
    }
  }, [enabled, qc])

  return { supported, api, query }
}

/** Human-readable status word for `McpEdgeState`. */
export function mcpEdgeStateLabel(state: McpEdgeState): string {
  switch (state) {
    case 'live':
      return 'Live'
    case 'pending':
      return 'Waiting for certificate…'
    case 'offline':
      return 'Offline — reconnecting'
    case 'off':
      return 'Off'
  }
}
