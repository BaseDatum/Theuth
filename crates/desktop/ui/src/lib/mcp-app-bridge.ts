/**
 * Design 246 §2–§4: SEP-1865 (`io.modelcontextprotocol/ui`, `2026-01-26`) JSON-RPC 2.0
 * postMessage host bridge for embedded MCP App views.
 *
 * Security invariants:
 * - Every inbound message MUST originate from the exact bound iframe `contentWindow`.
 * - Only the v1 SEP-1865 allowlisted methods are accepted (`ui/initialize`, `ping`,
 *   `ui/notifications/initialized`, `ui/notifications/size-changed`, `notifications/message`,
 *   `ui/open-link`, `ui/request-display-mode`, `tools/call`, `resources/read`, and web-proxy
 *   `ui/notifications/sandbox-proxy-ready`).
 * - `ui/message` and `ui/update-model-context` are omitted from `hostCapabilities` and rejected
 *   with JSON-RPC `-32601` (design 246 §9 Q3).
 * - `ui/open-link` requires `^https?://` and live focus + user activation.
 * - Host → View notifications are strictly gated on `ui/notifications/initialized`.
 */

import { jsonrepair } from 'jsonrepair'
import { CONSOLE_CHARS, CONSOLE_MAX, readOpenLink, readSizeChanged, result as emptyResult, sanitizeVariables } from './page-bootstrap'
import type { Appearance, PageTheme } from './page-theme'
import { mcpAppStyleVariables } from './page-theme'
import type { McpAppCsp } from './pages'

export const MCP_APPS_PROTOCOL_VERSION = '2026-01-26'
export const HANDSHAKE_TIMEOUT_MS = 10_000
export const TEARDOWN_GRACE_MS = 500

export type DisplayMode = 'inline' | 'fullscreen'

export type McpAppToolResultPayload = {
  content: unknown
  structuredContent?: unknown
  _meta?: unknown
  isError?: boolean
}

export type McpAppResourceResultPayload = {
  contents: unknown[]
}

export type McpAppHostContext = {
  toolInfo: {
    id: string
    tool: {
      name: string
      inputSchema: Record<string, unknown>
    }
  }
  theme: Appearance
  styles: {
    variables: Record<string, string>
  }
  displayMode: DisplayMode
  availableDisplayModes: DisplayMode[]
  containerDimensions: {
    width?: number
    maxHeight?: number
  }
  locale: string
  timeZone: string
  platform: 'desktop' | 'web' | 'mobile'
  deviceCapabilities: {
    touch: boolean
    hover: boolean
  }
}

export type McpUiInitializeResult = {
  protocolVersion: string
  hostInfo: {
    name: string
    version: string
  }
  hostCapabilities: {
    openLinks: Record<string, never>
    serverTools: { listChanged: false }
    serverResources: { listChanged: false }
    logging: Record<string, never>
    sandbox: {
      csp: {
        connectDomains: string[]
        resourceDomains: string[]
        frameDomains?: string[]
        baseUriDomains?: string[]
      }
    }
  }
  hostContext: McpAppHostContext
}

type JsonRpcMessage = {
  jsonrpc?: unknown
  id?: unknown
  method?: unknown
  params?: unknown
  result?: unknown
  error?: unknown
}

