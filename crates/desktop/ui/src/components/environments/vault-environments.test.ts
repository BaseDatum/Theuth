import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { isRedirect } from '@tanstack/react-router'
import type * as Router from '@tanstack/react-router'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { VaultView } from '@/components/library/secrets/VaultView'
import { routeTarget } from '@/components/settings/route-target'
import type * as Rpc from '@/lib/rpc'
import { availableViews, validateViewPath } from '@/lib/view-catalog'
import { viewTitle } from '@/lib/view-title'
import { Route as LegacyEnvDetailRoute } from '@/routes/settings.environments.$name'
import { useConnection } from '@/store/connection'
import { EnvironmentsSettings } from './EnvironmentsSettings'
import type { EnvironmentSummary } from './types'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  api: {
    list_secrets: vi.fn(async () => ({ key_store: 'keychain', secrets: [] })),
    list_secret_connections: vi.fn(async () => []),
    list_sends: vi.fn(async () => []),
    list_environments: vi.fn(async (): Promise<EnvironmentSummary[]> => [
      {
        name: 'staging-aws',
        title: 'Staging AWS',
        parent: 'machine',
        color: 'blue',
        status: 'approved',
        rules: 'normal',
        fence: 'open',
        guard: 'sandboxed',
        auto_off: null,
        primitive_counts: { var: 1, secret: 1, file: 0, path: 0, host: 0, mcp: 0 },
        checks_passed: true,
        active_sessions: [],
      },
      {
        name: 'draft-k8s',
        title: 'Draft K8s',
        parent: 'machine',
        color: 'neutral',
        status: 'draft',
        rules: 'normal',
        fence: 'standard',
        guard: 'sandboxed',
        auto_off: null,
        primitive_counts: { var: 0, secret: 0, file: 1, path: 0, host: 0, mcp: 0 },
        checks_passed: null,
        active_sessions: [],
      },
    ]),
    get_machine_inventory: vi.fn(async () => ({
      engine: 'mac-studio',
      scanned_at_ms: 1700000000000,
      items: [{ kind: 'aws_profile', name: 'staging', detail: '', paths: ['~/.aws'] }],
    })),
  },
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to, params, ...rest }: { children?: ReactNode; to?: string; params?: Record<string, string>; [k: string]: unknown }) => {
    const href = (to ?? '#').replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params?.[key] ?? ''))
    return h('a', { href, ...rest }, children)
  },
  useNavigate: () => mocks.navigate,
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => mocks.api,
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), {
    error: vi.fn(),
    info: vi.fn(),
    message: vi.fn(),
    success: vi.fn(),
  }),
}))

let root: Root | null = null
let host: HTMLDivElement | null = null
let qc: QueryClient | null = null

async function mount(node: ReactNode) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc! }, node))
  })
  for (let i = 0; i < 3; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20))
    })
  }
  return host
}

beforeEach(() => {
  vi.clearAllMocks()
  useConnection.setState({
    api: mocks.api as never,
    client: null,
    discovery: { phase: 'legacy', capabilities: null, document: null, unavailable: new Set() },
  })
})

afterEach(async () => {
  if (root) {
    await act(async () => {
      root!.unmount()
    })
    root = null
  }
  host?.remove()
  host = null
  qc?.clear()
  qc = null
  useConnection.setState({ api: null, client: null })
  document.body.innerHTML = ''
})

