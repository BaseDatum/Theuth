import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { act } from 'react'
import { buttonByText, click, type as typeInto } from '@/components/profiles/test-kit'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { advertising, agentFile, chips, engine, mountDetail, profileBox, q, row, settle, type Engine, type Mounted } from './profiles-test-kit'

vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
window.HTMLElement.prototype.scrollIntoView = () => {}

let mounted: Mounted | undefined
let e: Engine
beforeEach(() => {
  e = engine([agentFile('writer', { profiles: ['research', 'ops'], tools_extra: ['browser'], never: ['shell'] }), agentFile('plain'), agentFile('theuth')])
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
})

async function open(name = 'writer') {
  mounted = await mountDetail(name, 'profiles')
  await settle()
  return mounted.host
}
const state = (host: ParentNode, id: string) => row(host, id).getAttribute('data-state')
const because = (host: ParentNode, id: string) => row(host, id).textContent
const saveButton = (host: HTMLElement) => buttonByText(host, 'Save changes')!
const group = (host: ParentNode, label: string) => q(host, `[role=group][aria-label="${label}"]`)
const press = (host: ParentNode, kind: 'Extra' | 'Never', text: string) => [...group(host, `${kind} groups`).querySelectorAll('button')].find((b) => b.textContent === text)!

test('shows the chosen profiles with their engine-measured size, and the stacked result with who decided each group', async () => {
  const host = await open()
  expect(profileBox(host, 'research').checked).toBe(true)
  expect(profileBox(host, 'ops').checked).toBe(true)
  expect(profileBox(host, 'minimal').checked).toBe(false)
  const sizes = [...group(host, 'Profiles').querySelectorAll('label')].map((l) => l.textContent)
  expect(sizes.join('|')).toContain('14.2k tok')
  expect(sizes.join('|')).toContain('9.8k tok')
  expect(host.textContent).toContain('Order does not matter')
  expect(host.textContent).toContain("A change applies from the agent's next session; running sessions keep their loadout.")
  expect(host.textContent).toContain('preview of the next session')

  expect(state(host, 'files')).toBe('included') // research Included beats ops On request
  expect(because(host, 'files')).toContain('because research')
  expect(state(host, 'web')).toBe('on_request')
  expect(state(host, 'browser')).toBe('included') // raised by Extra
  expect(because(host, 'browser')).toContain('because extra')
  expect(state(host, 'shell')).toBe('off') // ops Included, never wins
  expect(row(host, 'shell').textContent).toContain('never')
  expect(because(host, 'shell')).toContain('because never')
  expect(state(host, 'knowledge')).toBe('off')
  expect(because(host, 'knowledge')).toContain('no chosen profile turns it on')
  expect(chips(host, 'Skills')).toEqual(['rust'])
  expect(chips(host, 'MCP servers')).toEqual(['github'])
  expect(chips(host, 'Single tools')).toEqual(['grep (ops)'])
  // The engine measures per profile: nothing in the result totals tokens.
  expect(q(host, '[aria-labelledby=ap-result]').textContent).not.toMatch(/tok/)
  expect(e.sent('agent_profiles_set')).toEqual([])
})

test('adding and removing a profile updates the stacked result live, and marks the form dirty', async () => {
  const host = await open()
  expect(saveButton(host).disabled).toBe(true)
  await click(profileBox(host, 'ops'))
  expect(state(host, 'files')).toBe('included')
  expect(state(host, 'shell')).toBe('off')
  expect(because(host, 'shell')).toContain('because never')
  expect(chips(host, 'Skills')).toEqual([])
  expect(host.textContent).toContain('You have unsaved changes.')
  expect(saveButton(host).disabled).toBe(false)
  await click(profileBox(host, 'ops'))
  await click(profileBox(host, 'research'))
  expect(state(host, 'files')).toBe('on_request') // only ops left
  expect(because(host, 'files')).toContain('because ops')
  expect(chips(host, 'Skills')).toEqual(['rust'])
  // Back to what is stored: clean again, whatever the order.
  await click(profileBox(host, 'research'))
  expect(saveButton(host).disabled).toBe(true)
})