const DOMAIN_RE =
  /^(?:https|wss):\/\/(?:\*\.)?[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*(?::[1-9][0-9]{0,4})?$/i

/** Strict client-side origin check mirroring Rust `validate_csp_domain` (for local vite dev `srcdoc` fallback). */
export function validateCspDomain(raw: string): string | null {
  if (!raw || raw.length > 255 || !DOMAIN_RE.test(raw)) return null
  const idx = raw.indexOf('://')
  if (idx < 0) return null
  const scheme = raw.slice(0, idx + 3).toLowerCase()
  const rest = raw.slice(idx + 3)
  const colon = rest.lastIndexOf(':')
  const host = colon >= 0 ? rest.slice(0, colon) : rest
  if (colon >= 0) {
    const port = Number(rest.slice(colon + 1))
    if (!Number.isInteger(port) || port < 1 || port > 65535) return null
  }
  if (host.startsWith('*.') && host.slice(2).split('.').length < 2) return null
  return scheme + rest.toLowerCase()
}

function cleanDomains(list?: readonly string[]): string[] {
  if (!Array.isArray(list)) return []
  const out: string[] = []
  for (const item of list) {
    if (typeof item !== 'string') continue
    const valid = validateCspDomain(item)
    if (valid && !out.includes(valid)) out.push(valid)
  }
  return out
}

/** Build the `<meta http-equiv="Content-Security-Policy">` string for local `vite dev` `srcdoc` fallback. */
export function buildMetaCsp(csp?: McpAppCsp): string {
  const res = cleanDomains(csp?.resourceDomains)
  const conn = cleanDomains(csp?.connectDomains)
  const frm = cleanDomains(csp?.frameDomains)
  const base = cleanDomains(csp?.baseUriDomains)
  const ss = res.length > 0 ? `'self' 'unsafe-inline' ${res.join(' ')}` : "'self' 'unsafe-inline'"
  const mm = res.length > 0 ? `'self' data: ${res.join(' ')}` : "'self' data:"
  return [
    "default-src 'none'",
    "object-src 'none'",
    "form-action 'none'",
    `script-src ${ss}`,
    `style-src ${ss}`,
    `img-src ${mm}`,
    `font-src ${mm}`,
    `media-src ${mm}`,
    `connect-src ${conn.length > 0 ? conn.join(' ') : "'none'"}`,
    `frame-src ${frm.length > 0 ? frm.join(' ') : "'none'"}`,
    `base-uri ${base.length > 0 ? base.join(' ') : "'none'"}`,
  ].join('; ')
}

/** Inject a strict `<meta http-equiv="Content-Security-Policy">` into `html` for local `vite dev` `srcdoc` fallback. */
export function injectMetaCsp(html: string, csp?: McpAppCsp): string {
  const policy = buildMetaCsp(csp).replace(/"/g, '&quot;')
  const meta = `<meta http-equiv="Content-Security-Policy" content="${policy}">`
  if (/<head\b[^>]*>/i.test(html)) {
    return html.replace(/<head\b[^>]*>/i, (m) => `${m}${meta}`)
  }
  if (/<html\b[^>]*>/i.test(html)) {
    return html.replace(/<html\b[^>]*>/i, (m) => `${m}<head>${meta}</head>`)
  }
  return `<!doctype html><head>${meta}</head>${html}`
}

/** Best-effort partial JSON argument repair for `ui/notifications/tool-input-partial`. */
export function repairPartialToolArgs(raw: string): Record<string, unknown> | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  try {
    const parsed: unknown = JSON.parse(jsonrepair(trimmed))
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>
    }
  } catch {
    // Ignore unrepairable mid-token fragments.
  }
  return null
}

const ERROR_LOG_LEVELS = new Set(['error', 'critical', 'alert', 'emergency'])

function formatLogData(data: unknown): string {
  if (typeof data === 'string') return data.slice(0, CONSOLE_CHARS)
  try {
    return JSON.stringify(data).slice(0, CONSOLE_CHARS)
  } catch {
    return String(data).slice(0, CONSOLE_CHARS)
  }
}

export type McpAppBridgeOptions = {
  callId: string
  toolName: string
  hostVersion?: string
  csp?: McpAppCsp
  getTargetWindow: () => { postMessage: (message: unknown, targetOrigin: string) => void } | null | undefined
  getTheme: () => PageTheme
  getDisplayMode: () => DisplayMode
  getContainerDimensions: () => { width?: number; maxHeight?: number }
  platform: 'desktop' | 'web' | 'mobile'
  isFocused: () => boolean
  hasUserActivation: () => boolean
  onInitialized?: () => void
  onHeight: (height: number) => void
  onDisplayMode: (mode: DisplayMode) => void
  onOpenLink: (url: string) => void
  onError: (line: string) => void
  onSandboxProxyReady?: () => void
  callTool: (name: string, args: Record<string, unknown>) => Promise<McpAppToolResultPayload>
  readResource: (uri: string) => Promise<McpAppResourceResultPayload>
}

export type McpAppBridge = {
  handleMessage: (ev: { source: unknown; data: unknown }) => void
  isInitialized: () => boolean
  hasSeenInitialize: () => boolean
  sendToolInputPartial: (args: Record<string, unknown>) => void
  sendToolInput: (args: Record<string, unknown>) => void
  sendToolResult: (result: McpAppToolResultPayload) => void
  sendToolCancelled: (reason: string) => void
  sendHostContextChanged: (patch?: Partial<McpAppHostContext>) => void
  sendSandboxResourceReady: (html: string, csp?: McpAppCsp) => void
  teardown: (timeoutMs?: number) => Promise<void>
}

function isRpcId(id: unknown): id is string | number {
  return typeof id === 'string' || (typeof id === 'number' && Number.isFinite(id))
}

function rpcError(id: string | number, code: number, message: string) {
  return { jsonrpc: '2.0', id, error: { code, message } }
}

