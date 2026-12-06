import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { active } from '@/store/engine-scope'
import { FLUSH_MS, TRACE_KEY, TRACE_MAX, installTrace, resetTrace, setTrace, leafLabel, trace, traceMenu, traceOn, traceText } from './trace'

const log = vi.fn(async (..._a: unknown[]) => null)
const buffer = () => (window as unknown as { __theuthTrace: Array<Record<string, unknown>> }).__theuthTrace
const kinds = () => buffer().map((r) => r.k)

beforeEach(() => {
  vi.useFakeTimers()
  localStorage.clear()
  log.mockClear()
  active().connection.setState({ api: { client_log: log } as never })
  document.body.innerHTML = ''
})
afterEach(() => {
  resetTrace()
  vi.useRealTimers()
})

const fire = (type: string, el: Element, init: Record<string, unknown> = {}) => el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, ...init }))
const tab = () => {
  document.body.innerHTML = '<div data-trellis-part="tab" data-view="tile:view::%2Fterminal%2Fme%2Ft1" role="tab"><span>a private title</span><button data-trellis-part="tab-close" aria-label="Close"><svg></svg></button></div>'
  return document.querySelector('[data-trellis-part="tab-close"]') as HTMLElement
}

test('off by default: nothing is recorded or attached, however the page is used', () => {
  installTrace()
  const close = tab()
  fire('pointerdown', close)
  fire('click', close)
  trace('panes.close', { tile: 'x' })
  expect(traceOn()).toBe(false)
  expect(buffer()).toEqual([])
  vi.advanceTimersByTime(FLUSH_MS * 2)
  expect(log).not.toHaveBeenCalled()
})

test('on: a press on a tab × is recorded in order, naming the part, the target and what became of the event', () => {
  localStorage.setItem(TRACE_KEY, '1')
  installTrace()
  expect(traceOn()).toBe(true)
  const close = tab()
  close.addEventListener('pointerdown', (e) => e.preventDefault())
  fire('pointerdown', close.firstElementChild as Element)
  fire('pointerup', close.firstElementChild as Element)
  fire('click', close.firstElementChild as Element)
  vi.advanceTimersByTime(1)
  expect(kinds()).toEqual(['trace.on', 'ptr.down', 'ptr.up', 'ptr.click'])
  const [, down, up, click] = buffer()
  expect(down).toMatchObject({ tag: 'svg', part: 'tab-close', role: 'tab', view: 'tile:view:/terminal/me/t1', trusted: false, dp: true })
  expect(up).toMatchObject({ same: true, down: true, dp: false })
  expect(click).toMatchObject({ same: true, down: true })
})

test('a view tile’s route never reaches a record: pointer, key and focus records carry the tile kind only', () => {
  setTrace(true, false)
  const route = 'tile:view::%2Fsearch%3Fq%3Dmy%20secret%20plan'
  document.body.innerHTML = `<div data-trellis-part="tab" data-view="${route}" role="tab"><button id="b" data-trellis-part="tab-close">x</button></div>`
  const b = document.getElementById('b') as HTMLElement
  fire('pointerdown', b)
  fire('click', b)
  b.focus()
  b.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  const all = JSON.stringify(buffer())
  expect(all).not.toMatch(/secret|search|%3F|q=/)
  expect(buffer().find((r) => r.k === 'ptr.down')).toMatchObject({ view: 'tile:view' })
  expect(leafLabel(route)).toBe('tile:view')
})

test('a target replaced between the press and the release is visible: same=false, down=false', () => {
  setTrace(true, false)
  const close = tab()
  fire('pointerdown', close)
  const old = close
  const fresh = tab()
  expect(old.isConnected).toBe(false)
  fire('pointerup', fresh)
  fire('click', fresh)
  const click = buffer().find((r) => r.k === 'ptr.click')
  expect(click).toMatchObject({ same: false, down: false, part: 'tab-close' })
})

test('the ring keeps the last 500 records', () => {
  setTrace(true, false)
  for (let i = 0; i < TRACE_MAX + 100; i++) trace('n', { i })
  expect(buffer()).toHaveLength(TRACE_MAX)
  expect(buffer()[0]).toMatchObject({ i: 100 })
  expect(buffer().at(-1)).toMatchObject({ i: TRACE_MAX + 99 })
  expect(traceText().split('\n')).toHaveLength(TRACE_MAX + 1)
})

