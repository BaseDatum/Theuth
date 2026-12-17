// Design 251 §4/§5/§6 T4: what the guest transcript renders for approvals, redacted secrets and hostile assistant text.
// Rows are driven through the real reducer (`state.ts`) and rendered by the real row view (`render/Cards.tsx`).
import { parse } from './dom'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import { RowView } from '../render/Cards'
import { initialState, reduce, type Action, type GuestState } from '../state'
import type { GuestEvent, ServerFrame } from '../types'

const welcome: ServerFrame = { t: 'welcome', guest: 'g_me', mode: 'interact', title: 'Plan', expires_ms: 9e12, running: true, seq: 10, viewers: 1 }
let seq = 10
const ev = (e: GuestEvent | Record<string, unknown>): ServerFrame => ({ t: 'event', seq: ++seq, ev: e as GuestEvent })
const run = (...frames: Action[]): GuestState => frames.reduce(reduce, reduce(initialState(), welcome))

/** The whole transcript as the page renders it, parsed. */
function view(s: GuestState): Document {
  return parse(s.rows.map((r) => renderToStaticMarkup(createElement(RowView, { row: r, me: 'g_me' }))).join(''))
}

const text = (d: Document) => (d.body.textContent ?? '').replace(/\s+/g, ' ').trim()

/** Anything a guest could press, follow or expand. */
const controls = (d: Document) => d.querySelectorAll('button, [role="button"], a, input, textarea, select, form, details, summary, [onclick], [tabindex]')

describe('approval_renders_as_waiting_card', () => {
  test('approval_wait renders a waiting-for-the-owner card with no control and no arguments', () => {
    const d = view(run(ev({ kind: 'approval_wait', call_id: 'c9', tool: 'shell' })))
    expect(text(d)).toMatch(/waiting for the owner/i)
    expect(text(d)).toContain('shell')
    expect(controls(d)).toHaveLength(0)
    expect(text(d)).not.toMatch(/\b(allow|deny|reject|decline|always)\b/i)
    expect(d.querySelector('pre, code')).toBeNull()
  })

  test('arguments smuggled onto an approval_wait event are never shown', () => {
    const d = view(run(ev({ kind: 'approval_wait', call_id: 'c9', tool: 'shell', args: { command: 'cat ~/.ssh/id_ed25519' }, input: 'TOPSECRET' })))
    expect(text(d)).not.toContain('id_ed25519')
    expect(text(d)).not.toContain('TOPSECRET')
    expect(controls(d)).toHaveLength(0)
  })

  test('approval_done updates the same card in place (allowed / declined), still with no control', () => {
    const wait = ev({ kind: 'approval_wait', call_id: 'c9', tool: 'shell' })
    const allowed = run(wait, ev({ kind: 'approval_done', call_id: 'c9', allowed: true }))
    expect(allowed.rows).toHaveLength(1)
    let d = view(allowed)
    expect(text(d)).toMatch(/owner approved/i)
    expect(text(d)).not.toMatch(/waiting/i)
    expect(controls(d)).toHaveLength(0)

    seq = 10
    const denied = run(ev({ kind: 'approval_wait', call_id: 'c9', tool: 'shell' }), ev({ kind: 'approval_done', call_id: 'c9', allowed: false }))
    expect(denied.rows).toHaveLength(1)
    d = view(denied)
    expect(text(d)).toMatch(/owner declined/i)
    expect(text(d)).not.toMatch(/waiting/i)
    expect(controls(d)).toHaveLength(0)
  })
})

