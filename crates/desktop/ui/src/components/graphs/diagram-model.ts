import type { ElkNode } from 'elkjs/lib/elk-api.js'
import { ELK_OPTIONS, fnv, type Layout } from '@/lib/diagram/elk'
import type { StageTree } from '@/rpc/bindings/method.roster.output'
import type { GraphSpec, StageSpec } from '@/rpc/bindings/method.tasks.output'
import { END_STAGE, formatTransitionLabel, MANAGER_STAGE } from './format'

export const STAGE_W = 228
export const STAGE_H = 112
export const STAGE_COMPACT_H = 92
export const TERMINAL_W = 112
export const TERMINAL_H = 40

/** Runtime task state overlaid onto a graph diagram on the task page. */
export interface GraphRuntimeOverlay {
  currentStage: string | null
  rounds: Record<string, number>
  holders: ReadonlyMap<string, string>
  tree: StageTree | null
}

export interface StageNodeModel {
  kind: 'stage'
  id: string
  stage: StageSpec
  isStart: boolean
  isCurrent: boolean
  holder: string | null
  w: number
  h: number
}

export interface TerminalNodeModel {
  kind: 'terminal'
  id: string
  target: 'end' | 'manager' | 'user'
  label: string
  isCurrent: boolean
  holder: string | null
  w: number
  h: number
}

export type DiagramNodeModel = StageNodeModel | TerminalNodeModel

export interface DiagramEdgeModel {
  id: string
  source: string
  target: string
  edgeKey: string
  label: string
  isBackEdge: boolean
  isManagerEdge: boolean
  roundCount: number
  limit: number | null
  visited: boolean
}

export interface ExecutionGraphModel {
  nodes: DiagramNodeModel[]
  edges: DiagramEdgeModel[]
  hash: string
}

/** Build the pure diagram model from a `GraphSpec` and optional task runtime overlay. */
export function buildExecutionGraphModel(
  spec: GraphSpec,
  runtime?: GraphRuntimeOverlay,
  compact = false,
): ExecutionGraphModel {
  if (spec.stages.length === 0) {
    return { nodes: [], edges: [], hash: fnv(`empty:${spec.name}`) }
  }

  const stageH = compact ? STAGE_COMPACT_H : STAGE_H
  const stageIndex = new Map<string, number>()
  spec.stages.forEach((s, idx) => stageIndex.set(s.id, idx))

  const nodes: DiagramNodeModel[] = spec.stages.map((stage) => ({
    kind: 'stage',
    id: stage.id,
    stage,
    isStart: spec.start === stage.id,
    isCurrent: runtime?.currentStage === stage.id,
    holder: runtime?.holders.get(stage.id) ?? null,
    w: STAGE_W,
    h: stageH,
  }))

  let hasEnd = false
  let hasManager = runtime?.currentStage === MANAGER_STAGE
  let hasUserOver = false
  const edges: DiagramEdgeModel[] = []

  for (const stage of spec.stages) {
    const srcIdx = stageIndex.get(stage.id) ?? 0
    stage.next.forEach((tr, ti) => {
      const targetId = tr.to === 'manager' ? MANAGER_STAGE : tr.to
      if (tr.to === END_STAGE) hasEnd = true
      if (tr.to === 'manager' || tr.over === 'manager') hasManager = true
      if (tr.over === 'user' && !stageIndex.has('user')) hasUserOver = true

      const dstIdx = stageIndex.get(tr.to)
      const isBackEdge = (dstIdx !== undefined && dstIdx <= srcIdx) || (tr.limit != null && tr.to !== END_STAGE && tr.to !== 'manager')
      const isManagerEdge = tr.to === 'manager'
      const edgeKey = `${stage.id}>${tr.to}`
      const roundCount = runtime?.rounds[edgeKey] ?? 0
      edges.push({
        id: `${stage.id}->${targetId}#${ti}`,
        source: stage.id,
        target: targetId,
        edgeKey,
        label: formatTransitionLabel(tr, roundCount),
        isBackEdge,
        isManagerEdge,
        roundCount,
        limit: tr.limit ?? null,
        visited: roundCount > 0,
      })
    })
  }

  if (hasEnd) {
    nodes.push({
      kind: 'terminal',
      id: END_STAGE,
      target: 'end',
      label: 'end',
      isCurrent: runtime?.currentStage === END_STAGE,
      holder: null,
      w: TERMINAL_W,
      h: TERMINAL_H,
    })
  }

  if (hasManager) {
    nodes.push({
      kind: 'terminal',
      id: MANAGER_STAGE,
      target: 'manager',
      label: '@manager',
      isCurrent: runtime?.currentStage === MANAGER_STAGE,
      holder: runtime?.holders.get(MANAGER_STAGE) ?? null,
      w: TERMINAL_W + 16,
      h: TERMINAL_H,
    })
  }

  if (hasUserOver) {
    nodes.push({
      kind: 'terminal',
      id: 'user',
      target: 'user',
      label: 'user',
      isCurrent: false,
      holder: 'you',
      w: TERMINAL_W,
      h: TERMINAL_H,
    })
  }

  const sig = [
    spec.name,
    compact ? 'c' : 'f',
    nodes.map((n) => `${n.id}:${n.w}x${n.h}`).join(','),
    edges.map((e) => `${e.source}->${e.target}:${e.isBackEdge ? 'b' : 'f'}`).join(','),
  ].join('|')

  return { nodes, edges, hash: fnv(sig) }
}

