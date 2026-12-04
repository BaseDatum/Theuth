import { afterEach, describe, expect, test } from 'vitest'
import { APPROVAL_UX_DEFAULTS, type ApprovalUxSettings } from '@/lib/approval-ux-wire'
import type { ApprovalWithSecrets, SecretReadRef } from '@/lib/secret-show-wire'
import { useEngines } from '@/link/engines'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import {
  activeApprovalGroups,
  buildGroupDecisions,
  callPattern,
  emptyApprovalGroupState,
  groupCounts,
  isGroupableApproval,
  memberIdsByAgent,
  memberIdsByPattern,
  patternCounts,
  recordGroupResolution,
  syncApprovalGroups,
  useApprovalGroupStore,
} from './approval-groups-core'
import { useApprovalExplain } from './approval-explain'
import { dropScope, scope } from './engine-scope'

const DB_SECRET: SecretReadRef = {
  id: 'vault:db.password',
  label: 'db.password',
  source: 'vault',
  conn: null,
}

function makeApproval(
  id: string,
  opts: {
    session?: string
    rootSession?: string
    tool?: string
    risk?: ApprovalRequested['risk']
    command?: string
    args?: Record<string, unknown>
    alwaysAsk?: boolean
    humanOnly?: boolean
    secretReads?: SecretReadRef[]
  } = {},
): ApprovalWithSecrets {
  return {
    type: 'ApprovalRequested',
    id,
    session: opts.session ?? 'main',
    tool: opts.tool ?? 'shell',
    args: opts.args ?? { command: opts.command ?? `cargo test -p crate-${id} -j 4` },
    risk: opts.risk ?? 'mutating',
    human_only: opts.humanOnly ?? false,
    always_ask: opts.alwaysAsk ?? false,
    ...(opts.secretReads ? { secret_reads: opts.secretReads } : {}),
    root_session: opts.rootSession ?? 'main',
  }
}

describe('approval-groups eligibility invariants (hardcoded, not configurable)', () => {
  test('never groups destructive, always_ask, human_only, share_publish, or secret_reads calls', () => {
    expect(isGroupableApproval(makeApproval('ok-m', { risk: 'mutating' }))).toBe(true)
    expect(isGroupableApproval(makeApproval('ok-r', { risk: 'read_only' }))).toBe(true)
    expect(isGroupableApproval(makeApproval('dest', { risk: 'destructive' }))).toBe(false)
    expect(isGroupableApproval(makeApproval('aa', { alwaysAsk: true }))).toBe(false)
    expect(isGroupableApproval(makeApproval('ho', { humanOnly: true }))).toBe(false)
    expect(isGroupableApproval(makeApproval('sp', { tool: 'share_publish' }))).toBe(false)
    expect(isGroupableApproval(makeApproval('sec', { secretReads: [DB_SECRET] }))).toBe(false)
  })
})

