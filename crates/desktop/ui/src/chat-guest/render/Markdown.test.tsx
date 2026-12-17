// Design 251 §6 T4: agent text reaches the guest origin only through the sanitising markdown pipeline.
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import { isGuestFile, MarkdownBody } from './Markdown'

const html = (text: string) => renderToStaticMarkup(createElement(MarkdownBody, { id: 'a1', text, streaming: false }))

describe('guest markdown', () => {
  test('raw HTML cannot run script or event handlers', () => {
    const out = html('hi <img src=x onerror="alert(1)"> <script>alert(2)</script> <b onclick="x()">b</b>')
    expect(out).not.toMatch(/<script/i)
    expect(out).not.toMatch(/onerror|onclick/i)
  })

  test('javascript: and data: links are not links', () => {
    const out = html('[a](javascript:alert(1)) [b](data:text/html,<script>1</script>) [c](theuth://x)')
    expect(out).not.toMatch(/href="(javascript|data|theuth):/i)
  })

  test('https links open in a new tab with no opener and no referrer', () => {
    const out = html('[docs](https://example.com/a)')
    expect(out).toContain('href="https://example.com/a"')
    expect(out).toContain('rel="noopener noreferrer"')
    expect(out).toContain('target="_blank"')
  })

  test('only projected files load as images; remote and local paths do not', () => {
    const out = html('![a](https://evil.example/p.png) ![b](/Users/sky/secret.png) ![c](file:///etc/passwd)')
    expect(out).not.toMatch(/<img/i)
    expect(isGuestFile('/c/f/AAAAAAAAAAAAAAAAAAAAAA')).toBe(true)
    expect(isGuestFile('/c/f/../x')).toBe(false)
  })
})
