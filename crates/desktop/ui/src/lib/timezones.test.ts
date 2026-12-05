import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { MAX_ZONES, deviceZone, getZones, setZones, subscribeZones } from './timezones'

const KEY = 'theuth.timezones'
beforeEach(() => localStorage.clear())
afterEach(() => vi.restoreAllMocks())

test('default is UTC', () => {
  expect(getZones()).toEqual(['UTC'])
})

test('set / get round-trips through localStorage', () => {
  setZones(['Europe/Paris', 'America/Chicago'])
  expect(getZones()).toEqual(['Europe/Paris', 'America/Chicago'])
  expect(JSON.parse(localStorage.getItem(KEY)!)).toEqual(['Europe/Paris', 'America/Chicago'])
})

test('the snapshot is referentially stable until the stored value changes', () => {
  setZones(['Asia/Tokyo'])
  expect(getZones()).toBe(getZones())
})

test('invalid and duplicate stored entries are dropped; an emptied list stays empty', () => {
  localStorage.setItem(KEY, JSON.stringify(['Europe/Paris', 'Mars/Olympus', 42, 'Europe/Paris', 'UTC']))
  expect(getZones()).toEqual(['Europe/Paris', 'UTC'])
  localStorage.setItem(KEY, '[]')
  expect(getZones()).toEqual([])
  localStorage.setItem(KEY, '{not json')
  expect(getZones()).toEqual(['UTC'])
})

test('setZones validates, dedupes and caps at six', () => {
  setZones(['UTC', 'Nope/Zone', 'UTC', 'Europe/Paris', 'America/Chicago', 'Asia/Tokyo', 'Asia/Kolkata', 'Australia/Sydney', 'Europe/London'])
  expect(MAX_ZONES).toBe(6)
  expect(getZones()).toEqual(['UTC', 'Europe/Paris', 'America/Chicago', 'Asia/Tokyo', 'Asia/Kolkata', 'Australia/Sydney'])
})

test('subscribers hear same-window changes and another tab’s storage event', () => {
  const heard = vi.fn()
  const off = subscribeZones(heard)
  setZones(['Asia/Tokyo'])
  expect(heard).toHaveBeenCalledTimes(1)
  localStorage.setItem(KEY, JSON.stringify(['Europe/Paris']))
  window.dispatchEvent(new window.StorageEvent('storage', { key: KEY }))
  expect(heard).toHaveBeenCalledTimes(2)
  expect(getZones()).toEqual(['Europe/Paris'])
  window.dispatchEvent(new window.StorageEvent('storage', { key: 'other' }))
  expect(heard).toHaveBeenCalledTimes(2)
  off()
  setZones(['UTC'])
  expect(heard).toHaveBeenCalledTimes(2)
})

test('the device zone comes from Intl and is never part of the stored list', () => {
  expect(deviceZone()).toBe(Intl.DateTimeFormat().resolvedOptions().timeZone)
  setZones(['UTC'])
  expect(JSON.parse(localStorage.getItem(KEY)!)).not.toContain('Local')
})
