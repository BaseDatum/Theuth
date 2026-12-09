import '@/components/settings/test-dom'
import { act } from 'react'
import { afterEach, expect, test, vi } from 'vitest'
import { buttonByText, click, summary, type as typeInto } from '@/components/profiles/test-kit'
import { agentFile, engine, mountDetail, profileBox, q, settle, type Mounted } from './profiles-test-kit'

// Real `makeApi` over a recording transport: pins the JSON-RPC the engine's positional
// `agent_profiles_set(name, profiles, tools_extra, never)` takes (crates/roster/src/rpc.rs: four positional params).
vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
window.HTMLElement.prototype.scrollIntoView = () => {}

let mounted: Mounted | undefined
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
})

test("Save reaches the transport as agent_profiles_set with params ['writer', ['a','b'], ['shell'], ['mcp:x']]", async () => {
  const e = engine([agentFile('writer', { profiles: ['a'] })], [summary('a'), summary('b')])
  mounted = await mountDetail('writer', 'profiles')
  await settle()
  const host = mounted.host
  await click(profileBox(host, 'b'))
  await click([...q(host, '[role=group][aria-label="Extra groups"]').querySelectorAll('button')].find((b) => b.textContent === 'Shell tools')!)
  const input = q<HTMLInputElement>(q(host, '[role=group][aria-label="Never MCP servers"]'), 'input[role=combobox]')
  await typeInto(input, 'x')
  await act(async () => input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })))
  await click(buttonByText(host, 'Save changes')!)
  await settle()
  const sent = e.sent('agent_profiles_set')
  expect(sent).toHaveLength(1)
  // On the wire: what JSON-RPC would carry.
  expect(JSON.parse(JSON.stringify(sent[0]))).toEqual({ method: 'agent_profiles_set', params: ['writer', ['a', 'b'], ['shell'], ['mcp:x']] })
  expect(sent[0]!.params).toHaveLength(4)
  expect(e.sent('agent_put')).toEqual([])
  // The refetched file is what the engine stored.
  expect(e.files.writer).toMatchObject({ profiles: ['a', 'b'], tools_extra: ['shell'], never: ['mcp:x'] })
})
