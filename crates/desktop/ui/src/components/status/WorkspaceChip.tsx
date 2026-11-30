// 217 + iPad workspaces (option C): compact workspace chip in the bottom status bar.
// Shows live active workspace only — tap for popover switcher, horizontal swipe on the chip to step.

import { useNavigate } from '@tanstack/react-router'
import { Check, Pencil, Plus, Trash2 } from 'lucide-react'
import {
  type FormEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useRef,
  useState,
} from 'react'
import { navigateToWorkspace } from '@/components/chat/Panes'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { motionAllowed } from '@/lib/animations'
import { isApple } from '@/lib/chord'
import { usePanes, type WorkspaceRecord } from '@/lib/panes'
import { cn } from '@/lib/utils'

/** Horizontal drag distance (px) on the chip required to step to the next/previous workspace. */
export const SWIPE_THRESHOLD_PX = 30
/** Hold duration (ms) on a popover item to reveal Rename / Delete actions on touch. */
export const LONG_PRESS_MS = 500
/** Maximum pointer drift (px) allowed while holding a long-press. */
const LONG_PRESS_SLOP_PX = 10

const POP_ROW =
  'flex min-h-8 w-full min-w-0 items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm outline-hidden transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent pointer-coarse:min-h-11 ios:min-h-11 [-webkit-touch-callout:none] select-none'

function shortcutHint(index: number): string | null {
  if (index < 0 || index >= 9) return null
  return `${isApple() ? '⌘' : 'Ctrl+'}${index + 1}`
}

function openNewWorkspaceDialog(): void {
  window.dispatchEvent(new CustomEvent('theuth:new-workspace'))
}

type SwipeState = {
  id: number
  startX: number
  startY: number
  triggered: boolean
}

type SlideState = {
  dir: 'next' | 'prev' | null
  seq: number
}

