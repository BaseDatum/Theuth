import { beforeEach, describe, expect, test, vi } from 'vitest'

const env = vi.hoisted(() => ({
  mobile: true,
  ios: true,
  invoke: vi.fn(),
  listeners: new Map<string, (e: { payload: unknown }) => void>(),
  idb: new Map<string, unknown>(),
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (cmd: string, args?: unknown) => env.invoke(cmd, args),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
    env.listeners.set(event, cb)
    return () => {
      env.listeners.delete(event)
    }
  }),
}))

vi.mock('@/lib/platform', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/platform')>()
  return {
    ...actual,
    isMobile: () => env.mobile,
    isIos: () => env.ios,
    container: () => (env.ios ? 'ios' : 'web'),
    isIpad: () => false,
  }
})

vi.mock('@/link/idb', () => ({
  idbGet: vi.fn(async (store: string, key: string) => env.idb.get(`${store}:${key}`)),
  idbPut: vi.fn(async (store: string, key: string, val: unknown) => {
    env.idb.set(`${store}:${key}`, val)
  }),
}))

import {
  PUSH_ACTION_CALL_ME,
  PUSH_ACTION_DEFAULT,
  PUSH_ACTION_READ_ALOUD,
  PUSH_CATEGORY_NEEDS_YOU,
  PUSH_CATEGORY_RESPONSE_READY,
  _resetPushForTest,
  parsePushTapPayload,
  primePush,
  registerPushActionHandler,
} from '@/lib/push'
import {
  type PushActionDeps,
  buildSpeakLastParams,
  callSessionSpeakLast,
  handlePushTapAction,
  parseSpeakLastResult,
  resolvePushTarget,
} from '@/lib/push-actions'
import { EngineSwitch } from '@/lib/engine-switch'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import { type RpcClient, RpcError } from '@/rpc/client'
import type { Discovery } from '@/rpc/discovery'
import { scope } from '@/store/engine-scope'

function fakeEngine(id: string): Engine {
  return {
    id,
    name: `Engine ${id}`,
    relayHost: 'relay.example.test',
    secure: true,
    pairedAt: 1_700_000_000_000,
    lastSeen: 1_700_000_000_000,
    order: 0,
    kind: 'engine',
  }
}

function discoveryWith(methods: { name: string; params?: { name: string }[] }[]): Discovery {
  return {
    phase: 'ready',
    capabilities: null,
    unavailable: new Set(),
    document: {
      openrpc: '1.3.2',
      info: { title: 'test', version: '0.0.0' },
      methods: methods.map((m) => ({
        name: m.name,
        params: (m.params ?? []).map((p) => ({ name: p.name, required: true, schema: {} })),
        result: { name: 'result', schema: {}, 'x-theuth-receiverSchema': {} },
      })),
      components: { schemas: {} },
      'x-theuth': { events: [], subscriptions: [] },
    } as never,
  }
}

beforeEach(() => {
  env.mobile = true
  env.ios = true
  env.invoke.mockReset()
  env.listeners.clear()
  env.idb.clear()
  _resetPushForTest()
  useEngines.setState({
    engines: [fakeEngine('eng-a'), fakeEngine('eng-b')],
    active: LOCAL,
    hydrated: true,
  })
})

describe('parsePushTapPayload', () => {
  test('parses rich action metadata and stringifies numeric turn', () => {
    expect(parsePushTapPayload({})).toEqual({})
    expect(parsePushTapPayload(null)).toEqual({})
    expect(
      parsePushTapPayload({
        action: PUSH_ACTION_CALL_ME,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-1',
        turn: 17,
        attention: 'attn-9',
        engine: 'eng-b',
      }),
    ).toEqual({
      action: 'theuth.call_me',
      category: 'theuth.needs_you',
      session: 'sess-1',
      turn: '17',
      attention: 'attn-9',
      engine: 'eng-b',
    })
  })
})

describe('cold-start push action buffering in push.ts', () => {
  test('buffers rich action arriving before registerPushActionHandler and flushes once attached', async () => {
    env.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'plugin:push|status') {
        return { supported: true, permission: 'granted', registered: true, token: null }
      }
      return null
    })
    await primePush()

    // Emit a Call Me tap BEFORE the app mounts its action handler.
    env.listeners.get('push-tapped')?.({
      payload: {
        action: PUSH_ACTION_CALL_ME,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-42',
        attention: 'attn-7',
        engine: 'eng-a',
      },
    })

    const received = vi.fn()
    const unsub = registerPushActionHandler(received)
    expect(received).toHaveBeenCalledTimes(1)
    expect(received).toHaveBeenCalledWith({
      action: PUSH_ACTION_CALL_ME,
      category: PUSH_CATEGORY_NEEDS_YOU,
      session: 'sess-42',
      attention: 'attn-7',
      engine: 'eng-a',
    })

    // Subsequent action dispatches immediately.
    env.listeners.get('push-tapped')?.({
      payload: {
        action: PUSH_ACTION_READ_ALOUD,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-99',
        engine: 'eng-b',
      },
    })
    expect(received).toHaveBeenCalledTimes(2)
    unsub()
  })
})