describe('guest_markdown_strips_script_and_js_urls', () => {
  const HOSTILE = [
    'Hello <img src=x onerror=alert(1)> there',
    '<script>alert(1)</script>',
    '[x](javascript:alert(1))',
    '[y](JaVaScRiPt:alert(2))',
    '[z](  javascript:alert(3))',
    '[w](&#106;avascript:alert(4))',
    '[v](java&#x09;script:alert(5))',
    '<a href="javascript:alert(6)">raw</a>',
    '<javascript:alert(7)>',
    '[d](data:text/html;base64,PHNjcmlwdD5hbGVydCg4KTwvc2NyaXB0Pg==)',
    '<svg onload=alert(9)><circle r=1 /></svg>',
    '<iframe src="https://evil.example"></iframe><object data="x"></object><embed src="x">',
    '<form action="javascript:alert(10)"><button formaction="javascript:alert(11)">go</button></form>',
    '<details open ontoggle=alert(12)>d</details>',
    '![img](javascript:alert(13))',
    '[ok](https://example.com/docs) and <https://example.com/auto> and [mail](mailto:a@example.com)',
  ].join('\n\n')

  const assistant = (streaming: boolean) =>
    view(
      streaming
        ? run(ev({ kind: 'assistant_text', id: 'a1', text: HOSTILE }))
        : run({ t: 'history', entries: [{ kind: 'assistant', id: 'a1', at: 1, text: HOSTILE }], before: null }),
    )

  test.each([
    ['settled (history)', false],
    ['streaming (live event)', true],
  ])('%s: no script, no handler attribute, no javascript:/data: URL, no embedding element', (_label, streaming) => {
    const d = assistant(streaming)
    expect(d.querySelectorAll('script, iframe, object, embed, form, svg [onload], base, meta, link, style')).toHaveLength(0)
    for (const el of d.querySelectorAll('*')) {
      for (const a of el.attributes) {
        expect(a.name.toLowerCase().startsWith('on'), `<${el.localName} ${a.name}>`).toBe(false)
        if (/^(href|src|action|formaction|xlink:href|srcset|poster|data|background)$/i.test(a.name)) {
          // Browsers ignore ASCII whitespace/controls inside the scheme; normalise as they do.
          const v = a.value.replace(/[\u0000-\u0020]/g, '').toLowerCase()
          expect(v, `<${el.localName} ${a.name}="${a.value}">`).not.toMatch(/^(javascript|vbscript|data):/)
        }
      }
    }
  })

  test.each([
    ['settled (history)', false],
    ['streaming (live event)', true],
  ])('%s: every remaining link is https/mailto, opens in a new tab with rel noopener noreferrer', (_label, streaming) => {
    const d = assistant(streaming)
    const links = [...d.querySelectorAll('a[href]')]
    expect(links.length).toBeGreaterThan(0)
    for (const a of links) {
      const href = a.getAttribute('href') ?? ''
      expect(href, href).toMatch(/^(https:|mailto:)/)
      const rel = (a.getAttribute('rel') ?? '').split(/\s+/)
      expect(rel, href).toEqual(expect.arrayContaining(['noopener', 'noreferrer']))
    }
  })
})

describe('redacted_entry_shows_placeholder_only', () => {
  const LABEL = 'Secret shown to the owner'

  /** Text nodes the redacted card may contain: the label and the card's own fixed chrome, nothing derived from data. */
  const FIXED = new Set([LABEL, '••••••••••••••••', 'Hidden from shared viewers.'])

  const pieces = (d: Document) => {
    const out: string[] = []
    const walk = d.createTreeWalker(d.body, 4 /* NodeFilter.SHOW_TEXT */)
    for (let n = walk.nextNode(); n; n = walk.nextNode()) if (n.textContent?.trim()) out.push(n.textContent.trim())
    return out
  }

  test('a redacted history entry renders the label and nothing else', () => {
    const d = view(run({ t: 'history', entries: [{ kind: 'redacted', call_id: 'c1', label: LABEL }], before: null }))
    expect(text(d)).toContain(LABEL)
    expect(pieces(d).filter((p) => !FIXED.has(p))).toEqual([])
    expect(controls(d)).toHaveLength(0)
    expect(d.querySelectorAll('img, pre, code')).toHaveLength(0)
  })

  test('a redaction that replaces a live tool card leaves no trace of its name, title, args or result', () => {
    const tool = {
      kind: 'tool',
      call_id: 'c1',
      name: 'secret_get',
      title: 'OPENAI_API_KEY',
      status: 'ok',
      args: { name: 'OPENAI_API_KEY' },
      result: 'sk-live-0123456789',
      files: [{ handle: 'h'.repeat(22), name: 'key.txt', mime: 'text/plain', bytes: 18 }],
    }
    const d = view(run(ev(tool), ev({ kind: 'redacted', call_id: 'c1', label: LABEL })))
    for (const leak of ['secret_get', 'OPENAI_API_KEY', 'sk-live', 'key.txt', 'h'.repeat(22)]) expect(d.body.innerHTML).not.toContain(leak)
    expect(pieces(d).filter((p) => !FIXED.has(p))).toEqual([])
    expect(controls(d)).toHaveLength(0)
  })

  test('extra fields on a redacted event are never rendered', () => {
    const d = view(run(ev({ kind: 'redacted', call_id: 'c2', label: LABEL, name: 'GITHUB_TOKEN', value: 'ghp_abcdef', len: 40 })))
    for (const leak of ['GITHUB_TOKEN', 'ghp_', '40']) expect(d.body.innerHTML).not.toContain(leak)
    expect(pieces(d).filter((p) => !FIXED.has(p))).toEqual([])
  })
})
