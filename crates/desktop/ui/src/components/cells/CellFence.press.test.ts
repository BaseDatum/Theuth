// Item (c), mounted: the original position presses the newest version (its ref, the engine's digest), and the later
// reply's stub scrolls to the original position.
import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { Streamdown } from 'streamdown'
import { expect, test, vi } from 'vitest'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { FenceContext } from '@/components/chat/surface/JsonRenderFence'
import { useConnection } from '@/store/connection'
import { active } from '@/store/engine-scope'
import type { Entry } from '@/store/sessions'
import { cellDomId, StaticText } from './Cell'
import { CELL_LANGUAGES, CellFence, CellOrdinals, cellOrdinals } from './CellFence'
import { cells, refKey, scopeKey } from './store'
import { REPLY, SESSION, chatRef, fakeApi, run, state } from './test-fixtures'

vi.mock('@tanstack/react-router', () => ({ Link: ({ children }: { children: unknown }) => children, useNavigate: () => () => {} }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))

const PREVIEW_V2 = '#| name: preview-ir-prod1\n#| label: Preview v2\n#| cwd: /tmp\npulumi preview -s ir-prod1 --diff'
const LATER = `Updated preview.\n\n\`\`\`bash\n${PREVIEW_V2}\n\`\`\`\n`
const reply = (id: string, seq: number, text: string) => ({ id, kind: 'assistant', text, open: false, context: { target: { kind: 'message', seq } } }) as unknown as Entry
const plugins = { renderers: [{ language: CELL_LANGUAGES, component: CellFence }] }
const message = (id: string, entry: string, text: string) =>
  h(
    FenceContext,
    { value: { running: false, hasLaterAssistant: false, session: SESSION, entry: id } },
    h(CellOrdinals, { value: cellOrdinals(text, entry, false) }, h('div', { 'data-message': id }, h(Streamdown, { mode: 'static', plugins }, text))),
  )

test('item (c): the original position runs the newest version; the later reply’s stub scrolls there', async () => {
  const replaced = chatRef(2)
  const newest = chatRef(1, '99')
  const pressed = Promise.withResolvers<unknown[]>()
  const { api } = fakeApi({ cell_run: (...a) => pressed.resolve(a) })
  useConnection.setState({ api } as never)
  active().sessions.setState((st) => ({ sessions: { ...st.sessions, [SESSION]: { ...st.sessions[SESSION], entries: [reply('a1', 42, REPLY), reply('a2', 99, LATER)] } as never } }))
  cells.setState({
    scopes: {
      [scopeKey({ type: 'session', id: SESSION })]: {
        states: { [refKey(replaced)]: state(replaced, { superseded_by: newest }), [refKey(newest)]: state(newest, { digest: 'd99' }) } as never,
        kernels: [],
        error: null,
        notices: {},
      },
    },
  })
  const scrolled: Element[] = []
  Element.prototype.scrollIntoView = function (this: Element) {
    scrolled.push(this)
  }
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, h('div', null, message('a1', '42', REPLY), message('a2', '99', LATER)))))

  // The later reply: one stub line, no cell of its own.
  const later = host.querySelector('[data-message="a2"]') as HTMLElement
  expect(later.querySelector('[data-cell]')).toBeNull()
  const stub = later.querySelector('[data-cell-restated]') as HTMLButtonElement
  expect(stub.textContent).toBe('↑ updated cell preview-ir-prod1 above')

  // The original position carries the newest ref's DOM id and presses it with the engine's digest.
  const original = host.querySelector(`#${cellDomId(newest)}`) as HTMLElement
  expect(host.querySelector('[data-message="a1"]')?.contains(original)).toBe(true)
  const button = [...original.querySelectorAll('button')].find((b) => b.textContent === 'Preview v2') as HTMLButtonElement
  await act(async () => button.click())
  expect((await pressed.promise).slice(0, 2)).toEqual([newest, 'd99'])

  await act(async () => stub.click())
  expect(scrolled).toEqual([original])

  await act(async () => root.unmount())
  host.remove()
  cells.setState({ scopes: {} })
})