/** Create one SEP-1865 host bridge bound to a single MCP App iframe instance. */
export function createMcpAppBridge(opts: McpAppBridgeOptions): McpAppBridge {
  let initializeSeen = false
  let initialized = false
  let inputDelivered = false
  let errorCount = 0
  let hostReqSeq = 0
  const queued: unknown[] = []
  const pendingHostReplies = new Map<string | number, () => void>()

  const post = (msg: unknown) => {
    try {
      opts.getTargetWindow()?.postMessage(msg, '*')
    } catch {
      // Frame may already be detached during unmount.
    }
  }

  const sendOrQueue = (msg: unknown) => {
    if (initialized) {
      post(msg)
    } else {
      queued.push(msg)
    }
  }

  const buildHostContext = (): McpAppHostContext => {
    const theme = opts.getTheme()
    const dims = opts.getContainerDimensions()
    const locale = typeof navigator !== 'undefined' && navigator.language ? navigator.language : 'en-US'
    let timeZone = 'UTC'
    try {
      timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'
    } catch {
      timeZone = 'UTC'
    }
    const touch = typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(pointer: coarse)').matches
      : false
    const hover = typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(hover: hover)').matches
      : true
    return {
      toolInfo: {
        id: opts.callId,
        tool: {
          name: opts.toolName,
          inputSchema: {},
        },
      },
      theme: theme.appearance,
      styles: {
        variables: sanitizeVariables(mcpAppStyleVariables()),
      },
      displayMode: opts.getDisplayMode(),
      availableDisplayModes: ['inline', 'fullscreen'],
      containerDimensions: dims,
      locale,
      timeZone,
      platform: opts.platform,
      deviceCapabilities: { touch, hover },
    }
  }

  const buildInitializeResult = (): McpUiInitializeResult => ({
    protocolVersion: MCP_APPS_PROTOCOL_VERSION,
    hostInfo: {
      name: 'theuth',
      version: opts.hostVersion ?? '2.46.0',
    },
    hostCapabilities: {
      openLinks: {},
      serverTools: { listChanged: false },
      serverResources: { listChanged: false },
      logging: {},
      sandbox: {
        csp: {
          connectDomains: cleanDomains(opts.csp?.connectDomains),
          resourceDomains: cleanDomains(opts.csp?.resourceDomains),
          ...(opts.csp?.frameDomains?.length ? { frameDomains: cleanDomains(opts.csp.frameDomains) } : {}),
          ...(opts.csp?.baseUriDomains?.length ? { baseUriDomains: cleanDomains(opts.csp.baseUriDomains) } : {}),
        },
      },
    },
    hostContext: buildHostContext(),
  })

  const handleMessage = (ev: { source: unknown; data: unknown }) => {
    const target = opts.getTargetWindow()
    if (!target || ev.source !== target) return
    const d = ev.data as JsonRpcMessage | null
    if (!d || typeof d !== 'object' || d.jsonrpc !== '2.0') return

    // Reply to a host-initiated request (e.g. `ui/resource-teardown`).
    if (d.method === undefined && isRpcId(d.id)) {
      const resolve = pendingHostReplies.get(d.id)
      if (resolve) {
        pendingHostReplies.delete(d.id)
        resolve()
      }
      return
    }

    if (typeof d.method !== 'string') return

    switch (d.method) {
      case 'ui/notifications/sandbox-proxy-ready': {
        opts.onSandboxProxyReady?.()
        return
      }
      case 'ui/initialize': {
        if (!isRpcId(d.id)) return
        initializeSeen = true
        post({ jsonrpc: '2.0', id: d.id, result: buildInitializeResult() })
        return
      }
      case 'ui/notifications/initialized': {
        if (initialized) return
        initialized = true
        opts.onInitialized?.()
        while (queued.length > 0) {
          post(queued.shift())
        }
        return
      }
      case 'ui/notifications/size-changed': {
        const h = readSizeChanged(d)
        if (h !== null) opts.onHeight(h)
        return
      }
      case 'ui/open-link': {
        if (!isRpcId(d.id)) return
        const link = readOpenLink(d)
        if (!link) {
          post(rpcError(d.id, -32602, 'Invalid link URL (must be http:// or https://)'))
          return
        }
        if (opts.isFocused() && opts.hasUserActivation()) {
          opts.onOpenLink(link.url)
        }
        post(emptyResult(link.id))
        return
      }
      case 'ui/request-display-mode': {
        if (!isRpcId(d.id)) return
        const requested = (d.params as { mode?: unknown } | undefined)?.mode
        if (requested === 'inline' || requested === 'fullscreen') {
          opts.onDisplayMode(requested)
          post({ jsonrpc: '2.0', id: d.id, result: { mode: requested } })
        } else {
          // `pip` and unknown modes return the current supported mode without changing it.
          post({ jsonrpc: '2.0', id: d.id, result: { mode: opts.getDisplayMode() } })
        }
        return
      }
      case 'tools/call': {
        if (!isRpcId(d.id)) return
        const id = d.id
        const params = d.params as { name?: unknown; arguments?: unknown } | undefined
        if (!params || typeof params.name !== 'string' || !params.name.trim()) {
          post(rpcError(id, -32602, 'tools/call requires a string tool name'))
          return
        }
        const rawArgs = params.arguments
        const args: Record<string, unknown> =
          rawArgs && typeof rawArgs === 'object' && !Array.isArray(rawArgs)
            ? (rawArgs as Record<string, unknown>)
            : {}
        void opts
          .callTool(params.name, args)
          .then(
            (res) => post({ jsonrpc: '2.0', id, result: res }),
            (err: unknown) => {
              const msg = err instanceof Error ? err.message : String(err)
              post(rpcError(id, -32000, msg || 'tools/call failed'))
            },
          )
        return
      }
      case 'resources/read': {
        if (!isRpcId(d.id)) return
        const id = d.id
        const params = d.params as { uri?: unknown } | undefined
        if (!params || typeof params.uri !== 'string' || !params.uri.trim()) {
          post(rpcError(id, -32602, 'resources/read requires a string uri'))
          return
        }
        void opts
          .readResource(params.uri)
          .then(
            (res) => post({ jsonrpc: '2.0', id, result: res }),
            (err: unknown) => {
              const msg = err instanceof Error ? err.message : String(err)
              post(rpcError(id, -32000, msg || 'resources/read failed'))
            },
          )
        return
      }
      case 'notifications/message': {
        const params = d.params as { level?: unknown; data?: unknown; logger?: unknown } | undefined
        const level = typeof params?.level === 'string' ? params.level.toLowerCase() : 'info'
        const text = formatLogData(params?.data ?? '')
        if (ERROR_LOG_LEVELS.has(level)) {
          if (errorCount < CONSOLE_MAX && text) {
            errorCount += 1
            opts.onError(text)
          }
        }
        return
      }
      case 'ping': {
        if (isRpcId(d.id)) post(emptyResult(d.id))
        return
      }
      default: {
        // Reject unsupported methods (including deferred `ui/message` and `ui/update-model-context`).
        if (isRpcId(d.id)) {
          post(rpcError(d.id, -32601, `Method not found: ${d.method}`))
        }
      }
    }
  }

  return {
    handleMessage,
    isInitialized: () => initialized,
    hasSeenInitialize: () => initializeSeen,
    sendToolInputPartial: (args) => {
      if (inputDelivered) return
      sendOrQueue({
        jsonrpc: '2.0',
        method: 'ui/notifications/tool-input-partial',
        params: { arguments: args },
      })
    },
    sendToolInput: (args) => {
      if (inputDelivered) return
      inputDelivered = true
      sendOrQueue({
        jsonrpc: '2.0',
        method: 'ui/notifications/tool-input',
        params: { arguments: args },
      })
    },
    sendToolResult: (result) => {
      sendOrQueue({
        jsonrpc: '2.0',
        method: 'ui/notifications/tool-result',
        params: result,
      })
    },
    sendToolCancelled: (reason) => {
      sendOrQueue({
        jsonrpc: '2.0',
        method: 'ui/notifications/tool-cancelled',
        params: { reason },
      })
    },
    sendHostContextChanged: (patch) => {
      if (!initialized) return
      const full = buildHostContext()
      post({
        jsonrpc: '2.0',
        method: 'ui/notifications/host-context-changed',
        params: patch ? { ...full, ...patch } : full,
      })
    },
    sendSandboxResourceReady: (html, csp) => {
      post({
        jsonrpc: '2.0',
        method: 'ui/notifications/sandbox-resource-ready',
        params: {
          html,
          csp: {
            connectDomains: cleanDomains(csp?.connectDomains),
            resourceDomains: cleanDomains(csp?.resourceDomains),
            frameDomains: cleanDomains(csp?.frameDomains),
            baseUriDomains: cleanDomains(csp?.baseUriDomains),
          },
        },
      })
    },
    teardown: (timeoutMs = TEARDOWN_GRACE_MS) => {
      if (!initialized) return Promise.resolve()
      const id = `theuth-teardown-${++hostReqSeq}`
      return new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          pendingHostReplies.delete(id)
          resolve()
        }, timeoutMs)
        pendingHostReplies.set(id, () => {
          clearTimeout(timer)
          resolve()
        })
        post({ jsonrpc: '2.0', id, method: 'ui/resource-teardown', params: {} })
      })
    },
  }
}
