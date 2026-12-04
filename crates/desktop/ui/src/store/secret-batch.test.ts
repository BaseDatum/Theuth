import { afterEach, describe, expect, test } from 'vitest'
import {
  type ApprovalWithSecrets,
  SECRET_UX_DEFAULTS,
  type SecretReadRef,
} from '@/lib/secret-show-wire'
import { useEngines } from '@/link/engines'
import { dropScope, scope } from './engine-scope'
import {
  activeSecretBatches,
  buildBatchDecisions,
  computeCallStates,
  computeChips,
  emptyBatchState,
  sealSecretBatch,
  syncSecretBatches,
  useSecretBatchStore,
} from './secret-batch'

const DB: SecretReadRef = { id: 'vault:prod-db.admin.password', label: 'prod-db.admin.password', source: 'vault', conn: null }
const GH: SecretReadRef = { id: 'bw/vw/3f1c', label: 'bw · GitHub — CI bot', source: 'bw', conn: 'vw' }
const NPM: SecretReadRef = { id: 'bw/vw/9a8b', label: 'bw · npm publish token', source: 'bw', conn: 'vw' }
const AWS: SecretReadRef = { id: 'aws/prod/app/ci/token', label: 'aws/prod/app/ci/token', source: 'aws', conn: 'prod' }

function req(
  id: string,
  secretReads: SecretReadRef[],
  opts: { session?: string; rootSession?: string; tool?: string } = {},
): ApprovalWithSecrets {
  return {
    type: 'ApprovalRequested',
    id,
    session: opts.session ?? 'main',
    tool: opts.tool ?? 'shell',
    args: { command: `run ${id}` },
    risk: 'mutating',
    human_only: false,
    always_ask: true,
    secret_reads: secretReads,
    root_session: opts.rootSession ?? 'main',
  }
}

