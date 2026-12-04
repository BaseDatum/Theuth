import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import {
  MCP_EDGE_METHODS,
  type McpEdgeEnabled,
  type McpEdgeStatus,
  type McpEdgeToken,
  mcpEdgeApi,
} from '@/lib/mcp-edge-wire'
import { notify as toast } from '@/lib/notify'
import { copySecret } from '@/lib/secret-clipboard'
import { RpcError } from '@/rpc/client'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { usePublicShares } from '@/store/public-shares'
import { dispatch } from '@/store/sessions'
import { McpEdgeSection, REVEAL_HIDE_MS, formatLastCall } from './McpEdgeSection'
import { PublicMcpRow } from './Sharing'

const navigate = vi.hoisted(() => vi.fn())

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useRouter: () => ({ navigate }),
}))
vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), warning: vi.fn(), message: vi.fn() }),
}))
vi.mock('@/lib/secret-clipboard', () => ({
  copySecret: vi.fn(async () => undefined),
}))

const FULL_TOKEN = `thmcp_${'a1b2'.repeat(16)}`
const ROTATED_TOKEN = `thmcp_${'c3d4'.repeat(16)}`

const offStatus = (over: Partial<McpEdgeStatus> = {}): McpEdgeStatus => ({
  state: 'off',
  host: null,
  url: null,
  engine: null,
  share_id: null,
  expires_ms: null,
  live_ms: null,
  token_preview: null,
  last_call_ms: null,
  sharing_enabled: true,
  edge_configured: true,
  ...over,
})

const liveStatus = (over: Partial<McpEdgeStatus> = {}): McpEdgeStatus => ({
  state: 'live',
  host: 'mcp.sky.tun.zip',
  url: 'https://mcp.sky.tun.zip/mcp',
  engine: 'e1',
  share_id: 's-mcp-1',
  expires_ms: Date.now() + 7 * 3_600_000 + 15 * 60_000 + 30_000,
  live_ms: Date.now() - 45 * 60_000,
  token_preview: 'thmcp_a1b2…',
  last_call_ms: Date.now() - 5 * 60_000,
  sharing_enabled: true,
  edge_configured: true,
  ...over,
})

function setupClient(answer: Record<string, (params: unknown[]) => unknown>, methods: readonly string[] = MCP_EDGE_METHODS) {
  const calls: [string, unknown[]][] = []
  const c = {
    call: async (method: string, params: unknown[]) => {
      calls.push([method, params])
      const f = answer[method]
      if (!f) throw new RpcError(-32601, 'Method not found')
      return f(params)
    },
  }
  useConnection.setState({
    client: c as never,
    discovery: {
      phase: 'ready',
      capabilities: null,
      unavailable: new Set(),
      document: {
        methods: methods.map((name) => ({ name, params: [], result: { schema: {} } })),
        'x-theuth': { events: [], subscriptions: [] },
      } as never,
    },
  })
  return calls
}

let root: Root | undefined
let writeText: ReturnType<typeof vi.fn>

beforeEach(() => {
  vi.clearAllMocks()
  writeText = vi.fn(async () => undefined)
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
})

afterEach(async () => {
  vi.useRealTimers()
  await act(async () => root?.unmount())
  root = undefined
  document.body.innerHTML = ''
  usePublicShares.getState().reset()
  useConnection.setState({ client: null, api: null, discovery: disconnected() })
})

async function mount(Component: Parameters<typeof h>[0]) {
  const div = document.createElement('div')
  document.body.append(div)
  root = createRoot(div)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(Component as never))))
  return qc
}

const text = () => document.body.textContent ?? ''
const buttonByText = (label: string) =>
  [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === label)

test('237 wire: mcpEdgeApi calls the exact RPC method names and positional param shapes', async () => {
  const calls: [string, unknown[]][] = []
  const wire = mcpEdgeApi({
    call: async <T,>(method: string, params: unknown[]): Promise<T> => {
      calls.push([method, params])
      return {} as T
    },
  })
  await wire.status()
  await wire.enable('24h')
  await wire.enable(null, 'sky')
  await wire.disable()
  await wire.rotate()
  await wire.reveal()
  expect(calls).toEqual([
    ['mcp_edge_status', []],
    ['mcp_edge_enable', ['24h', null]],
    ['mcp_edge_enable', [null, 'sky']],
    ['mcp_edge_disable', []],
    ['mcp_edge_rotate_token', []],
    ['mcp_edge_reveal_token', []],
  ])
})

test('237 helper: formatLastCall formats just now, minutes, hours, days and null', () => {
  const now = 1_700_000_000_000
  expect(formatLastCall(null, now)).toBeNull()
  expect(formatLastCall(now - 20_000, now)).toBe('last call just now')
  expect(formatLastCall(now - 5 * 60_000, now)).toBe('last call 5 min ago')
  expect(formatLastCall(now - 2 * 3_600_000, now)).toBe('last call 2 h ago')
  expect(formatLastCall(now - 3 * 86_400_000, now)).toBe('last call 3 d ago')
})