test('no content: titles, button text, typed characters and free text never reach a record', () => {
  setTrace(true, false)
  document.body.innerHTML = '<div role="menuitem" data-trace="open-in-cli">my secret chat title</div><input value="hunter2" aria-label="token sk-live-1234">'
  const item = document.querySelector('[role=menuitem]') as HTMLElement
  const input = document.querySelector('input') as HTMLElement
  fire('pointerdown', item)
  input.focus()
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'h', bubbles: true }))
  input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  trace('x', { text: 'my secret chat title with <b>markup</b>', ok: true })
  expect(buffer().find((r) => r.k === 'x')).toMatchObject({ text: '?', ok: true })
  traceMenu('session', false)
  const all = JSON.stringify(buffer()) + traceText()
  expect(all).not.toMatch(/secret|hunter2|sk-live|markup/)
  expect(buffer().filter((r) => r.k === 'key').map((r) => r.key)).toEqual(['char', 'Enter'])
  expect(buffer().find((r) => r.k === 'ptr.down')).toMatchObject({ item: 'open-in-cli', role: 'menuitem' })
  expect(buffer().find((r) => r.k === 'menu.openchange')).toMatchObject({ menu: 'session', open: false, cause: 'key:Enter' })
})

test('focus moves and window blur/focus are recorded with the active element', () => {
  setTrace(true, false)
  document.body.innerHTML = '<button id="a">A</button><textarea></textarea>'
  const area = document.querySelector('textarea') as HTMLElement
  area.focus()
  window.dispatchEvent(new Event('blur'))
  window.dispatchEvent(new Event('focus'))
  expect(kinds().filter((k) => k !== 'focus.out')).toEqual(['trace.on', 'focus.in', 'win.blur', 'win.focus'])
  expect(buffer().find((r) => r.k === 'focus.in')).toMatchObject({ tag: 'textarea', active: 'textarea' })
})

test('the records go to the engine log in batches, one line a few seconds apart, never text; off stops it', () => {
  setTrace(true, false)
  const close = tab()
  fire('pointerdown', close)
  expect(log).not.toHaveBeenCalled()
  vi.advanceTimersByTime(FLUSH_MS)
  expect(log).toHaveBeenCalledTimes(1)
  const [level, source, text] = log.mock.calls[0] as [string, string, string]
  expect([level, source]).toEqual(['warn', 'ui-trace'])
  expect(text).toMatch(/\| \+\d+ trace\.on .*\| \+\d+ ptr\.down tag=button part=tab-close/)
  expect(text).not.toMatch(/private title/)

  for (let i = 0; i < 200; i++) trace('bulk', { i, id: 'tile:view:abc' })
  vi.advanceTimersByTime(FLUSH_MS)
  vi.advanceTimersByTime(FLUSH_MS)
  const lines = log.mock.calls.map((c) => c[2] as string)
  expect(lines.length).toBeGreaterThan(2)
  for (const l of lines) expect(l.length).toBeLessThanOrEqual(2000)
  expect(lines.join('\n').match(/bulk i=/g)?.length).toBeLessThanOrEqual(200)

  const before = log.mock.calls.length
  setTrace(false, false)
  trace('after', {})
  vi.advanceTimersByTime(FLUSH_MS * 10)
  expect(log.mock.calls.length).toBe(before)
})

test('the switch persists in localStorage and a storage event from another window follows it', () => {
  installTrace()
  setTrace(true)
  expect(localStorage.getItem(TRACE_KEY)).toBe('1')
  setTrace(false)
  expect(localStorage.getItem(TRACE_KEY)).toBeNull()
  expect(traceOn()).toBe(false)
  localStorage.setItem(TRACE_KEY, '1')
  window.dispatchEvent(new StorageEvent('storage', { key: TRACE_KEY, newValue: '1' }))
  expect(traceOn()).toBe(true)
  localStorage.removeItem(TRACE_KEY)
  window.dispatchEvent(new StorageEvent('storage', { key: TRACE_KEY, newValue: null }))
  expect(traceOn()).toBe(false)
})
