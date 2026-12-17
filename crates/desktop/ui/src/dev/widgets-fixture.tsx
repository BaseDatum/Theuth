import '@/styles.css'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createRootRoute, createRouter, RouterProvider } from '@tanstack/react-router'
import { useState } from 'react'
import { createRoot } from 'react-dom/client'
import { WidgetsSettingsTab } from '@/components/widgets/WidgetsSettingsTab'
import type { WidgetSummary } from '@/components/widgets/types'

const params = new URLSearchParams(window.location.search)
const theme = params.get('theme')
if (theme === 'light') {
  document.documentElement.classList.remove('dark')
  document.documentElement.classList.add('light')
} else if (theme === 'dark') {
  document.documentElement.classList.remove('light')
  document.documentElement.classList.add('dark')
}

const now = Date.now()

const INITIAL_WIDGETS: WidgetSummary[] = [
  {
    id: 'w_01JFK7A0000000000000000001',
    name: 'Next meeting',
    rev: 3,
    families: ['medium', 'small', 'accessoryRectangular'],
    layout: {
      type: 'Stack',
      dir: 'v',
      gap: 6,
      children: [
        {
          type: 'Stack',
          dir: 'h',
          gap: 6,
          align: 'center',
          children: [
            { type: 'Symbol', name: 'calendar', tone: 'accent' },
            { type: 'Text', text: 'Design Review · iOS Widgets', style: 'headline', lines: 1 },
          ],
        },
        { type: 'Date', date: new Date(now + 22 * 60_000).toISOString(), style: 'relative' },
        {
          type: 'Text',
          text: 'Finalize shared WidgetSpec contract & APNs push budget',
          style: 'caption',
          tone: 'muted',
          lines: 2,
        },
        { type: 'Spacer' },
        {
          type: 'Button',
          label: 'Join call',
          symbol: 'video.fill',
          intent: { kind: 'open_url', url: 'https://meet.example.com/widgets' },
        },
      ],
    },
    data: { deck: 'calendar-today', key: 'next_meeting' },
    refresh: { min_interval_secs: 900 },
    tap: { open: 'theuth://decks/calendar-today' },
    created_by: 'sess-demo',
    updated_ms: now - 180_000,
    last_push_ms: now - 360_000,
    last_snapshot_ms: now - 120_000,
    pushes_today: 7,
    daily_budget: 60,
    last_error: null,
    latest_snapshot: null,
  },
  {
    id: 'w_01JFK7A0000000000000000002',
    name: 'CI Health',
    rev: 5,
    families: ['medium', 'small', 'large'],
    layout: {
      type: 'Stack',
      dir: 'h',
      gap: 12,
      align: 'center',
      children: [
        { type: 'Gauge', value: 0.94, min: 0, max: 1, label: 'Pass' },
        {
          type: 'Stack',
          dir: 'v',
          gap: 4,
          children: [
            { type: 'Metric', label: 'theuth-ci', value: '94%', delta: '+3%', trend: 'up' },
            { type: 'Sparkline', values: [0.82, 0.85, 0.88, 0.9, 0.94] },
            {
              type: 'List',
              items: [
                { title: 'rpc-core::roundtrip', detail: '14m', tone: 'danger' },
                { title: 'widgets::tests', detail: 'ok', tone: 'success' },
              ],
              max: 2,
            },
          ],
        },
      ],
    },
    data: { deck: 'theuth-ci', key: 'summary' },
    refresh: { min_interval_secs: 900 },
    tap: { open: 'theuth://decks/theuth-ci' },
    created_by: 'sess-demo',
    updated_ms: now - 900_000,
    last_push_ms: now - 720_000,
    last_snapshot_ms: now - 300_000,
    pushes_today: 12,
    daily_budget: 60,
    last_error: null,
    latest_snapshot: null,
  },
  {
    id: 'w_01JFK7A0000000000000000003',
    name: 'Mesh Nodes',
    rev: 1,
    families: ['small', 'medium'],
    layout: {
      type: 'Stack',
      dir: 'v',
      gap: 6,
      children: [
        {
          type: 'Stack',
          dir: 'h',
          gap: 6,
          align: 'center',
          children: [
            { type: 'Symbol', name: 'network', tone: 'success' },
            { type: 'Text', text: 'Mesh', style: 'headline' },
          ],
        },
        {
          type: 'List',
          items: [
            { title: 'mac-studio', detail: '3 jobs', tone: 'success' },
            { title: 'win-box', detail: 'idle', tone: 'success' },
            { title: 'droplet', detail: '81% disk', tone: 'warning' },
          ],
          max: 3,
        },
      ],
    },
    data: { static: { online: 3 } },
    refresh: { min_interval_secs: 1800 },
    tap: null,
    created_by: 'sess-demo',
    updated_ms: now - 3_600_000,
    last_push_ms: null,
    last_snapshot_ms: now - 3_600_000,
    pushes_today: 0,
    daily_budget: 60,
    last_error: null,
    latest_snapshot: null,
  },
]

const qc = new QueryClient()

function FixturePage() {
  const [items, setItems] = useState(INITIAL_WIDGETS)
  return (
    <div className="min-h-screen bg-bg-base text-fg-primary">
      <div className="mx-auto max-w-4xl px-6 py-8">
        <WidgetsSettingsTab
          itemsOverride={items}
          onDeleteOverride={async (id) => {
            setItems((prev) => prev.filter((w) => w.id !== id))
          }}
        />
      </div>
    </div>
  )
}

const rootRoute = createRootRoute({ component: FixturePage })
const router = createRouter({ routeTree: rootRoute })

createRoot(document.getElementById('root')!).render(
  <QueryClientProvider client={qc}>
    <RouterProvider router={router} />
  </QueryClientProvider>,
)
