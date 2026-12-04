import { useNavigate, useRouter, useRouterState } from '@tanstack/react-router'
import { Archive, Check, Pencil, Plus, RotateCcw, Search, SlidersHorizontal, Trash2 } from 'lucide-react'
import { type FormEvent, type KeyboardEvent as ReactKeyboardEvent, useEffect, useMemo, useRef, useState } from 'react'
import { navigateToWorkspace } from '@/components/chat/Panes'
import { ArchiveSpaceDialog } from '@/components/workspaces/ArchiveSpaceDialog'
import { DeleteSpaceDialog } from '@/components/workspaces/DeleteSpaceDialog'
import { ProjectMultiSelect } from '@/components/workspaces/ProjectMultiSelect'
import { SpaceArchivedBanner } from '@/components/workspaces/SpaceArchivedBanner'
import { SpaceEditorDialog } from '@/components/workspaces/SpaceEditorDialog'
import { SpaceIconPicker } from '@/components/workspaces/SpaceIconPicker'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { useSidebarActions, useSidebarIsMobile } from '@/components/ui/sidebar'
import { isApple, label } from '@/lib/chord'
import {
  createSpace,
  MAIN_ID,
  restoreSpace,
  switchSpace,
  switchSpaceByIndex,
  updateSpace,
  useSpacesSync,
} from '@/lib/lens'
import { notify } from '@/lib/notify'
import {
  activeSpacesOf,
  nextWorkspaceName,
  usePanes,
  workspaceColorClass,
  workspacePaneCount,
  type WorkspaceRecord,
} from '@/lib/panes'
import { colorFor, ICONS } from '@/lib/project-style'
import { useShortcuts } from '@/lib/shortcuts'
import { cn } from '@/lib/utils'
import { ProjectColorPicker } from './ProjectStyle'

function shortcutHintFor(index: number): string | null {
  if (index < 0 || index >= 9) return null
  return `${isApple() ? '⌘' : 'Ctrl+'}${index + 1}`
}

function paneCountLabel(count: number): string {
  if (count === 0) return 'Empty'
  return count === 1 ? '1 pane' : `${count} panes`
}

/** Keeps the active space's remembered full-screen route in sync with the outer router (no-op outside RouterProvider). */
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

