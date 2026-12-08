import './test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flush, setVisibility } from './link-test-kit'
import { useLinkWatch } from './useLinkWatch'

const INTERVAL = 20_000

function Probe({ watch, active }: { watch: (w: boolean) => Promise<unknown>; active: boolean }) {
  useLinkWatch(watch, active)
  return null
}

let host: HTMLDivElement
let root: ReturnType<typeof createRoot>
let mounted: boolean
const calls = (watch: { mock: { calls: unknown[][] } }) => watch.mock.calls.map((c) => c[0])

async function render(watch: (w: boolean) => Promise<unknown>, active: boolean) {
  await act(async () => root.render(createElement(Probe, { watch, active })))
}
async function unmount() {
  if (!mounted) return
  mounted = false
  await act(async () => root.unmount())
}
const tick = (ms: number) => act(async () => void vi.advanceTimersByTime(ms))

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  mounted = true
})
afterEach(async () => {
  await unmount()
  host.remove()
  vi.useRealTimers()
})

describe('useLinkWatch', () => {
  it('sends nothing while inactive', async () => {
    const watch = vi.fn(async () => null)
    await render(watch, false)
    await tick(5 * INTERVAL)
    expect(watch).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('renews at once when it becomes active, then every 20 s', async () => {
    const watch = vi.fn(async () => null)
    await render(watch, true)
    expect(calls(watch)).toEqual([true])
    await tick(INTERVAL - 1)
    expect(calls(watch)).toEqual([true])
    await tick(1)
    expect(calls(watch)).toEqual([true, true])
    await tick(2 * INTERVAL)
    expect(calls(watch)).toEqual([true, true, true, true])
  })

  it('releases once on unmount and leaves no timer, no listener', async () => {
    const watch = vi.fn(async () => null)
    await render(watch, true)
    await unmount()
    expect(calls(watch)).toEqual([true, false])
    expect(vi.getTimerCount()).toBe(0)
    await tick(3 * INTERVAL)
    await setVisibility('visible')
    await setVisibility('hidden')
    expect(calls(watch)).toEqual([true, false])
  })

  it('releases once when active turns false, and renews again when it turns true', async () => {
    const watch = vi.fn(async () => null)
    await render(watch, true)
    await render(watch, false)
    expect(calls(watch)).toEqual([true, false])
    expect(vi.getTimerCount()).toBe(0)
    await render(watch, true)
    expect(calls(watch)).toEqual([true, false, true])
    expect(vi.getTimerCount()).toBe(1)
  })

  it('re-rendering with a new watch function neither renews nor restarts, and the latest function is used', async () => {
    const first = vi.fn(async () => null)
    const second = vi.fn(async () => null)
    await render(first, true)
    await render(second, true)
    expect(calls(first)).toEqual([true])
    expect(second).not.toHaveBeenCalled()
    await tick(INTERVAL)
    expect(calls(first)).toEqual([true])
    expect(calls(second)).toEqual([true])
  })

  it('hidden releases once and stops the interval; visible again renews at once and resumes the cadence', async () => {
    const watch = vi.fn(async () => null)
    await render(watch, true)
    await setVisibility('hidden')
    expect(calls(watch)).toEqual([true, false])
    expect(vi.getTimerCount()).toBe(0)
    await tick(3 * INTERVAL)
    await setVisibility('hidden')
    expect(calls(watch)).toEqual([true, false])
    await setVisibility('visible')
    expect(calls(watch)).toEqual([true, false, true])
    expect(vi.getTimerCount()).toBe(1)
    await tick(INTERVAL)
    expect(calls(watch)).toEqual([true, false, true, true])
  })

  it('mounting while hidden sends nothing until visible', async () => {
    await setVisibility('hidden')
    const watch = vi.fn(async () => null)
    await render(watch, true)
    await tick(2 * INTERVAL)
    expect(watch).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
    await setVisibility('visible')
    expect(calls(watch)).toEqual([true])
  })

  it('unmounting while hidden does not release twice and does not throw', async () => {
    const watch = vi.fn(async () => null)
    await render(watch, true)
    await setVisibility('hidden')
    await expect(unmount()).resolves.toBeUndefined()
    expect(calls(watch)).toEqual([true, false])
    expect(vi.getTimerCount()).toBe(0)
  })

  it('swallows a rejecting or throwing watch call and keeps renewing', async () => {
    const unhandled = vi.fn()
    process.on('unhandledRejection', unhandled)
    try {
      let n = 0
      const watch = vi.fn((_w: boolean): Promise<unknown> => {
        n += 1
        if (n === 1) return Promise.reject(new Error('engine away'))
        throw new Error('sync boom')
      })
      await render(watch, true)
      await flush()
      await tick(INTERVAL)
      await flush()
      expect(calls(watch)).toEqual([true, true])
      await unmount()
      await flush()
      expect(calls(watch)).toEqual([true, true, false])
      expect(unhandled).not.toHaveBeenCalled()
    } finally {
      process.off('unhandledRejection', unhandled)
    }
  })
})
