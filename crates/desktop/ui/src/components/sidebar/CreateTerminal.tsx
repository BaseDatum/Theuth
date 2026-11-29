import { useNavigate } from '@tanstack/react-router'
import { Loader2, Terminal } from 'lucide-react'
import { type MouseEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { openCreatedInPane, useCreateDrag, useViewDrag } from '@/components/chat/Panes'
import { age } from '@/components/tasks/helpers'
import { useMesh } from '@/components/tasks/queries'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { SidebarMenuButton, SidebarMenuItem } from '@/components/ui/sidebar'
import { isMobileLayout } from '@/hooks/use-mobile'
import type { PressDragProps } from '@/hooks/use-press-drag'
import { type DropPlacement, usePanes } from '@/lib/panes'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { MeshStatus } from '@/rpc/bindings/method.nodes.output'
import {
  freshShellId,
  terminalKey,
  terminalName,
  terminalPath,
  useUserTerminals,
  type UserTerminal,
} from '@/store/terminals'

const ROW =
  'flex min-h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 py-1 text-left text-sm outline-hidden hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent disabled:pointer-events-none disabled:opacity-50 pointer-coarse:min-h-10'

export type TerminalNode = {
  /** Mesh id (`mesh_status.self_id` or a peer id); empty only before `mesh_status` loads. */
  id: string
  /** Node display name. */
  name: string
  self: boolean
  reachable: boolean
  status: string
}

export type EngineShellApi = {
  engine_shell(engine?: string | null, shell?: string | null): Promise<{ engine: string; shell: string }>
}

export type TerminalNavigate = (
  opts:
    | {
        to: '/terminal/$engine/$shell'
        params: { engine: string; shell: string }
        search: { name: string }
      }
    | {
        to: '/c/$session'
        params: { session: string }
      },
) => unknown

export type CreateTerminalOptions = {
  placement?: DropPlacement
  makeShellId?: () => string
  isMobile?: boolean
}

const errMessage = (e: unknown): string => {
  if (e instanceof Error) return e.message
  if (typeof e === 'object' && e !== null && 'message' in e && typeof (e as { message?: unknown }).message === 'string') {
    return (e as { message: string }).message
  }
  return String(e)
}

/** Format an RPC error from `engine_shell`, turning older-peer `-32015`/`-32601` errors into a clear update hint. */
export function formatTerminalError(e: unknown, node: Pick<TerminalNode, 'name'>): string {
  const code =
    typeof e === 'object' && e !== null && 'code' in e && typeof (e as { code?: unknown }).code === 'number'
      ? (e as { code: number }).code
      : undefined
  const msg = errMessage(e)
  if (
    code === -32015 ||
    code === -32601 ||
    /method not found/i.test(msg) ||
    /older(?: version of)? theuth/i.test(msg)
  ) {
    const machine = node.name.trim() || 'This machine'
    return `${machine} is running an older version of Theuth without terminal support — update Theuth on ${machine}.`
  }
  return msg
}

/**
 * Nodes shown in the Create terminal popover: this machine (always enabled), followed by every mesh peer
 * (reachable peers enabled, unreachable peers visible and disabled).
 */
export function terminalNodes(
  mesh: Pick<MeshStatus, 'self_id' | 'self_name' | 'peers'> | undefined,
  now = Date.now(),
): TerminalNode[] {
  const self: TerminalNode = {
    id: mesh?.self_id ?? '',
    name: mesh?.self_name?.trim() || 'This machine',
    self: true,
    reachable: true,
    status: 'this machine',
  }
  if (!mesh) return [self]
  const peers: TerminalNode[] = mesh.peers
    .filter((p) => p.id !== mesh.self_id)
    .map((p) => ({
      id: p.id,
      name: p.name?.trim() || p.id.slice(0, 8),
      self: false,
      reachable: p.reachable,
      status: !p.reachable
        ? p.last_seen_ms > 0
          ? `offline ${age(p.last_seen_ms, now)}`
          : 'offline'
        : p.path === 'relay'
          ? 'via relay'
          : p.path === 'lan'
            ? 'LAN'
            : '',
    }))
  return [self, ...peers]
}

/**
 * Open `terminal` in a workspace pane on `/terminal/$engine/$shell` (`NodeTerminal`), grouping sibling terminals
 * as tabs or placing at an explicit drag-drop `placement`. When `ws === null` on desktop/iPad and a chat exists,
 * re-enters the workspace via `pendingDrop`; otherwise (phone or no chat) navigates in-app to `/terminal/$engine/$shell`.
 */
export function openTerminalPane(
  terminal: UserTerminal,
  navigate?: TerminalNavigate,
  opts?: { placement?: DropPlacement; isMobile?: boolean },
): string | null {
  return openCreatedInPane(
    { kind: 'view', path: terminalPath(terminal), title: terminal.name },
    navigate,
    {
      placement: opts?.placement,
      isMobile: opts?.isMobile ?? isMobileLayout(),
      fallback: () =>
        void navigate?.({
          to: '/terminal/$engine/$shell',
          params: { engine: terminal.engine, shell: terminal.shell },
          search: { name: terminal.name },
        }),
    },
  )
}

/**
 * Create a user terminal on `node` via `api.engine_shell(engine, shell)`, store it in `useUserTerminals`,
 * and open a workspace pane on `/terminal/$engine/$shell`. Never calls `engine_terminal`, never creates a chat or job.
 */
export async function createUserTerminal(
  api: EngineShellApi,
  node: TerminalNode,
  navigate?: TerminalNavigate,
  optsOrMakeShellId?: CreateTerminalOptions | (() => string),
  placementArg?: DropPlacement,
): Promise<UserTerminal> {
  const makeShellId =
    typeof optsOrMakeShellId === 'function' ? optsOrMakeShellId : (optsOrMakeShellId?.makeShellId ?? freshShellId)
  const placement =
    typeof optsOrMakeShellId === 'function' ? placementArg : (optsOrMakeShellId?.placement ?? placementArg)
  const isMobile = typeof optsOrMakeShellId === 'function' ? undefined : optsOrMakeShellId?.isMobile
  const shell = makeShellId()
  const name = terminalName(node.name)
  let res: { engine: string; shell: string }
  try {
    res = await api.engine_shell(node.id || null, shell)
  } catch (e: unknown) {
    const formatted = formatTerminalError(e, node)
    if (formatted !== errMessage(e)) throw new Error(formatted, { cause: e })
    throw e
  }
  const terminal: UserTerminal = {
    engine: res?.engine || node.id,
    shell: res?.shell || shell,
    name,
    node: node.name,
  }
  useUserTerminals.getState().add(terminal)
  openTerminalPane(terminal, navigate, { placement, isMobile })
  return terminal
}

function TerminalNodeItem({
  node,
  busy,
  disabled,
  onCreate,
}: {
  node: TerminalNode
  busy: boolean
  disabled: boolean
  onCreate(node: TerminalNode, placement?: DropPlacement): void
}) {
  const drag = useCreateDrag(
    terminalName(node.name),
    (placement) => {
      onCreate(node, placement)
    },
    { disabled },
  )
  return (
    <li>
      <button
        type="button"
        data-terminal-node={node.id || 'self'}
        disabled={disabled}
        className={ROW}
        {...drag}
        onClick={() => onCreate(node)}
      >
        {busy ? (
          <Loader2 className="size-3 shrink-0 animate-spin text-fg-secondary" aria-hidden />
        ) : (
          <span
            className={cn(
              'size-1.5 shrink-0 rounded-full',
              node.reachable ? 'bg-success' : 'ring-1 ring-fg-tertiary ring-inset',
            )}
            aria-hidden
          />
        )}
        <span className="min-w-0 flex-1 truncate">{node.name}</span>
        {node.status && (
          <span
            className={cn(
              'shrink-0 text-[11px] text-fg-tertiary',
              node.status === 'via relay' && 'rounded-full border border-border px-1.5',
            )}
          >
            {node.status}
          </span>
        )}
      </button>
    </li>
  )
}

function TerminalMenuItem({
  terminal,
  onOpen,
}: {
  terminal: UserTerminal
  onOpen(terminal: UserTerminal): void
}) {
  const drag = useViewDrag(terminalPath(terminal), terminal.name)
  return (
    <li>
      <button
        type="button"
        data-user-terminal={terminalKey(terminal)}
        className={ROW}
        {...drag}
        onClick={() => onOpen(terminal)}
      >
        <Terminal className="size-3.5 shrink-0 text-fg-secondary" aria-hidden />
        <span className="min-w-0 flex-1 truncate">{terminal.name}</span>
        <span className="shrink-0 text-[11px] text-fg-tertiary">{terminal.node}</span>
      </button>
    </li>
  )
}

/** Pure popover body: nodes to start a shell on, inline error (`role="alert"`), and terminals created this session. */
export function CreateTerminalMenu({
  nodes,
  terminals,
  pending,
  error,
  onCreate,
  onOpen,
}: {
  nodes: readonly TerminalNode[]
  terminals: readonly UserTerminal[]
  pending: string | null
  error: string | null
  onCreate(node: TerminalNode, placement?: DropPlacement): void
  onOpen(terminal: UserTerminal): void
}) {
  return (
    <div className="flex flex-col gap-0.5" data-create-terminal-menu>
      <div className="px-2 py-1 text-xs font-medium text-fg-secondary">New terminal on</div>
      <ul>
        {nodes.map((node) => {
          const key = node.self ? 'self' : node.id
          const busy = pending === key
          const disabled = !node.reachable || pending !== null
          return (
            <TerminalNodeItem
              key={key}
              node={node}
              busy={busy}
              disabled={disabled}
              onCreate={onCreate}
            />
          )
        })}
      </ul>
      {error && (
        <div
          role="alert"
          className="mt-1 rounded-md border border-danger-border/40 bg-danger-bg px-2 py-1.5 font-mono text-xs break-words text-danger"
        >
          {error}
        </div>
      )}
      {terminals.length > 0 && (
        <>
          <div className="my-1 h-px bg-border" />
          <div className="px-2 py-1 text-xs font-medium text-fg-secondary">Terminals</div>
          <ul>
            {terminals.map((t) => (
              <TerminalMenuItem key={terminalKey(t)} terminal={t} onOpen={onOpen} />
            ))}
          </ul>
        </>
      )}
    </div>
  )
}

type TriggerProps = PressDragProps & {
  onClick: (e: MouseEvent<HTMLElement>) => void
}

function CreateTerminalPopover({
  renderTrigger,
  wrap = (t) => t,
}: {
  renderTrigger(props: TriggerProps): ReactNode
  wrap?(trigger: ReactNode): ReactNode
}) {
  const [open, setOpen] = useState(false)
  const [pending, setPending] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const dragging = usePanes((s) => s.drag !== null)
  const dragged = useRef(false)
  useEffect(() => {
    if (dragging) dragged.current = open
    else if (dragged.current) {
      dragged.current = false
      setOpen(false)
    }
  }, [dragging, open])
  const api = useApi()
  const navigate = useNavigate()
  const { data: mesh } = useMesh()
  const terminals = useUserTerminals((s) => s.terminals)
  const nodes = terminalNodes(mesh)
  const localNode = nodes[0]!

  const handleOpenChange = (next: boolean) => {
    if (next && usePanes.getState().drag !== null) return
    setOpen(next)
    if (!next) setError(null)
  }

  const handleCreate = (node: TerminalNode, placement?: DropPlacement) => {
    if (!node.reachable || pending !== null) return
    const key = node.self ? 'self' : node.id
    setPending(key)
    setError(null)
    void createUserTerminal(api, node, navigate, { placement })
      .then(
        () => {
          setOpen(false)
        },
        (e: unknown) => {
          setError(formatTerminalError(e, node))
          setOpen(true)
        },
      )
      .finally(() => {
        setPending(null)
      })
  }

  const handleOpen = (terminal: UserTerminal) => {
    openTerminalPane(terminal, navigate)
    setOpen(false)
  }

  const dragTrigger = useCreateDrag(
    'New terminal',
    (placement) => {
      handleCreate(localNode, placement)
    },
    { disabled: pending !== null },
  )

  const singleLocalOnly = nodes.length === 1 && terminals.length === 0
  const triggerProps: TriggerProps = {
    ...dragTrigger,
    onClick: (e) => {
      if (usePanes.getState().drag !== null) {
        e.preventDefault()
        return
      }
      if (singleLocalOnly && !open) {
        e.preventDefault()
        handleCreate(localNode)
      }
    },
  }

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      {wrap(
        <PopoverTrigger
          asChild
          onKeyDown={(e) => {
            if (e.key === 'ArrowRight' && !open && usePanes.getState().drag === null) {
              e.preventDefault()
              setOpen(true)
            }
          }}
        >
          {renderTrigger(triggerProps)}
        </PopoverTrigger>,
      )}
      <PopoverContent
        side="right"
        align="start"
        className={cn('w-64 p-1', dragging && 'pointer-events-none invisible')}
      >
        <CreateTerminalMenu
          nodes={nodes}
          terminals={terminals}
          pending={pending}
          error={error}
          onCreate={handleCreate}
          onOpen={handleOpen}
        />
      </PopoverContent>
    </Popover>
  )
}

/** Expanded sidebar Terminals row. */
export function TerminalsRow({ className }: { className?: string }) {
  return (
    <SidebarMenuItem>
      <CreateTerminalPopover
        renderTrigger={(triggerProps) => (
          <SidebarMenuButton
            type="button"
            aria-label="Terminals"
            className={className}
            {...triggerProps}
          >
            <Terminal aria-hidden /> <span>Terminals</span>
          </SidebarMenuButton>
        )}
      />
    </SidebarMenuItem>
  )
}

/** Collapsed icon rail Terminals control. */
export function CreateTerminalRail({ itemClass, wrap }: { itemClass: string; wrap(trigger: ReactNode): ReactNode }) {
  return (
    <CreateTerminalPopover
      wrap={wrap}
      renderTrigger={(triggerProps) => (
        <button type="button" aria-label="Terminals" className={itemClass} {...triggerProps}>
          <Terminal className="size-[18px]" aria-hidden />
        </button>
      )}
    />
  )
}
