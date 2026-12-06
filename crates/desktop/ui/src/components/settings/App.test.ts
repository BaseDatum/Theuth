import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type * as Tauri from '@/lib/tauri'
import { LOCAL, useEngines } from '@/link/engines'
import { useConnection } from '@/store/connection'
import { startUpdateListener, useUpdate } from '@/lib/update'

const notifyMock = vi.hoisted(() =>
  Object.assign(vi.fn(), {
    error: vi.fn(),
    message: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
  }),
)
const checkUpdateMock = vi.hoisted(() => vi.fn<() => Promise<string | null>>())
const installUpdateMock = vi.hoisted(() => vi.fn<() => Promise<void>>())
const listeners = vi.hoisted(() => new Map<string, Set<(payload: unknown) => void>>())

function emitEvent(event: string, payload?: unknown) {
  for (const cb of listeners.get(event) ?? []) cb(payload)
}

vi.mock('@/lib/notify', () => ({ notify: notifyMock }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('@/lib/platform', async (original) => ({
  ...(await original<typeof import('@/lib/platform')>()),
  isDesktop: () => true,
  isIos: () => false,
}))
vi.mock('@/components/onboarding/OnboardingHost', () => ({ useOnboardingHere: () => false }))
vi.mock('@tauri-apps/api/app', () => ({ getVersion: vi.fn(async () => '2.33.0') }))
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
    const handler = (payload: unknown) => cb({ payload })
    let set = listeners.get(event)
    if (!set) {
      set = new Set()
      listeners.set(event, set)
    }
    set.add(handler)
    return () => {
      set?.delete(handler)
    }
  }),
}))
vi.mock('@tauri-apps/plugin-autostart', () => ({
  isEnabled: vi.fn(async () => false),
  enable: vi.fn(async () => undefined),
  disable: vi.fn(async () => undefined),
}))
vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<typeof Tauri>()),
  isTauri: () => true,
  checkUpdate: () => checkUpdateMock(),
  installUpdate: () => installUpdateMock(),
}))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    update_status: vi.fn(async () => null),
    documents_status: vi.fn(async () => null),
  }),
}))

import { App } from './App'

function deferred<T>() {
  let resolve!: (v: T) => void
  let reject!: (e: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

const flush = () => new Promise<void>((r) => setTimeout(r, 0))

let root: Root | undefined

beforeEach(() => {
  vi.clearAllMocks()
  useEngines.setState({ active: LOCAL })
  useConnection.setState({ info: null })
  useUpdate.setState({ pending: null, checkState: { phase: 'idle' } })
  checkUpdateMock.mockResolvedValue(null)
  installUpdateMock.mockResolvedValue(undefined)
})

afterEach(async () => {
  await act(async () => {
    root?.unmount()
    await flush()
  })
  root = undefined
  document.body.innerHTML = ''
})

async function mountApp() {
  const div = document.createElement('div')
  document.body.append(div)
  root = createRoot(div)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(App)))
  })
  await act(flush)
  expect(document.body.textContent).toContain('theuth 2.33.0')
}

function appRow(): HTMLElement {
  const row = [...document.querySelectorAll<HTMLElement>('[data-settings-row]')].find((el) =>
    el.textContent?.includes('theuth 2.33.0'),
  )
  if (!row) throw new Error('App row not found')
  return row
}

function buttonByText(rootEl: Element, text: string): HTMLButtonElement | undefined {
  return [...rootEl.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === text)
}

function recheckButton(rootEl: Element): HTMLButtonElement | null {
  return rootEl.querySelector<HTMLButtonElement>('button[aria-label="Check for a newer update"]')
}