/** Mounted once in `__root`: owns replicated Spaces sync, switcher palette (`⌘\``), editor/lifecycle dialogs, and `⌘1`…`⌘9` switching. */
export function WorkspaceHost() {
  const navigate = useNavigate()
  const isMobile = useSidebarIsMobile()
  const { setOpenMobile } = useSidebarActions()
  const [switcherOpen, setSwitcherOpen] = useState(false)
  const [newOpen, setNewOpen] = useState(false)
  const [editId, setEditId] = useState<string | null>(null)
  const [archiveId, setArchiveId] = useState<string | null>(null)
  const [deleteId, setDeleteId] = useState<string | null>(null)

  useSpacesSync()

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
    const onEdit = (e: Event) => {
      const id = (e as CustomEvent<{ id?: string }>).detail?.id
      if (!id || id === MAIN_ID) return
      setSwitcherOpen(false)
      setEditId(id)
    }
    const onArchive = (e: Event) => {
      const id = (e as CustomEvent<{ id?: string }>).detail?.id
      if (!id || id === MAIN_ID) return
      setSwitcherOpen(false)
      setArchiveId(id)
    }
    const onDelete = (e: Event) => {
      const id = (e as CustomEvent<{ id?: string }>).detail?.id
      if (!id || id === MAIN_ID) return
      setSwitcherOpen(false)
      setDeleteId(id)
    }
    const onSwitchIndex = (e: Event) => {
      const idx = (e as CustomEvent<{ index?: number }>).detail?.index
      if (typeof idx !== 'number') return
      const target = switchSpaceByIndex(idx)
      if (!target) return
      setSwitcherOpen(false)
      if (isMobile) setOpenMobile(false)
      navigateToWorkspace(navigate, target)
    }
    window.addEventListener('theuth:workspace-switcher', onSwitcher)
    window.addEventListener('theuth:new-workspace', onNew)
    window.addEventListener('theuth:edit-space', onEdit)
    window.addEventListener('theuth:archive-space', onArchive)
    window.addEventListener('theuth:delete-space', onDelete)
    window.addEventListener('theuth:switch-workspace', onSwitchIndex)
    return () => {
      window.removeEventListener('theuth:workspace-switcher', onSwitcher)
      window.removeEventListener('theuth:new-workspace', onNew)
      window.removeEventListener('theuth:edit-space', onEdit)
      window.removeEventListener('theuth:archive-space', onArchive)
      window.removeEventListener('theuth:delete-space', onDelete)
      window.removeEventListener('theuth:switch-workspace', onSwitchIndex)
    }
  }, [isMobile, navigate, setOpenMobile])

  const navigateActive = () => {
    const next = usePanes.getState()
    const activeRec = next.workspaces.find((w) => w.id === next.activeWorkspaceId)
    if (activeRec) navigateToWorkspace(navigate, activeRec)
  }

  return (
    <>
      <WorkspaceRouteTracker />
      <SpaceArchivedBanner onSwitchToMain={navigateActive} />
      <WorkspaceSwitcherDialog
        open={switcherOpen}
        onOpenChange={setSwitcherOpen}
        onRequestNew={() => {
          setSwitcherOpen(false)
          setNewOpen(true)
        }}
        onRequestEdit={(id) => {
          setSwitcherOpen(false)
          setEditId(id)
        }}
        onRequestArchive={(id) => {
          setSwitcherOpen(false)
          setArchiveId(id)
        }}
        onRequestDelete={(id) => {
          setSwitcherOpen(false)
          setDeleteId(id)
        }}
      />
      <NewWorkspaceDialog open={newOpen} onOpenChange={setNewOpen} />
      <SpaceEditorDialog
        spaceId={editId}
        open={editId !== null}
        onOpenChange={(open) => {
          if (!open) setEditId(null)
        }}
        onRequestArchive={(id) => setArchiveId(id)}
        onRequestDelete={(id) => setDeleteId(id)}
      />
      <ArchiveSpaceDialog
        spaceId={archiveId}
        open={archiveId !== null}
        onOpenChange={(open) => {
          if (!open) setArchiveId(null)
        }}
        onArchived={(wasActive) => {
          if (wasActive) navigateActive()
        }}
      />
      <DeleteSpaceDialog
        spaceId={deleteId}
        open={deleteId !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteId(null)
        }}
        onDeleted={(wasActive) => {
          if (wasActive) navigateActive()
        }}
      />
    </>
  )
}

