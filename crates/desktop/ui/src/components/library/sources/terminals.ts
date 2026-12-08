import { useQuery } from '@tanstack/react-query'
import { Terminal } from 'lucide-react'
import { useMemo, useState } from 'react'
import { nodeTerminalRequirements } from '@/components/cloud/requirements'
import {
  createUserTerminal,
  formatTerminalError,
  terminalNodes,
} from '@/components/sidebar/CreateTerminal'
import { keys as taskKeys } from '@/components/tasks/queries'
import { toRef } from '@/lib/attach'
import { useLiveUserTerminals } from '@/lib/liveTerminals'
import { notify as toast } from '@/lib/notify'
import { openPopout } from '@/lib/popout'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { terminalKey, type UserTerminal } from '@/store/terminals'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

/** Track first-seen timestamps for active session terminals so their sort order stays stable. */
const terminalSeenAt = new Map<string, number>()
function terminalSortMs(t: UserTerminal, index: number): number {
  const k = terminalKey(t)
  let ms = terminalSeenAt.get(k)
  if (ms === undefined) {
    ms = Date.now() - index
    terminalSeenAt.set(k, ms)
  }
  return ms
}

export const terminalsSource: LibrarySource = {
  type: 'terminal',
  label: 'Terminals',
  singular: 'Terminal',
  icon: Terminal,
  tint: 'bg-[var(--project-slate)]/16 text-[var(--project-slate)]',
  aliases: ['terminals', 'term'],
  global: true,
  subTypes: [
    { value: 'live', label: 'Live' },
    { value: 'node', label: 'Node' },
  ],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasMeshQuery = useQuerySupport(['mesh_status'])
    const canTerminals = supports(ctx.discovery, nodeTerminalRequirements)
    const canMesh = canTerminals && hasMeshQuery
    const userTerminals = useLiveUserTerminals(ctx.api, canTerminals)
    const [launchingNode, setLaunchingNode] = useState<string | null>(null)

    // Mesh launch nodes are fetched lazily only when the `terminal` chip/token is explicitly active.
    const loadMesh = ctx.typeSelected
    const meshQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canMesh && loadMesh,
      queryKey: taskKeys.mesh,
      queryFn: () => ctx.api.mesh_status(),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canTerminals) return EMPTY_ROWS
      if (userTerminals.length === 0 && !(loadMesh && meshQ.data)) return EMPTY_ROWS
      const out: LibraryRow[] = []

      userTerminals.forEach((t, idx) => {
        const key = terminalKey(t)
        out.push({
          key: `terminal:session:${key}`,
          id: key,
          type: 'terminal',
          sub: 'live',
          title: t.name,
          meta: t.node || 'local',
          updatedAt: terminalSortMs(t, idx),
          statusTone: 'live',
          badge: 'active',
          // Full page (`/terminal/$engine/$shell`), never `openTerminalPane`: that opens a pane inset beside an
          // unrelated chat on desktop and replaces the Library with it.
          open: () =>
            void ctx.navigate({
              to: '/terminal/$engine/$shell',
              params: { engine: t.engine, shell: t.shell },
              search: { name: t.name },
            }),
          popout: ctx.canPopout
            ? () =>
                void openPopout({
                  kind: 'node-terminal',
                  engine: t.engine,
                  shell: t.shell,
                  name: t.name,
                  ownsShell: false,
                })
            : undefined,
          attachRef: toRef({ kind: 'terminal', terminal: t }),
          raw: { kind: 'terminal-session', terminal: t },
        })
      })

      if (loadMesh && meshQ.data) {
        for (const node of terminalNodes(meshQ.data)) {
          const nodeKey = node.self ? 'self' : node.id
          out.push({
            key: `terminal:node:${node.id || 'self'}`,
            id: node.id || 'self',
            type: 'terminal',
            sub: 'node',
            title: node.name,
            meta: node.status || (node.reachable ? 'Launch shell' : 'unreachable'),
            updatedAt: 0,
            statusTone: node.reachable ? 'live' : null,
            badge: node.reachable ? 'reachable' : 'offline',
            busy: launchingNode === nodeKey,
            open: () => {
              if (!node.reachable || launchingNode !== null) return
              setLaunchingNode(nodeKey)
              void createUserTerminal(ctx.api, node, undefined, { skipOpen: true })
                .then(
                  (t) =>
                    void ctx.navigate({
                      to: '/terminal/$engine/$shell',
                      params: { engine: t.engine, shell: t.shell },
                      search: { name: t.name },
                    }),
                )
                .catch((e: unknown) => toast.error(formatTerminalError(e, node)))
                .finally(() => setLaunchingNode(null))
            },
            raw: { kind: 'terminal-node', node },
          })
        }
      }

      return out.length > 0 ? out : EMPTY_ROWS
    }, [canTerminals, userTerminals, loadMesh, meshQ.data, launchingNode, ctx.api, ctx.navigate, ctx.canPopout])

    const fetching = loadMesh && canMesh && meshQ.isFetching
    const loadingNotice = loadMesh && canMesh && meshQ.isPending ? 'Loading mesh terminal nodes…' : null
    const error = meshQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading: false, fetching, loadingNotice, error, available: canTerminals }),
      [rows, fetching, loadingNotice, error, canTerminals],
    )
  },
}
