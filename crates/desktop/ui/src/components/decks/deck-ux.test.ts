import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string; search: object } }) => unknown }) =>
    select({ location: { pathname: '/', search: {} } }),
  Link: ({
    to,
    params,
    children,
    ...rest
  }: {
    to: string
    params?: { id: string }
    children: ReactNode
  }) => h('a', { href: params ? to.replace('$id', encodeURIComponent(params.id)) : to, ...rest }, children),
  useNavigate: () => vi.fn(),
}))

const mockEnv = vi.hoisted(() => ({
  rows: [] as DeckSummary[],
  notify: Object.assign(vi.fn(), { error: vi.fn() }),
  createMutate: vi.fn(),
}))

vi.mock('@/lib/notify', () => ({
  notify: mockEnv.notify,
}))

vi.mock('@/store/connection', () => ({
  useConnection: <T,>(sel: (s: { client: null; api: null }) => T) => sel({ client: null, api: null }),
}))

vi.mock('@/components/nav/SectionBand', () => ({
  SectionBand: () => h('div', { 'data-mock-band': 'true' }),
  SidebarLead: () => h('div'),
}))

vi.mock('./useDeckLive', async (original) => ({
  ...(await original<object>()),
  useDecksList: () => ({ data: mockEnv.rows, isPending: false, isError: false }),
  useCreateDeck: () => ({ mutate: mockEnv.createMutate, isPending: false }),
}))

import { RpcError } from '@/rpc/client'
import { UnsupportedCapability } from '@/rpc/discovery'
import {
  formatAuthorName,
  formatCountdown,
  formatInterval,
  formatLivePillLabel,
  formatRelativeAge,
} from './deck-format'
import {
  deckArchivedPurge,
  deckScheduleSet,
  deckSectionDelete,
  isDeckRpcMethodSupported,
  resetDeckRpcSupport,
  type DeckRpcClientLike,
} from './deck-rpc'
import { DECKS_BLURB, DecksList } from './DecksList'
import { DeckView } from './DeckView'
import type { DeckDetail, DeckSummary, ScriptRevision } from './types'
import type { DeckLiveState } from './useDeckLive'

const DECK_UUID = '550e8400-e29b-41d4-a716-446655440000'
const SECTION_UUID = '11111111-2222-3333-4444-555555555555'
const SESSION_UUID = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'
const OWNER_UUID = '99999999-8888-7777-6666-555555555555'

function makeScript(overrides: Partial<ScriptRevision> = {}): ScriptRevision {
  return {
    deck_id: DECK_UUID,
    rev: 3,
    code: 'async def on_step():\n    deck_emit({"ok": True})',
    code_sha256: 'codehash-3',
    revision_sha256: 'revhash-3',
    declared_actions: [],
    mode: 'streaming',
    interval_secs: 30,
    schedule_cron: null,
    status: 'approved',
    proposed_by: `owner:${OWNER_UUID}`,
    approved_by: `owner:${OWNER_UUID}`,
    approved_at: '2026-11-30T10:00:00Z',
    change_summary: 'Collect metrics every 30 s',
    created_at: '2026-11-30T09:59:00Z',
    ...overrides,
  }
}

function makeDetail(overrides: Partial<DeckDetail> = {}): DeckDetail {
  return {
    doc: {
      doc_id: DECK_UUID,
      title: 'Production Health',
      description: 'Core API latency and error budget',
      layout: 'grid',
      columns: 12,
      focus: null,
      script_ref: { active_rev: 3, pending_rev: null, mode: 'streaming', schedule: null, updated_at: Date.now() - 15_000 },
      sections: [
        {
          id: SECTION_UUID,
          alias: 'a1b2c3d4',
          kind: 'note',
          title: 'Status Summary',
          content: 'State: **{{status|unknown}}**',
          col_span: 12,
          data_key: null,
          archived: false,
          rev: 2,
          rank: 1,
          created_at: Date.now() - 60_000,
          created_by: `owner:${OWNER_UUID}`,
          updated_at: Date.now() - 12_000,
          updated_by: `owner:${OWNER_UUID}`,
        },
      ],
      archived_sections: [
        {
          id: 'arch-sec-1',
          alias: 'deadbeef',
          kind: 'note',
          title: 'Legacy Notes',
          content: 'Old',
          col_span: 6,
          data_key: null,
          archived: true,
          rev: 4,
          rank: 2,
          created_at: Date.now() - 120_000,
          created_by: `owner:${OWNER_UUID}`,
          updated_at: Date.now() - 30_000,
          updated_by: `owner:${OWNER_UUID}`,
        },
      ],
    },
    runtime: {
      deck_id: DECK_UUID,
      session_id: SESSION_UUID,
      state: 'streaming',
      run_epoch: 1,
      active_rev: 3,
      pending_rev: null,
      stale: false,
      last_ok_snapshot_id: 'snap-1',
      last_ok_at: new Date(Date.now() - 10_000).toISOString(),
      last_error: null,
      last_error_at: null,
      consecutive_failures: 0,
      step_count: 12,
      checkout_alive: true,
    },
    active_script: makeScript(),
    pending_script: null,
    last_snapshot: null,
    live_frame: {
      deck_id: DECK_UUID,
      script_rev: 3,
      run_epoch: 1,
      seq: 5,
      data: { status: 'healthy' },
      emitted_at: new Date(Date.now() - 10_000).toISOString(),
    },
    ...overrides,
  }
}

