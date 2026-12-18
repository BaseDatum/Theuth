// Design 250 §7: a `TypstDoc` for the pane's lifetime — `typst_doc_open` on mount, `typst_doc_close` on unmount — fed
// by the newer versions of its artifact: the host switching the record it shows (the panel follows the latest version)
// and `artifact.shown` for the same session + name (an explorer view pinned to one record still hears the agent).
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { on } from '@/store/sessions'
import { type DocView, TypstDoc } from './doc'
import type { TypstDocRpc } from './rpc'

const idle = () => () => {}

export function useTypstDoc(rpc: TypstDocRpc, artifact: Artifact): { doc: TypstDoc | null; view: DocView | null } {
  const [doc, setDoc] = useState<TypstDoc | null>(null)
  // The record opened by a new `TypstDoc`; later records reach a live one through `offer`, never by reopening.
  const latest = useRef(artifact)
  latest.current = artifact
  const shown = useRef(artifact.call_id)
  useEffect(() => {
    const a = latest.current
    shown.current = a.call_id
    const d = new TypstDoc(rpc, { name: a.name, version: a.version })
    setDoc(d)
    void d.open(a.call_id, a.version)
    return () => d.dispose()
  }, [rpc])

  // The record the host shows changed (a newer version followed, or one picked from the version list).
  useEffect(() => {
    if (!doc || artifact.call_id === shown.current) return
    shown.current = artifact.call_id
    doc.offer({ callId: artifact.call_id, version: artifact.version, agent: artifact.version > doc.view.version })
  }, [doc, artifact.call_id, artifact.version])

  useEffect(() => {
    if (!doc) return
    return on('artifact.shown@1', 'ArtifactShown', (e) => {
      if (e.session !== artifact.session || e.artifact.name !== artifact.name) return
      doc.offer({ callId: e.artifact.call_id, version: e.artifact.version, agent: true })
    })
  }, [doc, artifact.session, artifact.name])

  const view = useSyncExternalStore(doc?.subscribe ?? idle, () => doc?.view ?? null)
  return { doc, view }
}
