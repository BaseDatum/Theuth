import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterAll, afterEach, beforeAll, describe, expect, test, vi } from 'vitest'
import demoFat from './__fixtures__/demo-fat.json'
import wasm from './__fixtures__/demo_wasm.json'
import libdemo from './__fixtures__/libdemo-x64_so.json'
import { type Captured, fakeEngine } from './__fixtures__/engine'
import type { CallTool } from './api'
import { DisasmView, type DisasmViewProps } from './DisasmView'
import { installBackspaceGuard } from '@/lib/backspace-guard'

let unmount = async () => {}
// jsdom lays nothing out; the virtualised lists measure their scroll box with `offset*`: give it a tile's size.
beforeAll(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(800)
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(1280)
  // The virtualizer reads its viewport from `client*` (rows still from `offset*`).
  vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(800)
  vi.spyOn(Element.prototype, 'clientWidth', 'get').mockReturnValue(1280)
})
afterAll(() => vi.restoreAllMocks())
afterEach(async () => {
  await unmount()
})

async function mount(call: CallTool, extra: Partial<DisasmViewProps> = {}) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient()
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(DisasmView, { call, scope: 's1', path: '/fixtures/bin', className: 'h-[800px]', ...extra }))))
  return host
}

const view = (host: HTMLElement) => host.querySelector<HTMLElement>('[data-disasm]')!
const row = (host: HTMLElement, addr: string) => host.querySelector<HTMLElement>(`[data-addr="${addr}"]`)
const selected = (host: HTMLElement) => host.querySelector('[data-disasm-listing] [aria-selected="true"]')?.getAttribute('data-addr')
const key = (host: HTMLElement, k: string) => act(async () => void view(host).dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true })))
const tab = (host: HTMLElement, name: string) => act(async () => [...host.querySelectorAll<HTMLButtonElement>('[role=tab]')].find((b) => b.textContent === name)!.click())

