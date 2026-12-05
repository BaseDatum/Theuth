// The paper mode on the editor's frame: `data-paper` is what styles.css keys the sheet's width on.
import '../settings/test-dom'
import { BlockNoteEditor } from '@blocknote/core'
import { blocksToYXmlFragment } from '@blocknote/core/yjs'
import { QueryClientProvider } from '@tanstack/react-query'
import { FRAGMENT, schema } from '@theuth/documents/schema'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test } from 'vitest'
import { Awareness } from 'y-protocols/awareness'
import * as Y from 'yjs'
import type { EngineProvider } from '@/lib/doc/provider'
import { active } from '@/store/engine-scope'
import { Editor } from './Editor'

function provider(): EngineProvider {
  const doc = new Y.Doc()
  const headless = BlockNoteEditor.create({ schema })
  headless.replaceBlocks(headless.document, [{ type: 'paragraph', content: 'Hello' }] as never)
  blocksToYXmlFragment(headless, headless.document, doc.getXmlFragment(FRAGMENT))
  const off = () => () => undefined
  return {
    id: 'paperdoc',
    doc,
    awareness: new Awareness(doc),
    meta: { title: 'Paper', kind: 'note', members: [], links: [], agent: { color: '#7c3aed' } },
    status: { kind: 'live' },
    viewer: false,
    onEvent: off,
    onAuthored: off,
    onStatus: off,
    agentPresence: () => null,
  } as unknown as EngineProvider
}

let root: ReturnType<typeof createRoot> | undefined
afterEach(async () => {
  await act(async () => root?.unmount())
  document.body.innerHTML = ''
})

async function paperOf(props: { dense?: boolean; wide?: boolean }): Promise<string | null | undefined> {
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const p = provider()
  await act(async () =>
    root!.render(h(QueryClientProvider, { client: active().qc }, h(Editor, { provider: p, status: { kind: 'live' }, ...props } as never))),
  )
  return host.querySelector('[data-paper]')?.getAttribute('data-paper')
}

test('the sheet is a page by default, wide when asked, dense in the meeting pane (dense wins)', async () => {
  expect(await paperOf({})).toBe('page')
  await act(async () => root?.unmount())
  expect(await paperOf({ wide: true })).toBe('wide')
  await act(async () => root?.unmount())
  expect(await paperOf({ wide: false })).toBe('page')
  await act(async () => root?.unmount())
  expect(await paperOf({ dense: true, wide: true })).toBe('dense')
})
