import { beforeEach, expect, test, vi } from 'vitest'
import { openPath } from './open-path'

const wire = vi.hoisted(() => ({ invoke: vi.fn(async () => undefined), opener: vi.fn(async () => undefined), desktop: true }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: wire.invoke }))
vi.mock('@tauri-apps/plugin-opener', () => ({ openPath: wire.opener }))
vi.mock('@/lib/platform', () => ({ isDesktop: () => wire.desktop }))

beforeEach(() => {
  vi.clearAllMocks()
})

test('the desktop shell opens a plugin directory through the guarded shell route', async () => {
  wire.desktop = true
  await openPath('/Users/sky/.theuth/plugins/nanolize')
  expect(wire.invoke).toHaveBeenCalledWith('open_path', { path: '/Users/sky/.theuth/plugins/nanolize' })
  expect(wire.opener).not.toHaveBeenCalled()
})

test('a mobile shell, which has no data-dir roots to check, keeps the opener plugin route', async () => {
  wire.desktop = false
  await openPath('/Users/sky/.theuth/plugins/nanolize')
  expect(wire.opener).toHaveBeenCalledWith('/Users/sky/.theuth/plugins/nanolize')
  expect(wire.invoke).not.toHaveBeenCalled()
})
