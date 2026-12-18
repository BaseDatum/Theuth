// Dev-only visual proof for the composer usage pace bar across all states (under-pace, on-pace, over-pace, well-over,
// 5-hour window, narrow phone width, and unknown-period fallback) in light and dark themes.
// Open `/src/dev/usage-pace-fixture.html` (`?theme=dark`).
import '@/styles.css'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { ComposerMeta, type MetaData } from '@/components/chat/ComposerMeta'
import {
  formatLimitGlance,
  formatPaceTooltip,
  limitTone,
  resolveWindowPace,
} from '@/components/chat/subscription-limit'
import type { UsageWindow } from '@/rpc/bindings/method.agent.output'

const query = new URLSearchParams(location.search)
const isDark = query.get('theme') === 'dark'
document.documentElement.classList.toggle('dark', isDark)

const H = 3_600_000
const D = 86_400_000
// Fixed local anchor: Thu 2026-12-17 12:30 local time.
const NOW = new Date(2026, 11, 17, 12, 30, 0).getTime()
const MON_0900 = new Date(2026, 11, 21, 9, 0, 0).getTime() // ~3.85d left -> day 4 of 7
const WEEKLY_DAY4_RESET = NOW + 3.5 * D // exactly 50% elapsed -> day 4 of 7
const FIVE_H_RESET = NOW + (1 * H + 50 * 60_000) // 3h 10m of 5h elapsed (63.3%)

type Case = {
  id: string
  heading: string
  subtitle: string
  widthClass?: string
  window: UsageWindow
  status?: 'ok' | 'warn' | 'limited'
}

const CASES: Case[] = [
  {
    id: 'under-pace',
    heading: 'Under-pace (muted)',
    subtitle: '30% used · 50% elapsed (day 4 of 7)',
    window: { id: 'seven_day', label: 'Weekly', used_fraction: 0.3, resets_at_ms: WEEKLY_DAY4_RESET, window_secs: 604_800, history: [] },
  },
  {
    id: 'on-pace',
    heading: 'On-pace (muted)',
    subtitle: '50% used · 50% elapsed (day 4 of 7)',
    window: { id: 'seven_day', label: 'Weekly', used_fraction: 0.5, resets_at_ms: WEEKLY_DAY4_RESET, window_secs: 604_800, history: [] },
  },
  {
    id: 'over-pace',
    heading: 'Over-pace (amber)',
    subtitle: '60% used · 50% elapsed (+10% ahead)',
    window: { id: 'seven_day', label: 'Weekly', used_fraction: 0.6, resets_at_ms: WEEKLY_DAY4_RESET, window_secs: 604_800, history: [] },
  },
  {
    id: 'well-over',
    heading: 'Well-over (red)',
    subtitle: '78% used · 50% elapsed (+28% ahead)',
    window: { id: 'seven_day', label: 'Weekly', used_fraction: 0.78, resets_at_ms: WEEKLY_DAY4_RESET, window_secs: 604_800, history: [] },
  },
  {
    id: 'five-hour',
    heading: '5-hour window (amber)',
    subtitle: '70% used · 3h 10m of 5h',
    window: { id: 'five_hour', label: '5-hour', used_fraction: 0.7, resets_at_ms: FIVE_H_RESET, window_secs: 18_000, history: [] },
  },
  {
    id: 'phone-limited',
    heading: 'Phone width 320px · 100% (red)',
    subtitle: '100% used · 2h of 5h',
    widthClass: 'w-[320px]',
    status: 'limited',
    window: { id: 'five_hour', label: '5-hour', used_fraction: 1.0, resets_at_ms: NOW + 3 * H, window_secs: 18_000, history: [] },
  },
  {
    id: 'unknown-fallback',
    heading: 'Unknown window length (no tick)',
    subtitle: 'Fallback to plain text when period is unknown',
    window: { id: 'primary', label: 'Window', used_fraction: 0.42, resets_at_ms: MON_0900, window_secs: null, history: [] },
  },
]

function buildMeta(c: Case): MetaData {
  const pace = resolveWindowPace(c.window, NOW, c.status)
  const title = formatPaceTooltip(c.window, NOW)
  return {
    limit: {
      text: formatLimitGlance(c.window, NOW, c.status),
      tone: limitTone(c.window, c.status),
      title,
      ariaLabel: title,
      windowId: c.window.id,
      rowId: 'anthropic:oauth',
      pace,
    },
  }
}

function Fixture() {
  return (
    <main
      id="usage-pace-board"
      className="min-h-screen bg-background p-5 text-foreground antialiased"
    >
      <div className="mx-auto flex max-w-[560px] flex-col gap-2.5">
        <header className="flex items-baseline justify-between border-b border-border pb-1.5">
          <h1 className="text-[14px] font-semibold tracking-tight">Composer usage pace bar</h1>
          <span className="font-mono text-[11px] text-fg-tertiary">{isDark ? 'dark theme' : 'light theme'}</span>
        </header>
        {CASES.map((c) => {
          const meta = buildMeta(c)
          return (
            <section key={c.id} data-case={c.id} className="flex flex-col gap-1">
              <div className="flex items-baseline justify-between gap-2 text-[11px]">
                <span className="font-medium text-fg-secondary">{c.heading}</span>
                <span className="text-fg-tertiary">{c.subtitle}</span>
              </div>
              <div
                className={`${c.widthClass ?? 'w-full'} rounded-2xl border border-border-subtle bg-elevated px-3 pt-1 pb-2 shadow-sm`}
              >
                <ComposerMeta session={`fixture-${c.id}`} meta={meta} />
                <div className="mt-1 flex items-center justify-between gap-2 text-[13px] text-fg-tertiary/60">
                  <span className="shrink-0">Ask anything…</span>
                  <span className="truncate font-mono text-[10px] text-fg-tertiary/80">{meta.limit?.title}</span>
                </div>
              </div>
            </section>
          )
        })}
      </div>
    </main>
  )
}

const routeTree = createRootRoute({ component: Fixture })
const router = createRouter({ routeTree, history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <RouterProvider router={router} />
  </StrictMode>,
)
