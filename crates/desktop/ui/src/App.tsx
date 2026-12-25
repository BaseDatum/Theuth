import { QueryObserver, useQueryClient } from '@tanstack/react-query'
import { type ErrorComponentProps, RouterProvider, createMemoryHistory, createRouter } from '@tanstack/react-router'
import { TrayIcon } from '@tauri-apps/api/tray'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { register, unregister } from '@tauri-apps/plugin-global-shortcut'
import { bindLinkSettings } from '@/lib/link-settings'
import { bindOauthTileSettings } from '@/lib/oauth-tile-settings'
import { bindOauthTileConnection, handleOauthTileEvent, isOauthWebView, resetOauthTiles } from '@/lib/oauth-tile'
import { attentionDeepLink, parseDeepLink } from '@/lib/deep-links'
import { openDeepLink, registerDeepLinkNavigator } from '@/lib/open-deep-link'
import { installLinks } from '@/lib/open-link'
import { openTile } from '@/lib/open-link-tile'
import { useShortcuts } from '@/lib/shortcuts'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { ATTENTION_KEY } from '@/components/hud/queries'
import { QuitOverlay, useQuit } from '@/components/launch/QuitOverlay'
import { PreQuit, confirmQuit, tauriShellQuit } from '@/components/cells/QuitSheet'
import { type RelaunchHow, StartupScreen } from '@/components/launch/StartupScreen'
import { PopoutBootPlaceholder, PopoutConnectScreen, PopoutLoadingPhase } from '@/components/launch/PopoutLoadingScreen'
import { PairScreen } from '@/components/link/PairScreen'
import { AlertNotifier } from '@/lib/alerts'
import { installDictationListeners, refreshStatus, setModel } from '@/lib/dictation'
import { companionAlive, onCompanionAlive, useCompanionAlive } from '@/lib/companion'
import { usePowerLock } from '@/lib/power-lock'
import { UnlockHost } from '@/components/library/secrets/UnlockHost'
import { notifyBackgroundLiveBrowser, openAcrossLenses } from '@/lib/cross-space'
import { EngineSwitch } from '@/lib/engine-switch'
import { FocusTracker, Throttle, deriveFocus } from '@/lib/event-focus'
import { useMeetingHotkeys } from '@/lib/meeting-hotkeys'
import { useMeetingSettings } from '@/lib/meeting-settings'
import { notify } from '@/lib/notify'
import { notifyIfHidden } from '@/lib/os-notify'
import { isMobileLayout } from '@/hooks/use-mobile'
import { chatLeaves, closeWeb, pruneSessionFromAllWorkspaces, resetPanes, usePanes } from '@/lib/panes'
import { useNodeTerminalPopoutCleanup } from '@/lib/useNodeTerminalPopoutCleanup'
import { closeAllWebViews, installWebViewEvents, useWebViews } from '@/lib/web-views'
import { webViewOpened } from '@/lib/web-arrival'
import { diffViewOpened, fileViewOpened, noteViewOpened, ptyViewOpened, whiteboardViewOpened, windowViewOpened } from '@/lib/tile-arrival'
import { WHITEBOARD_VIEW_OPENED } from '@/components/whiteboard/wire'
import { closeAllTiles, closeSessionTiles } from '@/lib/tiles'
import { AgentTileBanner } from '@/components/chat/AgentTileBanner'
import { LinkMenuHost } from '@/components/chat/LinkMenu'
import { forgetArtifact } from '@/lib/artifact-cache'
import { startWebViewAgent } from '@/lib/web-view-agent'
import { startElementForms } from '@/lib/element-form'
import { isAndroid, isDesktop, isIos, isMobile } from '@/lib/platform'
import { POPOUT, closePopout, popoutMeeting, popoutSession } from '@/lib/popout'
import { ensurePushListeners, hydratePushPrefs, installPushForegroundWatcher, primePush, registerPushActionHandler, syncEnginePush, usePush } from '@/lib/push'
import { onOwnerChanged, onPeerChange, remoteAmong, settleAfterFollowLoss, withdrawRelayed } from '@/lib/owner'
import { usePrivateOwner } from '@/lib/private'
import { forgetLastRoute, hasLastRoute, loadLastRoute, saveLastRoute } from '@/lib/last-route'
import { markStartup } from '@/lib/startup-marks'
import { type BootSnapshot, bootSnapshot, buildSnapshot, clearBootSnapshot, markLive, setBootSnapshot, useSnapshotStale, writeBootSnapshot } from '@/lib/boot-snapshot'
import { queueing } from '@/lib/outbox'
import { queryKeys, useInvalidateOn } from '@/lib/rpc'
import { useSuffixSync } from '@/lib/suffix-sync'
import { installSpeechListeners } from '@/lib/speech'
import * as talk from '@/lib/talk'
import { installBriefingListeners } from '@/lib/briefing'
import { installBriefingPtt } from '@/lib/briefing-ptt'
import {
  type Connection,
  connection,
  onIosEngineReady,
  isIsland,
  isOverlay,
  isTauri,
  onCaptureHidden,
  onMenuEdit,
  onModelsProgress,
  onNavigate,
  onPointRefused,
  onQuitProgress,
  onQuitRequested,
  pointConfigure,
  quitAck,
  relaunch,
  setHiddenFromCapture,
  voiceKeyBind,
} from '@/lib/tauri'
import { startUpdateListener } from '@/lib/update'
import * as voiceKey from '@/lib/voice-key'
import { installStageReader } from '@/link/stage-reader'
import { LOCAL, applyMeshStatus, hasLocal, hydrateEngines, useEngines, useNeedsPairing } from '@/link/engines'
import { autoPair, watchNodes } from '@/link/nodes'
import { LinkTransport } from '@/link/transport'
import { type Api, makeApi } from '@/rpc/bindings/client'
import type { AttentionItem } from "@/rpc/bindings/method.roster.output"
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import { RpcClient, RpcError } from '@/rpc/client'
import type { TopicEvent } from '@/rpc/bindings/client'
import { disconnected, ready, supports } from '@/rpc/discovery'
import { routeTree } from '@/routeTree.gen'
import { useRelaunch } from '@/store/relaunch'
import { canMountBeforeInfo, followConnection, mirror, routerMounted, useConnection, watchDrops } from '@/store/connection'
import { useEventRate } from '@/store/event-rate'
import { EngineProvider, type Stores, dropScope, scope } from '@/store/engine-scope'
import { hydrateMeeting, installMeetingListeners } from '@/store/meeting'
import { dispatch, on, useSessions } from '@/store/sessions'
import { activeShares, trayBadge, usePublicShares } from '@/store/public-shares'
import { useUnlockRequests } from '@/store/unlock-requests'

/** 03 §0.1: the island webview loads the same bundle and lives at `/island`; the browser history cannot read a window label. */
const ISLAND = isIsland()
/** 96 §5.3: a trail overlay (`overlay-<n>`) renders `/overlay` and nothing else — no engine, no listeners but `point:*`. */
const OVERLAY = isOverlay()
/** A popout (`lib/popout.ts`) is a second shell at the route in its URL: it connects like main but registers none of main's singletons. */
const AUX = ISLAND || OVERLAY || POPOUT !== null
/** 176 C3, 42 §8.4: names this window's local socket in the engine's ws log lines and in `client_log`. */
const CLIENT_TAG = ISLAND ? 'island' : POPOUT ? 'popout' : isIos() ? 'ios-main' : isAndroid() ? 'android-main' : 'desktop-main'
/** 176 U4: a reconnect or a hidden spell shorter than this skips `info` and the liveness `list_sessions`. */
const CHEAP_GAP_MS = 30_000

