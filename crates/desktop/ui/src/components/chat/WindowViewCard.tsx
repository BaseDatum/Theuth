import { AppWindow, Monitor, PanelRight } from 'lucide-react'
import { openWindowTile, type WindowProps } from '@/components/tiles/open'
import { useTileHost } from '@/components/tiles/host'
import { Button } from '@/components/ui/button'
import { Sheet, SheetClose, SheetContent, SheetTitle } from '@/components/ui/sheet'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { WindowViewer } from '@/components/window/WindowViewer'
import { isDesktopWindowId } from '@/components/window/wire'
import { notify as toast } from '@/lib/notify'
import { canPopout, openPopout } from '@/lib/popout'
import { disclosureKey, useDisclosure } from '@/lib/tool-runs'
import { cn } from '@/lib/utils'
import { Capability } from '@/rpc/capabilities'
import type { Entry } from '@/store/sessions'
import { toolKey } from './disclosure'
import { ToolSpinner } from './Indicators'
import { windowRequirements } from './requirements'
import { OpenLabel, openLabel, useHostTileOpen } from './ViewOpenedCard'
import { toolCardFill } from './tool-card'

type Tool = Extract<Entry, { kind: 'tool' }>

export type WindowCall = {
  title: string
  windowId: string | null
  app: string
  engine?: string
  interactive: boolean
}

/**
 * 240 §3.1 receipt line (`show_window` or `show_desktop`):
 * `(window|desktop) view opened · <title> · tile window:<window_id>[?engine=<urlencoded_engine>&app=<urlencoded_app>&interactive=<true|false>]`
 */
const WINDOW_RECEIPT = /^(?:window|desktop) view opened · (.*) · tile window:([^\s?]+)(?:\?(\S+))?$/m

const WINDOW_ID_PREFIXES = ['w-', 'hwnd-', 'x11-', 'wl-', 'display-'] as const

/**
 * Match Rust `winstream::split_engine_prefix` (240 §3.1):
 * only splits `<engine>:<window_id>` when the engine prefix is non-empty and the
 * remainder begins with a recognized window-ID prefix (`w-`, `hwnd-`, `x11-`, `wl-`),
 * so Wayland IDs containing colons (e.g. `wl-app:123`) pass through unchanged.
 */
export function splitEnginePrefix(raw: string): { engine?: string; windowId: string } {
  const colon = raw.indexOf(':')
  if (colon > 0) {
    const candidateEngine = raw.slice(0, colon)
    const rest = raw.slice(colon + 1)
    if (WINDOW_ID_PREFIXES.some((prefix) => rest.startsWith(prefix))) {
      return { engine: candidateEngine, windowId: rest }
    }
  }
  return { windowId: raw }
}

/** Parse a `show_window` receipt (falling back to tool args while pending or on error). */
export function windowCall(tool: Pick<Tool, 'args' | 'result'>): WindowCall {
  const output = tool.result && !tool.result.isError ? tool.result.output : ''
  const m = WINDOW_RECEIPT.exec(output)
  if (m) {
    let windowId = m[2] as string
    let engine: string | undefined
    let app = ''
    let interactive = true

    if (m[3]) {
      const params = new URLSearchParams(m[3])
      const eng = params.get('engine')?.trim()
      if (eng) engine = eng
      const appParam = params.get('app')?.trim()
      if (appParam) app = appParam
      if (params.has('interactive')) {
        interactive = params.get('interactive') !== 'false' && params.get('interactive') !== '0'
      }
    }

    const split = splitEnginePrefix(windowId)
    windowId = split.windowId
    if (!engine && split.engine) {
      engine = split.engine
    }

    return {
      title: (m[1] as string).trim(),
      windowId,
      app,
      ...(engine ? { engine } : {}),
      interactive,
    }
  }

  const args = (tool.args ?? {}) as {
    window_id?: unknown
    title?: unknown
    app?: unknown
    engine?: unknown
    interactive?: unknown
  }
  const title =
    [args.title, args.app, args.window_id].find((v): v is string => typeof v === 'string' && v.trim() !== '') ?? ''
  const app = typeof args.app === 'string' ? args.app.trim() : ''
  const engine = typeof args.engine === 'string' && args.engine.trim() !== '' ? args.engine.trim() : undefined
  const interactive = typeof args.interactive === 'boolean' ? args.interactive : true
  return {
    title,
    windowId: null,
    app,
    ...(engine ? { engine } : {}),
    interactive,
  }
}