describe('secret-batch grouping, windowing, and TOCTOU sealing', () => {
  test('a single secret-read approval does not produce an active batch (threshold >= 2)', () => {
    const a1 = req('a1', [DB])
    const arrived = new Map([['a1', 1_000]])
    const s1 = syncSecretBatches(emptyBatchState(), [a1], arrived, SECRET_UX_DEFAULTS, 1_000)
    expect(s1.buckets).toHaveLength(1)
    expect(activeSecretBatches(s1)).toEqual([])
  })

  test('2+ secret-read approvals across main + subagents within idle window group into one batch and cap at batch_max_secs', () => {
    const a1 = req('a1', [DB], { session: 'main', rootSession: 'main' })
    const a2 = req('a2', [GH], { session: 'sub-1', rootSession: 'main' })
    const a3 = req('a3', [AWS], { session: 'sub-2', rootSession: 'main' })
    const settings = { ...SECRET_UX_DEFAULTS, batch_idle_secs: 5, batch_max_secs: 8 }

    const arrived = new Map([['a1', 10_000]])
    let st = syncSecretBatches(emptyBatchState(), [a1], arrived, settings, 10_000)
    expect(st.buckets[0]!.closesAt).toBe(15_000)

    // Second arrival 4 s later extends idle window, capped at openedAt + 8 s = 18_000.
    arrived.set('a2', 14_000)
    st = syncSecretBatches(st, [a1, a2], arrived, settings, 14_000)
    expect(st.buckets).toHaveLength(1)
    expect(st.buckets[0]!.ids).toEqual(['a1', 'a2'])
    expect(st.buckets[0]!.closesAt).toBe(18_000)
    expect(st.buckets[0]!.sealed).toBe(false)
    expect(activeSecretBatches(st)).toHaveLength(1)

    // Third arrival at 17_000 still fits before cap; cap holds at 18_000.
    arrived.set('a3', 17_000)
    st = syncSecretBatches(st, [a1, a2, a3], arrived, settings, 17_000)
    expect(st.buckets[0]!.ids).toEqual(['a1', 'a2', 'a3'])
    expect(st.buckets[0]!.closesAt).toBe(18_000)
  })

  test('seals on window close so late arrivals open a fresh bucket instead of mutating the active batch', () => {
    const a1 = req('a1', [DB])
    const a2 = req('a2', [GH])
    const a3 = req('a3', [AWS])
    const arrived = new Map([
      ['a1', 1_000],
      ['a2', 2_000],
    ])
    let st = syncSecretBatches(emptyBatchState(), [a1, a2], arrived, SECRET_UX_DEFAULTS, 2_000)
    expect(st.buckets[0]!.closesAt).toBe(7_000)
    expect(st.buckets[0]!.sealed).toBe(false)

    // Window closes at 7_000; a3 arrives at 7_500 -> must open a new bucket.
    arrived.set('a3', 7_500)
    st = syncSecretBatches(st, [a1, a2, a3], arrived, SECRET_UX_DEFAULTS, 7_500)
    expect(st.buckets).toHaveLength(2)
    expect(st.buckets[0]!.ids).toEqual(['a1', 'a2'])
    expect(st.buckets[0]!.sealed).toBe(true)
    expect(st.buckets[1]!.ids).toEqual(['a3'])
    expect(activeSecretBatches(st)).toHaveLength(1)
  })

  test('sealing on first chip interaction freezes ids even before window close', () => {
    const a1 = req('a1', [DB])
    const a2 = req('a2', [GH])
    const a3 = req('a3', [AWS])
    const arrived = new Map([
      ['a1', 1_000],
      ['a2', 2_000],
    ])
    let st = syncSecretBatches(emptyBatchState(), [a1, a2], arrived, SECRET_UX_DEFAULTS, 2_000)
    st = sealSecretBatch(st, st.buckets[0]!.id)
    expect(st.buckets[0]!.sealed).toBe(true)

    arrived.set('a3', 3_000)
    st = syncSecretBatches(st, [a1, a2, a3], arrived, SECRET_UX_DEFAULTS, 3_000)
    expect(st.buckets).toHaveLength(2)
    expect(st.buckets[0]!.ids).toEqual(['a1', 'a2'])
    expect(st.buckets[1]!.ids).toEqual(['a3'])
  })

  test('disabling batch_approvals_enabled produces no batches', () => {
    const a1 = req('a1', [DB])
    const a2 = req('a2', [GH])
    const arrived = new Map([
      ['a1', 1_000],
      ['a2', 2_000],
    ])
    const st = syncSecretBatches(
      emptyBatchState(),
      [a1, a2],
      arrived,
      { ...SECRET_UX_DEFAULTS, batch_approvals_enabled: false },
      2_000,
    )
    expect(st.buckets).toEqual([])
    expect(activeSecretBatches(st)).toEqual([])
  })

  test('snapshot approvals without arrival timestamps coalesce into one sealed batch per root session', () => {
    const a1 = req('a1', [DB], { rootSession: 's1' })
    const a2 = req('a2', [GH], { rootSession: 's1' })
    const b1 = req('b1', [AWS], { rootSession: 's2' })
    const st = syncSecretBatches(emptyBatchState(), [a1, a2, b1], new Map(), SECRET_UX_DEFAULTS, 50_000)
    expect(st.buckets).toHaveLength(2)
    expect(st.buckets[0]!.sealed).toBe(true)
    expect(st.buckets[0]!.snapshot).toBe(true)
    expect(st.buckets[0]!.ids).toEqual(['a1', 'a2'])
    expect(activeSecretBatches(st)).toHaveLength(1)
  })

  test('pruning resolved approvals drops a batch below threshold back to normal ApprovalCard', () => {
    const a1 = req('a1', [DB])
    const a2 = req('a2', [GH])
    const arrived = new Map([
      ['a1', 1_000],
      ['a2', 2_000],
    ])
    let st = syncSecretBatches(emptyBatchState(), [a1, a2], arrived, SECRET_UX_DEFAULTS, 2_000)
    expect(activeSecretBatches(st)).toHaveLength(1)

    st = syncSecretBatches(st, [a2], arrived, SECRET_UX_DEFAULTS, 3_000)
    expect(st.buckets[0]!.ids).toEqual(['a2'])
    expect(activeSecretBatches(st)).toEqual([])
  })
})

