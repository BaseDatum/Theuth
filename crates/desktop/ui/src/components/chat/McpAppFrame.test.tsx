import '@/components/settings/test-dom'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { McpAppFrame, type McpAppViewData, resetWebSandboxOriginCache } from './McpAppFrame'
import { isDeliverable } from './ToolRunCard'
import type { Entry } from '@/store/sessions'

vi.mock('@/lib/rpc', () => ({
  useApi: () => ({
    mcp_app_get_view: vi.fn(),
    mcp_app_call_tool: vi.fn(),
    mcp_app_read_resource: vi.fn(),
  }),
}))

vi.mock('@/lib/tauri', () => ({
  isTauri: () => false,
}))

vi.mock('@/lib/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/lib/platform')>()),
  isIos: () => false,
  isAndroid: () => false,
}))

const SAMPLE_VIEW: McpAppViewData = {
  server: 'demo-server',
  remoteTool: 'render_dashboard',
  resourceUri: 'ui://demo/dashboard.html',
  html: '<!doctype html><html><head></head><body><h1>Dashboard</h1></body></html>',
  htmlSha256: 'a'.repeat(64),
  csp: {
    connectDomains: ['https://api.example.com'],
    resourceDomains: [],
    frameDomains: [],
    baseUriDomains: [],
  },
  declaredDomains: ['https://api.example.com'],
  strictOffline: false,
  prefersBorder: true,
  content: [{ type: 'text', text: 'Dashboard summary' }],
  structuredContent: { metric: 99 },
  isError: false,
}

let host: HTMLDivElement

beforeEach(() => {
  host = document.body.appendChild(document.createElement('div'))
  resetWebSandboxOriginCache()
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => ({
      ok: true,
      json: async () => ({ origin: null }),
    })),
  )
})