function PopoutRoutePending() {
  return <PopoutLoadingPhase target={POPOUT} fullScreen />
}

function PopoutRouteError({ error, reset }: ErrorComponentProps) {
  return (
    <PopoutLoadingPhase
      target={POPOUT}
      fullScreen
      error={error instanceof Error ? error.message : String(error)}
      onRetry={() => {
        reset()
        void router.invalidate()
      }}
    />
  )
}

const router = createRouter({
  routeTree,
  history: ISLAND || OVERLAY ? createMemoryHistory({ initialEntries: [ISLAND ? '/island' : '/overlay'] }) : undefined,
  ...(POPOUT
    ? {
        defaultPendingMs: 0,
        defaultPendingMinMs: 0,
        defaultPendingComponent: PopoutRoutePending,
        defaultErrorComponent: PopoutRouteError,
      }
    : {}),
})

declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router
  }
}

/** rAF is paused while the window is hidden; a timer keeps events (and notifications) flowing then. */
const HIDDEN_DRAIN_MS = 250

/** Set by the local boot: 18 §3 — quitting `shutdown`s a daemon we started, not one we reused. */
let owned = false

/**
 * 25 §4.3 quit, 163: the overlay first (with the chats the engine is about to drain), then RPC `shutdown` if owned
 * (errors ignored: the socket may close first), then `quit_ack` — the shell's quit worker does the rest. The shell's
 * `quit-requested`, `/exit` and the startup screen's Quit all land here; a repeat only adds `restart` to the overlay.
 */
async function quit(restart = false): Promise<void> {
  if (!isDesktop()) return
  const local = scope(LOCAL)
  // 171 §5.3 (F6 a): a live cell run shows the pre-quit sheet before the overlay; Cancel keeps the app open.
  if (!(await confirmQuit(local.connection.getState().api, isTauri() ? tauriShellQuit : undefined))) return
  useQuit.getState().send({
    type: 'requested',
    restart,
    owned,
    at: Date.now(),
    slices: local.sessions.getState().sessions,
    summaries: local.qc.getQueryData<SessionSummary[]>(queryKeys.sessions) ?? [],
  })
  const api = local.connection.getState().api
  if (owned && api) await api.shutdown().catch(() => undefined)
  await quitAck()
}

/**
 * `info` into the connection store, then the engine's nodes (32 §8.2) and the dictation model (54 §0.5; a refusal — voice disabled, relay peer — marks the model failed, which hides every field mic and dims the composer's).
 * A mesh row also re-reads `mesh_status` (69 §4): whichever engine is the hub now names the mesh and its members.
 */
function loadInfo(st: Stores, api: Api): Promise<void> {
  const client = st.connection.getState().client
  const generation = client?.generation
  return api.info().then((info) => {
    if (client !== st.connection.getState().client || generation !== client?.generation || !client || !ready(client.discovery)) return
    st.connection.getState().setInfo(info)
    // 254 §7/P3: the engine answered; live data replaces whatever the first frame showed (the boot snapshot).
    if (!AUX) {
      if (st.id === LOCAL) markLive(info.data_dir)
      markStartup('live')
    }
    const kind = POPOUT?.kind
    if (!kind) void autoPair(st.id, api)
    if (useEngines.getState().engines.find((h) => h.id === st.id)?.kind === 'mesh') void api.mesh_status().then((s) => applyMeshStatus(st.id, s)).catch(() => undefined)
    if (!kind || kind === 'chat' || kind === 'page' || kind === 'talk' || kind === 'meeting' || kind === 'meeting-note') {
      void api.dictation_prewarm().then(setModel, (e: unknown) => setModel({ state: 'failed', message: e instanceof Error ? e.message : String(e) }))
      void refreshStatus(api).catch(() => undefined)
    }
    if (!kind || kind === 'chat' || kind === 'page' || kind === 'talk') {
      // 76 §5.2: a talk another window (or this one before a reload) runs shows its live dot and orb here too.
      void talk.refreshStatus(api).catch(() => undefined)
    }
    if (!kind || kind === 'chat' || kind === 'page' || kind === 'meeting' || kind === 'meeting-note') {
      // 03 §0.4: the meeting's state, topics and brief stack; disabled meetings leave it empty.
      void hydrateMeeting(api).catch(() => undefined)
    }
  }).catch((e: unknown) => {
    if (client === st.connection.getState().client && generation === client?.generation) throw e
  })
}

/**
 * LIVE-GLYPHS (2026-10-07): the sidebar's job/PTY/reminder sets are fed by live events only; after a (re)connect, a
 * gap or an engine switch the engine's `list_live_counts` snapshot is the truth (an engine without the method warns).
 */
function seedLive(st: Stores): void {
  const api = st.connection.getState().api
  if (!api) return
  api.list_live_counts().then(
    (rows) => st.sessions.getState().seedLive(rows),
    (e: unknown) => console.warn('[live] list_live_counts failed', e),
  )
}

/**
 * 142 F4: `running`/`activity` and the subtree rows are advanced by live events only; a relay socket parked overnight
 * loses the `TurnFinished`s that clear them, and nothing re-read them — the sidebar showed subagents running until a
 * relaunch. Reset every slice to what the engine reports: `list_sessions` for the running marks, `list_live_counts`
 * for the job/PTY/reminder glyphs. Called on reconnect, on a `Lagged` resync and on every return to the foreground.
 */
function reseedLiveness(st: Stores): void {
  seedLive(st)
  const api = st.connection.getState().api
  if (!api) return
  api.list_sessions().then(
    (rows) => st.sessions.getState().seedRunning(rows),
    (e: unknown) => console.warn('[live] list_sessions failed', e),
  )
}

/** 142 F4: a foreground return with a socket that still looks `open` (iOS froze the page; the relay parked it) re-reads liveness — the gap's events are gone either way. Only after `CHEAP_GAP_MS` hidden (176 U4). */
function useForegroundReseed(st: Stores): void {
  useEffect(() => {
    let hiddenAt = Number.POSITIVE_INFINITY
    const onVisible = () => {
      if (document.visibilityState === 'hidden') hiddenAt = Date.now()
      else if (Date.now() - hiddenAt > CHEAP_GAP_MS) reseedLiveness(st)
    }
    document.addEventListener('visibilitychange', onVisible)
    return () => document.removeEventListener('visibilitychange', onVisible)
  }, [st])
}

/**
 * 221 §9.4: the unlock cards are fed by events only; when the stream (re)starts or lags, the active engine's
 * `list_unlock_requests` is the truth. An engine without the method leaves the store empty (a switch cleared it).
 */
function reseedUnlocks(st: Stores): void {
  if (useEngines.getState().active !== st.id) return
  const { api, discovery } = st.connection.getState()
  if (!api || !ready(discovery) || !supports(discovery, { methods: ['list_unlock_requests'] })) return
  api.list_unlock_requests().then(
    (rows) => {
      if (useEngines.getState().active === st.id) useUnlockRequests.getState().replace(rows)
    },
    (e: unknown) => console.warn('[secrets] list_unlock_requests failed', e),
  )
}

/**
 * 129 D3: `Lagged` is a resync, not a reset. The gap is lost, so every slice is labelled stale and the mounted
 * chats re-settle through their `contextStale → settle()` path; `loaded` stays, so nothing on screen empties.
 * The session list is the one query refetched (`TurnStarted`/`TurnFinished` may have been dropped).
 */
