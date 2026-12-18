// Environments popover regression tests: verifies both triggers (Composer `+` menu and
// EnvChipsBar "Pick another") open a Liquid-Glass-compliant Popover (never a Sheet/Dialog),
// restore focus on Escape, keep internal scrolling off PopoverContent, and preserve all
// sheet functionality (toggle, auto-off/extend, sign-in, remote disabling, modal dialogs).
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, type Mock, test, vi } from 'vitest'
import type * as Router from '@tanstack/react-router'
import { Composer, createOptions, PLAIN_DRAFT } from '@/components/chat/Composer'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { MAIN_ID } from '@/lib/lens'
import { usePanes } from '@/lib/panes'
import type * as Rpc from '@/lib/rpc'
import { queryKeys } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { EnvChipsBar } from './EnvChipsBar'
import { EnvironmentsPopover } from './EnvironmentsPopover'
import type { ActiveEnvSummary, Environment, EnvironmentSummary, SessionEnvironmentsState } from './types'

const mocks = vi.hoisted(() => {
  const rest = new Map<string, Mock>()
  const overrides: Record<string, Mock> = {}
  const api = new Proxy(overrides, {
    get: (t, k: string) => {
      if (k in t) return t[k]
      if (!rest.has(k)) rest.set(k, vi.fn(async () => (k.startsWith('list_') ? [] : null)))
      return rest.get(k)
    },
  })
  return {
    api,
    overrides,
    rest,
    navigate: vi.fn(),
  }
})

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => mocks.api,
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to, onClick }: { children: ReactNode; to?: string; onClick?: () => void }) =>
    h('a', { href: to ?? '#', onClick: (e: Event) => { e.preventDefault(); onClick?.() } }, children),
  useNavigate: () => mocks.navigate,
  useRouterState: () => '/c/sess-1',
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

vi.mock('@/lib/speech', async (original) => ({
  ...(await original<object>()),
  useVoice: () => false,
  release: async () => undefined,
}))

window.HTMLElement.prototype.scrollIntoView = () => {}

const STAGING_ENV: EnvironmentSummary = {
  name: 'staging',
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
}

const PROD_ENV: EnvironmentSummary = {
  name: 'acme-prod',
  title: 'Acme Prod',
  parent: 'machine',
  color: 'orange',
  status: 'approved',
  rules: 'ask_all',
  fence: 'standard',
  guard: 'sandboxed',
  auto_off: '30m',
  primitive_counts: { var: 1, secret: 1, file: 0, path: 0, host: 1, mcp: 0 },
  checks_passed: true,
  active_sessions: ['sess-1'],
  needs_login: true,
}

const PAUSED_ACTIVE: ActiveEnvSummary = {
  name: 'acme-prod',
  title: 'Acme Prod',
  parent: 'machine',
  color: 'orange',
  rules: 'ask_all',
  fence: 'standard',
  guard: 'sandboxed',
  expires_at_ms: null,
  paused: true,
}

let root: Root | null = null
let host: HTMLDivElement | null = null

async function mount(node: ReactNode, qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, node)))
  })
  for (let i = 0; i < 3; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20))
    })
  }
  return { host, qc }
}

function assertLiquidGlassPopover(): HTMLElement {
  const popover = document.querySelector<HTMLElement>('[data-slot="popover-content"]')
  expect(popover).not.toBeNull()
  expect(document.querySelector('[data-slot="sheet-content"]')).toBeNull()
  expect(document.querySelector('[data-slot="dialog-content"]')).toBeNull()
  const classes = popover!.className.split(/\s+/)
  expect(classes).toContain('w-[360px]')
  // Liquid Glass rule: never place overflow-y-auto or overflow-hidden on PopoverContent itself.
  expect(classes).not.toContain('overflow-y-auto')
  expect(classes).not.toContain('overflow-hidden')
  const scrollBody = popover!.querySelector<HTMLElement>('[data-environments-scroll]')
  expect(scrollBody).not.toBeNull()
  expect(scrollBody!.className).toContain('overflow-y-auto')
  return popover!
}

beforeEach(() => {
  localStorage.clear()
  useConnection.setState({ state: 'open' })
  mocks.navigate.mockReset()
  for (const key of Object.keys(mocks.overrides)) delete mocks.overrides[key]
  mocks.rest.clear()
  useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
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
  useConnection.setState({ client: null, api: null })
  document.body.innerHTML = ''
})

