import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { HtmlPage } from './HtmlPage'

// A phone: lib/page-weight's device check says constrained; the rest of the module is real.
vi.mock('@/lib/page-weight', async (actual) => ({ ...(await actual<typeof import('@/lib/page-weight')>()), constrainedDevice: () => true }))
vi.mock('@/lib/page-theme', async (actual) => ({ ...(await actual<typeof import('@/lib/page-theme')>()), useHtmlPageTheme: () => ({ appearance: 'dark', variables: {} }) }))

const frame = `<iframe sandbox="allow-scripts" srcdoc="${'&lt;p&gt;story&lt;/p&gt;'.repeat(2000)}"></iframe>`

test('a_heavy_page_on_a_phone_waits_for_a_tap_instead_of_framing', () => {
  const html = `<div>${frame}${frame}${frame}</div>`
  const out = renderToStaticMarkup(createElement(HtmlPage, { callId: 'heavy', html, title: 'Directions', cap: 1600 }))
  expect(out).toContain('Large page')
  expect(out).toContain('3 embedded pages')
  expect(out).toContain('>Load page</button>')
  expect(out).not.toContain('<iframe')
  // Compact: the gate does not reserve the page's 1600 px.
  expect(out).toContain('style="height:240px"')
})

test('a_light_page_on_a_phone_is_not_gated', () => {
  const out = renderToStaticMarkup(createElement(HtmlPage, { callId: 'light', html: '<h1>Chart</h1>', title: 'Chart', cap: 320 }))
  expect(out).not.toContain('Load page')
  expect(out).toContain('style="height:320px"')
})