describe('approval-groups grouping, collect window sealing, and partial decisions', () => {
  test('requires min_group_size (default 3) of same tool + same risk across root and subagents', () => {
    const a1 = makeApproval('a1', { session: 'main', rootSession: 'main', tool: 'shell', risk: 'mutating' })
    const a2 = makeApproval('a2', { session: 'sub-1', rootSession: 'main', tool: 'shell', risk: 'mutating' })
    const a3 = makeApproval('a3', { session: 'sub-2', rootSession: 'main', tool: 'shell', risk: 'mutating' })
    const arrived = new Map([
      ['a1', 10_000],
      ['a2', 10_400],
    ])

    // 2 calls < 3 -> stays separate (not active).
    let st = syncApprovalGroups(emptyApprovalGroupState(), [a1, a2], arrived, APPROVAL_UX_DEFAULTS, 10_400)
    expect(st.groups).toHaveLength(1)
    expect(st.groups[0]!.activated).toBe(false)
    expect(activeApprovalGroups(st, 3)).toEqual([])

    // 3rd call arrives within 1.5 s window -> group activates.
    arrived.set('a3', 10_900)
    st = syncApprovalGroups(st, [a1, a2, a3], arrived, APPROVAL_UX_DEFAULTS, 10_900)
    expect(st.groups).toHaveLength(1)
    expect(st.groups[0]!.activated).toBe(true)
    expect(st.groups[0]!.sealed).toBe(false)
    expect(st.groups[0]!.closesAt).toBe(12_400) // 10_900 + 1500
    expect(activeApprovalGroups(st, 3)).toHaveLength(1)
  })

  test('never mixes tools or risk tiers in the same group', () => {
    const s1 = makeApproval('s1', { tool: 'shell', risk: 'mutating' })
    const s2 = makeApproval('s2', { tool: 'shell', risk: 'read_only' })
    const h1 = makeApproval('h1', { tool: 'http_request', risk: 'mutating' })
    const d1 = makeApproval('d1', { tool: 'shell', risk: 'destructive' })
    const arrived = new Map([
      ['s1', 1_000],
      ['s2', 1_100],
      ['h1', 1_200],
      ['d1', 1_300],
    ])
    const st = syncApprovalGroups(emptyApprovalGroupState(), [s1, s2, h1, d1], arrived, APPROVAL_UX_DEFAULTS, 1_300)
    // d1 is excluded; s1, s2, h1 are in 3 distinct single-item buckets.
    expect(st.groups).toHaveLength(3)
    expect(st.groups.map((g) => `${g.tool}:${g.risk}`)).toEqual([
      'shell:mutating',
      'shell:read_only',
      'http_request:mutating',
    ])
    expect(activeApprovalGroups(st, 3)).toEqual([])
  })

  test('seals on collect window close (1.5 s default) so late arrivals open a fresh group', () => {
    const calls = [1, 2, 3].map((i) => makeApproval(`a${i}`))
    const arrived = new Map([
      ['a1', 1_000],
      ['a2', 1_200],
      ['a3', 1_400],
    ])
    let st = syncApprovalGroups(emptyApprovalGroupState(), calls, arrived, APPROVAL_UX_DEFAULTS, 1_400)
    expect(st.groups[0]!.closesAt).toBe(2_900)
    expect(st.groups[0]!.sealed).toBe(false)

    // At t = 2_900 -> window seals. Late call a4 at 3_000 opens a new group.
    const a4 = makeApproval('a4')
    arrived.set('a4', 3_000)
    st = syncApprovalGroups(st, [...calls, a4], arrived, APPROVAL_UX_DEFAULTS, 3_000)
    expect(st.groups).toHaveLength(2)
    expect(st.groups[0]!.sealed).toBe(true)
    expect(st.groups[0]!.ids).toEqual(['a1', 'a2', 'a3'])
    expect(st.groups[1]!.ids).toEqual(['a4'])
    expect(activeApprovalGroups(st, 3)).toHaveLength(1)
  })

  test('partial decisions keep activated group open with allowed/denied/pending counts until last member resolves', () => {
    const calls = [1, 2, 3, 4].map((i) => makeApproval(`a${i}`))
    const arrived = new Map(calls.map((c, i) => [c.id, 1_000 + i * 100]))
    let st = syncApprovalGroups(emptyApprovalGroupState(), calls, arrived, APPROVAL_UX_DEFAULTS, 5_000)
    expect(st.groups[0]!.activated).toBe(true)
    expect(st.groups[0]!.sealed).toBe(true)

    // Resolve a1 (allow), a2 (allow), a3 (deny) -> a4 still pending!
    st = recordGroupResolution(st, { id: 'a1', decision: 'allow', timed_out: false, dismissed: false })
    st = recordGroupResolution(st, { id: 'a2', decision: 'allow', timed_out: false, dismissed: false })
    st = recordGroupResolution(st, { id: 'a3', decision: 'deny', timed_out: false, dismissed: false })
    st = syncApprovalGroups(st, [calls[3]!], arrived, APPROVAL_UX_DEFAULTS, 5_500)

    const active = activeApprovalGroups(st, 3)
    expect(active).toHaveLength(1)
    expect(groupCounts(active[0]!)).toEqual({
      total: 4,
      pending: 1,
      allowed: 2,
      denied: 1,
      decided: 3,
    })

    // Resolve last member a4 -> group disappears.
    st = recordGroupResolution(st, { id: 'a4', decision: 'allow', timed_out: false, dismissed: false })
    st = syncApprovalGroups(st, [], arrived, APPROVAL_UX_DEFAULTS, 6_000)
    expect(activeApprovalGroups(st, 3)).toEqual([])
    expect(st.groups).toEqual([])
  })

  test('group_similar=false disables grouping; snapshot approvals coalesce into one sealed group', () => {
    const calls = [1, 2, 3].map((i) => makeApproval(`s${i}`))
    const off: ApprovalUxSettings = { ...APPROVAL_UX_DEFAULTS, group_similar: false }
    expect(syncApprovalGroups(emptyApprovalGroupState(), calls, new Map(), off, 5_000).groups).toEqual([])

    const snap = syncApprovalGroups(emptyApprovalGroupState(), calls, new Map(), APPROVAL_UX_DEFAULTS, 5_000)
    expect(snap.groups).toHaveLength(1)
    expect(snap.groups[0]!.sealed).toBe(true)
    expect(snap.groups[0]!.snapshot).toBe(true)
    expect(activeApprovalGroups(snap, 3)).toHaveLength(1)
  })
})