function resync(st: Stores): void {
  const sessions = st.sessions.getState()
  sessions.resetLagged()
  sessions.markStale()
  void st.qc.invalidateQueries({ queryKey: queryKeys.sessions })
  void st.qc.invalidateQueries({ queryKey: ['tasks'] })
  reseedLiveness(st)
  reseedUnlocks(st)
  if (useEngines.getState().active === st.id)
    window.dispatchEvent(new CustomEvent('theuth:reload-session', { detail: { settled: true } }))
}

/**
 * After a reconnect: the gap is lost, so refetch what the screen shows (25 §4.3) — a full page for the mounted
 * chats (the bare event; `running` may be wrong after a long gap and only a full page corrects it), the stale
 * mark for the rest (they settle on mount). Never `unload()` (129 D3). Communication state, peer directories
 * and request lists (50 §10) may have missed their change events too; a foreground return with a live
 * socket needs none of this (events kept flowing; stale queries refetch on focus). `cheap` (a gap under
 * `CHEAP_GAP_MS`, 176 U4) skips `info` and the liveness `list_sessions`: the invalidated queries cover it.
 */
function reload(st: Stores, cheap: boolean): void {
  const sessions = st.sessions.getState()
  sessions.resetLagged()
  sessions.markStale()
  void st.qc.invalidateQueries({ queryKey: queryKeys.sessions })
  void st.qc.invalidateQueries({ queryKey: ['tasks'] })
  void st.qc.invalidateQueries({ queryKey: queryKeys.knowledge })
  void st.qc.invalidateQueries({ queryKey: ['communication'] })
  void st.qc.invalidateQueries({ queryKey: ['peers'] })
  void st.qc.invalidateQueries({ queryKey: ['peer-messages'] })
  void st.qc.invalidateQueries({ queryKey: queryKeys.a2a })
  void st.qc.invalidateQueries({ queryKey: queryKeys.searchAll })
  void st.qc.invalidateQueries({ queryKey: ['session-cost'] })
  void st.qc.invalidateQueries({ queryKey: ['terminals'] })
  const api = st.connection.getState().api
  if (cheap) seedLive(st)
  else {
    if (api) void loadInfo(st, api).catch(() => undefined)
    reseedLiveness(st)
  }
  if (useEngines.getState().active === st.id)
    window.dispatchEvent(new Event('theuth:reload-session'))
}

/** 129 D4: a drain past this names the event types in its batch, so the next heavy event type names itself. */
const SLOW_DRAIN_MS = 50

/** `longtask` is Chromium-only (WKWebView has no such entry type): installed once, when the platform has it. */
let longTasksWatched = false
function watchLongTasks(): void {
  if (longTasksWatched || typeof PerformanceObserver === 'undefined' || !PerformanceObserver.supportedEntryTypes?.includes('longtask')) return
  longTasksWatched = true
  new PerformanceObserver((list) => {
    for (const e of list.getEntries()) console.warn('[events] long task', { ms: Math.round(e.duration) })
  }).observe({ entryTypes: ['longtask'] })
}

/**
 * Subscribe to topics after discovery (legacy events only for an explicit legacy engine).
 * Events retain their topic identity while queued and drained into one `dispatch`
 * per frame; this is the only place they enter the stores.
 */
function attach(st: Stores): void {
  const client = st.connection.getState().client
  if (!client || !ready(client.discovery) || st.attached) return
  const queue: TopicEvent[] = []
  let generation = client.generation
  let frame = 0
  let timer = 0
  const drain = () => {
    cancelAnimationFrame(frame)
    clearTimeout(timer)
    frame = timer = 0
    if (generation !== client.generation) { queue.length = 0; return }
    const batch = queue.splice(0)
    const t0 = performance.now()
    dispatch(batch, st)
    const ms = performance.now() - t0
    if (ms > SLOW_DRAIN_MS) console.warn('[events] slow drain', { ms: Math.round(ms), events: batch.length, topics: batch.reduce<Record<string, number>>((counts, item) => { counts[item.key] = (counts[item.key] ?? 0) + 1; return counts }, {}) })
  }
  watchLongTasks()
  const attached = client.subscribe(null, null, (e) => {
    useEventRate.getState().tick()
    if (generation !== client.generation) { queue.length = 0; generation = client.generation }
    // The stream's first item (also after a reconnect's re-issue): the subscription is up, seed the live sets and
    // the unlock cards.
    if (e.key === 'rpc.stream@1' && e.event.type === 'PendingPrompts') {
      seedLive(st)
      reseedUnlocks(st)
    }
    queue.push(e)
    if (frame) return
    frame = requestAnimationFrame(drain)
    timer = window.setTimeout(drain, HIDDEN_DRAIN_MS)
  })
  st.attached = attached
  void attached.catch(() => { if (st.attached === attached) st.attached = null })
}

function detach(st: Stores): void {
  const attached = st.attached
  st.attached = null
  void attached?.then((off) => off()).catch(() => undefined)
}

/**
 * Connect one engine: mirror transport and discovery into its scoped store,
 * then subscribe and load `info` once per ready generation. `signal` aborts
 * StrictMode remounts, relaunches and removed engines and closes the client.
 */
function boot(st: Stores, make: () => Promise<RpcClient>, signal: AbortSignal): void {
  const conn = st.connection.getState()
  conn.setError(undefined)
  conn.setClient(null, null)
  conn.setInfo(null)
  conn.setDiscovery(disconnected())
  // A relaunch: the client it replaces no longer reports (its listeners check `signal`), so its last state must not
  // stand in for the new one while `make()` launches the daemon.
  st.connection.setState({ state: 'connecting', retryAt: null, attempt: 0 })
  let client: RpcClient | undefined
  const drops = watchDrops()
  signal.addEventListener('abort', () => {
    detach(st)
    client?.close()
  })
  const fail = (e: unknown) => {
    if (signal.aborted) return
    // -32601 on `info` = an older `t --headless` already owns the configured port.
    conn.setError(
      e instanceof RpcError && e.code === -32601
        ? `The daemon already running on this port is older than this app (no "info" method). Quit it and relaunch.`
        : e instanceof Error
          ? e.message
          : String(e),
    )
  }
  void (async () => {
    try {
      client = await make()
      if (signal.aborted) {
        client.close()
        return
      }
      const api = makeApi(queueing(st.connection, client))
      let gap: number | undefined
      let initialized = -1
      mirror(st.connection, client, signal, (s) => {
        const elapsed = drops.next(s)
        if (elapsed !== undefined) gap = elapsed
      })
      conn.setClient(client, api)
      client.onDiscovery((discovery) => {
        if (signal.aborted) return
        conn.setDiscovery(discovery)
        if (discovery.phase === 'failed') { fail(new Error(discovery.error)); return }
        if (!ready(discovery) || initialized === client!.generation) return
        initialized = client!.generation
        conn.setError(undefined)
        if (gap !== undefined) { reload(st, gap < CHEAP_GAP_MS && st.connection.getState().info !== null); gap = undefined }
        else void loadInfo(st, api).catch(fail)
        if (st.id !== LOCAL) void syncEnginePush(st.id, client!, discovery)
        if (useEngines.getState().active === st.id) attach(st)
      })

      await client.connect()
    } catch (e) {
      fail(e)
    }
  })()
}

