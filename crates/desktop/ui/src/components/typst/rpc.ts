// Design 250 §2: the document-pane slice of the typst RPC, the one place that knows the methods' positional params.
import type { Api } from '@/rpc/bindings/client'
import type { CompileOutput, DocJump, DocOpened, DocSaved, ExportFormat, Exported } from '@/lib/typst-types'

/** What the pane calls; tests hand in a mock. */
export type TypstDocRpc = {
  open(artifact: string): Promise<DocOpened>
  update(session: string, source: string): Promise<CompileOutput>
  save(session: string): Promise<DocSaved>
  jump(session: string, page: number, xPt: number, yPt: number): Promise<DocJump>
  close(session: string): Promise<unknown>
  export(session: string, format: ExportFormat, page?: number): Promise<Exported>
}

/** Paged documents compile unthemed (black on white paper, §1), so `open` sends no theme. */
export const typstDocRpc = (api: Api): TypstDocRpc => ({
  open: (artifact) => api.typst_doc_open(artifact),
  update: (session, source) => api.typst_doc_update(session, source),
  save: (session) => api.typst_doc_save(session),
  jump: (session, page, xPt, yPt) => api.typst_doc_jump(session, page, xPt, yPt),
  close: (session) => api.typst_doc_close(session),
  export: (session, format, page) => api.typst_export(session, null, format, page ?? null),
})