test('Save calls agent_profiles_set with (name, profiles, tools_extra, never) and refetches the agent', async () => {
  const host = await open()
  const gets = e.sent('agent_get').length
  await click(profileBox(host, 'minimal'))
  await click(press(host, 'Extra', 'Web tools')) // a group
  await click(press(host, 'Never', 'Browser tools'))
  await click(saveButton(host))
  await settle()
  expect(e.sent('agent_profiles_set')).toEqual([{ method: 'agent_profiles_set', params: ['writer', ['research', 'ops', 'minimal'], ['browser', 'web'], ['shell', 'browser']] }])
  expect(e.sent('agent_put')).toEqual([])
  expect(e.sent('agent_get').length).toBeGreaterThan(gets)
  expect(saveButton(host).disabled).toBe(true)
  expect(state(host, 'browser')).toBe('off') // never beats the extra it was saved beside
})

test('Everything saves profiles as null, and an empty chosen list as [] (base only), not null', async () => {
  const host = await open()
  await click(buttonByText(host, 'Everything')!)
  expect(host.textContent).toContain('No profiles: runs on Everything')
  expect(q(host, '[aria-labelledby=ap-result]').textContent).toContain('Everything')
  await click(saveButton(host))
  await settle()
  expect(e.sent('agent_profiles_set')[0]!.params).toEqual(['writer', null, ['browser'], ['shell']])
  // No profiles configured: the engine runs it on Everything.
  await mounted!.unmount()
  const plain = await open('plain')
  expect(plain.textContent).toContain('No profiles: runs on Everything')
  await click(buttonByText(plain, 'Only these profiles')!)
  expect(plain.textContent).toContain('only the base tools')
  expect(plain.querySelectorAll('[aria-label="Groups in the result"] [data-state=included]')).toHaveLength(0)
  await click(saveButton(plain))
  await settle()
  expect(e.sent('agent_profiles_set')[1]!.params).toEqual(['plain', [], [], []])
})

test('the root theuth shows Everything and no controls, and never calls agent_profiles_set', async () => {
  const host = await open('theuth')
  expect(host.textContent).toContain('theuth and your own chats always run on Everything')
  expect(host.textContent).toContain('Everything')
  expect(host.querySelector('[role=group][aria-label="Profiles"], input[type=checkbox], [aria-label="Profile mode"]')).toBeNull()
  expect(buttonByText(host, 'Save changes')).toBeUndefined()
  expect(e.sent('agent_profiles_set')).toEqual([])
  expect(e.sent('profiles_list')).toEqual([])
})

test('a stored profile the engine does not know shows as missing with a warning and is not counted', async () => {
  e.files.writer = agentFile('writer', { profiles: ['gone', 'research'] })
  const host = await open()
  const box = profileBox(host, 'gone')
  expect(box.checked).toBe(true)
  expect(box.closest('label')!.textContent).toContain('missing')
  expect(box.closest('label')!.textContent).toContain('refuses to start sessions')
  expect(host.textContent).toContain('Not counted, the engine does not know: gone')
  expect(state(host, 'files')).toBe('included')
  await click(box)
  expect(host.textContent).not.toContain('missing')
  expect(saveButton(host).disabled).toBe(false)
})

test('a missing profile is left out of the numbers and the result says the next session will refuse to start until it is removed', async () => {
  e.files.writer = agentFile('writer', { profiles: ['gone', 'research'] })
  const host = await open()
  const notice = q(host, '[aria-labelledby=ap-result] [role=alert]')
  expect(notice.textContent).toContain('The next session will refuse to start')
  expect(notice.textContent).toContain('gone')
  expect(state(host, 'files')).toBe('included')
  await click(profileBox(host, 'gone'))
  expect(host.querySelector('[aria-labelledby=ap-result] [role=alert]')).toBeNull()
})

test("the engine's refusal reads inline and keeps the draft", async () => {
  e.refuse = new RpcError(-32602, 'unknown profile `ops`')
  const host = await open()
  await click(profileBox(host, 'minimal'))
  await click(saveButton(host))
  await settle()
  expect(q(host, 'footer [role=alert]').textContent).toBe('unknown profile `ops`')
  expect(profileBox(host, 'minimal').checked).toBe(true)
  expect(saveButton(host).disabled).toBe(false)
  await click(profileBox(host, 'minimal')) // editing clears the error
  expect(host.querySelector('footer [role=alert]')).toBeNull()
})

test('Discard puts the stored lists back', async () => {
  const host = await open()
  await click(profileBox(host, 'ops'))
  await click(buttonByText(host, 'Discard')!)
  expect(profileBox(host, 'ops').checked).toBe(true)
  expect(saveButton(host).disabled).toBe(true)
})

