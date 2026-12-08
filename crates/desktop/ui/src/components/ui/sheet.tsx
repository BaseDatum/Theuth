'use client'

import * as React from 'react'
import { cn } from 'cn'
import { XIcon } from 'lucide-react'
import { Dialog as SheetPrimitive } from 'radix-ui'

import { coversTopEdge, safeChromeStyle, type SafeEdge } from '@/components/ui/safe-chrome'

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
 * A phone sheet is a screen-tall surface, so it clears the insets (`ui/safe-chrome`) on every edge it touches. The
 * padding is inline style composed with the caller's `p-*`: a `p-0` can no longer swallow it. A side panel clears its
 * inner edge only while it is full width (`w-full`, and only below `sm`, where the base class makes it a panel), and a
 * bottom sheet clears its top only when the caller makes it screen-tall (`top-0`, `h-band`...).
 */
const SIDE_EDGES: Record<'top' | 'right' | 'bottom' | 'left', SafeEdge[]> = {
  top: ['top', 'left', 'right'],
  right: ['top', 'right', 'bottom'],
  bottom: ['bottom', 'left', 'right'],
  left: ['top', 'left', 'bottom'],
}
const INNER_EDGE = { right: 'left', left: 'right' } as const
const INNER_EDGE_REFS = {
  right: { left: 'var(--sc-left, var(--safe-left))' },
  left: { right: 'var(--sc-right, var(--safe-right))' },
} as const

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
  const classes = cn(
    'fixed z-50 flex flex-col gap-4 bg-background shadow-lg transition ease-in-out data-[state=closed]:animate-out data-[state=closed]:duration-300 data-[state=open]:animate-in data-[state=open]:duration-500',
    side === 'right' &&
      'inset-y-0 right-0 h-full w-full border-l data-[state=closed]:slide-out-to-right data-[state=open]:slide-in-from-right sm:max-w-sm sm:[--sc-left:0px]',
    side === 'left' &&
      'inset-y-0 left-0 h-full w-full border-r data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left sm:max-w-sm sm:[--sc-right:0px]',
    side === 'top' && 'inset-x-0 top-0 h-auto border-b data-[state=closed]:slide-out-to-top data-[state=open]:slide-in-from-top',
    side === 'bottom' &&
      'inset-x-0 bottom-0 h-auto border-t data-[state=closed]:slide-out-to-bottom data-[state=open]:slide-in-from-bottom',
    className,
  )
  const edges: SafeEdge[] = [...SIDE_EDGES[side]]
  if (side === 'bottom' && coversTopEdge(classes)) edges.push('top')
  if ((side === 'right' || side === 'left') && classes.split(/\s+/).includes('w-full')) edges.push(INNER_EDGE[side])
  const mergedStyle = safeChromeStyle(classes, style, edges, { refs: side === 'right' || side === 'left' ? INNER_EDGE_REFS[side] : undefined })
  return (
    <SheetPortal>
      <SheetOverlay />
      <SheetPrimitive.Content data-slot="sheet-content" data-safe-chrome={edges.join(' ')} style={mergedStyle} className={classes} {...props}>
        {children}
        {showCloseButton && (
          <SheetPrimitive.Close className="absolute top-[calc(1rem+var(--safe-top))] right-[calc(1rem+var(--sc-right,var(--safe-right,0px)))] rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none data-[state=open]:bg-secondary">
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