describe('EnvironmentsPopover', () => {
  test('Composer `+` menu opens Environments inside the anchored Popover (not a Sheet/Dialog), supports Back, and Esc closes + returns focus to `+`', async () => {
    const toggleCalls: unknown[][] = []
    const sessionState: SessionEnvironmentsState = {
      active: [],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: ['staging'],
    }
    const call = async (method: string, params: unknown[] = []) => {
      if (method === 'list_environments') return [STAGING_ENV]
      if (method === 'get_session_environments') return sessionState
      if (method === 'set_session_environments') {
        toggleCalls.push(params)
        return sessionState
      }
      if (method === 'list_sessions') return [{ id: 'sess-1', here: true, owner: 'mac-1' }]
      return null
    }
    useConnection.setState({
      client: { call } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    await mount(h(Composer, { session: 'sess-1', pane: null }))

    const addBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Add"]')
    expect(addBtn).not.toBeNull()

    // Open `+` menu popover.
    await act(async () => {
      addBtn!.click()
      await new Promise((r) => setTimeout(r, 25))
    })

    const envEntry = [...document.querySelectorAll<HTMLButtonElement>('[data-slot="popover-content"] button')].find(
      (b) => b.textContent?.includes('Environments'),
    )
    expect(envEntry).toBeDefined()

    // Transition `+` popover in-place to Environments.
    await act(async () => {
      envEntry!.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    const popover = assertLiquidGlassPopover()
    expect(popover.textContent).toContain('Staging AWS')
    expect(popover.querySelector('[data-available-envs]')).not.toBeNull()

    // Toggle environment switch inside the popover.
    const sw = popover.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Toggle Staging AWS"]')
    expect(sw).not.toBeNull()
    await act(async () => {
      sw!.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    expect(toggleCalls).toEqual([['sess-1', 'staging', true]])

    // Back button returns to the `+` menu inside the same anchored popover.
    const backBtn = [...popover.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent?.trim() === 'Environments',
    )
    expect(backBtn).toBeDefined()
    await act(async () => {
      backBtn!.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    expect(document.querySelector('[data-environments-popover]')).toBeNull()
    const envEntryAgain = document.querySelector<HTMLButtonElement>('[data-environments-menu-entry]')
    expect(envEntryAgain).not.toBeNull()

    // Re-enter Environments, then press Escape: closes popover and returns focus to `+`.
    await act(async () => {
      envEntryAgain!.click()
      await new Promise((r) => setTimeout(r, 40))
    })
    const reopenedPopover = assertLiquidGlassPopover()
    await act(async () => {
      reopenedPopover.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      await new Promise((r) => setTimeout(r, 25))
    })

    expect(document.querySelector('[data-slot="popover-content"]')).toBeNull()
    expect(document.activeElement).toBe(addBtn)
  })

  test('EnvChipsBar "Pick another" trigger opens an anchored Popover (not a Sheet/Dialog), and Esc closes + returns focus to trigger', async () => {
    const toggleCalls: unknown[][] = []
    const sessionState: SessionEnvironmentsState = {
      active: [PAUSED_ACTIVE],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[] = []) => {
          if (method === 'list_environments') return [STAGING_ENV]
          if (method === 'get_session_environments') return sessionState
          if (method === 'set_session_environments') {
            toggleCalls.push(params)
            return sessionState
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    await mount(
      h(EnvChipsBar, {
        session: 'sess-1',
        active: [PAUSED_ACTIVE],
      }),
    )

    const trigger = host!.querySelector<HTMLButtonElement>('[data-env-pick-another="acme-prod"]')
    expect(trigger).not.toBeNull()

    await act(async () => {
      trigger!.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    const popover = assertLiquidGlassPopover()
    expect(popover.textContent).toContain('Staging AWS')

    const sw = popover.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Toggle Staging AWS"]')
    expect(sw).not.toBeNull()
    await act(async () => {
      sw!.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    expect(toggleCalls).toEqual([['sess-1', 'staging', true]])

    await act(async () => {
      popover.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      await new Promise((r) => setTimeout(r, 25))
    })

    expect(document.querySelector('[data-slot="popover-content"]')).toBeNull()
    expect(document.activeElement).toBe(trigger)
  })

  test('supports inline Sign in on local sessions and disables Sign in + Extend on remote owner sessions', async () => {
    const loginCalls: unknown[][] = []
    const prodDef: Environment = {
      name: 'acme-prod',
      title: 'Acme Prod',
      parent: 'machine',
      color: 'orange',
      status: 'approved',
      created_by: 'human',
      policy: { rules: 'ask_all', fence: 'standard', guard: 'sandboxed', auto_off: '30m', inherit_to_subagents: false },
      primitives: [{ kind: 'login', name: 'aws-sso', command: 'aws sso login' }],
      checks: null,
    }
    const activeWithTimer: ActiveEnvSummary = {
      ...PAUSED_ACTIVE,
      paused: false,
      needs_login: true,
      expires_at_ms: Date.now() + 20 * 60_000,
    }
    const sessionState: SessionEnvironmentsState = {
      active: [activeWithTimer],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }

    // 1. Local session: Sign in button runs login flow.
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[] = []) => {
          if (method === 'list_environments') return [PROD_ENV]
          if (method === 'get_session_environments') return sessionState
          if (method === 'get_environment') return prodDef
          if (method === 'check_environment_logins') return { logins: [{ name: 'aws-sso', state: 'expired' }] }
          if (method === 'run_environment_login') {
            loginCalls.push(params)
            return { state: 'ok' }
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    await mount(h(EnvironmentsPopover, { session: 'sess-1', open: true, onOpenChange: () => {} }))
    assertLiquidGlassPopover()

    const signInBtn = document.querySelector<HTMLButtonElement>('[data-env-sign-in="acme-prod"]')
    expect(signInBtn).not.toBeNull()
    expect(signInBtn!.disabled).toBe(false)
    await act(async () => {
      signInBtn!.click()
      await new Promise((r) => setTimeout(r, 30))
    })
    expect(loginCalls).toEqual([['acme-prod', 'aws-sso', 'sess-1']])

    await act(async () => {
      root!.unmount()
    })
    root = null
    host?.remove()
    host = null

    // 2. Remote owner session: Sign in and Extend are disabled with direct-connection tooltip.
    const remoteApi = {
      list_sessions: vi.fn(async () => [{ id: 'sess-remote', here: false, owner: 'p50-1' }]),
      get_session_environments: vi.fn(async () => sessionState),
      list_environments: vi.fn(async () => []),
      engine_call: vi.fn(async (_engine: string, method: string) => {
        if (method === 'list_environments') return [PROD_ENV]
        return null
      }),
    }
    useConnection.setState({
      api: remoteApi as unknown as Api,
      client: null,
      discovery: { phase: 'legacy' } as never,
    })
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    qc.setQueryData(['mesh'], { peers: [{ id: 'p50-1', name: 'P50' }] })
    qc.setQueryData(queryKeys.sessions, [{ id: 'sess-remote', here: false, owner: 'p50-1' }])

    await mount(h(EnvironmentsPopover, { session: 'sess-remote', open: true, onOpenChange: () => {} }), qc)

    const remoteSignIn = document.querySelector<HTMLButtonElement>('[data-env-sign-in="acme-prod"]')
    const remoteExtend = document.querySelector<HTMLButtonElement>('[data-env-extend="acme-prod"]')
    expect(remoteSignIn?.disabled).toBe(true)
    expect(remoteSignIn?.title).toContain('direct connection to P50')
    expect(remoteExtend?.disabled).toBe(true)
    expect(remoteExtend?.title).toContain('direct connection to P50')
  })

  test('ToggleOffDialog stays mounted after popover closes when toggling off an environment with running jobs', async () => {
    const toggleCalls: unknown[][] = []
    const sessionState: SessionEnvironmentsState = {
      active: [{ ...PAUSED_ACTIVE, paused: false }],
      inherited: [],
      pending_off: [],
      running_jobs: { 'acme-prod': 2 },
      available: [],
    }
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[] = []) => {
          if (method === 'list_environments') return [PROD_ENV]
          if (method === 'get_session_environments') return sessionState
          if (method === 'set_session_environments') {
            toggleCalls.push(params)
            return sessionState
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    await mount(
      h(EnvironmentsPopover, {
        session: 'sess-1',
        trigger: h('button', { type: 'button', 'data-test-trigger': '' }, 'Open envs'),
      }),
    )

    const trigger = host!.querySelector<HTMLButtonElement>('[data-test-trigger]')!
    await act(async () => {
      trigger.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    const sw = document.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Toggle Acme Prod"]')!
    await act(async () => {
      sw.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    // Popover closed, ToggleOffDialog stayed open outside the popover portal.
    expect(document.querySelector('[data-slot="popover-content"]')).toBeNull()
    expect(document.body.textContent).toContain('2 running jobs')
    expect(toggleCalls).toEqual([])
  })

  test('new-chat draft: toggles store environments on the draft, show pending chips, keep draft/needs-login rules, and send create_session with environments', async () => {
    const DRAFT_ENV: EnvironmentSummary = {
      ...STAGING_ENV,
      name: 'wip-env',
      title: 'WIP Env',
      status: 'draft',
    }
    mocks.overrides.create_session = vi.fn(async () => ({
      session: 'sess-created',
      root: 'sess-created',
      retention: 'durable',
      lease_secret: null,
    }))
    mocks.overrides.new_session = vi.fn(async () => 'sess-plain')
    mocks.overrides.send_input = vi.fn(async () => 'ok')

    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'list_environments') return [STAGING_ENV, PROD_ENV, DRAFT_ENV]
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    await mount(h(Composer, { session: null, pane: null }))

    // Open `+` → Environments in a new-chat draft.
    const addBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Add"]')!
    await act(async () => {
      addBtn.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    const envEntry = document.querySelector<HTMLButtonElement>('[data-environments-menu-entry]')!
    await act(async () => {
      envEntry.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    const popover = assertLiquidGlassPopover()
    expect(popover.textContent).toContain('Chosen environments switch on when you send the first message.')
    expect(popover.textContent).not.toContain('Send the first message to start this chat')
    // Draft env remains non-toggleable in the Drafts footer; needs-login env keeps its Sign in control.
    expect(popover.textContent).toContain('Drafts (1)')
    expect(popover.textContent).toContain('approve to toggle')
    expect(popover.querySelector('[data-env-sign-in="acme-prod"]')).not.toBeNull()

    const stagingSwitch = popover.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Toggle Staging AWS"]')!
    expect(stagingSwitch.disabled).toBe(false)
    expect(stagingSwitch.getAttribute('aria-checked')).toBe('false')

    // Toggle Staging AWS ON in the draft.
    await act(async () => {
      stagingSwitch.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    expect(stagingSwitch.getAttribute('aria-checked')).toBe('true')
    expect(useDrafts.getState().settings.create?.environments).toEqual(['staging'])

    // Pending chip renders above the draft composer.
    const pendingChip = host!.querySelector<HTMLElement>('[data-env-chip-pending="true"]')
    expect(pendingChip).not.toBeNull()
    expect(pendingChip!.textContent).toContain('Staging AWS')

    // Close popover, type a message, and send: create_session receives environments: ['staging'].
    await act(async () => {
      popover.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      useDrafts.getState().setText('', 'hello with env')
      await new Promise((r) => setTimeout(r, 25))
    })

    const sendBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
    await act(async () => {
      sendBtn.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    expect(mocks.overrides.new_session).not.toHaveBeenCalled()
    expect(mocks.overrides.create_session).toHaveBeenCalledTimes(1)
    expect(mocks.overrides.create_session).toHaveBeenCalledWith(
      expect.objectContaining({ environments: ['staging'] }),
    )
    expect(mocks.overrides.send_input).toHaveBeenCalledWith('sess-created', 'hello with env', [], null, expect.any(String))
  })

  test('new-chat draft: preloads defaults from new_item_defaults so user sees and can untoggle them (sends environments: [])', async () => {
    const prevPanes = usePanes.getState()
    const defaultsCalls: unknown[][] = []
    mocks.overrides.create_session = vi.fn(async () => ({
      session: 'sess-created',
      root: 'sess-created',
      retention: 'durable',
      lease_secret: null,
    }))
    mocks.overrides.new_session = vi.fn(async () => 'sess-plain')
    mocks.overrides.send_input = vi.fn(async () => 'ok')

    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[] = []) => {
          if (method === 'list_environments') return [STAGING_ENV, PROD_ENV]
          if (method === 'new_item_defaults') {
            defaultsCalls.push(params)
            return { project: 'Alpha', environments: ['staging'], available: ['acme-prod'] }
          }
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    try {
      usePanes.setState({ activeWorkspaceId: MAIN_ID })
      await mount(
        h(Composer, {
          session: null,
          pane: null,
          draftCreate: { ...PLAIN_DRAFT, project: 'Alpha' },
        }),
      )

      expect(defaultsCalls).toContainEqual([null, 'Alpha', null])
      // Pending chip shows preloaded default without writing an explicit override yet.
      expect(useDrafts.getState().settings.create?.environments).toBeUndefined()
      const pendingChip = host!.querySelector<HTMLElement>('[data-env-chip-pending="true"]')
      expect(pendingChip?.textContent).toContain('Staging AWS')

      // Open `+` → Environments: default is ON, available chip is shown.
      const addBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Add"]')!
      await act(async () => {
        addBtn.click()
        await new Promise((r) => setTimeout(r, 25))
      })
      const envEntry = document.querySelector<HTMLButtonElement>('[data-environments-menu-entry]')!
      expect(envEntry.textContent).toContain('1 on')
      await act(async () => {
        envEntry.click()
        await new Promise((r) => setTimeout(r, 40))
      })

      const popover = assertLiquidGlassPopover()
      expect(popover.querySelector('[data-available-envs]')?.textContent).toContain('Acme Prod')
      const stagingSwitch = popover.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Toggle Staging AWS"]')!
      expect(stagingSwitch.getAttribute('aria-checked')).toBe('true')

      // Untoggle the default environment: stores explicit empty override so create_session replaces defaults.
      await act(async () => {
        stagingSwitch.click()
        await new Promise((r) => setTimeout(r, 25))
      })
      expect(stagingSwitch.getAttribute('aria-checked')).toBe('false')
      expect(useDrafts.getState().settings.create?.environments).toEqual([])
      expect(host!.querySelector('[data-env-chip-pending="true"]')).toBeNull()

      await act(async () => {
        popover.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
        useDrafts.getState().setText('', 'no envs please')
        await new Promise((r) => setTimeout(r, 25))
      })

      const sendBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
      await act(async () => {
        sendBtn.click()
        await new Promise((r) => setTimeout(r, 40))
      })

      expect(mocks.overrides.create_session).toHaveBeenCalledWith(
        expect.objectContaining({ project: 'Alpha', environments: [] }),
      )
    } finally {
      usePanes.setState({ activeWorkspaceId: prevPanes.activeWorkspaceId, workspaces: prevPanes.workspaces })
    }
  })

  test('new-chat draft: no environments chosen (or toggled on then off) keeps new_session() behaviour; createOptions forwards environments', async () => {
    expect(createOptions(PLAIN_DRAFT)).not.toHaveProperty('environments')
    expect(createOptions({ ...PLAIN_DRAFT, environments: ['staging'] }).environments).toEqual(['staging'])

    mocks.overrides.create_session = vi.fn(async () => ({
      session: 'sess-created',
      root: 'sess-created',
      retention: 'durable',
      lease_secret: null,
    }))
    mocks.overrides.new_session = vi.fn(async () => 'sess-plain')
    mocks.overrides.send_input = vi.fn(async () => 'ok')

    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'list_environments') return [STAGING_ENV]
          return null
        },
      } as never,
      api: null,
      discovery: { phase: 'legacy' } as never,
    })

    await mount(h(Composer, { session: null, pane: null }))

    // Toggle Staging AWS ON via popover, then remove it via the pending chip `×` button.
    const addBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Add"]')!
    await act(async () => {
      addBtn.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    await act(async () => {
      document.querySelector<HTMLButtonElement>('[data-environments-menu-entry]')!.click()
      await new Promise((r) => setTimeout(r, 40))
    })
    const sw = document.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Toggle Staging AWS"]')!
    await act(async () => {
      sw.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    expect(useDrafts.getState().settings.create?.environments).toEqual(['staging'])

    const removeChipBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Turn off Staging AWS"]')!
    await act(async () => {
      removeChipBtn.click()
      await new Promise((r) => setTimeout(r, 25))
    })
    expect(useDrafts.getState().settings).toEqual({})
    expect(host!.querySelector('[data-env-chip-pending="true"]')).toBeNull()

    await act(async () => {
      useDrafts.getState().setText('', 'plain hello')
      await new Promise((r) => setTimeout(r, 25))
    })
    const sendBtn = host!.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
    await act(async () => {
      sendBtn.click()
      await new Promise((r) => setTimeout(r, 40))
    })

    expect(mocks.overrides.create_session).not.toHaveBeenCalled()
    expect(mocks.overrides.new_session).toHaveBeenCalledTimes(1)
    expect(mocks.overrides.send_input).toHaveBeenCalledWith('sess-plain', 'plain hello', [], null, expect.any(String))
  })
})
