import { Link } from '@tanstack/react-router'
import { Fragment } from 'react'
import { splitTextWithTaskKeys, useResolvedTaskKeys } from '@/lib/task-keys'
import type { ResolvedKey } from '@/rpc/bindings/method.tasks.output'

const LINK_CLASS =
  'inline-flex items-baseline rounded bg-layer-2/80 px-1 py-px font-mono text-[0.9em] font-medium text-fg-accent no-underline transition-colors hover:bg-layer-2 hover:underline'

/** Render plain text with resolved task/item keys (e.g. `T-12`, `T-7`) turned into clickable links; unknown keys stay plain text. */
export function TaskKeyText({
  text,
  resolved: preResolved,
}: {
  text: string
  resolved?: Readonly<Record<string, ResolvedKey>>
}) {
  const fetched = useResolvedTaskKeys(preResolved ? '' : text)
  const resolved = preResolved ?? fetched
  const segments = splitTextWithTaskKeys(text, resolved)
  if (segments.length === 1 && segments[0]?.kind === 'text') return <>{text}</>
  return (
    <>
      {segments.map((seg, i) => {
        if (seg.kind === 'text') return <Fragment key={i}>{seg.text}</Fragment>
        const label = seg.resolved.title ? `${seg.token}: ${seg.resolved.title}` : seg.token
        if (seg.resolved.kind === 'item') {
          return (
            <Link
              key={i}
              to="/tasks"
              search={{ view: 'items', item: seg.token }}
              title={label}
              data-task-key-link={seg.token}
              className={LINK_CLASS}
              onClick={(e) => e.stopPropagation()}
            >
              {seg.token}
            </Link>
          )
        }
        return (
          <Link
            key={i}
            to="/tasks/$id"
            params={{ id: seg.token }}
            title={label}
            data-task-key-link={seg.token}
            className={LINK_CLASS}
            onClick={(e) => e.stopPropagation()}
          >
            {seg.token}
          </Link>
        )
      })}
    </>
  )
}
