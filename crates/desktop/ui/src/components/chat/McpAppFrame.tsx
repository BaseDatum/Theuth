/**
 * Design 246 §3–§4 & §9 Q1/Q4: sandboxed interactive frame for an MCP App (`ui://`) view.
 *
 * Rendering paths:
 * - Tauri (desktop + iOS/iPad): `page_put(key, html, { kind: "mcp_app", csp })` served over
 *   `theuth-page` with Rust-validated HTTP `Content-Security-Policy` headers inside
 *   `<iframe sandbox="allow-scripts allow-forms" allow="" />`.
 * - Web (`!isTauri()`, relay-served): SEP-1865 double-iframe proxy on the relay's distinct
 *   sandbox origin (`<sandbox-origin>/mcp-sandbox.html`, `sandbox-proxy-ready` →
 *   `sandbox-resource-ready`), falling back to single-iframe `srcdoc` + `<meta>` CSP only
 *   in local `vite dev` without a second origin.
 * - Mobile / constrained devices: wrapped in `page-weight.ts` (`mountPolicy`, `constrainedDevice`,
 *   `useNear`) to guard against WKWebView jetsam.
 */

import { Globe, Maximize2, Minimize2, Shield, ShieldOff, X } from 'lucide-react'
import { useCallback, useContext, useEffect, useId, useMemo, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { SafeChrome } from '@/components/ui/safe-chrome'
import {
  type DisplayMode,
  HANDSHAKE_TIMEOUT_MS,
  type McpAppBridge,
  type McpAppResourceResultPayload,
  type McpAppToolResultPayload,
  createMcpAppBridge,
  injectMetaCsp,
  repairPartialToolArgs,
} from '@/lib/mcp-app-bridge'
import { MeasuredContext, recall, remember } from '@/lib/measured'
import { openLink } from '@/lib/open-link'
import { type PageTheme, useHtmlPageTheme } from '@/lib/page-theme'
import { constrainedDevice, describeWeight, isHeavy, mountPolicy, pageWeight } from '@/lib/page-weight'
import { type McpAppCsp, pageDrop, pagePut } from '@/lib/pages'
import { isIos } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import { isTauri } from '@/lib/tauri'
import { cn } from '@/lib/utils'
import type { McpAppView } from '@/rpc/bindings/method.mcp_2dserver.output'
import { useScopedDisclosure } from './disclosure'
import { MAX_HEIGHT, RESERVE, frameHeight, scrollParent } from './HtmlPage'

/** Last height reported per `callId`, so remounts start at the measured height instead of RESERVE. */
const reported = new Map<string, number>()

let cachedSandboxOrigin: Promise<string | null> | null = null

/** Discover the relay's distinct sandbox origin (once per browser session); `null` in local vite dev. */
export function resolveWebSandboxOrigin(): Promise<string | null> {
  if (cachedSandboxOrigin) return cachedSandboxOrigin
  const envOrigin = (import.meta.env?.VITE_MCP_SANDBOX_ORIGIN as string | undefined)?.trim()
  if (envOrigin && /^https?:\/\//i.test(envOrigin)) {
    cachedSandboxOrigin = Promise.resolve(envOrigin.replace(/\/+$/, ''))
    return cachedSandboxOrigin
  }
  if (typeof window === 'undefined' || typeof fetch !== 'function' || isTauri()) {
    cachedSandboxOrigin = Promise.resolve(null)
    return cachedSandboxOrigin
  }
  cachedSandboxOrigin = fetch('/mcp-sandbox-origin', { credentials: 'omit' })
    .then(async (res) => {
      if (!res.ok) return null
      const json: unknown = await res.json()
      const origin =
        json && typeof json === 'object' && typeof (json as { origin?: unknown }).origin === 'string'
          ? (json as { origin: string }).origin.trim().replace(/\/+$/, '')
          : null
      if (!origin || !/^https?:\/\//i.test(origin)) return null
      // Ensure it is truly a distinct origin from the chat page.
      try {
        if (new URL(origin).origin === window.location.origin) return null
      } catch {
        return null
      }
      return origin
    })
    .catch(() => null)
  return cachedSandboxOrigin
}

/** Reset cached sandbox origin (for unit tests). */
export function resetWebSandboxOriginCache(): void {
  cachedSandboxOrigin = null
}

function useNear(ref: { current: HTMLElement | null }, enabled: boolean): boolean {
  const [near, setNear] = useState(() => !enabled || typeof IntersectionObserver === 'undefined')
  useEffect(() => {
    const el = ref.current
    if (!enabled || !el || typeof IntersectionObserver === 'undefined') return setNear(true)
    const io = new IntersectionObserver((es) => setNear(es.some((e) => e.isIntersecting)), {
      root: scrollParent(el),
      rootMargin: '100% 0px',
    })
    io.observe(el)
    return () => io.disconnect()
  }, [ref, enabled])
  return near
}

function domainHostLabel(origin: string): string {
  return origin.replace(/^https?:\/\/|^wss:\/\//i, '')
}

function argsAsRecord(args: unknown): Record<string, unknown> {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    return args as Record<string, unknown>
  }
  return {}
}

export type McpAppViewData = {
  server: string
  remoteTool: string
  resourceUri: string
  html: string
  htmlSha256: string
  csp: McpAppCsp
  declaredDomains: string[]
  strictOffline: boolean
  prefersBorder?: boolean | null
  content: unknown
  structuredContent?: unknown
  meta?: unknown
  isError: boolean
}

function fromWireView(v: McpAppView): McpAppViewData {
  return {
    server: v.server,
    remoteTool: v.remoteTool,
    resourceUri: v.resourceUri,
    html: v.html,
    htmlSha256: v.htmlSha256,
    csp: {
      connectDomains: v.csp.connectDomains ?? [],
      resourceDomains: v.csp.resourceDomains ?? [],
      frameDomains: v.csp.frameDomains ?? [],
      baseUriDomains: v.csp.baseUriDomains ?? [],
    },
    declaredDomains: v.declaredDomains ?? [],
    strictOffline: v.strictOffline,
    prefersBorder: v.prefersBorder,
    content: v.content,
    structuredContent: v.structuredContent,
    meta: v.meta,
    isError: v.isError,
  }
}

export function McpAppFrame({
  session,
  callId,
  toolName,
  args,
  partialArgsJson,
  cancelledReason,
  server,
  prefersBorderHint,
  prefetchedView,
  onCallTool,
  onReadResource,
  onUnavailable,
  handshakeTimeoutMs = HANDSHAKE_TIMEOUT_MS,
  className,
}: {
  session: string
  callId: string
  toolName: string
  args: unknown
  partialArgsJson?: string
  cancelledReason?: string
  server: string
  prefersBorderHint?: boolean | null
  /** Optional preloaded view (used by fixtures and tests). */
  prefetchedView?: McpAppViewData
  /** Optional override for `tools/call` (used by fixtures and tests). */
  onCallTool?: (name: string, toolArgs: Record<string, unknown>) => Promise<McpAppToolResultPayload>
  /** Optional override for `resources/read` (used by fixtures and tests). */
  onReadResource?: (uri: string) => Promise<McpAppResourceResultPayload>
  /** Invoked when view fetch fails or handshake times out, so parent can render fallback UI. */
  onUnavailable?: (reason: string) => void
  /** Override 10 s handshake timeout (tests). */
  handshakeTimeoutMs?: number
  className?: string
}) {
  const api = useApi()
  const apiRef = useRef(api)
  apiRef.current = api
  const argsRef = useRef(args)
  argsRef.current = args
  const prefetchedViewRef = useRef(prefetchedView)
  prefetchedViewRef.current = prefetchedView
  const theme = useHtmlPageTheme()
  const instanceId = useId()
  const box = useRef<HTMLDivElement>(null)
  const frame = useRef<HTMLIFrameElement>(null)
  const bridgeRef = useRef<McpAppBridge | null>(null)
  const themeRef = useRef<PageTheme>(theme)
  themeRef.current = theme

  const measured = useContext(MeasuredContext)
  const measuredRef = useRef(measured)
  measuredRef.current = measured

  const recalled = useCallback(() => {
    const m = measuredRef.current
    return reported.get(callId) ?? (m ? recall(m.session, m.width, `mcp-app:${callId}`) : undefined) ?? null
  }, [callId])

  const [view, setView] = useState<McpAppViewData | null>(prefetchedView ?? null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [src, setSrc] = useState<{ url?: string; doc?: string; proxy?: boolean } | null>(null)
  const [ready, setReady] = useState(false)
  const [displayMode, setDisplayMode] = useState<DisplayMode>('inline')
  const displayModeRef = useRef<DisplayMode>(displayMode)
  displayModeRef.current = displayMode
  const [report, setReport] = useState<number | null>(recalled)
  const [errors, setErrors] = useState<string[]>([])
  const [showErrors, setShowErrors] = useScopedDisclosure(`mcp-app-errors|${callId}`)
  const [showDomains, setShowDomains] = useScopedDisclosure(`mcp-app-domains|${callId}`)

  // Constrained device protection (`page-weight.ts`).
  const [constrained] = useState(constrainedDevice)
  const weight = useMemo(() => (view?.html ? pageWeight(view.html) : null), [view?.html])
  const [armed, setArmed] = useState(false)
  const near = useNear(box, constrained)
  const mount = mountPolicy({ constrained, heavy: weight !== null && isHeavy(weight), armed, near })
  const activeView = mount === 'frame' ? view : null

  const onUnavailableRef = useRef(onUnavailable)
  onUnavailableRef.current = onUnavailable
  const onCallToolRef = useRef(onCallTool)
  onCallToolRef.current = onCallTool
  const onReadResourceRef = useRef(onReadResource)
  onReadResourceRef.current = onReadResource

  // Load persisted HTML + CSP + result snapshot via `mcp_app_get_view`.
  const prefetchedKey = prefetchedView?.htmlSha256 ?? null
  useEffect(() => {
    if (prefetchedViewRef.current) {
      setView(prefetchedViewRef.current)
      setLoadError(null)
      return
    }
    let live = true
    setView(null)
    setLoadError(null)
    apiRef.current
      .mcp_app_get_view(session, callId)
      .then(
        (v) => {
          if (!live) return
          setView(fromWireView(v))
        },
        (err: unknown) => {
          if (!live) return
          const msg = err instanceof Error ? err.message : String(err)
          setLoadError(msg)
          onUnavailableRef.current?.(msg)
        },
      )
    return () => {
      live = false
    }
  }, [session, callId, prefetchedKey])

  // Prepare iframe source: Tauri `theuth-page` scheme, relay double-iframe sandbox proxy, or vite dev `srcdoc`.
  useEffect(() => {
    setSrc(null)
    setReady(false)
    setReport(recalled())
    setErrors([])
    if (!activeView) return

    let live = true
    if (isTauri()) {
      const key = `mcp-app:${callId}${instanceId}`
      pagePut(key, activeView.html, { kind: 'mcp_app', csp: activeView.csp }).then(
        (url) => live && setSrc({ url }),
        (err: unknown) => {
          if (!live) return
          const msg = err instanceof Error ? err.message : String(err)
          setLoadError(msg)
          onUnavailableRef.current?.(msg)
        },
      )
      return () => {
        live = false
        pageDrop(key).catch(() => {})
      }
    }

    void resolveWebSandboxOrigin().then((sandboxOrigin) => {
      if (!live) return
      if (sandboxOrigin) {
        setSrc({ url: `${sandboxOrigin}/mcp-sandbox.html`, proxy: true })
      } else {
        // Local vite dev fallback without a separate sandbox origin.
        setSrc({ doc: injectMetaCsp(activeView.html, activeView.csp) })
      }
    })
    return () => {
      live = false
    }
  }, [activeView, callId, instanceId, recalled])

  // Wire SEP-1865 JSON-RPC postMessage bridge, 10 s handshake timer, and 500 ms teardown.
  useEffect(() => {
    if (!activeView || !src) return

    const platform: 'desktop' | 'web' | 'mobile' = isTauri() ? (isIos() ? 'mobile' : 'desktop') : 'web'
    // React 19 clears `frame.current` before `useEffect` cleanups run; remember the live
    // `contentWindow` so `ui/resource-teardown` still reaches the iframe on unmount.
    let cachedWindow: { postMessage: (message: unknown, targetOrigin: string) => void } | null =
      frame.current?.contentWindow ?? null
    const getTargetWindow = () => {
      const live = frame.current?.contentWindow
      if (live) cachedWindow = live
      return live ?? cachedWindow
    }
    const bridge = createMcpAppBridge({
      callId,
      toolName: activeView.remoteTool || toolName,
      csp: activeView.csp,
      getTargetWindow,
      getTheme: () => themeRef.current,
      getDisplayMode: () => displayModeRef.current,
      getContainerDimensions: () => ({
        width: Math.round(box.current?.clientWidth || 720),
        maxHeight: displayModeRef.current === 'fullscreen' ? undefined : MAX_HEIGHT,
      }),
      platform,
      isFocused: () => document.activeElement === frame.current,
      hasUserActivation: () => navigator.userActivation?.isActive !== false,
      onSandboxProxyReady: () => {
        bridge.sendSandboxResourceReady(activeView.html, activeView.csp)
      },
      onInitialized: () => {
        setReady(true)
      },
      onHeight: (h) => {
        reported.set(callId, h)
        const m = measuredRef.current
        if (m) remember(m.session, m.width, `mcp-app:${callId}`, h)
        setReport(h)
      },
      onDisplayMode: (mode) => setDisplayMode(mode),
      onOpenLink: (url) => void openLink(url),
      onError: (line) => setErrors((prev) => (prev.length < 20 ? [...prev, line] : prev)),
      callTool: async (name, toolArgs) => {
        if (onCallToolRef.current) return onCallToolRef.current(name, toolArgs)
        const res = await apiRef.current.mcp_app_call_tool(session, callId, name, toolArgs)
        return {
          content: res.content,
          ...(res.structuredContent !== undefined ? { structuredContent: res.structuredContent } : {}),
          ...(res._meta !== undefined ? { _meta: res._meta } : {}),
          isError: res.isError,
        }
      },
      readResource: async (uri) => {
        if (onReadResourceRef.current) return onReadResourceRef.current(uri)
        const res = await apiRef.current.mcp_app_read_resource(session, callId, uri)
        return { contents: res.contents }
      },
    })
    bridgeRef.current = bridge

    // Queue tool-input and tool-result; delivered as soon as `ui/notifications/initialized` arrives.
    bridge.sendToolInput(argsAsRecord(argsRef.current))
    bridge.sendToolResult({
      content: activeView.content,
      ...(activeView.structuredContent !== undefined ? { structuredContent: activeView.structuredContent } : {}),
      ...(activeView.meta !== undefined ? { _meta: activeView.meta } : {}),
      isError: activeView.isError,
    })

    const onMessage = (ev: MessageEvent) => bridge.handleMessage(ev)
    window.addEventListener('message', onMessage)

    const handshakeTimer = setTimeout(() => {
      if (!bridge.hasSeenInitialize()) {
        const reason = 'view did not initialize within 10s'
        setLoadError(reason)
        onUnavailableRef.current?.(reason)
      }
    }, handshakeTimeoutMs)

    return () => {
      clearTimeout(handshakeTimer)
      void bridge.teardown().finally(() => {
        window.removeEventListener('message', onMessage)
      })
      bridgeRef.current = null
    }
  }, [activeView, src, session, callId, toolName, handshakeTimeoutMs])

  // Stream partial arguments if provided before completion.
  useEffect(() => {
    if (!partialArgsJson || !bridgeRef.current) return
    const repaired = repairPartialToolArgs(partialArgsJson)
    if (repaired) bridgeRef.current.sendToolInputPartial(repaired)
  }, [partialArgsJson])

  // Notify view if the tool call was cancelled.
  useEffect(() => {
    if (cancelledReason && bridgeRef.current) {
      bridgeRef.current.sendToolCancelled(cancelledReason)
    }
  }, [cancelledReason])

  // Propagate live theme & display mode flips to the view.
  useEffect(() => {
    if (ready) {
      bridgeRef.current?.sendHostContextChanged({
        theme: theme.appearance,
        displayMode,
      })
    }
  }, [ready, theme, displayMode])

  // Propagate container width resizes to the view.
  useEffect(() => {
    const el = box.current
    if (!ready || !el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(() => {
      bridgeRef.current?.sendHostContextChanged({
        containerDimensions: {
          width: Math.round(el.clientWidth || 720),
          maxHeight: displayModeRef.current === 'fullscreen' ? undefined : MAX_HEIGHT,
        },
      })
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [ready])

  // Escape exits fullscreen overlay.
  useEffect(() => {
    if (displayMode !== 'fullscreen') return
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') setDisplayMode('inline')
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [displayMode])

  if (loadError) return null

  const effectiveBorder = view?.prefersBorder ?? prefersBorderHint ?? false
  const height = displayMode === 'fullscreen' ? undefined : frameHeight(report, undefined)
  const declaredDomains = view?.declaredDomains ?? []
  const strictOffline = view?.strictOffline ?? false
  const hasErrors = errors.length > 0

  const domainBadgeText =
    strictOffline && declaredDomains.length > 0
      ? `Offline (${declaredDomains.length} blocked)`
      : declaredDomains.length === 1
        ? domainHostLabel(declaredDomains[0]!)
        : declaredDomains.length > 1
          ? `${declaredDomains.length} domains`
          : 'Offline'

  const domainTitle =
    strictOffline && declaredDomains.length > 0
      ? `Strict offline mode active. Blocked domains: ${declaredDomains.join(', ')}`
      : declaredDomains.length > 0
        ? `Allowed domains for ${server}: ${declaredDomains.join(', ')}`
        : `Zero-egress sandbox (${server})`

  const frameBody = (
    <div
      ref={box}
      className={cn(
        'group relative min-w-0 overflow-hidden',
        effectiveBorder && 'rounded-xl border border-border-subtle bg-layer-1',
        !effectiveBorder && 'rounded-xl',
        displayMode === 'fullscreen' && 'flex h-full w-full flex-col rounded-xl border border-border-subtle bg-layer-1',
        className,
      )}
    >
      {/* Slim non-overlapping chrome bar: server label, Q1 visible domain indicator, error chip, fullscreen toggle */}
      <div className="flex items-center justify-between gap-2 border-b border-border-subtle/70 bg-layer-1/90 px-2.5 py-1 text-[11px] text-fg-secondary">
        <span className="truncate font-mono text-[11px] text-fg-tertiary">{server}</span>
        <div className="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            title={domainTitle}
            onClick={() => declaredDomains.length > 0 && setShowDomains((v) => !v)}
            className={cn(
              'inline-flex h-6 items-center gap-1 rounded px-1.5 text-[11px] font-medium text-fg-secondary',
              declaredDomains.length > 0 && 'hover:bg-layer-2 hover:text-fg',
            )}
          >
            {strictOffline && declaredDomains.length > 0 ? (
              <ShieldOff className="h-3 w-3 text-fg-tertiary" />
            ) : declaredDomains.length > 0 ? (
              <Globe className="h-3 w-3 text-fg-accent" />
            ) : (
              <Shield className="h-3 w-3 text-fg-tertiary" />
            )}
            <span>{domainBadgeText}</span>
          </button>

          {hasErrors && (
            <Button
              variant="ghost"
              size="sm"
              className="h-6 px-1.5 text-[11px] text-danger"
              aria-pressed={showErrors}
              onClick={() => setShowErrors((v) => !v)}
            >
              {errors.length} {errors.length === 1 ? 'error' : 'errors'}
            </Button>
          )}

          <Button
            variant="ghost"
            size="icon"
            className="h-6 w-6"
            aria-label={displayMode === 'fullscreen' ? 'Exit fullscreen' : 'Expand view'}
            onClick={() => setDisplayMode((m) => (m === 'fullscreen' ? 'inline' : 'fullscreen'))}
          >
            {displayMode === 'fullscreen' ? <Minimize2 className="h-3.5 w-3.5" /> : <Maximize2 className="h-3.5 w-3.5" />}
          </Button>
        </div>
      </div>

      {showDomains && declaredDomains.length > 0 && (
        <div className="border-b border-border-subtle bg-layer-1 px-3 py-2 text-xs text-fg-secondary">
          <div className="mb-1 flex items-center justify-between font-medium text-fg">
            <span>{strictOffline ? 'Blocked external domains (strict offline)' : `Allowed external domains · ${server}`}</span>
            <button type="button" onClick={() => setShowDomains(false)} aria-label="Close domain list" className="text-fg-tertiary hover:text-fg">
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
          <ul className="space-y-0.5 font-mono text-[11px]">
            {declaredDomains.map((d) => (
              <li key={d}>{d}</li>
            ))}
          </ul>
        </div>
      )}

      {mount === 'gate' && weight ? (
        <div
          style={{ height: Math.min(height ?? RESERVE, RESERVE) }}
          className="flex flex-col items-start justify-center gap-2 rounded-xl border border-border-subtle bg-layer-1 px-4 text-sm"
        >
          <div className="font-medium text-fg">Large MCP App view · {describeWeight(weight)}</div>
          <div className="text-xs text-fg-secondary">Loading it here can run this device out of memory and restart the app.</div>
          <Button variant="secondary" size="sm" onClick={() => setArmed(true)}>
            Load view
          </Button>
        </div>
      ) : mount === 'defer' && view ? (
        <div style={{ height: height ?? RESERVE }} className="rounded-xl bg-layer-2" />
      ) : src ? (
        <iframe
          ref={frame}
          sandbox={src.proxy ? 'allow-scripts allow-same-origin' : 'allow-scripts allow-forms'}
          allow=""
          referrerPolicy="no-referrer"
          src={src.url}
          srcDoc={src.doc}
          title={`${server} · ${toolName}`}
          className={cn(
            'block w-full border-0 bg-transparent',
            displayMode === 'fullscreen' && 'min-h-0 flex-1',
            !ready && 'animate-pulse rounded-xl bg-layer-2',
          )}
          style={displayMode === 'fullscreen' ? undefined : { height }}
        />
      ) : (
        <div style={{ height: height ?? RESERVE }} className="animate-pulse rounded-xl bg-layer-2" />
      )}

      {showErrors && hasErrors && (
        <div className="max-h-40 overflow-auto border-t border-border-subtle bg-layer-1 px-3 py-2 font-mono text-[11px] text-danger">
          {errors.map((line, i) => (
            <div key={i} className="whitespace-pre-wrap break-words">
              {line}
            </div>
          ))}
        </div>
      )}
    </div>
  )

  if (displayMode === 'fullscreen') {
    return (
      <SafeChrome className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs">
        <div className="h-full w-full max-w-6xl">{frameBody}</div>
      </SafeChrome>
    )
  }

  return frameBody
}