test('a tool named like a group is stored as tool:<name>; never mcp:* is stored as mcp:*', async () => {
  const host = await open('plain')
  await click(buttonByText(host, 'Only these profiles')!)
  const tools = q<HTMLInputElement>(group(host, 'Never single tools'), 'input[role=combobox]')
  await typeInto(tools, 'shell')
  await act(async () => tools.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })))
  await click(q(group(host, 'Never MCP servers'), 'input[type=checkbox]'))
  await click(saveButton(host))
  await settle()
  expect(e.sent('agent_profiles_set')[0]!.params).toEqual(['plain', [], [], ['tool:shell', 'mcp:*']])
})

test('with no profiles yet it points to Settings', async () => {
  e.profiles = []
  const host = await open('plain')
  await click(buttonByText(host, 'Only these profiles')!)
  expect(host.textContent).toContain('No profiles yet.')
  expect(host.querySelector('a[href="/settings/profiles"]')).not.toBeNull()
})

test('an engine without agent_profiles_set has no Profiles tab and makes no profile call', async () => {
  e.calls.length = 0
  useConnection.setState({ discovery: advertising('agent_get', 'agents_list', 'profiles_list') })
  mounted = await mountDetail('writer', 'profiles')
  await settle()
  const tabs = [...mounted.host.querySelectorAll('[role=tab]')].map((t) => t.textContent)
  expect(tabs).toContain('Overview')
  expect(tabs).not.toContain('Profiles')
  expect(e.sent('profiles_list')).toEqual([])
  expect(e.sent('agent_profiles_set')).toEqual([])
})

test('an engine with both methods shows the tab', async () => {
  useConnection.setState({ discovery: advertising('agent_get', 'agents_list', 'profiles_list', 'agent_profiles_set') })
  mounted = await mountDetail('writer', 'overview')
  await settle()
  expect([...mounted.host.querySelectorAll('[role=tab]')].map((t) => t.textContent)).toContain('Profiles')
})

test('a never MCP server leaves the result and is named under it', async () => {
  e.files.writer = agentFile('writer', { profiles: ['ops'], never: ['mcp:github', 'grep'] })
  const host = await open()
  expect(chips(host, 'MCP servers')).toEqual([])
  expect(chips(host, 'Single tools')).toEqual(['grep (never)'])
  expect(q(host, '[aria-labelledby=ap-result]').textContent).toContain('never: github')
})

test('shows overridden profile provenance for extras and never, and renders the stacked token bar from engine profile_measure', async () => {
  e.files.writer = agentFile('writer', { profiles: ['research', 'ops'], tools_extra: ['web'], never: ['shell'] })
  e.measure = (p) => {
    const size = p.name === '_base' ? 4_000 : p.name === '_profiles' ? 16_000 : 19_500
    return { token_size: size, everything_size: 40_000, measured_bytes: size * 4, everything_measured_bytes: 160_000, token_model: 'claude-sonnet-4' }
  }
  const host = await open()
  // Extra raised `web` from `research`'s on_request -> included, and names the profile it raised from.
  expect(because(host, 'web')).toContain('because extra (raised from research)')
  // Never forced `shell` off and names `ops`, which had turned it on.
  expect(because(host, 'shell')).toContain('because never (overrides ops)')
  // Stacked bar renders base / profiles / extras segments against Everything using the engine's numbers.
  const bar = q(host, '[data-testid="agent-token-bar"]')
  expect(bar.textContent).toContain('19.5k tok')
  expect(bar.textContent).toContain('vs 40k tok Everything')
  expect(bar.textContent).toContain('Base')
  expect(bar.textContent).toContain('4k tok')
  expect(bar.textContent).toContain('Profiles')
  expect(bar.textContent).toContain('12k tok')
  expect(bar.textContent).toContain('Extras')
  expect(bar.textContent).toContain('3.5k tok')
  // Tab trigger carries the `tools` alias attribute.
  expect(host.querySelector('[role=tab][data-tab-alias="tools"]')?.textContent).toBe('Profiles')
})

test('root theuth displays Everything with Locked indicator and reason', async () => {
  const host = await open('theuth')
  expect(host.querySelector('[data-everything-locked="true"]')).not.toBeNull()
  expect(host.textContent).toContain('Locked')
  expect(host.textContent).toContain('Profiles cannot narrow them')
})
