import { AlertCircle, Check, Clock, HelpCircle, Minus } from 'lucide-react'
import { cn } from '@/lib/utils'
import type { BindStatus, SectionBindReport } from './types'

const BADGE_STYLE: Record<BindStatus, { label: string; className: string }> = {
  bound: {
    label: 'Bound',
    className: 'bg-success/12 text-success border-success/25',
  },
  no_frame: {
    label: 'Waiting for data',
    className: 'bg-layer-2 text-fg-tertiary border-border-subtle',
  },
  missing_key: {
    label: 'Key missing',
    className: 'bg-warning/15 text-warning border-warning/30',
  },
  unsupported: {
    label: 'Unsupported',
    className: 'bg-danger/12 text-danger border-danger/25',
  },
  static: {
    label: 'Static',
    className: 'bg-layer-2 text-fg-tertiary border-border-subtle',
  },
}

function StatusIcon({ status }: { status: BindStatus }) {
  switch (status) {
    case 'bound':
      return <Check className="size-2.5" />
    case 'no_frame':
      return <Clock className="size-2.5" />
    case 'missing_key':
      return <AlertCircle className="size-2.5" />
    case 'unsupported':
      return <HelpCircle className="size-2.5" />
    case 'static':
      return <Minus className="size-2.5" />
  }
}

function buildTooltip(report: SectionBindReport): string {
  const parts: string[] = []
  if (report.bind) parts.push(`data_key: ${report.bind}`)
  if (report.binds && report.binds.length > 0) {
    parts.push(
      report.binds.map((b) => `${b.element} ← ${b.path || '(root)'} (${b.status})`).join(', '),
    )
  }
  if (report.detail) parts.push(report.detail)
  return parts.join(' · ') || BADGE_STYLE[report.status].label
}

/**
 * Quiet, honest binding badge shown on section hover or persistently in Inspect mode
 * (and always subtly visible when a binding has an issue like `missing_key` or `unsupported`).
 */
export function DeckBindBadge({
  report,
  inspectMode = false,
}: {
  report: SectionBindReport
  inspectMode?: boolean
}) {
  // Static sections stay completely quiet unless Inspect mode is active.
  if (report.status === 'static' && !inspectMode) return null

  const meta = BADGE_STYLE[report.status]
  const alwaysVisible =
    inspectMode || report.status === 'missing_key' || report.status === 'unsupported'
  const tooltip = buildTooltip(report)

  return (
    <span
      data-deck-bind-badge={report.status}
      title={tooltip}
      className={cn(
        'inline-flex shrink-0 items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] font-medium transition-opacity',
        meta.className,
        alwaysVisible
          ? 'opacity-100'
          : 'opacity-0 group-hover/section:opacity-100 focus-within:opacity-100',
      )}
    >
      <StatusIcon status={report.status} />
      <span>{meta.label}</span>
    </span>
  )
}

/** Expanded binding details strip shown beneath a section header when Inspect mode is enabled. */
export function DeckBindInspectBar({ report }: { report: SectionBindReport }) {
  const hasBinds = Boolean(report.binds && report.binds.length > 0)
  return (
    <div
      data-deck-bind-inspect={report.section_id}
      className="mb-2 flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg border border-border-subtle bg-background/70 px-2.5 py-1.5 text-[11px] text-fg-secondary"
    >
      <span>
        Data path:{' '}
        <code className="font-mono text-fg-primary">{report.bind ? report.bind : '(whole frame)'}</code>
      </span>
      {hasBinds && (
        <span className="flex flex-wrap items-center gap-1.5">
          {report.binds!.map((b) => (
            <span
              key={`${b.element}-${b.path}`}
              data-deck-element-bind={b.element}
              data-deck-element-bind-status={b.status}
              className={cn(
                'inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px]',
                b.status === 'bound'
                  ? 'bg-success/10 text-success'
                  : b.status === 'missing_key'
                    ? 'bg-warning/15 text-warning'
                    : 'bg-layer-2 text-fg-tertiary',
              )}
            >
              {b.element} ← {b.path || '(root)'}
            </span>
          ))}
        </span>
      )}
      {report.detail && <span className="text-fg-tertiary">{report.detail}</span>}
    </div>
  )
}
