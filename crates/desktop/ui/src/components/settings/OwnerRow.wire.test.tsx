import './test-dom'
import { act } from 'react'
import type { ComponentType } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { button, flush, mount, type Mounted } from './link-test-kit'

// Real `makeApi` over a recording transport: pins the JSON-RPC params the engine's positional `owner_set(owner: String)` accepts.
vi.mock('@/components/settings/Channels', async (original) => ({
  ...(await original<typeof import('./Channels')>()),
  useChannelEvents: () => undefined,
}))

const { WhatsApp } = await import('./WhatsApp')
const { Signal } = await import('./Signal')

const NUMBER = '+14095193333'
const calls: { method: string; params: unknown[] }[] = []
const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    if (method.endsWith('_owner_set')) {
      // jsonrpsee: the engine's `owner: String` is positional.
      if (params.length !== 1 || typeof params[0] !== 'string') throw new Error('-32602 invalid type: map, expected a string')
      return { owner: params[0] } as T
    }
    if (method.endsWith('_status'))
      return { state: { type: 'Linked', number: '+15551234567' }, registered: true, number: '+15551234567', owner: '', allowed: [], threads: [] } as T
    throw new Error(`unexpected ${method}`)
  },
}
const ownerCalls = () => calls.filter((c) => c.method.endsWith('_owner_set'))

afterEach(() => {
  calls.length = 0
})

describe('owner_set on the wire', () => {
  it.each(['whatsapp_owner_set', 'signal_owner_set'] as const)('api.%s sends one positional string', async (method) => {
    await makeApi(transport)[method](NUMBER)
    expect(calls).toEqual([{ method, params: [NUMBER] }])
  })

  describe.each([
    { name: 'WhatsApp', ch: 'whatsapp', Panel: WhatsApp },
    { name: 'Signal', ch: 'signal', Panel: Signal },
  ] as { name: string; ch: string; Panel: ComponentType }[])('$name panel Save', ({ ch, Panel }) => {
    let m: Mounted
    afterEach(async () => {
      await m?.unmount()
    })

    it('reaches the transport as params [number], not [{ owner }]', async () => {
      useConnection.setState({ api: makeApi(transport) })
      m = await mount(Panel, { phase: 'legacy' })
      const input = m.host.querySelector<HTMLInputElement>('input[aria-label="Owner number"]')!
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
      await act(async () => {
        set.call(input, '+1 (409) 519-3333')
        input.dispatchEvent(new Event('input', { bubbles: true }))
      })
      await flush()
      await act(async () => button(m.host, 'Save')!.click())
      await flush()
      expect(ownerCalls()).toEqual([{ method: `${ch}_owner_set`, params: [NUMBER] }])
    })
  })
})
