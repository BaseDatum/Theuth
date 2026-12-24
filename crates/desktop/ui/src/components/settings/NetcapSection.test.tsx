import './test-dom'
import { type ReactNode, act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { DBIP_ATTRIBUTION, type NetcapHelperStatus, NetcapSection } from './NetcapSection'

const roots: (() => Promise<void>)[] = []
const realTimeout = setTimeout
const tick = () => new Promise<void>((r) => realTimeout(r, 0))
const run = (fn: () => unknown) =>
  act(async () => {
    await fn()
    await tick()
  })
const settle = () => run(() => undefined)

async function mount(el: ReactNode) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await run(() => root.render(el))
  const unmount = () => run(() => root.unmount())
  roots.push(unmount)
  return { host, unmount }
}

const findButton = (label: string) =>
  [...document.body.querySelectorAll('button')].find((b) => b.textContent?.trim() === label)

function mockInvoke(fn: (cmd: string) => Promise<unknown>) {
  const spy = vi.fn(fn)
  const invokeOverride = <T,>(cmd: string): Promise<T> => spy(cmd) as Promise<T>
  return { spy, invokeOverride }
}

afterEach(async () => {
  for (const unmount of roots.splice(0)) await unmount()
  document.body.innerHTML = ''
  vi.clearAllMocks()
})

const makeStatus = (over: Partial<NetcapHelperStatus> = {}): NetcapHelperStatus => ({
  state: 'not_installed',
  os: 'macos',
  can_install: true,
  detail: 'Enable the opt-in background helper.',
  attribution: DBIP_ATTRIBUTION,
  ...over,
})

test('not_installed shows Enable packet capture, invokes netcap_helper_install, and renders DB-IP attribution', async () => {
  const { spy, invokeOverride } = mockInvoke(async (cmd) => {
    if (cmd === 'netcap_helper_status') return makeStatus({ state: 'not_installed' })
    if (cmd === 'netcap_helper_install') {
      return makeStatus({
        state: 'requires_approval',
        detail: 'Approve the packet capture helper in System Settings.',
      })
    }
    throw new Error(`unexpected command ${cmd}`)
  })

  await mount(<NetcapSection invokeOverride={invokeOverride} />)
  await settle()

  expect(document.body.textContent).toContain('Network capture')
  expect(document.body.textContent).toContain('Packet capture helper')
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)

  const installBtn = findButton('Enable packet capture')
  expect(installBtn).toBeDefined()
  expect(findButton('Open Login Items')).toBeUndefined()
  expect(findButton('Remove helper')).toBeUndefined()

  await run(() => installBtn!.click())
  await settle()

  expect(spy).toHaveBeenCalledWith('netcap_helper_install')
  expect(findButton('Open Login Items')).toBeDefined()
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)
})

test('requires_approval shows Open Login Items and invokes netcap_open_login_items', async () => {
  const { spy, invokeOverride } = mockInvoke(async (cmd) => {
    if (cmd === 'netcap_helper_status') {
      return makeStatus({
        state: 'requires_approval',
        detail: 'Approve in System Settings -> Login Items.',
      })
    }
    if (cmd === 'netcap_open_login_items') return undefined
    throw new Error(`unexpected command ${cmd}`)
  })

  await mount(<NetcapSection invokeOverride={invokeOverride} />)
  await settle()

  const approvalBtn = findButton('Open Login Items')
  expect(approvalBtn).toBeDefined()
  expect(findButton('Enable packet capture')).toBeUndefined()
  expect(findButton('Remove helper')).toBeUndefined()
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)

  await run(() => approvalBtn!.click())
  await settle()

  expect(spy).toHaveBeenCalledWith('netcap_open_login_items')
})

test('running shows Remove helper and invokes netcap_helper_uninstall', async () => {
  const { spy, invokeOverride } = mockInvoke(async (cmd) => {
    if (cmd === 'netcap_helper_status') {
      return makeStatus({ state: 'running', detail: 'Packet capture helper is running.' })
    }
    if (cmd === 'netcap_helper_uninstall') {
      return makeStatus({ state: 'not_installed', detail: 'Helper removed.' })
    }
    throw new Error(`unexpected command ${cmd}`)
  })

  await mount(<NetcapSection invokeOverride={invokeOverride} />)
  await settle()

  const removeBtn = findButton('Remove helper')
  expect(removeBtn).toBeDefined()
  expect(findButton('Enable packet capture')).toBeUndefined()
  expect(findButton('Open Login Items')).toBeUndefined()
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)

  await run(() => removeBtn!.click())
  await settle()

  expect(spy).toHaveBeenCalledWith('netcap_helper_uninstall')
  expect(findButton('Enable packet capture')).toBeDefined()
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)
})

test('enabled and outdated states show Remove helper and DB-IP attribution', async () => {
  for (const state of ['enabled', 'outdated'] as const) {
    const { invokeOverride } = mockInvoke(async () => makeStatus({ state, detail: `State is ${state}` }))
    const { unmount } = await mount(<NetcapSection invokeOverride={invokeOverride} />)
    await settle()

    expect(findButton('Remove helper')).toBeDefined()
    expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)
    await unmount()
  }
})

test('unavailable renders clean fallback without install button and keeps DB-IP attribution', async () => {
  const { invokeOverride } = mockInvoke(async () =>
    makeStatus({
      state: 'unavailable',
      can_install: false,
      detail: 'Packet capture helper requires the signed macOS app bundle.',
    }),
  )

  await mount(<NetcapSection invokeOverride={invokeOverride} />)
  await settle()

  expect(document.body.textContent).toContain('Packet capture helper requires the signed macOS app bundle.')
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)
  expect(findButton('Enable packet capture')).toBeUndefined()
  expect(findButton('Open Login Items')).toBeUndefined()
  expect(findButton('Remove helper')).toBeUndefined()
})

test('non-Tauri web environment falls back gracefully without throwing', async () => {
  await mount(<NetcapSection />)
  await settle()

  expect(document.body.textContent).toContain('Network capture')
  expect(document.body.textContent).toContain('Packet capture helper')
  expect(document.body.textContent).toContain('Packet capture helper is managed in the desktop app.')
  expect(document.body.textContent).toContain(DBIP_ATTRIBUTION)
  expect(findButton('Enable packet capture')).toBeUndefined()
  expect(findButton('Open Login Items')).toBeUndefined()
  expect(findButton('Remove helper')).toBeUndefined()
})
