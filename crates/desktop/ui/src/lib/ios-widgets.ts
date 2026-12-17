// iOS/iPadOS Agent Widgets host bridge (T-821):
//   1. Syncs the paired engine's X25519 key + relay URL into the shared App Group Keychain
//      (`group.io.theuth.ios` / `$(AppIdentifierPrefix)io.theuth.ios`) so `WidgetExtension`
//      can fetch and decrypt mailbox snapshots offline/in-background.
//   2. Reads the WidgetKit push token written by `TheuthWidgetPushHandler` / `WidgetCenter.currentPushInfo`
//      and sends it to every open paired engine over the existing pairing channel (`widget_push_register`).
//   3. Syncs `WidgetSpec`s (and optional snapshots) from engines advertising `widget_list` into the App Group.
//   4. Drains queued `deck_action` widget button taps by calling `widget_action` on the paired engine
//      (which verifies the Button intent before running `deck_interact`), acknowledging the queued
//      record, and reloading WidgetKit timelines.

import { isIos } from '@/lib/platform'
import {
  type IosQueuedWidgetAction,
  type IosWidgetMailboxCredentials,
  type IosWidgetPushTokenRecord,
  type IosWidgetSnapshot,
  type IosWidgetSpec,
  onIosWidgetActionQueued,
  onIosWidgetPushToken,
  widgetActionsAck,
  widgetActionsList,
  widgetCredentialsSync,
  widgetPushTokenRead,
  widgetReload,
  widgetSpecsSync,
} from '@/lib/tauri'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import { b64url, deviceId, exportIdentitySecrets, getIdentity } from '@/link/keys'
import { type RpcClient, RpcError, isTransportError } from '@/rpc/client'
import { type Discovery, ready } from '@/rpc/discovery'
import { scope } from '@/store/engine-scope'

export type WidgetEngineHandle = {
  id: string
  open: boolean
  client: RpcClient | null
  discovery: Discovery
}

export type WidgetPushRegisterParams = {
  token: string
  app: string
  topic: string
  sandbox: boolean
  widget_ids: string[]
}

export function widgetPushTokenHash(rec: IosWidgetPushTokenRecord | null): string {
  if (!rec) return 'none'
  return JSON.stringify([rec.token, rec.app, rec.topic, rec.sandbox, [...rec.widget_ids].sort()])
}

export function buildRelayHttpUrl(engine: Pick<Engine, 'relayHost' | 'secure'>): string | null {
  const host = engine.relayHost.trim()
  if (!host) return null
  if (host.startsWith('https://') || host.startsWith('http://')) return host.replace(/\/+$/, '')
  if (host.startsWith('wss://')) return `https://${host.slice(6)}`.replace(/\/+$/, '')
  if (host.startsWith('ws://')) return `http://${host.slice(5)}`.replace(/\/+$/, '')
  return `${engine.secure ? 'https' : 'http'}://${host}`.replace(/\/+$/, '')
}

function isMethodNotFound(err: unknown): boolean {
  if (err instanceof RpcError && err.code === -32601) return true
  return typeof err === 'object' && err !== null && 'code' in err && (err as { code?: unknown }).code === -32601
}

/** Check an optional future RPC method from the parallel `widgets-engine` lane against OpenRPC discovery. */
function supportsWidgetMethod(d: Discovery, name: string): boolean {
  if (d.unavailable.has(name)) return false
  if (d.phase !== 'ready' || !d.document) return false
  return d.document.methods.some((m) => m.name === name)
}

export type WidgetBridgeDeps = {
  readPushToken: () => Promise<IosWidgetPushTokenRecord | null>
  syncSpecs: (specs: IosWidgetSpec[], snapshots?: IosWidgetSnapshot[]) => Promise<void>
  syncCredentials: (creds: IosWidgetMailboxCredentials | null) => Promise<void>
  listActions: () => Promise<IosQueuedWidgetAction[]>
  ackAction: (actionId: string) => Promise<boolean>
  reloadWidgets: (kind?: string) => Promise<void>
  getEngines: () => Engine[]
  getActiveEngineId: () => string
  getEngineHandle: (id: string) => WidgetEngineHandle | null
  exportCredentials: (engine: Engine) => Promise<IosWidgetMailboxCredentials | null>
}

