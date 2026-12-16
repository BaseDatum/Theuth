// iOS/iPadOS Share Extension queue drain & target-picker sync.
//
// The Share Extension (`io.theuth.ios.ShareExtension`) writes durable JSON records plus copied
// files into the shared App Group container (`group.io.theuth.ios/share-queue/`). This module:
//   1. Syncs the active engine's available chat targets (`targets.json`, defaulting to the owner's
//      main chat: `theuth`'s desk when the engine has a roster, else the most recent chat / New chat).
//   2. Drains queued items in FIFO order on launch, on foreground resume, on Darwin notification,
//      and whenever a target engine's connection transitions to `open` (offline → reachable).
//   3. Uploads any shared images/PDFs/files through `put_attachment` and sends the message via
//      `send_input` with `item.client_input_id` for idempotent at-most-once delivery.

import { QueryObserver } from '@tanstack/react-query'
import { keys as taskKeys } from '@/components/tasks/queries'
import { chatName, date } from '@/lib/attach'
import { type Desk, deskList } from '@/lib/desks'
import { notify } from '@/lib/notify'
import { isIos } from '@/lib/platform'
import { queryKeys } from '@/lib/rpc'
import {
  type QueuedShareItem,
  type ShareTarget,
  type ShareTargetsSnapshot,
  onIosShareQueueUpdated,
  shareQueueAck,
  shareQueueList,
  shareQueueReadFile,
  shareTargetsSync,
} from '@/lib/tauri'
import { LOCAL, useEngines } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { AgentSummary } from '@/rpc/bindings/method.roster.output'
import { RpcError, isTransportError } from '@/rpc/client'
import { type Discovery, ready, supports } from '@/rpc/discovery'
import { type Stores, scope } from '@/store/engine-scope'

const SCHEMA_VERSION = 1
const MAX_RECENT_SESSIONS = 12

/** Escape `[` and `]` inside a Markdown link label so titles never break link syntax. */
function escapeLinkLabel(label: string): string {
  return label.replace(/([[\]\\])/g, '\\$1')
}

/**
 * Format a queued share item's note, URLs (as Markdown links when titled, else bare URLs),
 * and inline text into the message body sent to theuth.
 */
export function composeSharedMessage(item: Pick<QueuedShareItem, 'note' | 'payload'>): string {
  const sections: string[] = []
  const note = item.note.trim()
  if (note) sections.push(note)

  const urls = item.payload.urls
    .map((u) => {
      const href = u.url.trim()
      if (!href) return ''
      const title = u.title?.trim()
      return title && title !== href ? `[${escapeLinkLabel(title)}](${href})` : href
    })
    .filter(Boolean)
  if (urls.length > 0) sections.push(urls.join('\n'))

  const texts = item.payload.texts.map((t) => t.trim()).filter(Boolean)
  if (texts.length > 0) sections.push(texts.join('\n\n'))

  if (sections.length === 0 && item.payload.files.length === 0) {
    return 'Save this for later'
  }
  return sections.join('\n\n')
}

export type BuildTargetsInput = {
  activeEngineId: string
  activeEngineName?: string
  desks: readonly Desk[]
  sessions: readonly SessionSummary[]
  now?: Date
}

/**
 * Build the `targets.json` snapshot for the Share Extension target picker.
 * Defaults to the owner's main chat (`theuth`'s desk when present, else the most recent top-level
 * chat, else `New chat`).
 */