/** ⌥Esc: `cancel` every session with a turn in flight, one notice for the lot. */
async function cancelAll(): Promise<void> {
  const api = useConnection.getState().api
  if (!api) return
  const running = Object.values(useSessions.getState().sessions).filter((s) => s.running)
  await Promise.all(running.map((s) => api.cancel(s.id, null, 'stop').catch(() => undefined)))
  if (running.length) notify(`cancelled ${running.length} sessions`)
}

const MODELS_PROGRESS_MS = 250

/**
 * Tray / menu navigation, the quit handshake (macOS); notification permission (iOS); mounted once.
 * The island and popout webviews register nothing: a second registration of a global shortcut throws, and the quit
 * handshake is the main window's. A popout only re-applies capture hiding, since it did not exist at the last toggle.
 */
function useTauri(): void {
  useEffect(() => {
    if (POPOUT && isDesktop()) void setHiddenFromCapture(useMeetingSettings.getState().hidden)
    if (AUX) return
    // The shell reports every chunk; the slot needs about four updates a second.
    let progressAt = 0
    const unlistens: Promise<() => void>[] = [
      onNavigate((path) => {
        const parsed = parseDeepLink(path)
        if (parsed?.crossSpace) {
          openAcrossLenses(
            {
              kind: parsed.crossSpace.kind,
              id: parsed.crossSpace.id,
              href: parsed.path,
              open: () => router.history.push(parsed.path),
            },
            { navigate: (href) => router.navigate({ href }) },
          )
          return
        }
        router.history.push(parsed?.path ?? path)
      }),
    ]
    let onQuit: (() => void) | undefined
    let offSlices: (() => void) | undefined
    if (isDesktop()) {
      unlistens.push(
        onQuitRequested((p) => void quit(p.restart)),
        onQuitProgress((p) => useQuit.getState().send({ type: 'progress', ...p })),
        // `crates/desktop/src/models.rs`: one notice, updated in place, for the whole batch.
        onModelsProgress((p) => {
          const id = 'models'
          if (p.state === 'downloading') {
            if (Date.now() - progressAt < MODELS_PROGRESS_MS) return
            progressAt = Date.now()
            notify.loading(`Downloading speech models… ${Math.round((100 * p.done) / p.total)}%`, { id, description: p.file })
          } else if (p.state === 'verifying') notify.loading('Verifying models…', { id, description: p.file })
          else if (p.state === 'ready') {
            notify.success('Speech models ready', { id, description: undefined })
            // The daemon reloads lazily but the UI gates the mic on `model.state`; ask again so the button unlocks without a restart.
            const api = useConnection.getState().api
            if (api) void api.dictation_prewarm().then(setModel).catch(() => undefined)
          } else notify.error(`Speech models: ${p.message}`, { id, description: undefined })
        }),
      )
      onQuit = () => void quit()
      window.addEventListener('theuth:quit', onQuit)
      // 163: the drained turns tick off as the engine finishes or suspends them (`TurnFinished` / `TurnSuspended`).
      offSlices = scope(LOCAL).sessions.subscribe((s) => useQuit.getState().send({ type: 'slices', slices: s.sessions }))
    }
    // The updater handles macOS `.app`, Windows NSIS, and Linux AppImage (and safely reports package-managed Linux installs).
    if (isDesktop()) startUpdateListener()
    // 53 decision 9: the eye applies to both windows from startup, not only on toggle; the command
    // exists on every desktop OS and no-ops where `island_capabilities().hide_from_share` is false.
    if (isDesktop()) void setHiddenFromCapture(useMeetingSettings.getState().hidden)
    return () => {
      for (const u of unlistens) void u.then((f) => f())
      if (onQuit) window.removeEventListener('theuth:quit', onQuit)
      offSlices?.()
    }
  }, [])
  useGlobalShortcuts()
  useVoiceKeyBinding()
  usePointConfigure()
}

/** ⌥Space (show/hide) and ⌥Esc (cancel all) as the user bound them (Settings › Shortcuts); desktop main window only. */
function useGlobalShortcuts(): void {
  const toggle = useShortcuts((s) => s.chords['toggle-window'])
  const cancel = useShortcuts((s) => s.chords['cancel-all'])
  useEffect(() => {
    if (AUX || !isDesktop()) return
    void register(toggle, async (e) => {
      if (e.state !== 'Pressed') return
      const win = getCurrentWindow()
      if (await win.isVisible()) await win.hide()
      else {
        await win.show()
        await win.setFocus()
      }
    }).catch(() => notify.error(`Could not register ${toggle}; another app holds it`))
    void register(cancel, (e) => {
      if (e.state === 'Pressed') void cancelAll()
    }).catch(() => notify.error(`Could not register ${cancel}; another app holds it`))
    return () => void unregister([toggle, cancel]).catch(() => undefined)
  }, [toggle, cancel])
}

/**
 * 96 §4.3: the voice key is a Rust-side global shortcut; the main webview tells the shell the chord at boot and on
 * every rebind (`""` when the key is off). A refused chord says so and the store falls back to the last one that bound.
 */
function useVoiceKeyBinding(): void {
  const chord = useShortcuts((s) => s.chords['voice-key'])
  const enabled = voiceKey.useVoiceKeySettings((s) => s.enabled)
  // 149 D15/D22: the companion owns the chord while it runs — `""` unregisters; its exit re-binds `want`.
  const companion = useCompanionAlive()
  const bound = useRef<string | null>(null)
  useEffect(() => {
    if (AUX || !isDesktop()) return
    const want = enabled && !companion ? chord : ''
    voiceKeyBind(want).then(
      () => (bound.current = want),
      (e: unknown) => {
        notify.error(`Voice key: ${String(e)}`, { description: want ? `${want} stays unbound; the previous key still works` : undefined })
        if (bound.current !== null && enabled && bound.current !== '') useShortcuts.getState().set('voice-key', bound.current)
      },
    )
  }, [chord, enabled, companion])
  useEffect(() => {
    if (AUX || !isDesktop()) return
    const off = onPointRefused((p) => {
      if (p.reason !== 'chord taken') return
      notify.error('Voice key: another app holds this chord', {
        action: { label: 'Change the keys', onClick: () => router.history.push('/settings/shortcuts') },
      })
    })
    return () => void off.then((f) => f())
  }, [])
}

/** 96 (PANEL): the trail mode follows Settings › Voice key; sent after the binding at boot and on every change. */
function usePointConfigure(): void {
  const annotate = voiceKey.useVoiceKeySettings((s) => s.annotate)
  useEffect(() => {
    if (AUX || !isDesktop()) return
    void pointConfigure(annotate).catch((e: unknown) => console.warn('point_configure', e))
  }, [annotate])
}

/** `session` is on screen: the URL's chat, or any pane split beside it (phones never tile). */
function visible(session: string): boolean {
  if (router.state.location.pathname === `/c/${session}`) return true
  if (isMobileLayout()) return false
  return usePanes.getState().leaves.includes(session)
}

/** 129 D3: one resync per 5 s (later `Lagged`s in the window coalesce into one trailing run); the notice once a minute. */
const RESYNC_MS = 5_000
const LAGGED_NOTICE_MS = 60_000

/**
 * 183 §4.4 / §5.3 / §12.1 (R1): the listeners every window needs for another engine's sessions, popouts included.
 * A peer drop or return (`onPeerChange`: cards withdrawn, follow state, parked calls); an owner change (Z live proof: a
 * move suspends the old owner's turn with its approval or ask still parked there, and the new owner asks again on resume
 * — after this event, so the cards asked before it are the suspended turn's); and `FollowState`.
 */
