import { type Components, defineRegistry } from '@json-render/react'
import {
  ArrowDown,
  ArrowRight,
  ArrowUp,
  CircleCheck,
  CircleHelp,
  CircleX,
  Copy,
  File,
  Flag,
  Folder,
  Info,
  Lightbulb,
  Pause,
  Play,
  RefreshCw,
  Square,
  SquareCheck,
  TriangleAlert,
} from 'lucide-react'
import { Children, type ComponentProps, isValidElement, lazy, type ReactNode, Suspense } from 'react'
import { copyText, copyToClipboard } from '@/lib/code-copy'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Separator } from '@/components/ui/separator'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { deckControlAvailability } from '@/components/decks/types'
import { notify } from '@/lib/notify'
import { useSnapshot } from '@/lib/snapshot-mode'
import { disclosureKey, useToolRuns } from '@/lib/tool-runs'
import { cn } from '@/lib/utils'
import { catalog } from './catalog'
import { useDeckInteractContext } from './deck-context'
import { Excerpt } from './Excerpt'
import { BarChartView } from './diagrams/BarChart'
import { EntitiesView } from './diagrams/Entities'
import { FishboneView } from './diagrams/Fishbone'
import { FunnelView } from './diagrams/Funnel'
import { GanttView } from './diagrams/Gantt'
import { GraphDeltaView } from './diagrams/GraphDelta'
import { Heatmap } from './diagrams/Heatmap'
import { JourneyView } from './diagrams/Journey'
import { Kanban } from './diagrams/Kanban'
import { LayersView } from './diagrams/Layers'
import { LineChartView } from './diagrams/LineChart'
import { LoopView } from './diagrams/Loop'
import { QuadrantView } from './diagrams/Quadrant'
import { RadarChartView } from './diagrams/RadarChart'
import { SankeyView } from './diagrams/Sankey'
import { ScatterChartView } from './diagrams/ScatterChart'
import { StateMachineView } from './diagrams/StateMachine'
import { SwimlaneView } from './diagrams/Swimlane'
import { TimelineAxisView } from './diagrams/TimelineAxis'
import { TreeDiagramView } from './diagrams/TreeDiagram'
import { TreemapView } from './diagrams/Treemap'
import { VennView } from './diagrams/Venn'
import { WaterfallView } from './diagrams/Waterfall'
import { GraphView } from './Graph'
import { SequenceView } from './Sequence'
import { Tag } from './Tag'
import { useDisclosed, useScopeKey, useScopedDisclosure } from '../disclosure'
import type { ViewPreset } from '@/components/model3d/camera'
import { sceneSummaryLine, validateScene3dSpec } from '../Model3dFence'

const LazyModel3DView = lazy(() =>
  import('@/components/model3d/Model3DView').then((m) => ({ default: m.Model3DView })),
)
const LazyScene3DView = lazy(() => import('@/components/model3d/Scene3DView'))

// Every string is a React text node — no `dangerouslySetInnerHTML` (design 30 §11). Text, lists and headings are
// `div`s with ARIA roles because the Streamdown wrapper styles `p`/`li`/`h1-h4` descendants for prose.
// 171F B13: what a reader opens or picks (tree branches, accordion items, the tab, a loaded picture) lives in the
// disclosure store under the fence's scope, keyed by the element's own content (json-render passes no element key).

// A remote `src` is a fetch the model chose (design 30 §11: a block is a sink if a component carries bytes out), so it
// loads only on the reader's click; an inline `data:image/` has nothing to leak and shows at once.
function Picture({ src, alt, caption }: { src: string; alt: string; caption?: string }) {
  const [shown, setShown] = useScopedDisclosure(`picture|${src}`, src.toLowerCase().startsWith('data:image/'))
  return (
    <figure className="flex flex-col items-start gap-1 text-sm">
      {shown ? (
        <img src={src} alt={alt} loading="lazy" className="max-h-72 rounded-lg object-contain" />
      ) : (
        <Button variant="outline" size="sm" onClick={() => setShown(true)} title={src}>
          Load image · {alt}
        </Button>
      )}
      {caption && <figcaption className="text-xs text-fg-tertiary">{caption}</figcaption>}
    </figure>
  )
}

const GAP: Record<string, string> = { none: 'gap-0', sm: 'gap-1', md: 'gap-3', lg: 'gap-6' }
const COLUMNS: Record<number, string> = {
  1: 'grid-cols-1',
  2: 'grid-cols-2',
  3: 'grid-cols-3',
  4: 'grid-cols-4',
  5: 'grid-cols-5',
  6: 'grid-cols-6',
}
const HEADING: Record<number, string> = { 1: 'text-2xl', 2: 'text-xl', 3: 'text-lg', 4: 'text-base' }
const TEXT: Record<string, string> = {
  body: '',
  muted: 'text-fg-secondary',
  caption: 'text-xs text-fg-tertiary',
  lead: 'text-lg',
  code: 'font-mono text-xs',
}
const TONE: Record<string, { className: string; Icon: typeof Info }> = {
  info: { className: 'border-info-border bg-info-bg text-info', Icon: Info },
  success: { className: 'border-success-border bg-success-bg text-success', Icon: CircleCheck },
  warning: { className: 'border-warning-border bg-warning-bg text-warning', Icon: TriangleAlert },
  error: { className: 'border-danger-border bg-danger-bg text-danger', Icon: CircleX },
}
const TREND: Record<string, { className: string; Icon: typeof ArrowUp }> = {
  up: { className: 'text-success', Icon: ArrowUp },
  down: { className: 'text-danger', Icon: ArrowDown },
  flat: { className: 'text-fg-tertiary', Icon: ArrowRight },
}
const DOT: Record<string, string> = {
  done: 'bg-fg-accent border-fg-accent',
  active: 'border-fg-accent ring-2 ring-fg-accent/30',
  pending: 'border-border-strong',
}
const CALLOUT: Record<string, typeof Info> = { note: Info, tip: Lightbulb, question: CircleHelp, important: Flag }

