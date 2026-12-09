import './test-dom'
import { act } from 'react'
import type { ComponentType } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Discovery } from '@/rpc/discovery'
import { button, flush, mount, type Mounted } from './link-test-kit'

type Status = { state: { type: string; number?: string } | null; registered: boolean; number: string | null; owner: string; allowed: string[]; threads: never[]; device_name?: string }
const hoisted = vi.hoisted(() => ({
  status: null as unknown as Status,
  api: {} as Record<string, ReturnType<typeof vi.fn>>,
}))
for (const ch of ['whatsapp', 'signal'])
  for (const m of ['status', 'link', 'link_watch', 'unlink', 'allow', 'remove_allowed', 'owner_set']) hoisted.api[`${ch}_${m}`] = vi.fn()
const { api } = hoisted

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => hoisted.api,
}))
vi.mock('@/components/settings/Channels', async (original) => ({
  ...(await original<typeof import('./Channels')>()),
  useChannelEvents: () => undefined,
}))

const { WhatsApp } = await import('./WhatsApp')
const { Signal } = await import('./Signal')
const { queryKeys } = await import('@/lib/rpc')

const NUMBER = '+14095193333'
const panels: { name: string; ch: 'whatsapp' | 'signal'; Panel: ComponentType; key: readonly unknown[] }[] = [
  { name: 'WhatsApp', ch: 'whatsapp', Panel: WhatsApp, key: queryKeys.whatsapp },
  { name: 'Signal', ch: 'signal', Panel: Signal, key: queryKeys.signal },
]
const status = (state: Status['state'], owner: string, registered = false): Status => ({
  state,
  registered,
  number: registered ? '+15551234567' : null,
  device_name: 'theuth',
  owner,
  allowed: [NUMBER],
  threads: [],
})
const LINKED = { type: 'Linked', number: '+15551234567' }