function makeStub(detail: DeckDetail, overrides: Partial<DeckLiveState> = {}): DeckLiveState {
  return {
    detail,
    isPending: false,
    isError: false,
    error: null,
    runtime: detail.runtime,
    lastSnapshot: detail.last_snapshot ?? null,
    liveFrame: detail.live_frame ?? null,
    activeData: detail.live_frame?.data ?? detail.last_snapshot?.data ?? null,
    pendingApproval: null,
    lastResult: null,
    actionBusy: false,
    controlBusy: false,
    refetch: vi.fn(),
    invokeAction: vi.fn(async () => null),
    controlRuntime: vi.fn(async () => {}),
    approveScript: vi.fn(async () => null),
    rejectScript: vi.fn(async () => null),
    setTrust: vi.fn(async () => null),
    resolveApproval: vi.fn(async () => {}),
    sectionAdd: vi.fn(async () => detail.doc.sections[0]!),
    sectionPatch: vi.fn(async () => detail.doc.sections[0]!),
    sectionMove: vi.fn(async () => []),
    sectionArchive: vi.fn(async () => detail.doc.sections[0]!),
    sectionHistory: vi.fn(async () => []),
    focusSection: vi.fn(async () => {}),
    setSchedule: vi.fn(async () => true),
    sectionDelete: vi.fn(async () => true),
    archivedPurge: vi.fn(async () => true),
    renameDeck: vi.fn(async () => {}),
    capabilities: { scheduleSet: true, sectionDelete: true, archivedPurge: true },
    ...overrides,
  }
}

describe('deck-format & deck-rpc wrappers', () => {
  it('formats authors without leaking UUIDs, plus intervals, ages, and countdowns', () => {
    expect(formatAuthorName(`owner:${OWNER_UUID}`)).toBe('You')
    expect(formatAuthorName(OWNER_UUID)).toBe('Member')
    expect(formatAuthorName('agent:550e8400-e29b-41d4-a716-446655440000')).toBe('Agent')
    expect(formatAuthorName('trusted:owner')).toBe('Auto-approved')
    expect(formatInterval(30)).toBe('every 30 s')
    expect(formatInterval(300)).toBe('every 5 min')
    expect(formatInterval(3600)).toBe('every 1 h')

    const now = Date.parse('2026-11-30T10:00:30Z')
    expect(formatRelativeAge('2026-11-30T10:00:18Z', now)).toBe('12 s ago')
    expect(formatCountdown('2026-11-30T10:00:48Z', now)).toBe('in 18 s')
    expect(formatLivePillLabel({ state: 'live', interval_secs: 30 })).toBe('Live · every 30 s')
    expect(formatLivePillLabel({ state: 'pending_review' })).toBe('Awaiting your approval')
  })

  it('validates interval bounds and degrades gracefully when new owner RPCs return method-not-found', async () => {
    const callMock = vi.fn(async (method: string): Promise<unknown> => {
      if (method === 'deck_schedule_set') throw new RpcError(-32601, 'Method not found')
      if (method === 'deck_section_delete') throw new UnsupportedCapability('deck_section_delete')
      return { purged: 2 }
    })
    const client: DeckRpcClientLike = {
      call: <R,>(method: string, _params: unknown[]) => callMock(method) as Promise<R>,
    }

    await expect(
      deckScheduleSet(client, { deck_id: 'd1', interval_secs: 2, cron: null }),
    ).rejects.toThrow(/between 5 seconds/)

    expect(isDeckRpcMethodSupported(client, 'deck_schedule_set')).toBe(true)
    const schedRes = await deckScheduleSet(client, { deck_id: 'd1', interval_secs: 30, cron: null })
    expect(schedRes.supported).toBe(false)
    expect(isDeckRpcMethodSupported(client, 'deck_schedule_set')).toBe(false)

    const delRes = await deckSectionDelete(client, 'd1', 'sec-1')
    expect(delRes.supported).toBe(false)
    expect(isDeckRpcMethodSupported(client, 'deck_section_delete')).toBe(false)

    const purgeRes = await deckArchivedPurge(client, 'd1')
    expect(purgeRes).toEqual({ supported: true, data: { purged: 2 } })

    resetDeckRpcSupport(client)
    expect(isDeckRpcMethodSupported(client, 'deck_schedule_set')).toBe(true)
  })
})