test('237 off state: shows explanation, expiry chips (8h default), enables with selected expiry and reveals token once', async () => {
  let current: McpEdgeStatus = offStatus()
  const calls = setupClient({
    mcp_edge_status: () => current,
    mcp_edge_enable: ([expiry, name]): McpEdgeEnabled => {
      expect(expiry).toBe('24h')
      expect(name).toBeNull()
      current = liveStatus()
      return { status: current, token: FULL_TOKEN }
    },
  })

  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(text()).toContain("Reach theuth's tools from any MCP client, anywhere, with a security code."))
  expect(buttonByText('8h')?.getAttribute('data-state')).toBe('on')
  expect(buttonByText('Expose over the edge')?.disabled).toBe(false)

  await act(async () => buttonByText('24h')!.click())
  expect(buttonByText('24h')?.getAttribute('data-state')).toBe('on')

  await act(async () => buttonByText('Expose over the edge')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe(FULL_TOKEN))
  expect(calls.filter(([m]) => m === 'mcp_edge_enable')).toEqual([['mcp_edge_enable', ['24h', null]]])
  expect(document.querySelector('[data-mcp-edge-fresh-hint]')?.textContent).toBe(
    'Copy it now — you can reveal it again here later.',
  )
  // Client setup preview stays masked even right after enable.
  expect(document.querySelector('[data-mcp-edge-preview]')?.textContent).toContain('thmcp_a1b2••••')
  expect(document.querySelector('[data-mcp-edge-preview]')?.textContent).not.toContain(FULL_TOKEN)
})

test('237 off state: missing sharing/edge disables Expose and shows link to Public shares', async () => {
  setupClient({
    mcp_edge_status: () => offStatus({ sharing_enabled: false, edge_configured: true }),
  })
  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-prereq]')).not.toBeNull())
  expect(buttonByText('Expose over the edge')?.disabled).toBe(true)
  await act(async () => buttonByText('Open Public shares')!.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'sharing' } })
})

test('237 off state: terms refusal from mcp_edge_enable routes through useShareError and opens Terms prompt', async () => {
  setupClient({
    mcp_edge_status: () => offStatus(),
    mcp_edge_enable: () => {
      throw new RpcError(
        -32000,
        'accept the terms of tun.zip first (https://tun.zip/terms, revision 2026-11-23): Settings › Sharing',
      )
    },
  })
  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(buttonByText('Expose over the edge')).toBeDefined())
  await act(async () => buttonByText('Expose over the edge')!.click())
  await vi.waitFor(() =>
    expect(toast.error).toHaveBeenCalledWith('Accept the terms of tun.zip first: Settings › Sharing › Domains › Terms'),
  )
  expect(usePublicShares.getState().terms).toEqual({
    edge: 'tun.zip',
    url: 'https://tun.zip/terms',
    rev: '2026-11-23',
  })
})

