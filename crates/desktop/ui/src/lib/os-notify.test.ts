import { afterEach, beforeEach, expect, test, vi } from 'vitest'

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
const mockIsVisible = vi.hoisted(() => vi.fn(async () => env.visible))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ isVisible: mockIsVisible }),
}))
vi.mock('@tauri-apps/plugin-notification', () => ({
  isPermissionGranted: mockIsPermissionGranted,
  requestPermission: mockRequestPermission,
  sendNotification: mockSendNotification,
}))
vi.mock('@/lib/tauri', () => ({
  isTauri: () => env.tauri,
}))
// Mock ONLY `container` so os-notify cannot accidentally route through `isMobile()`.
vi.mock('@/lib/platform', () => ({
  container: () => env.container,
}))

import { notifyIfHidden, primeNotifications } from './os-notify'

beforeEach(() => {
  env.tauri = true
  env.container = 'macos'
  env.focused = false
  env.visible = false
  env.granted = true
  env.requestResult = 'granted'
  vi.clearAllMocks()
  vi.stubGlobal('document', { hasFocus: () => env.focused })
})

afterEach(() => {
  vi.unstubAllGlobals()
})

test('desktop containers send local notification when hidden and skip when focused + visible', async () => {
  for (const c of ['macos', 'linux', 'windows'] as const) {
    env.container = c
    env.focused = false
    env.visible = false
    mockSendNotification.mockClear()

    await notifyIfHidden('theuth', 'Done')
    expect(mockSendNotification).toHaveBeenCalledWith({ title: 'theuth', body: 'Done' })

    mockSendNotification.mockClear()
    env.focused = true
    env.visible = true
    await notifyIfHidden('theuth', 'Done')
    expect(mockSendNotification).not.toHaveBeenCalled()
  }
})

test('ios and android containers raise nothing locally for any trigger', async () => {
  for (const c of ['ios', 'android'] as const) {
    env.container = c
    env.focused = false
    env.visible = false
    env.granted = false
    vi.clearAllMocks()

    await notifyIfHidden('theuth', 'Approval needed')
    await notifyIfHidden('theuth', 'Turn finished')
    await primeNotifications()

    expect(mockSendNotification).not.toHaveBeenCalled()
    expect(mockIsPermissionGranted).not.toHaveBeenCalled()
    expect(mockRequestPermission).not.toHaveBeenCalled()
  }
})

test('web container and non-Tauri runtime raise nothing locally', async () => {
  env.container = 'web'
  await notifyIfHidden('theuth', 'Done')
  await primeNotifications()
  expect(mockSendNotification).not.toHaveBeenCalled()
  expect(mockRequestPermission).not.toHaveBeenCalled()

  env.container = 'macos'
  env.tauri = false
  await notifyIfHidden('theuth', 'Done')
  await primeNotifications()
  expect(mockSendNotification).not.toHaveBeenCalled()
  expect(mockRequestPermission).not.toHaveBeenCalled()
})

test('primeNotifications primes permission on desktop when not yet granted and is a no-op once granted', async () => {
  env.container = 'macos'
  env.granted = false
  await primeNotifications()
  expect(mockIsPermissionGranted).toHaveBeenCalledTimes(1)
  expect(mockRequestPermission).toHaveBeenCalledTimes(1)

  vi.clearAllMocks()
  env.granted = true
  await primeNotifications()
  expect(mockIsPermissionGranted).toHaveBeenCalledTimes(1)
  expect(mockRequestPermission).not.toHaveBeenCalled()
})