describe('DeckView UX overhaul (header controls, error banner, review card, archived group, no raw UUIDs)', () => {
  let el: HTMLDivElement
  let root: Root
  let qc: QueryClient

  beforeEach(() => {
    el = document.createElement('div')
    document.body.append(el)
    root = createRoot(el)
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    mockEnv.notify.mockReset()
    mockEnv.notify.error.mockReset()
  })

  afterEach(() => {
    act(() => root.unmount())
    qc.clear()
    el.remove()
    document.body.innerHTML = ''
  })

  it('hides raw UUIDs, shows live pill + updated age + next countdown, supports inline title rename, and toggles Inspect mode', async () => {
    const renameDeck = vi.fn(async () => {})
    const detail = makeDetail({
      runtime_summary: {
        state: 'live',
        interval_secs: 30,
        cron: null,
        next_run_at: new Date(Date.now() + 20_000).toISOString(),
        last_frame_at: new Date(Date.now() - 10_000).toISOString(),
        last_error: null,
      },
      bind_report: [
        {
          section_id: SECTION_UUID,
          title: 'Status Summary',
          kind: 'note',
          bind: 'status',
          status: 'bound',
          last_frame_at: new Date(Date.now() - 10_000).toISOString(),
        },
      ],
    })
    const state = makeStub(detail, { renameDeck })

    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(DeckView, { deckId: DECK_UUID, liveState: state })))
    })

    // Zero raw UUIDs visible to the user
    const visibleText = el.textContent ?? ''
    expect(visibleText).not.toContain(DECK_UUID)
    expect(visibleText).not.toContain(SECTION_UUID)
    expect(visibleText).not.toContain(SESSION_UUID)
    expect(visibleText).not.toContain(OWNER_UUID)

    // Live pill, relative update time, and countdown
    expect(el.querySelector('[data-deck-summary-state="live"]')?.textContent).toContain('Live · every 30 s')
    expect(el.querySelector('[data-deck-updated-age]')?.textContent).toContain('updated')
    expect(el.querySelector('[data-deck-next-run]')?.textContent).toContain('next in')

    // Binding badge from backend bind_report
    expect(el.querySelector('[data-deck-bind-badge="bound"]')?.textContent).toContain('Bound')

    // Inspect toggle reveals bind detail bar
    expect(el.querySelector(`[data-deck-bind-inspect="${SECTION_UUID}"]`)).toBeNull()
    await act(async () => {
      el.querySelector<HTMLButtonElement>('[data-deck-inspect-toggle]')!.click()
    })
    expect(el.querySelector(`[data-deck-bind-inspect="${SECTION_UUID}"]`)?.textContent).toContain('status')

    // Inline title edit commits via renameDeck
    const h1 = el.querySelector<HTMLElement>('h1')!
    await act(async () => {
      h1.click()
    })
    const input = el.querySelector<HTMLInputElement>('[data-deck-title-input]')!
    expect(input).not.toBeNull()
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
      setter.call(input, 'API Latency Board')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    await act(async () => {
      input.blur()
    })
    expect(renameDeck).toHaveBeenCalledWith('API Latency Board')
  })

  it('wires interval picker presets + custom seconds to setSchedule, and hides picker when unsupported', async () => {
    const setSchedule = vi.fn(async () => true)
    const detail = makeDetail()
    const state = makeStub(detail, { setSchedule })

    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(DeckView, { deckId: DECK_UUID, liveState: state })))
    })

    const pickerBtn = el.querySelector<HTMLButtonElement>('[data-deck-interval-picker]')!
    expect(pickerBtn).not.toBeNull()
    expect(pickerBtn.textContent).toContain('30 s')

    await act(async () => {
      pickerBtn.click()
    })
    const opt5m = document.body.querySelector<HTMLButtonElement>('[data-deck-interval-option="300"]')!
    expect(opt5m).not.toBeNull()
    await act(async () => {
      opt5m.click()
    })
    expect(setSchedule).toHaveBeenCalledWith(300, null)

    // Degrades gracefully when server lacks deck_schedule_set
    const unsupportedState = makeStub(detail, {
      setSchedule,
      capabilities: { scheduleSet: false, sectionDelete: false, archivedPurge: false },
    })
    await act(async () => {
      root.render(
        h(QueryClientProvider, { client: qc }, h(DeckView, { deckId: DECK_UUID, liveState: unsupportedState })),
      )
    })
    expect(el.querySelector('[data-deck-interval-picker]')).toBeNull()
  })

  it('shows readable script error banner with line number + Run now retry, collapsed review code, and archived delete/purge controls', async () => {
    const controlRuntime = vi.fn(async () => {})
    const sectionDelete = vi.fn(async () => true)
    const archivedPurge = vi.fn(async () => true)
    const detail = makeDetail({
      pending_script: makeScript({ rev: 4, status: 'pending_review' }),
      runtime_summary: {
        state: 'error',
        interval_secs: 30,
        last_error: {
          message: 'ZeroDivisionError: division by zero',
          line: 17,
          at: new Date(Date.now() - 5_000).toISOString(),
        },
      },
    })
    const state = makeStub(detail, { controlRuntime, sectionDelete, archivedPurge })

    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(DeckView, { deckId: DECK_UUID, liveState: state })))
    })

    // Error banner with line number and Run now retry
    const errBanner = el.querySelector('[data-deck-error-banner]')!
    expect(errBanner.textContent).toContain('Script error on line 17')
    expect(errBanner.textContent).toContain('ZeroDivisionError: division by zero')
    await act(async () => {
      el.querySelector<HTMLButtonElement>('[data-deck-error-retry]')!.click()
    })
    expect(controlRuntime).toHaveBeenCalledWith('run_once')

    // Script review details are collapsed by default and buttons are consequence-labelled
    const details = el.querySelector<HTMLDetailsElement>('[data-deck-review-details]')!
    expect(details.open).toBe(false)
    expect(el.querySelector('[data-deck-approve="start"]')?.textContent).toContain('Approve & start collecting')
    expect(el.querySelector('[data-deck-approve="only"]')?.textContent).toContain('Approve without starting')
    expect(el.querySelector('[data-deck-approve="reject"]')?.textContent).toContain('Reject revision')

    // Archived (1): expand -> delete individual + purge all
    await act(async () => {
      el.querySelector<HTMLButtonElement>('[data-deck-archived-toggle]')!.click()
    })
    expect(el.querySelector('[data-deck-archived-panel]')?.textContent).toContain('Archived (1)')
    await act(async () => {
      el.querySelector<HTMLButtonElement>('[data-deck-archived-delete="arch-sec-1"]')!.click()
    })
    expect(sectionDelete).toHaveBeenCalledWith('arch-sec-1')

    await act(async () => {
      el.querySelector<HTMLButtonElement>('[data-deck-archived-purge]')!.click()
    })
    await act(async () => {
      el.querySelector<HTMLButtonElement>('[data-deck-archived-purge-confirm]')!.click()
    })
    expect(archivedPurge).toHaveBeenCalledTimes(1)
  })
})