describe('DisasmView over captured formats-binary replies', () => {
  test('ELF: labelled listing, a symbolised branch that jumps, and Back', async () => {
    const eng = fakeEngine(libdemo as Captured[])
    const host = await mount(eng.call)
    await vi.waitFor(() => expect(host.querySelector('[data-label="0x1370"]')?.textContent).toContain('classify:'))
    expect(host.querySelector('[data-disasm-status]')?.textContent).toContain('elf · x86-64 · shared library')
    // The function list on the left, from `functions`.
    expect([...host.querySelectorAll('[data-disasm-side="functions"] [data-name]')].map((e) => e.getAttribute('data-name'))).toEqual(['classify', 'greet', 'demo_main'])
    const js = row(host, '0x1372')!
    expect(js.textContent).toContain('js')
    const link = [...js.querySelectorAll('button')].find((b) => b.textContent?.includes('classify+0x29'))!
    await act(async () => link.click())
    expect(selected(host)).toBe('0x1399')
    // Backspace is the viewer's own binding: with the focus outside it (the body, as after a click elsewhere) it does
    // nothing here, and the app-wide guard (main.tsx) cancels WebKit's history-back default.
    const uninstall = installBackspaceGuard(window)
    try {
      ;(document.activeElement as HTMLElement | null)?.blur()
      const outside = new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true })
      await act(async () => void document.body.dispatchEvent(outside))
      expect(selected(host)).toBe('0x1399')
      expect(outside.defaultPrevented).toBe(true)
      // Inside the viewer, the guard leaves it alone and Back still works.
      await key(host, 'Backspace')
      expect(selected(host)).toBe('0x1372')
    } finally {
      uninstall()
    }
    // Every page asked for no more than the engine returns before truncating.
    for (const c of eng.calls.filter((x) => x.name === 'file_query')) {
      const a = c.args.args
      if (typeof a === 'object' && a !== null && 'count' in a) expect(c.args.max_rows).toBeGreaterThanOrEqual(Number(a.count))
    }
    expect(eng.misses).toEqual([])
  })

  test('keyboard: g opens go-to, a symbol jumps, arrows move, Enter follows, Esc closes', async () => {
    const eng = fakeEngine(libdemo as Captured[])
    const host = await mount(eng.call)
    await vi.waitFor(() => expect(row(host, '0x1370')).not.toBeNull())
    await key(host, 'g')
    const input = host.querySelector<HTMLInputElement>('input[aria-label="Go to"]')!
    expect(input).not.toBeNull()
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
      set.call(input, 'demo_main')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    await act(async () => input.form!.requestSubmit())
    await vi.waitFor(() => expect(selected(host)).toBe('0x13b0'))
    expect(host.querySelector('input[aria-label="Go to"]')).toBeNull()
    await key(host, 'ArrowUp')
    expect(selected(host)).not.toBe('0x13b0')
    await key(host, 'ArrowDown')
    expect(selected(host)).toBe('0x13b0')
    // demo_main: `call classify@plt` — Enter follows it into `.plt`, Backspace returns to the call.
    let guard = 0
    while (!row(host, selected(host)!)?.textContent?.includes('call') && guard++ < 6) await key(host, 'ArrowDown')
    expect(selected(host)).toBe('0x13b1')
    await key(host, 'Enter')
    await vi.waitFor(() => expect(selected(host)).toBe('0x13d0'))
    expect(host.querySelector('[data-disasm-status]')?.textContent).toContain('.plt')
    await key(host, 'Backspace')
    await vi.waitFor(() => expect(selected(host)).toBe('0x13b1'))
    await key(host, 'g')
    expect(host.querySelector('input[aria-label="Go to"]')).not.toBeNull()
    await act(async () => void host.querySelector('input[aria-label="Go to"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
    expect(host.querySelector('input[aria-label="Go to"]')).toBeNull()
  })

  test('Graph: the CFG of the function under the cursor, blocks and coloured edges', async () => {
    const host = await mount(fakeEngine(libdemo as Captured[]).call)
    await vi.waitFor(() => expect(row(host, '0x1370')).not.toBeNull())
    await tab(host, 'Graph')
    await vi.waitFor(() => expect(host.querySelectorAll('[data-block]').length).toBe(7))
    const kinds = [...host.querySelectorAll('[data-edge]')].map((e) => e.getAttribute('data-edge'))
    expect(kinds).toHaveLength(7)
    expect(kinds).toEqual(expect.arrayContaining(['taken', 'not_taken']))
    expect(host.querySelector('[data-block="0"]')?.textContent).toContain('classify')
  })

  test('Hex: rows from hexdump with the selected instruction tinted; Strings with offsets', async () => {
    const host = await mount(fakeEngine(libdemo as Captured[]).call)
    await vi.waitFor(() => expect(row(host, '0x1370')).not.toBeNull())
    await tab(host, 'Hex')
    await vi.waitFor(() => expect(host.querySelector('[data-offset="880"]')).not.toBeNull())
    // 0x370 = 880: `85 ff` (test edi, edi) is the selection.
    const r = host.querySelector('[data-offset="880"]')!
    expect(r.textContent).toContain('85')
    expect([...r.querySelectorAll('[data-mark]')].map((e) => e.textContent)).toEqual(['85', 'ff'])
    await tab(host, 'Strings')
    await vi.waitFor(() => expect(host.querySelector('[data-disasm-strings]')?.textContent).toContain('theuth binary fixture v1'))
  })

  test('the syntax switch re-reads the place on screen in AT&T', async () => {
    const eng = fakeEngine(libdemo as Captured[])
    const host = await mount(eng.call)
    await vi.waitFor(() => expect(row(host, '0x1370')?.textContent).toContain('edi, edi'))
    const syntax = [...host.querySelectorAll('select')].find((s) => s.parentElement?.textContent?.startsWith('Syntax'))!
    await act(async () => {
      syntax.value = 'att'
      syntax.dispatchEvent(new Event('change', { bubbles: true }))
    })
    await vi.waitFor(() => expect(row(host, '0x1370')?.textContent).toContain('%edi, %edi'))
    expect(selected(host)).toBe('0x1370')
    expect(eng.misses).toEqual([])
  })

  test('side search filters the function list', async () => {
    const host = await mount(fakeEngine(libdemo as Captured[]).call)
    await vi.waitFor(() => expect(host.querySelectorAll('[data-disasm-side="functions"] [data-name]').length).toBe(3))
    const input = host.querySelector<HTMLInputElement>('input[aria-label="Search functions"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'gre')
      input.dispatchEvent(new Event('input', { bubbles: true }))
    })
    expect([...host.querySelectorAll('[data-disasm-side="functions"] [data-name]')].map((e) => e.getAttribute('data-name'))).toEqual(['greet'])
  })

  test('universal Mach-O: the slice switch re-reads the other architecture', async () => {
    const eng = fakeEngine(demoFat as Captured[])
    const host = await mount(eng.call)
    await vi.waitFor(() => expect(row(host, '0x100000600')).not.toBeNull())
    const slice = [...host.querySelectorAll('select')].find((s) => s.parentElement?.textContent?.startsWith('Slice'))!
    expect([...slice.options].map((o) => o.value)).toEqual(['x86_64', 'arm64'])
    await act(async () => {
      slice.value = 'arm64'
      slice.dispatchEvent(new Event('change', { bubbles: true }))
    })
    await vi.waitFor(() => expect(row(host, '0x100000608')?.textContent).toContain('sub'))
    expect(eng.calls.at(-1)!.args.args).toMatchObject({ arch: 'arm64' })
    expect(host.querySelector('[data-disasm-status]')?.textContent).toContain('aarch64')
  })

  test('wasm: the function as WAT, and the Graph tab explains why there is none', async () => {
    const host = await mount(fakeEngine(wasm as Captured[]).call)
    await vi.waitFor(() => expect(host.querySelector('[data-disasm-wat]')?.textContent).toContain('(func $classify'))
    await tab(host, 'Graph')
    expect(host.textContent).toContain('wasm control flow is structured')
  })

  test('a probe that does not parse shows the fallback; a known binary that fails says why', async () => {
    const bad: CallTool = async () => ({ content: 'file_inspect /x/notes (format binary): the file could not be parsed: Unknown file magic', is_error: true, structured: null })
    const host = await mount(bad, { probe: true, fallback: h('p', { 'data-fallback': '' }, 'download') })
    await vi.waitFor(() => expect(host.querySelector('[data-fallback]')).not.toBeNull())
    await unmount()
    const host2 = await mount(bad, { fallback: h('p', { 'data-fallback': '' }, 'download') })
    await vi.waitFor(() => expect(host2.querySelector('[role=alert]')?.textContent).toBe('Unknown file magic'))
    expect(host2.querySelector('[data-fallback]')).not.toBeNull()
  })
})
