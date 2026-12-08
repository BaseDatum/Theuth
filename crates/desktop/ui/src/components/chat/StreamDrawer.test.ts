import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type { DeskStream } from '@/lib/streams'
import { StreamDrawer } from './StreamDrawer'
import { clearancePx, DESKTOP, insetAncestor, PHONE_LANDSCAPE, PHONE_PORTRAIT, setInsets } from '../ui/safe-chrome-contract'

const emptyBucket = { returned: [{ currency: 'USD', nanos: '40000000' }], estimated_for_unavailable: [], unavailable: 0, unresolved: 0 }
const api = {
  cancel: vi.fn(async (_session: string, _turn: string | null, _mode: string) => {}),
  session_cost: vi.fn(async () => ({
    direct: emptyBucket,
    descendants: { returned: [], estimated_for_unavailable: [], unavailable: 0, unresolved: 0 },
    total: emptyBucket,
    history_coverage: 'complete',
    scope: 'direct',
    remote_meter_gaps: 0,
    delta_suspected: false,
    remote_tokens: [],
    children: [],
  })),
}

vi.mock('@/lib/rpc', async (original) => {
  const mod = await original<typeof import('@/lib/rpc')>()
  return { ...mod, useApi: () => api }
})
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('./LiveSession', () => ({ useSessionLoad: vi.fn() }))
vi.mock('./Transcript', () => ({
  Transcript: ({ session, compact, readOnly, forkSeq }: { session: string; compact?: boolean; readOnly?: boolean; forkSeq?: number | null }) =>
    createElement('div', {
      'data-mock-transcript': session,
      'data-compact': String(Boolean(compact)),
      'data-readonly': String(Boolean(readOnly)),
      'data-fork-seq': forkSeq == null ? '' : String(forkSeq),
    }),
}))
vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) =>
    createElement('a', {
      ...props,
      href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)),
    }),
}))

let host: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  host = null
  root = null
  api.cancel.mockClear()
})

function mountDrawer(stream: DeskStream | null, docked = true, onClose = vi.fn()) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => {
    root!.render(
      createElement(
        QueryClientProvider,
        { client: qc },
        createElement(StreamDrawer, { stream, docked, onClose }),
      ),
    )
  })
  return { host, onClose }
}

const liveStream: DeskStream = {
  id: 'st-1',
  label: 's1',
  color: 'var(--chart-1)',
  live: true,
  running: true,
  state: 'running',
  forkSeq: 184,
  model: 'claude-sonnet-4',
  title: 'cert expiry',
  archived: false,
  startedAt: '2026-12-04T10:00:00Z',
  finishedAt: null,
  task: { id: 'T-412', title: 'cert expiry', state: 'doing' },
}

test('StreamDrawer renders docked read-only header, task link, Stop button calling api.cancel, and Open as chat', async () => {
  const { host: el, onClose } = mountDrawer(liveStream, true)

  const drawer = el.querySelector('[data-stream-drawer="docked"]')!
  expect(drawer).not.toBeNull()
  expect(el.textContent).toContain('s1')
  expect(el.textContent).toContain('live')
  expect(el.textContent).toContain('forked at seq 184')

  const taskLink = el.querySelector<HTMLAnchorElement>('a[href="/tasks/T-412"]')!
  expect(taskLink).not.toBeNull()
  expect(taskLink.textContent).toContain('T-412')

  const openChat = el.querySelector<HTMLAnchorElement>('a[href="/c/st-1"]')!
  expect(openChat).not.toBeNull()
  expect(openChat.textContent).toContain('Open as chat')

  const transcript = el.querySelector('[data-mock-transcript="st-1"]')!
  expect(transcript.getAttribute('data-compact')).toBe('true')
  expect(transcript.getAttribute('data-readonly')).toBe('true')
  expect(transcript.getAttribute('data-fork-seq')).toBe('184')

  const stopBtn = [...el.querySelectorAll('button')].find((b) => b.textContent?.includes('Stop'))!
  expect(stopBtn).toBeDefined()
  await act(async () => {
    stopBtn.click()
  })
  expect(api.cancel).toHaveBeenCalledWith('st-1', null, 'stop')

  const closeBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Close stream drawer"]')!
  act(() => closeBtn.click())
  expect(onClose).toHaveBeenCalledTimes(1)
})

test('StreamDrawer hides Stop button when stream is archived/done', () => {
  const doneStream: DeskStream = {
    ...liveStream,
    id: 'st-2',
    label: 's2',
    live: false,
    running: false,
    archived: true,
    state: 'idle',
    finishedAt: '2026-12-04T10:05:00Z',
  }
  const { host: el } = mountDrawer(doneStream, true)

  expect(el.textContent).toContain('s2')
  expect(el.textContent).toContain('done')
  const stopBtn = [...el.querySelectorAll('button')].find((b) => b.textContent?.includes('Stop'))
  expect(stopBtn).toBeUndefined()
  expect(el.querySelector('a[href="/c/st-2"]')).not.toBeNull()
})

test('StreamDrawer falls back to overlay Sheet when docked is false (narrow pane / mobile)', () => {
  mountDrawer(liveStream, false)
  // Radix Sheet portals into document.body with data-stream-drawer="sheet".
  const sheet = document.body.querySelector('[data-stream-drawer="sheet"]')
  expect(sheet).not.toBeNull()
  expect(sheet?.textContent).toContain('s1')
  expect(sheet?.textContent).toContain('Open as chat')
})

// 87b3: the transcript sheet is `p-0`, and `cn` let that swallow the Sheet's `pt-[var(--safe-top)]`: on an iPhone the
// header row (title, Stop, Open as chat, X) sat under the clock and the battery.
describe('StreamDrawer sheet on a phone (87b3)', () => {
  const header = () => {
    const sheet = document.body.querySelector('[data-stream-drawer="sheet"]')!
    // the header row: the one holding the close button
    return sheet.querySelector('button[aria-label="Close stream drawer"]')!.closest('div.flex.flex-col')!
  }

  test.each([
    ['portrait', PHONE_PORTRAIT],
    ['landscape', PHONE_LANDSCAPE],
  ] as const)('%s: the header row clears every inset exactly once', (_n, insets) => {
    const restore = setInsets(insets)
    try {
      mountDrawer(liveStream, false)
      const row = header()
      expect(insetAncestor(row, 'top'), 'transcript sheet: no ancestor pads the top from var(--safe-top)').not.toBeNull()
      expect(clearancePx(row, 'top')).toBe(insets.top)
      expect(clearancePx(row, 'bottom')).toBe(insets.bottom)
      expect(clearancePx(row, 'left')).toBe(insets.left)
      expect(clearancePx(row, 'right')).toBe(insets.right)
    } finally {
      restore()
    }
  })

  test('desktop (insets 0px): the sheet adds no padding', () => {
    const restore = setInsets(DESKTOP)
    try {
      mountDrawer(liveStream, false)
      const row = header()
      for (const e of ['top', 'right', 'bottom', 'left'] as const) expect(clearancePx(row, e)).toBe(0)
    } finally {
      restore()
    }
  })
})
