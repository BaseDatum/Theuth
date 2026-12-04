import { useNavigate, useRouterState } from '@tanstack/react-router'
import { Check, ChevronDown, Eye, Plus, RotateCcw, SlidersHorizontal } from 'lucide-react'
import { type PointerEvent as ReactPointerEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { navigateToWorkspace } from '@/components/chat/Panes'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { SidebarMenuAction, SidebarMenuButton, SidebarMenuItem, useSidebar } from '@/components/ui/sidebar'
import { isApple } from '@/lib/chord'
import { MAIN_ID, restoreSpace, switchSpace } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { activeSpacesOf, usePanes, workspaceColorClass, workspacePaneCount, type WorkspaceRecord } from '@/lib/panes'
import { cn } from '@/lib/utils'
import { CLOSE_DELAY } from './Rail'

const POP_ROW =
  'flex h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-sm outline-hidden hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent pointer-coarse:h-10'

const SPACES_POPOVER_CLASS = 'w-60 rounded-xl p-1'

function shortcutHint(index: number): string | null {
  if (index < 0 || index >= 9) return null
  return `${isApple() ? '⌘' : 'Ctrl+'}${index + 1}`
}

function openWorkspaceSwitcher(): void {
  window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
}

function openNewWorkspaceDialog(): void {
  window.dispatchEvent(new CustomEvent('theuth:new-workspace'))
}

function openEditSpaceDialog(id: string): void {
  window.dispatchEvent(new CustomEvent('theuth:edit-space', { detail: { id } }))
}

function selectWorkspace(navigate: ReturnType<typeof useNavigate>, ws: WorkspaceRecord): void {
  const wasActive = ws.id === usePanes.getState().activeWorkspaceId
  switchSpace(ws.id)
  const switched = usePanes.getState().workspaces.find((w) => w.id === ws.id)
  if (switched) navigateToWorkspace(navigate, switched, wasActive ? { ignoreRoute: true } : undefined)
}

function useInWorkspaceView(): boolean {
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  return pathname === '/workspace' || pathname.startsWith('/c/')
}

/**
 * Expanded sidebar's single "Spaces" row, placed directly below Inbox.
 * On desktop, clicking it opens the anchored Spaces popover (same body as the collapsed rail);
 * on phone (`isMobile`), tapping it opens the active workspace and the chevron opens the centered switcher dialog.
 */
export function WorkspaceRow({ className }: { className?: string }) {
  const navigate = useNavigate()
  const { isMobile, setOpenMobile, state } = useSidebar()
  const workspaces = usePanes((s) => s.workspaces)
  const activeWorkspaceId = usePanes((s) => s.activeWorkspaceId)
  const active = workspaces.find((w) => w.id === activeWorkspaceId) ?? workspaces[0]
  const activeColor = workspaceColorClass(active?.color)
  const isActiveView = useInWorkspaceView()
  const [open, setOpen] = useState(false)

  useEffect(() => {
    if (isMobile || state === 'collapsed') setOpen(false)
  }, [isMobile, state])

  const rowContent = (
    <>
      <Eye />
      <span>Spaces</span>
      {active && (
        <span
          data-active-workspace-name=""
          className="ml-auto flex min-w-0 max-w-[5.5rem] items-center gap-1 text-xs text-fg-tertiary"
        >
          {activeColor && (
            <span
              className={cn('size-1.5 shrink-0 rounded-full', activeColor)}
              aria-hidden
            />
          )}
          <span className="truncate">{active.name}</span>
        </span>
      )}
    </>
  )

  if (isMobile) {
    return (
      <SidebarMenuItem className="group/ws-row" data-tour="nav-workspace">
        <SidebarMenuButton
          isActive={isActiveView}
          className={cn(className, 'pr-8')}
          aria-label="Spaces"
          onClick={() => {
            setOpenMobile(false)
            navigateToWorkspace(navigate, active, { ignoreRoute: true })
          }}
          onContextMenu={(e) => {
            e.preventDefault()
            openWorkspaceSwitcher()
          }}
        >
          {rowContent}
        </SidebarMenuButton>
        <SidebarMenuAction
          showOnHover
          data-space-switch-chevron=""
          aria-label="Switch space"
          title={`Switch space (${isApple() ? '⌘`' : 'Ctrl+`'})`}
          className="top-2 right-2 pointer-coarse:opacity-100"
          onClick={(e) => {
            e.stopPropagation()
            openWorkspaceSwitcher()
          }}
        >
          <ChevronDown />
        </SidebarMenuAction>
      </SidebarMenuItem>
    )
  }

  return (
    <SidebarMenuItem className="group/ws-row" data-tour="nav-workspace">
      <Popover
        open={open}
        onOpenChange={(next) => {
          if (next && usePanes.getState().drag !== null) return
          setOpen(next)
        }}
      >
        <PopoverTrigger
          asChild
          onKeyDown={(e) => {
            if (e.key === 'ArrowRight' && !open && usePanes.getState().drag === null) {
              e.preventDefault()
              setOpen(true)
            }
          }}
        >
          <SidebarMenuButton
            type="button"
            isActive={isActiveView}
            className={className}
            aria-label="Spaces"
            onContextMenu={(e) => {
              e.preventDefault()
              setOpen(true)
            }}
          >
            {rowContent}
          </SidebarMenuButton>
        </PopoverTrigger>
        <PopoverContent
          side="right"
          align="start"
          sideOffset={8}
          collisionPadding={8}
          aria-label="Spaces"
          className={SPACES_POPOVER_CLASS}
        >
          <SpacesPopoverBody
            workspaces={workspaces}
            activeWorkspaceId={activeWorkspaceId}
            onSelect={(ws) => {
              setOpen(false)
              selectWorkspace(navigate, ws)
            }}
            onNew={() => {
              setOpen(false)
              openNewWorkspaceDialog()
            }}
            onEdit={(ws) => {
              setOpen(false)
              openEditSpaceDialog(ws.id)
            }}
          />
        </PopoverContent>
      </Popover>
    </SidebarMenuItem>
  )
}

/** Shared popover body for both the expanded desktop Spaces row and the collapsed icon rail. */
export function SpacesPopoverBody({
  workspaces,
  activeWorkspaceId,
  onSelect,
  onNew,
  onEdit,
  onRestore,
}: {
  workspaces: readonly WorkspaceRecord[]
  activeWorkspaceId: string
  onSelect(ws: WorkspaceRecord): void
  onNew(): void
  onEdit?(ws: WorkspaceRecord): void
  onRestore?(ws: WorkspaceRecord): void
}) {
  const liveWs = usePanes((s) => s.ws)
  const activeList = activeSpacesOf(workspaces)
  const archivedList = workspaces.filter((w) => w.id !== MAIN_ID && w.status === 'archived')
  const currentEditable = workspaces.find((w) => w.id === activeWorkspaceId && w.id !== MAIN_ID) ?? null
  const editSpace = (ws: WorkspaceRecord) => {
    if (ws.id === MAIN_ID) return
    if (onEdit) onEdit(ws)
    else openEditSpaceDialog(ws.id)
  }
  return (
    <div className="flex flex-col gap-0.5" data-spaces-popover="" data-workspaces-rail-menu="">
      <div className="px-2 py-1 text-[11px] font-medium text-fg-tertiary">Spaces</div>
      {/* Liquid Glass: keep overflow-y-auto on the inner list, never on PopoverContent. */}
      <ul className="max-h-72 overflow-y-auto overscroll-contain">
        {activeList.map((ws, i) => {
          const isCurrent = ws.id === activeWorkspaceId
          const isMain = ws.id === MAIN_ID
          const count = workspacePaneCount(ws, liveWs, activeWorkspaceId)
          const hint = shortcutHint(i)
          const wsColor = workspaceColorClass(ws.color)
          return (
            <li
              key={ws.id}
              className={cn(
                'group/space-row flex min-w-0 items-center rounded-md hover:bg-accent hover:text-accent-foreground',
                isCurrent && 'bg-accent',
              )}
              onContextMenu={(e) => {
                e.preventDefault()
                if (!isMain) editSpace(ws)
                else openWorkspaceSwitcher()
              }}
            >
              <button
                type="button"
                className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-2 text-left text-sm outline-hidden focus-visible:bg-accent pointer-coarse:h-10"
                data-rail-workspace={ws.id}
                onClick={() => onSelect(ws)}
              >
                {wsColor && (
                  <span
                    className={cn('size-2 shrink-0 rounded-full', wsColor)}
                    aria-hidden
                  />
                )}
                <span className="min-w-0 flex-1 truncate">{ws.name}</span>
                {isCurrent && <Check className="size-3.5 shrink-0 text-fg-secondary" aria-hidden />}
                <span className="shrink-0 text-[11px] text-fg-tertiary">{count}</span>
                {hint && (
                  <kbd className="shrink-0 font-mono text-[10px] text-fg-tertiary">{hint}</kbd>
                )}
              </button>
              {!isMain && (
                <button
                  type="button"
                  data-rail-workspace-edit={ws.id}
                  aria-label={`Edit ${ws.name}`}
                  title="Edit space"
                  onClick={(e) => {
                    e.stopPropagation()
                    editSpace(ws)
                  }}
                  className="mr-1 flex size-6 shrink-0 items-center justify-center rounded text-fg-tertiary opacity-60 transition-opacity hover:bg-background/70 hover:text-fg-primary focus-visible:opacity-100 focus-visible:outline-hidden group-hover/space-row:opacity-100 group-focus-within/space-row:opacity-100 pointer-coarse:size-8 pointer-coarse:opacity-100"
                >
                  <SlidersHorizontal className="size-3.5" aria-hidden />
                </button>
              )}
            </li>
          )
        })}
      </ul>
      {archivedList.length > 0 && (
        <>
          <div className="my-1 h-px bg-border" />
          <div className="px-2 py-0.5 text-[11px] font-medium text-fg-tertiary">Archived</div>
          <ul>
            {archivedList.map((ws) => (
              <li key={ws.id} className="flex items-center gap-1 px-2 py-1 text-xs text-fg-tertiary">
                <span className="min-w-0 flex-1 truncate">{ws.name}</span>
                <button
                  type="button"
                  aria-label={`Restore ${ws.name}`}
                  className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-fg-secondary hover:bg-accent hover:text-foreground"
                  onClick={() => {
                    if (onRestore) onRestore(ws)
                    else
                      void restoreSpace(ws.id).catch((err) =>
                        notify.error(err instanceof Error ? err.message : String(err)),
                      )
                  }}
                >
                  <RotateCcw className="size-3" aria-hidden /> Restore
                </button>
              </li>
            ))}
          </ul>
        </>
      )}
      <div className="my-1 h-px bg-border" />
      {currentEditable && (
        <button
          type="button"
          data-spaces-edit-current=""
          className={POP_ROW}
          onClick={() => editSpace(currentEditable)}
        >
          <SlidersHorizontal className="size-4 shrink-0" aria-hidden />
          <span className="truncate">Edit {currentEditable.name}…</span>
        </button>
      )}
      <button type="button" data-spaces-new="" className={POP_ROW} onClick={onNew}>
        <Plus className="size-4 shrink-0" aria-hidden />
        <span className="truncate">New space…</span>
      </button>
    </div>
  )
}

/** Backwards-compatible alias for unit tests. */
export const WorkspacesRailMenu = SpacesPopoverBody

/**
 * Collapsed icon rail's Workspace entry: hover opens popover listing workspaces to switch to;
 * click opens the active workspace view (on touch, taps open the popover).
 */
export function WorkspaceRail({ itemClass, wrap }: { itemClass: string; wrap(trigger: ReactNode): ReactNode }) {
  const navigate = useNavigate()
  const workspaces = usePanes((s) => s.workspaces)
  const activeWorkspaceId = usePanes((s) => s.activeWorkspaceId)
  const active = workspaces.find((w) => w.id === activeWorkspaceId) ?? workspaces[0]
  const activeColor = workspaceColorClass(active?.color)
  const isActiveView = useInWorkspaceView()
  const [open, setOpen] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  useEffect(() => () => clearTimeout(timer.current), [])

  const cancel = () => clearTimeout(timer.current)
  const onEnter = (e: ReactPointerEvent) => {
    if (e.pointerType !== 'mouse' || usePanes.getState().drag !== null) return
    cancel()
    setOpen(true)
  }
  const onLeave = (e: ReactPointerEvent) => {
    if (e.pointerType !== 'mouse') return
    cancel()
    timer.current = setTimeout(() => setOpen(false), CLOSE_DELAY)
  }

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next && usePanes.getState().drag !== null) return
        setOpen(next)
      }}
    >
      {wrap(
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label="Spaces"
            className={itemClass}
            data-active={isActiveView || undefined}
            data-tour="nav-workspace"
            onPointerEnter={onEnter}
            onPointerLeave={onLeave}
            onClick={(e) => {
              // Mouse click opens the active workspace immediately; touch/keyboard toggles the popover.
              if (e.detail > 0 && window.matchMedia?.('(pointer: fine)')?.matches) {
                setOpen(false)
                navigateToWorkspace(navigate, active, { ignoreRoute: true })
              }
            }}
            onContextMenu={(e) => {
              e.preventDefault()
              setOpen(false)
              openWorkspaceSwitcher()
            }}
          >
            <span className="relative inline-flex">
              <Eye className="size-[18px]" />
              {activeColor && (
                <span
                  className={cn('pointer-events-none absolute -top-1 -right-1 size-2 rounded-full ring-2 ring-sidebar', activeColor)}
                  aria-hidden
                />
              )}
            </span>
          </button>
        </PopoverTrigger>,
      )}
      <PopoverContent
        side="right"
        align="start"
        collisionPadding={8}
        aria-label="Spaces"
        className={SPACES_POPOVER_CLASS}
        onPointerEnter={onEnter}
        onPointerLeave={onLeave}
      >
        <SpacesPopoverBody
          workspaces={workspaces}
          activeWorkspaceId={activeWorkspaceId}
          onSelect={(ws) => {
            setOpen(false)
            selectWorkspace(navigate, ws)
          }}
          onNew={() => {
            setOpen(false)
            openNewWorkspaceDialog()
          }}
          onEdit={(ws) => {
            setOpen(false)
            openEditSpaceDialog(ws.id)
          }}
        />
      </PopoverContent>
    </Popover>
  )
}
