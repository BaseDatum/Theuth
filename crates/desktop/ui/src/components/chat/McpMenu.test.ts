import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { useDrafts } from '@/lib/drafts'
import type * as Rpc from '@/lib/rpc'
import type { DraftToolsInput, GroupState, ToolOverrideKind } from '@/rpc/bindings/method.agent.input'
import type { SessionEffectiveTools } from '@/rpc/bindings/method.agent.output'
import { McpMenu } from './McpMenu'
import { useToolsSheet } from './tools-sheet'

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))

function fixture(over: Partial<SessionEffectiveTools> = {}): SessionEffectiveTools {
  return {
    session: 's1',
    profiles: ['coding', 'research'],
    is_everything: false,
    has_messages: false,
    changes_count: 3,
    categories: [
      {
        id: 'engineering',
        label: 'Engineering',
        description: 'Files, shell, jobs and code index',
        on_count: 1,
        total_count: 3,
        switch_state: 'mixed',
        groups: [
          {
            id: 'shell',
            label: 'Shell and jobs',
            description: 'Run commands',
            tools: ['shell', 'start', 'wait'],
            tool_count: 3,
            effective_state: 'included',
            profile_state: 'included',
            reason: 'you_on',
            locked: false,
            changed: true,
          },
          {
            id: 'files',
            label: 'Files',
            description: 'Read and edit files',
            tools: ['read_file', 'write_file', 'grep'],
            tool_count: 3,
            effective_state: 'off',
            profile_state: 'included',
            reason: 'you_off',
            locked: false,
            changed: true,
          },
          {
            id: 'code',
            label: 'Code index',
            description: 'Find symbols',
            tools: ['code_find'],
            tool_count: 1,
            effective_state: 'off',
            profile_state: 'off',
            reason: 'not_in_profile',
            locked: false,
            changed: false,
          },
        ],
      },
      {
        id: 'sandbox',
        label: 'Sandbox',
        description: 'Isolated sandbox VMs',
        on_count: 0,
        total_count: 1,
        switch_state: 'mixed',
        groups: [
          {
            id: 'sandbox',
            label: 'Sandboxes',
            description: 'Create and use sandboxes',
            tools: ['sandbox_create', 'sandbox_list'],
            tool_count: 2,
            effective_state: 'on_request',
            profile_state: 'on_request',
            reason: 'profile',
            locked: false,
            changed: false,
          },
        ],
      },
      {
        id: 'harness',
        label: 'Harness',
        description: 'Setup and plugins',
        on_count: 1,
        total_count: 3,
        switch_state: 'off',
        groups: [
          {
            id: 'skills-read',
            label: 'Skills (read)',
            description: 'Read installed skills',
            tools: ['load_skill'],
            tool_count: 1,
            effective_state: 'included',
            profile_state: 'included',
            reason: 'always_on',
            locked: true,
            changed: false,
          },
          {
            id: 'setup',
            label: 'Skills and MCP setup',
            description: 'Install skills and MCP servers',
            tools: ['add_skill', 'add_mcp_server'],
            tool_count: 2,
            effective_state: 'off',
            profile_state: 'off',
            reason: 'not_in_profile',
            locked: false,
            changed: false,
          },
          {
            id: 'plugins',
            label: 'Plugins',
            description: 'External plugins',
            tools: ['plugin_list'],
            tool_count: 1,
            effective_state: 'off',
            profile_state: 'off',
            reason: 'off_everywhere',
            locked: true,
            changed: false,
          },
        ],
      },
    ],
    mcp_servers: [
      {
        name: 'kubernetes',
        running: true,
        server_state: 'running',
        tools: ['k8s_pods'],
        tool_count: 1,
        effective_state: 'included',
        profile_state: 'off',
        reason: 'you_on',
        locked: false,
        changed: true,
      },
      {
        name: 'argocd',
        running: true,
        server_state: 'running',
        tools: ['argocd_apps'],
        tool_count: 1,
        effective_state: 'included',
        profile_state: 'included',
        reason: 'profile',
        locked: false,
        changed: false,
      },
      {
        name: 'home-assistant',
        running: false,
        server_state: 'off_here',
        tools: [],
        tool_count: 0,
        effective_state: 'off',
        profile_state: 'off',
        reason: 'not_in_profile',
        locked: false,
        changed: false,
      },
    ],
    mcp_on_count: 2,
    mcp_total_count: 3,
    tools_on: 31,
    tools_on_request: 6,
    token_size: 44_000,
    token_model: 'anthropic/claude-sonnet-4-6',
    ...over,
  }
}

let currentFixture: SessionEffectiveTools = fixture()
const fetched: [string | null, DraftToolsInput | null][] = []
const overrides: [string, ToolOverrideKind, string, GroupState][] = []
const resets: string[] = []

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    session_effective_tools: async (session: string | null, draft: DraftToolsInput | null) => {
      fetched.push([session, draft])
      return currentFixture
    },
    set_session_tool_override: async (session: string, kind: ToolOverrideKind, id: string, state: GroupState) => {
      overrides.push([session, kind, id, state])
      return null
    },
    reset_session_tool_overrides: async (session: string) => {
      resets.push(session)
      return null
    },
  }),
}))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})
const unsupported = new Set<string>()
vi.mock('@/rpc/capabilities', () => {
  const all = (methods: readonly string[] = []) => methods.every((m) => !unsupported.has(m))
  return { useQuerySupport: all, useSupported: (r: { methods?: readonly string[] }) => all(r.methods) }
})

