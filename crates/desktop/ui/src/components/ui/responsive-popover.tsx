'use client'

import type { ReactNode } from 'react'
import { cn } from 'cn'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Sheet, SheetContent, SheetDescription, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import { useIsMobile } from '@/hooks/use-mobile'
import { useKeyboardInset } from '@/lib/mobile'

export type ResponsivePopoverProps = {
  open?: boolean
  onOpenChange?: (open: boolean) => void
  /** Trigger element passed via `asChild` to `PopoverTrigger` (desktop) or `SheetTrigger` (mobile). */
  trigger: ReactNode
  /** Accessible title for the mobile bottom sheet (and visible heading when `showTitle` is set). */
  title: string
  /** Optional accessible description for the mobile bottom sheet; falls back to `title`. */
  description?: string
  /** Render `title` visibly above the mobile sheet body instead of screen-reader only. */
  showTitle?: boolean
  side?: 'top' | 'right' | 'bottom' | 'left'
  align?: 'start' | 'center' | 'end'
  sideOffset?: number
  collisionPadding?: number
  /** Extra classes for desktop `PopoverContent`. Never pass `overflow-y-auto` / `overflow-hidden` here (Liquid Glass `::before`/`::after` rule). */
  popoverClassName?: string
  /** Extra classes for mobile `SheetContent`. */
  sheetClassName?: string
  /** Extra classes for the mobile inner scroll container. */
  sheetBodyClassName?: string
  /** Allow Radix to auto-focus inside the mobile sheet on open (default `false` so action sheets don't pop the iOS keyboard). */
  autoFocusMobile?: boolean
  /** Desktop `PopoverContent` open-autofocus hook; `preventDefault()` keeps focus where it is (no soft keyboard on a coarse pointer). */
  onOpenAutoFocus?: (event: Event) => void
  children?: ReactNode
}

/**
 * Renders a portaled Radix `Popover` on desktop (`>= 768px`) and a keyboard-aware bottom `Sheet`
 * on mobile (`useIsMobile()`).
 *
 * Mobile sheet behavior:
 * - Caps height to `min(80dvh, calc(var(--visible-band, 100dvh) - 2rem))`
 * - Shifts above the iOS soft keyboard via `useKeyboardInset()` (`bottom: inset`)
 * - Preserves safe-area bottom clearance through `SheetContent` + inner padding
 * - Keeps scrolling on an inner wrapper (`overflow-y-auto overscroll-contain`), never on `PopoverContent`
 */
function MobileSheetPopover({
  open,
  onOpenChange,
  trigger,
  title,
  description,
  showTitle,
  sheetClassName,
  sheetBodyClassName,
  autoFocusMobile,
  children,
}: Pick<
  ResponsivePopoverProps,
  | 'open'
  | 'onOpenChange'
  | 'trigger'
  | 'title'
  | 'description'
  | 'showTitle'
  | 'sheetClassName'
  | 'sheetBodyClassName'
  | 'autoFocusMobile'
  | 'children'
>) {
  const inset = useKeyboardInset()
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetTrigger asChild>{trigger}</SheetTrigger>
      <SheetContent
        side="bottom"
        showCloseButton={false}
        style={inset > 0 ? { bottom: inset } : undefined}
        onOpenAutoFocus={!autoFocusMobile ? (e) => e.preventDefault() : undefined}
        className={cn(
          'flex max-h-[min(80dvh,calc(var(--visible-band,100dvh)-2rem))] flex-col gap-0 rounded-t-2xl p-0',
          sheetClassName,
        )}
      >
        <div className="mx-auto mt-2 mb-1 h-1 w-10 shrink-0 rounded-full bg-border" aria-hidden="true" />
        <SheetTitle className={showTitle ? 'shrink-0 px-4 pt-1 pb-2 text-sm font-semibold' : 'sr-only'}>
          {title}
        </SheetTitle>
        <SheetDescription className="sr-only">{description ?? title}</SheetDescription>
        <div className={cn('min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 pt-1 pb-3', sheetBodyClassName)}>
          {children}
        </div>
      </SheetContent>
    </Sheet>
  )
}

export function ResponsivePopover({
  open,
  onOpenChange,
  trigger,
  title,
  description,
  showTitle = false,
  side = 'top',
  align = 'start',
  sideOffset = 8,
  collisionPadding = 8,
  popoverClassName,
  sheetClassName,
  sheetBodyClassName,
  autoFocusMobile = false,
  onOpenAutoFocus,
  children,
}: ResponsivePopoverProps) {
  const isMobile = useIsMobile()

  if (isMobile) {
    return (
      <MobileSheetPopover
        open={open}
        onOpenChange={onOpenChange}
        trigger={trigger}
        title={title}
        description={description}
        showTitle={showTitle}
        sheetClassName={sheetClassName}
        sheetBodyClassName={sheetBodyClassName}
        autoFocusMobile={autoFocusMobile}
      >
        {children}
      </MobileSheetPopover>
    )
  }

  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger asChild>{trigger}</PopoverTrigger>
      <PopoverContent
        side={side}
        align={align}
        sideOffset={sideOffset}
        collisionPadding={collisionPadding}
        onOpenAutoFocus={onOpenAutoFocus}
        aria-label={title}
        className={cn('max-w-[calc(100vw-1rem)]', popoverClassName)}
      >
        {children}
      </PopoverContent>
    </Popover>
  )
}