export function buildTargetsSnapshot({
  activeEngineId,
  activeEngineName,
  desks,
  sessions,
  now = new Date(),
}: BuildTargetsInput): ShareTargetsSnapshot {
  const targets: ShareTarget[] = []
  const deskSessionIds = new Set<string>()

  for (const d of desks) {
    if (d.id) deskSessionIds.add(d.id)
    targets.push({
      id: `desk:${d.name}`,
      kind: 'desk',
      engine_id: activeEngineId,
      ...(d.id ? { session_id: d.id } : {}),
      desk_name: d.name,
      title: d.name,
      subtitle: d.name === 'theuth' ? 'Main chat' : 'Desk',
    })
  }

  const recent = sessions
    .filter((s) => !s.archived && !s.parent && !deskSessionIds.has(s.id))
    .slice()
    .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at))
    .slice(0, MAX_RECENT_SESSIONS)

  for (const s of recent) {
    const updated = date(s.updated_at, now)
    targets.push({
      id: `session:${s.id}`,
      kind: 'session',
      engine_id: activeEngineId,
      session_id: s.id,
      title: chatName(s, now),
      ...(updated ? { subtitle: updated } : {}),
    })
  }

  targets.push({
    id: 'new',
    kind: 'new',
    engine_id: activeEngineId,
    title: 'New chat',
    subtitle: 'Start a fresh conversation',
  })

  const defaultTargetId =
    targets.find((t) => t.id === 'desk:theuth')?.id ??
    targets.find((t) => t.kind === 'session')?.id ??
    'new'

  return {
    version: SCHEMA_VERSION,
    updated_at_ms: now.getTime(),
    default_target_id: defaultTargetId,
    ...(activeEngineName ? { engine_name: activeEngineName } : {}),
    targets,
  }
}

export type EngineHandle = {
  id: string
  open: boolean
  api: Pick<Api, 'put_attachment' | 'send_input' | 'desk_open' | 'list_sessions'> | null
  discovery: Discovery
}

export type DeliverOutcome =
  | { status: 'delivered'; engineId: string; sessionId: string; targetTitle: string }
  | { status: 'deferred'; reason: 'offline' | 'transport' }
  | { status: 'failed'; error: string }

export type DeliverDeps = {
  activeEngineId: string
  knownEngineIds: ReadonlySet<string>
  getEngine: (id: string) => EngineHandle | null
  readFileBase64: (itemId: string, storedName: string) => Promise<string>
}

function isNotFoundRpc(err: unknown): boolean {
  if (err instanceof RpcError && (err.code === -32004 || /not found|no such session|unknown session/i.test(err.message))) {
    return true
  }
  return err instanceof Error && /not found|no such session|unknown session/i.test(err.message)
}

async function resolveFallbackMainSession(
  api: Pick<Api, 'list_sessions'>,
  discovery: Discovery,
): Promise<string | null> {
  if (!supports(discovery, { methods: ['list_sessions'] })) return null
  try {
    const sessions = await api.list_sessions()
    const recent = sessions
      .filter((s) => !s.archived && !s.parent)
      .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at))[0]
    return recent?.id ?? null
  } catch {
    return null
  }
}

async function resolveTargetSession(
  item: QueuedShareItem,
  api: Pick<Api, 'desk_open' | 'list_sessions'>,
  discovery: Discovery,
): Promise<string | null> {
  const { target } = item
  if (target.kind === 'new') return null
  if (target.kind === 'session') return target.session_id ?? null

  if (target.kind === 'desk') {
    const deskName = target.desk_name || 'theuth'
    if (supports(discovery, { methods: ['desk_open'] })) {
      try {
        const opened = await api.desk_open(deskName)
        if (opened) return opened
      } catch (err) {
        if (isTransportError(err)) throw err
        if (target.session_id) return target.session_id
        return resolveFallbackMainSession(api, discovery)
      }
    }
    return target.session_id ?? resolveFallbackMainSession(api, discovery)
  }

  // `default`: owner's main chat — `theuth`'s desk when supported, else most recent top-level session, else new chat.
  if (supports(discovery, { methods: ['desk_open'] })) {
    try {
      const opened = await api.desk_open('theuth')
      if (opened) return opened
    } catch (err) {
      if (isTransportError(err)) throw err
      return resolveFallbackMainSession(api, discovery)
    }
  }
  return resolveFallbackMainSession(api, discovery)
}

/**
 * Deliver one queued share item to its target engine/chat.
 * Returns `deferred` (never throws) when the target engine is offline or drops mid-call so the
 * caller leaves the item intact in the App Group queue for retry on reachability.
 */