describe('Vault Secrets & Environments tabs', () => {
  test('Vault renders both Secrets and Environments tabs and switches cleanly', async () => {
    const onTabChange = vi.fn()
    const container = await mount(h(VaultView, { tab: 'secrets', onTabChange }))

    const tabs = [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')]
    expect(tabs.map((t) => t.textContent?.trim())).toEqual(['Secrets', 'Environments'])
    expect(tabs[0]?.getAttribute('data-state')).toBe('active')
    expect(tabs[1]?.getAttribute('data-state')).toBe('inactive')
    expect(container.querySelector('[data-vault-split-view]')).not.toBeNull()
    expect(container.querySelector('[data-vault-environments-view]')).toBeNull()

    // Clicking the Environments tab triggers onTabChange('environments').
    await act(async () => {
      tabs[1]!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }))
      tabs[1]!.click()
    })
    expect(onTabChange).toHaveBeenCalledWith('environments')
  })

  test('Vault Environments tab (/vault/environments) renders Machine root, approved environments, drafts, and /vault/environments/$name links', async () => {
    const container = await mount(h(VaultView, { tab: 'environments' }))

    const tabs = [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')]
    expect(tabs.map((t) => t.textContent?.trim())).toEqual(['Secrets', 'Environments'])
    expect(tabs[1]?.getAttribute('data-state')).toBe('active')
    expect(container.querySelector('[data-vault-environments-view]')).not.toBeNull()
    expect(container.querySelector('[data-vault-split-view]')).toBeNull()

    expect(container.textContent).toContain('Machine')
    expect(container.textContent).toContain('1 discovered item')
    expect(container.textContent).toContain('Staging AWS')
    expect(container.textContent).toContain('Drafts (1)')
    expect(container.textContent).toContain('Draft K8s')

    const hrefs = [...container.querySelectorAll<HTMLAnchorElement>('a')].map((a) => a.getAttribute('href'))
    expect(hrefs).toContain('/vault/environments/machine')
    expect(hrefs).toContain('/vault/environments/staging-aws')
    expect(hrefs).toContain('/vault/environments/draft-k8s')
  })

  test('Settings › Security › Environments shows global Machine inventory settings and links to Vault', async () => {
    const container = await mount(h(EnvironmentsSettings, { focus: null, progress: null }))

    expect(container.textContent).toContain('Manage environments in Vault')
    expect(container.textContent).toContain('Machine inventory')
    expect(container.textContent).toContain('mac-studio')
    expect(container.textContent).toContain('1 discovered item')
    // Per-environment editing list (approved/draft rows) is no longer in Settings.
    expect(container.textContent).not.toContain('Staging AWS')
    expect(container.textContent).not.toContain('Draft K8s')

    const hrefs = [...container.querySelectorAll<HTMLAnchorElement>('a')].map((a) => a.getAttribute('href'))
    expect(hrefs).toContain('/vault/environments')
    expect(hrefs).toContain('/vault/environments/machine')
  })

  test('legacy /settings/environments and /settings/environments/$name redirect to Vault', () => {
    expect(routeTarget('environments', {})).toEqual({
      kind: 'page',
      to: '/vault/environments',
      search: {},
    })
    expect(routeTarget('environments', { session: 's-42' })).toEqual({
      kind: 'page',
      to: '/vault/environments',
      search: { session: 's-42' },
    })

    let thrown: unknown
    try {
      LegacyEnvDetailRoute.options.beforeLoad!({ params: { name: 'staging-aws' } } as never)
    } catch (e) {
      thrown = e
    }
    expect(isRedirect(thrown)).toBe(true)
    expect((thrown as { options: unknown }).options).toMatchObject({
      to: '/vault/environments/$name',
      params: { name: 'staging-aws' },
      replace: true,
    })
  })

  test('view-catalog and viewTitle point Environments at /vault/environments', () => {
    const entry = availableViews().find((v) => v.title === 'Environments')
    expect(entry).toMatchObject({
      path: '/vault/environments',
      group: 'vault',
      detail_template: '/vault/environments/<name>',
    })
    expect(validateViewPath('/vault/environments')).toEqual({ ok: true, normalized: '/vault/environments' })
    expect(validateViewPath('/vault/environments/machine')).toEqual({
      ok: true,
      normalized: '/vault/environments/machine',
    })
    expect(validateViewPath('/vault/environments/staging-aws')).toEqual({
      ok: true,
      normalized: '/vault/environments/staging-aws',
    })
    expect(viewTitle('/vault/environments')).toBe('Environments')
    expect(viewTitle('/vault/environments/staging-aws')).toBe('Environments')
    expect(viewTitle('/vault')).toBe('Vault')
  })
})
