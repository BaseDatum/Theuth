import { AppWindow, ExternalLink, Globe, Maximize2 } from 'lucide-react'
import { useTileOpen } from '@/components/tiles/open'
import { Button } from '@/components/ui/button'
import { useSidebarIsMobile } from '@/components/ui/sidebar'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { placeWeb, popOutWeb } from '@/lib/panes'
import { canPopout } from '@/lib/popout'
import { nativeWebViews } from '@/lib/web-view-native'
import { openInBrowser, restoreWeb, useWebViews, webLeaf } from '@/lib/web-views'
import type { Entry } from '@/store/sessions'
import { ToolSpinner } from './Indicators'
import { OpenLabel, openLabel } from './ViewOpenedCard'
import { toolCardFill } from './tool-card'

type Tool = Extract<Entry, { kind: 'tool' }>
export type WebCall = { id: string | null; url: string; title: string }

/** The receipt `web view opened · <title> · <url> · tile web:<id>` (205 §4.1). The transcript keeps a call's content,
 * not its `structured` value, so the id comes from here; the arguments stand in while the call is pending. */
const RECEIPT = /^web view opened · (.*) · (\S+) · tile web:([0-9a-f]{16})/

export function webCall(tool: Pick<Tool, 'args' | 'result'>): WebCall {
  const m = tool.result && !tool.result.isError ? RECEIPT.exec(tool.result.output) : null
  if (m) return { title: m[1] as string, url: m[2] as string, id: m[3] as string }
  const args = (tool.args ?? {}) as { url?: unknown; title?: unknown }
  const url = typeof args.url === 'string' ? args.url : ''
  return { id: null, url, title: typeof args.title === 'string' && args.title ? args.title : url }
}

/** **Open**: the frame's popped-out window, focused, when one holds it; else the frame's tile right of `session`'s pane
 * (an open one stays), or on a phone (`full`) the page full screen (209 §7), as it was when it had been shown before,
 * the keyboard down first (`restoreWeb`). */
export function openWebView(session: string, { id, url, title }: { id: string; url: string; title: string }, full = false): void {
  const store = useWebViews.getState()
  const view = store.views[id]
  if (!view) store.open({ id, session, url, title })
  // Before `full`: a narrow desktop window is a "phone" too, and its attach would be refused (`in-popout:`).
  if (view?.popped && canPopout()) {
    void popOutWeb({ id, session: view.session, url: view.current, title: view.title }).catch((e: unknown) => console.warn('open_window', e))
    return
  }
  if (full) return restoreWeb(id)
  placeWeb(session, id)
}

/** The card's pop out: the frame recorded first (the store may have lost it in a restart), so the main window never
 * attaches it back out of that window. */
function popOutCard(session: string, { id, url, title }: { id: string; url: string; title: string }): void {
  const view = useWebViews.getState().views[id]
  void popOutWeb({ id, session: view?.session || session, url: view?.current || url, title: view?.title || title }).catch((e: unknown) => console.warn('open_window', e))
}

/** The transcript card of a `show_web` call (205 §4.4): title, address, Open, pop out, open in browser. A phone does not
 * tile: with native views its Open shows the page full screen (209 §7); without (a browser) **Open in browser** is the
 * card's action. */
export function WebViewCard({ tool, session }: { tool: Tool; session: string }) {
  const isMobile = useSidebarIsMobile()
  const call = webCall(tool)
  const shown = useTileOpen(call.id ? webLeaf(call.id) : '')
  const failed = tool.result?.isError === true
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const id = call.id
  const full = isMobile && nativeWebViews()
  // Only a phone without native views makes Open in browser the card's labelled action.
  const external = isMobile && !full
  return (
    <div className={`my-2 min-w-0 rounded-xl border border-border-subtle ${toolCardFill} px-4 py-3 text-sm`} data-web-card={id ?? undefined}>
      <div className="flex min-w-0 items-center gap-3">
        <Globe className="size-5 shrink-0 text-fg-secondary" />
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="truncate font-medium">{call.title || 'Web page'}</span>
          <span className="truncate font-mono text-xs text-fg-secondary">{call.url}</span>
        </div>
        {running && <ToolSpinner />}
        {id && !external && (
          <Button variant="outline" size="sm" onClick={() => openWebView(session, { id, url: call.url, title: call.title }, full)}>
            {full ? (
              <>
                <Maximize2 />
                Open
              </>
            ) : (
              <OpenLabel label={openLabel(true, shown)} />
            )}
          </Button>
        )}
        {call.url && !failed && (
          <Button variant={external ? 'outline' : 'ghost'} size={external ? 'sm' : 'icon-sm'} className={external ? undefined : 'text-fg-secondary'} aria-label="Open in browser" onClick={() => openInBrowser(call.url)}>
            <ExternalLink className={external ? undefined : 'size-4'} />
            {external && 'Open in browser'}
          </Button>
        )}
        {id && canPopout() && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                className="text-fg-secondary"
                aria-label="Open in new window"
                onClick={() => popOutCard(session, { id, url: call.url, title: call.title })}
              >
                <AppWindow className="size-4" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>Open in new window</TooltipContent>
          </Tooltip>
        )}
      </div>
      {failed && <p className="mt-2 text-xs text-destructive wrap-anywhere">{tool.result?.output}</p>}
    </div>
  )
}
