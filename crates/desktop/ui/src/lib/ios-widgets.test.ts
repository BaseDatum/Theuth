import { describe, expect, test, vi } from 'vitest'
import {
  buildRelayHttpUrl,
  createIosWidgetBridge,
  widgetPushTokenHash,
  type WidgetEngineHandle,
} from './ios-widgets'
import type {
  IosQueuedWidgetAction,
  IosWidgetMailboxCredentials,
  IosWidgetPushTokenRecord,
  IosWidgetSnapshot,
  IosWidgetSpec,
} from './tauri'
import type { Engine } from '@/link/engines'
import { b64url, deviceId, unb64url } from '@/link/keys'
import type { RpcClient } from '@/rpc/client'
import type { Discovery } from '@/rpc/discovery'

const discoveryWith = (methods: string[]): Discovery => ({
  phase: 'ready',
  capabilities: null,
  document: {
    openrpc: '1.3.2',
    info: { title: 'test', version: '1.0.0' },
    methods: methods.map((name) => ({
      name,
      params: [],
      result: { schema: true, 'x-theuth-receiverSchema': true },
    })),
    components: { schemas: {} },
    'x-theuth': {
      protocolVersion: { major: 1, minor: 0 },
      plugins: [],
      events: [],
      subscriptions: [],
    },
  },
  unavailable: new Set(),
})

const PAIRED_ENGINE: Engine = {
  id: 'eng_pub_key_1',
  name: 'Studio Mac',
  relayHost: 'relay.theuth.io',
  secure: true,
  pairedAt: 1_765_900_000_000,
  lastSeen: 1_765_920_000_000,
  order: 0,
  kind: 'engine',
}

const SAMPLE_TOKEN: IosWidgetPushTokenRecord = {
  token: 'aa'.repeat(32),
  app: 'io.theuth.ios',
  topic: 'io.theuth.ios.push-type.widgets',
  sandbox: false,
  widget_ids: ['w_next_meeting', 'w_cost_today'],
  updated_at_ms: 1_765_925_000_000,
}

