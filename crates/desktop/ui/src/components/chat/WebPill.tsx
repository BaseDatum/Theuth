import { ChevronUp, Globe } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Sheet, SheetContent, SheetDescription, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import { useIsMobile } from '@/hooks/use-mobile'
import { useKeyboardInset } from '@/lib/mobile'
import { pillOf, restoreWeb, useWebViews, type WebView } from '@/lib/web-views'

/** The page's origin when it is http(s), else `null`. */
function originOf(url: string): string | null {
  try {
    const u = new URL(url)
    return u.protocol === 'http:' || u.protocol === 'https:' ? u.origin : null
  } catch {
    return null
  }
}

/** The origin's `/favicon.ico` as an image, the globe when there is none (or it fails): no other request. */
function Favicon({ url }: { url: string }) {
  const origin = originOf(url)
  const [failed, setFailed] = useState<string | null>(null)
  if (!origin || failed === origin) return <Globe className="size-4 shrink-0 text-fg-secondary" aria-hidden="true" />
  return <img src={`${origin}/favicon.ico`} alt="" aria-hidden="true" referrerPolicy="no-referrer" className="size-4 shrink-0 rounded-sm" onError={() => setFailed(origin)} />
}

const label = (v: WebView) => v.title || originOf(v.current || v.url)?.replace(/^https?:\/\//, '') || 'Web page'

/**
 * 209 §7: `session`'s minimised web pages, right above its composer on a phone: the latest one's favicon and title (a
 * tap brings it back full screen, as it was: its native view was only hidden) and, with several, their count, which
 * lists them all to restore any. Another chat's pages are not here. Nothing on a tablet or desktop, where pages are
 * tiles.
 */
function WebPagesSheet({ open, onOpenChange, count, list }: { open: boolean; onOpenChange(open: boolean): void; count: number; list: readonly WebView[] }) {
  const inset = useKeyboardInset()
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetTrigger asChild>
        <Button variant="outline" className="h-10 min-w-10 rounded-full px-3 tabular-nums" aria-label={`${count} web pages`}>
          {count}
        </Button>
      </SheetTrigger>
      <SheetContent
        side="bottom"
        showCloseButton={false}
        style={inset > 0 ? { bottom: inset } : undefined}
        onOpenAutoFocus={(e) => e.preventDefault()}
        className="flex max-h-[min(70dvh,calc(var(--visible-band,100dvh)-2rem))] flex-col gap-0 rounded-t-2xl px-0 pt-0 pb-[calc(0.75rem+var(--safe-bottom))]"
      >
        <div className="mx-auto mt-2 mb-1 h-1 w-10 shrink-0 rounded-full bg-border" aria-hidden="true" />
        <SheetTitle className="px-4 py-2 text-sm font-semibold">Web pages ({count})</SheetTitle>
        <SheetDescription className="sr-only">Minimised web pages for this session</SheetDescription>
        <ul aria-label="Web pages" className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2">
          {list.map((v) => (
            <li key={v.id}>
              <Button
                variant="ghost"
                className="h-11 w-full justify-start gap-2 px-2"
                onClick={() => {
                  onOpenChange(false)
                  restoreWeb(v.id)
                }}
              >
                <Favicon url={v.current || v.url} />
                <span className="min-w-0 flex-1 truncate text-left">{label(v)}</span>
              </Button>
            </li>
          ))}
        </ul>
      </SheetContent>
    </Sheet>
  )
}

export function WebPill({ session }: { session: string }) {
  const phone = useIsMobile()
  const views = useWebViews((s) => s.views)
  const pill = useMemo(() => pillOf(views, session), [views, session])
  const [listing, setListing] = useState(false)
  if (!phone || !pill) return null
  const { latest, count, list } = pill
  return (
    <div className="mx-auto flex w-full shrink-0 items-center gap-2 px-4 pb-2" data-web-pill="">
      <Button variant="outline" className="h-10 min-w-0 flex-1 justify-start gap-2 rounded-full px-3" aria-label={`Show ${label(latest)}`} onClick={() => restoreWeb(latest.id)}>
        <Favicon key={latest.id} url={latest.current || latest.url} />
        <span className="min-w-0 flex-1 truncate text-left">{label(latest)}</span>
        <ChevronUp className="size-4 shrink-0 text-fg-secondary" aria-hidden="true" />
      </Button>
      {count > 1 && <WebPagesSheet open={listing} onOpenChange={setListing} count={count} list={list} />}
    </div>
  )
}