async function type(m: Mounted, value: string) {
  const input = m.host.querySelector<HTMLInputElement>('input[aria-label="Owner number"]')!
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
  await act(async () => {
    set.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await flush()
}
const field = (m: Mounted) => m.host.querySelector<HTMLInputElement>('input[aria-label="Owner number"]')
const alertText = (m: Mounted) => m.host.querySelector('[role="alert"]')?.textContent ?? null
async function save(m: Mounted) {
  await act(async () => button(m.host, 'Save')!.click())
  await flush()
}
const hasQr = (m: Mounted) => m.host.textContent!.includes('Link this device') || m.host.querySelector('svg:not([class])') !== null

let m: Mounted
beforeEach(() => {
  for (const f of Object.values(api)) f.mockReset()
})
afterEach(async () => {
  await m?.unmount()
})

describe.each(panels)('$name owner number', ({ ch, Panel, key }) => {
  const rpc = (name: string) => api[`${ch}_${name}`]!
  const arrange = (state: Status['state'], owner: string, registered = false) => {
    hoisted.status = status(state, owner, registered)
    rpc('status').mockImplementation(async () => hoisted.status)
    rpc('link_watch').mockResolvedValue(null)
    rpc('owner_set').mockImplementation(async ({ owner }: { owner: string }) => ({ owner }))
  }

  it('shows the current owner, and "Not set" when the status owner is empty or "-"', async () => {
    arrange(LINKED, NUMBER, true)
    m = await mount(Panel)
    expect(m.host.textContent).toContain('Owner number')
    expect(m.host.textContent).toContain('Messages from this number always reach the agent.')
    expect(m.host.textContent).not.toContain('Not set')
    expect(field(m)!.value).toBe(NUMBER)
    expect(button(m.host, 'Save')!.disabled).toBe(true)
    await m.unmount()
    for (const owner of ['', '  ', '-']) {
      arrange(LINKED, owner, true)
      m = await mount(Panel)
      expect(m.host.textContent).toContain('Not set')
      expect(field(m)!.value).toBe('')
      await m.unmount()
    }
  })

  it.each(['12345', '+12', 'abc', '+1234567890123456', '+1555abc4567'])('rejects %s inline and makes no call', async (bad) => {
    arrange(LINKED, '', true)
    m = await mount(Panel)
    await type(m, bad)
    expect(button(m.host, 'Save')!.disabled).toBe(false)
    await save(m)
    expect(alertText(m)).toContain('Use international format, e.g. +15551234567')
    expect(field(m)!.getAttribute('aria-describedby')).toBe(m.host.querySelector('[role="alert"]')!.id)
    expect(rpc('owner_set')).not.toHaveBeenCalled()
    await type(m, '+1')
    expect(alertText(m)).toBeNull()
  })

  it('normalises a number typed with spaces and dashes, then shows the owner the engine returned', async () => {
    arrange(LINKED, '', true)
    rpc('owner_set').mockResolvedValue({ owner: NUMBER })
    m = await mount(Panel)
    await type(m, '+1 (409) 519-3333')
    await save(m)
    expect(rpc('owner_set')).toHaveBeenCalledTimes(1)
    expect(rpc('owner_set')).toHaveBeenCalledWith({ owner: NUMBER })
    expect(m.host.textContent).not.toContain('Not set')
    expect(m.host.textContent).toContain(NUMBER)
    expect(field(m)!.value).toBe(NUMBER)
    expect(button(m.host, 'Save')!.disabled).toBe(true)
    expect(alertText(m)).toBeNull()
  })

  it('refetches the status after a save', async () => {
    arrange(LINKED, '', true)
    m = await mount(Panel)
    const before = rpc('status').mock.calls.length
    await type(m, NUMBER)
    await save(m)
    expect(rpc('status').mock.calls.length).toBeGreaterThan(before)
    expect(m.qc.getQueryState(key)).toBeTruthy()
  })

  it('linked with the owner unset: Not set, Save calls only owner_set, stays linked, no QR', async () => {
    arrange(LINKED, '', true)
    m = await mount(Panel)
    expect(m.host.textContent).toContain('Not set')
    expect(m.host.textContent).toContain('linked as +15551234567')
    await type(m, NUMBER)
    await save(m)
    expect(rpc('owner_set')).toHaveBeenCalledWith({ owner: NUMBER })
    for (const n of ['link', 'unlink', 'link_watch']) expect(rpc(n)).not.toHaveBeenCalled()
    expect(m.host.textContent).toContain('linked as +15551234567')
    expect(button(m.host, 'Unlink')).toBeTruthy()
    expect(button(m.host, 'Link')).toBeUndefined()
    expect(hasQr(m)).toBe(false)
  })

  it('not linked: the field is there and saves before linking, without linking', async () => {
    arrange({ type: 'NotLinked' }, '')
    m = await mount(Panel)
    expect(m.host.textContent).toContain('Not linked — press Link')
    expect(field(m)).toBeTruthy()
    await type(m, NUMBER)
    await save(m)
    expect(rpc('owner_set')).toHaveBeenCalledWith({ owner: NUMBER })
    for (const n of ['link', 'unlink', 'link_watch']) expect(rpc(n)).not.toHaveBeenCalled()
    expect(m.host.textContent).toContain('Not linked — press Link')
    expect(button(m.host, 'Link')).toBeTruthy()
    expect(hasQr(m)).toBe(false)
  })

  it('shows the engine refusal inline (no toast path) and clears it on edit', async () => {
    arrange(LINKED, '', true)
    rpc('owner_set').mockRejectedValue(new Error('owner is not a valid E.164 number'))
    m = await mount(Panel)
    await type(m, NUMBER)
    await save(m)
    expect(alertText(m)).toBe('owner is not a valid E.164 number')
    expect(m.host.textContent).toContain('Not set')
    await type(m, '+1409519333')
    expect(alertText(m)).toBeNull()
  })

  // A ready engine lists its methods; only a listed one is callable (the legacy phase assumes everything).
  const engine = (...methods: string[]): Partial<Discovery> => ({
    phase: 'ready',
    document: {
      openrpc: '1.3.2',
      info: { title: 'theuth-test', version: '1.0.0' },
      methods: methods.map((name) => ({ name, params: [], result: { schema: true, 'x-theuth-receiverSchema': true } })),
      components: { schemas: {} },
      'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
    } as Discovery['document'],
    unavailable: new Set(),
  })

  it('an engine without the method: read-only owner, no field, no Save', async () => {
    arrange(LINKED, NUMBER, true)
    m = await mount(Panel, engine(`${ch}_status`))
    expect(m.host.textContent).toContain('Owner number')
    expect(m.host.textContent).toContain(NUMBER)
    expect(field(m)).toBeNull()
    expect(button(m.host, 'Save')).toBeUndefined()
    expect(alertText(m)).toBeNull()
    await m.unmount()
    arrange(LINKED, '', true)
    m = await mount(Panel, engine(`${ch}_status`))
    expect(m.host.textContent).toContain('Not set')
    expect(field(m)).toBeNull()
  })

  it('an engine that lists the method: the field is there', async () => {
    arrange(LINKED, NUMBER, true)
    m = await mount(Panel, engine(`${ch}_status`, `${ch}_owner_set`))
    expect(field(m)!.value).toBe(NUMBER)
  })
})
