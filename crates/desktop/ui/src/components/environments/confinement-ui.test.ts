// 232 confinement visibility UI tests:
// - Sandboxed badge driven by effective guard (never stored policy.guard); Machine shows none
// - Detail page Policy card confinement line + collapsible "Hidden from the chat" list
// - Fence -> Network relabels across policy card, popover rows, and editor picker
// - Popover footnote when any active environment is sandboxed
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Router from '@tanstack/react-router'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import type * as Rpc from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { EnvFenceBadge, EnvGuardBadge, EnvSandboxedBadge } from './Badges'
import { DraftEnvChipsBar, EnvChipsBar } from './EnvChipsBar'
import { EnvironmentDetailPage } from './EnvironmentDetailPage'
import { EnvironmentsPanel } from './EnvironmentsPopover'
import { EnvironmentEditor } from './PrimitiveEditor'
import { VaultEnvironmentsView } from './VaultEnvironmentsView'
import { FENCE_META, emptyEnvironment } from './helpers'
import type { ActiveEnvSummary, Environment, EnvironmentSummary, SessionEnvironmentsState } from './types'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  api: {} as Record<string, unknown>,
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to, params, ...rest }: { children?: ReactNode; to?: string; params?: Record<string, string>; [k: string]: unknown }) => {
    const href = (to ?? '#').replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params?.[key] ?? ''))
    return h('a', { href, ...rest }, children)
  },
  useNavigate: () => mocks.navigate,
  useRouterState: () => '/vault/environments/k8s-rwx',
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
    warning: vi.fn(),
  }),
}))

const K8S_ENV_DETAIL: Environment = {
  name: 'k8s-rwx',
  title: 'K8s RWX',
  parent: 'machine',
  color: 'blue',
  status: 'approved',
  created_by: 'human',
  primitives: [
    { kind: 'path', glob: '~/.kube/config', access: 'read' },
    { kind: 'path', glob: '~/.kube/rwx/**', access: 'read' },
  ],
  policy: {
    rules: 'normal',
    fence: 'open',
    // Stored policy.guard is 'off' — UI must use derived effective `guard: 'sandboxed'`.
    guard: 'off',
    auto_off: null,
    inherit_to_subagents: false,
  },
  checks: null,
  revision: 1,
  approved_revision: 1,
  guard: 'sandboxed',
  hidden_paths: ['~/.aws/credentials', '~/.config/gcloud', 'theuth data'],
}

const K8S_SUMMARY: EnvironmentSummary = {
  name: 'k8s-rwx',
  title: 'K8s RWX',
  parent: 'machine',
  color: 'blue',
  status: 'approved',
  rules: 'normal',
  fence: 'open',
  guard: 'sandboxed',
  hidden_paths: ['~/.aws/credentials', '~/.config/gcloud', 'theuth data'],
  auto_off: null,
  primitive_counts: { var: 0, secret: 0, file: 0, path: 2, host: 0, mcp: 0 },
  checks_passed: true,
  active_sessions: [],
}

const PROD_SUMMARY: EnvironmentSummary = {
  name: 'prod-strict',
  title: 'Prod Strict',
  parent: 'machine',
  color: 'orange',
  status: 'approved',
  rules: 'ask_all',
  fence: 'strict',
  guard: 'sandboxed',
  hidden_paths: ['~/.config/gcloud', 'theuth data'],
  auto_off: '30m',
  primitive_counts: { var: 0, secret: 0, file: 0, path: 0, host: 1, mcp: 0 },
  checks_passed: true,
  active_sessions: [],
}

let root: Root | null = null
let host: HTMLDivElement | null = null
let qc: QueryClient | null = null

async function mount(node: ReactNode) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc! }, h(TooltipProvider, null, node)))
  })
  for (let i = 0; i < 3; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20))
    })
  }
  return host
}

