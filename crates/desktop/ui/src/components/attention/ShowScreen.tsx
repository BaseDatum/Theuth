import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ArtifactView } from '@/components/artifacts/Viewer'
import { metaLine } from '@/components/chat/ArtifactCard'
import { useMarkShown } from '@/components/hud/queries'
import { ARTIFACT_SIM, simFlag } from '@/components/settings/sandbox-queries'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { queryKeys, useApi } from '@/lib/rpc'
import type { AttentionItem } from "@/rpc/bindings/method.roster.output"
import { age } from '@/components/tasks/helpers'
import { TONE_DANGER } from './actions'
import { askerOf } from './model'
import { useInboxActions } from './queries'
import { AskHeader, Body, useResolved } from './shared'
import { ActionBar, SnoozeButton } from './source'

/** Being on the screen this long is seeing it (104 A2). */
const SEEN_AFTER_MS = 2_000

/**
 * 104 A6: an artifact an agent showed — Source · the context line · the artifact inline (`ArtifactView`, the record by
 * `call_id` as the Library fetches it) · name · kind · size · version · **Open in Library** · **Mark seen** (= dismiss) ·
 * Snooze. Two seconds on screen mark it seen by themselves; the item leaves the rail on the next refetch and the route
 * keeps this screen up until the user moves.
 */
export function ShowScreen({ item }: { item: AttentionItem }) {
  const canQuery1 = useQuerySupport(["get_artifact"])
  const api = useApi()
  const callId = item.id.replace(/^show:/, '')
  const record = useQuery({ enabled: canQuery1, queryKey: queryKeys.artifact(callId), queryFn: () => (simFlag() ? (ARTIFACT_SIM[callId] ?? Promise.reject(new Error('no such artifact in the sim'))) : api.get_artifact(callId)) })
  const act = useInboxActions()
  const onResolved = useResolved(item)
  useMarkShown(callId, SEEN_AFTER_MS)
  const a = record.data
  const asker = askerOf(item)
  return (
    <>
      <Body>
        <AskHeader
          item={item}
          meta={
            <>
              <span className="font-semibold text-foreground">{asker.role}</span>
              <span className="tabular-nums">· {age(item.at_ms)} ago</span>
            </>
          }
          title={a?.title ?? item.title}
          lead={a ? <span className="text-xs text-fg-tertiary">{metaLine(a)} · v{a.version}</span> : undefined}
        />
        {record.isPending ? (
          <Skeleton className="h-64 w-full rounded-md" />
        ) : record.isError ? (
          <p className="text-sm text-danger">
            {record.error.message} —{' '}
            <Link to="/artifacts/$callId" params={{ callId }} className="underline underline-offset-2">
              try the Library
            </Link>
          </p>
        ) : (
          <div className="overflow-hidden rounded-md border">
            <ArtifactView artifact={record.data} className="max-h-[60vh] overflow-auto" />
          </div>
        )}
      </Body>
      <ActionBar>
        <Button asChild size="sm">
          <Link to="/artifacts/$callId" params={{ callId }}>
            Open in Library
          </Link>
        </Button>
        <span className="ml-auto flex items-center gap-1.5">
          <SnoozeButton item={item} onResolved={onResolved} />
          <Button size="sm" variant="outline" className={TONE_DANGER} disabled={act.dismiss.isPending} onClick={() => void act.dismiss.mutateAsync(item.id).then(onResolved, () => undefined)}>
            Mark seen
          </Button>
        </span>
      </ActionBar>
    </>
  )
}