export function createIosWidgetBridge(deps: WidgetBridgeDeps) {
  const sentTokenHash = new Map<string, string>()
  let lastCredsHash = ''
  let lastSpecsHash = ''
  let draining = false
  let redrain = false

  /** Export and store the active (or first) paired engine's credentials into the shared Keychain. */
  async function syncPairedCredentials(): Promise<void> {
    const engines = deps.getEngines().filter((e) => e.id !== LOCAL && e.pairedAt > 0 && Boolean(e.relayHost))
    if (engines.length === 0) {
      if (lastCredsHash !== 'empty') {
        lastCredsHash = 'empty'
        await deps.syncCredentials(null).catch(() => undefined)
      }
      return
    }
    const activeId = deps.getActiveEngineId()
    const chosen = engines.find((e) => e.id === activeId) ?? engines[0]!
    const creds = await deps.exportCredentials(chosen).catch(() => null)
    if (!creds) return
    const hash = JSON.stringify([creds.engine_id, creds.device_id, creds.relay_url, creds.device_pub_b64])
    if (hash === lastCredsHash) return
    lastCredsHash = hash
    try {
      await deps.syncCredentials(creds)
    } catch {
      lastCredsHash = ''
    }
  }

  /** Forward the WidgetKit push token to a single open paired engine over the pairing channel. */
  async function syncPushTokenToEngine(engineId: string, token: IosWidgetPushTokenRecord | null): Promise<void> {
    if (engineId === LOCAL || !token || !token.token) return
    const handle = deps.getEngineHandle(engineId)
    if (!handle || !handle.open || !handle.client || !ready(handle.discovery)) return
    if (!supportsWidgetMethod(handle.discovery, 'widget_push_register')) return

    const hash = widgetPushTokenHash(token)
    if (sentTokenHash.get(engineId) === hash) return

    const payload: WidgetPushRegisterParams = {
      token: token.token,
      app: token.app,
      topic: token.topic,
      sandbox: token.sandbox,
      widget_ids: token.widget_ids,
    }
    try {
      await handle.client.call('widget_push_register', [payload])
      sentTokenHash.set(engineId, hash)
    } catch (err) {
      if (!isMethodNotFound(err)) {
        console.warn('[ios-widgets] widget_push_register failed', engineId, err)
      }
    }
  }

  /** Read the App Group push token and send it to all open paired engines. */
  async function syncPushTokenAll(): Promise<void> {
    const token = await deps.readPushToken().catch(() => null)
    if (!token) return
    const engines = deps.getEngines()
    await Promise.all(
      engines
        .filter((e) => e.id !== LOCAL && e.pairedAt > 0)
        .map((e) => syncPushTokenToEngine(e.id, token)),
    )
  }

  /** Pull specs (and optional snapshots) from the active/open paired engine into the App Group. */
  async function syncSpecsFromEngine(engineId: string): Promise<void> {
    const handle = deps.getEngineHandle(engineId)
    if (!handle || !handle.open || !handle.client || !ready(handle.discovery)) return
    if (!supportsWidgetMethod(handle.discovery, 'widget_list')) return

    try {
      const raw = await handle.client.call<IosWidgetSpec[] | { widgets?: IosWidgetSpec[] }>('widget_list', [])
      const specs = Array.isArray(raw) ? raw : Array.isArray(raw?.widgets) ? raw.widgets : []
      const snapshots: IosWidgetSnapshot[] = []
      if (supportsWidgetMethod(handle.discovery, 'widget_snapshot')) {
        for (const spec of specs) {
          const snap = await handle.client
            .call<IosWidgetSnapshot | null>('widget_snapshot', [spec.id])
            .catch(() => null)
          if (snap && snap.widget_id) snapshots.push(snap)
        }
      }
      const hash = JSON.stringify([specs, snapshots])
      if (hash === lastSpecsHash) return
      lastSpecsHash = hash
      await deps.syncSpecs(specs, snapshots.length > 0 ? snapshots : undefined)
    } catch (err) {
      if (!isMethodNotFound(err)) {
        lastSpecsHash = ''
        console.warn('[ios-widgets] widget_list sync failed', engineId, err)
      }
    }
  }

  /** Drain queued `deck_action` widget button taps via `widget_action` on an open engine. */
  async function drainActions(): Promise<void> {
    if (draining) {
      redrain = true
      return
    }
    draining = true
    try {
      do {
        redrain = false
        const actions = await deps.listActions().catch(() => [] as IosQueuedWidgetAction[])
        if (actions.length === 0) break

        const activeId = deps.getActiveEngineId()
        const candidateIds = [
          activeId,
          ...deps
            .getEngines()
            .map((e) => e.id)
            .filter((id) => id !== activeId),
        ]
        const target = candidateIds
          .map((id) => deps.getEngineHandle(id))
          .find((h): h is WidgetEngineHandle =>
            Boolean(h && h.open && h.client && ready(h.discovery) && supportsWidgetMethod(h.discovery, 'widget_action')),
          )
        if (!target || !target.client) break

        let deliveredAny = false
        for (const item of actions) {
          try {
            await target.client.call('widget_action', [
              item.widget_id,
              item.deck,
              item.action,
              item.args ?? null,
            ])
            await deps.ackAction(item.id)
            deliveredAny = true
          } catch (err) {
            if (isTransportError(err)) {
              // Keep queued until the engine is reachable again.
              break
            }
            // Permanent RPC error (undeclared intent, unknown deck/action, unauthorized): ack so it does not block the queue.
            console.warn('[ios-widgets] widget_action rejected', item.id, err)
            await deps.ackAction(item.id).catch(() => undefined)
          }
        }
        if (deliveredAny) {
          await deps.reloadWidgets().catch(() => undefined)
        }
      } while (redrain)
    } finally {
      draining = false
    }
  }

  return {
    syncPairedCredentials,
    syncPushTokenToEngine,
    syncPushTokenAll,
    syncSpecsFromEngine,
    drainActions,
  }
}

