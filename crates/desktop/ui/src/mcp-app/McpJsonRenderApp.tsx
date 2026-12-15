// Root component for `ui://theuth/json-render.html` (design 246 §5).
// Connects to any SEP-1865 MCP Apps host via `@modelcontextprotocol/ext-apps/app-with-deps`,
// streams partial `render_ui` specs through `surface/streaming.ts`, renders finalized
// `structuredContent` with `@json-render/react` + our 57-component standalone registry,
// and adapts to host theme & style variables.

import type { Spec } from '@json-render/core'
import { JSONUIProvider, Renderer } from '@json-render/react'
import {
  App,
  applyDocumentTheme,
  applyHostStyleVariables,
  type McpUiHostContext,
} from '@modelcontextprotocol/ext-apps/app-with-deps'
import { Component, type ErrorInfo, type ReactNode, useEffect, useMemo, useRef, useState } from 'react'
import { z } from 'zod'
import { copyToClipboardSafe, McpAppContext, type McpAppHostBridge } from './context'
import { extractResultText, parseCompletePayload, parsePartialToolInput } from './payload'
import { getMcpRegistry } from './registry-mcp'

// MCP App views run under strict CSP without `unsafe-eval`; disable Zod v4 JIT codegen.
z.config({ jitless: true })

interface RenderErrorBoundaryProps {
  children: ReactNode
}

interface RenderErrorBoundaryState {
  error: string | null
}

class RenderErrorBoundary extends Component<RenderErrorBoundaryProps, RenderErrorBoundaryState> {
  override state: RenderErrorBoundaryState = { error: null }

  static getDerivedStateFromError(error: unknown): RenderErrorBoundaryState {
    return { error: error instanceof Error ? error.message : String(error) }
  }

  override componentDidCatch(_error: unknown, _info: ErrorInfo): void {
    // Error is rendered inline; avoid unhandled rejection noise.
  }

  override render(): ReactNode {
    if (this.state.error) {
      return (
        <div
          role="alert"
          className="rounded-xl border border-danger-border bg-danger-bg px-4 py-3 text-sm text-danger"
        >
          <div className="font-medium">Unable to render visual</div>
          <div className="mt-1 font-mono text-xs text-foreground">{this.state.error}</div>
        </div>
      )
    }
    return this.props.children
  }
}

export function applyHostContext(ctx: McpUiHostContext | undefined): void {
  if (!ctx || typeof document === 'undefined') return
  if (ctx.theme) {
    applyDocumentTheme(ctx.theme)
    document.documentElement.classList.toggle('dark', ctx.theme === 'dark')
  }
  if (ctx.styles?.variables) {
    applyHostStyleVariables(ctx.styles.variables)
  }
}

export interface McpJsonRenderViewProps {
  spec: Spec | null
  title: string | null
  streaming: boolean
  error: string | null
  cancelled: string | null
}

/** Pure presentation of the MCP App view state (exported for unit tests). */
export function McpJsonRenderView({ spec, title, streaming, error, cancelled }: McpJsonRenderViewProps) {
  const registry = useMemo(() => getMcpRegistry(), [])
  return (
    <main className="min-h-12 w-full p-3 text-foreground" data-mcp-app="theuth-json-render">
      {title && (
        <header className="mb-3 flex items-center justify-between gap-2">
          <h1 className="text-base font-semibold tracking-tight">{title}</h1>
          {streaming && (
            <span className="text-xs text-fg-tertiary" aria-live="polite">
              Streaming…
            </span>
          )}
        </header>
      )}
      {error ? (
        <div
          role="alert"
          data-mcp-state="error"
          className="rounded-xl border border-danger-border bg-danger-bg px-4 py-3 text-sm text-danger"
        >
          <div className="font-medium">Invalid render_ui specification</div>
          <pre className="mt-1 overflow-auto whitespace-pre-wrap font-mono text-xs text-foreground">{error}</pre>
        </div>
      ) : cancelled ? (
        <div
          role="status"
          data-mcp-state="cancelled"
          className="rounded-xl border border-border-subtle bg-layer-1 px-4 py-3 text-xs text-fg-secondary"
        >
          Render cancelled{cancelled !== 'cancelled' ? `: ${cancelled}` : '.'}
        </div>
      ) : spec ? (
        <RenderErrorBoundary key={JSON.stringify(spec.root)}>
          <div data-mcp-state={streaming ? 'streaming' : 'ready'}>
            <JSONUIProvider registry={registry}>
              <Renderer spec={spec} registry={registry} loading={streaming} />
            </JSONUIProvider>
          </div>
        </RenderErrorBoundary>
      ) : (
        <div
          role="status"
          data-mcp-state="waiting"
          className="flex min-h-16 items-center justify-center rounded-xl border border-border-subtle bg-layer-1 px-4 py-3 text-xs text-fg-tertiary"
        >
          Waiting for visual specification…
        </div>
      )}
    </main>
  )
}