test('plain stage: shows spinner + Checking… and inline phases through Up to date (vX)', async () => {
  const pending = deferred<string | null>()
  checkUpdateMock.mockReturnValueOnce(pending.promise)
  await mountApp()

  const row = appRow()
  const btn = buttonByText(row, 'Check for updates')!
  expect(btn).toBeDefined()
  expect(recheckButton(row)).toBeNull()

  await act(async () => {
    btn.click()
    await flush()
  })

  // Button disabled with spinner + Checking…, inline status shows Checking for updates…
  const busyBtn = buttonByText(row, 'Checking…')!
  expect(busyBtn).toBeDefined()
  expect(busyBtn.disabled).toBe(true)
  expect(busyBtn.querySelector('svg')?.getAttribute('class')).toContain('animate-spin')
  expect(row.querySelector('[role="status"]')?.textContent).toContain('Checking for updates…')

  // Backend emits downloading phase (without total, then with progress)
  await act(async () => {
    useUpdate.setState({ checkState: { phase: 'downloading', version: '2.34.0', done: 0 } })
  })
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.34.0…')

  await act(async () => {
    useUpdate.setState({
      checkState: { phase: 'downloading', version: '2.34.0', done: 240_000_000, total: 572_000_000 },
    })
  })
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.34.0… 42% (240 / 572 MB)')

  // Resolves up to date
  await act(async () => {
    useUpdate.setState({ checkState: { phase: 'idle' } })
    pending.resolve(null)
    await pending.promise
    await flush()
  })

  expect(buttonByText(row, 'Check for updates')?.disabled).toBe(false)
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Up to date (v2.33.0)')
  expect(notifyMock.message).toHaveBeenCalledWith('Up to date (v2.33.0)')
})

test('plain stage: finding a new version transitions to ready stage with vY ready to install', async () => {
  checkUpdateMock.mockResolvedValueOnce('2.34.0')
  await mountApp()

  const row = appRow()
  await act(async () => {
    buttonByText(row, 'Check for updates')!.click()
    await flush()
  })

  expect(buttonByText(row, 'Install and restart')).toBeDefined()
  expect(recheckButton(row)).not.toBeNull()
  expect(row.querySelector('[role="status"]')?.textContent).toBe('v2.34.0 ready to install')
  expect(row.textContent).toContain('2.34.0 installs when you quit')
})

test('ready stage: re-check button spins, disables both buttons, and reports Up to date (vX) when unchanged', async () => {
  useUpdate.setState({ pending: '2.34.0' })
  const pending = deferred<string | null>()
  checkUpdateMock.mockReturnValueOnce(pending.promise)
  await mountApp()

  const row = appRow()
  const installBtn = buttonByText(row, 'Install and restart')!
  const checkBtn = recheckButton(row)!
  expect(installBtn).toBeDefined()
  expect(checkBtn).not.toBeNull()
  expect(checkBtn.getAttribute('data-variant')).toBe('outline')
  expect(checkBtn.querySelector('svg')?.getAttribute('class')).not.toContain('animate-spin')

  await act(async () => {
    checkBtn.click()
    await flush()
  })

  expect(installBtn.disabled).toBe(true)
  expect(checkBtn.disabled).toBe(true)
  expect(checkBtn.querySelector('svg')?.getAttribute('class')).toContain('animate-spin')
  expect(row.querySelector('[role="status"]')?.textContent).toContain('Checking for updates…')

  await act(async () => {
    pending.resolve('2.34.0')
    await pending.promise
    await flush()
  })

  expect(installBtn.disabled).toBe(false)
  expect(checkBtn.disabled).toBe(false)
  expect(checkBtn.querySelector('svg')?.getAttribute('class')).not.toContain('animate-spin')
  expect(useUpdate.getState().pending).toBe('2.34.0')
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Up to date (v2.34.0)')
})

