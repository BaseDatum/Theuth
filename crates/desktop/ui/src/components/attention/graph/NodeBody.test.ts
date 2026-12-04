// 208 §10.2: a node's content per level of detail, from the fixture.
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import type { GraphNode } from '@/rpc/bindings/method.agent.output'
import { GRAPH_FIXTURE, GRAPH_FIXTURE_ATTENTION as ATT, GRAPH_FIXTURE_NOW as NOW, GRAPH_STREAM_FIXTURE } from './fixture'
import { STATUS, statusOf } from './encoding'
import { type Lod, NodeBody } from './NodeBody'

const node = (id: string): GraphNode => GRAPH_FIXTURE.nodes.find((n) => n.id === id) as GraphNode
const render = (id: string, lod: Lod = 'full', extra: { selected?: boolean; highlighted?: boolean } = {}) =>
  renderToStaticMarkup(createElement(NodeBody, { node: node(id), lod, attention: ATT.get(id) ?? 0, highlighted: false, selected: false, opacity: 1, now: NOW, ...extra }))
const text = (html: string) => html.replace(/<[^>]+>/g, '')

test('full: r1.builder — approval text, badge 1, the danger ring, data attributes and aria-label', () => {
  const html = render('r1.builder')
  expect(text(html)).toContain('approval: bash')
  expect(html).toMatch(/ring-danger/)
  expect(html).toMatch(/bg-danger[^"]*">1</)
  expect(html).toContain('data-node-id="r1.builder"')
  expect(html).toContain('data-lod="full"')
  expect(html).toContain('aria-label="builder · approval: bash"')
  expect(text(html)).toContain('opus-5.5')
  expect(text(html)).toContain('1m')
})

test('full: harness glyph for the claude child, eye mark for the observed one, remote chip, job counts', () => {
  const claude = render('r1.claude')
  const bare = renderToStaticMarkup(createElement(NodeBody, { node: { ...node('r1.claude'), agent: null }, lod: 'full', attention: 0, highlighted: false, selected: false, opacity: 1, now: NOW }))
  // The harness glyph is an extra svg beside the status chip: present with an agent, absent without.
  expect((claude.match(/<svg/g) ?? []).length).toBeGreaterThan((bare.match(/<svg/g) ?? []).length)
  expect(render('r1.claude.explore')).toContain('aria-label="watch-only"')
  expect(text(render('r6'))).toContain('remote · mini')
  expect(text(render('r1.builder.tests'))).toContain('waiting on a job · opus-5.5 · 2 jobs · 3m')
  expect(render('r1.docs')).not.toMatch(/ring-danger/)
})

test('every card carries its status and the status tone from the shared table (the legend reads the same table)', () => {
  for (const n of GRAPH_FIXTURE.nodes) {
    const key = statusOf(n)
    for (const lod of ['full', 'compact', 'dot'] as const) {
      const html = render(n.id, lod)
      expect([n.id, lod, html.includes(`data-status="${key}"`), html.includes(`--node-tone:${STATUS[key].tone}`)]).toEqual([n.id, lod, true, true])
    }
  }
  expect(statusOf(node('r1.builder'))).toBe('needs')
  expect(statusOf(node('r1.builder.linter'))).toBe('waiting')
  expect(statusOf(node('r1.docs'))).toBe('finished')
  expect(statusOf(node('r1.claude'))).toBe('working')
})

test('root and desk cards carry their kind tag; children do not', () => {
  expect(text(render('r7'))).toMatch(/desk$/)
  expect(text(render('r2'))).toMatch(/chat$/)
  expect(text(render('r1.docs'))).not.toMatch(/(desk|chat)$/)
})

test('compact: glyph, name and badge only; dot: no text at all', () => {
  const compact = render('r7', 'compact')
  expect(text(compact)).toContain('concierge desk')
  expect(text(compact)).toContain('2')
  expect(text(compact)).not.toContain('finished')
  expect(compact).toContain('data-lod="compact"')
  const dot = render('r1.builder', 'dot')
  expect(text(dot).trim()).toBe('')
  expect(dot).toContain('data-lod="dot"')
  expect(dot).toMatch(/ring-danger/)
})

test('selection and highlight use the accent border', () => {
  expect(render('r1.docs', 'full', { selected: true })).toContain('border-fg-accent')
  expect(render('r1.docs', 'full', { highlighted: true })).toContain('border-fg-accent')
  expect(render('r1.docs')).not.toContain('border-fg-accent')
})

test('no emoji in any node at any level of detail', () => {
  const emoji = /\p{Extended_Pictographic}/u
  for (const n of GRAPH_FIXTURE.nodes)
    for (const lod of ['full', 'compact', 'dot'] as const) {
      const t = text(render(n.id, lod)).replace(/[\u2190-\u21FF\u2713\u2717\u25A0\u25CB\u25CF]/g, '')
      expect([n.id, lod, emoji.test(t)]).toEqual([n.id, lod, false])
    }
})

test('238: stream cards render fork icon in mineral accent, stream tag, and sN label', () => {
  const renderStream = (id: string, lod: Lod = 'full') => {
    const n = GRAPH_STREAM_FIXTURE.nodes.find((x) => x.id === id) as GraphNode
    return renderToStaticMarkup(createElement(NodeBody, { node: n, lod, attention: 0, highlighted: false, selected: false, opacity: 1, now: NOW }))
  }
  const s1 = renderStream('d1.s1')
  expect(s1).toContain('lucide-git-fork')
  expect(s1).toContain('var(--chart-1)')
  expect(text(s1)).toContain('s1')
  expect(text(s1)).toMatch(/stream$/)
  expect(s1).toContain('data-status="working"')

  const s2 = renderStream('d1.s2')
  expect(s2).toContain('lucide-git-fork')
  expect(s2).toContain('var(--chart-2)')
  expect(text(s2)).toContain('s2')
  expect(text(s2)).toMatch(/stream$/)
  expect(s2).toContain('data-status="finished"')
})
