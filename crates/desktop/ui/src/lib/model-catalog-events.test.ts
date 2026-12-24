import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { queryKeys, useInvalidateOn } from '@/lib/rpc'
import { dispatch } from '@/store/sessions'

function InvalidateHarness() {
  useInvalidateOn()
  return null
}

let host: HTMLDivElement | null = null
let root: Root | null = null

afterEach(async () => {
  if (root) {
    await act(async () => root!.unmount())
    root = null
  }
  host?.remove()
  host = null
})

test('ModelCatalogChanged invalidates models, providers, modelCatalog, and helper model queries', async () => {
  const qc = new QueryClient()
  const invalidate = vi.spyOn(qc, 'invalidateQueries')
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () =>
    root!.render(createElement(QueryClientProvider, { client: qc }, createElement(InvalidateHarness))),
  )

  await act(async () => {
    dispatch([
      {
        key: 'agent.events@1',
        event: {
          type: 'ModelCatalogChanged',
          generation: 1,
          source: 'fetched',
          fetched_at_ms: 1798146000000,
        },
      },
    ])
  })

  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.models })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.providers })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.modelCatalog })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.titleModel })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.subagentModel })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.theuthAgentModel })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.visionModel })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.escalateModel })
  expect(invalidate).toHaveBeenCalledWith({ queryKey: queryKeys.approvalModel })
})
