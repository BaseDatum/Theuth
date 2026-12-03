import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type {
  TerminalCommand,
  TerminalHistoryEventsResp,
  TerminalReadPage,
  TerminalRecord,
} from '@/rpc/bindings/method.agent.output'
import { TerminalHistoryViewer, parseTerminalHash } from './TerminalHistoryViewer'

const mocks = vi.hoisted(() => ({
  supported: true,
  navigate: vi.fn(),
  get: vi.fn<(_id: string) => Promise<TerminalRecord>>(),
  read: vi.fn<(_req: unknown) => Promise<TerminalReadPage>>(),
  commands: vi.fn<(_id: string) => Promise<TerminalCommand[]>>(),
  events: vi.fn<(_id: string, _after?: number | null, _limit?: number | null, _agent?: boolean | null) => Promise<TerminalHistoryEventsResp>>(),
  pin: vi.fn<(_id: string, _pinned: boolean) => Promise<TerminalRecord>>(),
  del: vi.fn<(_id: string) => Promise<boolean>>(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => mocks.navigate,
}))

vi.mock('@/rpc/capabilities', () => ({
  useQuerySupport: () => mocks.supported,
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { error: vi.fn() }),
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({
    terminal_history_get: mocks.get,
    terminal_history_read: mocks.read,
    terminal_history_commands: mocks.commands,
    terminal_history_events: mocks.events,
    terminal_history_pin: mocks.pin,
    terminal_history_delete: mocks.del,
  }),
}))

const RECORD_ID = '01JABCDEFGHJKMNPQRSTVWXYZ9'

function makeRecord(overrides: Partial<TerminalRecord> = {}): TerminalRecord {
  return {
    id: RECORD_ID,
    kind: 'owner_pty',
    engine: 'mac-studio',
    opener: { kind: 'owner' },
    session_id: null,
    job_id: 'main',
    call_id: null,
    name: 'deploy shell',
    command: '/bin/zsh -l',
    cwd: '/Users/sky/app',
    last_cwd: '/Users/sky/app/deploy',
    state: 'settled',
    exit: 'exited 0',
    exit_code: 0,
    started_ms: 1_700_000_000_000,
    ended_ms: 1_700_000_045_000,
    rows: 40,
    cols: 120,
    agent_visible: true,
    visible_sessions: ['sess-1', 'sess-2'],
    pinned: false,
    has_shell_integration: true,
    total_raw_bytes: 4096,
    total_plain_bytes: 2048,
    raw_truncated_bytes: 0,
    raw_head_bytes: 0,
    raw_compressed: true,
    disk_bytes: 1200,
    plain_summary: 'deploy ok',
    updated_ms: 1_700_000_045_000,
    ...overrides,
  }
}

let unmount = async () => {}

async function mountViewer(initialHash = '') {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  await act(async () => {
    root.render(
      h(QueryClientProvider, { client: qc }, h(TerminalHistoryViewer, { id: RECORD_ID, initialHash })),
    )
  })
  await act(async () => {
    await new Promise<void>((resolve) => setTimeout(resolve, 0))
  })
  return { host, qc }
}

beforeEach(() => {
  mocks.supported = true
  mocks.navigate.mockReset()
  mocks.get.mockReset()
  mocks.read.mockReset()
  mocks.commands.mockReset()
  mocks.events.mockReset()
  mocks.pin.mockReset()
  mocks.del.mockReset()

  mocks.get.mockResolvedValue(makeRecord())
  mocks.read.mockResolvedValue({
    text: 'line one\nline two\nline three',
    start: 0,
    end: 28,
    total_bytes: 28,
    eof: true,
    truncated_middle_bytes: 0,
    partial_remote_offline: false,
    notice: null,
  })
  mocks.commands.mockResolvedValue([
    {
      id: '01JCMD00000000000000000001',
      terminal_id: RECORD_ID,
      seq: 1,
      command_text: 'cargo test',
      cwd: '/Users/sky/app',
      exit_code: 0,
      started_ms: 1_700_000_001_000,
      ended_ms: 1_700_000_005_000,
      raw_start: 0,
      raw_end: 500,
      plain_start: 0,
      plain_end: 200,
      output_preview: 'test result: ok. 12 passed',
    },
  ])
  mocks.events.mockResolvedValue({
    id: RECORD_ID,
    events: [
      {
        type: 'input',
        at_ms: 1_700_000_001_000,
        actor: { kind: 'owner' },
        text: 'sudo deploy\n',
        keys: ['enter'],
        suppressed_echo_off: false,
        raw_offset: 0,
      },
      {
        type: 'input',
        at_ms: 1_700_000_002_000,
        actor: { kind: 'owner' },
        text: null,
        keys: [],
        suppressed_echo_off: true,
        raw_offset: 24,
      },
      {
        type: 'input',
        at_ms: 1_700_000_003_000,
        actor: { kind: 'session', id: 'sess-12345678', engine: 'mac-studio' },
        text: 'cargo test\n',
        suppressed_echo_off: false,
        raw_offset: 48,
      },
      {
        type: 'exit',
        at_ms: 1_700_000_045_000,
        exit: 'exited 0',
        raw_offset: 4096,
      },
    ],
    next_index: 4,
    eof: true,
    partial_remote_offline: false,
  })
})