/** Inline polyline over `values` in a 100×24 box; a flat run is a mid-height line. */
function Spark({ values, className }: { values: number[]; className?: string }) {
  if (!values.length) return null
  const lo = Math.min(...values)
  const hi = Math.max(...values)
  const step = values.length > 1 ? 100 / (values.length - 1) : 0
  const points = values.map((v, i) => `${(i * step).toFixed(1)},${(hi === lo ? 12 : 2 + (1 - (v - lo) / (hi - lo)) * 20).toFixed(1)}`).join(' ')
  return (
    <svg viewBox="0 0 100 24" preserveAspectRatio="none" className={cn('h-6 w-24 shrink-0 stroke-current text-fg-accent', className)} aria-hidden>
      <polyline points={points} fill="none" strokeWidth={1.5} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
    </svg>
  )
}

type TreeNode = { label: string; detail?: string; children: TreeNode[] }
/** Nesting from the `depth` of consecutive items; a depth jumping past its parent clamps to the deepest open level. */
function nest(items: { label: string; depth?: number; detail?: string }[]): TreeNode[] {
  const roots: TreeNode[] = []
  const open: TreeNode[] = []
  for (const it of items) {
    const node: TreeNode = { label: it.label, detail: it.detail, children: [] }
    const d = Math.min(it.depth ?? 0, open.length)
    open.length = d
    ;(d === 0 ? roots : open[d - 1]!.children).push(node)
    open.push(node)
  }
  return roots
}
/** `path`: the labels and positions above, so a branch keeps its key while later items stream in. */
function TreeRows({ nodes, path = '' }: { nodes: TreeNode[]; path?: string }) {
  return nodes.map((n, i) =>
    n.children.length ? (
      <TreeBranch key={i} node={n} path={`${path}/${i}:${n.label}`} />
    ) : (
      <div key={i} className="flex items-center gap-1.5 pl-5">
        <span>{n.label}</span>
        {n.detail && <span className="text-xs text-fg-tertiary">{n.detail}</span>}
      </div>
    ),
  )
}
function TreeBranch({ node: n, path }: { node: TreeNode; path: string }) {
  const [open, setOpen] = useScopedDisclosure(`tree|${path}`, true)
  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <CollapsibleTrigger className="flex w-full items-center gap-1.5 text-left [&[data-state=open]>svg]:rotate-90">
        <ArrowRight className="size-3.5 shrink-0 text-fg-tertiary transition-transform" aria-hidden />
        <span className="font-medium">{n.label}</span>
        {n.detail && <span className="text-xs text-fg-tertiary">{n.detail}</span>}
      </CollapsibleTrigger>
      <CollapsibleContent className="ml-1.5 border-l border-border-subtle pl-4">
        <TreeRows nodes={n.children} path={path} />
      </CollapsibleContent>
    </Collapsible>
  )
}

/** The picked tab is one disclosure per tab (the first open one wins; the first tab while none is). */
function SurfaceTabs({ labels, children }: { labels: string[]; children?: ReactNode }) {
  const key = useScopeKey(`tabs|${labels.join('|')}`)
  const active = useDisclosed((open) => labels.findIndex((_, i) => open[disclosureKey(key, i)]))
  const pick = (value: string) => {
    const { setDisclosed } = useToolRuns.getState()
    if (active >= 0) setDisclosed(disclosureKey(key, active), false)
    setDisclosed(disclosureKey(key, value), true)
  }
  return (
    <Tabs value={String(Math.max(active, 0))} onValueChange={pick}>
      <TabsList>
        {labels.map((l, i) => (
          <TabsTrigger key={i} value={String(i)}>
            {l}
          </TabsTrigger>
        ))}
      </TabsList>
      {labels.map((_, i) => (
        <TabsContent key={i} value={String(i)}>
          {Children.toArray(children)[i]}
        </TabsContent>
      ))}
    </Tabs>
  )
}

/** One accordion item, open until the reader closes it. */
function AccordionItem({ title, index, children }: { title: string; index: number; children: ReactNode }) {
  const [open, setOpen] = useScopedDisclosure(`accordion|${index}|${title}`, true)
  return (
    <Collapsible open={open} onOpenChange={setOpen} className="group/acc py-2">
      <CollapsibleTrigger className="flex w-full items-center gap-2 text-left text-sm font-medium">
        <ArrowRight className="size-3.5 shrink-0 text-fg-tertiary transition-transform group-data-[state=open]/acc:rotate-90" aria-hidden />
        {title}
      </CollapsibleTrigger>
      <CollapsibleContent className="pt-2 pl-5.5">{children}</CollapsibleContent>
    </Collapsible>
  )
}

/** One `Diff` column: heading over line rows; a row differing from the other side's same row is marked. */
function DiffSide({ heading, lines, other, mark }: { heading: string; lines: string[]; other: string[]; mark: string }) {
  return (
    <div className="min-w-0">
      <div className="mb-1 text-xs text-fg-tertiary">{heading}</div>
      <pre className="overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5">
        {lines.map((l, i) => (
          <div key={i} className={cn('min-h-5', l !== other[i] && mark)}>
            {l}
          </div>
        ))}
      </pre>
    </div>
  )
}

