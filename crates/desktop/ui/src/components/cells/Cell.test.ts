import { createElement as h } from 'react'
import { expect, test, vi } from 'vitest'
import { disclosureKey, useToolRuns } from '@/lib/tool-runs'
import type { Cell as CellSpec } from '@/rpc/bindings/auxiliary.surface.output'
import type { CellState } from "@/rpc/bindings/method.cells.output"
import type { Interpreter } from "@/rpc/bindings/method.cells.output"
import { announce, Cell, CellExtras, ensureLiveRegion, StaticText, trimBlankTail } from './Cell'
import { gutterMark, keyRun } from './CellEditor'
import { cellOf, shortLabel } from './grammar'
import { hoverAfter } from './line-run'
import { refKey } from './store'
import { chatRef, render, run, spec, state } from './test-fixtures'
import type { CellViewState } from './types'
import { chatEditable, gateQuestion, interpreterText, viewOf } from './view'

const noop = () => undefined
const callbacks = { onRun: noop, onStop: noop, onInput: noop, onAsk: noop, onEdit: noop, onAttach: () => noop }
const ref = chatRef(2)

function cell(i: number, s: CellState | null, o: { edited?: boolean; extras?: CellExtras; guest?: boolean } = {}): { view: CellViewState; html: string } {
  const c = spec(i)
  const view = viewOf(s, c, !!o.edited, o.guest)
  const html = render(
    h(CellExtras, { value: o.extras ?? {} }, h(Cell, { cellRef: ref, cell: c, code: c.code, runnable: true, view, state: s, latest: s?.latest ?? null, host: null, callbacks, editor: h('pre', null, c.code) })),
  )
  return { view, html }
}
/** The enabled / disabled button whose text (and accessible name) is `text`. */
const button = (html: string, text: string) => html.match(new RegExp(`<button[^>]*>(?:<svg[\\s\\S]*?</svg>)?${text}</button>`))?.[0]

