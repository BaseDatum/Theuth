// 237: Settings › Tools › Serve over MCP — "Expose over the edge" section.
// SECURITY: Revealed security codes live strictly in local component state, auto-hide after 20 s,
// clear immediately on unmount or disable/rotate, and never enter TanStack Query cache or Zustand stores.

import { useQueryClient } from '@tanstack/react-query'
import { useRouter } from '@tanstack/react-router'
import { Check, Copy, Eye, EyeOff, RotateCw } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useShareError } from '@/components/settings/Sharing'
import { Empty, Row, Section, errorText, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import {
  MCP_EDGE_CLIENTS,
  MCP_EDGE_CLIENT_LABEL,
  type McpEdgeClient,
  maskEdgeToken,
  mcpEdgeConfig,
  mcpEdgePreviewConfig,
} from '@/lib/mcp-config'
import {
  MCP_EDGE_EXPIRIES,
  MCP_EDGE_QUERY_KEY,
  type McpEdgeExpiry,
  type McpEdgeState,
  type McpEdgeStatus,
  isMcpEdgeUnsupported,
  mcpEdgeStateLabel,
  useMcpEdgeStatus,
} from '@/lib/mcp-edge-wire'
import { notify as toast } from '@/lib/notify'
import { copySecret } from '@/lib/secret-clipboard'
import { cn } from '@/lib/utils'
import { timeLeft } from '@/store/public-shares'

/** Auto-hide delay for a revealed security code. */
export const REVEAL_HIDE_MS = 20_000
const TICK_MS = 15_000

/** Format `last_call_ms` as `"last call just now"`, `"last call 5 min ago"`, etc.; `null` when never called. */
export function formatLastCall(lastCallMs: number | null, now = Date.now()): string | null {
  if (lastCallMs === null) return null
  const diff = Math.max(0, now - lastCallMs)
  if (diff < 60_000) return 'last call just now'
  if (diff < 3_600_000) return `last call ${Math.floor(diff / 60_000)} min ago`
  if (diff < 86_400_000) return `last call ${Math.floor(diff / 3_600_000)} h ago`
  return `last call ${Math.floor(diff / 86_400_000)} d ago`
}

/** Status dot matching the edge MCP lifecycle (`live` green, `pending` amber, `offline` red, `off` muted). */
export function EdgeStatusDot({ state }: { state: McpEdgeState }) {
  const color =
    state === 'live'
      ? 'bg-success'
      : state === 'pending'
        ? 'bg-[var(--share-amber)]'
        : state === 'offline'
          ? 'bg-danger'
          : 'bg-fg-tertiary/40'
  return <span data-mcp-edge-dot={state} aria-hidden className={cn('inline-block size-2 shrink-0 rounded-full', color)} />
}

function useTick(active: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!active) return
    setNow(Date.now())
    const id = window.setInterval(() => setNow(Date.now()), TICK_MS)
    return () => window.clearInterval(id)
  }, [active])
  return now
}