/**
 * Transcript card for a `show_window` call (240 §4.1): displays app, title, optional engine badge,
 * and an **Open** / **Focus** / **Reopen** button that opens the `window` tile on desktop/tablet
 * or a full-screen sheet on mobile/non-tiling viewports.
 */
export function WindowViewCard({ tool, session }: { tool: Tool; session: string }) {
  const host = useTileHost()
  const [sheetOpen, setSheetOpen] = useDisclosure(disclosureKey(toolKey(tool.callId), 'window-sheet'))
  const call = windowCall(tool)
  const windowId = call.windowId
  const tileKey = windowId ? (call.engine ? `${call.engine}:${windowId}` : windowId) : ''
  const shown = useHostTileOpen(host, 'window', tileKey)
  const failed = tool.result?.isError === true
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const isDesktop = Boolean(
    tool.name === 'show_desktop' || (windowId && isDesktopWindowId(windowId)),
  )

  const propsOf = (wid: string): WindowProps => ({
    windowId: wid,
    title: call.title || call.app || wid,
    app: call.app,
    ...(call.engine ? { engine: call.engine } : {}),
    interactive: call.interactive,
  })

  const open = (wid: string) => {
    const props = propsOf(wid)
    if (host && openWindowTile(host, props) !== null) return
    if (canPopout()) {
      void openPopout({ kind: 'tile', tile: 'window', session, props }).catch((e: unknown) => toast.error(String(e)))
      return
    }
    setSheetOpen(true)
  }

  const popOut = (wid: string) => {
    void openPopout({ kind: 'tile', tile: 'window', session, props: propsOf(wid) }).catch((e: unknown) =>
      toast.error(String(e)),
    )
  }

  return (
    <div
      className={cn('my-2 min-w-0 rounded-xl border border-border-subtle px-4 py-3 text-sm', toolCardFill)}
      data-window-card={tileKey || undefined}
    >
      <div className="flex min-w-0 items-center gap-3">
        {isDesktop ? (
          <Monitor className="size-5 shrink-0 text-fg-secondary" />
        ) : (
          <AppWindow className="size-5 shrink-0 text-fg-secondary" />
        )}
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex min-w-0 items-center gap-1.5">
            <span className="truncate font-medium">
              {call.title || call.app || (isDesktop ? 'Desktop' : 'Window')}
            </span>
            {call.engine && (
              <span
                data-window-engine={call.engine}
                className="shrink-0 rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary"
              >
                {call.engine}
              </span>
            )}
            {!call.interactive && (
              <span className="shrink-0 rounded bg-layer-2 px-1.5 py-0.5 text-[11px] text-fg-tertiary">
                view-only
              </span>
            )}
          </div>
          {(call.app || windowId) && (
            <span className="truncate font-mono text-xs text-fg-secondary">
              {[call.app, windowId].filter(Boolean).join(' · ')}
            </span>
          )}
        </div>
        {running && <ToolSpinner />}
        {windowId && (
          <Button variant="outline" size="sm" onClick={() => open(windowId)}>
            {host ? (
              <OpenLabel label={openLabel(true, shown)} />
            ) : (
              <>
                <PanelRight />
                Open
              </>
            )}
          </Button>
        )}
        {windowId && canPopout() && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                className="text-fg-secondary"
                aria-label="Open in new window"
                onClick={() => popOut(windowId)}
              >
                <AppWindow className="size-4" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>Open in new window</TooltipContent>
          </Tooltip>
        )}
      </div>
      {failed && <p className="mt-2 text-xs text-destructive wrap-anywhere">{tool.result?.output}</p>}

      {windowId && sheetOpen && (
        <Sheet open={sheetOpen} onOpenChange={setSheetOpen}>
          <SheetContent
            side="bottom"
            showCloseButton={false}
            className="top-0 bottom-auto flex h-[var(--visible-band,100dvh)] flex-col gap-0 overflow-hidden p-0"
          >
            <div className="flex h-12 shrink-0 items-center border-b border-border-subtle px-4">
              <SheetTitle className="truncate text-base">{call.title || call.app || 'Window'}</SheetTitle>
              <SheetClose className="ml-auto flex size-11 items-center justify-center rounded-full text-fg-secondary active:bg-layer-3">
                <span aria-hidden>✕</span>
                <span className="sr-only">Close</span>
              </SheetClose>
            </div>
            <div className="flex min-h-0 flex-1 flex-col">
              <Capability required={windowRequirements}>
                <WindowViewer
                  windowId={windowId}
                  title={call.title}
                  app={call.app}
                  engine={call.engine}
                  interactive={call.interactive}
                />
              </Capability>
            </div>
          </SheetContent>
        </Sheet>
      )}
    </div>
  )
}
