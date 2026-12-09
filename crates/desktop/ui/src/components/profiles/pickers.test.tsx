import '@/components/settings/test-dom'
import { createElement, useState } from 'react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { ChipPicker, McpServerPicker, SkillPicker, ToolPicker } from './pickers'
import { flush } from '@/components/settings/link-test-kit'
import { byLabel, click, key, render, skillMetas, type Rendered, type as typeInto } from './test-kit'
import type { McpServer } from '@/rpc/bindings/method.mcp_2dserver.output'
import type { ToolSpec } from '@/rpc/bindings/method.tools.output'

const api = vi.hoisted(() => ({
  list_skills: vi.fn(),
  list_mcp: vi.fn(),
  list_tools: vi.fn(),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

let mounted: Rendered | undefined
beforeEach(() => {
  useConnection.setState({ discovery: { ...useConnection.getState().discovery, phase: 'legacy', unavailable: new Set() } })
  api.list_skills.mockResolvedValue(skillMetas())
  api.list_mcp.mockResolvedValue([{ name: 'github' }, { name: 'linear' }] as McpServer[])
  api.list_tools.mockResolvedValue([{ name: 'read_file' }, { name: 'grep' }] as ToolSpec[])
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  vi.clearAllMocks()
})

const chips = (host: HTMLElement) => [...host.querySelectorAll('li span.font-mono')].map((s) => s.textContent)

function Bound({ Picker, start }: { Picker: typeof SkillPicker; start: string[] }) {
  const [values, setValues] = useState(start)
  return createElement('div', null, createElement(Picker, { values, onChange: setValues }), createElement('output', { 'data-values': JSON.stringify(values) }))
}
const stored = (host: HTMLElement) => JSON.parse(host.querySelector('output')!.getAttribute('data-values')!) as string[]

test('skills: suggestions come from list_skills; Enter on a suggestion adds it, the remove button drops it', async () => {
  mounted = await render(createElement(Bound, { Picker: SkillPicker, start: [] }))
  await flush()
  const input = byLabel<HTMLInputElement>(mounted.host, 'Add skill')
  await typeInto(input, 'ru')
  expect([...document.querySelectorAll('[role=option]')].map((o) => o.textContent)).toEqual(['rust'])
  await key(input, 'ArrowDown')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual(['rust'])
  expect(chips(mounted.host)).toEqual(['rust'])
  await click(byLabel(mounted.host, 'Remove rust from skills'))
  expect(stored(mounted.host)).toEqual([])
})

test("skills: 'All skills' stores exactly ['*'], hides the chips and field, and unchecking leaves none", async () => {
  mounted = await render(createElement(Bound, { Picker: SkillPicker, start: ['rust'] }))
  await flush()
  const all = mounted.host.querySelector<HTMLInputElement>('input[type=checkbox]')!
  await click(all)
  expect(stored(mounted.host)).toEqual(['*'])
  expect(mounted.host.querySelector('[aria-label="Add skill"]')).toBeNull()
  expect(mounted.host.textContent).toContain('including ones added later')
  await click(all)
  expect(stored(mounted.host)).toEqual([])
})

test('mcp: stored as mcp:<server>, shown by server name, * means all servers', async () => {
  mounted = await render(createElement(Bound, { Picker: McpServerPicker, start: ['mcp:github'] }))
  await flush()
  expect(chips(mounted.host)).toEqual(['github'])
  const input = byLabel<HTMLInputElement>(mounted.host, 'Add MCP server')
  await typeInto(input, 'lin')
  await key(input, 'ArrowDown')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual(['mcp:github', 'mcp:linear'])
  await click(mounted.host.querySelector<HTMLInputElement>('input[type=checkbox]')!)
  expect(stored(mounted.host)).toEqual(['*'])
})

test('tools: free text is accepted when it is not a known tool, and flagged "not found"; empty text is refused', async () => {
  mounted = await render(createElement(Bound, { Picker: ToolPicker, start: [] }))
  await flush()
  const input = byLabel<HTMLInputElement>(mounted.host, 'Add tool')
  await typeInto(input, '   ')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual([])
  await typeInto(input, 'no_such_tool')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual(['no_such_tool'])
  expect(mounted.host.textContent).toContain('not found')
  await typeInto(input, 'GREP')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual(['no_such_tool', 'grep'])
  // Adding the same value twice keeps one chip.
  await typeInto(input, 'grep')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual(['no_such_tool', 'grep'])
})

test('without engine names the picker is plain free-text chips and flags nothing', async () => {
  mounted = await render(createElement(Bound, { Picker: ((p) => createElement(ChipPicker, { label: 'Skills', noun: 'skill', options: { names: undefined, loading: false }, ...p })) as typeof SkillPicker, start: [] }))
  const input = byLabel<HTMLInputElement>(mounted.host, 'Add skill')
  await typeInto(input, 'anything')
  await key(input, 'Enter')
  expect(stored(mounted.host)).toEqual(['anything'])
  expect(mounted.host.textContent).not.toContain('not found')
})
