import { ContextMenu } from 'radix-ui'
import type { ReactNode } from 'react'
import { useOpenLinksInTile } from '@/lib/link-settings'
import { openLink } from '@/lib/open-link'

/**
 * The escape hatch for "Open links in theuth's browser": a long-press (touch) or right-click on a link offers
 * **Open in system browser** (⌘/Ctrl-click and middle-click do the same for a mouse). Only while the setting is on:
 * with it off a click already opens the system browser and the platform's own link menu stays. `children` is the one
 * anchor (or button) to wrap.
 */
export function LinkMenu({ href, children }: { href: string; children: ReactNode }) {
  const inTile = useOpenLinksInTile()
  if (!inTile) return <>{children}</>
  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger asChild>{children}</ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className="z-50 min-w-40 rounded-md border bg-popover p-1 text-popover-foreground shadow-md">
          <ContextMenu.Item
            className="relative flex cursor-default items-center rounded-sm px-2 py-1.5 text-sm outline-hidden select-none focus:bg-accent focus:text-accent-foreground pointer-coarse:min-h-11"
            onSelect={() => void openLink(href, { forceSystem: true })}
          >
            Open in system browser
          </ContextMenu.Item>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  )
}
