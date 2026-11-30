import { useNavigate, useRouter, useRouterState } from '@tanstack/react-router'
import { Check, Pencil, Plus, Search, Trash2 } from 'lucide-react'
import { type FormEvent, type KeyboardEvent as ReactKeyboardEvent, useEffect, useMemo, useRef, useState } from 'react'
import { navigateToWorkspace } from '@/components/chat/Panes'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { useSidebarActions, useSidebarIsMobile } from '@/components/ui/sidebar'
import { isApple, label } from '@/lib/chord'
import {
  nextWorkspaceName,
  usePanes,
  WORKSPACE_COLORS,
  workspacePaneCount,
  type WorkspaceRecord,
} from '@/lib/panes'
import { useShortcuts } from '@/lib/shortcuts'
import { cn } from '@/lib/utils'

function shortcutHintFor(index: number): string | null {
  if (index < 0 || index >= 9) return null
  return `${isApple() ? '⌘' : 'Ctrl+'}${index + 1}`
}

function paneCountLabel(count: number): string {
  if (count === 0) return 'Empty'
  return count === 1 ? '1 pane' : `${count} panes`
}

/** Keeps the active workspace's remembered full-screen route in sync with the outer router (no-op outside RouterProvider). */
function WorkspaceRouteTracker() {
  const router = useRouter({ warn: false })
  return router ? <ActiveWorkspaceRouteSync /> : null
}

function ActiveWorkspaceRouteSync() {
  const href = useRouterState({
    select: (s) => `${s.location.pathname}${s.location.searchStr ?? ''}`,
  })
  useEffect(() => {
    usePanes.getState().setActiveWorkspaceRoute(href)
  }, [href])
  return null
}

/** Mounted once in `__root`: owns the workspace switcher palette (`⌘\``), new-workspace dialog (`⌘⇧N`), and `⌘1`…`⌘9` switching. */
export function WorkspaceHost() {
  const navigate = useNavigate()
  const isMobile = useSidebarIsMobile()
  const { setOpenMobile } = useSidebarActions()
  const [switcherOpen, setSwitcherOpen] = useState(false)
  const [newOpen, setNewOpen] = useState(false)

  useEffect(() => {
    const onSwitcher = () => {
      if (isMobile) setOpenMobile(false)
      setNewOpen(false)
      setSwitcherOpen((prev) => !prev)
    }
    const onNew = () => {
      if (isMobile) setOpenMobile(false)
      setSwitcherOpen(false)
      setNewOpen(true)
    }
    const onSwitchIndex = (e: Event) => {
      const idx = (e as CustomEvent<{ index?: number }>).detail?.index
      if (typeof idx !== 'number') return
      const target = usePanes.getState().switchWorkspaceByIndex(idx)
      if (!target) return
      setSwitcherOpen(false)
      if (isMobile) setOpenMobile(false)
      navigateToWorkspace(navigate, target)
    }
    window.addEventListener('theuth:workspace-switcher', onSwitcher)
    window.addEventListener('theuth:new-workspace', onNew)
    window.addEventListener('theuth:switch-workspace', onSwitchIndex)
    return () => {
      window.removeEventListener('theuth:workspace-switcher', onSwitcher)
      window.removeEventListener('theuth:new-workspace', onNew)
      window.removeEventListener('theuth:switch-workspace', onSwitchIndex)
    }
  }, [isMobile, navigate, setOpenMobile])

  return (
    <>
      <WorkspaceRouteTracker />
      <WorkspaceSwitcherDialog
        open={switcherOpen}
        onOpenChange={setSwitcherOpen}
        onRequestNew={() => {
          setSwitcherOpen(false)
          setNewOpen(true)
        }}
      />
      <NewWorkspaceDialog open={newOpen} onOpenChange={setNewOpen} />
    </>
  )
}

