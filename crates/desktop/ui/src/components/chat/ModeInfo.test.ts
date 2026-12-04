import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test } from 'vitest'
import { ModeInfo, type ModeInfoProps } from './ModeInfo'

let root: Root | null = null

const mount = async (props: ModeInfoProps) => {
  if (!root) {
    const host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
  }
  await act(async () => {
    root!.render(createElement(ModeInfo, props))
  })
}

afterEach(async () => {
  if (root) {
    const r = root
    root = null
    await act(async () => {
      r.unmount()
    })
  }
  document.body.innerHTML = ''
})

const trigger = () => document.querySelector<HTMLButtonElement>('button[aria-expanded]')!
const panel = () => {
  const id = trigger().getAttribute('aria-controls')
  expect(id).toBeTruthy()
  return document.getElementById(id!)!
}

test('collapsed by default with aria-expanded, aria-controls, Info icon, summary, and ChevronDown', async () => {
  await mount({ mode: 'epochs' })

  const btn = trigger()
  expect(btn.getAttribute('aria-expanded')).toBe('false')
  expect(btn.textContent).toBe('Classic context windows, folded into a summary when full.')
  expect(btn.querySelector('.lucide-info')).not.toBeNull()
  const chev = btn.querySelector('.lucide-chevron-down')
  expect(chev).not.toBeNull()
  expect(chev?.getAttribute('class') ?? '').not.toContain('rotate-180')

  const p = panel()
  expect(p.getAttribute('data-state')).toBe('closed')
  expect(p.getAttribute('aria-hidden')).toBe('true')
  expect(p.className).toContain('grid-rows-[0fr]')
  expect(p.hasAttribute('inert')).toBe(true)
})

test('toggles open and closed when clicked', async () => {
  await mount({ mode: 'endless', compactor: 'Same as the session' })

  expect(trigger().getAttribute('aria-expanded')).toBe('false')
  expect(panel().getAttribute('data-state')).toBe('closed')

  await act(async () => {
    trigger().click()
  })

  expect(trigger().getAttribute('aria-expanded')).toBe('true')
  expect(trigger().querySelector('.lucide-chevron-down')?.getAttribute('class') ?? '').toContain('rotate-180')
  expect(panel().getAttribute('data-state')).toBe('open')
  expect(panel().getAttribute('aria-hidden')).toBe('false')
  expect(panel().className).toContain('grid-rows-[1fr]')
  expect(panel().hasAttribute('inert')).toBe(false)

  await act(async () => {
    trigger().click()
  })

  expect(trigger().getAttribute('aria-expanded')).toBe('false')
  expect(panel().getAttribute('data-state')).toBe('closed')
  expect(panel().getAttribute('aria-hidden')).toBe('true')
  expect(panel().className).toContain('grid-rows-[0fr]')
})

test('stays open across mode changes and updates summary, paragraph, footer, and diagram', async () => {
  await mount({ mode: 'epochs' })
  await act(async () => {
    trigger().click()
  })
  expect(trigger().getAttribute('aria-expanded')).toBe('true')
  expect(panel().textContent).toContain('Epochs works like a classic chat:')
  expect(panel().textContent).toContain('Best for short, focused chats.')
  expect(panel().textContent).toContain('window 1 · full')
  expect(panel().textContent).toContain('summary + window 2')

  // Switch to Fractal while open — stays open and swaps content.
  await mount({ mode: 'endless', compactor: 'anthropic/claude-haiku-4-5' })
  expect(trigger().getAttribute('aria-expanded')).toBe('true')
  expect(panel().getAttribute('data-state')).toBe('open')
  expect(trigger().textContent).toBe('Older turns summarised into a zoomable tree.')
  expect(panel().textContent).toContain('Fractal starts every turn from a compressed view of the whole chat.')
  expect(panel().textContent).toContain('Best for long-running work. Compactor: anthropic/claude-haiku-4-5')
  expect(panel().textContent).toContain('coarse')
  expect(panel().textContent).toContain('verbatim')
  expect(panel().textContent).toContain('zoom any summary back')

  // Switch to Log while open — stays open and swaps content; no "Switch to epochs" button.
  await mount({ mode: 'log', logSupported: true })
  expect(trigger().getAttribute('aria-expanded')).toBe('true')
  expect(panel().getAttribute('data-state')).toBe('open')
  expect(trigger().textContent).toBe('Older turns kept verbatim in a searchable local log.')
  expect(panel().textContent).toContain('Log keeps recent turns in the context word for word.')
  expect(panel().textContent).toContain('Best when exact wording matters. Not available in private chats.')
  expect(panel().textContent).toContain('event log')
  expect(panel().textContent).toContain('markers + verbatim tail')
  expect(panel().textContent).toContain('search · read')
  expect(panel().textContent).not.toContain('Switch to epochs')
})

test('all three modes render theme-token SVGs without hardcoded hex colours or internal wire names', async () => {
  for (const mode of ['epochs', 'endless', 'log'] as const) {
    await mount({ mode, compactor: 'Same as the session' })
    const html = document.body.innerHTML
    expect(html).not.toMatch(/#[0-9a-f]{3,8}\b/i)
    expect(html).not.toMatch(/endless|memory/i)
    const diagram = panel().querySelector('svg')
    expect(diagram).not.toBeNull()
    expect(diagram?.getAttribute('viewBox')).toBe('0 0 250 120')
    expect(panel().innerHTML).toContain('md:grid-cols-[1fr_250px]')
  }
})

test('downgrades log to epochs when priv is true and reflects unsupported log engine in footer', async () => {
  await mount({ mode: 'log', priv: true })
  expect(trigger().textContent).toBe('Classic context windows, folded into a summary when full.')
  expect(panel().textContent).toContain('Epochs works like a classic chat:')

  await mount({ mode: 'log', priv: false, logSupported: false })
  expect(panel().textContent).toContain('Best when exact wording matters. Not supported by this engine.')
})
