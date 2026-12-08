import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { dispatch } from '@/store/sessions'

vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => [], useProjects: () => ({ data: [] }) }))

const { keys, useLiveTasks } = await import('./queries')

let unmount = async () => {}
const qc = new QueryClient()
function Live() {
  useLiveTasks()
  return null
}
beforeEach(async () => {
  vi.useFakeTimers()
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc }, createElement(Live))))
  unmount = () => act(async () => root.unmount())
})
afterEach(async () => {
  await unmount()
  qc.clear()
  vi.useRealTimers()
  document.body.replaceChildren()
})

const stale = (key: readonly unknown[]) => qc.getQueryState(key)?.isInvalidated === true

test('items.changed refetches the items, in every project, shortly after the event', async () => {
  qc.setQueryData(keys.itemsList(null), [])
  qc.setQueryData(keys.itemsList('sre'), [])
  qc.setQueryData(keys.tasksList({ owner: null, state: null, engine: null, project: null }), [])
  expect(stale(keys.itemsList(null))).toBe(false)
  dispatch([{ key: 'items.changed@1', event: { type: 'ItemChanged', id: 'i1', kind: 'updated', project: 'sre' } }] as never)
  await act(async () => void vi.advanceTimersByTime(1100))
  expect(stale(keys.itemsList(null))).toBe(true)
  expect(stale(keys.itemsList('sre'))).toBe(true)
})

test('a task change refetches the items too (their counts and edges move with the tasks)', async () => {
  qc.setQueryData(keys.itemsList(null), [])
  dispatch([{ key: 'tasks.changed@1', event: { type: 'TaskChanged', id: 't', kind: 'updated', project: null } }] as never)
  await act(async () => void vi.advanceTimersByTime(1100))
  expect(stale(keys.itemsList(null))).toBe(true)
})