function Metric({ label, value, trend, delta, spark }: { label: string; value: string; trend?: string; delta?: string; spark?: number[] }) {
  const t = trend ? TREND[trend] : undefined
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <div className="truncate text-xs text-fg-tertiary">{label}</div>
      <div className="flex items-baseline gap-1.5">
        <span className="text-2xl font-semibold tabular-nums">{value}</span>
        {t && <t.Icon className={cn('size-4 shrink-0 self-center', t.className)} aria-label={trend} />}
        {delta && <span className="text-xs text-fg-secondary">{delta}</span>}
        {spark && <Spark values={spark} className="self-center" />}
      </div>
    </div>
  )
}

/** Resets the transcript's inherited `wrap-anywhere` (Transcript.tsx) so a table column is never narrower than its longest word. */
export const NO_MID_WORD_BREAK = 'break-normal wrap-normal hyphens-none'
const MAX_CELL_CH = 48
/** Table cell wrapping: a short or single-token value never wraps; a token wider than the column may break anywhere; prose wraps at words. */
export function cellClass(text: string): string {
  const tokens = text.split(/\s+/)
  if (tokens.some((t) => t.length > MAX_CELL_CH)) return 'wrap-anywhere'
  if (tokens.length === 1 || text.length <= 16) return 'whitespace-nowrap'
  return ''
}

/** The text of a rendered cell (markdown inlines like `**b**` or `code` are elements around strings). */
function textOf(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textOf).join('')
  if (isValidElement<{ children?: ReactNode }>(node)) return textOf(node.props.children)
  return ''
}

/** A table cell that wraps at words only, shared by the json-render `Table` and the chat's markdown `td`.
 * Engines ignore `max-width` on a `td`, so the column cap lives on a block inside it. */
export function Td({ className, children, ...rest }: ComponentProps<'td'>) {
  return (
    <td {...rest} className={cn(className, NO_MID_WORD_BREAK, cellClass(textOf(children)))}>
      <div className="min-w-[6ch] max-w-[48ch]">{children}</div>
    </td>
  )
}

/** streamdown's `components.td` (MessageAssistant): its default classes and `data-streamdown` marker on `Td`. */
export function MarkdownTd({ node: _node, className, ...props }: ComponentProps<'td'> & { node?: unknown }) {
  return <Td className={cn('px-4 py-2 text-sm', className)} data-streamdown="table-cell" {...props} />
}

