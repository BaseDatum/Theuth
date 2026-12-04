// The session's panels, moved out of the header to the bar above the composer (thumb reach): terminals, browsers,
// whiteboards, artifacts, the sandbox desktop and the CodeMap. `useTray` gathers what the header used to (same queries,
// same capability gates) with each panel's opener; `BackgroundDashes` draws one dash per item and `TrayTiles` the opened
// tray's grid.

import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { type ReactNode, useMemo, useState } from 'react'
import { requirements as artifactRequirements } from '@/components/artifacts/requirements'
import { CodeMapButton, useCodemapAvailable } from '@/components/codemap/CodeMapHost'
import { requirements as codemapRequirements } from '@/components/codemap/requirements'
import { useSandboxes } from '@/components/settings/sandbox-queries'
import { useTileHost } from '@/components/tiles/host'
import { openBrowserTile, openTerminalsTile, openVmTile, showArtifact } from '@/components/tiles/open'
import { requirements as vmRequirements } from '@/components/vm/requirements'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Sheet, SheetContent, SheetDescription, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import { useIsMobile } from '@/hooks/use-mobile'
import { backgroundColors } from '@/lib/background-colors'
import { useKeyboardInset } from '@/lib/mobile'
import { canPopout, openPopout, popoutOpen } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { nativeWebViews } from '@/lib/web-view-native'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { useBrowserBusy, useSessionField, useSessions } from '@/store/sessions'
import { metaLine } from './ArtifactCard'
import { type BrowserTarget, BrowserButton, hostOf, openTarget, targetLabel, useBrowserTargets } from './BrowserTargets'
import { browserRequirements, terminalRequirements } from './requirements'
import { CategoryMark } from './CategoryMark'
import { TerminalLink } from './SubagentStrip'
import { usePayloadDrag } from './Panes'
import { artifactDrag, browserDrag, codemapDrag, type TrayDrag, terminalsDrag, vmDrag } from './tray-drag'
import { TerminalButton, useHasTerminals, useTerminals } from './TerminalViewer'
import { useSessionEnvironments } from '@/components/environments/api'
import type { ActiveEnvSummary } from '@/components/environments/types'

export type Tray = {
  session: string
  /** A terminal ever ran here (live or retained), on an engine that lists them. */
  terminals: boolean
  browsers: BrowserTarget[]
  browserBusy: boolean
  openBrowser(t: BrowserTarget): void
  /** Newest first. */
  artifacts: Artifact[]
  /** The owner engine is a sandbox VM with a desktop this window can show. */
  vm: { name: string; open(): void } | null
  codemap: boolean
  /** 232 §10: environments active on this session (shown as chips above the composer). */
  environments: ActiveEnvSummary[]
  /** 232 §10: environment names inherited from a parent session. */
  inheritedEnvironments: string[]
}

/** Everything the tray shows for `session`, behind the same gates the header used. */
export function useTray(session: string): Tray {
  const discovery = useConnection((s) => s.discovery)
  const host = useTileHost()
  const mobile = useIsMobile()
  const navigate = useNavigate()
  const api = useApi()
  const browser = useSessionField(session, 'browser')
  const browserBusy = useBrowserBusy(session)
  // The agent's headless browser (where this engine serves it) and the chat's `show_web` pages, closed ones included;
  // gated on the agent's browser alone, since a page needs no `browser_*`.
  const browsers = useBrowserTargets(session, !!browser && supports(discovery, browserRequirements))
  const artifactMap = useSessionField(session, 'artifacts')
  const artifactsOk = supports(discovery, artifactRequirements)
  const artifacts = useMemo(() => (artifactsOk ? [...(artifactMap?.values() ?? [])].sort((x, y) => y.created_at - x.created_at) : []), [artifactMap, artifactsOk])
  const terminals = useHasTerminals(session) && supports(discovery, terminalRequirements)
  const codemap = useCodemapAvailable(session) && supports(discovery, codemapRequirements)
  // 79 §6.5: the owner engine is a sandbox VM (`SessionSummary.owner` ↔ `SandboxInfo.engine`) → its desktop is one click away.
  const canSessions = useQuerySupport(['list_sessions'])
  const sessions = useQuery({ queryKey: queryKeys.sessions, queryFn: () => api.list_sessions(), enabled: canSessions })
  const owner = sessions.data?.find((s) => s.id === session)?.owner
  const sandboxes = useSandboxes()
  const sandbox = owner && supports(discovery, vmRequirements) ? sandboxes.data?.find((s) => s.engine === owner && s.vm?.desktop?.enabled) : undefined
  const vm =
    sandbox && (host !== null || canPopout())
      ? {
          name: sandbox.name,
          // A desktop already in its own window is focused there, never opened twice (one RFB session per VM).
          open: () => {
            const target = { kind: 'vm', name: sandbox.name } as const
            void (async () => {
              if (host === null || (await popoutOpen(target))) await openPopout(target)
              else openVmTile(host, sandbox.name)
            })().catch((e: unknown) => console.warn('open_window', e))
          },
        }
      : null
  const openBrowser = (t: BrowserTarget) =>
    openTarget(t, {
      session,
      host,
      full: mobile && nativeWebViews(),
      openAgent: () => (host === null ? useSessions.getState().setBrowserLive(session, true) : void openBrowserTile(host)),
      route: (w) => void navigate({ to: '/web/$id', params: { id: w.id }, search: { url: w.url, title: w.title } }),
    })
  const sessionEnvs = useSessionEnvironments(session)
  const environments = sessionEnvs.data?.active ?? []
  const inheritedEnvironments = sessionEnvs.data?.inherited ?? []
  return { session, terminals, browsers, browserBusy, openBrowser, artifacts, vm, codemap, environments, inheritedEnvironments }
}

