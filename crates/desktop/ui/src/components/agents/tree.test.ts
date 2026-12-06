import { receiveComponent } from '@/rpc/bindings/receive'
import { expect, test } from 'vitest'
import type { RemoteAgent } from '@/components/tasks/home'
import type { AgentSummary } from "@/rpc/bindings/method.roster.output"
import { type Node, budgetUsed, layout, managerChoices, tree } from './tree'

const s = (name: string, reports_to: string, extra: Partial<AgentSummary> = {}): AgentSummary => (receiveComponent("method.roster.output.AgentSummary", {
  file: { name, title: name, reports_to, model: null, effort: null, tools: null, mcp: null, budget: { type: 'none' }, capabilities: null, paused: false, proposed_by: null, runs_in: 'any', body: 'x' },
  status: 'idle', desk: null, open_tasks: 0, spent_month: 0, ...extra,
}))

const names = (n: Node): unknown => [n.name, n.children.map(names)]

test('tree nests by reports_to under theuth, sorted', () => {
  const t = tree([s('writer', 'ops'), s('ops', 'theuth'), s('research', 'theuth')])
  expect(names(t)).toEqual(['theuth', [['ops', [['writer', []]]], ['research', []]]])
})

test('unknown manager and cycles fall back to the root', () => {
  const t = tree([s('a', 'ghost'), s('b', 'c'), s('c', 'b')])
  expect(t.children.map((c) => c.name)).toEqual(['a', 'b', 'c'])
  expect(t.children.every((c) => c.children.length === 0)).toBe(true)
})

test('the built-in theuth on the roster is the root, never its own child', () => {
  const t = tree([s('theuth', ''), s('ops', 'theuth')])
  expect(names(t)).toEqual(['theuth', [['ops', []]]])
  expect(t.agent?.file.name).toBe('theuth')
})

test('budget fraction is capped and absent for none', () => {
  expect(budgetUsed(s('a', 'theuth'))).toBeNull()
  expect(budgetUsed(s('a', 'theuth', { spent_month: 20, file: { ...s('a', 'theuth').file, budget: { type: 'monthly', amount: 40, currency: 'USD' } } }))).toBe(0.5)
  expect(budgetUsed(s('a', 'theuth', { spent_month: 99, file: { ...s('a', 'theuth').file, budget: { type: 'monthly', amount: 40, currency: 'USD' } } }))).toBe(1)
})

test('layout centres theuth over its reports and never overlaps siblings', () => {
  const c = { w: 100, h: 50, gx: 20, gy: 30 }
  const l = layout(tree([s('theuth', ''), s('ops', 'theuth'), s('writer', 'ops'), s('research', 'theuth')]), c)
  const at = (n: string) => l.cards.find((p) => p.node.name === n)!
  expect(at('theuth').y).toBe(0)
  expect(at('ops').y).toBe(80)
  expect(at('writer').y).toBe(160)
  // two leaves side by side: 100 + 20 + 100 wide; the root sits over the middle
  expect(l.width).toBe(220)
  expect(at('theuth').x).toBe(60)
  expect(at('research').x - at('ops').x).toBe(120)
  expect(at('writer').x).toBe(at('ops').x)
  expect(l.edges.map((e) => `${e.from.node.name}>${e.to.node.name}`).sort()).toEqual(['ops>writer', 'theuth>ops', 'theuth>research'])
  expect(l.height).toBe(210)
})

test('182: another machine\'s agents are nodes too — its theuth under the root, its agents under it; keys are unique per engine', () => {
  const r = (engine: string, name: string, reportsTo: string): RemoteAgent => ({ key: `${engine}/${name}`, engine, name, title: name, engineName: engine, reportsTo, status: 'idle', open: 0, subtitle: '' })
  const t = tree([s('theuth', ''), s('hans', 'theuth')], [r('xeus', 'theuth', 'user'), r('xeus', 'ops', 'theuth'), r('xeus', 'dev', 'ops'), r('xeus', 'loop', 'loop')], 'A')
  expect(names(t)).toEqual(['theuth', [['hans', []], ['loop', []], ['theuth', [['ops', [['dev', []]]]]]]])
  expect(t.children.map((c) => c.on)).toEqual(['A', 'xeus', 'xeus'])
  const keys: string[] = []
  const walk = (n: Node) => (keys.push(n.key), n.children.forEach(walk))
  walk(t)
  expect(new Set(keys).size).toBe(keys.length)
  expect(keys).toContain('theuth')
  expect(keys).toContain('xeus/theuth')
})

test('managerChoices: theuth first, then the roster by name, without the agent and everyone below it', () => {
  const roster = [s('theuth', 'user'), s('zed', 'theuth'), s('ops', 'theuth'), s('sre', 'ops'), s('oncall', 'sre'), s('research', 'theuth'), s('writer', 'research')]
  expect(managerChoices(roster, 'ops')).toEqual(['theuth', 'research', 'writer', 'zed'])
  expect(managerChoices(roster, 'research')).toEqual(['theuth', 'oncall', 'ops', 'sre', 'zed'])
  expect(managerChoices(roster, 'oncall')).toEqual(['theuth', 'ops', 'research', 'sre', 'writer', 'zed'])
})

test('managerChoices terminates on an already cyclic roster and still excludes what reaches the agent', () => {
  const roster = [s('theuth', 'user'), s('a', 'b'), s('b', 'a'), s('c', 'b'), s('d', 'c'), s('e', 'theuth'), s('f', 'f')]
  expect(managerChoices(roster, 'a')).toEqual(['theuth', 'e', 'f'])
  expect(managerChoices(roster, 'f')).toEqual(['theuth', 'a', 'b', 'c', 'd', 'e'])
})

test('managerChoices for an unknown agent offers every other agent', () => {
  expect(managerChoices([s('theuth', 'user'), s('b', 'theuth'), s('a', 'b')], 'ghost')).toEqual(['theuth', 'a', 'b'])
  expect(managerChoices([], 'ghost')).toEqual(['theuth'])
})