/**
 * Convert an `ExecutionGraphModel` into an ELK layered graph flowing left-to-right (243 D18).
 * Uses `n:<id>` node IDs and `e:<index>` edge IDs as required by `flattenElk`.
 */
export function toElkGraph(model: ExecutionGraphModel): ElkNode {
  const ids = new Set(model.nodes.map((n) => n.id))
  return {
    id: 'root',
    layoutOptions: {
      ...ELK_OPTIONS,
      'elk.direction': 'RIGHT',
      'elk.spacing.nodeNode': '32',
      'elk.layered.spacing.nodeNodeBetweenLayers': '68',
      'elk.layered.spacing.edgeNodeBetweenLayers': '28',
    },
    children: model.nodes.map((n) => ({
      id: `n:${n.id}`,
      width: n.w,
      height: n.h,
    })),
    edges: model.edges.flatMap((e, i) =>
      e.source !== e.target && ids.has(e.source) && ids.has(e.target)
        ? [{ id: `e:${i}`, sources: [`n:${e.source}`], targets: [`n:${e.target}`] }]
        : [],
    ),
  }
}

/** Deterministic left-to-right fallback layout (used while ELK loads or if ELK times out / in jsdom tests). */
export function gridExecutionLayout(model: ExecutionGraphModel): Layout {
  const GAP_X = 64
  const GAP_Y = 48
  const stages = model.nodes.filter((n) => n.kind === 'stage')
  const terminals = model.nodes.filter((n) => n.kind === 'terminal')

  const nodes: Layout['nodes'] = []
  let x = 24
  const mainY = 24
  let maxStageH = 0

  for (const s of stages) {
    nodes.push({ id: s.id, x, y: mainY, w: s.w, h: s.h })
    x += s.w + GAP_X
    maxStageH = Math.max(maxStageH, s.h)
  }

  const endNode = terminals.find((t) => t.target === 'end')
  if (endNode) {
    nodes.push({
      id: endNode.id,
      x,
      y: mainY + Math.max(0, Math.round((maxStageH - endNode.h) / 2)),
      w: endNode.w,
      h: endNode.h,
    })
    x += endNode.w + 24
  }

  const secondary = terminals.filter((t) => t.target !== 'end')
  let secX = 24
  const secY = mainY + maxStageH + GAP_Y
  for (const t of secondary) {
    nodes.push({ id: t.id, x: secX, y: secY, w: t.w, h: t.h })
    secX += t.w + 32
  }

  const width = Math.max(x, secX + 24, 320)
  const height = secondary.length > 0 ? secY + TERMINAL_H + 32 : mainY + maxStageH + 48
  return { nodes, edges: [], groups: [], width, height }
}
