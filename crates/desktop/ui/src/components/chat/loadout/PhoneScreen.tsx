import { ChevronLeft } from 'lucide-react'
import { useEffect, useRef, type ReactNode } from 'react'
import { cn } from 'cn'
import { Button } from '@/components/ui/button'
import { MobileScreen } from '@/components/ui/safe-chrome'

/**
 * A phone's full-screen sheet on the shared `MobileScreen` primitive (the clock, the home indicator and the landscape
 * sides are cleared by it, never by a second inset hack here): a top bar with Back and the title, a scrolling body and
 * an optional footer for the primary action. Escape and Back close it; focus moves in and returns to the opener.
 */
export function PhoneScreen({
  label,
  onClose,
  footer,
  className,
  inert,
  children,
}: {
  label: string
  onClose: () => void
  footer?: ReactNode
  className?: string
  /** Set while another sheet is open on top of this one. */
  inert?: boolean
  children: ReactNode
}) {
  const back = useRef<HTMLButtonElement>(null)
  useEffect(() => {
    const opener = document.activeElement as HTMLElement | null
    back.current?.focus()
    return () => opener?.focus?.()
  }, [])
  return (
    <MobileScreen
      role="dialog"
      aria-modal="true"
      aria-label={label}
      inert={inert ? true : undefined}
      className={cn('z-50', className)}
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.stopPropagation()
          onClose()
        }
      }}
    >
      <div className="flex h-12 shrink-0 items-center gap-1 border-b border-border-subtle px-2">
        <Button ref={back} variant="ghost" size="icon" className="rounded-lg text-fg-secondary pointer-coarse:size-11" aria-label="Back" onClick={onClose}>
          <ChevronLeft className="size-5" />
        </Button>
        <h2 className="min-w-0 truncate text-base font-semibold">{label}</h2>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 py-4">{children}</div>
      {footer && <div className="shrink-0 border-t border-border-subtle px-4 py-3">{footer}</div>}
    </MobileScreen>
  )
}
