// Test-only helpers for the WhatsApp/Signal link panels and `useLinkWatch`. Import `./test-dom` FIRST in the test file.
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement, type ComponentType } from 'react'
import type { Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { createRoot, type Root } from 'react-dom/client'

// React Query notifies observers on a macrotask by default; on a microtask they settle inside one `act`.
notifyManager.setScheduler(queueMicrotask)

export interface Mounted {
  host: HTMLDivElement
  qc: QueryClient
  root: Root
  unmount(): Promise<void>
}

export async function flush(): Promise<void> {
  for (let i = 0; i < 6; i++)
    await act(async () => {
      await Promise.resolve()
    })
}

export async function mount(Component: ComponentType, discovery: Partial<Discovery> = { phase: 'legacy' }): Promise<Mounted> {
  // `useQuerySupport` enables the status query only on a legacy/ready engine (`discovery`: a ready engine's method list).
  useConnection.setState({ discovery: { ...useConnection.getState().discovery, ...discovery } })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc }, createElement(Component)))
  })
  await flush()
  let gone = false
  return {
    host,
    qc,
    root,
    async unmount() {
      if (gone) return
      gone = true
      await act(async () => root.unmount())
      host.remove()
    },
  }
}

/** Drive `document.visibilityState` and fire `visibilitychange`, as the webview does on app (de)activation. */
export async function setVisibility(state: 'visible' | 'hidden'): Promise<void> {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

export function button(host: HTMLElement, label: string): HTMLButtonElement | undefined {
  return Array.from(host.querySelectorAll('button')).find((b) => b.textContent?.trim() === label)
}
