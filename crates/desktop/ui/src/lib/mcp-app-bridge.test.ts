import { describe, expect, test, vi } from 'vitest'
import {
  MCP_APPS_PROTOCOL_VERSION,
  buildMetaCsp,
  createMcpAppBridge,
  injectMetaCsp,
  repairPartialToolArgs,
  validateCspDomain,
} from './mcp-app-bridge'
import { pageDefaults } from './page-theme'

function makeHarness(overrides?: Partial<Parameters<typeof createMcpAppBridge>[0]>) {
  const posted: unknown[] = []
  const targetWindow = {
    postMessage: (msg: unknown) => {
      posted.push(msg)
    },
  }
  const onHeight = vi.fn()
  const onDisplayMode = vi.fn()
  const onOpenLink = vi.fn()
  const onError = vi.fn()
  const onInitialized = vi.fn()
  const onSandboxProxyReady = vi.fn()
  const callTool = vi.fn(async () => ({
    content: [{ type: 'text', text: 'ok' }],
    structuredContent: { count: 42 },
    isError: false,
  }))
  const readResource = vi.fn(async () => ({
    contents: [{ uri: 'ui://demo/data.json', text: '{}' }],
  }))
  let mode: 'inline' | 'fullscreen' = 'inline'
  let focused = true
  let activation = true

  const bridge = createMcpAppBridge({
    callId: 'call-1',
    toolName: 'render_chart',
    csp: {
      connectDomains: ['https://api.example.com'],
      resourceDomains: ['https://*.cdn.example.com'],
    },
    getTargetWindow: () => targetWindow,
    getTheme: () => ({ appearance: 'dark', variables: pageDefaults('dark') }),
    getDisplayMode: () => mode,
    getContainerDimensions: () => ({ width: 720, maxHeight: 2000 }),
    platform: 'desktop',
    isFocused: () => focused,
    hasUserActivation: () => activation,
    onInitialized,
    onHeight,
    onDisplayMode: (next) => {
      mode = next
      onDisplayMode(next)
    },
    onOpenLink,
    onError,
    onSandboxProxyReady,
    callTool,
    readResource,
    ...overrides,
  })

  return {
    bridge,
    targetWindow,
    posted,
    onHeight,
    onDisplayMode,
    onOpenLink,
    onError,
    onInitialized,
    onSandboxProxyReady,
    callTool,
    readResource,
    setFocused: (v: boolean) => {
      focused = v
    },
    setActivation: (v: boolean) => {
      activation = v
    },
    sendFromFrame: (data: unknown) => bridge.handleMessage({ source: targetWindow, data }),
  }
}

