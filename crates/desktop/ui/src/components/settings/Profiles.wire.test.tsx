import './test-dom'
import { createElement } from 'react'
import { afterEach, beforeEach, expect, test } from 'vitest'
import { INSTALLED_SKILLS, buttonByText, builtinCategories, click, field, radio, render, skillMetas, summary, type Rendered, type as typeInto } from '@/components/profiles/test-kit'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { flush } from './link-test-kit'
import { Profiles } from './Profiles'

// Real `makeApi` over a recording transport: pins the JSON-RPC params the engine's positional
// `profile_put(profile: Profile)`, `profile_delete(name: String)`, and `profile_measure(profile: Profile)` accept.
const calls: { method: string; params: unknown[] }[] = []
const listed = [summary('research', { description: 'Reading and web', states: { files: 'included', web: 'on_request' }, skills: INSTALLED_SKILLS, mcp: ['mcp:github'], tools: ['grep'], token_size: 10_500 })]
const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'profiles_list':
        return listed as T
      case 'profile_put': {
        const [profile] = params
        if (params.length !== 1 || typeof profile !== 'object' || profile === null || Array.isArray(profile)) throw new Error('-32602 invalid type: expected struct Profile')
        return profile as T
      }
      case 'profile_measure': {
        const [profile] = params
        if (params.length !== 1 || typeof profile !== 'object' || profile === null || Array.isArray(profile)) throw new Error('-32602 invalid type: expected struct Profile')
        return {
          token_size: 12_100,
          everything_size: 42_000,
          measured_bytes: 48_400,
          everything_measured_bytes: 168_000,
          token_model: 'claude-sonnet-4',
        } as T
      }
      case 'profile_delete':
        if (params.length !== 1 || typeof params[0] !== 'string') throw new Error('-32602 invalid type: map, expected a string')
        return null as T
      case 'list_builtins':
        return builtinCategories() as T
      case 'list_skills':
        return skillMetas() as T
      case 'list_mcp':
      case 'list_tools':
      case 'agents_list':
        return [] as T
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
  calls.length = 0
})

test('the panel Save reaches the transport as params [ {name, description, groups, skills, mcp, tools} ]', async () => {
  mounted = await render(createElement(Profiles))
  await flush()
  await click(radio(mounted.host, 'web', 'included'))
  await click(buttonByText(mounted.host, 'Save')!)
  await flush()
  expect(sent('profile_put')).toEqual([
    {
      method: 'profile_put',
      params: [{ name: 'research', description: 'Reading and web', groups: { files: 'included', web: 'included' }, skills: ['*'], mcp: ['mcp:github'], tools: ['grep'] }],
    },
  ])
  expect(sent('profiles_list').length).toBeGreaterThanOrEqual(2)
})

test('the panel Delete reaches the transport as params [name]', async () => {
  mounted = await render(createElement(Profiles))
  await flush()
  await click(buttonByText(mounted.host, 'Delete')!)
  await click(buttonByText(document.querySelector('[role=alertdialog]') as HTMLElement, 'Delete profile')!)
  await flush()
  expect(sent('profile_delete')).toEqual([{ method: 'profile_delete', params: ['research'] }])
})

test('toggling a group calls profile_measure with [profile] and shows the live token delta before Save', async () => {
  mounted = await render(createElement(Profiles))
  await flush()
  expect(sent('profile_measure')).toEqual([])
  await click(radio(mounted.host, 'web', 'included'))
  await flush()
  expect(sent('profile_measure')).toEqual([
    {
      method: 'profile_measure',
      params: [{ name: 'research', description: 'Reading and web', groups: { files: 'included', web: 'included' }, skills: ['*'], mcp: ['mcp:github'], tools: ['grep'] }],
    },
  ])
  expect(mounted.host.querySelector('[data-token-delta]')?.textContent).toBe('+1.6k tok')
  expect(sent('profile_put')).toEqual([])
})

test('Duplicate creates a copy via profile_put with the new name', async () => {
  mounted = await render(createElement(Profiles))
  await flush()
  await click(buttonByText(mounted.host, 'Duplicate')!)
  await flush()
  const nameInput = field<HTMLInputElement>(mounted.host, 'Name')
  expect(nameInput.value).toBe('research-copy')
  await typeInto(nameInput, 'research-v2')
  await click(buttonByText(mounted.host, 'Create profile')!)
  await flush()
  expect(sent('profile_put')).toEqual([
    {
      method: 'profile_put',
      params: [{ name: 'research-v2', description: 'Reading and web', groups: { files: 'included', web: 'on_request' }, skills: ['*'], mcp: ['mcp:github'], tools: ['grep'] }],
    },
  ])
})
