import { ContextMenu, DropdownMenu } from 'radix-ui'
import type { ReactNode } from 'react'
import { useOpenLinksInTile } from '@/lib/link-settings'
import { useLinkMenu } from '@/lib/link-longpress'
import { openLink } from '@/lib/open-link'

const CONTENT = 'z-50 min-w-40 rounded-md border bg-popover p-1 text-popover-foreground shadow-md'
const ITEM = 'relative flex cursor-default items-center rounded-sm px-2 py-1.5 text-sm outline-hidden select-none focus:bg-accent focus:text-accent-foreground pointer-coarse:min-h-11'
const LABEL = 'Open in system browser'

/**
 * The escape hatch for "Open links in theuth's browser": a long-press (touch) or right-click on a link offers
 * **Open in system browser** (⌘/Ctrl-click and middle-click do the same for a mouse). Only while the setting is on:
 * with it off a click already opens the system browser and the platform's own link menu stays. `children` is the one
 * anchor (or button) to wrap.
 *
 * This is the mouse's right-click menu for chat citations and user-message links. Every other link on touch gets the
 * same menu from the router's long-press (`installLinks`, drawn by `LinkMenuHost`); the anchor here is marked
 * `data-link-menu` so the router leaves it to this one.
 */
export function LinkMenu({ href, children }: { href: string; children: ReactNode }) {
  const inTile = useOpenLinksInTile()
  if (!inTile) return <>{children}</>
  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger asChild data-link-menu="">
        {children}
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className={CONTENT}>
          <ContextMenu.Item className={ITEM} onSelect={() => void openLink(href, { forceSystem: true })}>
            {LABEL}
          </ContextMenu.Item>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  )
}

/** The menu a touch long-press on any routed link opens (`lib/link-longpress.ts`): at the finger, one item. Mounted once, by `App`. */
export function LinkMenuHost() {
  const press = useLinkMenu((s) => s.press)
  const hide = useLinkMenu((s) => s.hide)
  return (
    <DropdownMenu.Root open={press !== null} onOpenChange={(open) => !open && hide()}>
      <DropdownMenu.Trigger asChild>
        <span aria-hidden="true" className="pointer-events-none fixed size-0" style={{ left: press?.x ?? 0, top: press?.y ?? 0 }} />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content side="bottom" align="start" sideOffset={12} collisionPadding={8} className={CONTENT} onCloseAutoFocus={(e) => e.preventDefault()}>
          <DropdownMenu.Item className={ITEM} onSelect={() => press && void openLink(press.href, { forceSystem: true })}>
            {LABEL}
          </DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  )
}
