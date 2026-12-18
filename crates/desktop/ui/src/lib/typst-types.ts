// Design 250 §1–2: the typst wire types, imported by the UI only through this module so the generated bindings
// (`rpc/bindings/method.typst.*`) can change shape in one place.
export type { Appearance, Layout, Theme, VirtualFile } from '@/rpc/bindings/method.typst.input'
export type { CompileOutput, Diag, Note, Page } from '@/rpc/bindings/method.typst.output'