describe('parseSpeakLastResult and buildSpeakLastParams', () => {
  test('accepts base64, url, and text-only shapes', () => {
    expect(parseSpeakLastResult({ audio_b64: 'AAAA', mime: 'audio/mp4', text: 'Hi' })).toEqual({
      audioB64: 'AAAA',
      mime: 'audio/mp4',
      text: 'Hi',
    })
    expect(parseSpeakLastResult({ url: 'https://eng/clip/1', headers: { Authorization: 'Bearer x' }, text: 'Hi' })).toEqual({
      url: 'https://eng/clip/1',
      headers: { Authorization: 'Bearer x' },
      text: 'Hi',
    })
    expect(parseSpeakLastResult({ text: 'Only text' })).toEqual({ text: 'Only text' })
    expect(parseSpeakLastResult({})).toBeNull()
  })

  test('adapts params to object or positional OpenRPC schema', () => {
    const objDisc = discoveryWith([{ name: 'session_speak_last', params: [{ name: 'params' }] }])
    expect(buildSpeakLastParams(objDisc, 's1', 't2')).toEqual([{ session: 's1', turn: 't2' }])
    expect(buildSpeakLastParams(objDisc, 's1')).toEqual([{ session: 's1' }])

    const posDisc = discoveryWith([{ name: 'session_speak_last', params: [{ name: 'session' }, { name: 'turn' }] }])
    expect(buildSpeakLastParams(posDisc, 's1', 't2')).toEqual(['s1', 't2'])
    expect(buildSpeakLastParams(posDisc, 's1')).toEqual(['s1', null])
  })
})

