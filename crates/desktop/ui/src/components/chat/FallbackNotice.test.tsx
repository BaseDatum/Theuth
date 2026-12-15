import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { DisclosureScope } from './disclosure'
import { MessageError } from './MessageInfo'

const render = (text: string, child?: string) =>
  renderToStaticMarkup(createElement(TooltipProvider, null, createElement(DisclosureScope, { value: 'm1' }, createElement(MessageError, { text, child }))))

test('a `model fallback:` error renders as a calm notice, not a red error card', () => {
  const html = render('model fallback: anthropic/claude-opus-4-8 hit a usage limit; continuing on anthropic/claude-sonnet-5-5 (fallback 1 of 2)')
  expect(html).toContain('data-notice="model-fallback"')
  expect(html).toContain('role="status"')
  expect(html).toContain('Switched to')
  expect(html).toContain('anthropic/claude-sonnet-5-5')
  expect(html).toContain('usage limit on')
  expect(html).toContain('anthropic/claude-opus-4-8')
  expect(html).toContain('1 of 2')
  expect(html).not.toContain('role="alert"')
  expect(html).not.toContain('text-danger')
  expect(html).not.toContain('bg-danger-bg')
})

test('a custom or relayed `model fallback:` message still renders as a calm notice', () => {
  const relayed = render('↳ researcher error: model fallback: switched to agy / claude-sonnet-5-5')
  expect(relayed).toContain('data-notice="model-fallback"')
  expect(relayed).toContain('↳ researcher')
  expect(relayed).toContain('switched to agy / claude-sonnet-5-5')
  expect(relayed).not.toContain('role="alert"')
})

test('a normal error still renders as the red ErrorCard', () => {
  const html = render(`model: Web stream error for model 'anthropic::claude-opus-4-8': status 401. Body: {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}`)
  expect(html).toContain('role="alert"')
  expect(html).toContain('text-danger')
  expect(html).toContain('Anthropic rejected the credentials')
  expect(html).not.toContain('data-notice="model-fallback"')
})
