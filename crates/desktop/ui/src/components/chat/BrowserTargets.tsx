// A chat's browsers — the agent's headless browser (`browser_*`, the `browser` tile / `BrowserLive`) and the pages its
// `show_web` calls opened (205, `web:<id>` leaves) — behind one trigger: the tray's Browser tile and dashes.

import { Globe } from 'lucide-react'
import { type MouseEvent, type ReactNode, useMemo, useState } from 'react'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Sheet, SheetContent, SheetDescription, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import { useIsMobile } from '@/hooks/use-mobile'
import { useKeyboardInset } from '@/lib/mobile'
import { type WebView, useWebViews } from '@/lib/web-views'
import { type Entry, useEntries } from '@/store/sessions'
import { BrowserIndicator } from './Indicators'
import { openWebView, webCall } from './WebViewCard'
import { usePayloadDrag } from './Panes'
import type { TrayDrag } from './tray-drag'

export type BrowserTarget = { kind: 'agent' } | { kind: 'web'; id: string; url: string; title: string }

/** `example.com:3000` of `url`, or `url` itself when it does not parse. */
export function hostOf(url: string): string {
  try {
    return new URL(url).host || url
  } catch {
    return url
  }
}

/**
 * The chat's browsers: the agent's (`agent`: one is running and this engine serves it) first, then one per web view
 * frame id, in the order the transcript's `show_web` calls first opened them. A closed tile is gone from the store
 * (`useWebViews.close`) but its call's receipt keeps the id, so it stays re-openable; a frame the store knows for
 * this chat but the transcript does not (yet) list comes last. The store's live address and title win over the call's.
 */
export function browserTargets(agent: boolean, entries: readonly Entry[], views: Record<string, WebView>, session: string): BrowserTarget[] {
  const web = new Map<string, Extract<BrowserTarget, { kind: 'web' }>>()
  for (const e of entries) {
    if (e.kind !== 'tool' || e.name !== 'show_web') continue
    const call = webCall(e)
    if (call.id !== null) web.set(call.id, { kind: 'web', id: call.id, url: call.url, title: call.title })
  }
  for (const v of Object.values(views)) if (v.session === session && !web.has(v.id)) web.set(v.id, { kind: 'web', id: v.id, url: v.url, title: v.title })
  const out: BrowserTarget[] = agent ? [{ kind: 'agent' }] : []
  for (const t of web.values()) {
    const v = views[t.id]
    out.push(v ? { ...t, url: v.current || t.url, title: v.title || t.title } : t)
  }
  return out
}

export function useBrowserTargets(session: string, agent: boolean): BrowserTarget[] {
  const entries = useEntries(session)
  const views = useWebViews((s) => s.views)
  return useMemo(() => browserTargets(agent, entries, views, session), [agent, entries, views, session])
}

/** A target's menu label and its tooltip/aria-label when it is the only one. */
export const targetLabel = (t: BrowserTarget): string => (t.kind === 'agent' ? "Agent's browser (live)" : t.title || hostOf(t.url) || 'Web page')
export const targetAction = (t: BrowserTarget): string => (t.kind === 'agent' ? "Open agent's browser" : `Open ${hostOf(t.url) || t.title || 'web page'}`)

export type OpenContext = {
  session: string
  /** The pane leaf (`useTileHost`), or `null` where nothing tiles. */
  host: string | null
  /** A phone whose shell has native web views: a page opens full screen (209 §7). */
  full: boolean
  /** The agent's browser: its tile, or the `BrowserLive` dialog. */
  openAgent(): void
  /** A page where nothing tiles and no native full screen exists: its `/web/$id` route. */
  route(t: Extract<BrowserTarget, { kind: 'web' }>): void
}

/** Open `t` as the transcript card's Open would: a tile right of the chat (or its pop-out window, focused), full screen
 * on a phone with native views, else the `/web/$id` route; the agent's browser as before. */
export function openTarget(t: BrowserTarget, ctx: OpenContext): void {
  if (t.kind === 'agent') return ctx.openAgent()
  const view = { id: t.id, url: t.url, title: t.title }
  if (ctx.host !== null) return openWebView(ctx.session, view)
  if (ctx.full) return openWebView(ctx.session, view, true)
  ctx.route(t)
}

function TargetIcon({ t, busy, size = 16 }: { t: BrowserTarget; busy: boolean; size?: number }) {
  return t.kind === 'agent' ? (
    <BrowserIndicator live={busy} size={size} className="text-fg-secondary" />
  ) : (
    <Globe size={size} className="shrink-0 text-fg-secondary" />
  )
}