test('237 live state: status, URL copy, masked token reveal + 20s auto-hide, Copy secret, Rotate, client setup Copy setup, and Turn off', async () => {
  let current: McpEdgeStatus = liveStatus()
  const calls = setupClient({
    mcp_edge_status: () => current,
    mcp_edge_reveal_token: (): McpEdgeToken => ({ token: FULL_TOKEN, token_preview: 'thmcp_a1b2…' }),
    mcp_edge_rotate_token: (): McpEdgeToken => {
      current = { ...current, token_preview: 'thmcp_c3d4…' }
      return { token: ROTATED_TOKEN, token_preview: 'thmcp_c3d4…' }
    },
    mcp_edge_disable: () => {
      current = offStatus()
      return current
    },
  })

  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-status="live"]')).not.toBeNull())
  const statusEl = document.querySelector('[data-mcp-edge-status="live"]')!
  expect(statusEl.textContent).toContain('Live')
  expect(statusEl.textContent).toContain('7h 15m left')
  expect(statusEl.textContent).toContain('last call 5 min ago')

  // Public URL + Copy
  expect(document.querySelector('[data-mcp-edge-url]')?.textContent).toBe('https://mcp.sky.tun.zip/mcp')
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Copy public URL"]')!.click())
  expect(writeText).toHaveBeenCalledWith('https://mcp.sky.tun.zip/mcp')

  // Security code masked initially
  expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe('thmcp_a1b2••••')

  // Reveal fetches token and auto-hides after 20s
  vi.useFakeTimers()
  await act(async () => buttonByText('Reveal')!.click())
  expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe(FULL_TOKEN)
  await act(async () => {
    vi.advanceTimersByTime(REVEAL_HIDE_MS)
  })
  expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe('thmcp_a1b2••••')
  vi.useRealTimers()

  // Copy security code uses copySecret
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Copy security code"]')!.click())
  expect(copySecret).toHaveBeenCalledWith(FULL_TOKEN)

  // Client setup picker switches previews (masked) and Copy setup fetches reveal & copies full snippet via copySecret
  await act(async () => buttonByText('Codex')!.click())
  expect(document.querySelector('[data-mcp-edge-preview]')?.textContent).toContain('[mcp_servers.theuth]')
  expect(document.querySelector('[data-mcp-edge-preview]')?.textContent).toContain('thmcp_a1b2••••')
  expect(document.querySelector('[data-mcp-edge-preview]')?.textContent).not.toContain(FULL_TOKEN)

  const revealsBefore = calls.filter(([m]) => m === 'mcp_edge_reveal_token').length
  vi.mocked(copySecret).mockClear()
  await act(async () => buttonByText('Copy setup')!.click())
  expect(calls.filter(([m]) => m === 'mcp_edge_reveal_token').length).toBe(revealsBefore + 1)
  expect(copySecret).toHaveBeenCalledWith(
    `[mcp_servers.theuth]\nurl = "https://mcp.sky.tun.zip/mcp"\nhttp_headers = { Authorization = "Bearer ${FULL_TOKEN}" }\n`,
  )

  // Rotate signs out clients, updates preview, toasts exact message
  await act(async () => buttonByText('Rotate')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe('thmcp_c3d4••••'))
  expect(toast.success).toHaveBeenCalledWith('New code — connected clients were signed out')

  // Turn off stops immediately with no extra confirmation
  await act(async () => buttonByText('Turn off')!.click())
  await vi.waitFor(() => expect(buttonByText('Expose over the edge')).toBeDefined())
  expect(calls.some(([m]) => m === 'mcp_edge_disable')).toBe(true)
})

test('237 pending and offline states show accurate status labels', async () => {
  setupClient({
    mcp_edge_status: () => liveStatus({ state: 'pending', expires_ms: null, last_call_ms: null }),
  })
  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-status="pending"]')?.textContent).toContain('Waiting for certificate…'))

  await act(async () => root?.unmount())
  document.body.innerHTML = ''
  setupClient({
    mcp_edge_status: () => liveStatus({ state: 'offline' }),
  })
  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-status="offline"]')?.textContent).toContain('Offline — reconnecting'))
})

test('237 Sharing › Public shares: compact PublicMcpRow renders state, URL copy, Expose/Stop and Set up clients →', async () => {
  let current: McpEdgeStatus = offStatus()
  const calls = setupClient({
    mcp_edge_status: () => current,
    mcp_edge_enable: (): McpEdgeEnabled => {
      current = liveStatus()
      return { status: current, token: FULL_TOKEN }
    },
    mcp_edge_disable: () => {
      current = offStatus()
      return current
    },
  })

  await mount(PublicMcpRow)
  await vi.waitFor(() => expect(document.querySelector('[data-public-mcp-state="off"]')?.textContent).toContain('Off'))
  expect(text()).toContain('Public MCP server')

  await act(async () => buttonByText('Set up clients →')!.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'mcp' } })

  await act(async () => buttonByText('Expose')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-public-mcp-state="live"]')?.textContent).toContain('Live'))
  expect(calls.filter(([m]) => m === 'mcp_edge_enable')).toEqual([['mcp_edge_enable', [null, null]]])
  expect(document.querySelector('[data-public-mcp-url]')?.textContent).toBe('https://mcp.sky.tun.zip/mcp')

  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Copy public MCP URL"]')!.click())
  expect(writeText).toHaveBeenCalledWith('https://mcp.sky.tun.zip/mcp')

  await act(async () => buttonByText('Stop')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-public-mcp-state="off"]')).not.toBeNull())
})

test('237 live events: share.changed@1 (source="mcp") and share.status@1 refetch status, while non-mcp shares do not', async () => {
  let current: McpEdgeStatus = liveStatus({ state: 'pending', expires_ms: null, last_call_ms: null })
  const calls = setupClient({
    mcp_edge_status: () => current,
  })
  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-status="pending"]')).not.toBeNull())
  const before = calls.filter(([m]) => m === 'mcp_edge_status').length

  // Non-mcp share.changed@1 does NOT trigger a refetch.
  await act(async () => {
    dispatch([{ key: 'share.changed@1', event: { type: 'ShareChanged', share: { source: { port: 5173 } } } } as never])
  })
  expect(calls.filter(([m]) => m === 'mcp_edge_status').length).toBe(before)

  // source="mcp" share.changed@1 triggers a refetch and transitions pending -> live.
  current = liveStatus({ state: 'live' })
  await act(async () => {
    dispatch([{ key: 'share.changed@1', event: { type: 'ShareChanged', share: { source: 'mcp' } } } as never])
  })
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-status="live"]')).not.toBeNull())
  const afterChanged = calls.filter(([m]) => m === 'mcp_edge_status').length
  expect(afterChanged).toBeGreaterThan(before)

  // share.status@1 triggers a refetch and transitions live -> offline.
  current = liveStatus({ state: 'offline' })
  await act(async () => {
    dispatch([{ key: 'share.status@1', event: { type: 'ShareStatus', state: { state: 'dialing', attempt: 1 } } } as never])
  })
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-status="offline"]')).not.toBeNull())
  expect(calls.filter(([m]) => m === 'mcp_edge_status').length).toBeGreaterThan(afterChanged)
})

