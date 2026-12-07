import { Capability } from '@/rpc/capabilities'
import { requirements as costsRequirements } from '@/components/costs/requirements'
import { Outlet, createRootRoute, useRouterState } from '@tanstack/react-router'
import { Suspense, lazy, useCallback, useEffect, useRef, useState } from 'react'
import { PopoutErrorBoundary, PopoutLoadingPhase } from '@/components/launch/PopoutLoadingScreen'
import { SidebarInset, SidebarProvider } from '@/components/ui/sidebar'
import { ResidentCtx } from '@/components/costs/Resident'
import { pageTitle } from '@/lib/nav'
import { POPOUT, closePopoutOnMenuCloseTile, isPopout } from '@/lib/popout'
import { isIsland, isOverlay } from '@/lib/tauri'
import { remeasureViewport } from '@/lib/viewport'
import { useInsideTile } from '@/components/tiles/tile-context'

const LazyMainShell = lazy(() => import('./-MainShell').then((m) => ({ default: m.MainShell })))
const LazyCostsPrefetch = lazy(() => import('@/lib/costs/queries').then((m) => ({ default: m.CostsPrefetch })))
const LazyLiveTasks = lazy(() =>
  import('@/components/tasks/queries').then((m) => ({
    default: function LiveTasksBridge() {
      m.useLiveTasks()
      return null
    },
  })),
)
const LazyNewTaskHost = lazy(() => import('@/components/tasks/TaskModal').then((m) => ({ default: m.NewTaskHost })))

const NEW_TASK_EVENT = 'theuth:new-task'

/** 03 §0.1: the island webview gets no sidebar, search or hotkeys — just its route; the trail overlay (96 §5.3) likewise. A popout gets the routed column alone. Inside a view tile, render only the routed page without duplicating the shell chrome. */
export const Route = createRootRoute({ component: isIsland() || isOverlay() ? Outlet : RootSwitch })

function RootSwitch() {
  if (useInsideTile()) {
    return (
      <ResidentCtx value={false}>
        <div className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          <Outlet />
        </div>
      </ResidentCtx>
    )
  }
  return <WindowRoot />
}

/** Runs viewport re-measurement on every route change for both the main shell and pop-out windows (skipping embedded view tiles). */
function WindowRoot() {
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  useEffect(remeasureViewport, [pathname])
  if (isPopout()) return <Popped pathname={pathname} />
  return (
    <Suspense fallback={null}>
      <LazyMainShell />
    </Suspense>
  )
}

/** Replays the first `theuth:new-task` event once `NewTaskHost` has mounted and attached its listener. */
function NewTaskHostReplay({ detail, onReplayed }: { detail: unknown; onReplayed(): void }) {
  const replayed = useRef(false)
  useEffect(() => {
    if (replayed.current) return
    replayed.current = true
    window.dispatchEvent(new CustomEvent(NEW_TASK_EVENT, { detail }))
    onReplayed()
  }, [detail, onReplayed])
  return <LazyNewTaskHost />
}

/** Keeps `TaskModal` out of the pop-out boot bundle until a user actually opens `+ Task` / `+ New subtask`. */
function DeferredNewTaskHost() {
  const [loaded, setLoaded] = useState(false)
  const [pending, setPending] = useState<{ detail: unknown } | null>(null)
  const clearPending = useCallback(() => setPending(null), [])

  useEffect(() => {
    if (loaded) return
    const onNewTask = (e: Event) => {
      setPending({ detail: (e as CustomEvent).detail })
      setLoaded(true)
    }
    window.addEventListener(NEW_TASK_EVENT, onNewTask)
    return () => window.removeEventListener(NEW_TASK_EVENT, onNewTask)
  }, [loaded])

  if (!loaded) return null
  return (
    <Suspense fallback={null}>
      {pending ? <NewTaskHostReplay detail={pending.detail} onReplayed={clearPending} /> : <LazyNewTaskHost />}
    </Suspense>
  )
}

/** One chat, one artifact or one sidebar page (`page`) in its own window: the column without sidebar, search, drag
 * targets or the meeting bar. `SidebarProvider` stays because the headers read it, `open` because there is no rail to
 * reopen: no page shows a "Show sidebar" toggle or clears traffic lights (a popped window has its own OS title bar). */
function Popped({ pathname }: { pathname: string }) {
  const isPage = POPOUT?.kind === 'page'
  useEffect(closePopoutOnMenuCloseTile, [])
  useEffect(() => {
    const title = isPage ? pageTitle(pathname) : undefined
    if (title !== undefined) document.title = title
  }, [isPage, pathname])
  return (
    <SidebarProvider open className="h-band min-h-0">
      {/* A window has its own query cache: a page window (Costs, Tasks, …) loads its cube and live task updates itself;
       * solo pop-outs skip both and the shell's resident costs host stays out so `/costs` renders in the column. */}
      {isPage && (
        <Suspense fallback={null}>
          <LazyLiveTasks />
          <Capability required={costsRequirements} hide>
            <LazyCostsPrefetch />
          </Capability>
        </Suspense>
      )}
      <Capability required={{ methods: ['task_create'] }} hide>
        <DeferredNewTaskHost />
      </Capability>
      <SidebarInset className="min-h-0 overflow-hidden pt-[var(--safe-top)] pr-[var(--safe-right)] pb-[var(--safe-bottom)] pl-[var(--safe-left)]">
        <PopoutErrorBoundary target={POPOUT}>
          <Suspense fallback={<PopoutLoadingPhase target={POPOUT} />}>
            <Outlet />
          </Suspense>
        </PopoutErrorBoundary>
      </SidebarInset>
    </SidebarProvider>
  )
}