export async function deliverQueuedShareItem(
  item: QueuedShareItem,
  deps: DeliverDeps,
): Promise<DeliverOutcome> {
  const wantedId = item.target.engine_id
  const engineId =
    wantedId && (wantedId === LOCAL || deps.knownEngineIds.has(wantedId))
      ? wantedId
      : deps.activeEngineId

  const engine = deps.getEngine(engineId)
  if (!engine || !engine.open || !engine.api || !ready(engine.discovery)) {
    return { status: 'deferred', reason: 'offline' }
  }

  const { api, discovery } = engine
  try {
    const uploadedPaths: string[] = []
    for (const file of item.payload.files) {
      const b64 = await deps.readFileBase64(item.id, file.stored_name)
      const path = await api.put_attachment(b64, file.ext)
      uploadedPaths.push(path)
    }

    const body = composeSharedMessage(item)
    const sessionId = await resolveTargetSession(item, api, discovery)

    let deliveredSession: string
    try {
      deliveredSession = await api.send_input(
        sessionId,
        body,
        uploadedPaths,
        null,
        item.client_input_id,
      )
    } catch (err) {
      // If a specifically chosen chat was deleted while the item was queued offline,
      // fall back to creating a new chat so the user's shared content is never lost.
      if (item.target.kind === 'session' && sessionId !== null && isNotFoundRpc(err)) {
        deliveredSession = await api.send_input(
          null,
          body,
          uploadedPaths,
          null,
          item.client_input_id,
        )
      } else {
        throw err
      }
    }

    return {
      status: 'delivered',
      engineId,
      sessionId: deliveredSession,
      targetTitle: item.target.title || 'theuth',
    }
  } catch (err) {
    const live = deps.getEngine(engineId)
    if (isTransportError(err) || !live?.open) {
      return { status: 'deferred', reason: 'transport' }
    }
    const message = err instanceof Error ? err.message : String(err)
    return { status: 'failed', error: message }
  }
}

export type DrainControllerDeps = {
  list: () => Promise<QueuedShareItem[]>
  ack: (itemId: string) => Promise<boolean>
  readFileBase64: (itemId: string, storedName: string) => Promise<string>
  getActiveEngineId: () => string
  getKnownEngineIds: () => ReadonlySet<string>
  getEngine: (id: string) => EngineHandle | null
  onDelivered?: (info: { item: QueuedShareItem; engineId: string; sessionId: string; targetTitle: string }) => void
  onFailed?: (info: { item: QueuedShareItem; error: string }) => void
}

/**
 * Serialized queue drainer: prevents concurrent double-drains, coalesces triggers fired during an
 * active pass into one follow-up pass, and acks an item ONLY after delivery succeeds.
 */
export function createShareQueueDrainer(deps: DrainControllerDeps) {
  let running = false
  let rerunRequested = false

  const drain = async (): Promise<void> => {
    if (running) {
      rerunRequested = true
      return
    }
    running = true
    try {
      do {
        rerunRequested = false
        let items: QueuedShareItem[]
        try {
          items = await deps.list()
        } catch (err) {
          console.warn('[share-queue] list failed', err)
          return
        }
        for (const item of items) {
          const outcome = await deliverQueuedShareItem(item, {
            activeEngineId: deps.getActiveEngineId(),
            knownEngineIds: deps.getKnownEngineIds(),
            getEngine: deps.getEngine,
            readFileBase64: deps.readFileBase64,
          })
          if (outcome.status === 'delivered') {
            try {
              await deps.ack(item.id)
            } catch (err) {
              console.warn('[share-queue] ack failed', item.id, err)
            }
            deps.onDelivered?.({
              item,
              engineId: outcome.engineId,
              sessionId: outcome.sessionId,
              targetTitle: outcome.targetTitle,
            })
          } else if (outcome.status === 'failed') {
            console.warn('[share-queue] delivery failed', item.id, outcome.error)
            deps.onFailed?.({ item, error: outcome.error })
          }
          // `deferred`: keep in queue until target engine becomes reachable.
        }
      } while (rerunRequested)
    } finally {
      running = false
    }
  }

  return { drain }
}

/**
 * Mount the iOS Share Extension background agent in `App.tsx`:
 *   - Drains the App Group queue on boot, foreground return, Darwin notification, and engine reachability.
 *   - Syncs `targets.json` whenever the active engine, its desks, or its session list changes.
 * No-op outside iOS.
 */