test('237 security: enable and rotate mutations never retain plaintext tokens in TanStack MutationCache or QueryCache', async () => {
  let current: McpEdgeStatus = offStatus()
  setupClient({
    mcp_edge_status: () => current,
    mcp_edge_enable: (): McpEdgeEnabled => {
      current = liveStatus()
      return { status: current, token: FULL_TOKEN }
    },
    mcp_edge_rotate_token: (): McpEdgeToken => {
      current = { ...current, token_preview: 'thmcp_c3d4…' }
      return { token: ROTATED_TOKEN, token_preview: 'thmcp_c3d4…' }
    },
  })

  const qc = await mount(McpEdgeSection)
  await vi.waitFor(() => expect(buttonByText('Expose over the edge')).toBeDefined())
  await act(async () => buttonByText('Expose over the edge')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe(FULL_TOKEN))

  await act(async () => buttonByText('Rotate')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe('thmcp_c3d4••••'))

  const mutations = qc.getMutationCache().getAll()
  expect(mutations.length).toBe(2)
  for (const m of mutations) {
    const serialized = JSON.stringify(m.state.data ?? null)
    expect(serialized).not.toContain(FULL_TOKEN)
    expect(serialized).not.toContain(ROTATED_TOKEN)
    expect(m.state.data).not.toHaveProperty('token')
  }
  for (const q of qc.getQueryCache().getAll()) {
    const serialized = JSON.stringify(q.state.data ?? null)
    expect(serialized).not.toContain(FULL_TOKEN)
    expect(serialized).not.toContain(ROTATED_TOKEN)
  }

  // Also check PublicMcpRow enable mutation does not cache the plaintext token.
  await act(async () => root?.unmount())
  document.body.innerHTML = ''
  current = offStatus()
  const qcRow = await mount(PublicMcpRow)
  await vi.waitFor(() => expect(buttonByText('Expose')).toBeDefined())
  await act(async () => buttonByText('Expose')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-public-mcp-state="live"]')).not.toBeNull())

  const rowMutations = qcRow.getMutationCache().getAll()
  expect(rowMutations.length).toBe(1)
  expect(JSON.stringify(rowMutations[0]!.state.data ?? null)).not.toContain(FULL_TOKEN)
  expect(rowMutations[0]!.state.data).not.toHaveProperty('token')
})

test('237 reveal race: stale in-flight reveal resolving after rotate is ignored', async () => {
  let current: McpEdgeStatus = liveStatus()
  let resolveReveal!: (tok: McpEdgeToken) => void
  setupClient({
    mcp_edge_status: () => current,
    mcp_edge_reveal_token: () =>
      new Promise<McpEdgeToken>((resolve) => {
        resolveReveal = resolve
      }),
    mcp_edge_rotate_token: (): McpEdgeToken => {
      current = { ...current, token_preview: 'thmcp_c3d4…' }
      return { token: ROTATED_TOKEN, token_preview: 'thmcp_c3d4…' }
    },
  })

  await mount(McpEdgeSection)
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe('thmcp_a1b2••••'))

  // Start reveal (stays pending).
  await act(async () => {
    buttonByText('Reveal')!.click()
  })
  expect(buttonByText('Revealing…')?.disabled).toBe(true)

  // Rotate completes while reveal is still in flight.
  await act(async () => buttonByText('Rotate')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-mcp-edge-token]')?.textContent).toBe('thmcp_c3d4••••'))

  // Now the stale reveal resolves with the old token; it must be ignored.
  await act(async () => {
    resolveReveal({ token: FULL_TOKEN, token_preview: 'thmcp_a1b2…' })
    await Promise.resolve()
  })
  const tokenEl = document.querySelector('[data-mcp-edge-token]')
  expect(tokenEl?.textContent).toBe('thmcp_c3d4••••')
  expect(tokenEl?.getAttribute('data-revealed')).toBeNull()
  expect(buttonByText('Reveal')?.disabled).toBe(false)
})
