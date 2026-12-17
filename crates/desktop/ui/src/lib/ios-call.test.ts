import { beforeEach, describe, expect, test, vi } from 'vitest'

const state = vi.hoisted(() => ({
  ios: true,
  activeEngine: 'engine-pub-1',
  engines: [
    {
      id: 'engine-pub-1',
      name: 'Mac Studio',
      relayHost: 'relay.theuth.io',
      secure: true,
      pairedAt: 1,
      lastSeen: 1,
      order: 0,
      kind: 'engine' as const,
      mlkemPub: 'kem-pub-b64',
      mldsaPub: 'dsa-pub-b64',
    },
  ],
  nativeListener: null as ((ev: { payload: unknown }) => void) | null,
}))

const invokeMock = vi.hoisted(() => vi.fn())
const listenMock = vi.hoisted(() =>
  vi.fn((_name: string, cb: (ev: { payload: unknown }) => void) => {
    state.nativeListener = cb
    return Promise.resolve(() => {
      state.nativeListener = null
    })
  }),
)
const openTapMock = vi.hoisted(() => vi.fn())
const speechUnlockMock = vi.hoisted(() => vi.fn())
const speechReleaseMock = vi.hoisted(() => vi.fn(() => Promise.resolve()))
const speechStopMock = vi.hoisted(() => vi.fn())
const speechSetTalkMock = vi.hoisted(() => vi.fn())
const speechSetNativeCallActiveMock = vi.hoisted(() => vi.fn())
const toastErrorMock = vi.hoisted(() => vi.fn())
const exportSecretsMock = vi.hoisted(() =>
  vi.fn(() =>
    Promise.resolve({
      devicePrivateB64: 'dev-priv-b64',
      deviceMlkemSeedB64: 'dev-kem-seed-b64',
      deviceMldsaSeedB64: 'dev-dsa-seed-b64',
    }),
  ),
)

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))
vi.mock('@/lib/platform', () => ({ isIos: () => state.ios }))
vi.mock('@/store/sessions', () => ({ on: () => () => undefined }))
vi.mock('@/lib/speech', () => ({
  setTalk: speechSetTalkMock,
  stop: speechStopMock,
  release: speechReleaseMock,
  playedPosition: () => null,
  unlock: speechUnlockMock,
  setNativeCallActive: speechSetNativeCallActiveMock,
}))
vi.mock('@/lib/mic-tap', () => ({
  openTap: openTapMock,
  wireTap: vi.fn(),
  closeTap: vi.fn(),
}))
vi.mock('@/link/engines', () => ({
  LOCAL: 'local',
  useEngines: {
    getState: () => ({ active: state.activeEngine, engines: state.engines }),
  },
}))
vi.mock('@/link/keys', () => ({
  exportIdentitySecrets: exportSecretsMock,
}))
vi.mock('@/lib/notify', () => ({ notify: { error: toastErrorMock } }))
vi.mock('@/lib/cue', () => ({
  talkCues: { preload: vi.fn(), reset: vi.fn(), handle: vi.fn(() => false) },
}))
vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined })

import { parseIosCallEvent } from './ios-call'
import {
  OFF,
  currentTalk,
  handleNativeCallEvent,
  installTalkListeners,
  start,
  stop,
  syncNativeCallStatus,
} from './talk'
import type { Api } from '@/rpc/bindings/client'

function dummyApi(): Api {
  return new Proxy({} as Api, {
    get(_t, prop) {
      return () => Promise.reject(new Error(`unexpected RPC call on iOS: ${String(prop)}`))
    },
  })
}

beforeEach(() => {
  state.ios = true
  state.activeEngine = 'engine-pub-1'
  state.nativeListener = null
  invokeMock.mockReset()
  listenMock.mockClear()
  openTapMock.mockReset()
  speechUnlockMock.mockReset()
  speechReleaseMock.mockClear()
  speechStopMock.mockClear()
  speechSetTalkMock.mockClear()
  speechSetNativeCallActiveMock.mockClear()
  toastErrorMock.mockReset()
  exportSecretsMock.mockClear()
  handleNativeCallEvent({ kind: 'ended', reason: 'stopped' })
  speechSetNativeCallActiveMock.mockClear()
  toastErrorMock.mockReset()
})

