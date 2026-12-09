import { describe, expect, test } from 'vitest'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import { type StackProfile, classifyEntry, stackLoadout, stackStates } from './stack'

const IDS = ['files', 'shell', 'web', 'browser']
const profile = (name: string, groups: Record<string, GroupState>, over: Partial<StackProfile> = {}): StackProfile => ({ name, groups, skills: [], mcp: [], tools: [], ...over })
const A = profile('a', { files: 'included', shell: 'off', web: 'on_request' })
const B = profile('b', { files: 'on_request', shell: 'on_request', web: 'off', browser: 'included' })
const state = (rows: ReturnType<typeof stackStates>, id: string) => rows.find((r) => r.id === id)!

describe('stackStates', () => {
  test('the most permissive state across profiles wins, whatever the order', () => {
    for (const stack of [
      [A, B],
      [B, A],
    ]) {
      const rows = stackStates(stack, IDS)
      expect(state(rows, 'files').state).toBe('included')
      expect(state(rows, 'shell').state).toBe('on_request')
      expect(state(rows, 'web').state).toBe('on_request')
      expect(state(rows, 'browser').state).toBe('included')
    }
  })

  test('the deciding profiles are named, and only those at the winning state', () => {
    const rows = stackStates([A, B, profile('c', { files: 'included' })], IDS)
    expect(state(rows, 'files').why).toEqual([
      { kind: 'profile', name: 'a' },
      { kind: 'profile', name: 'c' },
    ])
    expect(state(rows, 'shell').why).toEqual([{ kind: 'profile', name: 'b' }])
  })

  test('a group no profile turns on is Off with no source; one the profile omits counts as Off', () => {
    const rows = stackStates([profile('a', {})], IDS)
    expect(rows.map((r) => [r.id, r.state, r.why.length])).toEqual(IDS.map((id) => [id, 'off', 0]))
  })

  test('never beats Included and extra, on any group', () => {
    const rows = stackStates([A, B], IDS, ['shell', 'browser'], ['files', 'shell'])
    expect(state(rows, 'files')).toEqual({ id: 'files', state: 'off', never: true, why: [{ kind: 'never' }] })
    expect(state(rows, 'shell')).toMatchObject({ state: 'off', never: true })
    expect(state(rows, 'browser').never).toBe(false)
  })

  test('an extra group is raised to Included; the profiles that already include it are named beside it', () => {
    const rows = stackStates([A, B], IDS, ['web', 'files'])
    expect(state(rows, 'web')).toMatchObject({ state: 'included', why: [{ kind: 'extra' }] })
    expect(state(rows, 'files')).toMatchObject({ state: 'included', why: [{ kind: 'profile', name: 'a' }, { kind: 'extra' }] })
  })

  test('no profiles (null) is Everything: all Included; never still subtracts', () => {
    const rows = stackStates(null, IDS, [], ['web'])
    expect(rows.map((r) => r.state)).toEqual(['included', 'included', 'off', 'included'])
    expect(state(rows, 'files').why).toEqual([{ kind: 'everything' }])
  })

  test('an empty profile list is base-only, not Everything', () => {
    expect(stackStates([], IDS).every((r) => r.state === 'off')).toBe(true)
  })

  test('unknown group ids are tolerated: a profile, extra or never naming one gets a row after the known ones', () => {
    const rows = stackStates([profile('a', { plugins: 'included' })], IDS, ['cat:legacy'], ['cat:gone'])
    expect(rows.map((r) => r.id)).toEqual([...IDS, 'plugins', 'legacy', 'gone'])
    expect(state(rows, 'plugins').state).toBe('included')
    expect(state(rows, 'legacy').state).toBe('included')
    expect(state(rows, 'gone')).toMatchObject({ state: 'off', never: true })
  })
})

describe('classifyEntry', () => {
  test('cat:, a known group id, mcp:, tool: and anything else', () => {
    expect(classifyEntry('cat:files', IDS)).toEqual({ kind: 'group', id: 'files' })
    expect(classifyEntry('shell', IDS)).toEqual({ kind: 'group', id: 'shell' })
    expect(classifyEntry('mcp:github', IDS)).toEqual({ kind: 'mcp', server: 'github' })
    expect(classifyEntry('mcp:*', IDS)).toEqual({ kind: 'mcp', server: '*' })
    expect(classifyEntry('tool:shell', IDS)).toEqual({ kind: 'tool', name: 'shell' })
    expect(classifyEntry('grep', IDS)).toEqual({ kind: 'tool', name: 'grep' })
    expect(classifyEntry('  ', IDS)).toBeNull()
    expect(classifyEntry('mcp:', IDS)).toBeNull()
  })
})

