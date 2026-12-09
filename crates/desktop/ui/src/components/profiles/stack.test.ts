import { describe, expect, test } from 'vitest'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import { BASE_TOOLS, CATEGORY_ALIASES, type StackProfile, classifyEntry, stackLoadout, stackStates } from './stack'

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

  // Engine rules, `crates/tools/src/profiles.rs` resolve_profiles (never pass + extra_tools.retain) and builtins.rs.
  const blocked = (s: ReturnType<typeof stackLoadout>) => Object.fromEntries(s.tools.map((t) => [t.name, t.blocked]))

  test('never mcp:<server> and mcp:* block <server>__<tool> extras; another server stays allowed (profiles.rs 1131-1134, test 1372-1446)', () => {
    const extra = ['github__create_issue', 'linear__create_ticket', 'plain_tool']
    const one = stackLoadout({ profiles: [X], extra, never: ['mcp:github'], groupIds: IDS })
    expect(blocked(one)).toMatchObject({ github__create_issue: true, linear__create_ticket: false, plain_tool: false })
    const all = stackLoadout({ profiles: [X], extra, never: ['mcp:*'], groupIds: IDS })
    expect(blocked(all)).toMatchObject({ github__create_issue: true, linear__create_ticket: true, plain_tool: false })
    // A never GROUP does not touch an MCP tool: the engine reads its server alone.
    const grp = stackLoadout({ profiles: [X], extra, never: ['other'], groupIds: [...IDS, 'other'], groupOfTool: () => undefined })
    expect(blocked(grp)).toMatchObject({ github__create_issue: false, plain_tool: true })
  })

  test('a non-MCP tool the inventory does not know is in group other: never other blocks it, a known tool keeps its group (builtins.rs 611-621)', () => {
    const ids = [...IDS, 'other']
    const groupOfTool = (t: string) => (t === 'read_file' ? 'files' : undefined)
    const s = stackLoadout({ profiles: [X], extra: ['read_file', 'mystery_tool'], never: ['cat:other'], groupIds: ids, groupOfTool })
    expect(blocked(s)).toMatchObject({ read_file: false, mystery_tool: true })
    expect(blocked(stackLoadout({ profiles: [X], extra: ['mystery_tool'], never: ['other'], groupIds: ids, groupOfTool }))).toMatchObject({ mystery_tool: true })
    // No inventory loaded: the group is unknown, so nothing is blocked by it.
    expect(blocked(stackLoadout({ profiles: [X], extra: ['mystery_tool'], never: ['other'], groupIds: ids }))).toMatchObject({ mystery_tool: false })
  })

  test('a legacy alias in never or extra expands to every group it names, with the engine ids (builtins.rs 515-543, profiles.rs 787-799)', () => {
    expect(CATEGORY_ALIASES).toEqual({
      output: ['display', 'apps', 'svg-image', 'media', 'interaction'],
      agents: ['subagents', 'peers', 'roster'],
    })
    const output = CATEGORY_ALIASES.output ?? []
    const agents = CATEGORY_ALIASES.agents ?? []
    const ids = [...IDS, ...output, ...agents]
    const all = profile('all', Object.fromEntries(ids.map((id) => [id, 'included' as GroupState])))
    for (const entry of ['output', 'cat:output']) {
      const rows = stackStates([all], ids, [], [entry])
      expect(rows.filter((r) => r.never).map((r) => r.id)).toEqual(output)
      expect(rows.filter((r) => r.never).every((r) => r.state === 'off')).toBe(true)
      expect(state(rows, 'files').never).toBe(false)
    }
    const rows = stackStates([profile('none', {})], ids, ['cat:agents'], [])
    expect(rows.filter((r) => r.state === 'included').map((r) => r.id)).toEqual(agents)
    expect(classifyEntry('agents', IDS)).toEqual({ kind: 'group', id: 'agents', expands: agents })
    // A live group id wins over an alias of the same name.
    expect(classifyEntry('output', ['output'])).toEqual({ kind: 'group', id: 'output' })
  })

  test('a base tool in never, or in a never group, is not blocked and is not listed as a never tool (profiles.rs 28-46, 1084-1119)', () => {
    expect([...BASE_TOOLS].sort()).toEqual(
      ['python', 'todo', 'set_status', 'log_describe', 'log_query', 'log_read', 'log_search', 'ledger', 'search_web', 'read_url', 'load_skill', 'knowledge_search', 'knowledge_get', 'ask_user', 'show'].sort(),
    )
    const s = stackLoadout({ profiles: [profile('p', {}, { tools: ['read_url', 'grep'] })], extra: ['show', 'tool:todo'], never: ['read_url', 'grep', 'tool:todo', 'display'], groupIds: [...IDS, 'display'], groupOfTool: (t) => (t === 'show' ? 'display' : undefined) })
    expect(blocked(s)).toEqual({ grep: true, read_url: false, show: false, todo: false })
    expect(s.neverTools).toEqual(['grep'])
  })
})
