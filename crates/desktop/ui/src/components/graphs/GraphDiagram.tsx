import '@xyflow/react/dist/style.css'
import {
  Background,
  BackgroundVariant,
  BaseEdge,
  ControlButton,
  Controls,
  type Edge,
  EdgeLabelRenderer,
  type EdgeProps,
  getSmoothStepPath,
  Handle,
  type Node,
  type NodeProps,
  Position,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
} from '@xyflow/react'
import { CheckCircle2, FolderGit2, Gavel, Play, Scan, Shield, Terminal, Trash2, UserRound, Wrench } from 'lucide-react'
import { memo, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { elkLayout, elkPeek, flattenElk, type Layout } from '@/lib/diagram/elk'
import { cn } from '@/lib/utils'
import type { GraphSpec } from '@/rpc/bindings/method.tasks.output'
import {
  buildExecutionGraphModel,
  type DiagramEdgeModel,
  type ExecutionGraphModel,
  type GraphRuntimeOverlay,
  gridExecutionLayout,
  type StageNodeModel,
  type TerminalNodeModel,
  toElkGraph,
} from './diagram-model'
import { formatAction, formatTree } from './format'

type Point = { x: number; y: number }
type StageNodeType = Node<{ model: StageNodeModel }, 'stage'>
type TerminalNodeType = Node<{ model: TerminalNodeModel }, 'terminal'>
type DiagramEdgeType = Edge<{ model: DiagramEdgeModel; route: Point[] | null }, 'transition'>

const HANDLE = { opacity: 0, width: 1, height: 1, minWidth: 0, minHeight: 0, border: 0, pointerEvents: 'none' } as const

const ARROW = {
  forward: 'eg-arrow-forward',
  back: 'eg-arrow-back',
  manager: 'eg-arrow-manager',
  visited: 'eg-arrow-visited',
} as const

function Handles() {
  return (
    <>
      <Handle type="target" position={Position.Left} id="l" style={HANDLE} isConnectable={false} />
      <Handle type="source" position={Position.Right} id="r" style={HANDLE} isConnectable={false} />
      <Handle type="target" position={Position.Bottom} id="b-in" style={HANDLE} isConnectable={false} />
      <Handle type="source" position={Position.Bottom} id="b-out" style={HANDLE} isConnectable={false} />
    </>
  )
}

function EdgeMarkers() {
  const marks: [string, string][] = [
    [ARROW.forward, 'var(--fg-tertiary)'],
    [ARROW.back, 'var(--fg-accent)'],
    [ARROW.manager, 'var(--status-warning-fg)'],
    [ARROW.visited, 'var(--status-success-fg)'],
  ]
  return (
    <svg aria-hidden className="pointer-events-none absolute size-0">
      <defs>
        {marks.map(([id, fill]) => (
          <marker
            key={id}
            id={id}
            viewBox="0 0 10 10"
            refX="8.5"
            refY="5"
            markerWidth="9"
            markerHeight="9"
            markerUnits="userSpaceOnUse"
            orient="auto-start-reverse"
          >
            <path d="M1.5 1.5 L8.5 5 L1.5 8.5 Q3.2 5 1.5 1.5 Z" style={{ fill }} />
          </marker>
        ))}
      </defs>
    </svg>
  )
}

const StageNode = memo(function StageNode({ data }: NodeProps<StageNodeType>) {
  const m = data.model
  const { stage } = m
  const action = stage.action ? formatAction(stage.action) : null
  const treeLabel = formatTree(stage.tree)
  const isUser = stage.role === 'user'
  const stripeColor = m.isCurrent
    ? 'var(--fg-accent)'
    : action
      ? 'var(--project-plum)'
      : isUser
        ? 'var(--status-success-fg)'
        : stage.verdict
          ? 'var(--status-warning-fg)'
          : 'var(--status-info-fg)'

  const ActionIcon = stage.action?.kind === 'worktree' ? FolderGit2 : stage.action?.kind === 'cleanup' ? Trash2 : Terminal

  return (
    <>
      <Handles />
      <div
        data-stage-id={stage.id}
        data-current-stage={m.isCurrent ? 'true' : undefined}
        className={cn(
          'relative flex flex-col overflow-hidden rounded-[10px] border bg-layer-1 py-2 pr-2.5 pl-3.5 text-left shadow-xs',
          m.isCurrent ? 'border-fg-accent ring-2 ring-fg-accent/30' : 'border-border-subtle',
        )}
        style={{ width: m.w, height: m.h }}
      >
        <span aria-hidden className="absolute inset-y-0 left-0 w-1" style={{ background: stripeColor }} />
        <div className="flex items-center gap-1.5">
          <span className="min-w-0 flex-1 truncate font-mono text-[13px] font-semibold text-foreground">{stage.id}</span>
          {m.isStart && (
            <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-layer-2 px-1.5 text-[10px] leading-4 font-medium text-fg-secondary">
              <Play className="size-2.5" aria-hidden />
              start
            </span>
          )}
          {m.isCurrent && (
            <span className="shrink-0 rounded-full bg-fg-accent px-1.5 text-[10px] leading-4 font-medium text-fg-inverse">
              current
            </span>
          )}
        </div>

        <div className="mt-1 flex flex-wrap items-center gap-1 text-[11px] leading-4 text-fg-secondary">
          {stage.role && (
            <span className="inline-flex items-center gap-1 rounded border border-border-subtle bg-background px-1.5 font-medium text-foreground">
              <UserRound className="size-2.5 text-fg-tertiary" aria-hidden />
              {stage.role}
            </span>
          )}
          {stage.verdict && (
            <span className="inline-flex items-center gap-0.5 rounded border border-warning/40 bg-warning-bg px-1.5 text-warning">
              <Gavel className="size-2.5" aria-hidden />
              verdict
            </span>
          )}
          {action && (
            <span className="inline-flex max-w-full items-center gap-1 rounded border border-border-subtle bg-background px-1.5 font-mono text-[10.5px] text-foreground">
              <ActionIcon className="size-2.5 shrink-0 text-fg-tertiary" aria-hidden />
              <span className="truncate">{action.kind}</span>
            </span>
          )}
          {stage.tools_profile && (
            <span className="inline-flex items-center gap-0.5 rounded bg-layer-2 px-1.5 text-[10.5px] text-fg-secondary" title={`tools_profile: ${stage.tools_profile}`}>
              <Shield className="size-2.5" aria-hidden />
              {stage.tools_profile}
            </span>
          )}
          {treeLabel && (
            <span className="inline-flex items-center gap-0.5 rounded bg-layer-2 px-1.5 text-[10.5px] text-fg-secondary">
              <Wrench className="size-2.5" aria-hidden />
              {treeLabel}
            </span>
          )}
        </div>

        <div className="mt-auto flex items-center justify-between gap-2 pt-1 text-[11px] leading-4">
          {action ? (
            <span className="min-w-0 flex-1 truncate font-mono text-fg-tertiary" title={action.summary}>
              {action.summary}
            </span>
          ) : stage.brief ? (
            <span className="min-w-0 flex-1 truncate text-fg-tertiary" title={stage.brief}>
              {stage.brief}
            </span>
          ) : (
            <span className="min-w-0 flex-1 truncate text-fg-tertiary">{stage.role ? `role ${stage.role}` : ''}</span>
          )}
          {m.holder && (
            <span
              data-stage-holder={m.holder}
              className="shrink-0 rounded-full border border-border-subtle bg-background px-1.5 font-medium text-foreground"
              title={`Holder: ${m.holder}`}
            >
              {m.holder}
            </span>
          )}
        </div>
      </div>
    </>
  )
})

const TerminalNode = memo(function TerminalNode({ data }: NodeProps<TerminalNodeType>) {
  const m = data.model
  const isEnd = m.target === 'end'
  const isManager = m.target === 'manager'
  return (
    <>
      <Handles />
      <div
        data-stage-id={m.id}
        data-current-stage={m.isCurrent ? 'true' : undefined}
        className={cn(
          'flex items-center justify-center gap-1.5 rounded-full border px-3 text-xs font-semibold shadow-xs',
          isEnd && 'border-success/50 bg-success-bg text-success',
          isManager && 'border-warning/50 bg-warning-bg text-warning',
          !isEnd && !isManager && 'border-border-strong bg-layer-1 text-foreground',
          m.isCurrent && 'ring-2 ring-fg-accent/40',
        )}
        style={{ width: m.w, height: m.h }}
      >
        {isEnd && <CheckCircle2 className="size-3.5 shrink-0" aria-hidden />}
        <span className="truncate font-mono">{m.label}</span>
        {m.holder && <span className="truncate font-sans text-[11px] font-normal opacity-80">({m.holder})</span>}
      </div>
    </>
  )
})

function roundedPath(pts: readonly Point[], r = 10): string {
  const [first, ...rest] = pts
  if (!first) return ''
  let d = `M ${first.x} ${first.y}`
  for (let i = 0; i < rest.length; i++) {
    const cur = rest[i]!
    const prev = pts[i]!
    const next = rest[i + 1]
    if (!next) {
      d += ` L ${cur.x} ${cur.y}`
      break
    }
    const inLen = Math.hypot(cur.x - prev.x, cur.y - prev.y)
    const outLen = Math.hypot(next.x - cur.x, next.y - cur.y)
    const k = Math.min(r, inLen / 2, outLen / 2)
    const a = { x: cur.x - ((cur.x - prev.x) / (inLen || 1)) * k, y: cur.y - ((cur.y - prev.y) / (inLen || 1)) * k }
    const b = { x: cur.x + ((next.x - cur.x) / (outLen || 1)) * k, y: cur.y + ((next.y - cur.y) / (outLen || 1)) * k }
    d += ` L ${a.x} ${a.y} Q ${cur.x} ${cur.y} ${b.x} ${b.y}`
  }
  return d
}

const TransitionEdge = memo(function TransitionEdge(props: EdgeProps<DiagramEdgeType>) {
  const m = props.data?.model
  const route = props.data?.route
  let path: string
  let lx: number
  let ly: number

  if (route && route.length >= 2) {
    path = roundedPath(route)
    const mid = route[Math.floor(route.length / 2)]!
    const prev = route[Math.max(0, Math.floor(route.length / 2) - 1)]!
    lx = (mid.x + prev.x) / 2
    ly = (mid.y + prev.y) / 2
  } else {
    ;[path, lx, ly] = getSmoothStepPath({ ...props, borderRadius: 12, offset: 18 })
  }

  const isBack = m?.isBackEdge ?? false
  const isManager = m?.isManagerEdge ?? false
  const visited = m?.visited ?? false

  const stroke = visited
    ? 'var(--status-success-fg)'
    : isManager
      ? 'var(--status-warning-fg)'
      : isBack
        ? 'var(--fg-accent)'
        : 'var(--fg-tertiary)'
  const marker = visited
    ? ARROW.visited
    : isManager
      ? ARROW.manager
      : isBack
        ? ARROW.back
        : ARROW.forward
  const dash = isBack ? '6 4' : isManager ? '3 4' : undefined

  return (
    <>
      <BaseEdge
        id={props.id}
        path={path}
        interactionWidth={0}
        markerEnd={`url(#${marker})`}
        style={{ stroke, strokeWidth: visited ? 2 : 1.5, strokeDasharray: dash, strokeLinecap: 'round', strokeLinejoin: 'round' }}
      />
      {m?.label && (
        <EdgeLabelRenderer>
          <div
            data-edge-key={m.edgeKey}
            className={cn(
              'nodrag nopan pointer-events-none absolute rounded-full border bg-background px-1.5 font-mono text-[10.5px] leading-4 whitespace-nowrap',
              visited
                ? 'border-success/50 text-success font-medium'
                : isManager
                  ? 'border-warning/40 text-warning'
                  : isBack
                    ? 'border-fg-accent/40 text-fg-accent'
                    : 'border-border-subtle text-fg-secondary',
            )}
            style={{ transform: `translate(-50%, -50%) translate(${lx}px, ${ly}px)` }}
          >
            {m.label}
          </div>
        </EdgeLabelRenderer>
      )}
    </>
  )
})

const buildNodeTypes = () => ({ stage: StageNode, terminal: TerminalNode })
let nodeTypesCache: ReturnType<typeof buildNodeTypes> | undefined
const nodeTypesFn = () => (nodeTypesCache ??= buildNodeTypes())

const buildEdgeTypes = () => ({ transition: TransitionEdge })
let edgeTypesCache: ReturnType<typeof buildEdgeTypes> | undefined
const edgeTypesFn = () => (edgeTypesCache ??= buildEdgeTypes())

const subscribeTheme = (cb: () => void) => {
  const o = new MutationObserver(cb)
  o.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] })
  return () => o.disconnect()
}

