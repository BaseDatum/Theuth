// Standalone json-render component registry for `ui://theuth/json-render.html` (design 246 §5).
// Supports all 57 included catalog components (excludes Model3D, Scene3D, ActionButton, StreamControls, ResultBanner),
// replacing Tauri/store hooks with local React state, safe clipboard copy, `app.openLink()`, and zero-egress images.

import { defineCatalog } from '@json-render/core'
import { type Components, defineRegistry, schema } from '@json-render/react'
import {
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Check,
  CircleCheck,
  CircleHelp,
  CircleX,
  Copy,
  File,
  Flag,
  Folder,
  Info,
  Lightbulb,
  Square,
  SquareCheck,
  TriangleAlert,
} from 'lucide-react'
import { Children, type ComponentProps, isValidElement, type ReactNode, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Separator } from '@/components/ui/separator'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { cn } from '@/lib/utils'
import { catalog } from '@/components/chat/surface/catalog'
import { BarChartView } from '@/components/chat/surface/diagrams/BarChart'
import { EntitiesView } from '@/components/chat/surface/diagrams/Entities'
import { FishboneView } from '@/components/chat/surface/diagrams/Fishbone'
import { FunnelView } from '@/components/chat/surface/diagrams/Funnel'
import { GanttView } from '@/components/chat/surface/diagrams/Gantt'
import { GraphDeltaView } from '@/components/chat/surface/diagrams/GraphDelta'
import { Heatmap } from '@/components/chat/surface/diagrams/Heatmap'
import { JourneyView } from '@/components/chat/surface/diagrams/Journey'
import { Kanban } from '@/components/chat/surface/diagrams/Kanban'
import { LayersView } from '@/components/chat/surface/diagrams/Layers'
import { LineChartView } from '@/components/chat/surface/diagrams/LineChart'
import { LoopView } from '@/components/chat/surface/diagrams/Loop'
import { QuadrantView } from '@/components/chat/surface/diagrams/Quadrant'
import { RadarChartView } from '@/components/chat/surface/diagrams/RadarChart'
import { SankeyView } from '@/components/chat/surface/diagrams/Sankey'
import { ScatterChartView } from '@/components/chat/surface/diagrams/ScatterChart'
import { StateMachineView } from '@/components/chat/surface/diagrams/StateMachine'
import { SwimlaneView } from '@/components/chat/surface/diagrams/Swimlane'
import { TimelineAxisView } from '@/components/chat/surface/diagrams/TimelineAxis'
import { TreeDiagramView } from '@/components/chat/surface/diagrams/TreeDiagram'
import { TreemapView } from '@/components/chat/surface/diagrams/Treemap'
import { VennView } from '@/components/chat/surface/diagrams/Venn'
import { WaterfallView } from '@/components/chat/surface/diagrams/Waterfall'
import { GraphView } from '@/components/chat/surface/Graph'
import { SequenceView } from '@/components/chat/surface/Sequence'
import { Tag } from '@/components/chat/surface/Tag'
import { useMcpAppHost } from './context'
import { ExcerptMcp } from './ExcerptMcp'

/** The 5 catalog components excluded from the MCP App server half (design 246 §5). */
export const MCP_EXCLUDED_COMPONENTS = [
  'Model3D',
  'Scene3D',
  'ActionButton',
  'StreamControls',
  'ResultBanner',
] as const

const {
  Model3D: _m3d,
  Scene3D: _s3d,
  ActionButton: _ab,
  StreamControls: _sc,
  ResultBanner: _rb,
  ...mcpComponentDefs
} = catalog.data.components

export const mcpCatalog = defineCatalog(schema, {
  components: mcpComponentDefs,
  actions: {},
})

/** Sorted list of the 57 supported MCP App component names. */
export const MCP_COMPONENT_NAMES = Object.keys(mcpCatalog.data.components)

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

/** Inline `data:image/` only under zero-egress CSP (`csp: {}`); external URLs are never fetched. */
function PictureMcp({ src, alt, caption }: { src: string; alt: string; caption?: string }) {
  const isDataImage = /^data:image\/[a-z0-9.+-]+;/i.test(src)
  return (
    <figure className="flex flex-col items-start gap-1 text-sm">
      {isDataImage ? (
        <img src={src} alt={alt} loading="lazy" className="max-h-72 rounded-lg object-contain" />
      ) : (
        <div
          className="rounded-lg border border-border-subtle bg-layer-2 px-3 py-2 text-xs text-fg-secondary"
          data-mcp-image-blocked="true"
        >
          External image blocked under zero-egress CSP · {alt}
        </div>
      )}
      {caption && <figcaption className="text-xs text-fg-tertiary">{caption}</figcaption>}
    </figure>
  )
}

