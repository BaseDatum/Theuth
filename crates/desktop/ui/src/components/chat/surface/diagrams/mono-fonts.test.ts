import { expect, test, vi } from 'vitest'
import { PAD_X } from '@/lib/diagram/elk'
import { type EntitiesData, entityBox } from './Entities'
import { forest, nested, type TreeData } from './TreeDiagram'

// A canvas whose mono face is twice as wide as the app face: text drawn in mono but measured in the app font overflows.
const ctx = {
  font: '',
  measureText(text: string) {
    const px = Number.parseFloat(this.font)
    return { width: text.length * px * (this.font.includes('monospace') ? 0.6 : 0.3) }
  },
}
vi.stubGlobal('document', { createElement: () => ({ getContext: () => ctx }), documentElement: {} })
vi.stubGlobal('getComputedStyle', () => ({ getPropertyValue: () => '' }))

// The canvas above, spelled out: 0.6 em per mono character at 11 px, 0.3 em per app-font character at 13 px.
const mono = (s: string) => s.length * 11 * 0.6
type Entity = EntitiesData['entities'][number]

test('an entity box covers its widest field row (name + type + key), kind, methods and "+n more" in the mono they are drawn in', () => {
  const e = { id: 'o', label: 'Order', kind: 'view', fields: [{ name: 'customer_identifier', type: 'varchar(255)', key: 'pk', nullable: true }, { name: 'id', type: 'int' }], methods: [{ name: 'recalculateTotals', sig: '(taxRate: number)' }] } as unknown as Entity
  const schema = entityBox(e, 'schema')
  expect(schema.w).toBeGreaterThanOrEqual(mono('customer_identifier') + 12 + mono('varchar(255)') + 12 + mono('pk null') + 2 * PAD_X)
  const cls = entityBox(e, 'class')
  expect(cls.w).toBeGreaterThanOrEqual(mono('recalculateTotals(taxRate: number)') + 2 * PAD_X)
  expect(cls.w).toBeGreaterThanOrEqual(mono('customer_identifier: varchar(255)') + 2 * PAD_X)
  const many = { ...e, fields: Array.from({ length: 40 }, (_, i) => ({ name: `f${i}` })) } as unknown as Entity
  expect(entityBox(many, 'model').w).toBeGreaterThanOrEqual(mono('+28 more') + 2 * PAD_X)
})

test('a nested tree box covers its label and its mono detail', () => {
  const items = [{ label: 'Platform', detail: 'owned by the infrastructure group' }, { label: 'API', detail: 'v2', depth: 1 }] as unknown as TreeData['items']
  const { boxes } = nested(forest(items))
  expect(boxes[0]!.w).toBeGreaterThanOrEqual('Platform'.length * 13 * 0.3 + mono('owned by the infrastructure group') + 12 + 2 * 8)
})
