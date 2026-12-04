import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { SETTLE_MS } from '@/lib/viewport'
import { PasswordInput } from './password-input'

let root: Root | undefined

afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  vi.useRealTimers()
  vi.clearAllMocks()
  document.body.innerHTML = ''
  Reflect.deleteProperty(window, 'visualViewport')
})

async function mount(el: ReturnType<typeof h>) {
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(el))
  const input = () => host.querySelector<HTMLInputElement>('input')!
  const toggle = () => host.querySelector<HTMLButtonElement>('button')!
  return { host, input, toggle }
}

test('PasswordInput toggles password visibility, accessible label, and keeps autoComplete + >=40px touch target', async () => {
  const { input, toggle } = await mount(
    h(PasswordInput, {
      'aria-label': 'Master password',
      autoComplete: 'current-password',
      defaultValue: 'correct-horse-battery',
    }),
  )

  expect(input().type).toBe('password')
  expect(input().getAttribute('autocomplete')).toBe('current-password')
  expect(toggle().type).toBe('button')
  expect(toggle().getAttribute('aria-label')).toBe('Show password')
  expect(toggle().getAttribute('aria-pressed')).toBe('false')
  expect(toggle().className).toContain('min-h-10')
  expect(toggle().className).toContain('min-w-10')

  await act(async () => {
    toggle().click()
  })
  expect(input().type).toBe('text')
  expect(input().value).toBe('correct-horse-battery')
  expect(toggle().getAttribute('aria-label')).toBe('Hide password')
  expect(toggle().getAttribute('aria-pressed')).toBe('true')

  await act(async () => {
    toggle().click()
  })
  expect(input().type).toBe('password')
  expect(toggle().getAttribute('aria-label')).toBe('Show password')
  expect(toggle().getAttribute('aria-pressed')).toBe('false')
})

test('PasswordInput reveal toggle cancels pointerdown/mousedown and preserves focus on the input', async () => {
  const { input, toggle } = await mount(h(PasswordInput, { 'aria-label': 'Master password' }))

  await act(async () => {
    input().focus()
  })
  expect(document.activeElement).toBe(input())

  const pd = new Event('pointerdown', { bubbles: true, cancelable: true })
  const md = new MouseEvent('mousedown', { bubbles: true, cancelable: true })
  await act(async () => {
    toggle().dispatchEvent(pd)
    toggle().dispatchEvent(md)
    toggle().click()
  })

  expect(pd.defaultPrevented).toBe(true)
  expect(md.defaultPrevented).toBe(true)
  expect(document.activeElement).toBe(input())
  expect(input().type).toBe('text')
})

test('PasswordInput scrolls the focused input into view on focus and visualViewport resize', async () => {
  vi.useFakeTimers()
  const viewport = document.createElement('div')
  Object.defineProperty(window, 'visualViewport', { value: viewport, configurable: true })

  const { input } = await mount(h(PasswordInput, { 'aria-label': 'Master password' }))
  const scrollIntoView = vi.fn()
  input().scrollIntoView = scrollIntoView

  await act(async () => {
    input().focus()
    input().dispatchEvent(new FocusEvent('focus', { bubbles: true }))
  })
  await act(async () => {
    vi.advanceTimersByTime(SETTLE_MS + 20)
  })
  expect(scrollIntoView).toHaveBeenCalledWith({ block: 'center', inline: 'nearest' })

  const callsBeforeResize = scrollIntoView.mock.calls.length
  await act(async () => {
    viewport.dispatchEvent(new Event('resize'))
    vi.advanceTimersByTime(SETTLE_MS + 20)
  })
  expect(scrollIntoView.mock.calls.length).toBeGreaterThan(callsBeforeResize)

  const callsBeforeBlur = scrollIntoView.mock.calls.length
  await act(async () => {
    input().blur()
    input().dispatchEvent(new FocusEvent('blur', { bubbles: true }))
    viewport.dispatchEvent(new Event('resize'))
    vi.advanceTimersByTime(SETTLE_MS + 20)
  })
  expect(scrollIntoView.mock.calls.length).toBe(callsBeforeBlur)
})
