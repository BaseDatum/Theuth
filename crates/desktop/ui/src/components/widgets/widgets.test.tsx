import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { dispatch } from '@/store/sessions'
import { WidgetFrame, formatWidgetDate } from './WidgetRenderer'
import { WidgetsSettingsTab } from './WidgetsSettingsTab'
import {
  WIDGET_RENDER_REQUESTED_TOPIC,
  WIDGET_RENDER_RESOLVED_TOPIC,
  installWidgetRender,
  type WidgetRenderAnswer,
  type WidgetRenderRequestedEvent,
} from './widget-render-client'
import {
  type WidgetSnapshot,
  type WidgetSummary,
  resolveDotPath,
  resolveTemplate,
} from './types'

vi.mock('@tanstack/react-router', async (orig) => {
  const actual = await orig<typeof import('@tanstack/react-router')>()
  return {
    ...actual,
    useNavigate: () => vi.fn(),
  }
})

const SAMPLE_PNG_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC'

const FULL_SNAPSHOT: WidgetSnapshot = {
  widget_id: 'w_01J00000000000000000000001',
  rev: 3,
  generated_ms: 1_765_927_600_000,
  stale_after_ms: 1_765_931_200_000,
  data: {
    passRate: 0.92,
    passPct: 92,
    meeting: 'Design review',
    trend: [0.8, 0.85, 0.9, 0.92],
  },
  layout: {
    type: 'Stack',
    dir: 'v',
    gap: 6,
    children: [
      {
        type: 'Stack',
        dir: 'h',
        gap: 6,
        children: [
          { type: 'Symbol', name: 'calendar', tone: 'accent' },
          { type: 'Text', text: '{{meeting}}', style: 'headline', lines: 1 },
        ],
      },
      { type: 'Metric', label: 'CI Pass', value: '{{passPct}}%', delta: '+4%', trend: 'up' },
      { type: 'Gauge', value: '{{passRate}}', min: 0, max: 1, label: 'Health' },
      { type: 'Sparkline', values: '{{trend}}' },
      { type: 'Divider' },
      {
        type: 'List',
        items: [
          { title: 'rpc::link', detail: '14m', tone: 'danger' },
          { title: 'ui::widgets', detail: 'ok', tone: 'success' },
        ],
        max: 2,
      },
      { type: 'Date', date: '2026-12-16T23:45:00Z', style: 'relative' },
      { type: 'Spacer' },
      {
        type: 'Button',
        label: 'Re-run',
        symbol: 'arrow.clockwise',
        intent: { kind: 'deck_action', deck: 'theuth-ci', action: 'rerun' },
      },
    ],
  },
}

const SAMPLE_SUMMARY: WidgetSummary = {
  id: FULL_SNAPSHOT.widget_id,
  name: 'CI Health',
  rev: 3,
  families: ['small', 'medium', 'accessoryRectangular'],
  layout: FULL_SNAPSHOT.layout,
  data: { deck: 'theuth-ci', key: 'summary' },
  refresh: { min_interval_secs: 900 },
  tap: { open: 'theuth://decks/theuth-ci' },
  created_by: 'sess-1',
  updated_ms: 1_765_927_600_000,
  last_push_ms: Date.now() - 120_000,
  last_snapshot_ms: Date.now() - 60_000,
  pushes_today: 4,
  daily_budget: 60,
  last_error: null,
  latest_snapshot: FULL_SNAPSHOT,
}

afterEach(() => {
  document.body.innerHTML = ''
})

describe('widget template & path helpers', () => {
  it('resolves nested dot paths, array indices, and defaults', () => {
    const data = { a: { b: [{ title: 'Ship it' }] }, count: 42 }
    expect(resolveDotPath(data, 'a.b.0.title')).toBe('Ship it')
    expect(resolveDotPath(data, 'missing.path')).toBeUndefined()
    expect(resolveTemplate('{{a.b.0.title}} ({{count}})', data)).toBe('Ship it (42)')
    expect(resolveTemplate('{{missing|Fallback}}', data)).toBe('Fallback')
  })

  it('formats relative dates cleanly', () => {
    const now = Date.parse('2026-12-16T23:30:00Z')
    expect(formatWidgetDate('2026-12-16T23:45:00Z', 'relative', now)).toBe('in 15m')
    expect(formatWidgetDate('2026-12-16T23:20:00Z', 'relative', now)).toBe('10m ago')
  })
})