type Drawn = { hash: string; layout: Layout; elk: boolean }

function useExecutionLayout(model: ExecutionGraphModel): Drawn {
  const [drawn, setDrawn] = useState<Drawn>(() => {
    const cached = elkPeek<Layout>(model.hash)
    if (cached) return { hash: model.hash, layout: cached, elk: true }
    return { hash: model.hash, layout: gridExecutionLayout(model), elk: false }
  })
  const latest = useRef(model)
  latest.current = model

  useEffect(() => {
    let live = true
    const m = latest.current
    if (m.nodes.length === 0) return
    const cached = elkPeek<Layout>(m.hash)
    if (cached) {
      setDrawn({ hash: m.hash, layout: cached, elk: true })
      return
    }
    setDrawn({ hash: m.hash, layout: gridExecutionLayout(m), elk: false })
    void elkLayout(m.hash, () => toElkGraph(m), flattenElk)
      .then((layout) => {
        if (live) setDrawn({ hash: m.hash, layout, elk: true })
      })
      .catch(() => {
        // Keep the deterministic left-to-right grid fallback.
      })
    return () => {
      live = false
    }
  }, [model.hash])

  return drawn
}

export interface GraphDiagramProps {
  spec: GraphSpec
  runtime?: GraphRuntimeOverlay
  compact?: boolean
  className?: string
}