export function McpEdgeSection() {
  const { supported, api, query } = useMcpEdgeStatus()
  const qc = useQueryClient()
  const router = useRouter({ warn: false })
  const shareError = useShareError()

  const [expiry, setExpiry] = useState<McpEdgeExpiry>('8h')
  const [client, setClient] = useState<McpEdgeClient>('claude-code')
  // Security code lives ONLY in local component state — never in stores, query cache, or storage.
  const [revealedToken, setRevealedToken] = useState<string | null>(null)
  const [freshToken, setFreshToken] = useState(false)
  const [busyReveal, setBusyReveal] = useState(false)
  const [busyCopyCode, setBusyCopyCode] = useState(false)
  const [busyCopySetup, setBusyCopySetup] = useState(false)
  const [copiedKey, setCopiedKey] = useState<'url' | 'code' | 'setup' | null>(null)

  const mountedRef = useRef(true)
  const revealGenRef = useRef(0)
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const clearReveal = useCallback(() => {
    revealGenRef.current += 1
    clearTimeout(hideTimerRef.current)
    hideTimerRef.current = undefined
    setRevealedToken(null)
    setFreshToken(false)
  }, [])

  const showTokenBriefly = useCallback((token: string, isFresh: boolean) => {
    clearTimeout(hideTimerRef.current)
    setRevealedToken(token)
    setFreshToken(isFresh)
    hideTimerRef.current = setTimeout(() => {
      if (mountedRef.current) {
        setRevealedToken(null)
        setFreshToken(false)
      }
      hideTimerRef.current = undefined
    }, REVEAL_HIDE_MS)
  }, [])

  const flashCopied = useCallback((key: 'url' | 'code' | 'setup') => {
    clearTimeout(copiedTimerRef.current)
    setCopiedKey(key)
    copiedTimerRef.current = setTimeout(() => {
      if (mountedRef.current) setCopiedKey(null)
      copiedTimerRef.current = undefined
    }, 1800)
  }, [])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      revealGenRef.current += 1
      clearTimeout(hideTimerRef.current)
      clearTimeout(copiedTimerRef.current)
      setRevealedToken(null)
      setFreshToken(false)
    }
  }, [])

  const state = query.data?.state
  useEffect(() => {
    if (state === 'off') clearReveal()
  }, [state, clearReveal])

  const now = useTick(state !== undefined && state !== 'off')

  const enable = useAction(
    async (exp: McpEdgeExpiry): Promise<McpEdgeStatus> => {
      if (!api) throw new Error('not connected')
      const res = await api.enable(exp, null)
      if (mountedRef.current) showTokenBriefly(res.token, true)
      return res.status
    },
    {
      keys: [MCP_EDGE_QUERY_KEY],
      onSuccess: (status) => {
        qc.setQueryData<McpEdgeStatus>(MCP_EDGE_QUERY_KEY, status)
      },
      onError: shareError,
    },
  )

  const disable = useAction(
    () => {
      if (!api) return Promise.reject(new Error('not connected'))
      return api.disable()
    },
    {
      keys: [MCP_EDGE_QUERY_KEY],
      onSuccess: (next) => {
        clearReveal()
        qc.setQueryData<McpEdgeStatus>(MCP_EDGE_QUERY_KEY, next)
        toast.message('Public MCP server turned off')
      },
    },
  )

  const rotate = useAction(
    async (): Promise<{ token_preview: string }> => {
      if (!api) throw new Error('not connected')
      const res = await api.rotate()
      return { token_preview: res.token_preview }
    },
    {
      keys: [MCP_EDGE_QUERY_KEY],
      onSuccess: (res) => {
        clearReveal()
        qc.setQueryData<McpEdgeStatus>(MCP_EDGE_QUERY_KEY, (prev) =>
          prev ? { ...prev, token_preview: res.token_preview } : prev,
        )
        toast.success('New code — connected clients were signed out')
      },
    },
  )

  if (!supported || (query.isError && isMcpEdgeUnsupported(query.error))) return null

  if (query.isError) {
    return (
      <Section title="Expose over the edge">
        <Empty>{errorText(query.error)}</Empty>
      </Section>
    )
  }

  const s = query.data
  if (!s) {
    return (
      <Section title="Expose over the edge">
        <Empty>Loading…</Empty>
      </Section>
    )
  }

  const goToPublicShares = () => {
    void router?.navigate({ to: '/settings/$tab', params: { tab: 'sharing' } })
  }

  const onRevealToggle = async () => {
    if (revealedToken !== null) {
      clearReveal()
      return
    }
    if (!api || busyReveal) return
    const gen = revealGenRef.current
    setBusyReveal(true)
    try {
      const res = await api.reveal()
      if (!mountedRef.current || revealGenRef.current !== gen) return
      showTokenBriefly(res.token, false)
    } catch (e) {
      if (mountedRef.current && revealGenRef.current === gen) toast.error(errorText(e))
    } finally {
      if (mountedRef.current) setBusyReveal(false)
    }
  }

  const onCopyCode = async () => {
    if (!api || busyCopyCode) return
    setBusyCopyCode(true)
    try {
      const token = revealedToken ?? (await api.reveal()).token
      await copySecret(token)
      if (!mountedRef.current) return
      flashCopied('code')
      toast.success('Security code copied — clipboard clears in 60 s')
    } catch (e) {
      if (mountedRef.current) toast.error(errorText(e))
    } finally {
      if (mountedRef.current) setBusyCopyCode(false)
    }
  }

  const publicUrl = s.url ?? (s.host ? `https://${s.host}/mcp` : null)

  const onCopyUrl = async () => {
    if (!publicUrl) return
    try {
      await navigator.clipboard.writeText(publicUrl)
      if (!mountedRef.current) return
      flashCopied('url')
      toast.success('Public URL copied')
    } catch (e) {
      if (mountedRef.current) toast.error(errorText(e))
    }
  }

  const onCopySetup = async () => {
    if (!api || !publicUrl || busyCopySetup) return
    setBusyCopySetup(true)
    try {
      const res = await api.reveal()
      const snippet = mcpEdgeConfig(client, publicUrl, res.token)
      await copySecret(snippet)
      if (!mountedRef.current) return
      flashCopied('setup')
      toast.success(`Copied ${MCP_EDGE_CLIENT_LABEL[client]} setup — clipboard clears in 60 s`)
    } catch (e) {
      if (mountedRef.current) toast.error(errorText(e))
    } finally {
      if (mountedRef.current) setBusyCopySetup(false)
    }
  }

  if (s.state === 'off') {
    const canExpose = s.sharing_enabled && s.edge_configured
    const prerequisiteHint = !s.sharing_enabled && !s.edge_configured
      ? 'Public sharing is off and no sharing edge is configured yet.'
      : !s.sharing_enabled
        ? 'Public sharing is off on this machine.'
        : !s.edge_configured
          ? 'No sharing edge is configured yet.'
          : null

    return (
      <Section title="Expose over the edge">
        <Row
          label="Public MCP access"
          description="Reach theuth's tools from any MCP client, anywhere, with a security code."
          wide
        >
          <div className="flex w-full flex-col gap-3">
            <div className="flex flex-wrap items-center gap-2">
              <ToggleGroup
                type="single"
                variant="outline"
                size="sm"
                value={expiry}
                aria-label="Exposure duration"
                disabled={enable.isPending}
                onValueChange={(v) => {
                  if (v) setExpiry(v as McpEdgeExpiry)
                }}
              >
                {MCP_EDGE_EXPIRIES.map((exp) => (
                  <ToggleGroupItem key={exp} value={exp}>
                    {exp}
                  </ToggleGroupItem>
                ))}
              </ToggleGroup>
              <Button
                size="sm"
                disabled={enable.isPending || !canExpose}
                onClick={() => enable.mutate(expiry)}
              >
                {enable.isPending ? 'Exposing…' : 'Expose over the edge'}
              </Button>
            </div>
            {prerequisiteHint && (
              <div
                data-mcp-edge-prereq=""
                className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border-subtle bg-layer-1 px-3 py-2 text-[13px] text-fg-secondary"
              >
                <span>{prerequisiteHint} Turn it on in Settings › Sharing › Public shares.</span>
                <Button size="sm" variant="outline" onClick={goToPublicShares}>
                  Open Public shares
                </Button>
              </div>
            )}
          </div>
        </Row>
      </Section>
    )
  }

  const left = timeLeft(s.expires_ms, now)
  const lastCall = formatLastCall(s.last_call_ms, now)
  const metaParts = [
    left ? (left === 'expired' ? 'expired' : `${left} left`) : null,
    lastCall ?? (s.state === 'live' ? 'no calls yet' : null),
  ].filter(Boolean)

  return (
    <Section title="Expose over the edge">
      <Row
        label="Public MCP access"
        description={
          <span data-mcp-edge-status={s.state} className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
            <span className="inline-flex items-center gap-1.5">
              <EdgeStatusDot state={s.state} />
              <span>{mcpEdgeStateLabel(s.state)}</span>
            </span>
            {metaParts.map((part) => (
              <span key={part} className="tabular-nums">
                · {part}
              </span>
            ))}
          </span>
        }
      >
        <Button
          size="sm"
          variant="destructive"
          disabled={disable.isPending}
          onClick={() => disable.mutate(undefined)}
        >
          {disable.isPending ? 'Turning off…' : 'Turn off'}
        </Button>
      </Row>

      {publicUrl && (
        <Row label="Public URL" wide>
          <code
            data-mcp-edge-url=""
            className="min-w-0 flex-1 truncate rounded-md border border-border-subtle bg-layer-1 px-2.5 py-1.5 font-mono text-xs text-foreground select-all"
          >
            {publicUrl}
          </code>
          <Button size="sm" variant="outline" aria-label="Copy public URL" onClick={() => void onCopyUrl()}>
            {copiedKey === 'url' ? <Check className="size-3.5 text-success" /> : <Copy className="size-3.5" />}
            {copiedKey === 'url' ? 'Copied' : 'Copy'}
          </Button>
        </Row>
      )}

      <Row
        label="Security code"
        description="Sent as Authorization: Bearer on every request. Rotating signs out connected clients immediately."
        wide
      >
        <div className="flex w-full flex-col gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <code
              data-mcp-edge-token=""
              data-revealed={revealedToken !== null ? 'true' : undefined}
              className="min-w-0 flex-1 truncate rounded-md border border-border-subtle bg-layer-1 px-2.5 py-1.5 font-mono text-xs text-foreground select-all"
            >
              {revealedToken ?? maskEdgeToken(s.token_preview)}
            </code>
            <Button
              size="sm"
              variant="outline"
              disabled={busyReveal}
              onClick={() => void onRevealToggle()}
            >
              {revealedToken !== null ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
              {revealedToken !== null ? 'Hide' : busyReveal ? 'Revealing…' : 'Reveal'}
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={busyCopyCode}
              aria-label="Copy security code"
              onClick={() => void onCopyCode()}
            >
              {copiedKey === 'code' ? <Check className="size-3.5 text-success" /> : <Copy className="size-3.5" />}
              {copiedKey === 'code' ? 'Copied' : 'Copy'}
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={rotate.isPending}
              onClick={() => rotate.mutate(undefined)}
            >
              <RotateCw className={cn('size-3.5', rotate.isPending && 'animate-spin')} />
              Rotate
            </Button>
          </div>
          {revealedToken !== null && freshToken && (
            <p data-mcp-edge-fresh-hint="" className="text-xs text-fg-secondary">
              Copy it now — you can reveal it again here later.
            </p>
          )}
        </div>
      </Row>

      {publicUrl && (
        <Row
          label="Client setup"
          description="Preview keeps your security code masked. Copy setup fetches the full code and clears your clipboard after 60 s."
          wide
        >
          <div className="flex w-full flex-col gap-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <ToggleGroup
                type="single"
                variant="outline"
                size="sm"
                value={client}
                aria-label="MCP edge client"
                onValueChange={(v) => {
                  if (v) setClient(v as McpEdgeClient)
                }}
              >
                {MCP_EDGE_CLIENTS.map((c) => (
                  <ToggleGroupItem key={c} value={c}>
                    {MCP_EDGE_CLIENT_LABEL[c]}
                  </ToggleGroupItem>
                ))}
              </ToggleGroup>
              <Button
                size="sm"
                disabled={busyCopySetup}
                onClick={() => void onCopySetup()}
              >
                {copiedKey === 'setup' ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
                {copiedKey === 'setup' ? 'Copied' : busyCopySetup ? 'Copying…' : 'Copy setup'}
              </Button>
            </div>
            <pre
              data-mcp-edge-preview=""
              className="w-full overflow-x-auto rounded-md border border-border-subtle bg-layer-1 px-3 py-2.5 font-mono text-xs leading-relaxed text-fg-secondary"
            >
              <code>{mcpEdgePreviewConfig(client, publicUrl, s.token_preview)}</code>
            </pre>
          </div>
        </Row>
      )}
    </Section>
  )
}