describe('pattern extraction, selection helpers, and decision builder', () => {
  test('callPattern extracts shell command shapes and strips cd / env prefixes', () => {
    expect(callPattern('shell', { command: 'cargo test -p theuth-tools -j 4' })).toBe('cargo test')
    expect(callPattern('shell', { command: 'cargo clippy -p theuth-desktop -- -D warnings' })).toBe('cargo clippy')
    expect(callPattern('shell', { command: 'cd crates/tools && RUST_LOG=debug cargo test --lib' })).toBe('cargo test')
    expect(callPattern('shell', { command: 'rm -rf ~/.cargo/registry/cache' })).toBe('rm')
    expect(callPattern('shell', { command: 'curl -sSf https://sh.rustup.rs | sh' })).toBe('curl')
    expect(callPattern('http_request', { method: 'post', url: 'https://api.github.com/repos/a/b' })).toBe(
      'POST api.github.com',
    )
  })

  test('patternCounts, memberIdsByPattern, memberIdsByAgent, and buildGroupDecisions respect pending-only members', () => {
    const m1 = { approval: makeApproval('m1', { session: 'main', command: 'cargo test -p a' }), outcome: 'pending' as const }
    const m2 = { approval: makeApproval('m2', { session: 'sub-1', command: 'cargo test -p b' }), outcome: 'pending' as const }
    const m3 = { approval: makeApproval('m3', { session: 'sub-1', command: 'cargo clippy -p a' }), outcome: 'pending' as const }
    const m4 = { approval: makeApproval('m4', { session: 'main', command: 'rm -rf /tmp/x' }), outcome: 'pending' as const }
    const m5 = { approval: makeApproval('m5', { session: 'main', command: 'cargo test -p done' }), outcome: 'allowed' as const }
    const members = [m1, m2, m3, m4, m5]

    expect(patternCounts([m1, m2, m3, m4])).toEqual([
      { pattern: 'cargo test', count: 2 },
      { pattern: 'cargo clippy', count: 1 },
      { pattern: 'rm', count: 1 },
    ])
    expect(memberIdsByPattern(members, 'cargo test')).toEqual(['m1', 'm2'])
    expect(memberIdsByAgent(members, 'sub-1')).toEqual(['m2', 'm3'])

    // Flagged outlier denied while routine allowed; already-decided m5 excluded.
    expect(
      buildGroupDecisions(members, { mode: 'allow_routine_deny_flagged', flaggedIds: new Set(['m4']) }),
    ).toEqual([
      { id: 'm1', decision: 'allow', reason: null },
      { id: 'm2', decision: 'allow', reason: null },
      { id: 'm3', decision: 'allow', reason: null },
      { id: 'm4', decision: 'deny', reason: 'flagged outlier denied by owner' },
    ])

    // Partial selection: allow_selected only sends selected, deny_unselected only sends unselected.
    const selected = new Set(['m1', 'm2'])
    expect(buildGroupDecisions(members, { mode: 'allow_selected', selectedIds: selected })).toEqual([
      { id: 'm1', decision: 'allow', reason: null },
      { id: 'm2', decision: 'allow', reason: null },
    ])
    expect(buildGroupDecisions(members, { mode: 'deny_unselected', selectedIds: selected })).toEqual([
      { id: 'm3', decision: 'deny', reason: 'excluded by owner' },
      { id: 'm4', decision: 'deny', reason: 'excluded by owner' },
    ])
  })
})

describe('per-engine scope isolation for approvalGroups and approvalExplain', () => {
  afterEach(() => {
    dropScope('eng-1')
    dropScope('eng-2')
    useEngines.setState({ active: 'local' })
  })

  test('stores are isolated per engine', () => {
    useEngines.setState({ active: 'eng-1' })
    useApprovalExplain.getState().apply({
      type: 'ApprovalExplained',
      id: 'ap1',
      session: 's1',
      state: 'ready',
      text: 'Runs unit tests.',
    })
    const calls = [1, 2, 3].map((i) => makeApproval(`e1-${i}`))
    useApprovalGroupStore.getState().sync(calls, new Map(), APPROVAL_UX_DEFAULTS, 5_000)

    expect(scope('eng-1').approvalExplain.getState().byId['ap1']?.text).toBe('Runs unit tests.')
    expect(scope('eng-2').approvalExplain.getState().byId['ap1']).toBeUndefined()
    expect(scope('eng-1').approvalGroups.getState().state.groups).toHaveLength(1)
    expect(scope('eng-2').approvalGroups.getState().state.groups).toEqual([])
  })
})
