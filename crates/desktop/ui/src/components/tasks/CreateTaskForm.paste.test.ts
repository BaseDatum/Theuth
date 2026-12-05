// Pasting an image while the cursor is in the New Task brief attaches it: the paste listener lives on the form root
// (`pasteRoot`), so a paste from any field in the form reaches it. Plain-text paste is left to the textarea.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { CreateTaskForm } from './TaskModal'

const engine = vi.hoisted(() => ({ uploads: [] as [string, string][] }))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({}),
}))
vi.mock('@/lib/files', async (original) => ({
  ...(await original<object>()),
  putAttachment: async (_api: unknown, _file: Blob, ext: string) => {
    engine.uploads.push(['put', ext])
    return '/engine/attachments/abc123.png'
  },
  seedFile: () => undefined,
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true, useSupported: () => true }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useArchivedProjectNames: () => new Set<string>() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))
vi.mock('./queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: [] }),
  useMesh: () => ({ data: undefined }),
  useTasks: () => ({ data: [] }),
  useInvalidateTasks: () => () => undefined,
  useBoardProjects: () => [] as string[],
}))
notifyManager.setScheduler(queueMicrotask)

let unmount: (() => void) | null = null
afterEach(() => {
  unmount?.()
  unmount = null
  engine.uploads.length = 0
})

async function mount() {
  useConnection.setState({ api: {} as never })
  const el = document.createElement('div')
  document.body.append(el)
  const root = createRoot(el)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  await act(async () =>
    root.render(
      createElement(QueryClientProvider, {
        client: qc,
        children: createElement(CreateTaskForm, { variant: 'pane', project: 'p', onClose: () => undefined }),
      }),
    ),
  )
  unmount = () => {
    act(() => root.unmount())
    el.remove()
  }
  return el
}

function paste(target: Element, files: File[]): Event {
  const e = new window.Event('paste', { bubbles: true, cancelable: true })
  const items = files.map((f) => ({ kind: 'file' as const, type: f.type, getAsFile: () => f }))
  Object.defineProperty(e, 'clipboardData', { value: { items, files, getData: () => '' } })
  target.dispatchEvent(e)
  return e
}

test('pasting a PNG in the brief textarea adds an attachment chip and swallows the paste', async () => {
  const el = await mount()
  const brief = el.querySelector('textarea[aria-label="Brief"]')!
  expect(brief).not.toBeNull()
  const png = new window.File([new Uint8Array([137, 80, 78, 71])], 'shot.png', { type: 'image/png' })
  let e!: Event
  await act(async () => {
    e = paste(brief, [png])
  })
  expect(e.defaultPrevented).toBe(true)
  await vi.waitFor(() => expect(engine.uploads).toEqual([['put', 'png']]))
  await vi.waitFor(() => expect(el.textContent).toContain('shot.png'))
})

test('pasting plain text in the brief is left to the textarea', async () => {
  const el = await mount()
  const brief = el.querySelector('textarea[aria-label="Brief"]')!
  let e!: Event
  await act(async () => {
    e = paste(brief, [])
  })
  expect(e.defaultPrevented).toBe(false)
  expect(engine.uploads).toEqual([])
})
