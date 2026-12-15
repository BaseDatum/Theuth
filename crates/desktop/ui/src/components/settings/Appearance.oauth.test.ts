import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test } from 'vitest'
import { bindOauthTileSettings, useOauthTileSettings } from '@/lib/oauth-tile-settings'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { createConnection } from '@/store/connection'
import { Appearance } from './Appearance'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  useOauthTileSettings.setState({ inTile: false, error: null })
})

test('Settings › Appearance › Browser: Sign-ins toggle lives with Links, defaults off, shows shared-cookie help text, and flips', async () => {
  expect(useOauthTileSettings.getState().inTile).toBe(false)
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, h(Appearance))))

  const linksSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Open links in theuth\'s browser"]')!
  const oauthSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Sign-ins open in theuth\'s browser"]')!
  expect(linksSwitch).not.toBeNull()
  expect(oauthSwitch).not.toBeNull()
  // Both settings live in the same settings section/group.
  expect(linksSwitch.closest('section')).toBe(oauthSwitch.closest('section'))

  expect(oauthSwitch.getAttribute('aria-checked')).toBe('false')
  expect(host.textContent).toContain("Cookies from these sign-ins live in theuth's browser profile, shared with show_web tiles and the agents' browser, so a site signed in here is signed in for the agents too.")

  await act(async () => oauthSwitch.click())
  expect(useOauthTileSettings.getState().inTile).toBe(true)
  expect(localStorage.getItem('oauth-in-tile')).toBe('true')
  expect(oauthSwitch.getAttribute('aria-checked')).toBe('true')

  await act(async () => oauthSwitch.click())
  expect(useOauthTileSettings.getState().inTile).toBe(false)
  expect(localStorage.getItem('oauth-in-tile')).toBe('false')
  act(() => root.unmount())
})

test('Settings › Browser: a refused browser_settings_set puts the switch back and shows an inline alert', async () => {
  const transport = {
    async call<T>(method: string): Promise<T> {
      throw new Error(`${method}: engine says no`)
    },
  }
  const conn = createConnection()
  conn.setState({ state: 'open', api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
  const unbind = bindOauthTileSettings(conn)
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, h(Appearance))))

  const oauthSwitch = host.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Sign-ins open in theuth\'s browser"]')!
  expect(host.querySelector('[role="alert"]')).toBeNull()
  await act(async () => oauthSwitch.click())
  expect(oauthSwitch.getAttribute('aria-checked')).toBe('false')
  expect(localStorage.getItem('oauth-in-tile')).toBe('false')
  expect(host.querySelector('[role="alert"]')?.textContent).toBe('Could not save this setting: browser_settings_set: engine says no')

  act(() => root.unmount())
  expect(useOauthTileSettings.getState().error).toBeNull()
  unbind()
})