beforeEach(() => {
  localStorage.clear()
  mocks.navigate.mockReset()
  useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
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

describe('Sandboxed badge & Network fence relabels', () => {
  test('EnvSandboxedBadge and EnvGuardBadge render Sandboxed with shield icon for sandboxed and nothing for off', () => {
    const sandboxedHtml = renderToStaticMarkup(h(EnvSandboxedBadge, { guard: 'sandboxed' }))
    expect(sandboxedHtml).toContain('Sandboxed')
    expect(sandboxedHtml).toContain('data-env-sandboxed-badge')
    expect(sandboxedHtml).toContain('<svg')

    expect(renderToStaticMarkup(h(EnvSandboxedBadge, { guard: 'off' }))).toBe('')
    expect(renderToStaticMarkup(h(EnvSandboxedBadge, { guard: null }))).toBe('')
    expect(renderToStaticMarkup(h(EnvGuardBadge, { guard: 'off' }))).toBe('')
    expect(renderToStaticMarkup(h(EnvGuardBadge, { guard: 'sandboxed' }))).toContain('Sandboxed')
  })

  test('EnvFenceBadge uses Network labels instead of Fence labels', () => {
    expect(renderToStaticMarkup(h(EnvFenceBadge, { fence: 'open' }))).toContain('network: normal')
    expect(renderToStaticMarkup(h(EnvFenceBadge, { fence: 'open', full: true }))).toContain('Network: normal')
    expect(renderToStaticMarkup(h(EnvFenceBadge, { fence: 'standard' }))).toContain('network: public only (no LAN)')
    expect(renderToStaticMarkup(h(EnvFenceBadge, { fence: 'strict' }))).toContain('network: listed hosts only')
    expect(FENCE_META.open.shortLabel).not.toContain('fence')
  })

  test('EnvChipsBar shows Sandboxed badge on active sandboxed chips, omits it for off/machine, and DraftEnvChipsBar mirrors effective guard', async () => {
    const active: ActiveEnvSummary[] = [
      {
        name: 'k8s-rwx',
        title: 'K8s RWX',
        parent: 'machine',
        color: 'blue',
        rules: 'normal',
        fence: 'open',
        guard: 'sandboxed',
        expires_at_ms: null,
      },
      {
        name: 'machine',
        title: 'Machine',
        parent: '',
        color: 'neutral',
        rules: 'normal',
        fence: 'open',
        guard: 'off',
        expires_at_ms: null,
      },
    ]

    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'get_session_environments') {
            return { active, inherited: [], pending_off: [], running_jobs: {}, available: [] }
          }
          if (method === 'list_environments') return [K8S_SUMMARY]
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    const container = await mount(h(EnvChipsBar, { session: 'sess-1', active }))
    const chips = [...container.querySelectorAll<HTMLElement>('[data-env-chip-variant]')]
    expect(chips).toHaveLength(2)
    expect(chips[0]?.querySelector('[data-env-sandboxed-badge]')?.textContent).toContain('Sandboxed')
    expect(chips[1]?.querySelector('[data-env-sandboxed-badge]')).toBeNull()

    // Draft chips also display the Sandboxed badge from effective guard.
    await act(async () => {
      root!.unmount()
    })
    root = null
    host?.remove()
    host = null

    useDrafts.setState({
      by: { '': EMPTY },
      edits: {},
      pick: NO_PICK,
      settings: { create: { environments: ['k8s-rwx'] } },
      opening: null,
    })

    const draftContainer = await mount(h(DraftEnvChipsBar, {}))
    const draftBadge = draftContainer.querySelector('[data-env-sandboxed-badge]')
    expect(draftBadge).not.toBeNull()
    expect(draftBadge?.textContent).toContain('Sandboxed')
  })

  test('Vault › Environments shows Sandboxed badge on child rows and none on Machine root', async () => {
    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'list_environments') return [K8S_SUMMARY]
          if (method === 'get_machine_inventory') {
            return { engine: 'mac', scanned_at_ms: 1700000000000, items: [] }
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    const container = await mount(h(VaultEnvironmentsView, {}))
    const machineLink = container.querySelector<HTMLAnchorElement>('a[href="/vault/environments/machine"]')
    const k8sLink = container.querySelector<HTMLAnchorElement>('a[href="/vault/environments/k8s-rwx"]')
    expect(machineLink).not.toBeNull()
    expect(k8sLink).not.toBeNull()
    expect(machineLink!.querySelector('[data-env-sandboxed-badge]')).toBeNull()
    expect(k8sLink!.querySelector('[data-env-sandboxed-badge]')?.textContent).toContain('Sandboxed')
    expect(k8sLink!.textContent).toContain('network: normal')
  })
})

describe('EnvironmentDetailPage confinement & hidden paths', () => {
  test('renders Sandboxed badge from effective guard (ignoring stored policy.guard: off), Policy card Network: normal, and collapsible Hidden from the chat list', async () => {
    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'get_environment') return K8S_ENV_DETAIL
          if (method === 'list_environments') return [K8S_SUMMARY]
          if (method === 'get_machine_inventory') {
            return {
              engine: 'mac',
              scanned_at_ms: 1700000000000,
              items: [
                { kind: 'gcloud_config', name: 'default', detail: '', paths: ['~/.config/gcloud'] },
              ],
            }
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    const container = await mount(h(EnvironmentDetailPage, { name: 'k8s-rwx' }))

    // Header badge driven by effective guard ('sandboxed'), ignoring stored policy.guard ('off').
    const header = container.querySelector('header')
    expect(header?.querySelector('[data-env-sandboxed-badge]')?.textContent).toContain('Sandboxed')
    expect(header?.textContent).toContain('network: normal')
    expect(header?.textContent).not.toContain('fence: open')

    // Policy card confinement line & relabeled Network value.
    const policyCard = container.querySelector<HTMLElement>('[data-env-policy-card]')
    expect(policyCard).not.toBeNull()
    expect(policyCard!.textContent).toContain('Sandboxed — a chat with this on is confined to it')
    expect(policyCard!.textContent).toContain('Network: normal')
    expect(policyCard!.textContent).not.toContain('Fence:')

    // Collapsible "Hidden from the chat" section.
    const hiddenSection = policyCard!.querySelector<HTMLElement>('[data-env-hidden-paths]')
    expect(hiddenSection).not.toBeNull()
    expect(hiddenSection!.textContent).toContain('Hidden from the chat')
    expect(hiddenSection!.textContent).toContain('(3)')
    expect(hiddenSection!.textContent).toContain(
      "Credential locations on this machine this environment doesn't list. Add a path to keep one.",
    )

    // Collapsed initially.
    const toggleBtn = hiddenSection!.querySelector<HTMLButtonElement>('button')
    expect(toggleBtn?.getAttribute('aria-expanded')).toBe('false')
    expect(hiddenSection!.querySelector('ul')).toBeNull()

    // Click to expand and verify hidden_paths items render.
    await act(async () => {
      toggleBtn!.click()
    })
    expect(toggleBtn?.getAttribute('aria-expanded')).toBe('true')
    const listText = hiddenSection!.querySelector('ul')?.textContent ?? ''
    expect(listText).toContain('~/.aws/credentials')
    expect(listText).toContain('~/.config/gcloud')
    expect(listText).toContain('theuth data')
  })

  test('Machine detail page shows no Sandboxed badge and renders Not sandboxed in Policy card', async () => {
    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'get_machine_inventory') {
            return { engine: 'mac', scanned_at_ms: 1700000000000, items: [] }
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    const container = await mount(h(EnvironmentDetailPage, { name: 'machine' }))
    expect(container.querySelector('[data-env-sandboxed-badge]')).toBeNull()
    const policyCard = container.querySelector<HTMLElement>('[data-env-policy-card]')
    expect(policyCard).not.toBeNull()
    expect(policyCard!.textContent).toContain('Not sandboxed')
    expect(policyCard!.textContent).toContain('Network: normal')
    expect(policyCard!.querySelector('[data-env-hidden-paths]')).toBeNull()
  })
})

describe('EnvironmentsPopover & PrimitiveEditor relabels and confinement footnote', () => {
  test('popover shows Sandboxed badge, network tags, and confinement footnote only when a sandboxed env is active', async () => {
    let sessionState: SessionEnvironmentsState = {
      active: [],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }

    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'list_environments') return [K8S_SUMMARY, PROD_SUMMARY]
          if (method === 'get_session_environments') return sessionState
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    // No active environments -> no footnote.
    const container1 = await mount(
      h(EnvironmentsPanel, { session: 'sess-1', open: true, onClose: vi.fn() }),
    )
    expect(container1.textContent).toContain('Sandboxed')
    expect(container1.textContent).toContain('network: normal')
    expect(container1.textContent).toContain('network: listed hosts only')
    expect(container1.textContent).not.toContain('fence: open')
    expect(container1.querySelector('[data-environments-confined-footnote]')).toBeNull()

    await act(async () => {
      root!.unmount()
    })
    root = null
    host?.remove()
    host = null

    // With an active sandboxed environment -> footnote appears.
    sessionState = {
      active: [
        {
          name: 'k8s-rwx',
          title: 'K8s RWX',
          parent: 'machine',
          color: 'blue',
          rules: 'normal',
          fence: 'open',
          guard: 'sandboxed',
          expires_at_ms: null,
        },
      ],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }

    const container2 = await mount(
      h(EnvironmentsPanel, { session: 'sess-1', open: true, onClose: vi.fn() }),
    )
    const footnote = container2.querySelector('[data-environments-confined-footnote]')
    expect(footnote).not.toBeNull()
    expect(footnote!.textContent).toContain('This chat is confined to its environments.')
  })

  test('PrimitiveEditor labels the fence picker Network with the three network values while keeping stored fence slugs', async () => {
    const draft = emptyEnvironment('k8s-rwx', 'K8s RWX')
    const updates: Environment[] = []
    useConnection.setState({ client: null, api: null })

    const container = await mount(
      h(EnvironmentEditor, {
        draft,
        onChange: (next) => updates.push(next),
      }),
    )

    expect(container.textContent).toContain('Network: normal')
    expect(container.textContent).toContain('Network: public only (no LAN)')
    expect(container.textContent).toContain('Network: listed hosts only')
    expect(container.textContent).not.toContain('Open (default)')

    const stdBtn = [...container.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('Network: public only (no LAN)'),
    )
    const strictBtn = [...container.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('Network: listed hosts only'),
    )
    expect(stdBtn).toBeDefined()
    expect(strictBtn).toBeDefined()

    await act(async () => {
      stdBtn!.click()
      strictBtn!.click()
    })
    expect(updates[0]?.policy.fence).toBe('standard')
    expect(updates[1]?.policy.fence).toBe('strict')
  })
})