export function installIosShareQueue(openSession: (engineId: string, sessionId: string) => void): () => void {
  if (!isIos()) return () => {}

  let disposed = false
  let lastTargetsHash = ''

  const engineHandle = (id: string): EngineHandle | null => {
    const st = scope(id)
    const conn = st.connection.getState()
    return {
      id,
      open: conn.state === 'open',
      api: conn.api,
      discovery: conn.discovery,
    }
  }

  const drainer = createShareQueueDrainer({
    list: shareQueueList,
    ack: shareQueueAck,
    readFileBase64: shareQueueReadFile,
    getActiveEngineId: () => useEngines.getState().active,
    getKnownEngineIds: () => new Set(useEngines.getState().engines.map((e) => e.id)),
    getEngine: engineHandle,
    onDelivered: ({ engineId, sessionId, targetTitle }) => {
      notify.success(`Sent shared item to ${targetTitle}`, {
        action: {
          label: 'Open',
          onClick: () => openSession(engineId, sessionId),
        },
      })
    },
    onFailed: ({ error }) => {
      notify.error('Could not deliver shared item', { description: error })
    },
  })

  const syncTargetsForActive = () => {
    if (disposed) return
    const { active, engines } = useEngines.getState()
    const st = scope(active)
    const info = st.connection.getState().info
    const engineRow = engines.find((e) => e.id === active)
    const engineName = engineRow?.meshName || engineRow?.name || info?.name || undefined
    const agents = st.qc.getQueryData<AgentSummary[]>(taskKeys.agents) ?? []
    const sessions = st.qc.getQueryData<SessionSummary[]>(queryKeys.sessions) ?? []
    const snapshot = buildTargetsSnapshot({
      activeEngineId: active,
      activeEngineName: engineName,
      desks: deskList(agents),
      sessions,
    })
    // Deduplicate writes using structural key (ignore `updated_at_ms`).
    const hash = JSON.stringify([snapshot.default_target_id, snapshot.engine_name, snapshot.targets])
    if (hash === lastTargetsHash) return
    lastTargetsHash = hash
    void shareTargetsSync(snapshot).catch((err) => {
      lastTargetsHash = ''
      console.warn('[share-queue] targets sync failed', err)
    })
  }

  // Watch every known engine's connection so offline queued items drain on reachability.
  const connUnsubs = new Map<string, () => void>()
  const watchEngineConnection = (id: string) => {
    if (connUnsubs.has(id)) return
    const st = scope(id)
    let wasReady = false
    const unsub = st.connection.subscribe((s) => {
      const isReady = s.state === 'open' && s.api !== null && ready(s.discovery)
      if (isReady && !wasReady) {
        void drainer.drain()
        if (useEngines.getState().active === id) syncTargetsForActive()
      }
      wasReady = isReady
    })
    connUnsubs.set(id, unsub)
  }

  // Watch the active engine's React Query caches (`agents` + `sessions`) for target picker updates.
  let activeScopeCleanup: (() => void) | null = null
  const bindActiveScope = (st: Stores) => {
    activeScopeCleanup?.()
    const unsubSessions = new QueryObserver<SessionSummary[]>(st.qc, {
      queryKey: queryKeys.sessions,
      enabled: false,
    }).subscribe(() => syncTargetsForActive())
    const unsubAgents = new QueryObserver<AgentSummary[]>(st.qc, {
      queryKey: taskKeys.agents,
      enabled: false,
    }).subscribe(() => syncTargetsForActive())
    activeScopeCleanup = () => {
      unsubSessions()
      unsubAgents()
    }
    syncTargetsForActive()
  }

  const syncEngineWatchers = () => {
    const { engines, active, hydrated } = useEngines.getState()
    watchEngineConnection(LOCAL)
    for (const e of engines) watchEngineConnection(e.id)
    bindActiveScope(scope(active))
    if (hydrated) void drainer.drain()
  }

  syncEngineWatchers()
  const unsubEngines = useEngines.subscribe(syncEngineWatchers)

  const onVisible = () => {
    if (document.visibilityState === 'visible') void drainer.drain()
  }
  document.addEventListener('visibilitychange', onVisible)

  let unlistenNative: (() => void) | undefined
  void onIosShareQueueUpdated(() => {
    if (!disposed) void drainer.drain()
  }).then((fn) => {
    if (disposed) fn()
    else unlistenNative = fn
  })

  return () => {
    disposed = true
    unsubEngines()
    activeScopeCleanup?.()
    for (const off of connUnsubs.values()) off()
    connUnsubs.clear()
    document.removeEventListener('visibilitychange', onVisible)
    unlistenNative?.()
  }
}