describe('handlePushTapAction', () => {
  function makeDeps(overrides: Partial<PushActionDeps> = {}): PushActionDeps {
    return {
      navigateChat: vi.fn(),
      navigateTalk: vi.fn(),
      navigateAttention: vi.fn(),
      navigateRoute: vi.fn(),
      startCall: vi.fn(async () => undefined),
      playAudioB64: vi.fn(async () => undefined),
      fetchAudioUrl: vi.fn(async () => ({ bytes: new Uint8Array([1, 2, 3]), mime: 'audio/mpeg' })),
      speakFallbackText: vi.fn(async () => undefined),
      notifyError: vi.fn(),
      notifyInfo: vi.fn(),
      ...overrides,
    }
  }

  test('theuth.call_me switches engine, opens /talk/$session, and passes open_with { kind: needs_you, attention }', async () => {
    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_CALL_ME,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-call-1',
        attention: 'attn-88',
        engine: 'eng-b',
      },
      deps,
    )

    expect(useEngines.getState().active).toBe('eng-b')
    expect(deps.navigateTalk).toHaveBeenCalledWith('sess-call-1')
    expect(deps.startCall).toHaveBeenCalledWith('eng-b', 'sess-call-1', {
      kind: 'needs_you',
      attention: 'attn-88',
    })
  })

  test('theuth.call_me without attention still opens talk and starts call with undefined openWith', async () => {
    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_CALL_ME,
        session: 'sess-call-2',
        engine: 'eng-a',
      },
      deps,
    )

    expect(useEngines.getState().active).toBe('eng-a')
    expect(deps.navigateTalk).toHaveBeenCalledWith('sess-call-2')
    expect(deps.startCall).toHaveBeenCalledWith('eng-a', 'sess-call-2', undefined)
  })

  test('theuth.read_aloud opens chat, calls session_speak_last, and plays returned base64 audio', async () => {
    const call = vi.fn(async () => ({
      audio_b64: 'UklGRg==',
      mime: 'audio/mp4',
      text: 'All tests passed.',
    }))
    const client = { call } as unknown as RpcClient
    const discovery = discoveryWith([{ name: 'session_speak_last', params: [{ name: 'req' }] }])
    scope('eng-a').connection.setState({ client, state: 'open', discovery })

    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_READ_ALOUD,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-read-1',
        turn: '14',
        engine: 'eng-a',
      },
      deps,
    )

    expect(useEngines.getState().active).toBe('eng-a')
    expect(deps.navigateChat).toHaveBeenCalledWith('sess-read-1')
    expect(call).toHaveBeenCalledWith('session_speak_last', [{ session: 'sess-read-1', turn: '14' }])
    expect(deps.playAudioB64).toHaveBeenCalledWith('UklGRg==', 'audio/mp4')
  })

  test('theuth.read_aloud fetches short-lived URL clips and passes base64 to player', async () => {
    const call = vi.fn(async () => ({
      url: 'https://engine.local/tts/clip-9',
      headers: { Authorization: 'Bearer tok' },
      text: 'Done.',
    }))
    const client = { call } as unknown as RpcClient
    const discovery = discoveryWith([{ name: 'session_speak_last', params: [{ name: 'req' }] }])
    scope('eng-b').connection.setState({ client, state: 'open', discovery })

    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_READ_ALOUD,
        session: 'sess-read-url',
        engine: 'eng-b',
      },
      deps,
    )

    expect(deps.fetchAudioUrl).toHaveBeenCalledWith('https://engine.local/tts/clip-9', {
      Authorization: 'Bearer tok',
    })
    expect(deps.playAudioB64).toHaveBeenCalledWith(btoa(''), 'audio/mpeg')
  })

  test('theuth.read_aloud handles engine refusal cleanly without throwing', async () => {
    const call = vi.fn(async () => {
      throw new RpcError(-32000, 'no assistant reply in session')
    })
    const client = { call } as unknown as RpcClient
    const discovery = discoveryWith([{ name: 'session_speak_last', params: [{ name: 'req' }] }])
    const outcome = await callSessionSpeakLast(client, discovery, 'sess-empty')
    expect(outcome).toEqual({ status: 'refused', message: 'no assistant reply in session' })

    scope('eng-a').connection.setState({ client, state: 'open', discovery })
    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_READ_ALOUD,
        session: 'sess-empty',
        engine: 'eng-a',
      },
      deps,
    )
    expect(deps.playAudioB64).not.toHaveBeenCalled()
    expect(deps.notifyInfo).toHaveBeenCalledWith('no assistant reply in session')
  })

  test('theuth.read_aloud degrades cleanly when engine does not advertise session_speak_last', async () => {
    const call = vi.fn()
    const client = { call } as unknown as RpcClient
    const discovery = discoveryWith([{ name: 'attention_list' }])
    scope('eng-a').connection.setState({ client, state: 'open', discovery })

    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_READ_ALOUD,
        session: 'sess-old',
        engine: 'eng-a',
      },
      deps,
    )
    expect(call).not.toHaveBeenCalled()
    expect(deps.notifyInfo).toHaveBeenCalledWith('This engine does not support reading replies aloud yet.')
  })

  test('default notification tap switches engine and opens the target chat session', async () => {
    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-open-1',
        engine: 'eng-b',
      },
      deps,
    )

    expect(useEngines.getState().active).toBe('eng-b')
    expect(deps.navigateChat).toHaveBeenCalledWith('sess-open-1')
    expect(deps.startCall).not.toHaveBeenCalled()
  })

  test('attention-only needs_you tap (no chat) opens that Inbox item on its engine', async () => {
    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        attention: 'decision:task-7:k1',
        engine: 'eng-b',
      },
      deps,
    )

    expect(useEngines.getState().active).toBe('eng-b')
    expect(deps.navigateAttention).toHaveBeenCalledWith('decision:task-7:k1')
    expect(deps.navigateChat).not.toHaveBeenCalled()
  })

  test('needs_you tap with both a session and an attention id opens the chat', async () => {
    const deps = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-ask-1',
        attention: 'ask:sess-ask-1:q1',
        engine: 'eng-a',
      },
      deps,
    )

    expect(deps.navigateChat).toHaveBeenCalledWith('sess-ask-1')
    expect(deps.navigateAttention).not.toHaveBeenCalled()
  })

  test('Android-shaped push-tapped payloads (FCM string extras) route like iOS', async () => {
    // `PushPlugin.kt` emits the tap intent extras verbatim: every value a string, `action` always set.
    const bodyTap = parsePushTapPayload({
      action: 'default',
      category: 'theuth.response_ready',
      session: 'sess-droid-1',
      turn: '12',
      engine: 'eng-b',
    })
    const deps = makeDeps()
    await handlePushTapAction(bodyTap, deps)
    expect(useEngines.getState().active).toBe('eng-b')
    expect(deps.navigateChat).toHaveBeenCalledWith('sess-droid-1')

    const callMe = parsePushTapPayload({
      action: 'theuth.call_me',
      category: 'theuth.needs_you',
      session: 'sess-droid-2',
      attention: 'approval:5',
      engine: 'eng-a',
    })
    const deps2 = makeDeps()
    await handlePushTapAction(callMe, deps2)
    expect(deps2.navigateTalk).toHaveBeenCalledWith('sess-droid-2')
    expect(deps2.startCall).toHaveBeenCalledWith('eng-a', 'sess-droid-2', { kind: 'needs_you', attention: 'approval:5' })

    const attentionOnly = parsePushTapPayload({
      action: 'default',
      category: 'theuth.needs_you',
      attention: 'review:task-3',
      engine: 'eng-a',
    })
    const deps3 = makeDeps()
    await handlePushTapAction(attentionOnly, deps3)
    expect(deps3.navigateAttention).toHaveBeenCalledWith('review:task-3')
  })

  test('routes every notification kind to its dedicated view even when a worker session is present', async () => {
    // 1. Session turn failed opens chat
    const depsFailed = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: 'theuth.turn_failed',
        session: 'sess-fail-1',
        engine: 'eng-a',
      },
      depsFailed,
    )
    expect(depsFailed.navigateChat).toHaveBeenCalledWith('sess-fail-1')

    // 2. Chat approval with session opens chat inline; standalone approval / env_access / plugin open attention view
    const depsApprovalChat = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-appr-1',
        attention: 'approval:ap-1',
        engine: 'eng-a',
      },
      depsApprovalChat,
    )
    expect(depsApprovalChat.navigateChat).toHaveBeenCalledWith('sess-appr-1')
    expect(depsApprovalChat.navigateAttention).not.toHaveBeenCalled()

    const depsApprovalSolo = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        attention: 'approval:ap-2',
        engine: 'eng-a',
      },
      depsApprovalSolo,
    )
    expect(depsApprovalSolo.navigateAttention).toHaveBeenCalledWith('approval:ap-2')

    const depsEnvAccess = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-worker-env',
        attention: 'env_access:ar-9',
        engine: 'eng-a',
      },
      depsEnvAccess,
    )
    expect(depsEnvAccess.navigateAttention).toHaveBeenCalledWith('env_access:ar-9')
    expect(depsEnvAccess.navigateChat).not.toHaveBeenCalled()

    // 3. Task review with worker session opens the review attention view, NOT the worker chat
    const depsReview = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-worker-1',
        attention: 'review:task-42',
        engine: 'eng-b',
      },
      depsReview,
    )
    expect(useEngines.getState().active).toBe('eng-b')
    expect(depsReview.navigateAttention).toHaveBeenCalledWith('review:task-42')
    expect(depsReview.navigateChat).not.toHaveBeenCalled()

    // 4. Task decision with worker session opens the decision attention view, NOT the worker chat
    const depsDecision = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-worker-2',
        attention: 'decision:task-42:d1',
        engine: 'eng-a',
      },
      depsDecision,
    )
    expect(depsDecision.navigateAttention).toHaveBeenCalledWith('decision:task-42:d1')
    expect(depsDecision.navigateChat).not.toHaveBeenCalled()

    // 5. Blocked task with worker session opens the blocked attention view, NOT the worker chat
    const depsBlocked = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-worker-3',
        attention: 'blocked:task-99',
        engine: 'eng-a',
      },
      depsBlocked,
    )
    expect(depsBlocked.navigateAttention).toHaveBeenCalledWith('blocked:task-99')
    expect(depsBlocked.navigateChat).not.toHaveBeenCalled()

    // 6. Mail (contact_mail) opens its attention view even if a session field is present
    const depsMail = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-mail-ref',
        attention: 'contact_mail:maya:m-7',
        engine: 'eng-a',
      },
      depsMail,
    )
    expect(depsMail.navigateAttention).toHaveBeenCalledWith('contact_mail:maya:m-7')
    expect(depsMail.navigateChat).not.toHaveBeenCalled()

    // 7. Schedule / routine unpinned opens its attention view even if a creator session is present
    const depsRoutine = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-creator-1',
        attention: 'routine_unpinned:nightly-digest',
        engine: 'eng-a',
      },
      depsRoutine,
    )
    expect(depsRoutine.navigateAttention).toHaveBeenCalledWith('routine_unpinned:nightly-digest')
    expect(depsRoutine.navigateChat).not.toHaveBeenCalled()

    // 8. Hire proposal with proposer desk session opens hire attention view
    const depsHire = makeDeps()
    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_NEEDS_YOU,
        session: 'sess-desk-1',
        attention: 'hire:reviewer',
        engine: 'eng-a',
      },
      depsHire,
    )
    expect(depsHire.navigateAttention).toHaveBeenCalledWith('hire:reviewer')
    expect(depsHire.navigateChat).not.toHaveBeenCalled()
  })

  test('cold launch: queues a tap arriving before engines hydrate and navigates once hydrated', async () => {
    useEngines.setState({
      engines: [],
      active: LOCAL,
      hydrated: false,
    })

    const deps = makeDeps()
    const pending = handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-cold-1',
        engine: 'eng-b',
      },
      deps,
    )

    // Before hydration completes, must NOT switch or navigate prematurely.
    await Promise.resolve()
    expect(deps.navigateChat).not.toHaveBeenCalled()
    expect(useEngines.getState().active).toBe(LOCAL)

    // Hydration completes with paired remote engines.
    useEngines.setState({
      engines: [fakeEngine('eng-a'), fakeEngine('eng-b')],
      active: 'eng-a',
      hydrated: true,
    })

    await pending
    expect(useEngines.getState().active).toBe('eng-b')
    expect(deps.navigateChat).toHaveBeenCalledWith('sess-cold-1')
  })

  test('cold launch: queues a tap arriving before pairing completes and navigates once target engine pairs', async () => {
    useEngines.setState({
      engines: [],
      active: LOCAL,
      hydrated: true,
    })

    const deps = makeDeps()
    const pending = handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-after-pair',
        engine: 'eng-new',
      },
      deps,
    )

    // Before pairing completes, must stay queued rather than navigating under LOCAL.
    await Promise.resolve()
    expect(deps.navigateChat).not.toHaveBeenCalled()

    // Pairing finishes and adds eng-new.
    useEngines.setState({
      engines: [fakeEngine('eng-new')],
      active: 'eng-new',
      hydrated: true,
    })

    await pending
    expect(useEngines.getState().active).toBe('eng-new')
    expect(deps.navigateChat).toHaveBeenCalledWith('sess-after-pair')
  })

  test('routes task, schedule/routine, mail, plugin, budget, misplaced, and explicit route payloads', async () => {
    expect(resolvePushTarget({ attention: 'task:T-887' })).toEqual({ kind: 'route', href: '/tasks/T-887' })
    expect(resolvePushTarget({ attention: 'schedule:nightly-digest' })).toEqual({
      kind: 'route',
      href: '/routines/nightly-digest/overview',
    })
    expect(resolvePushTarget({ attention: 'routine:morning-brief' })).toEqual({
      kind: 'route',
      href: '/routines/morning-brief/overview',
    })
    expect(resolvePushTarget({ attention: 'mail:work:msg-42' })).toEqual({
      kind: 'attention',
      attentionId: 'mail:work:msg-42',
      href: '/attention/mail:work:msg-42',
    })
    expect(resolvePushTarget({ attention: 'plugin:turns:a1:b2:1', session: 'sess-x' })).toEqual({
      kind: 'attention',
      attentionId: 'plugin:turns:a1:b2:1',
      href: '/attention/plugin:turns:a1:b2:1',
    })
    expect(resolvePushTarget({ attention: 'misplaced:task-11', session: 'sess-x' })).toEqual({
      kind: 'attention',
      attentionId: 'misplaced:task-11',
      href: '/attention/misplaced:task-11',
    })
    expect(resolvePushTarget({ kind: 'task', task: 'T-500' })).toEqual({ kind: 'route', href: '/tasks/T-500' })
    expect(resolvePushTarget({ kind: 'schedule', routine: 'weekly-sync' })).toEqual({
      kind: 'route',
      href: '/routines/weekly-sync/overview',
    })
    expect(resolvePushTarget({ kind: 'mail' })).toEqual({ kind: 'route', href: '/attention' })
    expect(resolvePushTarget({ route: 'theuth://tasks/T-900' })).toEqual({ kind: 'route', href: '/tasks/T-900' })

    const deps = makeDeps()
    await handlePushTapAction({ action: PUSH_ACTION_DEFAULT, attention: 'task:T-887', engine: 'eng-b' }, deps)
    expect(useEngines.getState().active).toBe('eng-b')
    expect(deps.navigateRoute).toHaveBeenCalledWith('/tasks/T-887')

    const depsSchedule = makeDeps()
    await handlePushTapAction({ action: PUSH_ACTION_DEFAULT, attention: 'schedule:nightly-digest', engine: 'eng-a' }, depsSchedule)
    expect(depsSchedule.navigateRoute).toHaveBeenCalledWith('/routines/nightly-digest/overview')
  })

  test('engine switch via EngineSwitch lands directly on push target without being clobbered by lastChat or /', async () => {
    const history: string[] = []
    let currentHref = '/c/old-a'
    const sw = new EngineSwitch(async (href) => {
      history.push(href)
      currentHref = href
    })
    await sw.activate('eng-a', { pathname: '/c/old-a', href: '/c/old-a' })
    sw.lastChat.set('eng-b', '/c/old-b')
    useEngines.setState({
      engines: [fakeEngine('eng-a'), fakeEngine('eng-b')],
      active: 'eng-a',
      hydrated: true,
    })

    // Mirror App.tsx's reactive effect when `active` changes.
    const unsub = useEngines.subscribe((s, prev) => {
      if (s.active !== prev.active) {
        const pathname = currentHref.split(/[?#]/)[0] ?? '/'
        void sw.activate(s.active, { pathname, href: currentHref })
      }
    })

    const deps = makeDeps({
      switchEngine: async (engineId, targetHref) => {
        if (sw.shown === engineId && useEngines.getState().active === engineId) return false
        sw.setNextTarget(engineId, targetHref)
        if (useEngines.getState().active !== engineId) {
          useEngines.getState().setActive(engineId)
          await sw.waitForShown(engineId)
          return true
        }
        if (sw.started) {
          await sw.navigateTarget(engineId, targetHref)
          return true
        }
        await sw.waitForShown(engineId)
        return true
      },
    })

    await handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-target-b',
        engine: 'eng-b',
      },
      deps,
    )
    unsub()

    expect(useEngines.getState().active).toBe('eng-b')
    expect(sw.shown).toBe('eng-b')
    expect(currentHref).toBe('/c/sess-target-b')
    expect(history).toEqual(['/c/sess-target-b'])
    expect(sw.lastChat.get('eng-a')).toBe('/c/old-a')
    expect(deps.navigateChat).not.toHaveBeenCalled()
  })

  test('cold-launch push tap supersedes persisted initialHref in EngineSwitch', async () => {
    const history: string[] = []
    let currentHref = '/'
    const pendingNavs: { href: string; finish: () => void }[] = []
    const sw = new EngineSwitch((href) => {
      history.push(href)
      const { promise, resolve } = Promise.withResolvers<void>()
      pendingNavs.push({
        href,
        finish: () => {
          currentHref = href
          resolve()
        },
      })
      return promise
    })

    useEngines.setState({
      engines: [fakeEngine('eng-a')],
      active: 'eng-a',
      hydrated: true,
    })

    // Cold launch already kicked off `activate` toward the stale persisted last route.
    const initialBoot = sw.activate('eng-a', { pathname: '/', href: '/' }, '/c/stale-last-session')
    expect(sw.shown).toBe(null)
    expect(history).toEqual(['/c/stale-last-session'])

    const deps = makeDeps({
      switchEngine: async (engineId, targetHref) => {
        if (sw.shown === engineId && useEngines.getState().active === engineId) return false
        sw.setNextTarget(engineId, targetHref)
        if (useEngines.getState().active !== engineId) {
          useEngines.getState().setActive(engineId)
          await sw.waitForShown(engineId)
          return true
        }
        if (sw.started) {
          await sw.navigateTarget(engineId, targetHref)
          return true
        }
        await sw.waitForShown(engineId)
        return true
      },
    })

    const tapPromise = handlePushTapAction(
      {
        action: PUSH_ACTION_DEFAULT,
        category: PUSH_CATEGORY_RESPONSE_READY,
        session: 'sess-from-push',
        engine: 'eng-a',
      },
      deps,
    )

    // Even if the stale initialHref navigation finishes first, the push target supersedes it.
    await vi.waitFor(() => expect(pendingNavs).toHaveLength(2))
    pendingNavs[0]!.finish()
    await initialBoot
    expect(sw.shown).toBe(null)
    pendingNavs[1]!.finish()
    await tapPromise

    expect(sw.shown).toBe('eng-a')
    expect(currentHref).toBe('/c/sess-from-push')
    expect(history).toEqual(['/c/stale-last-session', '/c/sess-from-push'])
  })
})
