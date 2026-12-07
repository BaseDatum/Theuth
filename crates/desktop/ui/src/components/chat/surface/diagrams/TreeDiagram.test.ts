import { readFileSync } from 'node:fs'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { LINE_PX, PAD_X, PAD_Y, SUB_PX, textWidth } from '@/lib/diagram/elk'
import { drawnLines } from './drawn-text.testutil'
import type { DiagramTokens } from '@/lib/diagram-theme'
import { fixedLayout } from '@/lib/graph-layout'
import { forest, nested, orgCard, toElk, type TreeData, TreeNestedSvg, TreeNodesSvg, treeText } from './TreeDiagram'

const RUST = new URL('../../../../../../../surface/', import.meta.url)
const TOKENS: DiagramTokens = {
  background: '#fff',
  foreground: '#111',
  primary: '#111',
  muted: '#ddd',
  mutedForeground: '#666',
  border: '#ccc',
  card: '#fafafa',
  accent: '#1d5f82',
  success: '#265c47',
  danger: '#8f2f1f',
  font: 'sans-serif',
  series: ['#1d5f82', '#265c47', '#3b5b8c', '#8a6d1f', '#7a3e7a', '#6b5e4f'],
}
const trees = (name: string): TreeData[] => {
  const j = JSON.parse(readFileSync(new URL(`fixtures/json-render/${name}.json`, RUST), 'utf8'))
  return Object.values(j.elements as Record<string, { type: string; props: TreeData }>)
    .filter((e) => e.type === 'Tree')
    .map((e) => e.props)
}

test('valid-tree-nodes at a fixed layout matches its snapshot', () => {
  const p = trees('valid-tree-nodes')[0]!
  expect(renderToStaticMarkup(createElement(TreeNodesSvg, { props: p, layout: fixedLayout(toElk(p)), tokens: TOKENS, idBase: 'tree' }))).toMatchSnapshot()
})

test('rows nest under the nearest earlier shallower row; mrtree is the engine; connectors are orthogonal parent → child', () => {
  const p = trees('valid-tree-nodes')[0]!
  const f = forest(p.items)
  expect(f.map((n) => [n.id, n.parent])).toEqual([
    ['ws', null],
    ['agent', 'ws'],
    ['loop', 'agent'],
    ['surface', 'ws'],
    ['render', 'surface'],
    ['graph', 'surface'],
    ['desktop', 'ws'],
  ])
  expect(forest([{ label: 'a' }, { label: 'b', depth: 3 }])[1]).toMatchObject({ id: 'i:1', parent: 'i:0', depth: 1 })
  const elk = toElk(p)
  expect(elk.layoutOptions?.['elk.algorithm']).toBe('mrtree')
  expect(elk.edges).toHaveLength(6)
  const html = renderToStaticMarkup(createElement(TreeNodesSvg, { props: p, layout: fixedLayout(elk), tokens: TOKENS, idBase: 'tree' }))
  expect(html.match(/data-connector="/g)?.length).toBe(6)
  expect(html.match(/data-unit="/g)?.length).toBe(7)
  expect(html).toMatch(/data-connector="agent" d="M[\d. ]+ L[\d. ]+ Q/)
  expect(html).toMatch(/<desc id="tree-desc">Tree: Crates — 7 items<\/desc>/)
})

test('org cards carry detail as the role line; nested boxes contain their children without an engine', () => {
  const [org, nest] = trees('valid-tree-layouts')
  const html = renderToStaticMarkup(createElement(TreeNodesSvg, { props: org!, layout: fixedLayout(toElk(org!)), tokens: TOKENS, idBase: 'org' }))
  expect(html).toContain('>CTO</text>')
  expect(html).toContain('aria-description="docs/org.md"')
  const n = nested(forest(nest!.items))
  const ws = n.boxes[0]!
  expect(ws.node.item.label).toBe('Workspace')
  for (const c of ws.children) {
    expect(c.x).toBeGreaterThan(ws.x)
    expect(c.y).toBeGreaterThan(ws.y)
    expect(c.x + c.w).toBeLessThan(ws.x + ws.w)
    expect(c.y + c.h).toBeLessThan(ws.y + ws.h)
  }
  const nh = renderToStaticMarkup(createElement(TreeNestedSvg, { props: nest!, tokens: TOKENS, idBase: 'nested' }))
  expect(nh.match(/data-depth="2"/g)?.length).toBeGreaterThan(0)
  expect(nh).toContain('>json-render</text>')
  expect(treeText(org!)).toBe('Org\n├ CEO\n│ ├ CTO\n│ │ ├ Engineering\n│ ├ CFO')
})

test('org cards widen to an overlong role line (mono) and cut past the cap; node labels wrap inside their box', () => {
  const items = [{ label: 'CEO', detail: 'chief executive officer of everything' }, { label: 'CTO', detail: 'x'.repeat(90), depth: 1 }, { label: 'A fairly long role name that needs a wider card', depth: 1 }]
  const org = { layout: 'org', items } as unknown as TreeData
  const cards = toElk(org).children!
  items.forEach((item, i) => {
    const card = orgCard(item as TreeData['items'][number])
    expect(cards[i]!.width).toBe(card.w)
    expect(card.w).toBeGreaterThanOrEqual(textWidth(card.detail, SUB_PX, true) + 2 * PAD_X)
    expect(card.w).toBeGreaterThanOrEqual(textWidth(card.label) + 2 * PAD_X)
  })
  expect(orgCard(items[0] as TreeData['items'][number]).w).toBeGreaterThan(144)
  expect(orgCard(items[1] as TreeData['items'][number]).detail.endsWith('…')).toBe(true)
  const nodes = { layout: 'nodes', items: [{ label: 'a label long enough to wrap across several lines of the node box' }] } as unknown as TreeData
  const layout = fixedLayout(toElk(nodes))
  const html = renderToStaticMarkup(createElement(TreeNodesSvg, { props: nodes, layout, tokens: TOKENS, idBase: 't' }))
  const box = layout.nodes[0]!
  const lines = drawnLines(html, 'i:0')
  expect(lines.length).toBeGreaterThanOrEqual(2)
  expect(box.h).toBeGreaterThanOrEqual(lines.length * LINE_PX + 2 * PAD_Y)
  for (const l of lines) expect(textWidth(l.text) + 2 * PAD_X).toBeLessThanOrEqual(box.w)
})