afterEach(() => {
  currentFixture = fixture()
  fetched.length = 0
  overrides.length = 0
  resets.length = 0
  unsupported.clear()
  useDrafts.setState({ settings: {}, opening: null })
  useToolsSheet.setState({ session: null, tab: 'categories' })
})

async function mount(session = 's1') {
  const el = document.body.appendChild(document.createElement('div'))
  const root = createRoot(el)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(McpMenu, { session }))))
  const trigger = el.querySelector<HTMLButtonElement>('[aria-label="Tools and MCP servers"]')
  if (trigger) await act(async () => trigger.click())
  const unmount = () => {
    act(() => root.unmount())
    el.remove()
  }
  return { el, trigger, unmount }
}

const groupRow = (id: string) => document.querySelector<HTMLElement>(`[data-group-row="${id}"]`)
const mcpRow = (name: string) => document.querySelector<HTMLElement>(`[data-mcp-row="${name}"]`)
const filterBtn = (id: string) => document.querySelector<HTMLButtonElement>(`[data-filter="${id}"]`)!

test('renders one unified popover with profile header, category counts, reason tags, MCP running dots, and footer', async () => {
  const { unmount } = await mount('s1')
  await vi.waitFor(() => expect(groupRow('shell')).not.toBeNull())

  // No separate tabs: single unified popover.
  expect(document.querySelector('[role="tab"]')).toBeNull()
  expect(fetched).toEqual([['s1', null]])

  // Header shows stacked profile names and change count banner with Reset to profile.
  const pop = document.querySelector<HTMLElement>('[data-tools-popover]')!
  expect(pop.textContent).toContain('Coding + Research')
  expect(pop.textContent).toContain('Profile for this chat · fixed at start')
  expect(document.querySelector('[data-override-banner]')?.textContent).toContain('3 changes from your profile')

  // Category header counts.
  const eng = document.querySelector<HTMLElement>('[data-category="engineering"]')!
  expect(eng.textContent).toContain('1 of 3 on')

  // Reason tags and effective states.
  expect(groupRow('shell')!.querySelector('[data-reason]')?.textContent).toBe('you turned on')
  expect(groupRow('shell')!.querySelector('[role="radio"][data-state="included"]')?.getAttribute('aria-checked')).toBe('true')
  expect(groupRow('files')!.querySelector('[data-reason]')?.textContent).toBe('you turned off')
  expect(groupRow('sandbox')!.querySelector('[data-reason]')?.textContent).toBe('profile')
  expect(groupRow('sandbox')!.querySelector('[role="radio"][data-state="on_request"]')?.getAttribute('aria-checked')).toBe('true')
  expect(groupRow('skills-read')!.querySelector('[data-reason]')?.textContent).toBe('always on')
  expect(groupRow('plugins')!.querySelector('[data-reason]')?.textContent).toBe('off everywhere')

  // Locked rows (`always_on`, `off_everywhere`) cannot be flipped here.
  for (const lockedId of ['skills-read', 'plugins']) {
    const radios = [...groupRow(lockedId)!.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
    expect(radios.every((r) => r.disabled)).toBe(true)
  }

  // MCP section with counts and running dots.
  const mcpSection = document.querySelector<HTMLElement>('[data-category="mcp"]')!
  expect(mcpSection.textContent).toContain('2 of 3 on')
  expect(mcpRow('kubernetes')!.querySelector('[aria-label="Running"]')).not.toBeNull()
  expect(mcpRow('kubernetes')!.querySelector('[data-reason]')?.textContent).toBe('you turned on')
  expect(mcpRow('home-assistant')!.querySelector('[aria-label="Not running"]')).not.toBeNull()
  expect(mcpRow('home-assistant')!.querySelector('[data-reason]')?.textContent).toBe('not in profile')

  // Footer totals.
  const footer = document.querySelector<HTMLElement>('[data-tools-footer]')!
  expect(footer.textContent).toContain('31 tools on')
  expect(footer.textContent).toContain('6 on request')
  expect(footer.textContent).toContain('~44k tok/req')

  // No messages yet -> no prompt-cache re-read note.
  expect(document.querySelector('[data-cache-note]')).toBeNull()
  unmount()
})

test('filters (All / On / Changed / Off) and search narrow rows accurately', async () => {
  const { unmount } = await mount('s1')
  await vi.waitFor(() => expect(groupRow('shell')).not.toBeNull())

  // Filter: Changed
  await act(async () => filterBtn('changed').click())
  expect(groupRow('shell')).not.toBeNull()
  expect(groupRow('files')).not.toBeNull()
  expect(mcpRow('kubernetes')).not.toBeNull()
  expect(groupRow('code')).toBeNull()
  expect(groupRow('sandbox')).toBeNull()
  expect(mcpRow('argocd')).toBeNull()

  // Filter: On
  await act(async () => filterBtn('on').click())
  expect(groupRow('shell')).not.toBeNull()
  expect(groupRow('skills-read')).not.toBeNull()
  expect(mcpRow('kubernetes')).not.toBeNull()
  expect(groupRow('files')).toBeNull()
  expect(groupRow('sandbox')).toBeNull()

  // Filter: Off
  await act(async () => filterBtn('off').click())
  expect(groupRow('files')).not.toBeNull()
  expect(groupRow('code')).not.toBeNull()
  expect(groupRow('plugins')).not.toBeNull()
  expect(mcpRow('home-assistant')).not.toBeNull()
  expect(groupRow('shell')).toBeNull()

  // Filter: All + search by individual tool name (`grep` lives inside `files`)
  await act(async () => filterBtn('all').click())
  const search = document.querySelector<HTMLInputElement>('input[type="search"]')!
  const setVal = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
  await act(async () => {
    setVal.call(search, 'grep')
    search.dispatchEvent(new Event('input', { bubbles: true }))
  })
  expect(groupRow('files')).not.toBeNull()
  expect(groupRow('shell')).toBeNull()
  expect(mcpRow('kubernetes')).toBeNull()

  unmount()
})

test('live session mutations call set_session_tool_override and reset_session_tool_overrides, and show cache note after first message', async () => {
  currentFixture = fixture({ has_messages: true })
  const { unmount } = await mount('s1')
  await vi.waitFor(() => expect(groupRow('files')).not.toBeNull())

  // Mid-chat session with changes shows the prompt-cache re-read note.
  expect(document.querySelector('[data-cache-note]')?.textContent).toContain('re-reads the prompt at full price')

  // Turn category Engineering all off.
  const engOff = document.querySelector<HTMLButtonElement>('[aria-label="Engineering: all off"]')!
  await act(async () => engOff.click())
  await vi.waitFor(() => expect(overrides[0]).toEqual(['s1', 'category', 'engineering', 'off']))

  // Switch Files to Ask (`on_request`).
  const filesAsk = groupRow('files')!.querySelector<HTMLButtonElement>('[role="radio"][data-state="on_request"]')!
  await act(async () => filesAsk.click())
  await vi.waitFor(() => expect(overrides[1]).toEqual(['s1', 'group', 'files', 'on_request']))

  // Switch home-assistant MCP server On.
  const haOn = mcpRow('home-assistant')!.querySelector<HTMLButtonElement>('[role="radio"][data-state="included"]')!
  await act(async () => haOn.click())
  await vi.waitFor(() => expect(overrides[2]).toEqual(['s1', 'mcp', 'home-assistant', 'included']))

  // Reset to profile.
  const reset = [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Reset to profile')!
  await act(async () => reset.click())
  await vi.waitFor(() => expect(resets).toEqual(['s1']))

  unmount()
})

test('draft chat sends DraftToolsInput to engine, stores overrides in useDrafts, and resets cleanly', async () => {
  currentFixture = fixture({ session: null, profiles: ['coding'], changes_count: 1 })
  useDrafts.setState({ settings: { create: { profiles: ['coding'] }, hidden: { 'cat:files': true } } })
  const { unmount } = await mount('')
  await vi.waitFor(() => expect(groupRow('files')).not.toBeNull())

  expect(fetched[0]).toEqual([
    null,
    { profiles: ['coding'], overrides: ['cat:files'] },
  ])

  // Turning Engineering off writes `tcat:engineering` and clears per-group Engineering keys.
  const engOff = document.querySelector<HTMLButtonElement>('[aria-label="Engineering: all off"]')!
  await act(async () => engOff.click())
  await vi.waitFor(() => expect(useDrafts.getState().settings.hidden).toEqual({ 'tcat:engineering': true }))
  expect(overrides).toEqual([])

  // Turning Shell on while Engineering is off adds `on:cat:shell` alongside `tcat:engineering`.
  const shellOn = groupRow('shell')!.querySelector<HTMLButtonElement>('[role="radio"][data-state="included"]')!
  // Shell is currently `included` in the static fixture, so switch `files` on instead to trigger an onChange.
  const filesOn = groupRow('files')!.querySelector<HTMLButtonElement>('[role="radio"][data-state="included"]')!
  expect(shellOn).not.toBeNull()
  await act(async () => filesOn.click())
  await vi.waitFor(() =>
    expect(useDrafts.getState().settings.hidden).toEqual({ 'tcat:engineering': true, 'on:cat:files': true }),
  )

  // Reset to profile clears draft overrides.
  const reset = [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Reset to profile')!
  await act(async () => reset.click())
  await vi.waitFor(() => expect(useDrafts.getState().settings.hidden).toBeUndefined())
  expect(resets).toEqual([])

  unmount()
})

test('hides the tools trigger when engine does not support session_effective_tools', async () => {
  unsupported.add('session_effective_tools')
  const { trigger, unmount } = await mount('s1')
  expect(trigger).toBeNull()
  unmount()
})
