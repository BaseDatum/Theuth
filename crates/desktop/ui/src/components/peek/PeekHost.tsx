import { createMemoryHistory, createRouter, RouterProvider, useNavigate } from '@tanstack/react-router'
import { ArrowLeft, ChevronDown, Folder, Layers } from 'lucide-react'
import { lazy, Suspense, useEffect, useState } from 'react'
import { InsideTileProvider } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { switchFromPeek, usePeek, type PeekEntry } from '@/lib/cross-space'
import { MAIN_ID, MAIN_LENS } from '@/lib/lens'
import { usePanes } from '@/lib/panes'
import { normalizeViewPath } from '@/lib/view-title'

const LazyLiveSession = lazy(() =>
  import('@/components/chat/LiveSession').then((m) => ({ default: m.LiveSession })),
)

/**
 * Temporary full-view Peek overlay (§5.1, §14 #3):
 * Covers the pane area with a bar ("← Back to <Space>" · project badge · "Switch to <Space> ⌘↩" / "Open in Main"),
 * leaving the active Space's saved Trellis layout completely untouched.
 */
export function PeekHost() {
  const peek = usePeek((s) => s.peek)
  const closePeek = usePeek((s) => s.closePeek)
  const activeWorkspaceId = usePanes((s) => s.activeWorkspaceId)
  const navigate = useNavigate()

  // If the user switches Space directly (sidebar, ⌘1–9, chip) while peeking, dismiss the peek.
  useEffect(() => {
    if (!peek) return
    if (activeWorkspaceId !== peek.previousSpace.id) {
      closePeek()
    }
  }, [activeWorkspaceId, peek, closePeek])

  const primarySwitchId = peek?.matchingSpaces[0]?.id ?? MAIN_ID

  // Keyboard shortcuts while peeking: Escape closes back to the previous Space; ⌘↩ switches into the target Space.
  useEffect(() => {
    if (!peek) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.defaultPrevented) {
        e.preventDefault()
        closePeek()
        return
      }
      if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !e.defaultPrevented) {
        e.preventDefault()
        switchFromPeek(primarySwitchId, (href) => void navigate({ href }))
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [peek, primarySwitchId, closePeek, navigate])

  if (!peek) return null

  const go = (href: string) => void navigate({ href })
  const primarySpace = peek.matchingSpaces[0]
  const multi = peek.matchingSpaces.length >= 2

  return (
    <div
      data-testid="peek-host"
      // Native web views sit above all DOM: the panes' web tiles hide while the peek covers them (`useNativeLayer`).
      data-native-cover=""
      role="region"
      aria-label={`Peeking outside ${peek.previousSpace.name}`}
      className="absolute inset-0 z-40 flex min-h-0 flex-col bg-background"
    >
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-border-subtle bg-layer-1 px-3 py-1.5 text-xs">
        <div className="flex min-w-0 items-center gap-2">
          <Button
            type="button"
            variant="ghost"
            size="xs"
            onClick={closePeek}
            className="gap-1.5 text-xs"
            data-testid="peek-back"
          >
            <ArrowLeft className="size-3.5" aria-hidden />
            <span>Back to {peek.previousSpace.name}</span>
          </Button>
          <span className="h-3.5 w-px bg-border-subtle" aria-hidden />
          <span className="inline-flex min-w-0 items-center gap-1 rounded-full border border-border-subtle bg-background px-2 py-0.5 text-[11px] text-fg-secondary">
            <Folder className="size-3 shrink-0 text-fg-tertiary" aria-hidden />
            <span className="truncate">{peek.target.project ?? 'Unfiled'}</span>
          </span>
          {peek.target.title && (
            <span className="hidden min-w-0 truncate text-fg-tertiary sm:inline">{peek.target.title}</span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {multi ? (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button type="button" variant="outline" size="xs" className="gap-1 text-xs" data-testid="peek-switch">
                  <Layers className="size-3" aria-hidden />
                  <span>Switch to {primarySpace?.name ?? MAIN_LENS.name}</span>
                  <kbd className="ml-0.5 text-[10px] text-fg-tertiary">⌘↩</kbd>
                  <ChevronDown className="size-3 opacity-60" aria-hidden />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {peek.matchingSpaces.map((sp) => (
                  <DropdownMenuItem key={sp.id} onSelect={() => switchFromPeek(sp.id, go)}>
                    Switch to {sp.name}
                  </DropdownMenuItem>
                ))}
                <DropdownMenuSeparator />
                <DropdownMenuItem onSelect={() => switchFromPeek(MAIN_ID, go)}>
                  Open in {MAIN_LENS.name}
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          ) : (
            <Button
              type="button"
              variant="outline"
              size="xs"
              className="gap-1.5 text-xs"
              data-testid="peek-switch"
              onClick={() => switchFromPeek(primarySwitchId, go)}
            >
              <span>{primarySpace ? `Switch to ${primarySpace.name}` : `Open in ${MAIN_LENS.name}`}</span>
              <kbd className="text-[10px] text-fg-tertiary">⌘↩</kbd>
            </Button>
          )}
        </div>
      </div>
      <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
        <PeekBody key={`${peek.target.kind}:${peek.target.id}:${peek.href}`} peek={peek} />
      </div>
    </div>
  )
}

function PeekBody({ peek }: { peek: PeekEntry }) {
  if (peek.target.kind === 'session') {
    return (
      <Suspense fallback={<div className="flex flex-1 items-center justify-center text-xs text-fg-tertiary">Loading…</div>}>
        <LazyLiveSession session={peek.target.id} first />
      </Suspense>
    )
  }
  return <PeekRouteBody href={peek.href} />
}

function PeekRouteBody({ href }: { href: string }) {
  const [innerRouter, setInnerRouter] = useState<ReturnType<typeof createRouter> | null>(null)
  const normalized = normalizeViewPath(href)

  useEffect(() => {
    let cancelled = false
    void import('@/routeTree.gen').then(({ routeTree }) => {
      if (cancelled) return
      const history = createMemoryHistory({ initialEntries: [normalized] })
      const router = createRouter({
        routeTree,
        history,
        defaultPreload: false,
      })
      setInnerRouter(router as ReturnType<typeof createRouter>)
    })
    return () => {
      cancelled = true
    }
  }, [normalized])

  if (!innerRouter) {
    return <div className="flex flex-1 items-center justify-center text-xs text-fg-tertiary">Loading…</div>
  }

  return (
    <InsideTileProvider>
      <RouterProvider router={innerRouter} />
    </InsideTileProvider>
  )
}
