import { useQuery } from '@tanstack/react-query'
import { Archive } from 'lucide-react'
import { useMemo } from 'react'
import { fmtBytes } from '@/lib/files'
import { openPopout } from '@/lib/popout'
import { useQuerySupport } from '@/rpc/capabilities'
import {
  countUsableFormats,
  webArchiveRpc,
  type WebArchiveListItem,
} from '@/components/webarchive/types'
import type {
  LibraryRow,
  LibrarySource,
  LibrarySourceContext,
  LibrarySourceResult,
} from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

/** Derive the primary `sub:` classification for one web archive item (252 §6.5). */
function subForArchive(item: WebArchiveListItem): string {
  if (item.status === 'failed') return 'failed'
  if (item.status === 'partial') return 'partial'
  if (item.later) return 'later'
  if (item.read_at != null) return 'read'
  if (item.credentialed) return 'credentialed'
  return 'unread'
}

/** Map a `WebArchiveListItem` to a unified `LibraryRow`. */
export function webArchiveItemToLibraryRow(
  item: WebArchiveListItem,
  onOpen: () => void,
  opts?: {
    popout?: () => void
    onDelete?: () => Promise<void>
  },
): LibraryRow {
  const fmtCount = countUsableFormats(item.formats)
  const metaParts = [
    item.site,
    fmtCount > 0 ? `${fmtCount} formats` : null,
    item.bytes > 0 ? fmtBytes(item.bytes) : null,
    item.snapshots > 1 ? `${item.snapshots} snapshots` : null,
    item.status === 'partial' ? 'partial' : null,
  ].filter(Boolean)

  const statusTone: LibraryRow['statusTone'] =
    item.status === 'failed'
      ? 'error'
      : item.status === 'partial'
        ? 'warn'
        : item.offline_here
          ? 'live'
          : null

  const badge =
    item.status === 'failed'
      ? (item.why ?? '').toLowerCase().includes('login')
        ? 'needs sign-in'
        : 'failed'
      : item.status === 'partial'
        ? 'partial'
        : item.status === 'pending'
          ? 'capturing'
          : item.offline_here
            ? 'offline'
            : `on ${item.engine}`

  return {
    key: `archive:${item.id}`,
    id: item.id,
    type: 'archive',
    sub: subForArchive(item),
    title: item.title || item.url || 'Untitled archive',
    meta: metaParts.join(' · ') || null,
    project: item.project ?? undefined,
    updatedAt: item.captured_at > 1_000_000_000_000 ? item.captured_at : item.captured_at * 1000,
    badge,
    statusTone,
    tags: item.tags,
    open: onOpen,
    popout: opts?.popout,
    onDelete: opts?.onDelete,
    copyIdToast: 'Copied archive ID',
    raw: { kind: 'webarchive', item },
  }
}

export const webArchivesSource: LibrarySource = {
  type: 'archive',
  label: 'Web archives',
  singular: 'Web archive',
  icon: Archive,
  tint: 'bg-[var(--project-malachite)]/14 text-[var(--project-malachite)]',
  aliases: ['archives', 'webarchive', 'webarchives', 'saved'],
  subTypes: [
    { value: 'later', label: 'Later' },
    { value: 'unread', label: 'Unread' },
    { value: 'read', label: 'Read' },
    { value: 'partial', label: 'Partial' },
    { value: 'failed', label: 'Failed' },
    { value: 'credentialed', label: 'Signed-in' },
  ],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasRpc = useQuerySupport(['web_archive_list' as never])
    const rpc = useMemo(() => webArchiveRpc(ctx.api), [ctx.api])

    const listQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: hasRpc,
      queryKey: ['web-archive', 'library'],
      queryFn: () => rpc.list({ limit: 200 }),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      const items = listQ.data?.items
      if (!hasRpc || !items?.length) return EMPTY_ROWS
      return items.map((item) =>
        webArchiveItemToLibraryRow(
          item,
          () => {
            void ctx.navigate({ to: '/archives/$id', params: { id: item.id } })
          },
          {
            popout: ctx.canPopout
              ? () =>
                  void openPopout({
                    kind: 'tile',
                    tile: 'archive',
                    session: 'library',
                    props: { archiveId: item.id, title: item.title },
                  })
              : undefined,
            onDelete: async () => {
              await rpc.delete(item.id)
              await ctx.queryClient.invalidateQueries({ queryKey: ['web-archive'] })
            },
          },
        ),
      )
    }, [hasRpc, listQ.data, ctx.navigate, ctx.canPopout, ctx.queryClient, rpc])

    const loading = hasRpc && listQ.isPending
    const fetching = hasRpc && listQ.isFetching
    const error = listQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: hasRpc }),
      [rows, loading, fetching, error, hasRpc],
    )
  },
}
