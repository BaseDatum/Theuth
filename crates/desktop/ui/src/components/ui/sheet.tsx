'use client'

import * as React from 'react'
import { cn } from 'cn'
import { XIcon } from 'lucide-react'
import { Dialog as SheetPrimitive } from 'radix-ui'

function Sheet({ ...props }: React.ComponentProps<typeof SheetPrimitive.Root>) {
  return <SheetPrimitive.Root data-slot="sheet" {...props} />
}

function SheetTrigger({ ...props }: React.ComponentProps<typeof SheetPrimitive.Trigger>) {
  return <SheetPrimitive.Trigger data-slot="sheet-trigger" {...props} />
}

function SheetClose({ ...props }: React.ComponentProps<typeof SheetPrimitive.Close>) {
  return <SheetPrimitive.Close data-slot="sheet-close" {...props} />
}

function SheetPortal({ ...props }: React.ComponentProps<typeof SheetPrimitive.Portal>) {
  return <SheetPrimitive.Portal data-slot="sheet-portal" {...props} />
}

function SheetOverlay({
  className,
  ...props
}: React.ComponentProps<typeof SheetPrimitive.Overlay>) {
  return (
    <SheetPrimitive.Overlay
      data-slot="sheet-overlay"
      className={cn(
        'fixed inset-0 z-50 bg-black/50 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0',
        className,
      )}
      {...props}
    />
  )
}

/**
 * Composes `--safe-bottom` into `paddingBottom` for bottom sheets so caller `pb-*`/`py-*`/`p-*`
 * classes cannot silently clobber safe-area clearance via tailwind-merge, while avoiding
 * double-counting when the caller already references `--safe-bottom`.
 */
export function safeBottomPadding(
  className: string | undefined,
  stylePaddingBottom: string | number | undefined,
): string | undefined {
  if (stylePaddingBottom !== undefined) {
    const raw = typeof stylePaddingBottom === 'number' ? `${stylePaddingBottom}px` : stylePaddingBottom
    return raw.includes('--safe-bottom') ? raw : `calc(${raw} + var(--safe-bottom))`
  }
  if (className?.includes('--safe-bottom')) return undefined
  if (className) {
    let matched: string | null = null
    for (const token of className.split(/\s+/)) {
      if (!token || token.includes(':')) continue
      const num = /^(?:pb|py|p)-(\d+(?:\.\d+)?)$/.exec(token)
      if (num) {
        matched = Number(num[1]) === 0 ? '0px' : `var(--spacing, 0.25rem) * ${num[1]}`
        continue
      }
      if (/^(?:pb|py|p)-px$/.test(token)) {
        matched = '1px'
        continue
      }
      const arb = /^(?:pb|py|p)-\[([^\s_]+)\]$/.exec(token)
      if (arb) {
        matched = arb[1]!
      }
    }
    if (matched !== null) {
      return matched === '0px' ? 'var(--safe-bottom)' : `calc(${matched} + var(--safe-bottom))`
    }
  }
  return 'var(--safe-bottom)'
}

function SheetContent({
  className,
  children,
  side = 'right',
  showCloseButton = true,
  style,
  ...props
}: React.ComponentProps<typeof SheetPrimitive.Content> & {
  side?: 'top' | 'right' | 'bottom' | 'left'
  showCloseButton?: boolean
}) {
  const bottomPadding = side === 'bottom' ? safeBottomPadding(className, style?.paddingBottom) : undefined
  const mergedStyle = bottomPadding !== undefined ? { ...style, paddingBottom: bottomPadding } : style
  return (
    <SheetPortal>
      <SheetOverlay />
      <SheetPrimitive.Content
        data-slot="sheet-content"
        style={mergedStyle}
        className={cn(
          'fixed z-50 flex flex-col gap-4 bg-background shadow-lg transition ease-in-out data-[state=closed]:animate-out data-[state=closed]:duration-300 data-[state=open]:animate-in data-[state=open]:duration-500',
          side === 'right' &&
            'inset-y-0 right-0 h-full w-full border-l pt-[var(--safe-top)] pb-[var(--safe-bottom)] data-[state=closed]:slide-out-to-right data-[state=open]:slide-in-from-right sm:max-w-sm',
          side === 'left' &&
            'inset-y-0 left-0 h-full w-full border-r pt-[var(--safe-top)] pb-[var(--safe-bottom)] data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left sm:max-w-sm',
          side === 'top' &&
            'inset-x-0 top-0 h-auto border-b pt-[var(--safe-top)] data-[state=closed]:slide-out-to-top data-[state=open]:slide-in-from-top',
          side === 'bottom' &&
            'inset-x-0 bottom-0 h-auto border-t pb-[var(--safe-bottom)] data-[state=closed]:slide-out-to-bottom data-[state=open]:slide-in-from-bottom',
          className,
        )}
        {...props}
      >
        {children}
        {showCloseButton && (
          <SheetPrimitive.Close className="absolute top-[calc(1rem+var(--safe-top))] right-4 rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none data-[state=open]:bg-secondary">
            <XIcon className="size-4" />
            <span className="sr-only">Close</span>
          </SheetPrimitive.Close>
        )}
      </SheetPrimitive.Content>
    </SheetPortal>
  )
}

function SheetHeader({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="sheet-header"
      className={cn('flex flex-col gap-1.5 p-4', className)}
      {...props}
    />
  )
}

function SheetFooter({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="sheet-footer"
      className={cn('mt-auto flex flex-col gap-2 p-4', className)}
      {...props}
    />
  )
}

function SheetTitle({ className, ...props }: React.ComponentProps<typeof SheetPrimitive.Title>) {
  return (
    <SheetPrimitive.Title
      data-slot="sheet-title"
      className={cn('font-semibold text-foreground', className)}
      {...props}
    />
  )
}

function SheetDescription({
  className,
  ...props
}: React.ComponentProps<typeof SheetPrimitive.Description>) {
  return (
    <SheetPrimitive.Description
      data-slot="sheet-description"
      className={cn('text-sm text-muted-foreground', className)}
      {...props}
    />
  )
}

export {
  Sheet,
  SheetTrigger,
  SheetClose,
  SheetContent,
  SheetHeader,
  SheetFooter,
  SheetTitle,
  SheetDescription,
}