test('failed after predecessor -> press danger cell -> repeated confirm sends cell_run once with confirmed=true and executes', async () => {
  const preview = chatRef(2)
  const apply = chatRef(3)
  const failedPreview = run({ cell: preview, id: 'r_prev_fail', state: 'failed', exit: { type: 'code', value: 1 } })
  const applyQueued = run({ cell: apply, id: 'r_apply_1', state: 'queued', exit: null, secs: null, started_ms: null, ended_ms: null })
  const applyDone = run({ cell: apply, id: 'r_apply_1', state: 'done', exit: { type: 'code', value: 0 } })

  const runGate = Promise.withResolvers<typeof applyQueued>()
  let applyLatest: typeof applyQueued | null = null
  const runCalls: unknown[][] = []
  const { api } = fakeApi({
    cell_run: (...a) => {
      runCalls.push(a)
      return runGate.promise
    },
    cell_state: () => ({
      cells: [
        state(preview, { latest: failedPreview }),
        state(apply, { disarmed: 'after: preview-ir-prod1 did not succeed — run it again', latest: applyLatest }),
      ],
      kernels: [],
    }),
  })
  useConnection.setState({ api } as never)
  active().sessions.setState((st) => ({ sessions: { ...st.sessions, [SESSION]: { ...st.sessions[SESSION], entries: [reply('a1', 42, REPLY)] } as never } }))
  cells.setState({
    scopes: {
      [scopeKey({ type: 'session', id: SESSION })]: {
        states: {
          [refKey(preview)]: state(preview, { latest: failedPreview }),
          [refKey(apply)]: state(apply, { disarmed: 'after: preview-ir-prod1 did not succeed — run it again' }),
        } as never,
        kernels: [],
        error: null,
        notices: {},
      },
    },
  })

  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, message('a1', '42', REPLY))))

  const applyEl = host.querySelector(`#${cellDomId(apply)}`) as HTMLElement
  const primary = () => [...applyEl.querySelectorAll('button')].find((b) => b.textContent === 'Apply to ir-prod1') as HTMLButtonElement | undefined
  const confirm = () => [...applyEl.querySelectorAll('button')].find((b) => b.textContent === 'Run anyway') as HTMLButtonElement | undefined

  // 1. Pressing the disarmed danger cell opens the inline confirm once.
  await act(async () => primary()?.click())
  expect(applyEl.textContent).toContain('preview `preview-ir-prod1` did not succeed — Run anyway?')
  expect(confirm()).toBeDefined()

  // 2. Confirming (and rapidly pressing again while cell_run is in flight) must only send ONE confirmed cell_run.
  const firstConfirm = confirm()!
  await act(async () => {
    firstConfirm.click()
    firstConfirm.click()
    primary()?.click()
  })
  await vi.waitFor(() => expect(runCalls).toHaveLength(1))
  expect(runCalls[0]?.[0]).toEqual(apply)
  expect(runCalls[0]?.[6]).toBe(true)
  // Primary button stays disabled while the press is in flight, so no second confirm banner opens.
  expect(confirm()).toBeUndefined()
  expect(primary()?.getAttribute('aria-disabled')).toBe('true')

  // 3. Resolve cell_run -> cell_state transitions through execution to done.
  applyLatest = applyDone
  await act(async () => {
    runGate.resolve(applyQueued)
    await Promise.resolve()
  })
  await vi.waitFor(() => expect(applyEl.textContent).toContain('exit 0'))
  expect(runCalls).toHaveLength(1)

  await act(async () => root.unmount())
  host.remove()
  cells.setState({ scopes: {} })
})

test('StaticText Show all pages full out.ansi through cell_output and expands to max-h-[80vh]', async () => {
  const lines200 = Array.from({ length: 200 }, (_, i) => `row-${i + 250}`).join('\n')
  const r = run({ id: 'r_page_all', output_bytes: 350_000 })
  const outputCalls: unknown[][] = []
  const { api } = fakeApi({
    cell_output: (id, offset, limit, ansi) => {
      outputCalls.push([id, offset, limit, ansi])
      if (offset === 0) return { text: 'row-0\nrow-1\n', offset: 0, total: 24, next: 12 }
      return { text: 'row-448\nrow-449', offset: 12, total: 24, next: null }
    },
  })
  useConnection.setState({ api } as never)
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () =>
    root.render(
      h(
        QueryClientProvider,
        { client: new QueryClient() },
        h(StaticText, { run: r, text: lines200, at: 'page-test', totalLines: 450, truncated: true }),
      ),
    ),
  )

  expect(host.textContent).toContain('Showing last 200 of 450 lines')
  const btn = [...host.querySelectorAll('button')].find((b) => b.textContent === 'Show all') as HTMLButtonElement
  expect(btn).toBeDefined()
  await act(async () => btn.click())

  await vi.waitFor(() => expect(host.textContent).toContain('row-0'))
  expect(host.textContent).toContain('row-449')
  expect(host.textContent).toContain('Show less')
  expect(host.innerHTML).toContain('max-h-[80vh]')
  expect(outputCalls).toEqual([
    ['r_page_all', 0, 256 * 1024, true],
    ['r_page_all', 12, 256 * 1024, true],
  ])

  await act(async () => root.unmount())
  host.remove()
})