async function exportCredentialsForEngine(engine: Engine): Promise<IosWidgetMailboxCredentials | null> {
  const relayUrl = buildRelayHttpUrl(engine)
  if (!relayUrl) return null
  const meshKey = engine.kind === 'mesh' ? engine.id : undefined
  const [identity, secrets] = await Promise.all([getIdentity(meshKey), exportIdentitySecrets(meshKey)])
  return {
    engine_id: engine.id,
    device_id: deviceId(identity.pub),
    device_pub_b64: b64url(identity.pub),
    device_priv_b64: secrets.devicePrivateB64,
    relay_url: relayUrl,
  }
}

/**
 * Mount the iOS Agent Widgets background bridge in `App.tsx`. No-op outside iOS.
 */
export function installIosWidgets(): () => void {
  if (!isIos()) return () => {}

  let disposed = false

  const engineHandle = (id: string): WidgetEngineHandle | null => {
    const conn = scope(id).connection.getState()
    return {
      id,
      open: conn.state === 'open',
      client: conn.client,
      discovery: conn.discovery,
    }
  }

  const bridge = createIosWidgetBridge({
    readPushToken: widgetPushTokenRead,
    syncSpecs: widgetSpecsSync,
    syncCredentials: widgetCredentialsSync,
    listActions: widgetActionsList,
    ackAction: widgetActionsAck,
    reloadWidgets: widgetReload,
    getEngines: () => useEngines.getState().engines,
    getActiveEngineId: () => useEngines.getState().active,
    getEngineHandle: engineHandle,
    exportCredentials: exportCredentialsForEngine,
  })

  const connUnsubs = new Map<string, () => void>()
  const watchEngine = (id: string) => {
    if (connUnsubs.has(id)) return
    let wasReady = false
    const unsub = scope(id).connection.subscribe((s) => {
      if (disposed) return
      const isReady = s.state === 'open' && s.client !== null && ready(s.discovery)
      if (isReady && !wasReady) {
        void bridge.syncPairedCredentials()
        void bridge.syncPushTokenAll()
        void bridge.syncSpecsFromEngine(id)
        void bridge.drainActions()
      }
      wasReady = isReady
    })
    connUnsubs.set(id, unsub)
  }

  const syncWatchedEngines = () => {
    const { engines } = useEngines.getState()
    const ids = new Set<string>([LOCAL, ...engines.map((e) => e.id)])
    for (const id of ids) watchEngine(id)
    for (const [id, unsub] of connUnsubs) {
      if (!ids.has(id)) {
        unsub()
        connUnsubs.delete(id)
      }
    }
  }

  syncWatchedEngines()
  const unsubEngines = useEngines.subscribe(() => {
    if (disposed) return
    syncWatchedEngines()
    void bridge.syncPairedCredentials()
    void bridge.syncPushTokenAll()
  })

  let unlistenToken: (() => void) | null = null
  let unlistenAction: (() => void) | null = null
  void onIosWidgetPushToken(() => {
    if (!disposed) void bridge.syncPushTokenAll()
  }).then((fn) => {
    if (disposed) fn()
    else unlistenToken = fn
  })
  void onIosWidgetActionQueued(() => {
    if (!disposed) void bridge.drainActions()
  }).then((fn) => {
    if (disposed) fn()
    else unlistenAction = fn
  })

  void bridge.syncPairedCredentials()
  void bridge.syncPushTokenAll()
  void bridge.drainActions()

  return () => {
    disposed = true
    unsubEngines()
    for (const unsub of connUnsubs.values()) unsub()
    connUnsubs.clear()
    unlistenToken?.()
    unlistenAction?.()
  }
}