describe('ios-widgets bridge', () => {
  test('buildRelayHttpUrl normalizes ws/wss/bare host cleanly', () => {
    expect(buildRelayHttpUrl({ relayHost: 'relay.theuth.io', secure: true })).toBe('https://relay.theuth.io')
    expect(buildRelayHttpUrl({ relayHost: '127.0.0.1:8787', secure: false })).toBe('http://127.0.0.1:8787')
    expect(buildRelayHttpUrl({ relayHost: 'wss://relay.theuth.io/', secure: true })).toBe('https://relay.theuth.io')
    expect(buildRelayHttpUrl({ relayHost: '', secure: true })).toBeNull()
  })

  test('widgetPushTokenHash normalizes widget_ids order for deduplication', () => {
    const a = widgetPushTokenHash(SAMPLE_TOKEN)
    const b = widgetPushTokenHash({ ...SAMPLE_TOKEN, widget_ids: ['w_cost_today', 'w_next_meeting'] })
    expect(a).toBe(b)
    expect(widgetPushTokenHash(null)).toBe('none')
  })

  test('registers WidgetKit push token over existing pairing channel with deduplication', async () => {
    const call = vi.fn().mockResolvedValue({ ok: true })
    const handle: WidgetEngineHandle = {
      id: PAIRED_ENGINE.id,
      open: true,
      client: { call } as unknown as RpcClient,
      discovery: discoveryWith(['widget_push_register']),
    }

    const bridge = createIosWidgetBridge({
      readPushToken: vi.fn().mockResolvedValue(SAMPLE_TOKEN),
      syncSpecs: vi.fn().mockResolvedValue(undefined),
      syncCredentials: vi.fn().mockResolvedValue(undefined),
      listActions: vi.fn().mockResolvedValue([]),
      ackAction: vi.fn().mockResolvedValue(true),
      reloadWidgets: vi.fn().mockResolvedValue(undefined),
      getEngines: () => [PAIRED_ENGINE],
      getActiveEngineId: () => PAIRED_ENGINE.id,
      getEngineHandle: () => handle,
      exportCredentials: vi.fn().mockResolvedValue(null),
    })

    await bridge.syncPushTokenAll()
    await bridge.syncPushTokenAll()
    expect(call).toHaveBeenCalledTimes(1)
    expect(call).toHaveBeenCalledWith('widget_push_register', [
      {
        token: SAMPLE_TOKEN.token,
        app: 'io.theuth.ios',
        topic: 'io.theuth.ios.push-type.widgets',
        sandbox: false,
        widget_ids: SAMPLE_TOKEN.widget_ids,
      },
    ])
  })

  test('syncs paired credentials to Keychain and pulls specs + snapshots into App Group', async () => {
    const creds: IosWidgetMailboxCredentials = {
      engine_id: PAIRED_ENGINE.id,
      device_id: 'dev12345',
      device_pub_b64: 'pub',
      device_priv_b64: 'priv',
      relay_url: 'https://relay.theuth.io',
    }
    const spec: IosWidgetSpec = {
      id: 'w_cost',
      name: 'Cost today',
      rev: 2,
      families: ['small', 'medium'],
      layout: { type: 'Metric', label: 'Today', value: '{{cost}}' },
    }
    const snap: IosWidgetSnapshot = {
      widget_id: 'w_cost',
      rev: 2,
      generated_ms: 1_765_925_000_000,
      layout: spec.layout,
      data: { cost: '$4.82' },
      stale_after_ms: 3_600_000,
    }
    const call = vi.fn().mockImplementation(async (method: string) => {
      if (method === 'widget_list') return [spec]
      if (method === 'widget_snapshot') return snap
      return null
    })
    const syncSpecs = vi.fn().mockResolvedValue(undefined)
    const syncCredentials = vi.fn().mockResolvedValue(undefined)

    const bridge = createIosWidgetBridge({
      readPushToken: vi.fn().mockResolvedValue(null),
      syncSpecs,
      syncCredentials,
      listActions: vi.fn().mockResolvedValue([]),
      ackAction: vi.fn().mockResolvedValue(true),
      reloadWidgets: vi.fn().mockResolvedValue(undefined),
      getEngines: () => [PAIRED_ENGINE],
      getActiveEngineId: () => PAIRED_ENGINE.id,
      getEngineHandle: () => ({
        id: PAIRED_ENGINE.id,
        open: true,
        client: { call } as unknown as RpcClient,
        discovery: discoveryWith(['widget_list', 'widget_snapshot']),
      }),
      exportCredentials: vi.fn().mockResolvedValue(creds),
    })

    await bridge.syncPairedCredentials()
    expect(syncCredentials).toHaveBeenCalledWith(creds)

    await bridge.syncSpecsFromEngine(PAIRED_ENGINE.id)
    expect(syncSpecs).toHaveBeenCalledWith([spec], [snap])
  })

  test('drains queued deck_action button taps via widget_action, acks, and reloads widgets', async () => {
    const queued: IosQueuedWidgetAction = {
      id: 'wa_abc123',
      request_id: 'widget-wa_abc123',
      widget_id: 'w_tasks',
      deck: 'tasks-board',
      action: 'triage',
      args: { scope: 'urgent' },
      created_at_ms: 1_765_925_000_000,
    }
    const call = vi.fn().mockResolvedValue({ ok: true })
    const ackAction = vi.fn().mockResolvedValue(true)
    const reloadWidgets = vi.fn().mockResolvedValue(undefined)

    const bridge = createIosWidgetBridge({
      readPushToken: vi.fn().mockResolvedValue(null),
      syncSpecs: vi.fn().mockResolvedValue(undefined),
      syncCredentials: vi.fn().mockResolvedValue(undefined),
      listActions: vi.fn().mockResolvedValue([queued]),
      ackAction,
      reloadWidgets,
      getEngines: () => [PAIRED_ENGINE],
      getActiveEngineId: () => PAIRED_ENGINE.id,
      getEngineHandle: () => ({
        id: PAIRED_ENGINE.id,
        open: true,
        client: { call } as unknown as RpcClient,
        discovery: discoveryWith(['widget_action']),
      }),
      exportCredentials: vi.fn().mockResolvedValue(null),
    })

    await bridge.drainActions()
    expect(call).toHaveBeenCalledWith('widget_action', [
      'w_tasks',
      'tasks-board',
      'triage',
      { scope: 'urgent' },
    ])
    expect(ackAction).toHaveBeenCalledWith('wa_abc123')
    expect(reloadWidgets).toHaveBeenCalledTimes(1)
  })

  test('deviceId matches Rust link::devices::device_id and Swift WidgetMailboxCrypto for pinned X25519 keypair', () => {
    // Exact X25519 public key for device_priv = [0x22; 32] (cross-language vector with link::widgets::tests & WidgetExtensionTests).
    const devPubB64 = 'D6poTtKIZ7l_Smot7l34zpdOdrcBjj8iocTPJnhXDyA'
    const devPub = unb64url(devPubB64)
    expect(devPub).not.toBeNull()
    expect(devPub!.byteLength).toBe(32)
    expect(deviceId(devPub!)).toBe('D6poTtKI')
    expect(b64url(devPub!)).toBe(devPubB64)
  })
})
