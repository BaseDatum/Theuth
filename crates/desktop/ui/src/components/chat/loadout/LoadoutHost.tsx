import { SlidersHorizontal } from 'lucide-react'
import { useNavigate } from '@tanstack/react-router'
import { type RefObject, useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover'
import { useIsMobile } from '@/hooks/use-mobile'
import { panelGeometry } from '@/lib/header'
import { useQuerySupport } from '@/rpc/capabilities'
import { LoadoutPanel, useLoadoutText } from './LoadoutPanel'
import { PhoneScreen } from './PhoneScreen'
import { restartRequirements } from './requirements'
import { RestartDialog } from './RestartDialog'
import { useRefreshLoadoutAtTurnEnd, useSessionLoadout } from './queries'

/** The header's chip: what the chat runs on (`Everything` or the profile names). It opens the loadout. */
export function LoadoutChip({ session, open, onToggle, buttonRef }: { session: string; open: boolean; onToggle: () => void; buttonRef: RefObject<HTMLButtonElement | null> }) {
  const text = useLoadoutText(session)
  return (
    <Button
      ref={buttonRef}
      variant="ghost"
      data-loadout-chip=""
      className="h-7 max-w-56 shrink-0 gap-1.5 rounded-full px-2.5 text-xs text-fg-secondary"
      title={text}
      aria-label={`Session loadout: ${text ?? 'loading'}`}
      aria-haspopup="dialog"
      aria-expanded={open}
      onClick={onToggle}
    >
      <SlidersHorizontal className="size-3.5 shrink-0" aria-hidden />
      <span className="truncate">{text ?? '…'}</span>
    </Button>
  )
}

/** The chevron menu row's detail: the same text as the chip. */
export function LoadoutRowDetail({ session }: { session: string }) {
  return <>{useLoadoutText(session)}</>
}

/**
 * The loadout surface and the restart flow it leads to, mounted once by the header: a popover under the header on
 * desktop and iPad (centred on the pane like the chevron panel, so it fits a narrow split pane), a full-screen sheet on
 * a phone. Restart opens its own dialog (a sheet on a phone) and then opens the new chat.
 */
export function LoadoutHost({
  session,
  header,
  chipRef,
  open,
  onOpenChange,
  locked,
  running,
}: {
  session: string
  /** The `<header>`: the popover hangs under it; its parent, the pane, bounds the popover. */
  header: RefObject<HTMLElement | null>
  chipRef: RefObject<HTMLButtonElement | null>
  open: boolean
  onOpenChange: (open: boolean) => void
  /** A chat the engine always keeps on Everything: Restart is disabled with the reason. */
  locked: boolean
  running: boolean
}) {
  const mobile = useIsMobile()
  const navigate = useNavigate()
  const canRestart = useQuerySupport([...restartRequirements.methods])
  const [restarting, setRestarting] = useState(false)
  const loadout = useSessionLoadout(session).data?.loadout
  useRefreshLoadoutAtTurnEnd(session)

  // Under the chip when the bar shows it; else (compact bar: the chip is a row in the chevron menu) under the header.
  const onChip = !!chipRef.current?.isConnected
  const anchor = useRef({ getBoundingClientRect: () => (chipRef.current?.isConnected ? chipRef.current : header.current)?.getBoundingClientRect() ?? new DOMRect() })
  // Re-measure while open when the pane resizes (split drag, window resize).
  const [, bump] = useState(0)
  useEffect(() => {
    const pane = header.current?.parentElement
    if (!open || mobile || !pane) return
    const ro = new ResizeObserver(() => bump((n) => n + 1))
    ro.observe(pane)
    return () => ro.disconnect()
  }, [open, mobile, header])
  const pane = header.current?.parentElement?.getBoundingClientRect()
  const geo = pane ? panelGeometry(pane.left, pane.right, window.innerWidth) : { left: 0, width: 0 }

  const startRestart = () => {
    setRestarting(true)
    if (!mobile) onOpenChange(false)
  }
  const restarted = (next: string) => {
    setRestarting(false)
    onOpenChange(false)
    void navigate({ to: '/c/$session', params: { session: next } })
  }
  const panel = <LoadoutPanel session={session} locked={locked} onRestart={canRestart ? startRestart : undefined} />

  return (
    <>
      {mobile ? (
        open && (
          <PhoneScreen label="Session loadout" onClose={() => onOpenChange(false)} inert={restarting}>
            {panel}
          </PhoneScreen>
        )
      ) : (
        <Popover open={open} onOpenChange={onOpenChange}>
          <PopoverAnchor virtualRef={anchor} />
          <PopoverContent
            side="bottom"
            sideOffset={onChip ? 6 : 2}
            align={onChip ? 'end' : 'start'}
            alignOffset={onChip ? 0 : geo.left - (pane?.left ?? 0)}
            avoidCollisions={onChip}
            collisionPadding={8}
            style={{ width: onChip ? 'min(24rem, calc(100vw - 1rem))' : geo.width }}
            aria-label="Session loadout"
            className="p-0"
            onInteractOutside={(e) => {
              if (chipRef.current?.contains(e.target as Node)) e.preventDefault()
            }}
            onCloseAutoFocus={(e) => {
              if (restarting || !chipRef.current) return
              e.preventDefault()
              chipRef.current.focus()
            }}
          >
            <div className="max-h-[min(70vh,34rem)] overflow-y-auto overscroll-contain p-4">
              <h2 className="mb-3 text-sm font-semibold">Session loadout</h2>
              {panel}
            </div>
          </PopoverContent>
        </Popover>
      )}
      {restarting && <RestartDialog session={session} loadout={loadout} running={running} onClose={() => setRestarting(false)} onRestarted={restarted} />}
    </>
  )
}