const components: Components<typeof catalog> = {
  Card: ({ props, children }) => (
    <div className="flex flex-col gap-3 rounded-xl border border-border-subtle bg-layer-1 p-4">
      {(props.title || props.description) && (
        <div className="flex flex-col gap-0.5">
          {props.title && <div className="font-semibold">{props.title}</div>}
          {props.description && <div className="text-sm text-fg-secondary">{props.description}</div>}
        </div>
      )}
      {children}
    </div>
  ),
  Stack: ({ props, children }) => (
    <div className={cn('flex', props.direction === 'horizontal' ? 'flex-row flex-wrap' : 'flex-col', GAP[props.gap ?? 'md'])}>
      {children}
    </div>
  ),
  Grid: ({ props, children }) => <div className={cn('grid gap-3', COLUMNS[props.columns])}>{children}</div>,
  Separator: () => <Separator />,
  Heading: ({ props }) => (
    <div role="heading" aria-level={props.level ?? 2} className={cn('font-semibold', HEADING[props.level ?? 2])}>
      {props.text}
    </div>
  ),
  Text: ({ props }) => <div className={cn('text-sm whitespace-pre-wrap', TEXT[props.variant ?? 'body'])}>{props.text}</div>,
  Badge: ({ props }) => <Tag {...props} />,
  Alert: ({ props }) => {
    const { className, Icon } = TONE[props.type ?? 'info']!
    return (
      <div role="alert" className={cn('flex gap-2 rounded-xl border px-4 py-3 text-sm', className)}>
        <Icon className="mt-0.5 size-4 shrink-0" aria-hidden />
        <div className="flex min-w-0 flex-col gap-0.5">
          {props.title && <div className="font-medium">{props.title}</div>}
          <div className="whitespace-pre-wrap text-foreground">{props.message}</div>
        </div>
      </div>
    )
  },
  Table: ({ props }) => (
    <div className="max-w-full overflow-x-auto [scrollbar-width:thin]">
      <table className="w-max min-w-full table-auto text-sm">
        <thead>
          <tr className="border-b border-border-subtle text-left text-fg-secondary">
            {props.columns.map((c, i) => (
              <th key={i} className={cn('px-2 py-1.5 font-semibold whitespace-nowrap', NO_MID_WORD_BREAK)}>
                {c}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {props.rows.map((row, i) => (
            <tr key={i} className="border-b border-border-subtle last:border-0">
              {row.map((cell, j) => (
                <Td key={j} className="px-2 py-1.5 align-top">
                  {cell}
                </Td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  ),
  KeyValueList: ({ props }) => (
    <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 text-sm">
      {props.items.map((it, i) => (
        // Positional rows; a key can legitimately repeat.
        <div key={i} className="contents">
          <dt className="text-fg-secondary">{it.key}</dt>
          <dd className="min-w-0 wrap-anywhere">{it.value}</dd>
        </div>
      ))}
    </dl>
  ),
  Metric: ({ props }) => <Metric {...props} />,
  MetricGrid: ({ props }) => (
    <div className="grid grid-cols-2 gap-4 sm:grid-cols-3">
      {props.items.map((m, i) => (
        <Metric key={i} {...m} />
      ))}
    </div>
  ),
  Progress: ({ props }) => {
    const max = props.max ?? 100
    const pct = max > 0 ? Math.min(100, Math.max(0, (props.value / max) * 100)) : 0
    return (
      <div className="flex flex-col gap-1 text-sm">
        {props.label && (
          <div className="flex justify-between text-fg-secondary">
            <span>{props.label}</span>
            <span className="tabular-nums">{Math.round(pct)}%</span>
          </div>
        )}
        <div role="progressbar" aria-valuenow={props.value} aria-valuemin={0} aria-valuemax={max} className="h-2 overflow-hidden rounded-full bg-layer-2">
          <div className="h-full rounded-full bg-fg-accent" style={{ width: `${pct}%` }} />
        </div>
      </div>
    )
  },
  Bars: ({ props }) => {
    const max = props.max ?? Math.max(1, ...props.items.map((it) => it.value))
    return (
      <div className="flex flex-col gap-1.5 text-sm">
        {props.items.map((it, i) => (
          <div key={i} className="grid grid-cols-[minmax(4rem,max-content)_1fr_max-content] items-center gap-2">
            <span className="truncate text-fg-secondary">{it.label}</span>
            <div className="h-2 rounded-full bg-layer-2">
              <div className="h-full rounded-full bg-fg-accent" style={{ width: `${max > 0 ? Math.min(100, Math.max(0, (it.value / max) * 100)) : 0}%` }} />
            </div>
            <span className="tabular-nums">{it.value}</span>
          </div>
        ))}
      </div>
    )
  },
  // 123 §4.1: `scale: time` draws the axis renderer (W2's `TimelineAxis.tsx`); the default `list` keeps this HTML form.
  Timeline: ({ props }) => {
    if (props.scale === 'time') return <TimelineAxisView props={props} />
    return (
    <div role="list" className="flex flex-col text-sm">
      {props.items.map((it, i) => (
        <div key={i} role="listitem" className="flex gap-3">
          <div className="flex flex-col items-center">
            <div className={cn('mt-1.5 size-2.5 shrink-0 rounded-full border-2', DOT[it.state ?? 'pending'])} />
            {i < props.items.length - 1 && <div className="my-1 w-px flex-1 bg-border-subtle" />}
          </div>
          <div className="flex min-w-0 flex-col pb-3">
            <div className="text-xs text-fg-tertiary">{it.when}</div>
            <div className={cn('font-medium', it.state === 'pending' && 'text-fg-secondary')}>{it.title}</div>
            {it.detail && <div className="text-fg-secondary">{it.detail}</div>}
          </div>
        </div>
      ))}
    </div>
  )
  },
  Checklist: ({ props }) => (
    <div role="list" className="flex flex-col gap-1 text-sm">
      {props.items.map((it, i) => (
        <div key={i} role="listitem" className="flex items-start gap-2">
          {it.done ? (
            <SquareCheck className="mt-0.5 size-4 shrink-0 text-success" aria-label="done" />
          ) : (
            <Square className="mt-0.5 size-4 shrink-0 text-fg-tertiary" aria-label="to do" />
          )}
          <span className={cn(it.done && 'text-fg-secondary line-through')}>{it.text}</span>
        </div>
      ))}
    </div>
  ),
  Tabs: ({ props, children }) => <SurfaceTabs labels={props.labels}>{children}</SurfaceTabs>,
  Accordion: ({ props, children }) => (
    <div className="flex flex-col divide-y divide-border-subtle">
      {props.titles.map((t, i) => (
        <AccordionItem key={i} title={t} index={i}>
          {Children.toArray(children)[i]}
        </AccordionItem>
      ))}
    </div>
  ),
  // 65: the one component with a renderer of ours; `loading` = the fence is still streaming (dangling edges dropped).
  Graph: ({ props, loading }) => <GraphView props={props} loading={loading} />,
  // 71 §2.4: actors and addressable steps; `ref` is inert here (no board, no root) and surfaces only as `aria-description`.
  Sequence: ({ props }) => <SequenceView props={props} />,
  Steps: ({ props }) => (
    <div role="list" className="flex flex-col gap-2 text-sm">
      {props.items.map((it, i) => (
        <div key={i} role="listitem" className="flex gap-3">
          <span className="flex size-6 shrink-0 items-center justify-center rounded-full bg-fg-accent text-xs font-semibold text-primary-foreground tabular-nums">{i + 1}</span>
          <div className="flex min-w-0 flex-col pt-0.5">
            <div className="font-medium">{it.title}</div>
            {it.detail && <div className="text-fg-secondary">{it.detail}</div>}
          </div>
        </div>
      ))}
    </div>
  ),
  Callout: ({ props }) => {
    const v = props.variant ?? 'note'
    const Icon = CALLOUT[v]!
    return (
      <div className="flex gap-2 border-l-2 border-fg-accent pl-3 text-sm">
        <Icon className="mt-0.5 size-4 shrink-0 text-fg-accent" aria-label={v} />
        <div className="flex min-w-0 flex-col gap-0.5">
          {props.title && <div className="font-medium">{props.title}</div>}
          <div className="whitespace-pre-wrap">{props.text}</div>
        </div>
      </div>
    )
  },
  Code: ({ props }) => {
    // 164: no copy button in a channel picture (the registry wrapper renders this as a component, so the hook is legal).
    const snap = useSnapshot()
    return (
      <div className="flex flex-col rounded-lg bg-layer-2 text-sm">
        <div className="flex items-center justify-between gap-2 pt-1 pr-1 pl-3 text-xs text-fg-tertiary">
          <span className="truncate">{props.title}</span>
          <span className="flex items-center gap-1">
            {props.lang && <span className="font-mono">{props.lang}</span>}
            {!snap && (
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Copy code"
                onClick={() => void copyToClipboard(copyText(props.lang ?? '', props.text))}
              >
                <Copy />
              </Button>
            )}
          </span>
        </div>
        <pre className="overflow-auto p-3 pt-0 font-mono text-xs leading-5">{props.text}</pre>
      </div>
    )
  },
  Diff: ({ props }) => {
    // ponytail: positional line compare, so one inserted line marks every line after it; a real diff (LCS) if that grates.
    const before = props.before.split('\n')
    const after = props.after.split('\n')
    return (
      <div className="grid grid-cols-2 gap-3 text-sm">
        <DiffSide heading={props.from ?? 'Before'} lines={before} other={after} mark="bg-danger-bg" />
        <DiffSide heading={props.to ?? 'After'} lines={after} other={before} mark="bg-success-bg" />
      </div>
    )
  },
  // 71 §2.5: real code pinned to `path:start`; renders in chat and artifacts too, so the board reader reuses it as the code window.
  Excerpt: ({ props }) => <Excerpt {...props} />,
  // 123 §4.1: `layout: nodes|org|nested` draws the diagram renderer (W1's `TreeDiagram.tsx`); `list` (default) stays HTML.
  Tree: ({ props }) =>
    props.layout && props.layout !== 'list' ? (
      <TreeDiagramView props={props} />
    ) : (
      <div className="flex flex-col gap-0.5 text-sm">
        <TreeRows nodes={nest(props.items)} />
      </div>
    ),
  Glossary: ({ props }) => (
    <dl className="flex flex-col gap-2 text-sm">
      {props.items.map((it, i) => (
        <div key={i}>
          <dt className="font-medium">{it.term}</dt>
          <dd className="text-fg-secondary">{it.text}</dd>
        </div>
      ))}
    </dl>
  ),
  Quote: ({ props }) => (
    <blockquote className="border-l-2 border-border-strong pl-3 text-sm">
      <div className="whitespace-pre-wrap">{props.text}</div>
      {props.source && <div className="mt-1 text-xs text-fg-tertiary">— {props.source}</div>}
    </blockquote>
  ),
  Image: ({ props }) => <Picture {...props} />,
  LinkList: ({ props }) => (
    <div role="list" className="flex flex-col gap-1 text-sm">
      {props.items.map((it, i) => (
        <div key={i} role="listitem" className="flex flex-col">
          <a href={it.url} target="_blank" rel="noopener noreferrer" className="underline underline-offset-2">
            {it.title}
          </a>
          {it.note && <span className="text-xs text-fg-tertiary">{it.note}</span>}
        </div>
      ))}
    </div>
  ),
  Tags: ({ props }) => (
    <div className="flex flex-wrap gap-1.5">
      {props.items.map((it, i) => (
        <Tag key={i} {...it} />
      ))}
    </div>
  ),
  Gauge: ({ props }) => {
    const min = props.min ?? 0
    const max = props.max ?? 100
    const pct = max > min ? Math.round(Math.min(100, Math.max(0, ((props.value - min) / (max - min)) * 100))) : 0
    return (
      <div role="meter" aria-valuenow={props.value} aria-valuemin={min} aria-valuemax={max} className="flex flex-col items-center text-sm">
        <svg viewBox="0 0 100 56" className="w-32">
          <path d="M10 50 A40 40 0 0 1 90 50" fill="none" strokeWidth={8} strokeLinecap="round" className="stroke-layer-2" />
          <path d="M10 50 A40 40 0 0 1 90 50" fill="none" strokeWidth={8} strokeLinecap="round" pathLength={100} strokeDasharray={`${pct} 100`} className="stroke-fg-accent" />
          <text x="50" y="50" textAnchor="middle" className="fill-current text-xl font-semibold tabular-nums">
            {props.value}
          </text>
        </svg>
        {props.label && <div className="text-xs text-fg-tertiary">{props.label}</div>}
      </div>
    )
  },
  Sparkline: ({ props }) => (
    <div className="flex items-center gap-2 text-sm">
      <Spark values={props.values} className="h-8 w-full max-w-64" />
      {props.label && <span className="text-xs text-fg-tertiary">{props.label}</span>}
    </div>
  ),
  Heatmap: ({ props }) => <Heatmap props={props} />,
  Model3D: ({ props }) => <SurfaceModel3DView props={props} />,
  Scene3D: ({ props }) => <SurfaceScene3DView props={props} />,
  Person: ({ props }) => (
    <div className="flex items-center gap-3 text-sm">
      <div className="flex size-9 shrink-0 items-center justify-center rounded-full bg-layer-2 text-xs font-semibold" aria-hidden>
        {props.name
          .split(/\s+/)
          .filter(Boolean)
          .slice(0, 2)
          .map((w) => w[0]!.toUpperCase())
          .join('')}
      </div>
      <div className="flex min-w-0 flex-col">
        <div className="font-medium">{props.name}</div>
        {props.role && <div className="text-xs text-fg-secondary">{props.role}</div>}
        {props.contact && <div className="text-xs text-fg-tertiary">{props.contact}</div>}
      </div>
    </div>
  ),
  FileList: ({ props }) => (
    <div role="list" className="flex flex-col text-sm">
      {props.items.map((it, i) => {
        const dir = it.kind === 'dir' || it.path.endsWith('/')
        const Icon = dir ? Folder : File
        return (
          <div key={i} role="listitem" className="flex items-center gap-2 py-0.5">
            <Icon className="size-4 shrink-0 text-fg-tertiary" aria-label={dir ? 'folder' : 'file'} />
            <span className="min-w-0 flex-1 truncate font-mono text-xs">{it.path}</span>
            {it.kind && <span className="text-xs text-fg-tertiary">{it.kind}</span>}
            {it.size && <span className="text-xs text-fg-tertiary tabular-nums">{it.size}</span>}
          </div>
        )
      })}
    </div>
  ),
  Kanban: ({ props }) => <Kanban props={props} />,
  Calendar: ({ props }) => (
    <div className="flex flex-col gap-2 text-sm">
      {props.title && <div className="font-medium">{props.title}</div>}
      <div className="flex flex-wrap gap-1.5">
        {props.days.map((d, i) => (
          <div key={i} className={cn('flex min-w-12 flex-col items-center gap-0.5 rounded-lg border border-border-subtle p-1.5 text-center', d.state === 'active' && 'border-fg-accent')}>
            <span className="font-semibold tabular-nums">{d.day}</span>
            {d.label && <span className="text-xs text-fg-tertiary">{d.label}</span>}
            <span className={cn('size-2 rounded-full border-2', DOT[d.state ?? 'pending'])} aria-label={d.state ?? 'pending'} />
          </div>
        ))}
      </div>
    </div>
  ),
  // ---- 123 ELK family (W1) ----
  StateMachine: ({ props, loading }) => <StateMachineView props={props} loading={loading} />,
  Entities: ({ props, loading }) => <EntitiesView props={props} loading={loading} />,
  Swimlane: ({ props, loading }) => <SwimlaneView props={props} loading={loading} />,
  GraphDelta: ({ props, loading }) => <GraphDeltaView props={props} loading={loading} />,
  // ---- 123 chart family (W2) ----
  BarChart: ({ props, loading }) => <BarChartView props={props} loading={loading} />,
  LineChart: ({ props, loading }) => <LineChartView props={props} loading={loading} />,
  ScatterChart: ({ props, loading }) => <ScatterChartView props={props} loading={loading} />,
  RadarChart: ({ props, loading }) => <RadarChartView props={props} loading={loading} />,
  Waterfall: ({ props, loading }) => <WaterfallView props={props} loading={loading} />,
  Funnel: ({ props, loading }) => <FunnelView props={props} loading={loading} />,
  Gantt: ({ props, loading }) => <GanttView props={props} loading={loading} />,
  Quadrant: ({ props, loading }) => <QuadrantView props={props} loading={loading} />,
  // ---- 123 part-of-whole + misc (W3) ----
  Treemap: ({ props, loading }) => <TreemapView props={props} loading={loading} />,
  Sankey: ({ props, loading }) => <SankeyView props={props} loading={loading} />,
  Venn: ({ props, loading }) => <VennView props={props} loading={loading} />,
  Loop: ({ props, loading }) => <LoopView props={props} loading={loading} />,
  Layers: ({ props, loading }) => <LayersView props={props} loading={loading} />,
  Journey: ({ props, loading }) => <JourneyView props={props} loading={loading} />,
  Fishbone: ({ props, loading }) => <FishboneView props={props} loading={loading} />,
  ActionButton: ({ props }) => <DeckActionButtonView props={props} />,
  StreamControls: ({ props }) => <DeckStreamControlsView props={props} />,
  ResultBanner: ({ props }) => <DeckResultBannerView props={props} />,
}

export function parseActionArgs(
  raw: string | undefined,
): { ok: true; args: Record<string, unknown> } | { ok: false; error: string } {
  if (raw === undefined) return { ok: true, args: {} }
  if (!raw.trim()) return { ok: false, error: 'Invalid action args_json: expected a JSON object' }
  try {
    const parsed = JSON.parse(raw)
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return { ok: true, args: parsed as Record<string, unknown> }
    }
    return { ok: false, error: 'Invalid action args_json: expected a JSON object' }
  } catch {
    return { ok: false, error: 'Invalid action args_json: malformed JSON' }
  }
}

function DeckActionButtonView({
  props,
}: {
  props: {
    label: string
    action: string
    args_json?: string
    tone?: 'default' | 'primary' | 'danger'
    disabled?: boolean
    confirm?: string
  }
}) {
  const snap = useSnapshot()
  const deck = useDeckInteractContext()
  const inert = deck === null
  const parsed = parseActionArgs(props.args_json)
  if (snap) {
    return (
      <span
        className={cn(
          'inline-flex items-center rounded-md border px-2.5 py-1 text-xs font-medium',
          props.tone === 'danger'
            ? 'border-destructive/40 bg-destructive/10 text-destructive'
            : props.tone === 'primary'
              ? 'border-fg-accent/40 bg-fg-accent/10 text-fg-primary'
              : 'border-border-subtle bg-layer-1 text-fg-secondary',
        )}
        data-deck-action={props.action}
        data-deck-snapshot="true"
      >
        {props.label}
      </span>
    )
  }
  const hasScript = Boolean(deck?.scriptRev)
  const pinned = Boolean(deck?.pinned)
  const disabled = inert || !hasScript || pinned || !parsed.ok || Boolean(props.disabled) || Boolean(deck?.busy)
  const variant = props.tone === 'danger' ? 'destructive' : props.tone === 'primary' ? 'default' : 'outline'
  const title = inert
    ? 'Interactive Deck buttons are disabled outside a Deck'
    : !parsed.ok
      ? parsed.error
      : !hasScript
        ? 'Approve a Deck script before running actions'
        : pinned
          ? 'Actions are disabled while viewing a pinned snapshot'
          : props.action
  return (
    <Button
      type="button"
      size="sm"
      variant={variant}
      disabled={disabled}
      data-deck-action={props.action}
      data-deck-inert={inert ? 'true' : undefined}
      data-deck-args-error={!parsed.ok ? 'true' : undefined}
      title={title}
      onClick={() => {
        if (!deck) return
        if (!parsed.ok) {
          notify.error(parsed.error)
          return
        }
        if (disabled) return
        if (props.confirm && typeof window !== 'undefined' && !window.confirm(props.confirm)) return
        void deck.invokeAction(props.action, parsed.args)
      }}
    >
      {props.label}
    </Button>
  )
}

function DeckStreamControlsView({
  props,
}: {
  props: { title?: string; show_run_once?: boolean }
}) {
  const snap = useSnapshot()
  const deck = useDeckInteractContext()
  const inert = deck === null
  const state = deck?.runtimeState ?? 'stopped'
  if (snap) {
    return (
      <div
        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border-subtle bg-layer-1 px-3 py-2 text-xs"
        data-deck-stream-controls
        data-deck-snapshot="true"
      >
        <span className="font-medium text-fg-primary">{props.title || 'Stream Runtime'}</span>
        <span className="rounded-full bg-layer-2 px-2 py-0.5 text-[11px] font-medium capitalize text-fg-secondary">
          {state.replace('_', ' ')}
        </span>
      </div>
    )
  }
  const busy = Boolean(deck?.busy)
  const pinned = Boolean(deck?.pinned)
  const hasScript = Boolean(deck?.scriptRev)
  const controls = deckControlAvailability(state, hasScript)
  const locked = inert || busy || pinned
  const lockTitle = inert
    ? 'Stream controls are inactive outside a Deck'
    : pinned
      ? 'Stream controls are disabled while viewing a pinned snapshot'
      : !hasScript
        ? 'Approve a Deck script before controlling the stream'
        : undefined
  return (
    <div
      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border-subtle bg-layer-1 px-3 py-2 text-xs"
      data-deck-stream-controls
      data-deck-inert={inert ? 'true' : undefined}
      title={lockTitle}
    >
      <div className="flex items-center gap-2">
        <span className="font-medium text-fg-primary">{props.title || 'Stream Runtime'}</span>
        <span
          className={cn(
            'rounded-full px-2 py-0.5 text-[11px] font-medium capitalize',
            state === 'streaming'
              ? 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400'
              : state === 'paused'
                ? 'bg-amber-500/15 text-amber-600 dark:text-amber-400'
                : state === 'waiting_approval'
                  ? 'bg-orange-500/15 text-orange-600 dark:text-orange-400'
                  : state === 'error'
                    ? 'bg-destructive/15 text-destructive'
                    : 'bg-layer-2 text-fg-secondary',
          )}
        >
          {state.replace('_', ' ')}
        </span>
        {deck?.stale && <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] text-amber-600">stale</span>}
      </div>
      <div className="flex flex-wrap items-center gap-1.5">
        {state === 'paused' ? (
          <Button
            type="button"
            size="sm"
            variant="default"
            data-deck-control="resume"
            disabled={locked || !controls.resume}
            title={lockTitle ?? 'Resume stream'}
            onClick={() => deck && void deck.controlRuntime('resume')}
          >
            <Play className="mr-1 size-3" /> Resume
          </Button>
        ) : state === 'streaming' ? (
          <Button
            type="button"
            size="sm"
            variant="outline"
            data-deck-control="pause"
            disabled={locked || !controls.pause}
            title={lockTitle ?? 'Pause stream'}
            onClick={() => deck && void deck.controlRuntime('pause')}
          >
            <Pause className="mr-1 size-3" /> Pause
          </Button>
        ) : (
          <Button
            type="button"
            size="sm"
            variant="default"
            data-deck-control="start"
            disabled={locked || !controls.start}
            title={lockTitle ?? 'Start stream'}
            onClick={() => deck && void deck.controlRuntime('start')}
          >
            <Play className="mr-1 size-3" /> Start
          </Button>
        )}
        <Button
          type="button"
          size="sm"
          variant="outline"
          data-deck-control="stop"
          disabled={locked || !controls.stop}
          title={lockTitle ?? 'Stop stream'}
          onClick={() => deck && void deck.controlRuntime('stop')}
        >
          <Square className="mr-1 size-3" /> Stop
        </Button>
        {props.show_run_once && (
          <Button
            type="button"
            size="sm"
            variant="ghost"
            data-deck-control="run_once"
            disabled={locked || !controls.runOnce}
            title={lockTitle ?? 'Run script once'}
            onClick={() => deck && void deck.controlRuntime('run_once')}
          >
            <RefreshCw className="mr-1 size-3" /> Run once
          </Button>
        )}
      </div>
    </div>
  )
}

function DeckResultBannerView({
  props,
}: {
  props: { title?: string; empty_text?: string; action_filter?: string }
}) {
  const snap = useSnapshot()
  const deck = useDeckInteractContext()
  const inert = deck === null
  const result = deck?.lastResult
  const matches = result && (!props.action_filter || result.action === props.action_filter)
  return (
    <div
      className="rounded-lg border border-border-subtle bg-layer-1 px-3 py-2 text-xs"
      data-deck-result-banner
      data-deck-inert={!snap && inert ? 'true' : undefined}
      data-deck-snapshot={snap ? 'true' : undefined}
      role={!snap && !inert ? 'status' : undefined}
      aria-live={!snap && !inert ? 'polite' : undefined}
    >
      <div className="mb-1 flex items-center justify-between gap-2">
        <span className="font-medium text-fg-primary">{props.title || 'Action Result'}</span>
        {matches && (
          <span className="text-[11px] text-fg-tertiary">
            {result.action} · {result.private ? 'private to you' : 'shared'}
            {result.cached ? ' · cached' : ''}
          </span>
        )}
      </div>
      {!matches ? (
        <div className="text-fg-tertiary">
          {snap
            ? props.empty_text || 'Action results appear here in a live Deck.'
            : inert
              ? 'Deck action results are inactive outside a Deck.'
              : props.empty_text || 'Run an action to see your private result here.'}
        </div>
      ) : result.ok ? (
        <pre className="m-0 max-h-40 overflow-auto rounded bg-layer-2 p-2 font-mono text-[11px] text-fg-primary">
          {typeof result.result === 'string' ? result.result : JSON.stringify(result.result, null, 2)}
        </pre>
      ) : (
        <div className="text-destructive">
          {result.error_code ? `[${result.error_code}] ` : ''}
          {result.error || 'Action failed'}
        </div>
      )}
    </div>
  )
}

function SurfaceModel3DView({
  props,
}: {
  props: { artifact: string; view?: string; height?: number; caption?: string; wireframe?: boolean; measure?: boolean }
}) {
  const snap = useSnapshot()
  const name = props.artifact.split(/[/\\]/).filter(Boolean).pop() || 'model'
  const view = (props.view as ViewPreset | undefined) ?? 'iso'
  const summary = `▣ ${name} · ${view}`
  if (snap) {
    return (
      <figure data-surface-model3d="snapshot" className="rounded-xl border border-border-subtle bg-layer-1 px-4 py-3 text-sm">
        <div className="font-medium text-fg-primary">{summary}</div>
        {props.caption && <figcaption className="mt-1 text-xs text-fg-tertiary">{props.caption}</figcaption>}
      </figure>
    )
  }
  const height = props.height ?? 420
  return (
    <div data-surface-model3d="live">
      <span className="sr-only">
        {summary}
        {props.caption ? `. ${props.caption}` : ''}
      </span>
      <Suspense
        fallback={
          <div
            style={{ height }}
            className="flex items-center justify-center rounded-xl border border-border-subtle bg-layer-1 text-xs text-fg-tertiary"
          >
            Loading 3D viewer…
          </div>
        }
      >
        <LazyModel3DView
          artifact={props.artifact}
          view={view}
          height={height}
          caption={props.caption}
          wireframe={props.wireframe}
          measure={props.measure}
          name={name}
        />
      </Suspense>
    </div>
  )
}

function SurfaceScene3DView({
  props,
}: {
  props: { spec?: unknown; height?: number; caption?: string }
}) {
  const snap = useSnapshot()
  const validated = validateScene3dSpec(props.spec)
  if (!validated.ok) {
    return (
      <div
        role="alert"
        data-surface-scene3d="error"
        className="rounded-xl border border-danger-border bg-danger-bg px-4 py-3 text-xs text-danger"
      >
        <div className="font-medium">Invalid 3D scene</div>
        <div className="mt-0.5 font-mono">{validated.at ? `${validated.at}: ${validated.msg}` : validated.msg}</div>
      </div>
    )
  }
  const summary = sceneSummaryLine(validated.spec)
  const caption = props.caption ?? validated.spec.caption
  if (snap) {
    return (
      <figure data-surface-scene3d="snapshot" className="rounded-xl border border-border-subtle bg-layer-1 px-4 py-3 text-sm">
        <div className="font-medium text-fg-primary">{summary}</div>
        {caption && <figcaption className="mt-1 text-xs text-fg-tertiary">{caption}</figcaption>}
      </figure>
    )
  }
  const height = props.height ?? 420
  return (
    <div data-surface-scene3d="live">
      <span className="sr-only">
        {validated.spec.title ? `${validated.spec.title} — ` : ''}
        {summary}
        {caption ? `. ${caption}` : ''}
      </span>
      <Suspense
        fallback={
          <div
            style={{ height }}
            className="flex items-center justify-center rounded-xl border border-border-subtle bg-layer-1 text-xs text-fg-tertiary"
          >
            Loading 3D scene…
          </div>
        }
      >
        <LazyScene3DView spec={validated.spec} height={height} caption={props.caption} />
      </Suspense>
    </div>
  )
}

/** json-render registry over the v0 catalog; the only thing `JsonRenderFence` needs. */
// Built on first use, not at module init: `catalog` is an imported const (release chunk order).
let registryCache: ReturnType<typeof defineRegistry>['registry'] | undefined
export const getRegistry = () => (registryCache ??= defineRegistry(catalog, { components }).registry)