afterEach(async () => {
  await unmount()
})

describe('TerminalHistoryViewer', () => {
  test('parseTerminalHash extracts #cmd-<n> and #L<line> targets', () => {
    expect(parseTerminalHash('#cmd-3')).toEqual({ tab: 'commands', commandSeq: 3 })
    expect(parseTerminalHash('#L42')).toEqual({ tab: 'transcript', line: 42 })
    expect(parseTerminalHash('')).toEqual({})
    expect(parseTerminalHash('#cmd-0')).toEqual({})
  })

  test('renders Transcript, Commands, and Timeline tabs with echo-off redaction pill', async () => {
    const { host } = await mountViewer('#L2')

    // Header metadata + visibility
    expect(host.textContent).toContain('deploy shell')
    expect(host.textContent).toContain('mac-studio')
    expect(host.textContent).toContain('Visible to 2 sessions')

    // Transcript tab active by default and line 2 highlighted
    expect(host.querySelector('[data-line="2"]')?.getAttribute('data-highlighted')).toBe('true')
    expect(host.textContent).toContain('line two')

    // Switch to Commands tab
    const commandsTab = host.querySelector<HTMLButtonElement>('#tab-commands')!
    await act(async () => commandsTab.click())
    expect(host.textContent).toContain('cargo test')
    expect(host.textContent).toContain('test result: ok. 12 passed')

    // Switch to Timeline tab and verify owner/agent badges + echo-off redaction pill
    const timelineTab = host.querySelector<HTMLButtonElement>('#tab-timeline')!
    await act(async () => timelineTab.click())
    expect(host.querySelector('[data-actor="owner"]')).not.toBeNull()
    expect(host.querySelector('[data-actor="session"]')?.textContent).toContain('Agent sess-123')
    const redactionPill = host.querySelector('[data-echo-off-pill]')
    expect(redactionPill).not.toBeNull()
    expect(redactionPill?.textContent).toContain('Input redacted (echo off)')
  })

  test('shows unmarked fallback on Commands tab when terminal has no OSC 133 markers', async () => {
    mocks.get.mockResolvedValue(makeRecord({ has_shell_integration: false }))
    mocks.commands.mockResolvedValue([])

    const { host } = await mountViewer()
    const commandsTab = host.querySelector<HTMLButtonElement>('#tab-commands')!
    await act(async () => commandsTab.click())

    const fallback = host.querySelector('[data-unmarked-fallback]')
    expect(fallback).not.toBeNull()
    expect(fallback?.textContent).toContain('No command markers recorded')

    // Clicking "View input timeline" switches to Timeline tab
    const switchBtn = [...fallback!.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('View input timeline'),
    )!
    await act(async () => switchBtn.click())
    expect(host.querySelector('#tab-timeline')?.getAttribute('aria-selected')).toBe('true')
  })

  test('shows remote-offline banner and toggles pin via terminal_history_pin', async () => {
    mocks.read.mockResolvedValue({
      text: 'replicated summary text',
      start: 0,
      end: 23,
      total_bytes: 23,
      eof: true,
      truncated_middle_bytes: 0,
      partial_remote_offline: true,
      notice: 'owning engine mac-studio is offline; showing replicated summary',
    })
    mocks.pin.mockResolvedValue(makeRecord({ pinned: true }))

    const { host } = await mountViewer()

    const banner = host.querySelector('[data-remote-offline]')
    expect(banner).not.toBeNull()
    expect(banner?.textContent).toContain('owning engine mac-studio is offline')

    const pinBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Pin terminal"]')!
    expect(pinBtn.getAttribute('aria-pressed')).toBe('false')
    await act(async () => pinBtn.click())
    await act(async () => {
      await new Promise<void>((resolve) => setTimeout(resolve, 0))
    })

    expect(mocks.pin).toHaveBeenCalledWith(RECORD_ID, true)
    const unpinBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Unpin terminal"]')
    expect(unpinBtn?.getAttribute('aria-pressed')).toBe('true')
  })
})