function relayGuards(st: Stores): (() => void)[] {
  return [
    on("mesh.events@1", 'peer', (e) => onPeerChange(st, st.qc.getQueryData<SessionSummary[]>(queryKeys.sessions), e.data)),
    on("agent.events@1", 'SessionOwnerChanged', (e) => onOwnerChanged(st, e)),
    // R2: the reducer already applied it (`following`). Down: the open reply may never see its `TurnFinished`, so settle.
    // Back up after a drop: a slice still stale (the owner's turn was open at the first settle) reads again.
    on("sessionsync.follow-state@1", 'FollowState', (e) => {
      if (!e.live || st.sessions.getState().sessions[e.session]?.contextStale) settleAfterFollowLoss(e.session)
    }),
  ]
}

/** 25 §4.5 notifications, the `Lagged` resync and the tray badge; per active engine. The island only resyncs; a popout also closes with its chat, PTY's session or meeting. */
function useEventSideEffects(st: Stores): void {
  const qc = useQueryClient()
  useEffect(() => {
    const resyncs = new Throttle(() => resync(st), RESYNC_MS, true)
    if (AUX) {
      const offs = [on("rpc.stream@1", 'Lagged', () => resyncs.call()), ...relayGuards(st)]
      const session = popoutSession(POPOUT)
      if (session !== null) offs.push(on("agent.events@1", 'SessionDeleted', (e) => e.session === session && closePopout()))
      const meeting = popoutMeeting(POPOUT)
      if (meeting !== null) offs.push(on("meeting.events@1", 'Deleted', (e) => e.meeting === meeting && closePopout()))
      return () => {
        resyncs.cancel()
        for (const off of offs) off()
      }
    }
    const notices = new Throttle(() => notify.warning('Events dropped, resyncing'), LAGGED_NOTICE_MS, false)
    // 130 D8: while the macOS companion is alive it owns banners and the menu bar count, so the
    // webview posts no notifications and clears its tray `●N` title; both come back when it exits.
    // 132 D7: the count is the attention inbox's length — the sidebar badge's number — read from the
    // `attention_list` cache the sidebar keeps live; approvals are one kind among its items.
    let companion = false
    // 134 W6: Windows shows no tray title, so the count also goes into the tooltip, worded like the companion's.
    // 163 D6: once a quit is under way the shell owns the tray ("theuth — shutting down…"); nothing is written.
    // 210 §7.4 item 2: the live public-share count rides in the same title ("◉ LIVE N"), even while the companion owns the count.
    let attention = 0
    const badge = (n: number) => {
      attention = n
      const { title, tooltip } = trayBadge(n, activeShares(usePublicShares.getState().shares).length)
      void TrayIcon.getById('main').then((t) => {
        if (useQuit.getState().state) return
        void t?.setTitle(title)
        void t?.setTooltip(tooltip)
      })
    }
    const setCompanion = (alive: boolean) => {
      if (alive === companion) return
      companion = alive
      if (isDesktop()) badge(alive ? 0 : (qc.getQueryData<AttentionItem[]>(ATTENTION_KEY)?.length ?? 0))
    }
    void companionAlive().then(setCompanion)
    // 155 §7.6: the engine decides whether (`item.alert`); this window posts one notification per `alert.id`.
    const alerts = new AlertNotifier((title, body) => void notifyIfHidden(title, body), visible)
    const offs = [
      onCompanionAlive(setCompanion),
      usePublicShares.subscribe((next, prev) => {
        if (isDesktop() && next.shares !== prev.shares && activeShares(next.shares).length !== activeShares(prev.shares).length) badge(attention)
      }),
      on("rpc.stream@1", 'Lagged', () => {
        resyncs.call()
        notices.call()
      }),
      ...relayGuards(st),
      // The reducer sets `browserLive`; where the chat tiles its header turns that into the live browser tile.
      // 233 m12a: a background agent's browser event never switches Space or opens a peek; post a status-bar notice only.
      on("browser.events@1", 'BrowserShowLive', (e) => {
        if (!visible(e.session)) {
          notifyBackgroundLiveBrowser(e.session)
        }
      }),
      // 205 §4.4, 209 §7: the frame is recorded for its card, then tiled beside its chat, opened full screen on a phone
      // or put in the pill there (`webViewOpened`); popouts never get here (`AUX`). OAuth tile flows arrive through
      // `artifact.oauth-tile@1` so they get the `"Sign in to <host>"` label, Cancel button, and lifecycle hooks.
      on("artifact.web-view-opened@1", 'WebViewOpened', (e) => {
        if (!isOauthWebView(e)) webViewOpened(e, visible(e.session))
      }),
      on("artifact.oauth-tile@1", 'OauthTile', (e) => handleOauthTileEvent(e)),
      // 211 §3: a `show_pty` terminal or a `show_note` document opens as a tile beside its chat when that chat is on
      // screen and the layout tiles; elsewhere (a phone, a hidden chat) its transcript card is the way in.
      on("artifact.pty-view-opened@1", 'PtyViewOpened', (e) => ptyViewOpened(e, visible(e.session))),
      on("artifact.note-view-opened@1", 'NoteViewOpened', (e) => noteViewOpened(e, visible(e.session))),
      // 240 §4.1: `show_window` live native window pane opens beside its chat when visible and tileable.
      on("computer.window-view-opened@1", 'WindowViewOpened', (e) => windowViewOpened(e, visible(e.session))),
      on(WHITEBOARD_VIEW_OPENED, 'WhiteboardViewOpened', (e) => whiteboardViewOpened(e, visible(e.session), (to) => router.history.push(to))),
      // 212 §4: a `show_file` file or `show_diff` diff likewise; shown again, an open tile or card re-reads it.
      on("artifact.file-view-opened@1", 'FileViewOpened', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.fileView(e.session, e.path) })
        fileViewOpened(e, visible(e.session))
      }),
      on("artifact.diff-view-opened@1", 'DiffViewOpened', (e) => {
        void qc.invalidateQueries({ queryKey: queryKeys.diffView(e.session, e.spec) })
        diffViewOpened(e, visible(e.session))
      }),
      // The session's frames and tiles go with it: tiles, store entries, native views; a pop-out window holding one
      // closes on `web-view://closed` (`WebFrame`).
      on("agent.events@1", 'SessionDeleted', (e) => {
        for (const v of Object.values(useWebViews.getState().views)) if (v.session === e.session) closeWeb(v.id)
        closeSessionTiles(e.session)
        forgetArtifact(e.session)
        pruneSessionFromAllWorkspaces(e.session)
        const to = usePanes.getState().close(e.session)
        if (to) router.history.push(`/c/${to}`)
      }),
      installWebViewEvents(),
      // "Open links in theuth's browser" + in-app `theuth://` / `/...` deep links (`lib/open-link.ts`, `lib/open-deep-link.ts`).
      registerDeepLinkNavigator((href) => router.navigate({ href })),
      installLinks(openTile, openDeepLink),
      // `enabled: false`: observe the cached list, never fetch it here (the sidebar's `useAttention` owns the fetch).
      new QueryObserver<AttentionItem[]>(qc, { queryKey: ATTENTION_KEY, enabled: false }).subscribe((r) => {
        if (companion || !r.data) return
        alerts.list(r.data)
        if (isDesktop()) badge(r.data.length)
      }),
    ]
    return () => {
      resyncs.cancel()
      for (const off of offs) off()
    }
  }, [st, qc])
}