afterEach(() => {
  document.body.innerHTML = ''
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

function dispatchFrameMessage(source: unknown, data: unknown) {
  const ev = new Event('message')
  Object.defineProperty(ev, 'source', { value: source })
  Object.defineProperty(ev, 'data', { value: data })
  window.dispatchEvent(ev)
}

describe('McpAppFrame lifecycle & security', () => {
  test('mounts sandboxed single-iframe in vite dev fallback, completes SEP-1865 handshake, resizes, and shows domain badge', async () => {
    const onCallTool = vi.fn(async () => ({
      content: [{ type: 'text', text: 'refreshed' }],
      isError: false,
    }))
    const root = createRoot(host)
    await act(async () => {
      root.render(
        <McpAppFrame
          session="s1"
          callId="call-1"
          toolName="render_dashboard"
          args={{ range: '7d' }}
          server="demo-server"
          prefetchedView={SAMPLE_VIEW}
          onCallTool={onCallTool}
        />,
      )
    })

    const iframe = host.querySelector('iframe')
    expect(iframe).not.toBeNull()
    expect(iframe?.getAttribute('sandbox')).toBe('allow-scripts allow-forms')
    expect(iframe?.getAttribute('allow')).toBe('')
    expect(iframe?.getAttribute('srcdoc')).toContain('Content-Security-Policy')
    expect(iframe?.getAttribute('srcdoc')).toContain('connect-src https://api.example.com')

    // Q1 visible domain indicator badge is rendered.
    expect(host.textContent).toContain('api.example.com')

    // Simulate iframe postMessage channel.
    const receivedByFrame: unknown[] = []
    const fakeContentWindow = {
      postMessage: (msg: unknown) => {
        receivedByFrame.push(msg)
      },
    }
    Object.defineProperty(iframe, 'contentWindow', { value: fakeContentWindow, configurable: true })

    await act(async () => {
      dispatchFrameMessage(fakeContentWindow, { jsonrpc: '2.0', id: 1, method: 'ui/initialize', params: {} })
      dispatchFrameMessage(fakeContentWindow, { jsonrpc: '2.0', method: 'ui/notifications/initialized', params: {} })
      dispatchFrameMessage(fakeContentWindow, {
        jsonrpc: '2.0',
        method: 'ui/notifications/size-changed',
        params: { height: 420 },
      })
    })

    expect(iframe?.style.height).toBe('420px')
    expect(receivedByFrame.slice(0, 3).map((m) => (m as { method?: string }).method)).toEqual([
      undefined, // ui/initialize reply
      'ui/notifications/tool-input',
      'ui/notifications/tool-result',
    ])

    // View calls tools/call -> routed to onCallTool.
    await act(async () => {
      dispatchFrameMessage(fakeContentWindow, {
        jsonrpc: '2.0',
        id: 'tc-1',
        method: 'tools/call',
        params: { name: 'refresh', arguments: { id: 1 } },
      })
    })
    await vi.waitFor(() => expect(onCallTool).toHaveBeenCalledWith('refresh', { id: 1 }))

    // Unmount sends ui/resource-teardown.
    await act(async () => {
      root.unmount()
    })
    expect(receivedByFrame.some((m) => (m as { method?: string }).method === 'ui/resource-teardown')).toBe(true)
  })

  test('shows Offline blocked badge when strictOffline is enabled and triggers onUnavailable after handshake timeout', async () => {
    vi.useFakeTimers()
    const onUnavailable = vi.fn()
    const root = createRoot(host)
    await act(async () => {
      root.render(
        <McpAppFrame
          session="s1"
          callId="call-timeout"
          toolName="render_dashboard"
          args={{}}
          server="demo-server"
          prefetchedView={{ ...SAMPLE_VIEW, strictOffline: true, csp: {} }}
          handshakeTimeoutMs={200}
          onUnavailable={onUnavailable}
        />,
      )
    })
    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })
    expect(host.querySelector('iframe')).not.toBeNull()
    expect(host.textContent).toContain('Offline (1 blocked)')

    await act(async () => {
      await vi.advanceTimersByTimeAsync(250)
    })
    expect(onUnavailable).toHaveBeenCalledWith('view did not initialize within 10s')
    await act(async () => {
      await Promise.resolve()
    })
    expect(host.querySelector('iframe')).toBeNull()
    root.unmount()
  })

  test('mounts SEP-1865 double-iframe proxy on separate relay sandbox origin when configured', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => ({
        ok: true,
        json: async () => ({ origin: 'https://sandbox.theuth.io' }),
      })),
    )
    const root = createRoot(host)
    await act(async () => {
      root.render(
        <McpAppFrame
          session="s1"
          callId="call-proxy"
          toolName="render_dashboard"
          args={{}}
          server="demo-server"
          prefetchedView={SAMPLE_VIEW}
        />,
      )
    })
    await vi.waitFor(() => expect(host.querySelector('iframe')?.getAttribute('src')).toBe('https://sandbox.theuth.io/mcp-sandbox.html'))

    const iframe = host.querySelector('iframe')!
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts allow-same-origin')
    const postedToProxy: unknown[] = []
    const fakeProxyWindow = { postMessage: (msg: unknown) => postedToProxy.push(msg) }
    Object.defineProperty(iframe, 'contentWindow', { value: fakeProxyWindow, configurable: true })

    await act(async () => {
      dispatchFrameMessage(fakeProxyWindow, { jsonrpc: '2.0', method: 'ui/notifications/sandbox-proxy-ready', params: {} })
    })

    expect(postedToProxy).toContainEqual({
      jsonrpc: '2.0',
      method: 'ui/notifications/sandbox-resource-ready',
      params: {
        html: SAMPLE_VIEW.html,
        csp: {
          connectDomains: ['https://api.example.com'],
          resourceDomains: [],
          frameDomains: [],
          baseUriDomains: [],
        },
      },
    })
    root.unmount()
  })

  test('ToolRunCard.isDeliverable returns true for MCP App tool entries so they never fold', () => {
    const mcpEntry: Extract<Entry, { kind: 'tool' }> = {
      id: 'e1',
      kind: 'tool',
      callId: 'c1',
      name: 'custom_dashboard',
      args: {},
      pending: false,
      child: false,
      mcpApp: {
        server: 'demo-server',
        resource_uri: 'ui://demo/dashboard.html',
        html_sha256: 'a'.repeat(64),
        csp_domains_count: 1,
      },
    }
    const plainEntry: Extract<Entry, { kind: 'tool' }> = {
      id: 'e2',
      kind: 'tool',
      callId: 'c2',
      name: 'custom_plain',
      args: {},
      pending: false,
      child: false,
    }
    expect(isDeliverable(mcpEntry)).toBe(true)
    expect(isDeliverable(plainEntry)).toBe(false)
  })
})