describe('DecksList cards and empty state', () => {
  let el: HTMLDivElement
  let root: Root
  let qc: QueryClient

  beforeEach(() => {
    el = document.createElement('div')
    document.body.append(el)
    root = createRoot(el)
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    mockEnv.rows = []
  })

  afterEach(() => {
    act(() => root.unmount())
    qc.clear()
    el.remove()
  })

  it('shows a one-sentence empty state explaining what a Deck is', async () => {
    mockEnv.rows = []
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(DecksList)))
    })
    const empty = el.querySelector('[data-decks-empty-state]')
    expect(empty).not.toBeNull()
    expect(empty!.textContent).toContain(DECKS_BLURB)
  })

  it('renders Deck cards with title, description, live pill, sparkline, and no raw UUIDs', async () => {
    mockEnv.rows = [
      {
        id: DECK_UUID,
        title: 'Cluster Telemetry',
        description: 'Live cluster CPU and request rate',
        section_count: 4,
        session_id: SESSION_UUID,
        state: 'streaming',
        stale: false,
        active_rev: 2,
        pending_rev: null,
        updated_ms: Date.now() - 15_000,
        interval_secs: 30,
        spark: [10, 14, 12, 19, 22],
      },
    ]
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(DecksList)))
    })
    expect(el.querySelector(`[data-deck-row="${DECK_UUID}"]`)).not.toBeNull()
    expect(el.textContent).toContain('Cluster Telemetry')
    expect(el.textContent).toContain('Live cluster CPU and request rate')
    expect(el.textContent).toContain('Live · every 30 s')
    expect(el.textContent).toContain('4 sections')
    expect(el.querySelector('[data-deck-card-sparkline]')).not.toBeNull()
    expect(el.textContent).not.toContain(DECK_UUID)
    expect(el.textContent).not.toContain(SESSION_UUID)
  })
})