function Spark({ values, className }: { values: number[]; className?: string }) {
  if (!values.length) return null
  const lo = Math.min(...values)
  const hi = Math.max(...values)
  const step = values.length > 1 ? 100 / (values.length - 1) : 0
  const points = values
    .map((v, i) => `${(i * step).toFixed(1)},${(hi === lo ? 12 : 2 + (1 - (v - lo) / (hi - lo)) * 20).toFixed(1)}`)
    .join(' ')
  return (
    <svg viewBox="0 0 100 24" preserveAspectRatio="none" className={cn('h-6 w-24 shrink-0 stroke-current text-fg-accent', className)} aria-hidden>
      <polyline points={points} fill="none" strokeWidth={1.5} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
    </svg>
  )
}

type TreeNode = { label: string; detail?: string; children: TreeNode[] }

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

function TreeRows({ nodes }: { nodes: TreeNode[] }) {
  return nodes.map((n, i) =>
    n.children.length ? (
      <TreeBranch key={i} node={n} />
    ) : (
      <div key={i} className="flex items-center gap-1.5 pl-5">
        <span>{n.label}</span>
        {n.detail && <span className="text-xs text-fg-tertiary">{n.detail}</span>}
      </div>
    ),
  )
}

function TreeBranch({ node: n }: { node: TreeNode }) {
  const [open, setOpen] = useState(true)
  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <CollapsibleTrigger className="flex w-full items-center gap-1.5 text-left [&[data-state=open]>svg]:rotate-90">
        <ArrowRight className="size-3.5 shrink-0 text-fg-tertiary transition-transform" aria-hidden />
        <span className="font-medium">{n.label}</span>
        {n.detail && <span className="text-xs text-fg-tertiary">{n.detail}</span>}
      </CollapsibleTrigger>
      <CollapsibleContent className="ml-1.5 border-l border-border-subtle pl-4">
        <TreeRows nodes={n.children} />
      </CollapsibleContent>
    </Collapsible>
  )
}

