import { CircleHelp, RefreshCw, X } from 'lucide-react'
import { useEffect, useRef } from 'react'
import { SearchPanel } from '@/components/search/SearchPanel'
import { Button } from '@/components/ui/button'
import { Dialog, DialogClose, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { type SearchRequest, useSearchState } from '@/lib/search'
import { cn } from '@/lib/utils'

/** The visible search trigger nearest DOM order: the offcanvas sidebar keeps its trigger mounted off-screen, so test the viewport, not just display. */
function visibleTrigger(): HTMLElement | undefined {
  return [...document.querySelectorAll<HTMLElement>('[data-search-trigger]')].find((el) => {
    const r = el.getBoundingClientRect()
    return r.width > 0 && r.right > 0 && r.left < window.innerWidth
  })
}

type Props = {
  open: boolean
  onOpenChange(open: boolean): void
  /** Optional explicit `openSearch` request; a new object per event (backwards-compatible direct prop). */
  request?: SearchRequest
}

/**
 * ⌘K search dialog (49 §2, §5): wraps the shared `SearchPanel` bound to the per-engine `useSearchState`
 * store so query, category chips, results, selection and scroll survive dismissal and reopening. Uses a
 * fixed desktop dialog height so results changes never shift the input or chip row.
 */
export function SearchDialog({ open, onOpenChange, request }: Props) {
  const inputRef = useRef<HTMLInputElement>(null)
  const opener = useRef<HTMLElement | null>(null)
  const activated = useRef(false)
  const appliedRequest = useRef<SearchRequest | undefined>(undefined)

  useEffect(() => {
    if (!open) return
    activated.current = false
  }, [open])

  useEffect(() => {
    if (!open || !request || request === appliedRequest.current) return
    appliedRequest.current = request
    useSearchState.getState().applyRequest(request)
  }, [open, request])

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        onOpenAutoFocus={(e) => {
          opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null
          e.preventDefault()
          inputRef.current?.focus()
        }}
        onCloseAutoFocus={(e) => {
          // Activation hands focus to the destination; dismissal returns it to the opener, or to a trigger
          // still on screen when the opener left with the mobile drawer.
          e.preventDefault()
          if (activated.current) return
          const el = opener.current
          const back = el?.isConnected && el.getBoundingClientRect().width > 0 ? el : visibleTrigger()
          back?.focus()
        }}
        className={cn(
          'top-0 left-0 flex h-band w-screen max-w-none translate-x-0 translate-y-0 flex-col gap-0 rounded-none border-0 p-0',
          'pt-[var(--safe-top)] pr-[var(--safe-right)] pb-[var(--safe-bottom)] pl-[var(--safe-left)]',
          'md:top-[50%] md:left-[50%] md:h-[min(720px,calc(100dvh-4rem))] md:w-full md:max-w-[720px] md:translate-x-[-50%] md:translate-y-[-50%] md:rounded-lg md:border',
          'motion-reduce:animate-none motion-reduce:transition-none',
        )}
      >
        <SearchPanel
          mode="dialog"
          active={open}
          inputRef={inputRef}
          onClose={() => onOpenChange(false)}
          onActivate={() => {
            activated.current = true
          }}
          renderHeader={({ refreshing, help, cats, onRefresh, onToggleHelp }) => (
            <div className="flex h-11 shrink-0 items-center gap-1 border-b pr-1 pl-4">
              <DialogTitle className="mr-auto text-sm font-medium">Search</DialogTitle>
              <DialogDescription className="sr-only">
                Search sessions, artifacts, knowledge and knowledge history on this node. Arrow keys move
                between results; Enter opens the selected result.
              </DialogDescription>
              {/* Mobile: the footer is hidden, so Refresh and help live here as icons. */}
              <Button
                variant="ghost"
                size="icon"
                className="md:hidden"
                disabled={refreshing !== null || cats.length === 0}
                aria-busy={refreshing !== null}
                aria-label={refreshing ? 'Refreshing search sources' : 'Refresh search sources'}
                onClick={onRefresh}
              >
                <RefreshCw className={cn('size-[18px]', refreshing && 'motion-safe:animate-spin')} aria-hidden />
              </Button>
              <Button
                variant="ghost"
                size="icon"
                className="md:hidden"
                aria-label="Search help"
                aria-expanded={help}
                aria-controls="search-help"
                onClick={onToggleHelp}
              >
                <CircleHelp className="size-[18px]" aria-hidden />
              </Button>
              <DialogClose asChild>
                <Button variant="ghost" size="icon" aria-label="Close search">
                  <X className="size-[18px]" />
                </Button>
              </DialogClose>
            </div>
          )}
        />
      </DialogContent>
    </Dialog>
  )
}