export function WorkspaceChip() {
  const navigate = useNavigate()
  const workspaces = usePanes((s) => s.workspaces)
  const activeWorkspaceId = usePanes((s) => s.activeWorkspaceId)
  const active = workspaces.find((w) => w.id === activeWorkspaceId) ?? workspaces[0]

  const [open, setOpen] = useState(false)
  const [actionId, setActionId] = useState<string | null>(null)
  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameValue, setRenameValue] = useState('')
  const [slide, setSlide] = useState<SlideState>({ dir: null, seq: 0 })

  const swipeRef = useRef<SwipeState | null>(null)
  const suppressClickRef = useRef(false)
  const suppressResetTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const longPressTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const longPressStart = useRef<{ id: number; x: number; y: number } | null>(null)
  const suppressRowClickRef = useRef<string | null>(null)
  const renameInputRef = useRef<HTMLInputElement>(null)
  const seqRef = useRef(0)

  const clearLongPress = () => {
    if (longPressTimer.current !== undefined) {
      clearTimeout(longPressTimer.current)
      longPressTimer.current = undefined
    }
    longPressStart.current = null
  }

  useEffect(
    () => () => {
      clearTimeout(suppressResetTimer.current)
      clearLongPress()
    },
    [],
  )

  useEffect(() => {
    if (!renamingId) return
    const id = requestAnimationFrame(() => {
      renameInputRef.current?.focus()
      renameInputRef.current?.select()
    })
    return () => cancelAnimationFrame(id)
  }, [renamingId])

  if (!active) return null

  const canDelete = workspaces.length > 1
  const anyColor = workspaces.some((w) => Boolean(w.color))

  const handleOpenChange = (next: boolean) => {
    setOpen(next)
    if (!next) {
      clearLongPress()
      setActionId(null)
      setRenamingId(null)
    }
  }

  const stepWorkspace = (delta: 1 | -1) => {
    const state = usePanes.getState()
    if (state.workspaces.length <= 1) return
    const idx = state.workspaces.findIndex((w) => w.id === state.activeWorkspaceId)
    const current = idx >= 0 ? idx : 0
    const nextIdx = (current + delta + state.workspaces.length) % state.workspaces.length
    const target = state.workspaces[nextIdx]
    if (!target) return
    const switched = state.switchWorkspace(target.id)
    if (!switched) return
    seqRef.current += 1
    setSlide({ dir: delta > 0 ? 'next' : 'prev', seq: seqRef.current })
    navigateToWorkspace(navigate, switched)
  }

  const maybeTriggerSwipe = (clientX: number, clientY: number): boolean => {
    const sw = swipeRef.current
    if (!sw || sw.triggered) return false
    const dx = clientX - sw.startX
    const dy = clientY - sw.startY
    if (Math.abs(dx) < SWIPE_THRESHOLD_PX || Math.abs(dx) <= Math.abs(dy)) return false
    sw.triggered = true
    suppressClickRef.current = true
    setOpen(false)
    // Swipe left (dx < 0) advances to the next workspace; swipe right (dx > 0) returns to the previous.
    stepWorkspace(dx < 0 ? 1 : -1)
    return true
  }

  const onChipPointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return
    clearTimeout(suppressResetTimer.current)
    suppressClickRef.current = false
    swipeRef.current = { id: e.pointerId, startX: e.clientX, startY: e.clientY, triggered: false }
    if (e.pointerType !== 'mouse') {
      try {
        e.currentTarget.setPointerCapture?.(e.pointerId)
      } catch {
        // Synthetic events or unsupported environments can ignore capture.
      }
    }
  }

  const onChipPointerMove = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const sw = swipeRef.current
    if (!sw || sw.id !== e.pointerId || sw.triggered) return
    maybeTriggerSwipe(e.clientX, e.clientY)
  }

  const finishSwipe = (e: ReactPointerEvent<HTMLButtonElement>, checkThreshold: boolean) => {
    const sw = swipeRef.current
    if (!sw || sw.id !== e.pointerId) return
    if (checkThreshold && !sw.triggered) {
      maybeTriggerSwipe(e.clientX, e.clientY)
    }
    const wasTriggered = sw.triggered
    swipeRef.current = null
    try {
      if (e.currentTarget.hasPointerCapture?.(e.pointerId)) {
        e.currentTarget.releasePointerCapture?.(e.pointerId)
      }
    } catch {
      // Ignore release errors when pointer was not captured.
    }
    if (wasTriggered) {
      // If pointer lifted off the button, no click will fire; clear suppression next tick so keyboard/taps stay live.
      suppressResetTimer.current = setTimeout(() => {
        suppressClickRef.current = false
      }, 0)
    }
  }

  const onChipClick = (e: ReactMouseEvent<HTMLButtonElement>) => {
    if (suppressClickRef.current) {
      suppressClickRef.current = false
      clearTimeout(suppressResetTimer.current)
      e.preventDefault()
      e.stopPropagation()
    }
  }

  const switchTo = (ws: WorkspaceRecord) => {
    handleOpenChange(false)
    const switched = usePanes.getState().switchWorkspace(ws.id)
    if (switched) {
      setSlide({ dir: null, seq: seqRef.current })
      navigateToWorkspace(navigate, switched)
    }
  }

  const startRename = (ws: WorkspaceRecord) => {
    setActionId(null)
    setRenamingId(ws.id)
    setRenameValue(ws.name)
  }

  const commitRename = (e?: FormEvent) => {
    e?.preventDefault()
    if (renamingId && renameValue.trim()) {
      usePanes.getState().renameWorkspace(renamingId, renameValue)
    }
    setRenamingId(null)
  }

  const handleDelete = (ws: WorkspaceRecord) => {
    setActionId(null)
    if (!canDelete) return
    const wasActive = ws.id === usePanes.getState().activeWorkspaceId
    const ok = usePanes.getState().deleteWorkspace(ws.id)
    if (ok && wasActive) {
      const next = usePanes.getState()
      const activeRec = next.workspaces.find((w) => w.id === next.activeWorkspaceId)
      if (activeRec) navigateToWorkspace(navigate, activeRec)
    }
  }

  const onRowPointerDown = (ws: WorkspaceRecord, e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return
    suppressRowClickRef.current = null
    clearLongPress()
    longPressStart.current = { id: e.pointerId, x: e.clientX, y: e.clientY }
    longPressTimer.current = setTimeout(() => {
      longPressTimer.current = undefined
      longPressStart.current = null
      suppressRowClickRef.current = ws.id
      setRenamingId(null)
      setActionId(ws.id)
    }, LONG_PRESS_MS)
  }

  const onRowPointerMove = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const start = longPressStart.current
    if (!start || start.id !== e.pointerId) return
    if (Math.hypot(e.clientX - start.x, e.clientY - start.y) > LONG_PRESS_SLOP_PX) {
      clearLongPress()
    }
  }

  const animateSlide = slide.dir !== null && motionAllowed()

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <PopoverTrigger asChild>
        <button
          type="button"
          data-workspace-chip=""
          aria-label={`Workspace: ${active.name}`}
          title={`${active.name} — tap to switch, swipe to step`}
          onPointerDown={onChipPointerDown}
          onPointerMove={onChipPointerMove}
          onPointerUp={(e) => finishSwipe(e, true)}
          onPointerCancel={(e) => finishSwipe(e, false)}
          onClick={onChipClick}
          className={cn(
            'relative inline-flex h-[17px] max-w-36 shrink-0 touch-none items-center gap-1 rounded-full border border-border-subtle bg-card/80 px-2 text-fg-secondary transition-colors select-none hover:border-border hover:bg-card hover:text-foreground focus-visible:ring-1 focus-visible:ring-ring focus-visible:outline-none ios:h-[15px]',
            open && 'border-border bg-card text-foreground',
          )}
        >
          {/* Touch hit area (44 px tall) without growing the 18–22 px status bar. */}
          <span aria-hidden className="pointer-coarse:block absolute -inset-x-1.5 top-1/2 hidden h-11 -translate-y-1/2 ios:block" />
          {active.color && (
            <span
              data-workspace-chip-dot=""
              className="size-1.5 shrink-0 rounded-full"
              style={{ backgroundColor: active.color }}
              aria-hidden
            />
          )}
          <span className="relative min-w-0 overflow-hidden">
            <span
              key={`${active.id}:${slide.seq}`}
              data-workspace-chip-label=""
              data-slide-dir={animateSlide ? slide.dir ?? undefined : undefined}
              className={cn(
                'block truncate font-medium',
                animateSlide && slide.dir === 'next' && 'ws-chip-slide-next',
                animateSlide && slide.dir === 'prev' && 'ws-chip-slide-prev',
              )}
            >
              {active.name}
            </span>
          </span>
          <span aria-hidden className="shrink-0 text-[9px] leading-none opacity-65">
            ▴
          </span>
        </button>
      </PopoverTrigger>
      <PopoverContent
        data-workspace-chip-popover=""
        side="top"
        align="start"
        sideOffset={6}
        collisionPadding={8}
        className="w-60 rounded-xl p-1.5"
        onOpenAutoFocus={(e) => e.preventDefault()}
        onEscapeKeyDown={(e) => {
          if (renamingId) {
            e.preventDefault()
            setRenamingId(null)
          } else if (actionId) {
            e.preventDefault()
            setActionId(null)
          }
        }}
      >
        <div className="flex flex-col gap-0.5">
          <ul role="listbox" aria-label="Workspaces" className="flex max-h-72 flex-col gap-0.5 overflow-y-auto">
            {workspaces.map((ws, i) => {
              const isActive = ws.id === activeWorkspaceId
              const isRenaming = renamingId === ws.id
              const actionsOpen = actionId === ws.id
              const hint = shortcutHint(i)
              return (
                <li key={ws.id} role="option" aria-selected={isActive} className="flex flex-col gap-0.5">
                  {isRenaming ? (
                    <form
                      onSubmit={commitRename}
                      className="flex min-h-8 items-center gap-1.5 rounded-lg bg-accent/50 px-2 py-1 pointer-coarse:min-h-11 ios:min-h-11"
                    >
                      {ws.color && (
                        <span
                          className="size-2 shrink-0 rounded-full"
                          style={{ backgroundColor: ws.color }}
                          aria-hidden
                        />
                      )}
                      <input
                        ref={renameInputRef}
                        type="text"
                        value={renameValue}
                        aria-label={`Rename ${ws.name}`}
                        onChange={(e) => setRenameValue(e.target.value)}
                        onBlur={() => commitRename()}
                        onKeyDown={(e) => {
                          if (e.key === 'Escape') {
                            e.preventDefault()
                            e.stopPropagation()
                            setRenamingId(null)
                          }
                        }}
                        className="min-w-0 flex-1 rounded bg-background px-1.5 py-0.5 text-sm text-foreground ring-1 ring-ring outline-none"
                      />
                      <button
                        type="submit"
                        aria-label="Save name"
                        onMouseDown={(e) => e.preventDefault()}
                        className="flex size-7 shrink-0 items-center justify-center rounded-md text-fg-secondary hover:bg-accent hover:text-foreground pointer-coarse:size-9 ios:size-9"
                      >
                        <Check className="size-3.5" />
                      </button>
                    </form>
                  ) : (
                    <button
                      type="button"
                      data-workspace-chip-item={ws.id}
                      data-active={isActive || undefined}
                      className={cn(POP_ROW, isActive && 'bg-accent font-medium text-accent-foreground')}
                      onPointerDown={(e) => onRowPointerDown(ws, e)}
                      onPointerMove={onRowPointerMove}
                      onPointerUp={clearLongPress}
                      onPointerCancel={clearLongPress}
                      onContextMenu={(e) => {
                        e.preventDefault()
                        clearLongPress()
                        setRenamingId(null)
                        setActionId((prev) => (prev === ws.id ? null : ws.id))
                      }}
                      onClick={() => {
                        if (suppressRowClickRef.current === ws.id) {
                          suppressRowClickRef.current = null
                          return
                        }
                        switchTo(ws)
                      }}
                    >
                      {anyColor && (
                        <span
                          className={cn('size-2 shrink-0 rounded-full', !ws.color && 'opacity-0')}
                          style={ws.color ? { backgroundColor: ws.color } : undefined}
                          aria-hidden
                        />
                      )}
                      <span className="min-w-0 flex-1 truncate">{ws.name}</span>
                      {isActive && <Check data-workspace-chip-check="" className="size-3.5 shrink-0 text-fg-secondary" aria-hidden />}
                      {hint && <kbd className="shrink-0 font-mono text-[10px] text-fg-tertiary">{hint}</kbd>}
                    </button>
                  )}

                  {actionsOpen && !isRenaming && (
                    <div
                      role="menu"
                      aria-label={`Actions for ${ws.name}`}
                      data-workspace-chip-actions={ws.id}
                      className="mx-1 mb-0.5 flex items-center gap-1 rounded-lg border border-border-subtle bg-surface-muted/70 p-1"
                    >
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => startRename(ws)}
                        className="flex min-h-7 flex-1 items-center justify-center gap-1.5 rounded-md px-2 text-xs font-medium text-foreground hover:bg-accent pointer-coarse:min-h-11 ios:min-h-11"
                      >
                        <Pencil className="size-3.5" aria-hidden />
                        <span>Rename</span>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        disabled={!canDelete}
                        onClick={() => handleDelete(ws)}
                        className="flex min-h-7 flex-1 items-center justify-center gap-1.5 rounded-md px-2 text-xs font-medium text-danger hover:bg-accent disabled:pointer-events-none disabled:opacity-40 pointer-coarse:min-h-11 ios:min-h-11"
                      >
                        <Trash2 className="size-3.5" aria-hidden />
                        <span>Delete</span>
                      </button>
                    </div>
                  )}
                </li>
              )
            })}
          </ul>
          <div className="my-1 h-px bg-border" />
          <button
            type="button"
            data-workspace-chip-new=""
            className={cn(POP_ROW, 'text-fg-secondary')}
            onClick={() => {
              handleOpenChange(false)
              openNewWorkspaceDialog()
            }}
          >
            <Plus className="size-4 shrink-0" aria-hidden />
            <span className="truncate">New workspace…</span>
          </button>
        </div>
      </PopoverContent>
    </Popover>
  )
}