function SurfaceTabsMcp({ labels, children }: { labels: string[]; children?: ReactNode }) {
  const [active, setActive] = useState('0')
  return (
    <Tabs value={active} onValueChange={setActive}>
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

function AccordionItemMcp({ title, children }: { title: string; children: ReactNode }) {
  const [open, setOpen] = useState(true)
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

function CodeMcp({ text, lang, title }: { text: string; lang?: string; title?: string }) {
  const [copied, setCopied] = useState(false)
  const { copyText } = useMcpAppHost()
  const handleCopy = () => {
    void copyText(text).then((ok) => {
      if (!ok) return
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    })
  }
  return (
    <div className="flex flex-col rounded-lg bg-layer-2 text-sm">
      <div className="flex items-center justify-between gap-2 pt-1 pr-1 pl-3 text-xs text-fg-tertiary">
        <span className="truncate">{title}</span>
        <span className="flex items-center gap-1">
          {lang && <span className="font-mono">{lang}</span>}
          <Button variant="ghost" size="icon-sm" aria-label="Copy code" onClick={handleCopy}>
            {copied ? <Check className="text-success" /> : <Copy />}
          </Button>
        </span>
      </div>
      <pre className="overflow-auto p-3 pt-0 font-mono text-xs leading-5">{text}</pre>
    </div>
  )
}

function LinkListMcp({ items }: { items: { title: string; url: string; note?: string }[] }) {
  const { openLink } = useMcpAppHost()
  return (
    <div role="list" className="flex flex-col gap-1 text-sm">
      {items.map((it, i) => {
        const safe = /^https?:\/\//i.test(it.url)
        return (
          <div key={i} role="listitem" className="flex flex-col">
            {safe ? (
              <a
                href={it.url}
                target="_blank"
                rel="noopener noreferrer"
                className="underline underline-offset-2"
                onClick={(e) => {
                  e.preventDefault()
                  openLink(it.url)
                }}
              >
                {it.title}
              </a>
            ) : (
              <span className="text-fg-secondary">{it.title}</span>
            )}
            {it.note && <span className="text-xs text-fg-tertiary">{it.note}</span>}
          </div>
        )
      })}
    </div>
  )
}

const NO_MID_WORD_BREAK = 'break-normal wrap-normal hyphens-none'
const MAX_CELL_CH = 48

function cellClass(text: string): string {
  const tokens = text.split(/\s+/)
  if (tokens.some((t) => t.length > MAX_CELL_CH)) return 'wrap-anywhere'
  if (tokens.length === 1 || text.length <= 16) return 'whitespace-nowrap'
  return ''
}

function textOf(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textOf).join('')
  if (isValidElement<{ children?: ReactNode }>(node)) return textOf(node.props.children)
  return ''
}

function Td({ className, children, ...rest }: ComponentProps<'td'>) {
  return (
    <td {...rest} className={cn(className, NO_MID_WORD_BREAK, cellClass(textOf(children)))}>
      <div className="min-w-[6ch] max-w-[48ch]">{children}</div>
    </td>
  )
}

const components: Components<typeof mcpCatalog> = {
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
              <div
                className="h-full rounded-full bg-fg-accent"
                style={{ width: `${max > 0 ? Math.min(100, Math.max(0, (it.value / max) * 100)) : 0}%` }}
              />
            </div>
            <span className="tabular-nums">{it.value}</span>
          </div>
        ))}
      </div>
    )
  },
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
  Tabs: ({ props, children }) => <SurfaceTabsMcp labels={props.labels}>{children}</SurfaceTabsMcp>,
  Accordion: ({ props, children }) => (
    <div className="flex flex-col divide-y divide-border-subtle">
      {props.titles.map((t, i) => (
        <AccordionItemMcp key={i} title={t}>
          {Children.toArray(children)[i]}
        </AccordionItemMcp>
      ))}
    </div>
  ),
  Graph: ({ props, loading }) => <GraphView props={props} loading={loading} />,
  Sequence: ({ props }) => <SequenceView props={props} />,
  Steps: ({ props }) => (
    <div role="list" className="flex flex-col gap-2 text-sm">
      {props.items.map((it, i) => (
        <div key={i} role="listitem" className="flex gap-3">
          <span className="flex size-6 shrink-0 items-center justify-center rounded-full bg-fg-accent text-xs font-semibold text-primary-foreground tabular-nums">
            {i + 1}
          </span>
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
  Code: ({ props }) => <CodeMcp {...props} />,
  Diff: ({ props }) => {
    const before = props.before.split('\n')
    const after = props.after.split('\n')
    return (
      <div className="grid grid-cols-2 gap-3 text-sm">
        <DiffSide heading={props.from ?? 'Before'} lines={before} other={after} mark="bg-danger-bg" />
        <DiffSide heading={props.to ?? 'After'} lines={after} other={before} mark="bg-success-bg" />
      </div>
    )
  },
  Excerpt: ({ props }) => <ExcerptMcp {...props} />,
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
  Image: ({ props }) => <PictureMcp {...props} />,
  LinkList: ({ props }) => <LinkListMcp items={props.items} />,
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
          <path
            d="M10 50 A40 40 0 0 1 90 50"
            fill="none"
            strokeWidth={8}
            strokeLinecap="round"
            pathLength={100}
            strokeDasharray={`${pct} 100`}
            className="stroke-fg-accent"
          />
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
          <div
            key={i}
            className={cn(
              'flex min-w-12 flex-col items-center gap-0.5 rounded-lg border border-border-subtle p-1.5 text-center',
              d.state === 'active' && 'border-fg-accent',
            )}
          >
            <span className="font-semibold tabular-nums">{d.day}</span>
            {d.label && <span className="text-xs text-fg-tertiary">{d.label}</span>}
            <span className={cn('size-2 rounded-full border-2', DOT[d.state ?? 'pending'])} aria-label={d.state ?? 'pending'} />
          </div>
        ))}
      </div>
    </div>
  ),
  // ---- 4 ELK diagrams ----
  StateMachine: ({ props, loading }) => <StateMachineView props={props} loading={loading} />,
  Entities: ({ props, loading }) => <EntitiesView props={props} loading={loading} />,
  Swimlane: ({ props, loading }) => <SwimlaneView props={props} loading={loading} />,
  GraphDelta: ({ props, loading }) => <GraphDeltaView props={props} loading={loading} />,
  // ---- 8 charts ----
  BarChart: ({ props, loading }) => <BarChartView props={props} loading={loading} />,
  LineChart: ({ props, loading }) => <LineChartView props={props} loading={loading} />,
  ScatterChart: ({ props, loading }) => <ScatterChartView props={props} loading={loading} />,
  RadarChart: ({ props, loading }) => <RadarChartView props={props} loading={loading} />,
  Waterfall: ({ props, loading }) => <WaterfallView props={props} loading={loading} />,
  Funnel: ({ props, loading }) => <FunnelView props={props} loading={loading} />,
  Gantt: ({ props, loading }) => <GanttView props={props} loading={loading} />,
  Quadrant: ({ props, loading }) => <QuadrantView props={props} loading={loading} />,
  // ---- 7 part-of-whole + misc ----
  Treemap: ({ props, loading }) => <TreemapView props={props} loading={loading} />,
  Sankey: ({ props, loading }) => <SankeyView props={props} loading={loading} />,
  Venn: ({ props, loading }) => <VennView props={props} loading={loading} />,
  Loop: ({ props, loading }) => <LoopView props={props} loading={loading} />,
  Layers: ({ props, loading }) => <LayersView props={props} loading={loading} />,
  Journey: ({ props, loading }) => <JourneyView props={props} loading={loading} />,
  Fishbone: ({ props, loading }) => <FishboneView props={props} loading={loading} />,
}

let mcpRegistryCache: ReturnType<typeof defineRegistry>['registry'] | undefined
export const getMcpRegistry = () => (mcpRegistryCache ??= defineRegistry(mcpCatalog, { components }).registry)