describe('secret-batch chip selection and call eligibility', () => {
  const c1 = req('c1', [DB])
  const c2 = req('c2', [DB, DB]) // duplicate secret ref in same call counts once
  const c3 = req('c3', [GH])
  const c4 = req('c4', [NPM, GH]) // needs TWO secrets
  const all = [c1, c2, c3, c4]

  test('computeChips deduplicates secrets and counts distinct calls needing each secret', () => {
    const chips = computeChips(all)
    expect(chips).toEqual([
      { id: DB.id, label: DB.label, source: 'vault', conn: null, count: 2 },
      { id: GH.id, label: GH.label, source: 'bw', conn: 'vw', count: 2 },
      { id: NPM.id, label: NPM.label, source: 'bw', conn: 'vw', count: 1 },
    ])
  })

  test('deselecting a chip denies every call needing it; a two-secret call runs ONLY if both are selected', () => {
    // All selected -> every call runs.
    const full = computeCallStates(all, new Set([DB.id, GH.id, NPM.id]))
    expect(full.map((c) => c.willRun)).toEqual([true, true, true, true])

    // Deselect DB -> c1 and c2 denied; c3 and c4 still run.
    const noDb = computeCallStates(all, new Set([GH.id, NPM.id]))
    expect(noDb.map((c) => [c.approval.id, c.willRun])).toEqual([
      ['c1', false],
      ['c2', false],
      ['c3', true],
      ['c4', true],
    ])

    // Deselect NPM only -> c4 (needs NPM + GH) is denied, while c3 (GH only) still runs.
    const noNpm = computeCallStates(all, new Set([DB.id, GH.id]))
    expect(noNpm.map((c) => [c.approval.id, c.willRun])).toEqual([
      ['c1', true],
      ['c2', true],
      ['c3', true],
      ['c4', false],
    ])

    // Deselect GH only -> BOTH c3 and c4 (needs NPM + GH) are denied even though NPM is still selected.
    const noGh = computeCallStates(all, new Set([DB.id, NPM.id]))
    expect(noGh.map((c) => [c.approval.id, c.willRun])).toEqual([
      ['c1', true],
      ['c2', true],
      ['c3', false],
      ['c4', false],
    ])
  })

  test('buildBatchDecisions outputs exact rendered ids with "excluded by owner" on deselected calls', () => {
    const selected = new Set([DB.id, NPM.id]) // GH excluded -> c3 & c4 denied
    expect(buildBatchDecisions(all, selected, 'selected')).toEqual([
      { id: 'c1', decision: 'allow', reason: null },
      { id: 'c2', decision: 'allow', reason: null },
      { id: 'c3', decision: 'deny', reason: 'excluded by owner' },
      { id: 'c4', decision: 'deny', reason: 'excluded by owner' },
    ])
    expect(buildBatchDecisions(all, selected, 'all')).toEqual([
      { id: 'c1', decision: 'allow', reason: null },
      { id: 'c2', decision: 'allow', reason: null },
      { id: 'c3', decision: 'allow', reason: null },
      { id: 'c4', decision: 'allow', reason: null },
    ])
    expect(buildBatchDecisions(all, selected, 'deny_all')).toEqual([
      { id: 'c1', decision: 'deny', reason: null },
      { id: 'c2', decision: 'deny', reason: null },
      { id: 'c3', decision: 'deny', reason: null },
      { id: 'c4', decision: 'deny', reason: null },
    ])
  })
})

describe('secret-batch engine scoping', () => {
  afterEach(() => {
    dropScope('engine-a')
    dropScope('engine-b')
    useEngines.setState({ active: 'local' })
  })

  test('useSecretBatchStore is isolated per engine scope alongside useApprovals', () => {
    const a1 = req('a1', [DB], { rootSession: 'main-a' })
    const a2 = req('a2', [GH], { rootSession: 'main-a' })
    const b1 = req('b1', [AWS], { rootSession: 'main-b' })
    const b2 = req('b2', [NPM], { rootSession: 'main-b' })

    useEngines.setState({ active: 'engine-a' })
    useSecretBatchStore.getState().sync([a1, a2], new Map([['a1', 1_000], ['a2', 2_000]]), SECRET_UX_DEFAULTS, 2_000)
    expect(scope('engine-a').secretBatches.getState().state.buckets).toHaveLength(1)
    expect(scope('engine-a').secretBatches.getState().state.buckets[0]!.ids).toEqual(['a1', 'a2'])
    expect(scope('engine-b').secretBatches.getState().state.buckets).toEqual([])

    useEngines.setState({ active: 'engine-b' })
    expect(useSecretBatchStore.getState().state.buckets).toEqual([])
    useSecretBatchStore.getState().sync([b1, b2], new Map([['b1', 1_000], ['b2', 2_000]]), SECRET_UX_DEFAULTS, 2_000)
    expect(scope('engine-b').secretBatches.getState().state.buckets[0]!.ids).toEqual(['b1', 'b2'])
    // Engine A's buckets remain untouched.
    expect(scope('engine-a').secretBatches.getState().state.buckets[0]!.ids).toEqual(['a1', 'a2'])
  })

  test('239 shared collectWindowMs override takes precedence over batch_idle_secs while preserving cap', () => {
    const a1 = req('a1', [DB])
    const a2 = req('a2', [GH])
    const arrived = new Map([
      ['a1', 10_000],
      ['a2', 10_400],
    ])
    // Default secret-batch idle is 5000 ms, but shared approval_ux collect_window_ms = 1500 ms overrides it.
    let st = syncSecretBatches(emptyBatchState(), [a1, a2], arrived, SECRET_UX_DEFAULTS, 10_400, undefined, 1500)
    expect(st.buckets[0]!.closesAt).toBe(11_900)
    expect(st.buckets[0]!.sealed).toBe(false)

    // At 11_900 the bucket seals.
    st = syncSecretBatches(st, [a1, a2], arrived, SECRET_UX_DEFAULTS, 11_900, undefined, 1500)
    expect(st.buckets[0]!.sealed).toBe(true)
  })
})
