import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { BookOpen, ExternalLink, FolderOpen, ListChecks, type LucideIcon, MessageSquare, Mic, StickyNote } from 'lucide-react'
import type { ReactNode } from 'react'
import { ArtifactView } from '@/components/artifacts/Viewer'
import { Excerpt } from '@/components/chat/surface/Excerpt'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { openAcrossLenses } from '@/lib/cross-space'
import { extOf } from '@/lib/files'
import { openLink } from '@/lib/open-link'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Pointer } from "@/rpc/bindings/method.roster.output"
import { parseCodeRef, pointerRoute, pointerTarget, urlHost } from './model'
import { UnifiedDiff } from './UnifiedDiff'

const ICON: Partial<Record<Pointer['kind'], LucideIcon>> = { artifact: FolderOpen, note: StickyNote, knowledge: BookOpen, session: MessageSquare, meeting: Mic, task: ListChecks, url: ExternalLink }

/** 101 D10: the agent's pointers, one block each — inline evidence for `code` / `diff` / `artifact`, a linking row for the rest. */
export function Pointers({ list }: { list: readonly Pointer[] }) {
  if (list.length === 0) return null
  return (
    <ol className="flex flex-col gap-3">
      {list.map((p, i) => (
        <li key={`${p.kind}:${p.ref}:${i}`}>
          <PointerBlock p={p} />
        </li>
      ))}
    </ol>
  )
}

function PointerBlock({ p }: { p: Pointer }) {
  if (p.kind === 'code') {
    const ref = parseCodeRef(p.ref)
    if (ref && p.text !== null) {
      return (
        <Titled p={p}>
          <Excerpt path={ref.path} start={ref.start} text={p.text} lang={extOf(ref.path) || undefined} caption={p.note ?? undefined} />
        </Titled>
      )
    }
  }
  if (p.kind === 'diff' && p.text !== null) {
    return (
      <Titled p={p} note>
        <UnifiedDiff text={p.text} />
      </Titled>
    )
  }
  if (p.kind === 'artifact') return <ArtifactPointer p={p} />
  if (p.kind === 'url') {
    return (
      <button type="button" onClick={(e) => void openLink(p.ref, { event: e })} className="w-full text-left">
        <Row icon={ExternalLink} title={p.title} note={p.note} meta={urlHost(p.ref)} />
      </button>
    )
  }
  const navigate = useNavigate()
  const route = pointerRoute(p)
  const target = pointerTarget(p)
  if (!route || !target) {
    // A `code` ref that does not parse or a `diff` without text: the row still names what the agent meant.
    return <Row icon={ICON[p.kind] ?? ListChecks} title={p.title} note={p.note} meta={p.ref} />
  }
  return (
    <button
      type="button"
      onClick={() =>
        openAcrossLenses(
          {
            ...target,
            open: () => navigate(route as never),
          },
          { navigate: (href) => navigate({ href }) },
        )
      }
      className="block w-full text-left"
    >
      <Row icon={ICON[p.kind] ?? ListChecks} title={p.title} note={p.note} meta={p.ref} />
    </button>
  )
}

/** `title` over the evidence; `note` under it unless the evidence shows it itself (`Excerpt`'s caption). */
function Titled({ p, note, children }: { p: Pointer; note?: boolean; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1.5">
      <p className="text-sm font-medium">{p.title}</p>
      {children}
      {note && p.note && <p className="text-xs text-fg-secondary">{p.note}</p>}
    </div>
  )
}

function Row({ icon: Icon, title, note, meta }: { icon: LucideIcon; title: string; note: string | null; meta: string }) {
  return (
    <div className="flex items-start gap-2.5 rounded-[9px] border border-border-default bg-layer-1 px-3.5 py-2.5 text-sm transition-colors hover:bg-layer-2/60">
      <Icon className="mt-0.5 size-4 shrink-0 text-fg-tertiary" />
      <div className="min-w-0 flex-1">
        <div className="flex flex-col gap-0.5 sm:flex-row sm:items-baseline sm:gap-2.5">
          <span className="min-w-0 flex-1 font-semibold text-foreground">{title}</span>
          <span className="shrink-0 truncate font-mono text-[11px] text-fg-tertiary sm:max-w-[45%]">{meta}</span>
        </div>
        {note && <p className="mt-0.5 text-xs text-fg-secondary">{note}</p>}
      </div>
    </div>
  )
}

/** The artifact record the viewer route fetches (`Viewer.tsx`), rendered inline and capped, with Open → `/artifacts/$callId`. */
function ArtifactPointer({ p }: { p: Pointer }) {
  const canQuery1 = useQuerySupport(["get_artifact"])
  const api = useApi()
  const navigate = useNavigate()
  const record = useQuery({ enabled: canQuery1, queryKey: queryKeys.artifact(p.ref), queryFn: () => api.get_artifact(p.ref) })
  const artifactProject = (record.data as { project?: string | null } | undefined)?.project
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center gap-2">
        <p className="min-w-0 flex-1 truncate text-sm font-medium">{p.title}</p>
        <Button
          variant="outline"
          size="xs"
          onClick={() =>
            openAcrossLenses(
              {
                kind: 'artifact',
                id: p.ref,
                project: artifactProject,
                title: p.title,
                open: () => navigate({ to: '/artifacts/$callId', params: { callId: p.ref } }),
              },
              { navigate: (href) => navigate({ href }) },
            )
          }
        >
          Open
        </Button>
      </div>
      {record.isPending ? (
        <Skeleton className="h-40 w-full rounded-md" />
      ) : record.isError ? (
        <Row icon={FolderOpen} title={record.error.message} note={null} meta={p.ref} />
      ) : (
        <div className="overflow-hidden rounded-[9px] border border-border-default bg-layer-1">
          <ArtifactView artifact={record.data} className="max-h-[560px] overflow-auto" />
        </div>
      )}
      {p.note && <p className="text-xs text-fg-secondary">{p.note}</p>}
    </div>
  )
}
