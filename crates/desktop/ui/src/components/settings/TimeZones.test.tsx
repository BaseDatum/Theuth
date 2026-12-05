import './test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test } from 'vitest'
import { getZones, setZones } from '@/lib/timezones'
import { TimeZones } from './TimeZones'

let unmount = () => {}
async function mount() {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(TimeZones)))
  unmount = () => {
    act(() => root.unmount())
    host.remove()
  }
}
const input = () => document.querySelector<HTMLInputElement>('input[aria-label="Add a time zone"]')!
const type = (value: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), value)
    input().dispatchEvent(new Event('input', { bubbles: true }))
  })
const key = (k: string) => act(async () => void input().dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })))
const removers = () => [...document.querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove "]')]
const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')]
const classes = (el: Element) => (el.getAttribute('class') ?? '').split(/\s+/)
const touch = (el: Element) => ['min-h-11', 'h-11', 'size-11'].some((t) => classes(el).includes(t))

beforeEach(() => {
  localStorage.clear()
  setZones(['UTC'])
})
afterEach(() => {
  unmount()
  unmount = () => {}
})

test('shows the stored zones as removable chips and the device-local copy line', async () => {
  setZones(['UTC', 'Europe/Paris'])
  await mount()
  expect(removers().map((b) => b.getAttribute('aria-label'))).toEqual(['Remove UTC', 'Remove Europe/Paris'])
  expect(document.body.textContent).toContain('Device-local time is always shown. Stored on this device for now.')
})

test('typing filters the IANA list; Enter adds the first match; a duplicate is ignored', async () => {
  await mount()
  await type('tokyo')
  expect(options().map((o) => o.textContent)).toEqual(['Asia/Tokyo'])
  await key('Enter')
  expect(getZones()).toEqual(['UTC', 'Asia/Tokyo'])
  expect(input().value).toBe('')
  await type('asia/tokyo')
  await key('Enter')
  expect(getZones()).toEqual(['UTC', 'Asia/Tokyo'])
  await type('utc')
  expect(options()).toHaveLength(0)
})

test('tapping a suggestion adds it', async () => {
  await mount()
  await type('chicago')
  await act(async () => options()[0]!.click())
  expect(getZones()).toEqual(['UTC', 'America/Chicago'])
})

test('Escape closes the list; Backspace in the empty input does nothing; Enter with no match does nothing', async () => {
  setZones(['UTC', 'Asia/Tokyo'])
  await mount()
  await type('paris')
  expect(options().length).toBeGreaterThan(0)
  await key('Escape')
  expect(options()).toHaveLength(0)
  await type('')
  await key('Backspace')
  expect(getZones()).toEqual(['UTC', 'Asia/Tokyo'])
  await type('zzzz')
  await key('Enter')
  expect(getZones()).toEqual(['UTC', 'Asia/Tokyo'])
})

test('the remove button removes its zone', async () => {
  setZones(['UTC', 'Europe/Paris'])
  await mount()
  await act(async () => removers()[1]!.click())
  expect(getZones()).toEqual(['UTC'])
  expect(removers()).toHaveLength(1)
})

test('at six zones the field stops adding', async () => {
  setZones(['UTC', 'Europe/Paris', 'America/Chicago', 'Asia/Tokyo', 'Asia/Kolkata', 'Australia/Sydney'])
  await mount()
  expect(input().disabled).toBe(true)
})

test('every interactive control is touch height', async () => {
  setZones(['UTC', 'Europe/Paris'])
  await mount()
  await type('par')
  const controls = [input(), ...removers(), ...options()]
  expect(controls.length).toBeGreaterThan(3)
  for (const c of controls) expect(touch(c), `${c.tagName} ${c.getAttribute('aria-label') ?? c.textContent}: ${c.className}`).toBe(true)
})