/** The tray has something besides the background work `BackgroundArea` counts itself. */
export const trayHasItems = (t: Tray): boolean => t.terminals || !!t.browsers.length || !!t.artifacts.length || !!t.vm || t.codemap

function ArtifactsSheet({
  open,
  onOpenChange,
  session,
  artifacts,
  trigger,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  session: string
  artifacts: Artifact[]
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
        <SheetTitle className="px-4 py-2 text-sm font-semibold">Artifacts ({artifacts.length})</SheetTitle>
        <SheetDescription className="sr-only">Choose an artifact to open</SheetDescription>
        <ul className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2" aria-label="Artifacts">
          {artifacts.map((a) => (
            <li key={a.call_id}>
              <button
                type="button"
                className="flex min-h-11 w-full flex-col items-start justify-center rounded-lg px-3 py-2 text-left text-sm outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                onClick={() => {
                  onOpenChange(false)
                  showArtifact(session, a.call_id)
                }}
              >
                <span className="w-full truncate font-medium">{a.title}</span>
                <span className="w-full truncate text-xs text-fg-tertiary">
                  {metaLine(a)}
                  {a.version > 1 ? ` · v${a.version}` : ''}
                </span>
              </button>
            </li>
          ))}
        </ul>
      </SheetContent>
    </Sheet>
  )
}