describe('mcp-app-bridge (SEP-1865)', () => {
  test('handshake returns 2026-01-26 capabilities/context, omits deferred methods, and flushes queued tool data on initialized', () => {
    const h = makeHarness()

    // Queue input & result before initialization: nothing posted yet.
    h.bridge.sendToolInputPartial({ q: 'par' })
    h.bridge.sendToolInput({ q: 'full' })
    h.bridge.sendToolInput({ q: 'duplicate-ignored' })
    h.bridge.sendToolResult({ content: [{ type: 'text', text: 'done' }], structuredContent: { ok: true } })
    expect(h.posted).toHaveLength(0)

    // View sends ui/initialize.
    h.sendFromFrame({ jsonrpc: '2.0', id: 1, method: 'ui/initialize', params: {} })
    expect(h.bridge.hasSeenInitialize()).toBe(true)
    expect(h.bridge.isInitialized()).toBe(false)
    expect(h.posted).toHaveLength(1)
    const initReply = h.posted[0] as {
      jsonrpc: string
      id: number
      result: {
        protocolVersion: string
        hostInfo: { name: string }
        hostCapabilities: Record<string, unknown>
        hostContext: { theme: string; styles: { variables: Record<string, string> }; availableDisplayModes: string[] }
      }
    }
    expect(initReply.result.protocolVersion).toBe(MCP_APPS_PROTOCOL_VERSION)
    expect(initReply.result.hostInfo.name).toBe('theuth')
    expect(initReply.result.hostCapabilities.openLinks).toEqual({})
    expect(initReply.result.hostCapabilities.serverTools).toEqual({ listChanged: false })
    expect(initReply.result.hostCapabilities.serverResources).toEqual({ listChanged: false })
    expect(initReply.result.hostCapabilities).not.toHaveProperty('message')
    expect(initReply.result.hostCapabilities).not.toHaveProperty('updateModelContext')
    expect(initReply.result.hostContext.theme).toBe('dark')
    expect(initReply.result.hostContext.availableDisplayModes).toEqual(['inline', 'fullscreen'])
    expect(initReply.result.hostContext.styles.variables['--color-background-primary']).toContain('light-dark(')

    // View sends ui/notifications/initialized -> flushes queued partial, single tool-input, tool-result.
    h.sendFromFrame({ jsonrpc: '2.0', method: 'ui/notifications/initialized', params: {} })
    expect(h.bridge.isInitialized()).toBe(true)
    expect(h.onInitialized).toHaveBeenCalledTimes(1)
    const methods = h.posted.slice(1).map((m) => (m as { method?: string }).method)
    expect(methods).toEqual([
      'ui/notifications/tool-input-partial',
      'ui/notifications/tool-input',
      'ui/notifications/tool-result',
    ])
  })

  test('ignores messages from foreign window sources and rejects deferred or unknown methods', () => {
    const h = makeHarness()
    const foreignWindow = { postMessage: vi.fn() }
    h.bridge.handleMessage({
      source: foreignWindow,
      data: { jsonrpc: '2.0', id: 1, method: 'ui/initialize', params: {} },
    })
    expect(h.posted).toHaveLength(0)

    // Deferred v1.1 methods are rejected with JSON-RPC -32601.
    h.sendFromFrame({ jsonrpc: '2.0', id: 'm1', method: 'ui/message', params: { content: 'hi' } })
    h.sendFromFrame({ jsonrpc: '2.0', id: 'm2', method: 'ui/update-model-context', params: {} })
    expect(h.posted).toEqual([
      { jsonrpc: '2.0', id: 'm1', error: { code: -32601, message: 'Method not found: ui/message' } },
      { jsonrpc: '2.0', id: 'm2', error: { code: -32601, message: 'Method not found: ui/update-model-context' } },
    ])
  })

  test('size-changed, ping, display-mode (inline/fullscreen, pip returns current), open-link gating, and error cap', () => {
    const h = makeHarness()

    h.sendFromFrame({ jsonrpc: '2.0', method: 'ui/notifications/size-changed', params: { height: 480 } })
    expect(h.onHeight).toHaveBeenCalledWith(480)

    h.sendFromFrame({ jsonrpc: '2.0', id: 'p1', method: 'ping' })
    expect(h.posted.at(-1)).toEqual({ jsonrpc: '2.0', id: 'p1', result: {} })

    h.sendFromFrame({ jsonrpc: '2.0', id: 'd1', method: 'ui/request-display-mode', params: { mode: 'fullscreen' } })
    expect(h.onDisplayMode).toHaveBeenCalledWith('fullscreen')
    expect(h.posted.at(-1)).toEqual({ jsonrpc: '2.0', id: 'd1', result: { mode: 'fullscreen' } })

    // `pip` unsupported in v1 -> returns current mode without calling onDisplayMode.
    h.sendFromFrame({ jsonrpc: '2.0', id: 'd2', method: 'ui/request-display-mode', params: { mode: 'pip' } })
    expect(h.onDisplayMode).toHaveBeenCalledTimes(1)
    expect(h.posted.at(-1)).toEqual({ jsonrpc: '2.0', id: 'd2', result: { mode: 'fullscreen' } })

    // Non-http(s) links are rejected.
    h.sendFromFrame({ jsonrpc: '2.0', id: 'l1', method: 'ui/open-link', params: { url: 'javascript:alert(1)' } })
    expect(h.onOpenLink).not.toHaveBeenCalled()
    expect((h.posted.at(-1) as { error?: { code: number } }).error?.code).toBe(-32602)

    // Unfocused or without user activation -> link not opened, still answered cleanly.
    h.setFocused(false)
    h.sendFromFrame({ jsonrpc: '2.0', id: 'l2', method: 'ui/open-link', params: { url: 'https://example.com' } })
    expect(h.onOpenLink).not.toHaveBeenCalled()
    expect(h.posted.at(-1)).toEqual({ jsonrpc: '2.0', id: 'l2', result: {} })

    // Focused + user activation -> opens https link.
    h.setFocused(true)
    h.sendFromFrame({ jsonrpc: '2.0', id: 'l3', method: 'ui/open-link', params: { url: 'https://example.com' } })
    expect(h.onOpenLink).toHaveBeenCalledWith('https://example.com')

    // Error log cap: 20 lines × 500 chars; info logs ignored.
    h.sendFromFrame({ jsonrpc: '2.0', method: 'notifications/message', params: { level: 'info', data: 'ignored' } })
    expect(h.onError).not.toHaveBeenCalled()
    for (let i = 0; i < 25; i++) {
      h.sendFromFrame({
        jsonrpc: '2.0',
        method: 'notifications/message',
        params: { level: 'error', data: `${i}-${'x'.repeat(600)}` },
      })
    }
    expect(h.onError).toHaveBeenCalledTimes(20)
    expect((h.onError.mock.calls[0]?.[0] as string).length).toBe(500)
  })

  test('proxies tools/call and resources/read and maps rejections to JSON-RPC -32000', async () => {
    const h = makeHarness()
    h.sendFromFrame({
      jsonrpc: '2.0',
      id: 't1',
      method: 'tools/call',
      params: { name: 'query', arguments: { limit: 5 } },
    })
    await vi.waitFor(() => expect(h.posted).toHaveLength(1))
    expect(h.callTool).toHaveBeenCalledWith('query', { limit: 5 })
    expect(h.posted[0]).toEqual({
      jsonrpc: '2.0',
      id: 't1',
      result: { content: [{ type: 'text', text: 'ok' }], structuredContent: { count: 42 }, isError: false },
    })

    h.callTool.mockRejectedValueOnce(new Error('MCP server disconnected'))
    h.sendFromFrame({ jsonrpc: '2.0', id: 't2', method: 'tools/call', params: { name: 'query', arguments: {} } })
    await vi.waitFor(() => expect(h.posted).toHaveLength(2))
    expect(h.posted[1]).toEqual({
      jsonrpc: '2.0',
      id: 't2',
      error: { code: -32000, message: 'MCP server disconnected' },
    })

    h.sendFromFrame({ jsonrpc: '2.0', id: 'r1', method: 'resources/read', params: { uri: 'ui://demo/data.json' } })
    await vi.waitFor(() => expect(h.posted).toHaveLength(3))
    expect(h.readResource).toHaveBeenCalledWith('ui://demo/data.json')
    expect(h.posted[2]).toEqual({
      jsonrpc: '2.0',
      id: 'r1',
      result: { contents: [{ uri: 'ui://demo/data.json', text: '{}' }] },
    })
  })

  test('teardown sends ui/resource-teardown and resolves on reply or timeout grace', async () => {
    const h = makeHarness()
    h.sendFromFrame({ jsonrpc: '2.0', method: 'ui/notifications/initialized', params: {} })

    const p = h.bridge.teardown(500)
    const req = h.posted.at(-1) as { id: string; method: string }
    expect(req.method).toBe('ui/resource-teardown')
    h.sendFromFrame({ jsonrpc: '2.0', id: req.id, result: {} })
    await p

    // Timeout grace when view does not answer.
    vi.useFakeTimers()
    const p2 = h.bridge.teardown(500)
    let done = false
    void p2.then(() => {
      done = true
    })
    await vi.advanceTimersByTimeAsync(499)
    expect(done).toBe(false)
    await vi.advanceTimersByTimeAsync(2)
    await p2
    expect(done).toBe(true)
    vi.useRealTimers()
  })

  test('CSP validator and meta CSP builder strip unsafe origins and injection attempts', () => {
    expect(validateCspDomain('https://api.example.com')).toBe('https://api.example.com')
    expect(validateCspDomain('wss://stream.example.com:8443')).toBe('wss://stream.example.com:8443')
    expect(validateCspDomain('https://*.cdn.example.com')).toBe('https://*.cdn.example.com')
    for (const bad of [
      'http://insecure.example.com',
      '*',
      'https://*.com',
      'https://example.com/path',
      "https://example.com; script-src 'unsafe-eval'",
      'javascript:alert(1)',
    ]) {
      expect(validateCspDomain(bad)).toBeNull()
    }

    const policy = buildMetaCsp({
      connectDomains: ['https://api.example.com', "https://bad.com; script-src 'unsafe-eval'"],
      resourceDomains: ['https://*.cdn.example.com', 'http://no.example.com'],
    })
    expect(policy).toContain('connect-src https://api.example.com')
    expect(policy).toContain("script-src 'self' 'unsafe-inline' https://*.cdn.example.com")
    expect(policy).not.toContain('unsafe-eval')
    expect(policy).not.toContain('http://no.example.com')

    const injected = injectMetaCsp('<html><head><title>App</title></head><body>Hi</body></html>', {})
    expect(injected).toContain('<meta http-equiv="Content-Security-Policy"')
    expect(injected).toContain("connect-src 'none'")
  })

  test('repairPartialToolArgs repairs incomplete JSON objects gracefully', () => {
    expect(repairPartialToolArgs('{"title": "Sales", "rows": [1, 2')).toEqual({ title: 'Sales', rows: [1, 2] })
    expect(repairPartialToolArgs('')).toBeNull()
  })
})