export function WorkspaceSwitcherDialog({
  open,
  onOpenChange,
  onRequestNew,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  onRequestNew(): void
}) {
  const navigate = useNavigate()
  const workspaces = usePanes((s) => s.workspaces)
  const activeWorkspaceId = usePanes((s) => s.activeWorkspaceId)
  const liveWs = usePanes((s) => s.ws)
  const newWorkspaceChord = useShortcuts((s) => s.chords['new-workspace'])

  const [query, setQuery] = useState('')
  const [highlight, setHighlight] = useState(0)
  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameValue, setRenameValue] = useState('')
  const [contextMenu, setContextMenu] = useState<{ id: string; x: number; y: number } | null>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const renameRef = useRef<HTMLInputElement>(null)

  const indexed = useMemo(
    () => workspaces.map((ws, index) => ({ ws, index })),
    [workspaces],
  )
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return indexed
    return indexed.filter(({ ws }) => ws.name.toLowerCase().includes(q))
  }, [indexed, query])

  // Total selectable entries: filtered workspaces + trailing "New workspace…" action.
  const totalItems = filtered.length + 1
  const canDelete = workspaces.length > 1

  useEffect(() => {
    if (!open) {
      setQuery('')
      setRenamingId(null)
      setContextMenu(null)
      return
    }
    const activeIdx = workspaces.findIndex((w) => w.id === activeWorkspaceId)
    setHighlight(activeIdx >= 0 ? activeIdx : 0)
    const id = requestAnimationFrame(() => inputRef.current?.focus())
    return () => cancelAnimationFrame(id)
  }, [open]) // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    setHighlight((h) => Math.min(Math.max(0, h), Math.max(0, totalItems - 1)))
  }, [totalItems])

  useEffect(() => {
    if (!renamingId) return
    const id = requestAnimationFrame(() => {
      renameRef.current?.focus()
      renameRef.current?.select()
    })
    return () => cancelAnimationFrame(id)
  }, [renamingId])

  useEffect(() => {
    if (!contextMenu) return
    const close = () => setContextMenu(null)
    window.addEventListener('pointerdown', close)
    return () => window.removeEventListener('pointerdown', close)
  }, [contextMenu])

  const switchTo = (ws: WorkspaceRecord) => {
    const target = usePanes.getState().switchWorkspace(ws.id)
    onOpenChange(false)
    if (target) navigateToWorkspace(navigate, target)
  }

  const startRename = (ws: WorkspaceRecord) => {
    setContextMenu(null)
    setRenamingId(ws.id)
    setRenameValue(ws.name)
  }

  const commitRename = () => {
    if (renamingId && renameValue.trim()) {
      usePanes.getState().renameWorkspace(renamingId, renameValue)
    }
    setRenamingId(null)
  }

  const handleDelete = (ws: WorkspaceRecord) => {
    setContextMenu(null)
    if (!canDelete) return
    const wasActive = ws.id === usePanes.getState().activeWorkspaceId
    const ok = usePanes.getState().deleteWorkspace(ws.id)
    if (ok && wasActive) {
      const next = usePanes.getState()
      const activeRec = next.workspaces.find((w) => w.id === next.activeWorkspaceId)
      if (activeRec) navigateToWorkspace(navigate, activeRec)
    }
  }

  const onFilterKeyDown = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      setHighlight((h) => (h + 1) % totalItems)
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setHighlight((h) => (h - 1 + totalItems) % totalItems)
    } else if (e.key === 'Enter') {
      e.preventDefault()
      if (highlight < filtered.length) {
        switchTo(filtered[highlight]!.ws)
      } else {
        onRequestNew()
      }
    }
  }

  const contextRecord = contextMenu ? workspaces.find((w) => w.id === contextMenu.id) ?? null : null

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        aria-label="Switch workspace"
        className="top-[22%] max-w-md translate-y-0 gap-0 overflow-hidden rounded-xl p-0 shadow-xl"
        onOpenAutoFocus={(e) => e.preventDefault()}
      >
        <DialogHeader className="sr-only">
          <DialogTitle>Switch workspace</DialogTitle>
          <DialogDescription>Filter and switch between named workspaces, rename, delete, or create a new one.</DialogDescription>
        </DialogHeader>
        <div className="flex items-center gap-2 border-b border-border px-3 py-2.5">
          <Search className="size-4 shrink-0 text-fg-tertiary" aria-hidden />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value)
              setHighlight(0)
            }}
            onKeyDown={onFilterKeyDown}
            placeholder="Switch workspace…"
            aria-label="Filter workspaces"
            className="w-full bg-transparent text-sm text-fg-primary outline-none placeholder:text-fg-tertiary"
          />
        </div>

        <ul role="listbox" aria-label="Workspaces" className="max-h-72 overflow-y-auto p-1.5">
          {filtered.length === 0 && (
            <li className="px-3 py-4 text-center text-xs text-fg-tertiary">No matching workspaces</li>
          )}
          {filtered.map(({ ws, index }, i) => {
            const isActive = ws.id === activeWorkspaceId
            const isHighlighted = highlight === i
            const count = workspacePaneCount(ws, liveWs, activeWorkspaceId)
            const hint = shortcutHintFor(index)
            const isRenaming = renamingId === ws.id

            return (
              <li
                key={ws.id}
                role="option"
                aria-selected={isActive}
                data-workspace-item={ws.id}
                onMouseEnter={() => setHighlight(i)}
                onContextMenu={(e) => {
                  e.preventDefault()
                  setContextMenu({ id: ws.id, x: e.clientX, y: e.clientY })
                }}
                className={cn(
                  'group flex items-center gap-2.5 rounded-lg px-2.5 py-2 text-sm transition-colors',
                  isHighlighted ? 'bg-accent text-accent-foreground' : 'text-fg-primary hover:bg-accent/60',
                )}
              >
                <span
                  className={cn('size-2 shrink-0 rounded-full', !ws.color && 'opacity-0')}
                  style={ws.color ? { backgroundColor: ws.color } : undefined}
                  aria-hidden
                />
                {isRenaming ? (
                  <input
                    ref={renameRef}
                    type="text"
                    value={renameValue}
                    aria-label={`Rename ${ws.name}`}
                    onChange={(e) => setRenameValue(e.target.value)}
                    onBlur={commitRename}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        commitRename()
                      } else if (e.key === 'Escape') {
                        e.preventDefault()
                        e.stopPropagation()
                        setRenamingId(null)
                      }
                    }}
                    className="h-6 min-w-0 flex-1 rounded border border-border bg-background px-1.5 text-sm text-fg-primary outline-none"
                  />
                ) : (
                  <button
                    type="button"
                    className="flex min-w-0 flex-1 items-center gap-2 text-left outline-none"
                    onClick={() => switchTo(ws)}
                  >
                    <span className="truncate font-medium">{ws.name}</span>
                    {isActive && <Check className="size-3.5 shrink-0 text-fg-secondary" aria-label="Active" />}
                    <span className="ml-auto shrink-0 text-xs text-fg-tertiary">{paneCountLabel(count)}</span>
                  </button>
                )}

                {!isRenaming && (
                  <div className="flex shrink-0 items-center gap-0.5">
                    <button
                      type="button"
                      aria-label={`Rename ${ws.name}`}
                      title="Rename"
                      onClick={(e) => {
                        e.stopPropagation()
                        startRename(ws)
                      }}
                      className="rounded p-1 text-fg-tertiary opacity-0 transition-opacity hover:bg-background/70 hover:text-fg-primary focus-visible:opacity-100 group-hover:opacity-100"
                    >
                      <Pencil className="size-3.5" />
                    </button>
                    <button
                      type="button"
                      aria-label={`Delete ${ws.name}`}
                      title={canDelete ? 'Delete' : 'Cannot delete the last workspace'}
                      disabled={!canDelete}
                      onClick={(e) => {
                        e.stopPropagation()
                        handleDelete(ws)
                      }}
                      className="rounded p-1 text-fg-tertiary opacity-0 transition-opacity hover:bg-background/70 hover:text-danger focus-visible:opacity-100 disabled:pointer-events-none disabled:opacity-25 group-hover:opacity-100"
                    >
                      <Trash2 className="size-3.5" />
                    </button>
                    {hint && (
                      <kbd className="ml-1 rounded border border-border/80 bg-surface-muted px-1.5 py-0.5 font-mono text-[11px] text-fg-tertiary">
                        {hint}
                      </kbd>
                    )}
                  </div>
                )}
              </li>
            )
          })}
        </ul>

        <div className="border-t border-border p-1.5">
          <button
            type="button"
            data-workspace-new=""
            onMouseEnter={() => setHighlight(filtered.length)}
            onClick={onRequestNew}
            className={cn(
              'flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-sm text-fg-secondary transition-colors',
              highlight === filtered.length ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/60 hover:text-fg-primary',
            )}
          >
            <Plus className="size-4 shrink-0" />
            <span className="flex-1">New workspace…</span>
            {newWorkspaceChord && (
              <kbd className="rounded border border-border/80 bg-surface-muted px-1.5 py-0.5 font-mono text-[11px] text-fg-tertiary">
                {label(newWorkspaceChord)}
              </kbd>
            )}
          </button>
        </div>

        {contextMenu && contextRecord && (
          <div
            role="menu"
            data-workspace-context-menu=""
            style={{ position: 'fixed', left: contextMenu.x, top: contextMenu.y }}
            onPointerDown={(e) => e.stopPropagation()}
            className="z-[60] min-w-44 rounded-lg border border-border bg-popover p-1 text-popover-foreground shadow-lg"
          >
            <button
              type="button"
              role="menuitem"
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-accent"
              onClick={() => startRename(contextRecord)}
            >
              <Pencil className="size-3.5" /> Rename
            </button>
            <div className="my-1 px-2 py-1">
              <div className="mb-1.5 text-[11px] text-fg-tertiary">Colour</div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  aria-label="No colour"
                  onClick={() => {
                    usePanes.getState().setWorkspaceColor(contextRecord.id, undefined)
                    setContextMenu(null)
                  }}
                  className={cn(
                    'flex size-4 items-center justify-center rounded-full border border-border text-[9px] text-fg-tertiary',
                    !contextRecord.color && 'ring-2 ring-ring ring-offset-1',
                  )}
                >
                  ×
                </button>
                {WORKSPACE_COLORS.map((c) => (
                  <button
                    key={c}
                    type="button"
                    aria-label={`Colour ${c}`}
                    style={{ backgroundColor: c }}
                    onClick={() => {
                      usePanes.getState().setWorkspaceColor(contextRecord.id, c)
                      setContextMenu(null)
                    }}
                    className={cn(
                      'size-4 rounded-full',
                      contextRecord.color === c && 'ring-2 ring-ring ring-offset-1',
                    )}
                  />
                ))}
              </div>
            </div>
            <div className="my-1 h-px bg-border" />
            <button
              type="button"
              role="menuitem"
              disabled={!canDelete}
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-danger hover:bg-accent disabled:pointer-events-none disabled:opacity-40"
              onClick={() => handleDelete(contextRecord)}
            >
              <Trash2 className="size-3.5" /> Delete
            </button>
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}

export function NewWorkspaceDialog({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange(open: boolean): void
}) {
  const navigate = useNavigate()
  const workspaces = usePanes((s) => s.workspaces)
  const [name, setName] = useState('')
  const [color, setColor] = useState<string | undefined>(undefined)
  const inputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) return
    setName(nextWorkspaceName(usePanes.getState().workspaces))
    setColor(undefined)
    const id = requestAnimationFrame(() => {
      inputRef.current?.focus()
      inputRef.current?.select()
    })
    return () => cancelAnimationFrame(id)
  }, [open])

  const nextHint = shortcutHintFor(workspaces.length)

  const submit = (e: FormEvent) => {
    e.preventDefault()
    const created = usePanes.getState().createWorkspace(name, { color, activate: true })
    onOpenChange(false)
    navigateToWorkspace(navigate, created)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-sm rounded-xl p-5" onOpenAutoFocus={(e) => e.preventDefault()}>
        <DialogHeader>
          <DialogTitle className="text-sm font-semibold">New workspace</DialogTitle>
          <DialogDescription className="text-xs text-fg-secondary">
            Starts empty with no panes. Drag chats or views from the sidebar to build its layout.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="flex flex-col gap-3.5">
          <div className="flex flex-col gap-1.5">
            <label htmlFor="new-workspace-name" className="text-xs font-medium text-fg-secondary">
              Name
            </label>
            <Input
              id="new-workspace-name"
              ref={inputRef}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={nextWorkspaceName(workspaces)}
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Colour</span>
            <div className="flex items-center gap-2">
              <button
                type="button"
                aria-label="No colour"
                onClick={() => setColor(undefined)}
                className={cn(
                  'flex size-5 items-center justify-center rounded-full border border-border text-[10px] text-fg-tertiary',
                  !color && 'ring-2 ring-ring ring-offset-1',
                )}
              >
                ×
              </button>
              {WORKSPACE_COLORS.map((c) => (
                <button
                  key={c}
                  type="button"
                  aria-label={`Colour ${c}`}
                  style={{ backgroundColor: c }}
                  onClick={() => setColor(c)}
                  className={cn(
                    'size-5 rounded-full transition-transform hover:scale-105',
                    color === c && 'ring-2 ring-ring ring-offset-1',
                  )}
                />
              ))}
            </div>
          </div>

          {nextHint && (
            <div className="flex items-center gap-2 text-xs text-fg-tertiary">
              <kbd className="rounded border border-border bg-surface-muted px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary">
                {nextHint}
              </kbd>
              <span>next free shortcut slot</span>
            </div>
          )}

          <DialogFooter className="pt-1">
            <Button type="button" variant="outline" size="sm" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" size="sm">
              Create
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
