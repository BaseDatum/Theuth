import '../settings/test-dom'
import { act, createElement as h, useImperativeHandle } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { CompileOutput, Page } from '@/lib/typst-types'
import type { DocOpened } from './rpc'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { TypstDocPane } from './TypstDocPane'

const goTo = vi.fn()
let mobile = false
const shown: ((e: unknown) => void)[] = []

vi.mock('./TypstEditor', () => ({
  TypstEditor: ({ value, ref }: { value: string; ref?: React.Ref<{ goTo: typeof goTo }> }) => {
    useImperativeHandle(ref, () => ({ goTo }))
    return h('textarea', { 'data-testid': 'editor', value, readOnly: true })
  },
}))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => mobile }))
vi.mock('@/components/chat/ArtifactCard', () => ({ saveAs: vi.fn() }))
vi.mock('@/link/engines', () => ({ useEngines: (sel: (s: { active: null }) => unknown) => sel({ active: null }) }))
vi.mock('@/store/sessions', () => ({
  on: (_topic: string, _type: string, cb: (e: unknown) => void) => {
    shown.push(cb)
    return () => shown.splice(shown.indexOf(cb), 1)
  },
}))

const page = (index: number): Page => ({ index, hash: `h${index}`, widthPt: 600, heightPt: 800, svg: '<svg xmlns="http://www.w3.org/2000/svg"/>' })
const out = (over: Partial<CompileOutput> = {}): CompileOutput => ({
  key: 'k', ok: true, pages: [page(0), page(1), page(2)], diagnostics: [], notes: [], slides: false, cached: false, millis: 9, ...over,
})
const opened = (over: Partial<DocOpened> = {}): DocOpened => ({
  session: 's1', artifact: 'call-1', version: 1, name: 'report.typ', source: '= Report', output: out(), ...over,
})
const api = {
  typst_doc_open: vi.fn(async () => opened()),
  typst_doc_update: vi.fn(async () => out()),
  typst_doc_save: vi.fn(),
  typst_doc_jump: vi.fn(async () => ({ line: 4, col: 2 })),
  typst_doc_close: vi.fn(async () => null),
  typst_export: vi.fn(),
  get_artifact: vi.fn(),
}
vi.mock('@/lib/rpc', () => ({ useApi: () => api }))

const artifact = (over: Partial<Artifact> = {}) =>
  ({ call_id: 'call-1', session: 'chat-1', name: 'report.typ', version: 1, kind: 'typst', title: 'report.typ', ...over }) as Artifact

let root: Root
let host: HTMLElement
const render = async (a: Artifact) => {
  await act(async () => root.render(h(TooltipProvider, null, h(TypstDocPane, { artifact: a, fill: true }))))
}
const q = (sel: string) => host.querySelector(sel)
const click = async (el: Element | null) => {
  if (!el) throw new Error('missing element')
  await act(async () => {
    el.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: 150, clientY: 100 }))
  })
}

beforeEach(() => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  mobile = false
  goTo.mockClear()
  api.typst_doc_open.mockImplementation(async () => opened())
})
afterEach(async () => {
  await act(async () => root.unmount())
  host.remove()
})

describe('TypstDocPane', () => {
  test('desktop: editor and preview side by side, page strip, toolbar meta; closes the session on unmount', async () => {
    await render(artifact())
    expect(api.typst_doc_open).toHaveBeenCalledWith('call-1')
    expect(q('[data-testid=editor]')).not.toBeNull()
    expect(host.querySelectorAll('[data-testid=typst-preview] img')).toHaveLength(3)
    expect(q('nav[aria-label=Pages]')?.querySelectorAll('button')).toHaveLength(3)
    expect(host.textContent).toContain('3 pages · 9 ms')
    await act(async () => root.unmount())
    expect(api.typst_doc_close).toHaveBeenCalledWith('s1')
    root = createRoot(host)
  })

  test('compact: preview first, the Edit toggle swaps in the editor', async () => {
    mobile = true
    await render(artifact())
    expect(q('[data-testid=editor]')).toBeNull()
    expect(q('[data-testid=typst-preview]')).not.toBeNull()
    expect(q('nav[aria-label=Pages]')).toBeNull()
    await click(q('[aria-label=Edit]'))
    expect(q('[data-testid=editor]')).not.toBeNull()
    expect(q('[data-testid=typst-preview]')).toBeNull()
    await click(q('[aria-label=Preview]'))
    expect(q('[data-testid=typst-preview]')).not.toBeNull()
  })

  test('a page click asks typst_doc_jump for the point in pt and moves the editor there', async () => {
    await render(artifact())
    const img = host.querySelectorAll('[data-testid=typst-preview] img')[1]!
    img.getBoundingClientRect = () => ({ left: 100, top: 50, width: 300, height: 400, right: 400, bottom: 450, x: 100, y: 50, toJSON() {} })
    await click(img)
    // (150-100)/300 of 600 pt, (100-50)/400 of 800 pt.
    expect(api.typst_doc_jump).toHaveBeenCalledWith('s1', 1, 100, 100)
    expect(goTo).toHaveBeenCalledWith(4, 2)
  })

  test('compact page click switches to the editor before jumping', async () => {
    mobile = true
    await render(artifact())
    const img = host.querySelector('[data-testid=typst-preview] img')!
    img.getBoundingClientRect = () => ({ left: 0, top: 0, width: 600, height: 800, right: 600, bottom: 800, x: 0, y: 0, toJSON() {} })
    await click(img)
    expect(q('[data-testid=editor]')).not.toBeNull()
    expect(goTo).toHaveBeenCalledWith(4, 2)
  })

  test('a failing compile: error bar over the kept pages; a diagnostic jumps the editor', async () => {
    const diag = { severity: 'error', message: 'unknown variable: foo', hints: ['did you mean fo?'], file: null, line: 7, col: 3, endLine: 7, endCol: 6 }
    api.typst_doc_open.mockImplementation(async () => opened({ output: out({ ok: false, pages: [], diagnostics: [diag] }) }))
    await render(artifact())
    const bar = q('[role=alert]')
    expect(bar?.textContent).toContain('7:3 unknown variable: foo')
    await click(bar!.querySelector('button'))
    expect(goTo).toHaveBeenCalledWith(7, 3)
  })

  test('artifact.shown for the same document reloads a clean editor', async () => {
    await render(artifact())
    api.typst_doc_open.mockImplementation(async () => opened({ session: 's2', version: 2, source: '= Agent edit' }))
    await act(async () => {
      for (const cb of [...shown]) cb({ session: 'chat-1', artifact: { call_id: 'call-2', name: 'report.typ', version: 2 } })
    })
    expect(api.typst_doc_open).toHaveBeenLastCalledWith('call-2')
    expect((q('[data-testid=editor]') as HTMLTextAreaElement).value).toBe('= Agent edit')
    // Another document's event is not ours.
    await act(async () => {
      for (const cb of [...shown]) cb({ session: 'chat-1', artifact: { call_id: 'x', name: 'other.typ', version: 9 } })
    })
    expect(api.typst_doc_open).toHaveBeenCalledTimes(2)
  })
})
