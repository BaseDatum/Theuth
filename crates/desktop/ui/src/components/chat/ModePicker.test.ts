import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { MEMORY_MODES, MEMORY_MODE_LABELS, ModePicker } from './ModePicker'

test('ModePicker renders flat one-word Epochs | Fractal | Log tabs by default with underline active state', () => {
  expect(MEMORY_MODES).toEqual(['epochs', 'endless', 'log'])
  expect(MEMORY_MODE_LABELS).toEqual({ epochs: 'Epochs', endless: 'Fractal', log: 'Log' })

  const html = renderToStaticMarkup(createElement(ModePicker, { value: 'endless', onChange: () => {} }))
  expect(html).toContain('aria-label="Context mode"')
  expect(html).toContain('data-size="sm"')
  expect(html).toContain('data-variant="flat"')
  expect(html).not.toContain('data-variant="outline"')
  expect(html).toContain('border-b-[1.5px]')
  expect(html).toContain('text-fg-tertiary')
  expect(html).toContain('data-[state=on]:border-foreground')
  expect(html).toContain('data-[state=on]:text-foreground')
  expect(html).toMatch(/data-state="off" role="radio" aria-checked="false"[^>]*>Epochs<\/button>/)
  expect(html).toMatch(/data-state="on" role="radio" aria-checked="true"[^>]*>Fractal<\/button>/)
  expect(html).toMatch(/data-state="off" role="radio" aria-checked="false"[^>]*>Log<\/button>/)
  // Never leaks internal wire names (`endless` / `memory`) into rendered markup.
  expect(html).not.toMatch(/endless|memory/i)
})

test('ModePicker supports variant="segmented" for callers that keep the bordered group', () => {
  const html = renderToStaticMarkup(createElement(ModePicker, { value: 'epochs', onChange: () => {}, variant: 'segmented' }))
  expect(html).toContain('data-size="sm"')
  expect(html).toContain('data-variant="outline"')
  expect(html).toMatch(/data-state="on" role="radio" aria-checked="true"[^>]*>Epochs<\/button>/)
})

test('ModePicker disables individual modes with optional explanation tooltips and supports disabling the whole control', () => {
  const html = renderToStaticMarkup(
    createElement(ModePicker, {
      value: 'epochs',
      onChange: () => {},
      disabledModes: { log: 'Private sessions cannot use Log mode' },
    }),
  )
  expect(html).toMatch(/<button[^>]* disabled=""[^>]*title="Private sessions cannot use Log mode"[^>]*>Log<\/button>/)
  expect(html).not.toMatch(/<button[^>]* disabled=""[^>]*>Epochs<\/button>/)
  expect(html).not.toMatch(/<button[^>]* disabled=""[^>]*>Fractal<\/button>/)

  const allDisabled = renderToStaticMarkup(createElement(ModePicker, { value: 'log', onChange: () => {}, disabled: true }))
  expect(allDisabled.match(/ disabled=""/g)).toHaveLength(3)
  expect(allDisabled).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Log<\/button>/)
})

test('ModePicker applies custom titles and aria-label when provided', () => {
  const onChange = vi.fn()
  const html = renderToStaticMarkup(
    createElement(ModePicker, {
      value: 'epochs',
      onChange,
      'aria-label': 'Meeting context mode',
      titles: { endless: 'Fractal context · compactor: haiku' },
    }),
  )
  expect(html).toContain('aria-label="Meeting context mode"')
  expect(html).toContain('title="Fractal context · compactor: haiku"')
  expect(html).toContain('pointer-coarse:min-h-10')
})