export function WorkspaceSwitcherDialog({
  open,
  onOpenChange,
  onRequestNew,
  onRequestEdit,
  onRequestArchive,
  onRequestDelete,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  onRequestNew(): void
  onRequestEdit?(id: string): void
  onRequestArchive?(id: string): void
  onRequestDelete?(id: string): void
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

  const activeList = useMemo(() => activeSpacesOf(workspaces), [workspaces])
  const archivedList = useMemo(
    () => workspaces.filter((w) => w.id !== MAIN_ID && w.status === 'archived'),
    [workspaces],
  )

  const indexedActive = useMemo(
    () => activeList.map((ws, index) => ({ ws, index })),
    [activeList],
  )
  const filteredActive = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return indexedActive
    return indexedActive.filter(({ ws }) => ws.name.toLowerCase().includes(q))
  }, [indexedActive, query])

  const filteredArchived = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return archivedList
    return archivedList.filter((ws) => ws.name.toLowerCase().includes(q))
  }, [archivedList, query])

  // Total keyboard-selectable entries: filtered active spaces + trailing "New space…" action.
  const totalItems = filteredActive.length + 1

  useEffect(() => {
    if (!open) {
      setQuery('')
      setRenamingId(null)
      setContextMenu(null)
      return
    }
    const activeIdx = activeList.findIndex((w) => w.id === activeWorkspaceId)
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
    switchSpace(ws.id)
    const target = usePanes.getState().workspaces.find((w) => w.id === ws.id)
    onOpenChange(false)
    if (target) navigateToWorkspace(navigate, target)
  }

  const startRename = (ws: WorkspaceRecord) => {
    if (ws.id === MAIN_ID) return
    setContextMenu(null)
    setRenamingId(ws.id)
    setRenameValue(ws.name)
  }

  const commitRename = () => {
    if (renamingId && renamingId !== MAIN_ID && renameValue.trim()) {
      void updateSpace(renamingId, { name: renameValue.trim() }).catch((err) =>
        notify.error(err instanceof Error ? err.message : String(err)),
      )
    }
    setRenamingId(null)
  }

  const requestDelete = (ws: WorkspaceRecord) => {
    setContextMenu(null)
    if (ws.id === MAIN_ID) return
    if (onRequestDelete) {
      onRequestDelete(ws.id)
    }
  }

  const requestArchive = (ws: WorkspaceRecord) => {
    setContextMenu(null)
    if (ws.id === MAIN_ID) return
    if (onRequestArchive) {
      onRequestArchive(ws.id)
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
      if (highlight < filteredActive.length) {
        switchTo(filteredActive[highlight]!.ws)
      } else {
        onRequestNew()
      }
    }
  }

  const contextRecord = contextMenu ? workspaces.find((w) => w.id === contextMenu.id) ?? null : null
  const contextIsMain = contextRecord?.id === MAIN_ID

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        aria-label="Switch space"
        className="top-[22%] max-w-md translate-y-0 gap-0 overflow-hidden rounded-xl p-0 shadow-xl"
        onOpenAutoFocus={(e) => e.preventDefault()}
      >
        <DialogHeader className="sr-only">
          <DialogTitle>Switch space</DialogTitle>
          <DialogDescription>Filter and switch between spaces, edit projects, archive, restore, or create a new space.</DialogDescription>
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
            placeholder="Switch space…"
            aria-label="Filter spaces"
            className="w-full bg-transparent text-sm text-fg-primary outline-none placeholder:text-fg-tertiary"
          />
        </div>

        <div className="max-h-80 overflow-y-auto p-1.5">
          <ul role="listbox" aria-label="Spaces">
            {filteredActive.length === 0 && filteredArchived.length === 0 && (
              <li className="px-3 py-4 text-center text-xs text-fg-tertiary">No matching spaces</li>
            )}
            {filteredActive.map(({ ws, index }, i) => {
              const isActive = ws.id === activeWorkspaceId
              const isMain = ws.id === MAIN_ID
              const isHighlighted = highlight === i
              const count = workspacePaneCount(ws, liveWs, activeWorkspaceId)
              const hint = shortcutHintFor(index)
              const isRenaming = renamingId === ws.id
              const wsColor = workspaceColorClass(ws.color)
              const SpaceIcon = ws.icon && ICONS[ws.icon] ? ICONS[ws.icon] : null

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
                  {SpaceIcon ? (
                    <SpaceIcon className={cn('size-3.5 shrink-0', colorFor(ws.color))} aria-hidden />
                  ) : (
                    <span
                      className={cn('size-2 shrink-0 rounded-full', wsColor ?? 'opacity-0')}
                      aria-hidden
                    />
                  )}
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
                      {!isMain && ws.projects && ws.projects.length > 0 && (
                        <span className="shrink-0 text-[11px] text-fg-tertiary">
                          {ws.projects.length === 1 ? ws.projects[0] : `${ws.projects.length} projects`}
                        </span>
                      )}
                      <span className="ml-auto shrink-0 text-xs text-fg-tertiary">{paneCountLabel(count)}</span>
                    </button>
                  )}

                  {!isRenaming && (
                    <div className="flex shrink-0 items-center gap-0.5">
                      {!isMain && onRequestEdit && (
                        <button
                          type="button"
                          aria-label={`Edit ${ws.name}`}
                          title="Edit space"
                          onClick={(e) => {
                            e.stopPropagation()
                            onRequestEdit(ws.id)
                          }}
                          className="rounded p-1 text-fg-tertiary opacity-0 transition-opacity hover:bg-background/70 hover:text-fg-primary focus-visible:opacity-100 group-hover:opacity-100"
                        >
                          <SlidersHorizontal className="size-3.5" />
                        </button>
                      )}
                      {!isMain && (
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
                      )}
                      {!isMain && onRequestArchive && (
                        <button
                          type="button"
                          aria-label={`Archive ${ws.name}`}
                          title="Archive space"
                          onClick={(e) => {
                            e.stopPropagation()
                            requestArchive(ws)
                          }}
                          className="rounded p-1 text-fg-tertiary opacity-0 transition-opacity hover:bg-background/70 hover:text-fg-primary focus-visible:opacity-100 group-hover:opacity-100"
                        >
                          <Archive className="size-3.5" />
                        </button>
                      )}
                      <button
                        type="button"
                        aria-label={`Delete ${ws.name}`}
                        title={isMain ? 'Main cannot be deleted' : 'Delete space'}
                        disabled={isMain}
                        onClick={(e) => {
                          e.stopPropagation()
                          requestDelete(ws)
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

          {filteredArchived.length > 0 && (
            <div className="mt-2 border-t border-border pt-1.5" data-workspace-archived-group="">
              <div className="px-2.5 py-1 text-[11px] font-medium text-fg-tertiary">Archived</div>
              <ul role="list" aria-label="Archived spaces">
                {filteredArchived.map((ws) => {
                  const wsColor = workspaceColorClass(ws.color)
                  return (
                    <li
                      key={ws.id}
                      data-workspace-archived-item={ws.id}
                      className="flex items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-sm text-fg-tertiary hover:bg-accent/40"
                    >
                      <span
                        className={cn('size-2 shrink-0 rounded-full opacity-60', wsColor ?? 'opacity-0')}
                        aria-hidden
                      />
                      <span className="min-w-0 flex-1 truncate">{ws.name}</span>
                      <button
                        type="button"
                        aria-label={`Restore ${ws.name}`}
                        onClick={() =>
                          void restoreSpace(ws.id).catch((err) =>
                            notify.error(err instanceof Error ? err.message : String(err)),
                          )
                        }
                        className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border bg-background px-2 py-0.5 text-xs text-fg-secondary hover:bg-accent hover:text-fg-primary"
                      >
                        <RotateCcw className="size-3" aria-hidden /> Restore
                      </button>
                      {onRequestDelete && (
                        <button
                          type="button"
                          aria-label={`Delete ${ws.name}`}
                          title="Delete space"
                          onClick={() => requestDelete(ws)}
                          className="rounded p-1 text-fg-tertiary hover:bg-background/70 hover:text-danger"
                        >
                          <Trash2 className="size-3.5" />
                        </button>
                      )}
                    </li>
                  )
                })}
              </ul>
            </div>
          )}
        </div>

        <div className="border-t border-border p-1.5">
          <button
            type="button"
            data-workspace-new=""
            onMouseEnter={() => setHighlight(filteredActive.length)}
            onClick={onRequestNew}
            className={cn(
              'flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-sm text-fg-secondary transition-colors',
              highlight === filteredActive.length ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/60 hover:text-fg-primary',
            )}
          >
            <Plus className="size-4 shrink-0" />
            <span className="flex-1">New space…</span>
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
            {!contextIsMain && onRequestEdit && (
              <button
                type="button"
                role="menuitem"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-accent"
                onClick={() => {
                  setContextMenu(null)
                  onRequestEdit(contextRecord.id)
                }}
              >
                <SlidersHorizontal className="size-3.5" /> Edit space…
              </button>
            )}
            <button
              type="button"
              role="menuitem"
              disabled={contextIsMain}
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-accent disabled:pointer-events-none disabled:opacity-40"
              onClick={() => startRename(contextRecord)}
            >
              <Pencil className="size-3.5" /> Rename
            </button>
            <div className="my-1 px-2 py-1">
              <div className="mb-1.5 text-[11px] text-fg-tertiary">Colour</div>
              <ProjectColorPicker
                value={contextRecord.color}
                allowNone
                size="sm"
                className="max-w-48"
                onChange={(c) => {
                  void updateSpace(contextRecord.id, { color: c ?? null }).catch((err) =>
                    notify.error(err instanceof Error ? err.message : String(err)),
                  )
                  setContextMenu(null)
                }}
              />
            </div>
            {!contextIsMain && onRequestArchive && (
              <button
                type="button"
                role="menuitem"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-accent"
                onClick={() => requestArchive(contextRecord)}
              >
                <Archive className="size-3.5" /> Archive…
              </button>
            )}
            <div className="my-1 h-px bg-border" />
            <button
              type="button"
              role="menuitem"
              disabled={contextIsMain}
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-danger hover:bg-accent disabled:pointer-events-none disabled:opacity-40"
              onClick={() => requestDelete(contextRecord)}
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
  const [icon, setIcon] = useState<string | undefined>(undefined)
  const [selectedProjects, setSelectedProjects] = useState<string[]>([])
  const [creating, setCreating] = useState(false)
  const inputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) return
    setName(nextWorkspaceName(usePanes.getState().workspaces))
    setColor(undefined)
    setIcon(undefined)
    setSelectedProjects([])
    setCreating(false)
    const id = requestAnimationFrame(() => {
      inputRef.current?.focus()
      inputRef.current?.select()
    })
    return () => cancelAnimationFrame(id)
  }, [open])

  const nextHint = shortcutHintFor(activeSpacesOf(workspaces).length)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setCreating(true)
    try {
      const created = await createSpace({
        name: name.trim() || nextWorkspaceName(usePanes.getState().workspaces),
        projects: selectedProjects,
        color: color ?? null,
        icon: icon ?? null,
        activate: true,
      })
      onOpenChange(false)
      navigateToWorkspace(navigate, created)
    } catch (err) {
      notify.error(err instanceof Error ? err.message : String(err))
    } finally {
      setCreating(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] max-w-sm overflow-y-auto rounded-xl p-5" onOpenAutoFocus={(e) => e.preventDefault()}>
        <DialogHeader>
          <DialogTitle className="text-sm font-semibold">New space</DialogTitle>
          <DialogDescription className="text-xs text-fg-secondary">
            A space focuses your lists and panes on a set of projects.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={(e) => void submit(e)} className="flex flex-col gap-3.5">
          <div className="flex flex-col gap-1.5">
            <label htmlFor="new-workspace-name" className="text-xs font-medium text-fg-secondary">
              Name
            </label>
            <Input
              id="new-workspace-name"
              ref={inputRef}
              value={name}
              disabled={creating}
              onChange={(e) => setName(e.target.value)}
              placeholder={nextWorkspaceName(workspaces)}
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Projects</span>
            <ProjectMultiSelect
              selected={selectedProjects}
              compact
              disabled={creating}
              onToggle={(proj, next) =>
                setSelectedProjects((prev) =>
                  next ? [...new Set([...prev, proj])].sort() : prev.filter((p) => p !== proj),
                )
              }
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Colour</span>
            <ProjectColorPicker value={color} allowNone size="md" disabled={creating} onChange={setColor} />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Icon</span>
            <SpaceIconPicker value={icon} disabled={creating} onChange={setIcon} />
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
            <Button type="button" variant="outline" size="sm" disabled={creating} onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" size="sm" disabled={creating}>
              Create
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