describe('iOS CallKit-backed Talk routing', () => {
  test('start() routes to native call_start with active engine creds and never touches web audio', async () => {
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: 'talk-1',
      sessionId: 'sess-1',
      engineName: 'Mac Studio',
      state: 'listening',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })

    await start(dummyApi(), 'sess-1')

    expect(invokeMock).toHaveBeenCalledWith('call_start', {
      config: {
        relayUrl: 'wss://relay.theuth.io',
        engineId: 'engine-pub-1',
        engineName: 'Mac Studio',
        sessionId: 'sess-1',
        sampleRate: 16_000,
        devicePrivateB64: 'dev-priv-b64',
        deviceMlkemSeedB64: 'dev-kem-seed-b64',
        deviceMldsaSeedB64: 'dev-dsa-seed-b64',
        engineMlkemPubB64: 'kem-pub-b64',
        engineMldsaPubB64: 'dsa-pub-b64',
        cueMode: 'full',
        cueVolumeDb: 0,
      },
    })
    expect(openTapMock).not.toHaveBeenCalled()
    expect(speechUnlockMock).not.toHaveBeenCalled()
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().id).toBe('talk-1')
    expect(currentTalk().state).toBe('listening')
  })

  test('start() refuses local embedded engine ("This iPhone") with no web-audio fallback', async () => {
    state.activeEngine = 'local'
    await start(dummyApi(), 'sess-1')

    expect(invokeMock).not.toHaveBeenCalled()
    expect(openTapMock).not.toHaveBeenCalled()
    expect(currentTalk()).toEqual(OFF)
    expect(toastErrorMock).toHaveBeenCalledTimes(1)
  })

  test('stop() routes to native call_stop and resets store to OFF', async () => {
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: 'talk-1',
      sessionId: 'sess-1',
      engineName: 'Mac Studio',
      state: 'listening',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    await start(dummyApi(), 'sess-1')

    invokeMock.mockResolvedValueOnce(undefined)
    await stop(dummyApi())

    expect(invokeMock).toHaveBeenLastCalledWith('call_stop')
    expect(currentTalk()).toEqual(OFF)
  })

  test('native ios-call-event mirrors TalkEvents, Playing subtitles, and system End Call', () => {
    handleNativeCallEvent({ kind: 'connected', talkId: 'talk-9', sessionId: 'sess-9', state: 'listening' })
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().id).toBe('talk-9')

    handleNativeCallEvent({
      kind: 'talk_event',
      event: { type: 'Saying', id: 'talk-9', speech: 'sp-1', text: 'Hello from your Mac.' },
    })
    handleNativeCallEvent({ kind: 'playing', speech: 'sp-1', cut: false })
    expect(currentTalk().subs.agent).toBe('Hello from your Mac.')

    handleNativeCallEvent({
      kind: 'talk_event',
      event: { type: 'TalkState', id: 'talk-9', state: 'speaking' },
    })
    expect(currentTalk().state).toBe('speaking')
    expect(speechUnlockMock).not.toHaveBeenCalled()

    // User taps End Call on lock screen / Dynamic Island -> ends Talk UI silently (no error toast).
    handleNativeCallEvent({ kind: 'ended', reason: 'user_ended' })
    expect(currentTalk()).toEqual(OFF)
    expect(toastErrorMock).not.toHaveBeenCalled()
  })

  test('visibilitychange re-syncs active call state and subtitles on unlock, or clears if ended while locked', async () => {
    // 1. Call is active when unlocking -> restores orb state and subtitles.
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: 'talk-lock',
      sessionId: 'sess-lock',
      engineName: 'Mac Studio',
      state: 'speaking',
      muted: false,
      reconnecting: false,
      agentSubtitle: 'Still talking while locked.',
      userSubtitle: '',
    })
    await syncNativeCallStatus()
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().id).toBe('talk-lock')
    expect(currentTalk().session).toBe('sess-lock')
    expect(currentTalk().state).toBe('speaking')
    expect(currentTalk().subs.agent).toBe('Still talking while locked.')

    // 2. Call was ended from lock screen -> returning clears store to OFF.
    invokeMock.mockResolvedValueOnce({
      active: false,
      talkId: null,
      sessionId: null,
      engineName: null,
      state: 'idle',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    await syncNativeCallStatus()
    expect(currentTalk()).toEqual(OFF)
  })

  test('installTalkListeners wires native listener and visibilitychange re-sync on iOS', async () => {
    invokeMock.mockResolvedValue({
      active: false,
      talkId: null,
      sessionId: null,
      engineName: null,
      state: 'idle',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    const listeners: Record<string, () => void> = {}
    const fakeDoc = {
      visibilityState: 'visible',
      addEventListener: vi.fn((type: string, fn: () => void) => {
        listeners[type] = fn
      }),
      removeEventListener: vi.fn(),
    }
    vi.stubGlobal('document', fakeDoc)

    const off = installTalkListeners()
    expect(listenMock).toHaveBeenCalledWith('ios-call-event', expect.any(Function))
    expect(fakeDoc.addEventListener).toHaveBeenCalledWith('visibilitychange', expect.any(Function))

    // Simulate unlocking phone -> triggers call_status.
    invokeMock.mockClear()
    listeners.visibilitychange?.()
    expect(invokeMock).toHaveBeenCalledWith('call_status')

    off()
    expect(fakeDoc.removeEventListener).toHaveBeenCalledWith('visibilitychange', expect.any(Function))
    vi.unstubAllGlobals()
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined })
  })

  test('parseIosCallEvent validates payloads cleanly without casts', () => {
    expect(parseIosCallEvent({ kind: 'connected', talkId: 't1', sessionId: 's1', state: 'listening' })).toEqual({
      kind: 'connected',
      talkId: 't1',
      sessionId: 's1',
      state: 'listening',
    })
    expect(parseIosCallEvent({ kind: 'playing', speech: null, cut: true })).toEqual({
      kind: 'playing',
      speech: null,
      cut: true,
    })
    expect(parseIosCallEvent({ kind: 'audio_activated' })).toEqual({ kind: 'audio_activated' })
    expect(parseIosCallEvent({ kind: 'audio_deactivated' })).toEqual({ kind: 'audio_deactivated' })
    expect(parseIosCallEvent({ kind: 'unknown' })).toBeNull()
  })

  test('start() keeps phase="starting" when call_start returns connecting snapshot (talkId=null, state=idle) until connected arrives', async () => {
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: null,
      sessionId: 'sess-dial',
      engineName: 'Mac Studio',
      state: 'idle',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })

    await start(dummyApi(), 'sess-dial')

    // Still dialing: must NOT report phase='on' with state='idle' (which rendered "Tap the orb to speak" while toggle stopped the call).
    expect(currentTalk().phase).toBe('starting')
    expect(currentTalk().session).toBe('sess-dial')
    expect(speechSetNativeCallActiveMock).toHaveBeenCalledWith(true)

    // CallKit audio activation / deactivation / mute / hold / reconnect events MUST NOT end the call.
    handleNativeCallEvent({ kind: 'audio_activated' })
    expect(currentTalk().phase).toBe('starting')
    handleNativeCallEvent({ kind: 'connected', talkId: 'talk-dial', sessionId: 'sess-dial', state: 'listening' })
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().id).toBe('talk-dial')
    expect(currentTalk().state).toBe('listening')

    handleNativeCallEvent({ kind: 'audio_deactivated' })
    handleNativeCallEvent({ kind: 'audio_activated' })
    handleNativeCallEvent({ kind: 'mute_changed', muted: true })
    handleNativeCallEvent({ kind: 'hold_changed', held: true })
    handleNativeCallEvent({ kind: 'reconnecting', attempt: 1 })
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().id).toBe('talk-dial')

    // Only explicit end/hangup ends the call.
    handleNativeCallEvent({ kind: 'ended', reason: 'user_ended' })
    expect(currentTalk()).toEqual(OFF)
    expect(speechSetNativeCallActiveMock).toHaveBeenLastCalledWith(false)
  })

  test('visibilitychange / syncNativeCallStatus returning active=false while start() is in flight does not abort or drop the starting call', async () => {
    let resolveStart!: (v: unknown) => void
    const startPromise = new Promise((r) => {
      resolveStart = r
    })
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'call_start') return startPromise
      if (cmd === 'call_status') {
        return Promise.resolve({
          active: false,
          talkId: null,
          sessionId: null,
          engineName: null,
          state: 'idle',
          muted: false,
          reconnecting: false,
          agentSubtitle: '',
          userSubtitle: '',
        })
      }
      return Promise.resolve(undefined)
    })

    const starting = start(dummyApi(), 'sess-race')
    await Promise.resolve()
    await Promise.resolve()
    expect(currentTalk().phase).toBe('starting')

    // Simulate CallKit banner / system focus transition firing visibilitychange before call_start stores active call.
    await syncNativeCallStatus()
    expect(currentTalk().phase).toBe('starting')

    resolveStart({
      active: true,
      talkId: 'talk-race',
      sessionId: 'sess-race',
      engineName: 'Mac Studio',
      state: 'listening',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    await starting
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().id).toBe('talk-race')
  })

  test('native TalkFinished never touches WebView speech.ts audio session (release/setTalk)', async () => {
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: 'talk-fin',
      sessionId: 'sess-fin',
      engineName: 'Mac Studio',
      state: 'listening',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    await start(dummyApi(), 'sess-fin')

    handleNativeCallEvent({
      kind: 'talk_event',
      event: { type: 'TalkFinished', id: 'talk-fin', reason: { reason: 'stopped' } },
    })

    expect(currentTalk()).toEqual(OFF)
    expect(speechReleaseMock).not.toHaveBeenCalled()
    expect(speechSetTalkMock).not.toHaveBeenCalled()
    expect(speechSetNativeCallActiveMock).toHaveBeenLastCalledWith(false)
  })

  test('explicit stop() while exportIdentitySecrets is pending aborts start() without calling call_start', async () => {
    let resolveSecrets!: (v: { devicePrivateB64: string; deviceMlkemSeedB64: string; deviceMldsaSeedB64: string }) => void
    exportSecretsMock.mockImplementationOnce(
      () =>
        new Promise((r) => {
          resolveSecrets = r
        }),
    )
    invokeMock.mockResolvedValue(undefined)

    const starting = start(dummyApi(), 'sess-cancel')
    await Promise.resolve()
    expect(currentTalk().phase).toBe('starting')

    await stop(dummyApi())
    expect(currentTalk()).toEqual(OFF)

    resolveSecrets({
      devicePrivateB64: 'dev-priv-b64',
      deviceMlkemSeedB64: 'dev-kem-seed-b64',
      deviceMldsaSeedB64: 'dev-dsa-seed-b64',
    })
    await starting

    expect(invokeMock).not.toHaveBeenCalledWith('call_start', expect.anything())
    expect(currentTalk()).toEqual(OFF)
  })

  test('start() omits openWith from call_start config for standard calls and forwards it for Call me (needs_you)', async () => {
    // 1. Standard call (no openWith): call_start payload must NOT include openWith key.
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: 'talk-std',
      sessionId: 'sess-std',
      engineName: 'Mac Studio',
      state: 'listening',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    await start(dummyApi(), 'sess-std')
    const stdCall = invokeMock.mock.calls.find(([cmd]) => cmd === 'call_start')
    expect(stdCall).toBeDefined()
    const stdConfig = (stdCall![1] as { config: Record<string, unknown> }).config
    expect('openWith' in stdConfig).toBe(false)

    // End standard call cleanly.
    handleNativeCallEvent({ kind: 'ended', reason: 'stopped' })
    expect(currentTalk()).toEqual(OFF)

    // 2. Call-me call (with openWith): call_start payload forwards openWith { kind: 'needs_you', attention }.
    invokeMock.mockClear()
    invokeMock.mockResolvedValueOnce({
      active: true,
      talkId: 'talk-ny',
      sessionId: 'sess-ny',
      engineName: 'Mac Studio',
      state: 'speaking',
      muted: false,
      reconnecting: false,
      agentSubtitle: '',
      userSubtitle: '',
    })
    await start(dummyApi(), 'sess-ny', { openWith: { kind: 'needs_you', attention: 'attn-42' } })
    const nyCall = invokeMock.mock.calls.find(([cmd]) => cmd === 'call_start')
    expect(nyCall).toBeDefined()
    const nyConfig = (nyCall![1] as { config: Record<string, unknown> }).config
    expect(nyConfig.openWith).toEqual({ kind: 'needs_you', attention: 'attn-42' })
    expect(currentTalk().phase).toBe('on')
    expect(currentTalk().session).toBe('sess-ny')
  })
})