function FlowCanvas({ spec, runtime, compact = false }: Omit<GraphDiagramProps, 'className'>) {
  const rf = useReactFlow()
  const dark = useSyncExternalStore(subscribeTheme, () => document.documentElement.classList.contains('dark'))
  const model = useMemo(() => buildExecutionGraphModel(spec, runtime, compact), [spec, runtime, compact])
  const drawn = useExecutionLayout(model)

  const pos = useMemo(() => new Map(drawn.layout.nodes.map((n) => [n.id, n])), [drawn])
  const routes = useMemo(() => {
    if (!drawn.elk || drawn.hash !== model.hash) return null
    return new Map(
      drawn.layout.edges.map((e) => [
        e.index,
        e.sections[0] ? [e.sections[0].start, ...e.sections[0].bends, e.sections[0].end] : null,
      ]),
    )
  }, [drawn, model.hash])

  const nodes = useMemo<(StageNodeType | TerminalNodeType)[]>(
    () =>
      model.nodes.flatMap((n): (StageNodeType | TerminalNodeType)[] => {
        const at = pos.get(n.id)
        if (!at) return []
        const position = { x: at.x, y: at.y }
        if (n.kind === 'stage') {
          return [{ id: n.id, type: 'stage', position, data: { model: n }, draggable: false, selectable: false, connectable: false, ariaLabel: `Stage ${n.id}` }]
        }
        return [{ id: n.id, type: 'terminal', position, data: { model: n }, draggable: false, selectable: false, connectable: false, ariaLabel: n.label }]
      }),
    [model, pos],
  )

  const edges = useMemo<DiagramEdgeType[]>(
    () =>
      model.edges.flatMap((e, i): DiagramEdgeType[] => {
        if (!pos.has(e.source) || !pos.has(e.target)) return []
        return [
          {
            id: `${e.id}@${drawn.hash}`,
            type: 'transition',
            source: e.source,
            target: e.target,
            sourceHandle: e.isBackEdge ? 'b-out' : 'r',
            targetHandle: e.isBackEdge ? 'b-in' : 'l',
            selectable: false,
            focusable: false,
            zIndex: e.visited ? 2 : e.isBackEdge ? 1 : 0,
            data: { model: e, route: routes?.get(i) ?? null },
          },
        ]
      }),
    [model, pos, routes, drawn.hash],
  )

  const box = useRef<HTMLDivElement>(null)
  const fit = () => {
    const el = box.current
    if (!el || el.clientWidth === 0 || el.clientHeight === 0) return
    void rf.fitView({ padding: 0.14, maxZoom: 1, minZoom: 0.2, duration: 0 })
  }
  const fitRef = useRef(fit)
  fitRef.current = fit

  useEffect(() => {
    const frame = requestAnimationFrame(() => fitRef.current())
    return () => cancelAnimationFrame(frame)
  }, [drawn.hash, drawn.elk])

  useEffect(() => {
    const el = box.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(() => fitRef.current())
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  return (
    <div ref={box} className="size-full" data-pinch-zoom="exempt">
      <ReactFlow
        nodes={nodes}
        edges={edges}
        nodeTypes={nodeTypesFn()}
        edgeTypes={edgeTypesFn()}
        nodesDraggable={false}
        nodesConnectable={false}
        elementsSelectable={false}
        zoomOnScroll={false}
        preventScrolling={false}
        minZoom={0.2}
        maxZoom={1.5}
        forceColorMode={dark ? 'dark' : 'light'}
        onInit={() => fitRef.current()}
      >
        <EdgeMarkers />
        <Background variant={BackgroundVariant.Dots} gap={24} size={1.25} color="color-mix(in oklab, var(--fg-tertiary) 32%, transparent)" />
        <Controls showInteractive={false} showFitView={false} position="top-left">
          <ControlButton onClick={() => fit()} aria-label="Fit graph" title="Fit graph">
            <Scan />
          </ControlButton>
        </Controls>
      </ReactFlow>
    </div>
  )
}

/**
 * Execution graph diagram (243 D18): `@xyflow/react` + ELK `RIGHT` layout with stage cards, transition labels,
 * back-edge limits, and optional task runtime highlighting (current stage, visited round counts, stage holders).
 */
export function GraphDiagram({ spec, runtime, compact = false, className }: GraphDiagramProps) {
  if (spec.stages.length === 0) {
    return (
      <div
        data-slot="graph-diagram-empty"
        className={cn(
          'flex items-center justify-center rounded-lg border border-dashed border-border-subtle bg-layer-1 px-4 py-8 text-center text-sm text-fg-secondary',
          className,
        )}
      >
        Freeform routing — no fixed stages. Tasks move freely between states.
      </div>
    )
  }

  return (
    <div
      data-slot="graph-diagram"
      data-graph-name={spec.name}
      className={cn(
        'relative w-full overflow-hidden rounded-lg border border-border-subtle bg-background',
        compact ? 'h-[260px]' : 'h-[340px]',
        className,
      )}
    >
      <ReactFlowProvider>
        <FlowCanvas spec={spec} runtime={runtime} compact={compact} />
      </ReactFlowProvider>
    </div>
  )
}
