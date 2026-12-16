import '@/components/settings/test-dom'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useConnection } from '@/store/connection'
import { useDesktopViewing } from '@/store/desktop-viewing'
import { DesktopViewingPill } from './DesktopViewingPill'

let container: HTMLDivElement | null = null
let root: Root | null = null

beforeEach(() => {
  useDesktopViewing.getState().reset()
})

afterEach(async () => {
  if (root) {
    await act(async () => {
      root!.unmount()
    })
    root = null
  }
  container?.remove()
  container = null
  useDesktopViewing.getState().reset()
  useConnection.setState({ client: null, state: 'closed' })
})

test('DesktopViewingPill stays hidden when idle and shows Stop control when active viewers > 0', async () => {
  const call = vi.fn(async (method: string) => (method === 'desktop_stop_viewing' ? 2 : null))
  useConnection.setState({ client: { call } as never, state: 'open' })

  container = document.createElement('div')
  document.body.appendChild(container)
  root = createRoot(container)

  await act(async () => {
    root!.render(createElement(DesktopViewingPill))
  })
  expect(container.querySelector('[data-desktop-viewing-pill]')).toBeNull()

  await act(async () => {
    useDesktopViewing.getState().setViewing(2, ['display-1', 'display-2'])
  })
  const pill = container.querySelector('[data-desktop-viewing-pill]')
  expect(pill).not.toBeNull()
  expect(pill?.textContent).toContain('Desktop being viewed (2)')

  const stopBtn = container.querySelector<HTMLButtonElement>('[data-desktop-viewing-stop]')!
  expect(stopBtn).not.toBeNull()
  await act(async () => {
    stopBtn.click()
  })
  expect(call).toHaveBeenCalledWith('desktop_stop_viewing', [])
  expect(useDesktopViewing.getState().activeViewers).toBe(0)
  expect(container.querySelector('[data-desktop-viewing-pill]')).toBeNull()
})

test('DesktopViewingPill compact mode renders phone pill when viewing is active', async () => {
  useDesktopViewing.getState().setViewing(1, ['display-1'])
  container = document.createElement('div')
  document.body.appendChild(container)
  root = createRoot(container)
  await act(async () => {
    root!.render(createElement(DesktopViewingPill, { compact: true }))
  })
  const pill = container.querySelector('[data-desktop-viewing-pill][data-compact]')
  expect(pill).not.toBeNull()
  expect(pill?.textContent).toContain('Viewing')
})
