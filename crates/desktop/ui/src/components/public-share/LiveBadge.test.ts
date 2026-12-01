import { createElement as h } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { activeShares } from '@/store/public-shares'
import type { Share } from './wire'
import { LiveBadge, liveBadge } from './LiveBadge'

test('§7.4 item 6: the island badge shows only with something active, the main window hidden and no meeting on the island', () => {
  expect(liveBadge(2, false, false)).toBe(2)
  // Nothing active: no badge, whatever the windows.
  expect(liveBadge(0, false, false)).toBeNull()
  // The main window is shown: its status-bar pill says it already.
  expect(liveBadge(1, true, false)).toBeNull()
  // A meeting owns the island.
  expect(liveBadge(1, false, true)).toBeNull()
})

test('§7.4 item 6: permanent webhook events share is never counted toward island LiveBadge', () => {
  const rx = { id: 'rx', state: 'live', source: 'receiver', created_ms: 1 } as Share
  const tmp = { id: 'tmp', state: 'live', source: { port: 5173 }, created_ms: 2 } as Share
  expect(liveBadge(activeShares({ rx }).length, false, false)).toBeNull()
  expect(liveBadge(activeShares({ rx, tmp }).length, false, false)).toBe(1)
})

test('§7.4 item 6: the badge reads LIVE N with a Stop button', () => {
  const html = renderToStaticMarkup(h(LiveBadge, { count: 3 }))
  expect(html).toContain('LIVE 3')
  expect(html).toContain('>Stop</button>')
})