/** The artifacts, newest first: one opens on a click, several list first (the header's `▣ N` dropdown). */
export function ArtifactsButton({ session, artifacts, className, children }: { session: string; artifacts: Artifact[]; className?: string; children: ReactNode }) {
  const mobile = useIsMobile()
  const [menu, setMenu] = useState(false)
  const only = artifacts.length === 1 ? artifacts[0] : undefined
  const drag = only ? artifactDrag(session, only.call_id, only.title) : null
  const dragProps = usePayloadDrag(drag?.payload ?? null, drag?.title ?? '')
  if (only) {
    return (
      <button type="button" className={className} title={`Open ${only.title}`} onClick={() => showArtifact(session, only.call_id)} {...dragProps}>
        {children}
      </button>
    )
  }
  const trigger = (
    <button type="button" className={className} title={`Artifacts (${artifacts.length})`}>
      {children}
    </button>
  )
  if (mobile) {
    return <ArtifactsSheet open={menu} onOpenChange={setMenu} session={session} artifacts={artifacts} trigger={trigger} />
  }
  return (
    <DropdownMenu open={menu} onOpenChange={setMenu}>
      <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="start" collisionPadding={8} className="w-72 max-w-[calc(100vw-1rem)]">
        <div className="max-h-[min(20rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto">
          {artifacts.map((a) => (
            <DropdownMenuItem key={a.call_id} className="flex-col items-start gap-0 pointer-coarse:min-h-11" onSelect={() => showArtifact(session, a.call_id)}>
              <span className="w-full truncate">{a.title}</span>
              <span className="w-full truncate text-xs text-fg-tertiary">
                {metaLine(a)}
                {a.version > 1 ? ` · v${a.version}` : ''}
              </span>
            </DropdownMenuItem>
          ))}
        </div>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** A tile: one full-width row like a card header — its dash, name, one line of detail and the count at the end. */
const TILE =
  'tray-float flex min-h-9 w-full min-w-0 shrink-0 items-center gap-2 rounded-xl border px-3 py-1.5 text-left outline-none hover:bg-layer-2 focus-visible:ring-[3px] focus-visible:ring-ring/50 aria-expanded:bg-layer-2 pointer-coarse:min-h-11'

function TileBody({ color, name, detail, count }: { color: string; name: string; detail: string; count: number }) {
  return (
    <>
      <CategoryMark color={color} />
      <span className="shrink-0 font-medium text-foreground">{name}</span>
      <span className="min-w-0 flex-1 truncate text-fg-tertiary">{detail}</span>
      <span className="shrink-0 text-fg-tertiary tabular-nums">{count}</span>
    </>
  )
}

/** A plain tile button that also drags its item into a pane (`usePayloadDrag`). */
function DragTile({ label, onClick, drag, children }: { label: string; onClick(): void; drag: TrayDrag; children: ReactNode }) {
  const props = usePayloadDrag(drag.payload, drag.title, drag.prepare)
  return (
    <button type="button" className={TILE} aria-label={label} onClick={onClick} {...props}>
      {children}
    </button>
  )
}

/**
 * Mounted only in the opened tray (`useTerminals` polls): one terminal opens on a tap (its pop-out, or in-page on iOS);
 * several open the viewer, which lists them.
 */
function TerminalsTile({ session, running }: { session: string; running: string[] }) {
  const host = useTileHost()
  const listed = useTerminals(session)
  const count = listed.length || running.length
  const one = listed.length === 1 ? { session: listed[0]!.session, job: listed[0]!.id } : !listed.length && running.length === 1 ? { session, job: running[0]! } : null
  const body = <TileBody color={backgroundColors.terminals.bg} name="Terminals" detail={listed.map((t) => t.name ?? t.command).join(' · ') || `${count} running`} count={count} />
  const drag = terminalsDrag(session)
  const dragProps = usePayloadDrag(one ? null : drag.payload, drag.title)
  return one ? (
    <TerminalLink session={one.session} job={one.job} label="Open terminal" name={listed[0]?.name ?? listed[0]?.command ?? 'Terminal'} className={TILE}>{body}</TerminalLink>
  ) : (
    <TerminalButton session={session} className={TILE} drag={dragProps} onOpen={() => (host === null ? window.dispatchEvent(new CustomEvent('theuth:terminals', { detail: { session } })) : void openTerminalsTile(host))}>{body}</TerminalButton>
  )
}

/**
 * The opened tray's grid, below the to-dos: one tile per kind with something in it. A tile with one item opens it; one
 * with several opens the list the header used to show (terminals: the viewer). Subagents, jobs, kernels and reminders
 * have no tile: their card below is their one row in the panel, so no category is listed twice.
 */
export function TrayTiles({ tray }: { tray: Tray }) {
  const { session } = tray
  const ptys = useSessionField(session, 'ptys')
  const terminals = useSessionField(session, 'terminals')
  const codemap = useSessionField(session, 'codemap')
  const running = useMemo(() => [...new Set([...(terminals ?? []), ...(ptys ?? [])])], [terminals, ptys])
  const tiles: ReactNode[] = []
  if (tray.terminals || running.length) tiles.push(<TerminalsTile key="terminals" session={session} running={running} />)
  if (tray.browsers.length) {
    tiles.push(
      <BrowserButton key="browser" targets={tray.browsers} busy={tray.browserBusy} onOpen={tray.openBrowser} className={TILE} drag={tray.browsers.length === 1 ? browserDrag(session, tray.browsers[0]!) : undefined}>
        <TileBody color={backgroundColors.browser.bg} name="Browser" detail={tray.browsers.map((t) => (t.kind === 'web' ? hostOf(t.url) || t.title : targetLabel(t))).join(' · ')} count={tray.browsers.length} />
      </BrowserButton>,
    )
  }
  if (tray.artifacts.length) {
    tiles.push(
      <ArtifactsButton key="artifacts" session={session} artifacts={tray.artifacts} className={TILE}>
        <TileBody color={backgroundColors.artifacts.bg} name="Artifacts" detail={tray.artifacts.map((a) => a.title).join(' · ')} count={tray.artifacts.length} />
      </ArtifactsButton>,
    )
  }
  if (tray.vm) {
    tiles.push(
      <DragTile key="desktop" label={`Desktop of ${tray.vm.name}`} onClick={tray.vm.open} drag={vmDrag(session, tray.vm.name)}>
        <TileBody color={backgroundColors.desktop.bg} name="Desktop" detail={tray.vm.name} count={1} />
      </DragTile>,
    )
  }
  if (tray.codemap) {
    const roots = codemap?.roots ?? []
    const root = codemap?.last?.root ?? roots.at(-1)
    tiles.push(
      <CodeMapButton key="codemap" session={session} className={TILE} drag={root === undefined ? undefined : codemapDrag(session, root)}>
        <TileBody color={backgroundColors.codemap.bg} name="Code map" detail={roots.map((r) => r.split('/').filter(Boolean).at(-1) ?? r).join(' · ')} count={roots.length} />
      </CodeMapButton>,
    )
  }
  if (!tiles.length) return null
  return <div data-tray-tiles="" className="flex shrink-0 flex-col gap-1.5 text-xs">{tiles}</div>
}