/** 129 §3.4: the focus call waits this long after a route, pane, popout or desk change. */
const FOCUS_DEBOUNCE_MS = 100

/**
 * 129 §3.4: tell the engine which sessions this window renders live text for (`deriveFocus`); deltas for the
 * rest stay on the server. Sent on every `open` (server state is per connection) and when the set changes;
 * a session leaving the set is marked stale (its deltas are skipped from here), one entering re-settles through
 * the chat route's `contextStale → settle()`. An engine from before 129 answers -32601: ignored.
 */
function useEventFocus(st: Stores): void {
  useEffect(() => {
    const tracker = new FocusTracker()
    let timer = 0
    const send = () => {
      timer = 0
      const { api, state, discovery } = st.connection.getState()
      if (!api || state !== 'open' || !ready(discovery) || (discovery.phase !== 'legacy' && !supports(discovery, { methods: ['set_event_focus'] }))) return
      const { leaves } = usePanes.getState()
      const next = deriveFocus({
        pathname: router.state.location.pathname,
        leaves: isMobileLayout() ? [] : chatLeaves(leaves),
        popout: popoutSession(POPOUT),
        desk: voiceKey.useVoiceKey.getState().desk,
      })
      const { send: changed, left } = tracker.update(next)
      if (!changed) return
      for (const s of left) st.sessions.getState().markStale(s)
      // 183 R1: unfollowing a remote session drops its relayed cards on the engine without a `*Resolved`; refocus re-sends them.
      withdrawRelayed(st, remoteAmong(st.qc.getQueryData<SessionSummary[]>(queryKeys.sessions), left))
      api.set_event_focus(next).catch(() => undefined)
    }
    const schedule = () => {
      if (!timer) timer = window.setTimeout(send, FOCUS_DEBOUNCE_MS)
    }
    const offs = [
      router.subscribe('onResolved', schedule),
      usePanes.subscribe((s, prev) => s.leaves !== prev.leaves && schedule()),
      voiceKey.useVoiceKey.subscribe((s, prev) => s.desk !== prev.desk && schedule()),
      st.connection.subscribe((s, prev) => {
        if (!ready(s.discovery) || (ready(prev.discovery) && s.client?.generation === prev.client?.generation && s.discovery.phase === prev.discovery.phase)) return
        tracker.reset()
        send()
      }),
      // 183 §5.1: the engine follows a focused session's owner; when the owner changes, say the set again so it
      // re-follows the new one (the set itself did not change, so the tracker alone would not send).
      on("agent.events@1", 'SessionOwnerChanged', () => {
        tracker.reset()
        schedule()
      }),
    ]
    send()
    return () => {
      clearTimeout(timer)
      for (const off of offs) off()
    }
  }, [st])
}

/**
 * Everything under the active engine's provider: the router once connected, the startup screen before.
 * Every engine stays on the router through a reconnect, however long it takes: iOS kills the socket on every
 * background and a desktop's on every sleep, and a resume must show the last state at once, the status line and the
 * in-UI indicators saying the rest (217; 31 §7.3). `refused` needs the user (re-pair or forget) and a failed
 * discovery has nothing to show, so those still get the screen, as does a start with no state yet.
 */
function Shell({ engine, onRelaunch, onRetry }: { engine: string; onRelaunch(how?: RelaunchHow): void; onRetry(): void }) {
  const refused = useEngines((s) => s.presence[engine] === 'refused')
  // 254 P3: the desktop's own engine mounts before `info` too when the shell kept a snapshot of the last session.
  const snapshot = !AUX && isDesktop() && engine === LOCAL && bootSnapshot() !== null
  const paired = useEngines((s) => canMountBeforeInfo(engine, s.engines, hasLastRoute(engine), isIos(), snapshot))
  const ready = useConnection((s) =>
    routerMounted(s, refused, POPOUT !== null, paired && (engine !== LOCAL || s.client !== null || !s.error)),
  )
  useInvalidateOn()
  useEffect(() => followConnection(scope(engine).connection), [engine])
  useEffect(() => {
    if (AUX || !ready) return
    const record = () => {
      const { pathname, href } = router.state.location
      saveLastRoute(engine, pathname, href)
    }
    record()
    return router.subscribe('onResolved', record)
  }, [engine, ready])
  // "Open links in theuth's browser" is the engine's value (`lib/link-settings.ts`); this window reads it when the engine is usable.
  useEffect(() => (ISLAND || OVERLAY ? undefined : bindLinkSettings(scope(engine).connection)), [engine])
  // "Sign-ins open in theuth's browser" (`lib/oauth-tile-settings.ts`) and OAuth tile RPC bindings (`lib/oauth-tile.ts`).
  useEffect(() => (ISLAND || OVERLAY ? undefined : bindOauthTileSettings(scope(engine).connection)), [engine])
  useEffect(() => (AUX ? undefined : bindOauthTileConnection(scope(engine).connection)), [engine])
  usePowerLock()
  useSuffixSync()
  useEventSideEffects(scope(engine))
  useEventFocus(scope(engine))
  useForegroundReseed(scope(engine))
  useNodeTerminalPopoutCleanup(!AUX && isDesktop(), scope(engine).connection)
  useBootSnapshotWriter(engine, ready)
  return ready ? (
    <>
      <RouterProvider router={router} />
      <UnlockHost />
      {engine === LOCAL && !AUX ? <StaleBadge /> : null}
    </>
  ) : POPOUT ? (
    <PopoutConnectScreen engine={engine} target={POPOUT} onRetry={onRetry} />
  ) : (
    <StartupScreen onRelaunch={onRelaunch} onQuit={() => void quit()} />
  )
}

/** 254 P3: while the view is the boot snapshot, say so; gone at the engine's first live answer. */
function StaleBadge() {
  const stale = useSnapshotStale()
  if (!stale) return null
  return (
    <div
      role="status"
      aria-live="polite"
      data-testid="boot-snapshot-stale"
      className="pointer-events-none fixed top-2 left-1/2 z-50 -translate-x-1/2 rounded-full border border-border bg-bg-secondary/90 px-3 py-1 text-xs text-fg-secondary shadow-sm"
    >
      Last session · connecting…
    </div>
  )
}

/** 254 P3: the desktop's engine, live: keep the shell's boot snapshot (route, sidebar, the open session's last page)
 * current, a moment after the route or the session list changes. */
function useBootSnapshotWriter(engine: string, ready: boolean): void {
  useEffect(() => {
    if (AUX || !ready || engine !== LOCAL || !isDesktop()) return
    const st = scope(engine)
    let timer: ReturnType<typeof setTimeout> | undefined
    const save = () => {
      clearTimeout(timer)
      timer = setTimeout(() => {
        const s = st.connection.getState()
        if (!s.info) return
        const snap = buildSnapshot({
          engine,
          engineId: s.info.data_dir,
          href: router.state.location.href,
          sessions: st.qc.getQueryData<unknown[]>(queryKeys.sessions),
        })
        if (snap) void writeBootSnapshot(snap)
      }, 1500)
    }
    const offRoute = router.subscribe('onResolved', save)
    const offQueries = st.qc.getQueryCache().subscribe((e) => {
      if (e.query.queryKey[0] === queryKeys.sessions[0] || e.query.queryKey[0] === 'session') save()
    })
    const offConn = st.connection.subscribe((s, prev) => {
      if (s.info && !prev.info) save()
    })
    save()
    return () => {
      clearTimeout(timer)
      offRoute()
      offQueries()
      offConn()
    }
  }, [engine, ready])
}

