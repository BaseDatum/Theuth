import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { CopyButton } from './copy-button'

const notify = vi.hoisted(() => ({ message: vi.fn(), error: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify }))

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.clearAllMocks()
  document.body.innerHTML = ''
})

async function mount(el: ReturnType<typeof h>) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(el))
  const button = () => host.querySelector<HTMLButtonElement>('button')!
  return { root, button }
}

test('renders CopyButton with defaults and writes raw text to the clipboard, toggling copied state for 2s', async () => {
  vi.useFakeTimers()
  const writeText = vi.fn().mockResolvedValue(undefined)
  vi.stubGlobal('navigator', { clipboard: { writeText } })

  const raw = '#| keep: header\n$ echo hi\n\n'
  const { root, button } = await mount(h(CopyButton, { text: raw, className: 'extra' }))

  expect(button().type).toBe('button')
  expect(button().getAttribute('aria-label')).toBe('Copy code')
  expect(button().getAttribute('title')).toBe('Copy')
  expect(button().className).toContain('extra')
  expect(button().hasAttribute('data-copied')).toBe(false)

  await act(async () => {
    button().click()
    await Promise.resolve()
  })

  expect(writeText).toHaveBeenCalledWith(raw)
  expect(notify.message).toHaveBeenCalledWith('Copied')
  expect(button().hasAttribute('data-copied')).toBe(true)

  await act(async () => {
    vi.advanceTimersByTime(1999)
  })
  expect(button().hasAttribute('data-copied')).toBe(true)

  await act(async () => {
    vi.advanceTimersByTime(1)
  })
  expect(button().hasAttribute('data-copied')).toBe(false)

  await act(async () => root.unmount())
})

test('reads current text from a getter at click time and forwards custom label and onMouseDown', async () => {
  const writeText = vi.fn().mockResolvedValue(undefined)
  vi.stubGlobal('navigator', { clipboard: { writeText } })

  let current = 'initial'
  const onMouseDown = vi.fn((e: MouseEvent) => e.preventDefault())
  const { root, button } = await mount(h(CopyButton, { text: () => current, label: 'Copy snippet', onMouseDown: onMouseDown as never }))

  expect(button().getAttribute('aria-label')).toBe('Copy snippet')

  current = 'updated after edit'
  await act(async () => {
    const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true })
    button().dispatchEvent(down)
    expect(down.defaultPrevented).toBe(true)
    button().click()
    await Promise.resolve()
  })

  expect(onMouseDown).toHaveBeenCalledTimes(1)
  expect(writeText).toHaveBeenCalledWith('updated after edit')

  await act(async () => root.unmount())
})

test('stays uncopied when clipboard write fails', async () => {
  const writeText = vi.fn().mockRejectedValue(new Error('denied'))
  vi.stubGlobal('navigator', { clipboard: { writeText } })

  const { root, button } = await mount(h(CopyButton, { text: 'secret' }))

  await act(async () => {
    button().click()
    await Promise.resolve()
  })

  expect(notify.error).toHaveBeenCalledWith('Copy failed')
  expect(button().hasAttribute('data-copied')).toBe(false)

  await act(async () => root.unmount())
})
