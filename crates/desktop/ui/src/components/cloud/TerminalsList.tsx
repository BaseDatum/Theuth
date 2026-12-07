import { useNavigate } from '@tanstack/react-router'
import { useQueryClient } from '@tanstack/react-query'
import { AppWindow, Loader2, Plus, Power, Terminal } from 'lucide-react'
import { useState } from 'react'
import { useCreateDrag, useViewDrag } from '@/components/chat/Panes'
import { SectionBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import {
  createUserTerminal,
  formatTerminalError,
  openTerminalPane,
  type TerminalNode,
  terminalNodes,
} from '@/components/sidebar/CreateTerminal'
import { useMesh } from '@/components/tasks/queries'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { type DropPlacement } from '@/lib/panes'
import { endLiveTerminal, endNeedsConfirm, useLiveUserTerminals } from '@/lib/liveTerminals'
import { canPopout, openPopout } from '@/lib/popout'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import {
  terminalKey,
  terminalName,
  terminalPath,
  type UserTerminal,
  useUserTerminals,
} from '@/store/terminals'

function NodeRow({
  node,
  busy,
  disabled,
  onLaunch,
}: {
  node: TerminalNode
  busy: boolean
  disabled: boolean
  onLaunch(node: TerminalNode, placement?: DropPlacement): void
}) {
  const drag = useCreateDrag(
    terminalName(node.name),
    (placement) => onLaunch(node, placement),
    { disabled },
  )
  return (
    <li className="flex items-center gap-2 rounded-[10px] px-2.5 hover:bg-layer-2">
      <button
        type="button"
        data-terminal-node={node.id || 'self'}
        disabled={disabled}
        className="flex min-w-0 flex-1 items-center gap-2.5 py-2.5 text-left text-sm disabled:pointer-events-none disabled:opacity-50"
        {...drag}
        onClick={() => onLaunch(node)}
      >
        {busy ? (
          <Loader2 className="size-3.5 shrink-0 animate-spin text-fg-secondary" aria-hidden />
        ) : (
          <span
            className={cn(
              'size-2 shrink-0 rounded-full',
              node.reachable ? 'bg-success' : 'ring-1 ring-fg-tertiary ring-inset',
            )}
            aria-hidden
          />
        )}
        <span className="min-w-0 flex-1 truncate font-medium">{node.name}</span>
        {node.status && (
          <span
            className={cn(
              'shrink-0 text-xs text-fg-tertiary',
              node.status === 'via relay' && 'rounded-full border border-border px-1.5 py-0.5 text-[11px]',
            )}
          >
            {node.status}
          </span>
        )}
      </button>
    </li>
  )
}

function SessionTerminalRow({
  terminal,
  nodeName,
  ending,
  onOpen,
  onEnd,
}: {
  terminal: UserTerminal
  /** The node's name when the mesh names it, else the row's own label. */
  nodeName: string
  ending: boolean
  onOpen(terminal: UserTerminal): void
  onEnd(terminal: UserTerminal): void
}) {
  const drag = useViewDrag(terminalPath(terminal), terminal.name)
  const allowWindow = canPopout()
  return (
    <li className="group flex items-center gap-2 rounded-[10px] px-2.5 hover:bg-layer-2">
      <button
        type="button"
        data-user-terminal={terminalKey(terminal)}
        className="flex min-w-0 flex-1 items-center gap-2.5 py-2 text-left text-sm"
        {...drag}
        onClick={() => onOpen(terminal)}
      >
        <Terminal className="size-4 shrink-0 text-fg-tertiary" aria-hidden />
        <span className="min-w-0 flex-1 truncate">{terminal.name}</span>
        <span className="shrink-0 text-xs text-fg-tertiary">{nodeName}</span>
      </button>
      {allowWindow && (
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Open in new window"
          title="Open in new window"
          className="opacity-0 group-hover:opacity-100 focus:opacity-100 pointer-coarse:opacity-100"
          onClick={() =>
            void openPopout({
              kind: 'node-terminal',
              engine: terminal.engine,
              shell: terminal.shell,
              name: terminal.name,
              ownsShell: false,
            })
          }
        >
          <AppWindow className="size-4" />
        </Button>
      )}
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="End terminal"
        title="End terminal"
        disabled={ending}
        className="opacity-0 group-hover:opacity-100 focus:opacity-100 pointer-coarse:opacity-100"
        onClick={() => onEnd(terminal)}
      >
        {ending ? <Loader2 className="size-4 animate-spin" /> : <Power className="size-4" />}
      </Button>
    </li>
  )
}

/** `/terminals`: Library tab listing reachable mesh nodes to launch a shell on, and this session's user terminals. */
export function TerminalsList() {
  const api = useApi()
  const navigate = useNavigate()
  const { data: mesh } = useMesh()
  const qc = useQueryClient()
  const terminals = useLiveUserTerminals(api)
  const records = useUserTerminals((s) => s.terminals)
  const nodes = terminalNodes(mesh)
  const localNode = nodes[0]!

  const [pending, setPending] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [confirming, setConfirming] = useState<UserTerminal | null>(null)
  const [ending, setEnding] = useState<ReadonlySet<string>>(new Set())

  const end = (t: UserTerminal) => {
    const key = terminalKey(t)
    setConfirming(null)
    setEnding((s) => new Set(s).add(key))
    void endLiveTerminal(api, qc, t, mesh?.self_id).finally(() =>
      setEnding((s) => {
        const next = new Set(s)
        next.delete(key)
        return next
      }),
    )
  }
  /** The node's name for a row: a peer's or this machine's from the mesh, else what the row carries. */
  const nodeName = (t: UserTerminal) => nodes.find((n) => (t.engine ? n.id === t.engine : n.self))?.name ?? t.node

  const launch = (node: TerminalNode, placement?: DropPlacement) => {
    if (!node.reachable || pending !== null) return
    const key = node.self ? 'self' : node.id
    setPending(key)
    setError(null)
    void createUserTerminal(api, node, navigate, { placement })
      .catch((e: unknown) => {
        setError(formatTerminalError(e, node))
      })
      .finally(() => {
        setPending(null)
      })
  }

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="library" />
      <SectionRow>
        <h1 className="text-sm font-semibold">Terminals</h1>
        <Button
          variant="ghost"
          size="sm"
          className="ml-auto"
          disabled={pending !== null}
          onClick={() => launch(localNode)}
        >
          <Plus /> New terminal
        </Button>
      </SectionRow>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-[768px] space-y-6 p-3">
          {error && (
            <div
              role="alert"
              className="rounded-md border border-danger-border/40 bg-danger-bg px-3 py-2 font-mono text-xs break-words text-danger"
            >
              {error}
            </div>
          )}

          <section aria-labelledby="terminals-nodes-heading">
            <h2 id="terminals-nodes-heading" className="px-2.5 pb-1 text-xs font-medium text-fg-tertiary">
              Launch terminal on
            </h2>
            <ul>
              {nodes.map((node) => {
                const key = node.self ? 'self' : node.id
                return (
                  <NodeRow
                    key={key}
                    node={node}
                    busy={pending === key}
                    disabled={!node.reachable || pending !== null}
                    onLaunch={launch}
                  />
                )
              })}
            </ul>
          </section>

          <section aria-labelledby="terminals-session-heading">
            <h2 id="terminals-session-heading" className="px-2.5 pb-1 text-xs font-medium text-fg-tertiary">
              Session terminals
            </h2>
            {terminals.length === 0 ? (
              <p className="px-2.5 py-4 text-sm text-fg-tertiary">
                No live terminals. Pick a machine above or click New terminal to start a login shell.
              </p>
            ) : (
              <ul>
                {terminals.map((t) => (
                  <SessionTerminalRow
                    key={terminalKey(t)}
                    terminal={t}
                    nodeName={nodeName(t)}
                    ending={ending.has(terminalKey(t))}
                    onOpen={(term) => openTerminalPane(term, navigate)}
                    onEnd={(term) => (endNeedsConfirm(records, term) ? setConfirming(term) : end(term))}
                  />
                ))}
              </ul>
            )}
          </section>
        </div>
      </div>
      <AlertDialog open={confirming !== null} onOpenChange={(open) => !open && setConfirming(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>End this terminal?</AlertDialogTitle>
            <AlertDialogDescription>Anything running in it stops.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction variant="destructive" onClick={() => confirming && end(confirming)}>
              End terminal
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </article>
  )
}