export function McpJsonRenderApp() {
  const [spec, setSpec] = useState<Spec | null>(null)
  const [title, setTitle] = useState<string | null>(null)
  const [streaming, setStreaming] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [cancelled, setCancelled] = useState<string | null>(null)
  const appRef = useRef<App | null>(null)
  const keptSpecRef = useRef<Spec | null>(null)

  const bridge = useMemo<McpAppHostBridge>(
    () => ({
      openLink: (url: string) => {
        if (!/^https?:\/\//i.test(url)) return
        const app = appRef.current
        if (app) {
          void app.openLink({ url }).catch(() => {})
        }
      },
      copyText: copyToClipboardSafe,
    }),
    [],
  )

  useEffect(() => {
    const app = new App(
      { name: 'theuth-json-render', version: '1.0.0' },
      { availableDisplayModes: ['inline', 'fullscreen'] },
      { autoResize: true },
    )
    appRef.current = app

    app.ontoolinputpartial = (params) => {
      const next = parsePartialToolInput(params.arguments, keptSpecRef.current)
      if (next.title !== undefined) setTitle(next.title)
      if (next.spec) {
        keptSpecRef.current = next.spec
        setSpec(next.spec)
        setError(null)
        setCancelled(null)
      }
      setStreaming(true)
    }

    app.ontoolinput = (params) => {
      const parsed = parseCompletePayload(params.arguments)
      if (parsed.title !== undefined) setTitle(parsed.title)
      if (parsed.ok) {
        keptSpecRef.current = parsed.spec
        setSpec(parsed.spec)
        setError(null)
        setCancelled(null)
        setStreaming(false)
      }
    }

    app.ontoolresult = (params) => {
      setStreaming(false)
      setCancelled(null)
      if (params.isError) {
        const msg = extractResultText(params.content) || 'Tool returned an error'
        setError(msg)
        return
      }
      if (params.structuredContent !== undefined) {
        const parsed = parseCompletePayload(params.structuredContent)
        if (parsed.title !== undefined) setTitle(parsed.title)
        if (parsed.ok) {
          keptSpecRef.current = parsed.spec
          setSpec(parsed.spec)
          setError(null)
        } else {
          setError(parsed.error)
        }
        return
      }
      // Fallback if a host stripped `structuredContent` but delivered JSON text:
      const text = extractResultText(params.content)
      if (!keptSpecRef.current && text) {
        const parsed = parseCompletePayload({ spec: text })
        if (parsed.ok) {
          keptSpecRef.current = parsed.spec
          setSpec(parsed.spec)
          setError(null)
        }
      }
    }

    app.ontoolcancelled = (params) => {
      setStreaming(false)
      setCancelled(params.reason?.trim() || 'cancelled')
    }

    app.onhostcontextchanged = (ctx) => {
      applyHostContext(ctx)
    }

    app.onteardown = async () => ({})

    // Standalone preview outside an iframe: honor OS dark mode as a sensible default until host responds.
    if (typeof window !== 'undefined' && window.matchMedia?.('(prefers-color-scheme: dark)').matches) {
      document.documentElement.classList.add('dark')
    }

    void app
      .connect()
      .then(() => {
        applyHostContext(app.getHostContext())
      })
      .catch(() => {
        // Ignore handshake failure when opened standalone without an MCP Apps host.
      })

    return () => {
      appRef.current = null
      void app.close().catch(() => {})
    }
  }, [])

  return (
    <McpAppContext value={bridge}>
      <McpJsonRenderView
        spec={spec}
        title={title}
        streaming={streaming}
        error={error}
        cancelled={cancelled}
      />
    </McpAppContext>
  )
}
