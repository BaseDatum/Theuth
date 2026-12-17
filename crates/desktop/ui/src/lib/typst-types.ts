// Design 250 §1–2: the typst wire types, re-exported from the generated bindings. Every UI import of a typst type goes
// through this module, so a renamed generated type is a one-line fix here.
import type { MethodMap } from '@/rpc/bindings/client'

export type { Appearance, ExportFormat, Layout, Theme, VirtualFile } from '@/rpc/bindings/method.typst.input'
export type { CompileOutput, Diag, Note, Page } from '@/rpc/bindings/method.typst.output'

// The result shapes the contract leaves unnamed, by method: the generated names are the generator's choice.
type Result<M extends keyof MethodMap> = MethodMap[M]['result']
/** `typst_doc_open`: `{ session, artifact, version, name, source, output }`. */
export type DocOpened = Result<'typst_doc_open'>
/** `typst_doc_save`: `{ artifact, version }`. */
export type DocSaved = Result<'typst_doc_save'>
/** `typst_doc_jump`: `{ line, col } | null`. */
export type DocJump = Result<'typst_doc_jump'>
/** `typst_export`: `{ artifact, name, paths }`. */
export type Exported = Result<'typst_export'>
