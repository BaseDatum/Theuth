import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test } from 'vitest'
import { useLinkSettings } from '@/lib/link-settings'
import { Appearance } from './Appearance'

afterEach(() => {
  document.body.innerHTML = ''
  useLinkSettings.getState().setInTile(false)
})

test('Settings › General › Appearance › Links: the switch is off by default and flips the stored setting', async () => {
  expect(useLinkSettings.getState().inTile).toBe(false)
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, h(Appearance))))
  const row = host.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Open links in theuth\'s browser"]')!
  expect(row.getAttribute('aria-checked')).toBe('false')
  expect(host.textContent).toContain('Opens clicked links beside the chat')
  expect(host.textContent).toContain('long-press for the system browser')
  await act(async () => row.click())
  expect(useLinkSettings.getState().inTile).toBe(true)
  expect(localStorage.getItem('open-links-in-tile')).toBe('true')
  expect(row.getAttribute('aria-checked')).toBe('true')
  await act(async () => row.click())
  expect(localStorage.getItem('open-links-in-tile')).toBe('false')
  act(() => root.unmount())
})