/** 254 P3: seed the local engine's stores from the boot snapshot before the first render (sidebar and transcript). */
function seedFromSnapshot(snap: BootSnapshot): void {
  const st = scope(LOCAL)
  if (snap.sessions.length > 0 && st.qc.getQueryData(queryKeys.sessions) === undefined) {
    // `updatedAt: 1`: older than anything, so the first live read replaces it.
    st.qc.setQueryData(queryKeys.sessions, snap.sessions as SessionSummary[], { updatedAt: 1 })
  }
  if (snap.session && snap.page) {
    try {
      st.sessions.getState().loadHistory(snap.session, snap.page as Parameters<ReturnType<typeof st.sessions.getState>['loadHistory']>[1], 'replace')
      // Shown, never trusted: the live view re-settles the moment the engine answers.
      st.sessions.getState().markStale(snap.session)
    } catch (e) {
      console.warn('[boot-snapshot] transcript not seeded', e)
    }
  }
}

/** Link clients by engine id; `AbortController` closes one when the engine is removed. */
const links = new Map<string, AbortController>()

/**
 * The switch gate (`lib/engine-switch`): resolves once the router holds the destination (`onLoad` fires after the
 * matches commit), not on `navigate()`'s own promise, which waits for a render that the gate itself is holding back.
 */
const switcher = new EngineSwitch((href, opts) => {
  const { promise, resolve } = Promise.withResolvers<void>()
  const off = router.subscribe('onLoad', () => {
    off()
    resolve()
  })
  void router.navigate({ href, replace: opts?.replace }).catch(resolve)
  return promise
})

/** 96 §5.3: an overlay webview is a canvas and three listeners — no engines, no stores, no status bar. */
export function App({ initialConnection, snapshot = null }: { initialConnection?: Promise<Connection>; snapshot?: BootSnapshot | null } = {}) {
  // 254 P3: once, before the first render: the stores show the last session while the engine starts.
  const seeded = useRef(false)
  if (!seeded.current) {
    seeded.current = true
    if (snapshot && !AUX) {
      setBootSnapshot(snapshot)
      seedFromSnapshot(snapshot)
    }
  }
  return OVERLAY ? <RouterProvider router={router} /> : <Main initialConnection={initialConnection} />
}