test('ready stage: re-check finding a newer version updates staged version even if update-ready fired first', async () => {
  useUpdate.setState({ pending: '2.34.0' })
  const pending = deferred<string | null>()
  checkUpdateMock.mockReturnValueOnce(pending.promise)
  await mountApp()

  const row = appRow()
  await act(async () => {
    recheckButton(row)!.click()
    await flush()
  })

  // Rust emits downloading -> update-ready -> idle before check_update resolves.
  await act(async () => {
    useUpdate.setState({
      checkState: { phase: 'downloading', version: '2.35.0', done: 120_000_000, total: 500_000_000 },
    })
  })
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.35.0… 24% (120 / 500 MB)')

  await act(async () => {
    useUpdate.setState({ pending: '2.35.0', checkState: { phase: 'idle' } })
    pending.resolve('2.35.0')
    await pending.promise
    await flush()
  })

  expect(useUpdate.getState().pending).toBe('2.35.0')
  expect(row.textContent).toContain('2.35.0 installs when you quit')
  expect(row.querySelector('[role="status"]')?.textContent).toBe('v2.35.0 ready to install')
})

test('ready stage: check error shows inline error text and keeps staged update intact', async () => {
  useUpdate.setState({ pending: '2.34.0' })
  checkUpdateMock.mockRejectedValueOnce(new Error('network unreachable'))
  await mountApp()

  const row = appRow()
  await act(async () => {
    recheckButton(row)!.click()
    await flush()
  })

  expect(row.querySelector('[role="alert"]')?.textContent).toBe('network unreachable')
  expect(notifyMock.error).toHaveBeenCalledWith('network unreachable')
  expect(useUpdate.getState().pending).toBe('2.34.0')
  expect(buttonByText(row, 'Install and restart')?.disabled).toBe(false)
  expect(recheckButton(row)?.disabled).toBe(false)
})

test('ready stage: both buttons disable while restarting and re-enable on quit-cancel', async () => {
  useUpdate.setState({ pending: '2.34.0' })
  await mountApp()

  const row = appRow()
  await act(async () => {
    buttonByText(row, 'Install and restart')!.click()
    await flush()
  })

  expect(buttonByText(row, 'Restarting…')?.disabled).toBe(true)
  expect(recheckButton(row)!.disabled).toBe(true)

  await act(async () => {
    emitEvent('quit-cancel')
    await flush()
  })

  expect(buttonByText(row, 'Install and restart')?.disabled).toBe(false)
  expect(recheckButton(row)!.disabled).toBe(false)
})

test('startUpdateListener wires update-check-state and update-ready Tauri events into App', async () => {
  ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
  try {
    startUpdateListener()
    await mountApp()
    const row = appRow()

    await act(async () => {
      emitEvent('update-check-state', { phase: 'checking' })
    })
    expect(buttonByText(row, 'Checking…')?.disabled).toBe(true)
    expect(row.querySelector('[role="status"]')?.textContent).toContain('Checking for updates…')

    await act(async () => {
      emitEvent('update-check-state', { phase: 'downloading', version: '2.35.0', done: 0 })
    })
    expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.35.0…')

    await act(async () => {
      emitEvent('update-check-state', {
        phase: 'downloading',
        version: '2.35.0',
        done: 240_000_000,
        total: 572_000_000,
      })
    })
    expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.35.0… 42% (240 / 572 MB)')

    await act(async () => {
      emitEvent('update-ready', { version: '2.35.0' })
      emitEvent('update-check-state', { phase: 'idle' })
    })
    expect(useUpdate.getState().pending).toBe('2.35.0')
    expect(buttonByText(row, 'Install and restart')?.disabled).toBe(false)
    expect(recheckButton(row)?.disabled).toBe(false)
  } finally {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  }
})

test('downloading progress renders percentage and MB when total is known and plain text when unknown', async () => {
  await mountApp()
  const row = appRow()

  await act(async () => {
    useUpdate.setState({
      checkState: { phase: 'downloading', version: '2.40.1', done: 240_000_000, total: 572_000_000 },
    })
  })
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.40.1… 42% (240 / 572 MB)')

  await act(async () => {
    useUpdate.setState({
      checkState: { phase: 'downloading', version: '2.40.1', done: 12_000_000, total: null },
    })
  })
  expect(row.querySelector('[role="status"]')?.textContent).toBe('Downloading v2.40.1…')
})