describe('WidgetFrame / WidgetNodeView', () => {
  it('renders all 11 closed node types and tolerates unknown nodes without crashing', () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const root = createRoot(host)
    const onIntent = vi.fn()

    const withUnknown: WidgetSnapshot = {
      ...FULL_SNAPSHOT,
      layout: {
        type: 'Stack',
        dir: 'v',
        children: [
          FULL_SNAPSHOT.layout,
          { type: 'FutureUnknownWidgetNode', secret: 1 } as unknown as WidgetSnapshot['layout'],
        ],
      },
    }

    act(() => {
      root.render(
        <WidgetFrame
          snapshot={withUnknown}
          family="large"
          appearance="dark"
          nowMs={Date.parse('2026-12-16T23:30:00Z')}
          onButtonIntent={onIntent}
        />,
      )
    })

    expect(host.textContent).toContain('Design review')
    expect(host.textContent).toContain('92%')
    expect(host.textContent).toContain('rpc::link')
    expect(host.textContent).toContain('in 15m')
    expect(host.querySelector('[data-widget-node="Gauge"]')).not.toBeNull()
    expect(host.querySelector('[data-widget-node="Sparkline"]')).not.toBeNull()
    expect(host.querySelector('[data-widget-node="Divider"]')).not.toBeNull()
    expect(host.querySelector('[data-widget-node="Spacer"]')).not.toBeNull()

    const btn = host.querySelector<HTMLButtonElement>('[data-widget-node="Button"]')
    expect(btn).not.toBeNull()
    act(() => {
      btn!.click()
    })
    expect(onIntent).toHaveBeenCalledWith({
      kind: 'deck_action',
      deck: 'theuth-ci',
      action: 'rerun',
    })

    act(() => root.unmount())
  })
})

describe('widget-render-client', () => {
  it('answers started then done with PNG base64 on WidgetRenderRequested', async () => {
    const answers: Array<{ id: string; reply: WidgetRenderAnswer; session: string }> = []
    const stop = installWidgetRender({
      client: 'desktop',
      answer: (id, reply, session) => {
        answers.push({ id, reply, session })
      },
      rasterizeNode: async () => SAMPLE_PNG_B64,
    })

    try {
      const req: WidgetRenderRequestedEvent = {
        type: 'WidgetRenderRequested',
        id: 'wr-1',
        session: 'sess-1',
        widget_id: FULL_SNAPSHOT.widget_id,
        name: 'CI Health',
        family: 'medium',
        appearance: 'light',
        snapshot: FULL_SNAPSHOT,
      }
      dispatch([{ key: WIDGET_RENDER_REQUESTED_TOPIC, event: req } as never])

      await vi.waitFor(() => {
        expect(answers.length).toBeGreaterThanOrEqual(2)
      })
      expect(answers[0]).toEqual({
        id: 'wr-1',
        reply: { kind: 'started', client: 'desktop' },
        session: 'sess-1',
      })
      expect(answers[1]!.reply).toMatchObject({
        kind: 'done',
        width: 364,
        height: 170,
        png_base64: SAMPLE_PNG_B64,
        errors: [],
        client: 'desktop',
      })

      // Resolved event for unknown/finished id is safe no-op.
      dispatch([{ key: WIDGET_RENDER_RESOLVED_TOPIC, event: { type: 'WidgetRenderResolved', id: 'wr-1' } } as never])
    } finally {
      stop()
    }
  })
})

describe('WidgetsSettingsTab', () => {
  it('renders widget previews, bound deck, last push, family switcher, and delete flow', async () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const root = createRoot(host)
    const qc = new QueryClient()
    const onDelete = vi.fn(async () => {})

    act(() => {
      root.render(
        <QueryClientProvider client={qc}>
          <WidgetsSettingsTab itemsOverride={[SAMPLE_SUMMARY]} onDeleteOverride={onDelete} />
        </QueryClientProvider>,
      )
    })

    expect(host.textContent).toContain('CI Health')
    expect(host.textContent).toContain('theuth-ci.summary')
    expect(host.textContent).toContain('4/60 pushes today')
    expect(host.textContent).toContain('Pushed')

    // Switch preview family pill to Medium
    const medBtn = Array.from(host.querySelectorAll('button')).find((b) => b.textContent === 'Medium')
    expect(medBtn).toBeDefined()
    act(() => medBtn!.click())
    expect(host.querySelector('[data-widget-family="medium"]')).not.toBeNull()

    // Click Delete -> opens confirm dialog -> confirm deletes
    const delBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Delete widget CI Health"]')
    expect(delBtn).not.toBeNull()
    act(() => delBtn!.click())

    const confirmBtn = Array.from(document.body.querySelectorAll('button')).find(
      (b) => b.textContent === 'Delete widget',
    )
    expect(confirmBtn).toBeDefined()
    await act(async () => {
      confirmBtn!.click()
    })
    expect(onDelete).toHaveBeenCalledWith(SAMPLE_SUMMARY.id)

    act(() => root.unmount())
  })

  it('renders empty state when no widgets exist and shows staleness label when snapshot is stale', () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const root = createRoot(host)
    const qc = new QueryClient()

    act(() => {
      root.render(
        <QueryClientProvider client={qc}>
          <WidgetsSettingsTab itemsOverride={[]} />
        </QueryClientProvider>,
      )
    })
    expect(host.textContent).toContain('No widgets yet')

    // Render stale snapshot in light appearance
    act(() => {
      root.render(
        <WidgetFrame
          snapshot={{
            ...FULL_SNAPSHOT,
            generated_ms: Date.parse('2026-12-16T22:00:00Z'),
            stale_after_ms: Date.parse('2026-12-16T22:30:00Z'),
          }}
          family="medium"
          appearance="light"
          nowMs={Date.parse('2026-12-16T23:30:00Z')}
        />,
      )
    })
    expect(host.textContent).toContain('Stale')
    expect(host.querySelector('[data-widget-appearance="light"]')).not.toBeNull()

    act(() => root.unmount())
  })
})
