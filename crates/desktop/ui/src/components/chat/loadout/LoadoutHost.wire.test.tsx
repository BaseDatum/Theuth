import '@/components/settings/test-dom'
import { createElement, createRef } from 'react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { buttonByText, builtinCategories, click, render, summary, type Rendered } from '@/components/profiles/test-kit'
import { flush } from '@/components/settings/link-test-kit'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { LoadoutHost } from './LoadoutHost'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))

// Real `makeApi` over a recording transport: pins the JSON-RPC params of the engine's positional
// `session_loadout(session)` and `session_restart_with_profiles(session, profiles, tools_extra, never)`.
const SESSION = '0194c5a2-0000-7000-8000-000000000001'
const loadout = (over: object = {}) => ({
  all_mcp: false,
  all_skills: false,
  extra_tools: [],
  frozen_at_ms: 1_800_000_000_000,
  groups: { files: 'included', web: 'on_request' },
  is_everything: false,
  loaded_on_request: [],
  mcp_servers: [],
  never_all_mcp: false,
  never_groups: [],
  never_mcp: [],
  never_tools: [],
  profiles: ['a', 'b'],
  skills: [],
  ...over,
})
const calls: { method: string; params: unknown[] }[] = []
const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'session_loadout':
        return { session: SESSION, loadout: loadout(), events: [] } as T
      case 'session_restart_with_profiles':
        return { old_session: SESSION, new_session: 'next-session', loadout: loadout() } as T
      case 'profiles_list':
        return [summary('a'), summary('b'), summary('c')] as T
      case 'list_builtins':
        return builtinCategories() as T
      default:
        throw new Error(`unexpected ${method}`)
    }
  },
}
const sent = (method: string) => calls.filter((c) => c.method === method)

let mounted: Rendered | undefined
beforeEach(() => {
  useConnection.setState({ api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  document.body.innerHTML = ''
  calls.length = 0
  vi.clearAllMocks()
})

test('session_loadout goes out as params [session] and the restart as [session, profiles, null, null]', async () => {
  const header = createRef<HTMLElement>()
  mounted = await render(
    createElement('div', null, createElement('header', { ref: header }), createElement(LoadoutHost, { session: SESSION, header, chipRef: createRef<HTMLButtonElement>(), open: true, onOpenChange: () => {}, locked: false, running: false })),
  )
  await flush()
  expect(sent('session_loadout')[0]).toEqual({ method: 'session_loadout', params: [SESSION] })

  await click(buttonByText(document.body, 'Restart with profiles…')!)
  await flush()
  await click(buttonByText(document.body, 'Restart this chat with 2 profiles')!)
  await flush()
  expect(sent('session_restart_with_profiles')).toEqual([{ method: 'session_restart_with_profiles', params: [SESSION, ['a', 'b'], null, null] }])
  expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'next-session' } })
})