/**
 * The chat's browsers behind one trigger: `children` in a plain button styled by `className` (the tray's Browser tile).
 * One target: a click opens it. Several: a click or a right-click lists them; picking one opens it.
 */
function BrowserSheet({
  open,
  onOpenChange,
  targets,
  busy,
  onOpen,
  trigger,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  targets: BrowserTarget[]
  busy: boolean
  onOpen(t: BrowserTarget): void
  trigger: ReactNode
}) {
  const inset = useKeyboardInset()
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetTrigger asChild>{trigger}</SheetTrigger>
      <SheetContent
        side="bottom"
        showCloseButton={false}
        style={inset > 0 ? { bottom: inset } : undefined}
        onOpenAutoFocus={(e) => e.preventDefault()}
        className="flex max-h-[min(75dvh,calc(var(--visible-band,100dvh)-2rem))] flex-col gap-0 rounded-t-2xl px-0 pt-0 pb-[calc(0.75rem+var(--safe-bottom))]"
      >
        <div className="mx-auto mt-2 mb-1 h-1 w-10 shrink-0 rounded-full bg-border" aria-hidden="true" />
        <SheetTitle className="px-4 py-2 text-sm font-semibold">Browsers ({targets.length})</SheetTitle>
        <SheetDescription className="sr-only">Choose a browser or web page to open</SheetDescription>
        <ul className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2" aria-label="Browsers">
          {targets.map((t) => (
            <li key={t.kind === 'agent' ? 'agent' : t.id}>
              <button
                type="button"
                data-browser-target={t.kind === 'agent' ? 'agent' : t.id}
                className="flex min-h-11 w-full items-center gap-2.5 rounded-lg px-3 py-2 text-left text-sm outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                onClick={() => {
                  onOpenChange(false)
                  onOpen(t)
                }}
              >
                <TargetIcon t={t} busy={busy} />
                <span className="flex min-w-0 flex-col">
                  <span className="truncate font-medium">{targetLabel(t)}</span>
                  {t.kind === 'web' && <span className="truncate font-mono text-xs text-fg-tertiary">{hostOf(t.url)}</span>}
                </span>
              </button>
            </li>
          ))}
        </ul>
      </SheetContent>
    </Sheet>
  )
}

export function BrowserButton({ targets, busy, onOpen, className, drag, children }: { targets: BrowserTarget[]; busy: boolean; onOpen(t: BrowserTarget): void; className?: string; drag?: TrayDrag; children: ReactNode }) {
  const mobile = useIsMobile()
  const [menu, setMenu] = useState(false)
  // One target drags into a pane like its dash (`usePayloadDrag`); a list behind its menu does not.
  const dragProps = usePayloadDrag(targets.length === 1 && drag ? drag.payload : null, drag?.title ?? '', drag?.prepare)
  const first = targets[0]
  if (!first) return null
  const one = targets.length === 1
  const label = one ? targetAction(first) : `Browsers (${targets.length})`
  const handlers = one
    ? { onClick: () => onOpen(first) }
    : {
        onContextMenu: (e: MouseEvent) => {
          e.preventDefault()
          setMenu(true)
        },
      }
  const trigger = (
    <button type="button" className={className} aria-label={label} title={label} {...handlers} {...dragProps}>
      {children}
    </button>
  )
  if (one) return trigger
  if (mobile) {
    return <BrowserSheet open={menu} onOpenChange={setMenu} targets={targets} busy={busy} onOpen={onOpen} trigger={trigger} />
  }
  return (
    <DropdownMenu open={menu} onOpenChange={setMenu}>
      <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="end" collisionPadding={8} className="w-72 max-w-[calc(100vw-1rem)]">
        <div className="max-h-[min(20rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto">
          {targets.map((t) => (
            <DropdownMenuItem
              key={t.kind === 'agent' ? 'agent' : t.id}
              data-browser-target={t.kind === 'agent' ? 'agent' : t.id}
              className="gap-2 pointer-coarse:min-h-11"
              onSelect={() => onOpen(t)}
            >
              <TargetIcon t={t} busy={busy} />
              <span className="flex min-w-0 flex-col">
                <span className="truncate">{targetLabel(t)}</span>
                {t.kind === 'web' && <span className="truncate font-mono text-xs text-fg-tertiary">{hostOf(t.url)}</span>}
              </span>
            </DropdownMenuItem>
          ))}
        </div>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
