// 155 §7.6 / §11: desktop OS notifications fire ONLY for alert-bearing attention items — one notification per
// `alert.id`, none for the session in view, never for items without `alert`, and never on mobile containers.
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'

const env = vi.hoisted(() => ({
  container: 'macos' as 'macos' | 'linux' | 'windows' | 'ios' | 'android' | 'web',
}))

const mockSendNotification = vi.hoisted(() => vi.fn())
const mockIsPermissionGranted = vi.hoisted(() => vi.fn(async () => true))
const mockRequestPermission = vi.hoisted(() => vi.fn(async () => 'granted' as NotificationPermission))
const mockIsVisible = vi.hoisted(() => vi.fn(async () => false))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ isVisible: mockIsVisible }),
}))
vi.mock('@tauri-apps/plugin-notification', () => ({
  isPermissionGranted: mockIsPermissionGranted,
  requestPermission: mockRequestPermission,
  sendNotification: mockSendNotification,
}))
vi.mock('@/lib/tauri', () => ({
  isTauri: () => true,
}))
vi.mock('@/lib/platform', () => ({
  container: () => env.container,
}))

import { AlertNotifier } from './alerts'
import { notifyIfHidden } from './os-notify'

beforeEach(() => {
  env.container = 'macos'
  vi.clearAllMocks()
  vi.stubGlobal('document', { hasFocus: () => false })
})

afterEach(() => {
  vi.unstubAllGlobals()
})

const item = (id: string, over: Partial<AttentionItem> = {}): AttentionItem =>
  ({ id, kind: 'ask', title: id, detail: null, at_ms: 1, task: null, agent: null, session: 's1', approval: null, decision: null, packet: null, ask: null, turn: null, priority: null, rank: 5, alert: null, ...over }) as AttentionItem
const alert = (id: string, why = 'why', cls: 'needs_you' | 'finished' = 'needs_you') => ({ id, class: cls, why, at_ms: 1 })

test('one notification per alert.id across refetches; a new episode (new id) notifies again; the body is `why`', () => {
  const notify = vi.fn()
  const n = new AlertNotifier(notify, () => false)
  n.list([
    item('ask:a', { title: 'omp asks: which?', alert: alert('ask:a@1', 'a session asked you a question') }),
    item('show:c'),
  ])
  n.list([item('ask:a', { alert: alert('ask:a@1') })])
  expect(notify.mock.calls).toEqual([['omp asks: which?', 'a session asked you a question']])
  n.list([item('ask:a', { alert: alert('ask:a@9') })])
  expect(notify).toHaveBeenCalledTimes(2)
})

test('none for the session in view: the alert is marked seen and not posted; a sessionless item always posts', () => {
  const notify = vi.fn()
  const n = new AlertNotifier(notify, (s) => s === 's1')
  n.list([item('ask:a', { alert: alert('ask:a@1') }), item('hire:amy', { session: null, alert: alert('hire:amy@1') })])
  expect(notify.mock.calls).toEqual([['hire:amy', 'why']])
  n.list([item('ask:a', { alert: alert('ask:a@1') })])
  expect(notify).toHaveBeenCalledTimes(1)
})

test('only alert-bearing attention items notify (including approvals and finished turns); items without alert never notify, and no legacy path exists', () => {
  const notify = vi.fn()
  const n = new AlertNotifier(notify, () => false)
  expect('legacy' in n).toBe(false)

  const noAlertKey = item('approval:1', { kind: 'approval' })
  delete (noAlertKey as Partial<AttentionItem>).alert
  n.list([
    noAlertKey,
    item('approval:2', { kind: 'approval', alert: null }),
    item('finished:s1:1', { kind: 'finished', alert: null }),
    item('show:1', { kind: 'show', alert: null }),
  ])
  expect(notify).not.toHaveBeenCalled()

  n.list([
    item('approval:3', { kind: 'approval', title: 'shell', alert: alert('approval:3@1', 'waiting for allow / deny on `shell`', 'needs_you') }),
    item('finished:s2:1', { kind: 'finished', session: 's2', title: 'Build fix', alert: alert('finished:s2:1@1', 'Done', 'finished') }),
  ])
  expect(notify.mock.calls).toEqual([
    ['shell', 'waiting for allow / deny on `shell`'],
    ['Build fix', 'Done'],
  ])
})

test('AlertNotifier wired to notifyIfHidden notifies on desktop and raises nothing on ios/android', async () => {
  for (const c of ['ios', 'android'] as const) {
    env.container = c
    mockSendNotification.mockClear()
    const n = new AlertNotifier((title, body) => void notifyIfHidden(title, body), () => false)
    n.list([
      item('approval:1', { kind: 'approval', title: 'Approve shell', alert: alert('approval:1@1', 'waiting for allow / deny') }),
      item('finished:s1:1', { kind: 'finished', title: 'Chat done', alert: alert('finished:s1:1@1', 'Finished', 'finished') }),
    ])
    await Promise.resolve()
    expect(mockSendNotification).not.toHaveBeenCalled()
  }

  env.container = 'macos'
  const desktop = new AlertNotifier((title, body) => void notifyIfHidden(title, body), () => false)
  desktop.list([item('approval:1', { kind: 'approval', title: 'Approve shell', alert: alert('approval:1@1', 'waiting for allow / deny') })])
  await vi.waitFor(() => expect(mockSendNotification).toHaveBeenCalledWith({ title: 'Approve shell', body: 'waiting for allow / deny' }))
})
