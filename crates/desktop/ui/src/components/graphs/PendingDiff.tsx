import { cn } from '@/lib/utils'
import { parseUnifiedDiff } from './format'

/** Renders `GraphDetail.pending_diff` as a themed unified diff against the latest approved version. */
export function PendingDiff({ diff, className }: { diff: string; className?: string }) {
  const lines = parseUnifiedDiff(diff)
  return (
    <div
      data-slot="graph-pending-diff"
      className={cn('overflow-x-auto rounded-lg border border-border-subtle bg-layer-1 font-mono text-xs leading-5', className)}
    >
      <pre className="m-0 py-2">
        {lines.map((line, idx) => (
          <div
            key={idx}
            data-diff-kind={line.kind}
            className={cn(
              'px-3 whitespace-pre',
              line.kind === 'add' && 'bg-success-bg text-success',
              line.kind === 'del' && 'bg-danger-bg text-danger',
              line.kind === 'hunk' && 'bg-layer-2 text-fg-accent',
              line.kind === 'header' && 'font-semibold text-fg-secondary',
              line.kind === 'ctx' && 'text-fg-secondary',
            )}
          >
            {line.text || ' '}
          </div>
        ))}
      </pre>
    </div>
  )
}