describe('stackLoadout', () => {
  const X = profile('x', { files: 'included' }, { skills: ['rust'], mcp: ['mcp:github'], tools: ['grep'] })
  const Y = profile('y', { shell: 'included' }, { skills: ['sql', 'rust'], mcp: ['mcp:grafana'], tools: ['find'] })

  test('skills, MCP servers and single tools are the union of the profiles', () => {
    const s = stackLoadout({ profiles: [X, Y], extra: [], never: [], groupIds: IDS })
    expect(s.skills).toEqual({ all: false, names: ['rust', 'sql'] })
    expect(s.mcp).toMatchObject({ all: false, servers: ['github', 'grafana'] })
    expect(s.tools.map((t) => [t.name, t.why])).toEqual([
      ['find', [{ kind: 'profile', name: 'y' }]],
      ['grep', [{ kind: 'profile', name: 'x' }]],
    ])
  })

  test("'*' means all, and a stack that lists every installed skill reads as all", () => {
    expect(stackLoadout({ profiles: [profile('s', {}, { skills: ['*'], mcp: ['*'] })], extra: [], never: [], groupIds: IDS })).toMatchObject({ skills: { all: true }, mcp: { all: true } })
    expect(stackLoadout({ profiles: [X, Y], extra: [], never: [], groupIds: IDS, installedSkills: ['rust', 'sql'] }).skills.all).toBe(true)
    expect(stackLoadout({ profiles: [X, Y], extra: [], never: [], groupIds: IDS, installedSkills: ['rust', 'sql', 'k8s'] }).skills.all).toBe(false)
  })

  test('extra adds tools and MCP servers; never removes servers, tools and the extra tools of a never group', () => {
    const s = stackLoadout({
      profiles: [X, Y],
      extra: ['mcp:linear', 'tool:shell', 'read_file', 'web'],
      never: ['mcp:github', 'grep', 'files'],
      groupIds: IDS,
      groupOfTool: (t) => (t === 'read_file' ? 'files' : undefined),
    })
    expect(s.mcp.servers).toEqual(['grafana', 'linear'])
    expect(s.mcp.neverServers).toEqual(['github'])
    expect(Object.fromEntries(s.tools.map((t) => [t.name, t.blocked]))).toEqual({ find: false, grep: true, read_file: true, shell: false })
    expect(s.neverTools).toEqual(['grep'])
    expect(state(s.groups, 'files')).toMatchObject({ state: 'off', never: true })
    expect(state(s.groups, 'web')).toMatchObject({ state: 'included', why: [{ kind: 'extra' }] })
  })

  test('never mcp:* removes every server, even ones a profile lists with *', () => {
    const s = stackLoadout({ profiles: [profile('s', {}, { mcp: ['*'] }), Y], extra: ['mcp:linear'], never: ['mcp:*'], groupIds: IDS })
    expect(s.mcp).toMatchObject({ all: false, servers: [], neverAll: true })
  })

  test('with no profiles it is Everything; extras are not read; never subtracts', () => {
    const pure = stackLoadout({ profiles: null, extra: ['grep'], never: [], groupIds: IDS })
    expect(pure).toMatchObject({ everything: true, tools: [], skills: { all: true }, mcp: { all: true } })
    const cut = stackLoadout({ profiles: null, extra: ['grep'], never: ['shell', 'mcp:github'], groupIds: IDS })
    expect(cut.everything).toBe(false)
    expect(state(cut.groups, 'shell')).toMatchObject({ state: 'off', never: true })
    expect(cut.mcp).toMatchObject({ all: true, neverServers: ['github'] })
    expect(cut.tools.map((t) => t.name)).toEqual(['grep'])
  })

  test('an empty profile list gives the base only: no skills, no servers', () => {
    const s = stackLoadout({ profiles: [], extra: [], never: [], groupIds: IDS })
    expect(s).toMatchObject({ everything: false, skills: { all: false, names: [] }, mcp: { all: false, servers: [] } })
    expect(s.groups.every((g) => g.state === 'off')).toBe(true)
  })
})
