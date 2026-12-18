import { useQuery } from '@tanstack/react-query'
import { FolderOpen } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { toRef } from '@/lib/attach'
import { fmtBytes } from '@/lib/files'
import { openPopout } from '@/lib/popout'
import { queryKeys } from '@/lib/rpc'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

/** Collapse artifact versions by `(session, name)` keeping the latest version head. */
function latestArtifacts(all: readonly Artifact[]): Artifact[] {
  const byLineage = new Map<string, Artifact>()
  for (const a of all) {
    // 252 §6.5: webarchive records live under the dedicated `Web archives` Library source.
    if ((a.kind as string) === 'webarchive') continue
    const key = `${a.session}\0${a.name}`
    const prev = byLineage.get(key)
    if (!prev || a.version > prev.version || (a.version === prev.version && a.created_at > prev.created_at)) {
      byLineage.set(key, a)
    }
  }
  return [...byLineage.values()]
}

export const artifactsSource: LibrarySource = {
  type: 'artifact',
  label: 'Artifacts',
  singular: 'Artifact',
  icon: FolderOpen,
  tint: 'bg-[var(--project-ochre)]/14 text-[var(--project-ochre)]',
  aliases: ['artifacts'],
  // One per `Kind` (crates/artifact/src/lib.rs `Kind::as_str`); `row.sub` is the wire kind. Order = chip order.
  subTypes: [
    { value: 'markdown', label: 'Markdown' },
    { value: 'text', label: 'Text' },
    { value: 'csv', label: 'CSV' },
    { value: 'image', label: 'Image' },
    { value: 'video', label: 'Video' },
    { value: 'audio', label: 'Audio' },
    { value: 'svg', label: 'SVG' },
    { value: 'pdf', label: 'PDF' },
    { value: 'typst', label: 'Typst' },
    { value: 'html', label: 'HTML' },
    { value: 'app', label: 'App' },
    { value: 'archive', label: 'Archive' },
    { value: 'mermaid', label: 'Diagram' },
    { value: 'model', label: '3D model' },
    { value: 'scene', label: '3D scene' },
    { value: 'file', label: 'File' },
  ],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasArtifactsQuery = useQuerySupport(['list_artifacts'])
    const canArtifacts = supports(ctx.discovery, artifactsRequirements)
    const artifactsQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canArtifacts && hasArtifactsQuery,
      queryKey: queryKeys.artifacts,
      queryFn: () => ctx.api.list_artifacts(null, null),
      select: latestArtifacts,
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canArtifacts || !artifactsQ.data?.length) return EMPTY_ROWS
      return artifactsQ.data.map((a) => {
        const metaParts = [
          a.name !== a.title ? a.name : null,
          a.pages ? `${a.pages} ${a.pages === 1 ? 'page' : 'pages'}` : null,
          fmtBytes(a.bytes),
          a.version > 1 ? `v${a.version}` : null,
        ].filter(Boolean)
        return {
          key: `artifact:${a.call_id}`,
          id: a.call_id,
          type: 'artifact',
          sub: a.kind || undefined,
          title: a.title || a.name || 'Untitled artifact',
          meta: metaParts.join(' · ') || null,
          project: (a.project ?? ctx.projectsBySession.get(a.session)) ?? undefined,
          updatedAt: a.created_at > 1_000_000_000_000 ? a.created_at : a.created_at * 1000,
          open: () => void ctx.navigate({ to: '/artifacts/$callId', params: { callId: a.call_id } }),
          popout: ctx.canPopout ? () => void openPopout({ kind: 'artifact', callId: a.call_id }) : undefined,
          attachRef: toRef({ kind: 'artifact', artifact: a }),
          raw: { kind: 'artifact', artifact: a },
        }
      })
    }, [canArtifacts, artifactsQ.data, ctx.projectsBySession, ctx.navigate, ctx.canPopout])

    const loading = canArtifacts && artifactsQ.isPending
    const fetching = canArtifacts && artifactsQ.isFetching
    const error = artifactsQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canArtifacts }),
      [rows, loading, fetching, error, canArtifacts],
    )
  },
}
