import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL, useEngines } from '@/link/engines'
import { usePush } from '@/lib/push'

const env = vi.hoisted(() => ({
  tauri: true,
  container: 'macos' as 'macos' | 'linux' | 'windows' | 'ios' | 'android' | 'web',
  focused: false,
  visible: false,
  granted: true,
  requestResult: 'granted' as NotificationPermission,
}))

const mockSendNotification = vi.hoisted(() => vi.fn())
const mockIsPermissionGranted = vi.hoisted(() => vi.fn(async () => env.granted))
const mockRequestPermission = vi.hoisted(() => vi.fn(async () => env.requestResult))
const mockCreateChannel = vi.hoisted(() => vi.fn(async () => undefined))
const mockIsVisible = vi.hoisted(() => vi.fn(async () => env.visible))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ isVisible: mockIsVisible }),
}))
vi.mock('@tauri-apps/plugin-notification', () => ({
  Importance: { None: 0, Min: 1, Low: 2, Default: 3, High: 4 },
  createChannel: mockCreateChannel,
  isPermissionGranted: mockIsPermissionGranted,
  requestPermission: mockRequestPermission,
  sendNotification: mockSendNotification,
}))
vi.mock('@/lib/tauri', () => ({
  isTauri: () => env.tauri,
}))
vi.mock('@/lib/platform', () => ({
  container: () => env.container,
  isAndroid: () => env.container === 'android',
  isIos: () => env.container === 'ios',
  isMobile: () => env.container === 'ios' || env.container === 'android',
  isDesktop: () => env.container === 'macos' || env.container === 'linux' || env.container === 'windows',
  isIpad: () => false,
}))

import { notifyIfHidden, primeNotifications } from './os-notify'

const REG = { family: 1 as const, token: 'aa'.repeat(32), app: 'io.theuth.ios', sandbox: true }

beforeEach(() => {
  env.tauri = true
  env.container = 'macos'
  env.focused = false
  env.visible = false
  env.granted = true
  env.requestResult = 'granted'
  vi.clearAllMocks()
  vi.stubGlobal('document', { hasFocus: () => env.focused })
  useEngines.setState({ active: LOCAL })
  usePush.setState({ reg: undefined, off: false, states: {}, hashes: {} })
})

afterEach(() => {
  vi.unstubAllGlobals()
})

test('desktop sends local notification when hidden and skips when focused + visible', async () => {
  await notifyIfHidden('theuth', 'Done')
  expect(mockSendNotification).toHaveBeenCalledWith({ title: 'theuth', body: 'Done' })

  mockSendNotification.mockClear()
  env.focused = true
  env.visible = true
  await notifyIfHidden('theuth', 'Done')
  expect(mockSendNotification).not.toHaveBeenCalled()
})

test('mobile suppresses local notifyIfHidden ONLY for active remote engine with enabled && relay_push and active reg', async () => {
  env.container = 'ios'
  usePush.setState({
    reg: REG,
    off: false,
    states: {
      'eng-push': { enabled: true, relay_push: true },
      'eng-disabled': { enabled: false, relay_push: true },
      'eng-no-relay': { enabled: true, relay_push: false },
      'eng-old': 'unsupported',
    },
    hashes: {},
  })

  // Active remote engine with enabled === true and relay_push === true -> suppressed (no duplicate banner).
  useEngines.setState({ active: 'eng-push' })
  await notifyIfHidden('theuth', 'Response ready')
  expect(mockSendNotification).not.toHaveBeenCalled()

  // Remote engine with push disabled on the engine (enabled: false) keeps local fallback.
  useEngines.setState({ active: 'eng-disabled' })
  await notifyIfHidden('theuth', 'Engine push disabled')
  expect(mockSendNotification).toHaveBeenCalledTimes(1)

  // iOS LOCAL keeps local notifications even while remote push is registered!
  useEngines.setState({ active: LOCAL })
  await notifyIfHidden('theuth', 'Local turn done')
  expect(mockSendNotification).toHaveBeenCalledTimes(2)

  // Remote engine whose relay lacks push support keeps local fallback.
  useEngines.setState({ active: 'eng-no-relay' })
  await notifyIfHidden('theuth', 'Fallback 1')
  expect(mockSendNotification).toHaveBeenCalledTimes(3)

  // Old remote engine ('unsupported') keeps local fallback.
  useEngines.setState({ active: 'eng-old' })
  await notifyIfHidden('theuth', 'Fallback 2')
  expect(mockSendNotification).toHaveBeenCalledTimes(4)

  // Push turned off on device -> keeps local fallback.
  useEngines.setState({ active: 'eng-push' })
  usePush.setState({ off: true })
  await notifyIfHidden('theuth', 'Fallback 3')
  expect(mockSendNotification).toHaveBeenCalledTimes(5)

  // No platform token (reg: null) -> keeps local fallback.
  usePush.setState({ off: false, reg: null })
  await notifyIfHidden('theuth', 'Fallback 4')
  expect(mockSendNotification).toHaveBeenCalledTimes(6)
})

test('primeNotifications is a no-op on desktop, prompts on iOS, and prompts + creates channels on Android', async () => {
  env.granted = false

  // Desktop: no-op.
  env.container = 'macos'
  await primeNotifications()
  expect(mockRequestPermission).not.toHaveBeenCalled()
  expect(mockCreateChannel).not.toHaveBeenCalled()

  // iOS: prompts when not granted, no Android channels.
  env.container = 'ios'
  await primeNotifications()
  expect(mockRequestPermission).toHaveBeenCalledTimes(1)
  expect(mockCreateChannel).not.toHaveBeenCalled()

  // Android: prompts when not granted AND creates needs_you + turns channels.
  vi.clearAllMocks()
  env.container = 'android'
  await primeNotifications()
  expect(mockRequestPermission).toHaveBeenCalledTimes(1)
  expect(mockCreateChannel).toHaveBeenCalledTimes(2)
  expect(mockCreateChannel).toHaveBeenCalledWith({ id: 'needs_you', name: 'Needs you', importance: 4 })
  expect(mockCreateChannel).toHaveBeenCalledWith({ id: 'turns', name: 'Finished', importance: 3 })

  // Android with permission already granted still creates channels idempotently without re-prompting.
  vi.clearAllMocks()
  env.granted = true
  await primeNotifications()
  expect(mockRequestPermission).not.toHaveBeenCalled()
  expect(mockCreateChannel).toHaveBeenCalledTimes(2)
})
