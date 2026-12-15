// OAuth sign-in tile host for routes without a mounted Trellis workspace (Settings, Onboarding, …) and for iOS/phone
// layouts (where it renders the full-screen iOS web view tile wrapped in `safeChromeClass`).
// Also renders the dismissible one-line fallback notice whenever an IdP refuses the embedded browser.

import { AlertCircle, ArrowLeft, ExternalLink, Lock, RotateCw, X } from 'lucide-react'
import { useEffect, useRef } from 'react'
import { FrameFace, SignedInFace, WebFrame, useLiveFrame } from '@/components/chat/WebFrame'
import { rectOf, useNativeLayer, warn } from '@/components/chat/web-native-frame'
import { Button } from '@/components/ui/button'
import { safeChromeClass } from '@/components/ui/safe-chrome'
import { useIsMobile } from '@/hooks/use-mobile'
import { cancelOauthTile, useOauthTiles, type OauthFlow } from '@/lib/oauth-tile'
import { closeWeb, usePanes } from '@/lib/panes'
import { cn } from '@/lib/utils'
import * as native from '@/lib/web-view-native'
import { openInBrowser, webLeaf } from '@/lib/web-views'

export function OauthTileHost() {
  const mobile = useIsMobile()
  const activeFlow = useOauthTiles((s) => s.activeFlow)
  const flow = useOauthTiles((s) => (s.activeFlow !== null ? (s.flows[s.activeFlow] ?? null) : null))
  const fallbackNotice = useOauthTiles((s) => s.fallbackNotice)
  const dismissFallbackNotice = useOauthTiles((s) => s.dismissFallbackNotice)
  const tiled = usePanes((s) => (activeFlow !== null ? s.leaves.includes(webLeaf(activeFlow)) : false))

  const showTile = flow !== null && (flow.phase === 'open' || flow.phase === 'signed_in') && (mobile || !tiled)

  return (
    <>
      {showTile &&
        (mobile ? (
          <PhoneOauthTile key={flow.flow} flow={flow} />
        ) : (
          <div
            role="region"
            aria-label={flow.title}
            data-oauth-tile={flow.flow}
            className={cn(
              'fixed top-0 right-0 bottom-[var(--statusbar-h,0px)] z-40 flex w-[min(560px,50vw)] flex-col border-l bg-background shadow-2xl',
              safeChromeClass(['top', 'right']),
            )}
          >
            <WebFrame id={flow.flow} onClose={() => closeWeb(flow.flow)} />
          </div>
        ))}
      {fallbackNotice && (
        <div
          role="status"
          data-oauth-fallback-notice=""
          className={cn(
            'pointer-events-auto fixed inset-x-4 z-50 mx-auto flex max-w-2xl items-center gap-2 rounded-lg border bg-card px-3 py-2 text-xs leading-snug text-foreground shadow-lg',
            mobile ? 'bottom-[calc(var(--safe-bottom,0px)+2rem)]' : 'bottom-[calc(var(--statusbar-h,22px)+0.75rem)]',
          )}
        >
          <AlertCircle className="size-4 shrink-0 text-amber-500" aria-hidden="true" />
          <span className="min-w-0 flex-1">{fallbackNotice.text}</span>
          <Button
            variant="ghost"
            size="icon"
            className="size-6 shrink-0 rounded text-fg-secondary"
            aria-label="Dismiss sign-in notice"
            onClick={dismissFallbackNotice}
          >
            <X className="size-3.5" />
          </Button>
        </div>
      )}
    </>
  )
}

/** Full-screen iOS / phone sign-in web view tile wrapped in `safeChromeClass(['top', 'bottom'])`. */
function PhoneOauthTile({ flow }: { flow: OauthFlow }) {
  const id = flow.flow
  const signedIn = flow.phase === 'signed_in'
  const { view, current, live, remote, engine, force } = useLiveFrame(id)
  const frameLive = live && !signedIn
  const ref = useRef<HTMLDivElement>(null)
  const occluded = useNativeLayer(id, ref, frameLive, warn('web_view_attach'))

  // Mirror `PhoneWebView`: iOS frames the WKWebView through its scroll view's content offset, so reframe on
  // visualViewport resize/scroll and window scroll while the sign-in tile shows.
  useEffect(() => {
    const el = ref.current
    if (!frameLive || occluded || !el) return
    let frame = 0
    const again = () => {
      if (frame) return
      frame = requestAnimationFrame(() => {
        frame = 0
        void native.reframe(id, rectOf(el)).catch(warn('web_view_bounds'))
      })
    }
    const viewport = window.visualViewport
    viewport?.addEventListener('resize', again)
    viewport?.addEventListener('scroll', again)
    window.addEventListener('scroll', again)
    return () => {
      cancelAnimationFrame(frame)
      viewport?.removeEventListener('resize', again)
      viewport?.removeEventListener('scroll', again)
      window.removeEventListener('scroll', again)
    }
  }, [id, frameLive, occluded])

  const icon = 'size-8 shrink-0 rounded-lg text-fg-secondary'
  const url = current || flow.url

  return (
    <div
      role="region"
      aria-label={flow.title}
      data-oauth-tile={id}
      data-phone-oauth-tile={id}
      className={cn('fixed inset-x-0 top-0 z-50 flex h-band flex-col bg-background', safeChromeClass(['top', 'bottom']))}
    >
      <header className="flex h-[52px] shrink-0 items-center gap-0.5 pr-[max(0.375rem,var(--safe-right))] pl-[max(0.25rem,var(--safe-left))]">
        <Button
          variant="ghost"
          size="icon"
          className={icon}
          aria-label="Back"
          disabled={!frameLive}
          onClick={() => void native.history(id, -1).catch(warn('web_view_history'))}
        >
          <ArrowLeft className="size-4" />
        </Button>
        <Button
          variant="ghost"
          size="icon"
          className={icon}
          aria-label="Reload"
          disabled={!frameLive}
          onClick={() => void native.reload(id).catch(warn('web_view_reload'))}
        >
          <RotateCw className={cn('size-4', view?.loading && 'animate-spin')} />
        </Button>
        <div className="mx-1 flex min-w-0 flex-1 items-center gap-1">
          <Lock className="size-3 shrink-0 text-fg-secondary" aria-hidden="true" />
          <span data-oauth-title="" className="min-w-0 truncate text-xs font-medium text-foreground">
            {flow.title}
          </span>
        </div>
        <Button variant="ghost" size="icon" className={icon} aria-label="Open in Safari" onClick={() => openInBrowser(url)}>
          <ExternalLink className="size-4" />
        </Button>
        <Button variant="outline" size="xs" className="shrink-0 px-2" disabled={signedIn} onClick={() => void cancelOauthTile(id)}>
          Cancel
        </Button>
        <Button variant="ghost" size="icon" className={icon} aria-label="Close" onClick={() => closeWeb(id)}>
          <X className="size-4" />
        </Button>
      </header>
      <div ref={ref} data-web-frame={id} className="relative min-h-0 flex-1 border-t bg-muted/40">
        {signedIn ? (
          <SignedInFace title={flow.title} />
        ) : (
          <FrameFace live={frameLive} occluded={occluded} remote={remote} engine={engine} title={flow.title} url={url} onForce={force} />
        )}
      </div>
    </div>
  )
}
