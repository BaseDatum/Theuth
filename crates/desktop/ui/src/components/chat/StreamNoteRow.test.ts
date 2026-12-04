import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { StreamInspectContext, StreamNoteRow } from './StreamNoteRow'

let host: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  host = null
  root = null
})

function render(node: ReturnType<typeof createElement>) {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => root!.render(node))
  return host
}

test('sibling_note renders mineral stream chip, semicolon clauses with code tokens, and triggers Inspect callback', () => {
  const onInspect = vi.fn()
  const el = render(
    createElement(StreamNoteRow, {
      entry: {
        id: 'e1',
        kind: 'sibling_note',
        stream: 's1',
        text: 'checked out T-412; touched deploy/certs.yaml',
      },
      onInspect,
    }),
  )

  expect(el.querySelector('[role="note"]')?.getAttribute('data-stream')).toBe('s1')
  expect(el.textContent).toContain('s1')
  expect(el.textContent).toContain('checked out')
  expect(el.textContent).toContain('T-412')
  expect(el.textContent).toContain('deploy/certs.yaml')
  expect(el.textContent).toContain('sibling note')

  const codes = [...el.querySelectorAll('code')].map((c) => c.textContent)
  expect(codes).toContain('T-412')
  expect(codes).toContain('deploy/certs.yaml')

  const btn = el.querySelector('button')!
  expect(btn).not.toBeNull()
  act(() => btn.click())
  expect(onInspect).toHaveBeenCalledWith('s1')
})

test('stream_done renders summary, turns/cost meta, left accent bar, and wires Inspect via context', () => {
  const onInspect = vi.fn()
  const el = render(
    createElement(
      StreamInspectContext.Provider,
      { value: onInspect },
      createElement(StreamNoteRow, {
        entry: {
          id: 'e2',
          kind: 'stream_done',
          stream: 's2',
          text: 'T-398 rotate grafana token → review, 9 turns, $0.06',
          summary: 'T-398 rotate grafana token → review',
          turns: 9,
          cost: '$0.06',
        },
      }),
    ),
  )

  const row = el.querySelector<HTMLElement>('[role="status"]')!
  expect(row.getAttribute('data-stream-note')).toBe('done')
  expect(row.style.borderLeftColor).toBe('var(--chart-2)')
  expect(el.textContent).toContain('s2 done')
  expect(el.textContent).toContain('T-398')
  expect(el.textContent).toContain('9 turns · $0.06')

  const inspectBtn = [...el.querySelectorAll('button')].find((b) => b.textContent === 'Inspect')!
  expect(inspectBtn).toBeDefined()
  act(() => inspectBtn.click())
  expect(onInspect).toHaveBeenCalledWith('s2')
})
