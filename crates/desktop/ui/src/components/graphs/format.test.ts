import ELK from 'elkjs/lib/elk.bundled.js'
import { describe, expect, test } from 'vitest'
import { flattenElk } from '@/lib/diagram/elk'
import type { GraphSpec, GraphSummary } from '@/rpc/bindings/method.tasks.output'
import { buildExecutionGraphModel, gridExecutionLayout, toElkGraph } from './diagram-model'
import { formatTransitionLabel, parseGraphPin, parseUnifiedDiff, roundRows, stageChipModel, statusInfo } from './format'

describe('graphs format & diagram model', () => {
  test('parseGraphPin parses pinned versions and returns null for freeform', () => {
    expect(parseGraphPin(null)).toBeNull()
    expect(parseGraphPin(undefined)).toBeNull()
    expect(parseGraphPin('')).toBeNull()
    expect(parseGraphPin('freeform')).toBeNull()
    expect(parseGraphPin('freeform@0')).toBeNull()
    expect(parseGraphPin('simple@0')).toEqual({ name: 'simple', version: 0 })
    expect(parseGraphPin('software-feature@3')).toEqual({ name: 'software-feature', version: 3 })
    expect(parseGraphPin('custom')).toEqual({ name: 'custom', version: null })
  })

  test('stageChipModel returns null for freeform and formats stage + rounds for graph tasks', () => {
    expect(stageChipModel({ graph: null, stage: null, rounds: {} })).toBeNull()
    expect(stageChipModel({ graph: 'freeform', stage: null, rounds: {} })).toBeNull()
    expect(stageChipModel({ graph: 'software-feature@1', stage: 'review', rounds: { 'review>build': 1 } })?.text).toBe('review · r1')
    expect(stageChipModel({ graph: 'software-feature@1', stage: '@manager', rounds: {} })?.tone).toBe('manager')
    expect(stageChipModel({ graph: 'software-feature@1', stage: 'end', rounds: {} })?.tone).toBe('end')
    expect(stageChipModel({ graph: 'software-feature@1', stage: null, rounds: {} })?.text).toBe('software-feature')
  })

  test('formatTransitionLabel renders predicates, limits, and round counts', () => {
    expect(formatTransitionLabel({ when: [{ kind: 'done' }], to: 'gate', limit: null, over: null })).toBe('done')
    expect(formatTransitionLabel({ when: [{ kind: 'send_back' }], to: 'build', limit: 2, over: 'manager' })).toBe('send_back · ≤2')
    expect(formatTransitionLabel({ when: [{ kind: 'send_back' }], to: 'build', limit: 2, over: 'manager' }, 1)).toBe('send_back · 1/2')
    expect(formatTransitionLabel({ when: [{ kind: 'exit', codes: [1, 2] }], to: 'build', limit: 3, over: 'user' })).toBe(
      'exit [1, 2] · ≤3 · over → user',
    )
  })

  test('statusInfo distinguishes fileable vs draft/broken graphs', () => {
    const base: GraphSummary = {
      name: 'x',
      title: 'X',
      description: '',
      for: [],
      status: 'draft',
      latest_version: null,
      pending_edit: false,
      builtin: false,
      error: null,
      proposed_by: null,
    }
    expect(statusInfo({ ...base, status: 'draft' })).toMatchObject({ fileable: false, canApprove: true, canDiscard: true })
    expect(statusInfo({ ...base, status: 'approved', latest_version: 1 })).toMatchObject({
      label: 'Approved v1',
      fileable: true,
      canApprove: false,
      canDiscard: false,
    })
    expect(statusInfo({ ...base, status: 'pending', latest_version: 2, pending_edit: true })).toMatchObject({
      fileable: true,
      canApprove: true,
      canDiscard: true,
    })
    expect(statusInfo({ ...base, status: 'broken', error: 'bad yaml' })).toMatchObject({
      fileable: false,
      canApprove: false,
      canDiscard: true,
    })
  })

  test('buildExecutionGraphModel builds ELK RIGHT graph and deterministic fallback layout', async () => {
    const spec: GraphSpec = {
      name: 'simple',
      title: 'Simple',
      description: 'Do then check',
      for: ['general'],
      status: 'approved',
      proposed_by: null,
      params: {},
      requires: [],
      lock: null,
      cleanup: true,
      start: 'do',
      stages: [
        { id: 'do', role: 'doer', verdict: false, action: null, tools_profile: null, tree: null, brief: null, next: [{ when: [{ kind: 'done' }], to: 'check', limit: null, over: null }] },
        {
          id: 'check',
          role: 'reviewer',
          verdict: true,
          action: null,
          tools_profile: null,
          tree: null,
          brief: null,
          next: [
            { when: [{ kind: 'accept' }], to: 'end', limit: null, over: null },
            { when: [{ kind: 'send_back' }], to: 'do', limit: 2, over: 'manager' },
          ],
        },
      ],
      body: '',
    }

    const model = buildExecutionGraphModel(spec, {
      currentStage: 'check',
      rounds: { 'check>do': 1 },
      holders: new Map([['do', 'b1'], ['check', 'r1']]),
      tree: null,
    })

    expect(model.nodes.map((n) => n.id)).toEqual(['do', 'check', 'end', '@manager'])
    expect(model.nodes.find((n) => n.id === 'check')?.isCurrent).toBe(true)
    expect(model.edges.find((e) => e.edgeKey === 'check>do')).toMatchObject({ isBackEdge: true, roundCount: 1, limit: 2, visited: true })

    const elk = toElkGraph(model)
    expect(elk.layoutOptions?.['elk.direction']).toBe('RIGHT')
    expect(elk.children).toHaveLength(4)

    const laid = flattenElk(await new ELK().layout(elk))
    expect(laid.nodes.map((n) => n.id)).toEqual(['do', 'check', 'end', '@manager'])
    expect(laid.edges.map((e) => e.index)).toEqual([0, 1, 2])
    expect(laid.edges.every((e) => e.sections.length > 0)).toBe(true)

    const grid = gridExecutionLayout(model)
    expect(grid.nodes).toHaveLength(4)
    expect(roundRows({ 'check>do': 1 }, spec)).toEqual([{ key: 'check>do', from: 'check', to: 'do', count: 1, limit: 2, over: 'manager' }])
  })

  test('parseUnifiedDiff classifies headers, hunks, additions, and deletions', () => {
    const lines = parseUnifiedDiff('--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n ctx')
    expect(lines.map((l) => l.kind)).toEqual(['header', 'header', 'hunk', 'del', 'add', 'ctx'])
  })
})
