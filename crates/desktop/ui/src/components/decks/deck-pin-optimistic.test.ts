import { describe, expect, it, vi } from 'vitest'

vi.mock('@/store/connection', () => ({ useConnection: () => null }))

import { applyOptimisticDeckPin } from './useDeckLive'

const row = (id: string, order: number | null) => ({
  id,
  title: id,
  pin: order === null ? null : { icon: 'star', color: null, label: null, order },
})

describe('applyOptimisticDeckPin', () => {
  it('leaves non-list deck queries (detail, snapshot) untouched instead of throwing', () => {
    const detail = { id: 'd1', title: 'Deck', sections: [] }
    const params = { deck_id: 'd1', pinned: true, icon: 'rocket', color: '#f00', label: 'Ops' }
    expect(() => applyOptimisticDeckPin(detail, params)).not.toThrow()
    expect(applyOptimisticDeckPin(detail, params)).toBe(detail)
    expect(applyOptimisticDeckPin(undefined, params)).toBeUndefined()
  })

  it('pins a deck in a list with label, colour, icon and the next order', () => {
    const rows = [row('a', 0), row('b', null)] as never[]
    const out = applyOptimisticDeckPin(rows, {
      deck_id: 'b',
      pinned: true,
      icon: 'rocket',
      color: '#f00',
      label: 'Ops',
    }) as Array<{ id: string; pin: unknown }>
    expect(out[1]?.pin).toEqual({ icon: 'rocket', color: '#f00', label: 'Ops', order: 1 })
    expect(out[0]).toBe(rows[0])
  })
})
