import { FolderOpen } from 'lucide-react'
import { useMemo } from 'react'
import { useArtifactList } from '@/components/artifacts/List'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { toRef } from '@/lib/attach'
import { fmtBytes } from '@/lib/files'
import { openPopout } from '@/lib/popout'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'

/** Collapse artifact versions by `(session, name)` keeping the latest version head (mirrors `artifacts/List.tsx`). */
function latestArtifacts(all: readonly Artifact[]): Artifact[] {
  const byLineage = new Map<string, Artifact>()
  for (const a of all) {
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
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const canArtifacts = supports(ctx.discovery, artifactsRequirements)
    const artifactsQ = useArtifactList()

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canArtifacts) return []
      return latestArtifacts(artifactsQ.data ?? []).map((a) => {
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
          project: ctx.projectsBySession.get(a.session),
          updatedAt: a.created_at > 1_000_000_000_000 ? a.created_at : a.created_at * 1000,
          open: () => void ctx.navigate({ to: '/artifacts/$callId', params: { callId: a.call_id } }),
          popout: ctx.canPopout ? () => void openPopout({ kind: 'artifact', callId: a.call_id }) : undefined,
          attachRef: toRef({ kind: 'artifact', artifact: a }),
          raw: { kind: 'artifact', artifact: a },
        }
      })
    }, [canArtifacts, artifactsQ.data, ctx.projectsBySession, ctx.navigate, ctx.canPopout])

    return {
      rows,
      loading: canArtifacts && artifactsQ.isPending,
      fetching: canArtifacts && artifactsQ.isFetching,
      error: artifactsQ.error ?? undefined,
      available: canArtifacts,
    }
  },
}
