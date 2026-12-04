import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useCallback, useEffect } from 'react'
import { useQuerySupport } from '@/rpc/capabilities'
import { resolveDefaultProject } from '@/lib/cross-space'
import { lastProject, useActiveLens } from '@/lib/lens'
import { useApi } from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { on } from '@/store/sessions'
import { WHITEBOARD_KIND, wbRpc } from './wire'

export const whiteboardsKey = ['whiteboards'] as const

/** 218: every whiteboard, newest update first; `document.changed@1` invalidates it. `enabled: false` skips the fetch. */
export function useWhiteboards(limit = 500, enabled = true) {
  const canQuery = useQuerySupport(['doc_list'])
  const api = useApi()
  const qc = useQueryClient()
  useEffect(() => on('document.changed@1', 'DocumentChanged', () => void qc.invalidateQueries({ queryKey: whiteboardsKey })), [qc])
  return useQuery({
    enabled: canQuery && enabled,
    queryKey: [...whiteboardsKey, limit],
    queryFn: async () =>
      (await api.doc_list(WHITEBOARD_KIND, limit)).sort((a, b) => Number(b.updated_ms - a.updated_ms)),
  })
}

/** 218: creates a whiteboard (`whiteboard_create`) and resolves to its doc id; files to the active Space's default project. */
export function useCreateWhiteboard(): (title?: string, project?: string | null) => Promise<string> {
  const client = useConnection((s) => s.client)
  const api = useConnection((s) => s.api)
  const activeLens = useActiveLens()
  const qc = useQueryClient()
  return useCallback(
    async (title?: string, project?: string | null) => {
      if (!client) throw new Error('not connected')
      const resolvedProject =
        project !== undefined
          ? project
          : resolveDefaultProject(activeLens, { lastProject: lastProject(activeLens.id) })
      const { doc } = await wbRpc(client).create(title ?? null)
      if (resolvedProject && api?.doc_set_project) {
        await api.doc_set_project(doc, resolvedProject).catch(() => undefined)
      }
      void qc.invalidateQueries({ queryKey: whiteboardsKey })
      return doc
    },
    [client, api, activeLens, qc],
  )
}