test('every §11.2 state renders its look and button', () => {
  const cases: [CellViewState, { view: CellViewState; html: string }, (html: string) => void][] = [
    ['ready', cell(1, state(ref)), (x) => expect(button(x, 'Preview')).not.toContain('aria-disabled="true"')],
    [
      'queued',
      cell(1, state(ref, { latest: run({ state: 'queued', exit: null, secs: null, ended_ms: null, started_ms: null }) }), { extras: { queuePos: 2 } }),
      (x) => {
        expect(x).toContain('queued · 2nd')
        expect(button(x, 'Stop')).toBeDefined()
      },
    ],
    [
      'running',
      cell(1, state(ref, { latest: run({ state: 'running', exit: null, secs: null, ended_ms: null }) })),
      (x) => {
        expect(x).toMatch(/running \d/)
        expect(button(x, 'Stop')).toBeDefined()
        expect(button(x, 'Kill')).toContain('disabled')
        expect(button(x, 'Kill')).toContain('title="Kill — closes the kernel; the next run starts fresh"')
        // 171F B12: the live shell box sizes to its rows, no fixed 32rem (its 60vh cap is the lazy Terminal's own class).
        expect(x).not.toContain('h-[32rem]')
      },
    ],
    ['done', cell(1, state(ref, { latest: run() })), (x) => expect(x).toMatch(/exit 0 · 41 s · expect ✓.*~3 update/)],
    [
      'failed',
      cell(1, state(ref, { latest: run({ state: 'failed', exit: { type: 'code', value: 1 }, expect: [{ item: { kind: 'text', value: '3 to update' }, met: false }] }) })),
      (x) => {
        expect(x).toContain('✗ exit 1')
        expect(x).toContain('expect ✗ 1/1 missed')
        expect(button(x, 'Preview')).toBeDefined()
      },
    ],
    ['stopped', cell(1, state(ref, { latest: run({ state: 'stopped', exit: { type: 'signal', value: 'SIGINT' } }) })), (x) => expect(x).toContain('stopped by you')],
    [
      'stopped',
      cell(1, state(ref, { latest: run({ state: 'timeout', exit: { type: 'code', value: 130 }, secs: 5.3 }) })),
      (x) => {
        expect(x).toContain('timed out after 5.3 s')
        expect(x).toContain('✗ timed out')
        expect(x).not.toContain('stopped by you')
        expect(x).not.toContain('exit 130')
      },
    ],
    [
      'stopped',
      cell(1, state(ref, { latest: run({ state: 'killed', exit: { type: 'signal', value: 'SIGKILL' } }) })),
      (x) => {
        expect(x).toContain('killed — the kernel was closed; the next run starts fresh')
        expect(x).not.toContain('stopped by you')
      },
    ],
    [
      'lost',
      cell(1, state(ref, { latest: run({ state: 'lost', exit: null }) })),
      (x) => {
        expect(x).toContain('lost — engine restarted')
        expect(button(x, 'Run again')).toBeDefined()
      },
    ],
    [
      'superseded',
      cell(1, state(ref, { superseded_by: chatRef(1, '43') })),
      (x) => {
        expect(x).toContain('Replaced by a newer version ↓')
        expect(button(x, 'Preview')).toBeUndefined()
      },
    ],
    ['stale', cell(1, state(ref, { stale: true, latest: run() }), { extras: { open: true } }), (x) => expect(x).toContain('ran an earlier version')],
    ['edited', cell(1, state(ref), { edited: true }), (x) => expect(x).toContain('theuth will see the code that actually ran.')],
    [
      'invalid',
      cell(1, state(ref, { problems: [{ code: 'after_unknown', severity: 'error', message: '`after: preview` names no cell', key: 'after' }] })),
      (x) => {
        expect(x).toContain('names no cell')
        expect(button(x, 'Preview')).toBeUndefined()
      },
    ],
    [
      'armed',
      cell(2, state(ref, { armed: { by: 'r_x', at_ms: Date.UTC(2026, 10, 3, 14, 31), summary: '~3 update · 0 replace · 0 delete' } })),
      (x) => {
        expect(x).toMatch(/armed by preview-ir-prod1 ✓ \d\d:\d\d · ~3 update/)
        expect(button(x, 'Apply to ir-prod1')).not.toContain('aria-disabled="true"')
      },
    ],
    [
      'disarmed',
      cell(2, state(ref, { disarmed: 'the preview-ir-prod1 run is more than 1 h old — run it again' }), { extras: { afterLabel: 'Preview' } }),
      (x) => {
        // #1: `after` is advisory — the cell keeps its own enabled button (a press asks once inline); the reason is its
        // description and the `after:` chip's tooltip, never a dead cell or a danger strip.
        const b = button(x, 'Apply to ir-prod1')
        expect(b).toBeDefined()
        expect(b).not.toContain('aria-disabled="true"')
        expect(b).toContain('aria-description="the preview-ir-prod1 run is more than 1 h old — run it again"')
        expect(b).toContain('data-variant="destructive"')
        expect(button(x, 'Run anyway')).toBeUndefined()
        expect(x).not.toMatch(/bg-danger-bg text-danger">the preview-ir-prod1 run/)
        expect(x).toContain('title="the preview-ir-prod1 run is more than 1 h old — run it again"')
      },
    ],
    [
      'guest',
      cell(1, state(ref, { latest: run() }), { guest: true, extras: { open: true } }),
      (x) => {
        expect(x).toContain('Only the owner can run cells')
        expect(button(x, 'Preview')).toBeUndefined()
      },
    ],
  ]
  expect(new Set(cases.map(([v]) => v)).size).toBe(14)
  for (const [want, { view, html }, check] of cases) {
    expect(view, want).toBe(want)
    check(html)
  }
})

test('CELLHIST: no cell renders a live region of its own, whatever its state or open history', () => {
  // A modal Radix menu (`hideOthers`) keeps every `[aria-live]` node visible: one inside a note cell made it stamp
  // `aria-hidden` onto the editor's blocks, ProseMirror redrew the cells and an open history ▾ re-opened forever.
  useToolRuns.getState().setDisclosed(disclosureKey(refKey(ref), 'history'), true)
  for (const s of [
    state(ref),
    state(ref, { latest: run({ state: 'running', exit: null, secs: null, ended_ms: null }) }),
    state(ref, { latest: run() }),
    state(ref, { latest: run({ state: 'failed', exit: { type: 'code', value: 1 } }) }),
  ]) {
    const { view, html } = cell(1, s)
    expect(html, view).not.toContain('aria-live')
  }
  useToolRuns.getState().setDisclosed(disclosureKey(refKey(ref), 'history'), false)
})

test('CELLHIST: announcements go through one empty-at-first live region on <body>, filled a frame later, cleared after 5 s', () => {
  // Node environment: the slice of `document` the region uses.
  type El = { className: string; textContent: string; isConnected: boolean; parentNode: unknown; attrs: Record<string, string>; setAttribute(k: string, v: string): void }
  const body = { children: [] as El[], append: (el: El) => void (body.children.push(el), (el.parentNode = body), (el.isConnected = true)) }
  const createElement = (): El => ({ className: '', textContent: '', isConnected: false, parentNode: null, attrs: {}, setAttribute(k, v) { this.attrs[k] = v } })
  vi.useFakeTimers()
  vi.stubGlobal('document', { body, createElement })
  vi.stubGlobal('requestAnimationFrame', (f: () => void) => setTimeout(f, 16))
  try {
    const region = ensureLiveRegion() as unknown as El
    expect(ensureLiveRegion()).toBe(region)
    expect(body.children).toEqual([region])
    expect(region.parentNode).toBe(body)
    expect(region.attrs['aria-live']).toBe('polite')
    expect(region.textContent).toBe('')

    announce('Preview finished, exit 0')
    expect(region.textContent).toBe('')
    vi.advanceTimersByTime(16)
    expect(region.textContent).toBe('Preview finished, exit 0')
    // The same message again: emptied, then written on the next frame, so it is spoken again.
    announce('Preview finished, exit 0')
    expect(region.textContent).toBe('')
    vi.advanceTimersByTime(16)
    expect(region.textContent).toBe('Preview finished, exit 0')
    vi.advanceTimersByTime(4999)
    expect(region.textContent).toBe('Preview finished, exit 0')
    vi.advanceTimersByTime(1)
    expect(region.textContent).toBe('')
    expect(body.children).toHaveLength(1)
  } finally {
    vi.unstubAllGlobals()
    vi.useRealTimers()
  }
})

test('171F4 T2-4: a superseded danger cell shows no "armed by" line; the live cell replacing it keeps its own', () => {
  const armed = { by: 'r_new', at_ms: Date.UTC(2026, 10, 4, 14, 37), summary: '~3 update · 0 replace · 0 delete' }
  const old = cell(2, state(ref, { armed, superseded_by: chatRef(2, '43') }))
  expect(old.view).toBe('superseded')
  expect(old.html).toContain('Replaced by a newer version ↓')
  expect(old.html).not.toContain('armed by')
  const live = cell(2, state(chatRef(2, '43'), { armed }))
  expect(live.view).toBe('armed')
  expect(live.html).toMatch(/armed by preview-ir-prod1 ✓ \d\d:\d\d · ~3 update/)
})

test('danger is never colour-only and the Run button is named by the label (§11.9)', () => {
  const { html } = cell(2, state(ref, { armed: { by: 'r_x', at_ms: 0, summary: 's' } }))
  expect(html).toContain('>danger<')
  expect(button(html, 'Apply to ir-prod1')).toBeDefined()
})

test('danger and disarmed cells refuse keyboard runs and explain; other cells run (§7.1, CELLAFTER)', () => {
  const calls: string[] = []
  const cellOf = (danger: boolean, runnable = true, disarmed: string | null = null) => ({ runnable, danger, disarmed, onRun: () => calls.push('run'), onRefused: () => calls.push('refused') })
  keyRun(cellOf(true), { type: 'cell' })
  keyRun(cellOf(true), { type: 'line', line: 1 })
  keyRun(cellOf(false), { type: 'line', line: 1 })
  keyRun(cellOf(false, false), { type: 'cell' })
  keyRun(cellOf(false, true, 'after: prepare — run it first'), { type: 'cell' })
  expect(calls).toEqual(['refused', 'refused', 'run', 'refused'])
})

test('CELLAFTER: a danger chat cell shows the ► on its hovered line, danger-toned; a run mark still wins', () => {
  const danger = gutterMark(null, 2, 2, true)
  expect(danger).toMatchObject({ text: '►', tone: 'text-danger' })
  expect(gutterMark(null, 2, 2, false)).toMatchObject({ text: '►', tone: '' })
  expect(gutterMark(null, 2, 3, true)).toBeNull()
  expect(gutterMark(null, 2, false, true)).toBeNull()
  expect(gutterMark({ line: 2, phase: 'running', run: null, queued_ms: null }, 2, 2, true)).toMatchObject({ text: '◌' })
})

test('CELLAFTER F2: past an unarmed gate a member’s edit still names whose text runs — "Run Alice’s edit"', () => {
  const { html } = cell(2, state(ref, { disarmed: 'after: preview-ir-prod1 — run it first' }), { extras: { runText: "Run Alice's edit" } })
  expect(button(html, 'Run Alice&#x27;s edit')).not.toContain('aria-disabled="true"')
  expect(button(html, 'Run anyway')).toBeUndefined()
  const armed = cell(2, state(ref, { armed: { by: 'r_x', at_ms: 0, summary: 's' } }), { extras: { runText: "Run Alice's edit" } })
  expect(button(armed.html, 'Run Alice&#x27;s edit')).toBeDefined()
})

test('#1: the inline question a press of an unarmed cell asks names the preview and why', () => {
  expect(gateQuestion('preview-ir-prod1', 'after: preview-ir-prod1 — run it first')).toBe('preview `preview-ir-prod1` hasn’t run — Run anyway?')
  expect(gateQuestion('x', 'after: x is not armed')).toBe('preview `x` hasn’t run — Run anyway?')
  expect(gateQuestion('x', 'after: x did not succeed — run it again')).toBe('preview `x` did not succeed — Run anyway?')
  expect(gateQuestion('x', 'the x run is more than 1 h old — run it again')).toBe('the x run is more than 1 h old — Run anyway?')
})

test('#1: a long label shows cut to 40 characters with …, the whole label as the button’s tooltip', () => {
  const label = 'Add 10.203 return route to west PostInspect in cent-net'
  const c = cellOf('zsh', `#| cwd: /tmp\n#| label: ${label}\nip route add x`)
  if (!c) throw new Error('cell')
  const html = render(h(Cell, { cellRef: ref, cell: c, code: c.code, runnable: true, view: 'ready', state: state(ref), latest: null, host: null, callbacks, editor: null }))
  const short = shortLabel(label)
  expect([...short]).toHaveLength(40)
  expect(short.endsWith('…')).toBe(true)
  const b = button(html, short)
  expect(b).toBeDefined()
  expect(b).toContain(`title="${label}"`)
})

test('L11 fields render when present and nothing when absent', () => {
  const plain = cell(1, state(ref, { latest: run() }), { extras: { open: true } }).html
  expect(plain).not.toMatch(/masked for theuth|theuth got exit and expect only|type="password"/)

  const masked = cell(1, state(ref, { latest: { ...run(), masked: 2, private: true } }), { extras: { open: true } }).html
  expect(masked).toContain('2 masked for theuth')
  expect(masked).toContain('theuth got exit and expect only')

  const asking = (password: boolean) =>
    cell(1, state(ref, { latest: { ...run({ state: 'running', exit: null, secs: null, ended_ms: null }), kernel: { ...run().kernel, spec: { type: 'python', path: '/usr/bin/python3' } }, input: { prompt: 'Token: ', password } } })).html
  expect(asking(true)).toMatch(/Token: [\s\S]*type="password"/)
  expect(asking(false)).toContain('type="text"')
})

test('171F B3: a stored screen loses its trailing blank rows, keeping the colour reset; inner blank lines stay', () => {
  expect(trimBlankTail('a\nb\n\n\n\n')).toBe('a\nb')
  expect(trimBlankTail('\x1b[32mok\x1b[0m\n\x1b[0m\n   \n\r\n')).toBe('\x1b[32mok\x1b[0m\x1b[0m')
  expect(trimBlankTail('a\n\nb')).toBe('a\n\nb')
  expect(trimBlankTail('')).toBe('')
})

test('171F B27: an auto (or unset) python pick says so; an explicit pick and shell cells do not', () => {
  const py = (header: string) => cellOf('python', `#| label: Sum\n${header}print(1)`) as CellSpec
  const system: Interpreter = { kind: 'python', source: 'system', path: '/usr/bin/python3', version: '3.14.8', why: '', auto: true }
  expect(interpreterText(py(''), system)).toBe('auto → python 3.14.8 (system)')
  expect(interpreterText(py('#| python: auto\n'), system)).toBe('auto → python 3.14.8 (system)')
  expect(interpreterText(py('#| python: .venv\n'), { ...system, source: '.venv' })).toBe('python 3.14.8 (.venv)')
  expect(interpreterText(py(''), null)).toBe('python')
  expect(interpreterText(spec(1), { kind: 'bash', source: 'homebrew', path: '/opt/homebrew/bin/bash', version: '5.2', why: '', auto: true })).toBe('bash 5.2 (homebrew)')
})

test('171F B21: a runnable chat cell takes edits until a run, a newer version or an error holds it', () => {
  for (const v of ['ready', 'done', 'failed', 'stopped', 'stale', 'edited', 'armed', 'disarmed', 'lost'] as const) expect(chatEditable(v, true), v).toBe(true)
  for (const v of ['running', 'queued', 'superseded', 'invalid', 'guest'] as const) expect(chatEditable(v, true), v).toBe(false)
  // Not runnable: the reply is still being written, or a read-only view.
  expect(chatEditable('ready', false)).toBe(false)
})

test('171F B2: moving from the text onto the ► keeps the hovered line; only leaving the editor clears it', () => {
  let line = hoverAfter(null, { kind: 'move', line: 3 })
  expect(line).toBe(3)
  line = hoverAfter(line, { kind: 'leave', inEditor: true })
  expect(line).toBe(3)
  line = hoverAfter(line, { kind: 'move', line: 4 })
  expect(line).toBe(4)
  expect(hoverAfter(line, { kind: 'leave', inEditor: false })).toBeNull()
})

test('171F B13: what the reader toggled lives in the store, so a remounted cell shows it again', () => {
  const done = state(ref, { latest: run() })
  const k = refKey(ref)
  useToolRuns.setState({ disclosed: { [disclosureKey(k, 'raw')]: true, [disclosureKey(k, 'fold')]: false, [disclosureKey(k, 'output')]: false } })
  const html = cell(1, done).html
  expect(html).toContain('#| name: preview-ir-prod1')
  expect(html).toContain('aria-pressed="true"')
  expect(html).toContain('show output')
  expect(html).toContain('>fold</button>')
  useToolRuns.setState({ disclosed: {} })
  expect(cell(1, done).html).not.toContain('#| name: preview-ir-prod1')
})

test('StaticText shows "Showing last 200 of M lines — Show all" when RunGet.truncated=true and uses taller default/expanded caps', () => {
  const lines200 = Array.from({ length: 200 }, (_, i) => `row-${i + 200}`).join('\n')
  const r = run({ id: 'r_trunc_1', output_bytes: 320_000 })
  useToolRuns.setState({ disclosed: {} })
  const compact = render(h(StaticText, { run: r, text: lines200, at: 'k', totalLines: 450, truncated: true }))
  expect(compact).toContain('Showing last 200 of 450 lines')
  expect(compact).toContain('>Show all</button>')
  expect(compact).toContain('max-h-[40rem]')
  expect(compact).not.toContain('max-h-[28rem]')

  // Expanded state gets max-h-[80vh] and a "Show less" button.
  useToolRuns.setState({ disclosed: { [disclosureKey('k', r.id, 'all')]: true } })
  const expanded = render(h(StaticText, { run: r, text: lines200, at: 'k', totalLines: 450, truncated: true }))
  expect(expanded).toContain('max-h-[80vh]')
  expect(expanded).toContain('>Show less</button>')

  // Untruncated 250-line output (out.ansi <= 256 KiB) renders all lines without a truncation banner and offers height toggle.
  useToolRuns.setState({ disclosed: {} })
  const lines250 = Array.from({ length: 250 }, (_, i) => `ok-${i}`).join('\n')
  const full = render(h(StaticText, { run: run({ id: 'r_full_1' }), text: lines250, at: 'k', totalLines: 250, truncated: false }))
  expect(full).toContain('ok-0')
  expect(full).toContain('ok-249')
  expect(full).not.toContain('>Show all</button>')
  expect(full).toContain('>Expand height</button>')

  // Old-engine fallback (truncated/totalLines omitted): 200 lines with larger output_bytes still offers Show all.
  const old = render(h(StaticText, { run: run({ id: 'r_old_1', output_bytes: 99_999 }), text: lines200, at: 'k' }))
  expect(old).toContain('Showing last 200 lines')
  expect(old).toContain('>Show all</button>')
  useToolRuns.setState({ disclosed: {} })
})