function Main({ initialConnection }: { initialConnection?: Promise<Connection> }) {
  // 222: the first boot and a `join` connect (joining a start in flight); `relaunch` asks the shell, `force` insists.
  const [attempt, setAttempt] = useState<{ how: 'connect' | RelaunchHow }>({ how: 'connect' })
  const prefetchedConn = useRef(initialConnection)
  const [remoteRetry, setRemoteRetry] = useState(0)
  const hydrated = useEngines((s) => s.hydrated)
  const engines = useEngines((s) => s.engines)
  const hasPaired = engines.some((h) => h.pairedAt > 0)
  const active = useEngines((s) => s.active)
  const needsPairing = useNeedsPairing()
  const pushOff = usePush((s) => s.off)

  useEffect(() => {
    installStageReader()
    void hydrateEngines()
  }, [])
  useEffect(() => void hydratePushPrefs(), [])
  useEffect(() => (AUX || !isMobile() ? undefined : installPushForegroundWatcher()), [])
  useEffect(() => {
    if (AUX || !isMobile()) return
    const off = registerPushActionHandler(async (payload) => {
      const [{ handlePushTapAction }, speechMod] = await Promise.all([
        import('@/lib/push-actions'),
        import('@/lib/speech'),
      ])
      const nav = (href: string) => router.navigate({ href })
      await handlePushTapAction(payload, {
        switchEngine: async (engineId, targetHref) => {
          if (switcher.shown === engineId && useEngines.getState().active === engineId) {
            return false
          }
          switcher.setNextTarget(engineId, targetHref)
          if (useEngines.getState().active !== engineId) {
            useEngines.getState().setActive(engineId)
            await switcher.waitForShown(engineId)
            return true
          }
          if (switcher.started) {
            await switcher.navigateTarget(engineId, targetHref)
            return true
          }
          await switcher.waitForShown(engineId)
          return true
        },
        navigateChat: (sessionId) => {
          void router.navigate({ to: '/c/$session', params: { session: sessionId } })
        },
        navigateTalk: (sessionId) => {
          void router.navigate({ to: '/talk/$session', params: { session: sessionId } })
        },
        // Pass `navigate` explicitly so cold-launch / mid-switch taps never drop when Shell hasn't registered it yet.
        navigateAttention: (attentionId) => {
          openDeepLink(attentionDeepLink(attentionId), { navigate: nav })
        },
        navigateRoute: (href) => {
          openDeepLink(href, { navigate: nav })
        },
        startCall: async (engineId, sessionId, openWith) => {
          if (useEngines.getState().active !== engineId) useEngines.getState().setActive(engineId)
          const cur = talk.currentTalk()
          if (cur.phase !== 'off' && cur.session === sessionId) return
          const api = scope(engineId).connection.getState().api
          await talk.start(api as Parameters<typeof talk.start>[0], sessionId, openWith ? { openWith } : undefined)
        },
        speakFallbackText: async (engineId, sessionId, text) => {
          const api = scope(engineId).connection.getState().api
          if (!api) return
          await speechMod.speak(api, sessionId, 'push-read-aloud', text)
        },
      })
    })
    // Always attach native push-tapped listeners and flush cold-launch taps even if push registration is off or unpaired.
    void ensurePushListeners()
    return off
  }, [])
  // 42 §8.1: defer mobile push token registration until at least one remote/cloud engine is paired.
  useEffect(() => {
    if (AUX || !isMobile() || !hydrated || pushOff || !hasPaired) return
    void hydratePushPrefs().then(() => {
      if (usePush.getState().off) return
      return primePush()
    })
  }, [hydrated, hasPaired, pushOff])
  // The status line's Relaunch (a dead local daemon; `components/status/parts`) goes the way the startup screen's did.
  useEffect(() => {
    if (!hasLocal()) return
    useRelaunch.setState({ run: (how) => setAttempt({ how }) })
    return () => useRelaunch.setState({ run: null })
  }, [])
  useEffect(watchNodes, [])
  useEffect(installSpeechListeners, [])
  // 96 §5: the island webview drives dictation for the voice panel; the overlays install nothing but their route's `point:*`.
  useEffect(() => (OVERLAY ? undefined : installDictationListeners()), [])
  useEffect(() => (ISLAND ? voiceKey.install() : undefined), [])
  useEffect(() => (ISLAND ? undefined : talk.installTalkListeners()), [])
  // 248 §5: the briefing store follows `briefing` events in the windows that show it; the island keeps the voice
  // key's push-to-talk target instead.
  useEffect(() => (ISLAND ? installBriefingPtt() : installBriefingListeners()), [])
  useEffect(installMeetingListeners, [])
  // 120 §11.3, 164, 229, 209 §4.5: main-window-only background agents; dynamically imported so pop-outs,
  // island and overlay never pull their module graphs (OpenUI, Streamdown, Deck renderers, etc.) at boot.
  useEffect(() => {
    if (AUX) return
    let disposed = false
    const cleanups: (() => void)[] = []
    const mount = (load: Promise<() => void>) => {
      void load.then((stop) => {
        if (disposed) stop()
        else cleanups.push(stop)
      })
    }
    mount(import('@/lib/page-preview').then((m) => m.installPagePreview()))
    mount(import('@/lib/fence-snapshot').then((m) => m.installFenceSnapshot()))
    mount(import('@/components/decks/deck-render-client').then((m) => m.installDeckRender()))
    mount(import('@/components/widgets/widget-render-client').then((m) => m.installWidgetRender()))
    mount(
      import('@/lib/layout-agent').then((m) =>
        m.installLayoutAgent((href) => router.navigate({ href }), () => router.state.location.href),
      ),
    )
    mount(import('@/lib/web-profile').then((m) => m.startWebProfileSync()))
    if (isIos()) {
      mount(
        import('@/lib/ios-share-queue').then((m) =>
          m.installIosShareQueue((engineId, sessionId) => {
            if (useEngines.getState().active !== engineId) useEngines.getState().setActive(engineId)
            void router.navigate({ to: '/c/$session', params: { session: sessionId } })
          }),
        ),
      )
      mount(import('@/lib/ios-widgets').then((m) => m.installIosWidgets()))
    }
    return () => {
      disposed = true
      for (const stop of cleanups) stop()
    }
  }, [])
  // 209 §4.7: a pop-out window may hold a tile too; each window claims only the tiles it holds.
  useEffect(() => (ISLAND || OVERLAY ? undefined : startWebViewAgent()), [])
  // 209 §4.10: every window that shows a transcript shows the form cards; skip for solo non-chat pop-outs.
  useEffect(
    () => (ISLAND || OVERLAY || (POPOUT !== null && POPOUT.kind !== 'chat' && POPOUT.kind !== 'page') ? undefined : startElementForms()),
    [],
  )
  // The shell flips both windows; each webview mirrors the value into its own settings copy.
  useEffect(() => {
    if (!isDesktop()) return
    const off = onCaptureHidden((h) => useMeetingSettings.getState().setHidden(h))
    return () => void off.then((f) => f())
  }, [])
  // macOS Edit menu (`crates/desktop/src/menu_edit.rs`): active on main, popout-* and island (never overlays).
  // Lazily loaded so `menuEditRouter` (and CodeMirror edit/search commands) stay off the boot path.
  useEffect(() => {
    if (!isDesktop() || OVERLAY) return
    const off = onMenuEdit((action) => {
      void import('@/lib/menuEditRouter').then((m) => m.routeMenuEdit(action))
    })
    return () => {
      void off.then((fn) => fn())
    }
  }, [])

  // The desktop's own daemon (25's launch path) or iOS's embedded engine, relaunched on demand from the startup screen.
  useEffect(() => {
    if (!hasLocal()) return
    const ctl = new AbortController()
    const { how } = attempt
    const get =
      how === 'connect' && prefetchedConn.current
        ? () => prefetchedConn.current!
        : how === 'connect' || how === 'join' || !isDesktop()
          ? connection
          : () => relaunch(how === 'force')
    if (how !== 'connect') prefetchedConn.current = undefined
    boot(
      scope(LOCAL),
      async () => {
        const c = await get()
        owned = c.owned
        const client = RpcClient.local(c.url, c.token, CLIENT_TAG, isIos() ? connection : undefined)
        if (isIos()) {
          const off = onIosEngineReady((next) => client.updateLocalEndpoint(next.url, next.token))
          ctl.signal.addEventListener('abort', () => void off.then((f) => f()), { once: true })
        }
        return client
      },
      ctl.signal,
    )
    return () => ctl.abort()
  }, [attempt])

  // One LinkTransport client per paired engine; all connect (presence), only the active one subscribes.
  // A pop-out window connects only its active engine instead of opening sockets to every paired remote engine.
  // A node its parent introduced while offline (`pairedAt: 0`, 32 §8.2) has no client until it pairs.
  useEffect(() => {
    if (!hydrated) return
    const want = POPOUT ? engines.filter((h) => h.id === active) : engines
    for (const h of want) {
      if (links.has(h.id) || h.pairedAt === 0) continue
      const ctl = new AbortController()
      links.set(h.id, ctl)
      boot(scope(h.id), async () => new RpcClient(new LinkTransport(h)), ctl.signal)
    }
    for (const [id, ctl] of links) {
      if (want.some((h) => h.id === id)) continue
      ctl.abort()
      links.delete(id)
      dropScope(id)
      forgetLastRoute(id)
      void clearBootSnapshot(id)
    }
  }, [hydrated, engines, active, remoteRetry])

  // Switching moves the subscription; the tree below remounts under the new provider. The engine left
  // behind misses every event from here, so its transcripts go stale until it is shown again (48 §5)
  // — on a real switch only, not a StrictMode re-run of this effect.
  useEffect(() => {
    const st = scope(active)
    useEventRate.getState().reset()
    // 221 §9.4: the cards belong to the engine left; the destination's arrive with its stream's first item.
    useUnlockRequests.getState().clear()
    attach(st)
    return () => {
      detach(st)
      if (useEngines.getState().active !== st.id) st.sessions.getState().unload()
    }
  }, [active])

  // A switch (48 §5): the engine left unmounts at once, its chat is remembered, the destination's last chat (else `/`)
  // is loaded, and only then does its Shell mount — the hydration read shows at once and keeps deep links like `/link#…`.
  useSyncExternalStore(switcher.subscribe, () => switcher.shown)
  useEffect(() => {
    if (!hydrated) return
    // Panes name sessions of the engine being left; its web frames and tiles go too (native views included).
    if (switcher.shown !== null && switcher.shown !== active) {
      resetPanes()
      resetOauthTiles()
      closeAllWebViews()
      closeAllTiles()
    }
    const { pathname, href } = router.state.location
    const initialHref =
      !AUX && switcher.shown === null && (pathname === '/' || pathname === '/new')
        ? (loadLastRoute(active) ?? (active === LOCAL ? bootSnapshot()?.href : null) ?? undefined)
        : undefined
    void switcher.activate(active, { pathname, href }, initialHref)
  }, [hydrated, active])
  const engine = hydrated && switcher.shown === active ? active : null

  useTauri()
  useMeetingHotkeys()
  // 51 §8.3: one router-level owner; `reload()` marks slices stale only, the private record (memory-only) survives a reconnect.
  usePrivateOwner(router)

  const retryEngine = (id: string) => {
    if (id === LOCAL) {
      setAttempt({ how: 'join' })
      return
    }
    const ctl = links.get(id)
    if (ctl) {
      ctl.abort()
      links.delete(id)
    }
    setRemoteRetry((n) => n + 1)
  }

  return (
    <>
      {needsPairing ? (
        <PairScreen />
      ) : engine === null ? (
        POPOUT ? <PopoutBootPlaceholder target={POPOUT} /> : null
      ) : (
        <EngineProvider key={engine} engine={engine}>
          <Shell engine={engine} onRelaunch={(how = 'relaunch') => setAttempt({ how })} onRetry={() => retryEngine(engine)} />
        </EngineProvider>
      )}
      {/* 209 §9: an agent acting on a tile no frame of this window shows, in the windows `startWebViewAgent` runs in. */}
      {!ISLAND && !OVERLAY && <AgentTileBanner />}
      {/* The touch long-press menu of any routed link (`lib/link-longpress.ts`). */}
      {!ISLAND && !OVERLAY && <LinkMenuHost />}
      {/* 163 D5: portalled to <body>; it makes everything else there inert while it is up. */}
      {!AUX && isDesktop() && <QuitOverlay />}
      {!AUX && isDesktop() && <PreQuit />}
    </>
  )
}
