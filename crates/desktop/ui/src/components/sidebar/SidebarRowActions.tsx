import type { useNavigate } from '@tanstack/react-router'
import { AppWindow, Columns2 } from 'lucide-react'
import type { ReactNode } from 'react'
import { openCreatedInPane } from '@/components/chat/Panes'
import { useIsMobile } from '@/hooks/use-mobile'
import { type DragPayload, type DropPlacement, INSET_TARGET, payloadLeafAndSpec, usePanes } from '@/lib/panes'
import { canPopout } from '@/lib/popout'
import { cn } from '@/lib/utils'

/** Shared icon-button styling for row hover/focus actions (pane split & new window). */
export const SIDEBAR_ROW_ACTION_CLASS =
  'flex size-6 shrink-0 items-center justify-center rounded-md text-fg-tertiary outline-hidden hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring disabled:pointer-events-none disabled:opacity-40'

const REVEAL_CLASS: Record<'popout-row' | 'lib-row', string> = {
  'popout-row':
    'pointer-fine:opacity-0 pointer-fine:group-hover/popout-row:opacity-100 pointer-fine:group-focus-within/popout-row:opacity-100',
  'lib-row':
    'pointer-fine:opacity-0 pointer-fine:group-hover/lib-row:opacity-100 pointer-fine:group-focus-within/lib-row:opacity-100',
}

/** Current pane anchor used when opening a row in a split beside, replacing, or tabbing. */
export function currentPaneTarget(): string {
  const { selected, focused, leaves } = usePanes.getState()
  return (selected && leaves.includes(selected) ? selected : null) ?? focused ?? leaves[0] ?? INSET_TARGET
}

/** Open `payload` in a new pane split beside (`right` of) the current pane, falling back on mobile or when no workspace/chat exists. */
export function openInPaneBeside(
  payload: DragPayload,
  navigate: ReturnType<typeof useNavigate>,
  opts: { isMobile: boolean; placement?: DropPlacement; fallback(): void },
): void {
  if (opts.isMobile) {
    opts.fallback()
    return
  }
  let placement = opts.placement
  if (!placement) {
    let target = currentPaneTarget()
    const { leaf } = payloadLeafAndSpec(payload)
    if (target === leaf) {
      const { focused, leaves } = usePanes.getState()
      const other = (focused && focused !== leaf && leaves.includes(focused) ? focused : null) ?? leaves.find((l) => l !== leaf)
      if (other) target = other
    }
    placement = { target, edge: 'right' }
  }
  openCreatedInPane(payload, navigate, {
    placement,
    isMobile: false,
    fallback: opts.fallback,
  })
}

export type SidebarRowActionsProps = {
  /** Row display name for accessible labels (`Open <name> in new pane` / `Open <name> in new window`). Omit for generic labels. */
  name?: string
  onOpenPane(): void
  onOpenWindow?(): void
  disabled?: boolean
  /** Override `tabIndex` (e.g. `-1` inside roving-focus lists like `LibraryPopover`). Defaults to keyboard-tabbable. */
  tabIndex?: number
  /** Keep buttons visible unconditionally (e.g. inside an open rail hover popover). */
  alwaysVisible?: boolean
  /** Keep buttons visible while an attached menu is open. */
  forceVisible?: boolean
  /** Parent group class name driving hover/focus-within reveal (`group/popout-row` or `group/lib-row`). */
  group?: 'popout-row' | 'lib-row'
  /** Optional wrapper around the pane button (e.g. `LibraryPopover`'s `OpenModeMenu`). */
  wrapPaneButton?(button: ReactNode): ReactNode
  /** Optional leading action rendered before the pane/window buttons. */
  extra?: ReactNode
  /** Attribute prefix (`'sidebar'` -> `data-sidebar-row-action`, `'library'` -> `data-library-action`). */
  actionAttr?: 'sidebar' | 'library'
  className?: string
}

/**
 * Shared one-click "Open in new pane" (`Columns2`) and "Open in new window" (`AppWindow`) icon buttons
 * used on top-level sidebar rows, collapsed rail hover popovers, and `LibraryPopover` entries.
 * Hidden on phone viewports (`useIsMobile()`, `<768px`) where taps open routes full screen;
 * desktop and iPad (`>=768px`) keep full behaviour and respect `canPopout()` for new-window actions.
 */
export function SidebarRowActions({
  name,
  onOpenPane,
  onOpenWindow,
  disabled,
  tabIndex,
  alwaysVisible = false,
  forceVisible = false,
  group = 'popout-row',
  wrapPaneButton,
  extra,
  actionAttr = 'sidebar',
  className,
}: SidebarRowActionsProps) {
  const isMobile = useIsMobile()
  if (isMobile) return null
  const allowWindow = canPopout() && Boolean(onOpenWindow)
  const paneAriaLabel = name ? `Open ${name} in new pane` : 'Open in new pane'
  const windowAriaLabel = name ? `Open ${name} in new window` : 'Open in new window'
  const paneAttr = actionAttr === 'library' ? { 'data-library-action': 'pane' } : { 'data-sidebar-row-action': 'pane' }
  const windowAttr =
    actionAttr === 'library' ? { 'data-library-action': 'window' } : { 'data-sidebar-row-action': 'window' }

  const paneButton = (
    <button
      type="button"
      tabIndex={tabIndex}
      disabled={disabled}
      aria-label={paneAriaLabel}
      title="Open in new pane"
      {...paneAttr}
      className={SIDEBAR_ROW_ACTION_CLASS}
      onPointerDown={(e) => e.stopPropagation()}
      onMouseDown={(e) => e.stopPropagation()}
      onClick={(e) => {
        e.preventDefault()
        e.stopPropagation()
        onOpenPane()
      }}
    >
      <Columns2 className="size-3.5" aria-hidden />
    </button>
  )

  return (
    <div
      className={cn(
        'flex shrink-0 items-center gap-0.5',
        !alwaysVisible && REVEAL_CLASS[group],
        forceVisible && 'pointer-fine:opacity-100',
        className,
      )}
    >
      {extra}
      {wrapPaneButton ? wrapPaneButton(paneButton) : paneButton}
      {allowWindow && (
        <button
          type="button"
          tabIndex={tabIndex}
          disabled={disabled}
          aria-label={windowAriaLabel}
          title="Open in new window"
          {...windowAttr}
          className={SIDEBAR_ROW_ACTION_CLASS}
          onPointerDown={(e) => e.stopPropagation()}
          onMouseDown={(e) => e.stopPropagation()}
          onClick={(e) => {
            e.preventDefault()
            e.stopPropagation()
            onOpenWindow?.()
          }}
        >
          <AppWindow className="size-3.5" aria-hidden />
        </button>
      )}
    </div>
  )
}
