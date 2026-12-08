import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import * as Y from 'yjs'
import { FRAGMENT } from '@theuth/documents/schema'
import type { LiveDocument } from '@/components/editor/useDocument'
import type { SaveState } from '@/lib/doc/provider'

/** Grace before the read-only view replaces a document that is still connecting or still empty. */
export const UNAVAILABLE_AFTER_MS = 3000

/** The scaffolding every document carries, empty or not: its frontmatter block and the paragraph an empty page keeps. */
const SCAFFOLD = new Set(['blockgroup', 'blockcontainer', 'paragraph', 'frontmatter'])

const carries = (node: Y.XmlElement | Y.XmlText | Y.XmlHook | Y.XmlFragment): boolean => {
  if (node instanceof Y.XmlText) return node.toDelta().some((op: { insert?: unknown }) => typeof op.insert === 'string' && /\S/.test(op.insert))
  if (node instanceof Y.XmlHook) return false
  if (node instanceof Y.XmlElement && !SCAFFOLD.has(node.nodeName)) return true
  return node.toArray().some((child) => carries(child as Y.XmlElement | Y.XmlText | Y.XmlHook))
}

/**
 * Whether the live document holds any content: text, or a block that is not scaffolding (an image, a file, a table…).
 * A page whose whole body is an image has no text and is still not empty.
 */
export const hasContent = (doc: Y.Doc): boolean => carries(doc.getXmlFragment(FRAGMENT))

const NO_SAVE: SaveState = Object.freeze({ pending: 0, lastSavedAt: null, error: null })
const noop = () => () => {}

/**
 * Why the live document cannot be shown (59 §24.y), or `null` to show the editor: the engine refused the binding
 * (`doc_resolve` error), the stream closed, or `UNAVAILABLE_AFTER_MS` passed since the provider was acquired and the
 * document is not live, or is live yet holds no content although the file has a body. The reason is the engine's own
 * (`live.error`, the provider's last sync failure); with none, it says the document stayed empty.
 * A document that has held content once never falls back: the editor keeps it, whatever happens to the clock. Clears on
 * its own once the document goes live with content.
 */
export function useUnavailable(live: LiveDocument, fileHasBody: boolean): string | null {
  const provider = live.provider
  const [late, setLate] = useState(false)
  const [, setRevision] = useState(0)
  const had = useRef<{ provider: unknown; content: boolean }>({ provider: null, content: false })
  if (had.current.provider !== provider) had.current = { provider, content: false }
  if (provider && !had.current.content && hasContent(provider.doc)) had.current.content = true
  useEffect(() => {
    setLate(false)
    const t = setTimeout(() => setLate(true), UNAVAILABLE_AFTER_MS)
    const doc = provider?.doc
    const bump = () => setRevision((n) => n + 1)
    doc?.on('update', bump)
    return () => {
      clearTimeout(t)
      doc?.off('update', bump)
    }
  }, [provider])
  const save = useSyncExternalStore(provider ? (cb) => provider.onSaveState(cb) : noop, () => provider?.saveState ?? NO_SAVE)
  if (live.error) return live.error.message
  if (live.status.kind === 'closed') return `closed · ${live.status.reason}`
  if (!late || had.current.content) return null
  switch (live.status.kind) {
    case 'live':
    case 'readonly':
      return fileHasBody ? (save.error ?? 'the live document stayed empty although the file has a body (the engine reported no error)') : null
    case 'offline':
      return save.error ?? 'the engine did not answer'
    default:
      return 'still connecting'
  }
}
