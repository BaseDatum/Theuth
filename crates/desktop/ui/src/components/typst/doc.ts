// Design 250 §7: one open `.typ` document — its engine session, the editor text and the last good pages. Framework-free
// (the pane reads it through `useTypstDoc`) so the update pacing is testable with fake timers.
//
// Pacing: an edit (re)arms a 150 ms timer; when it fires the text goes out with `typst_doc_update` unless a request is
// already in flight, in which case the newest text goes out the moment that one settles. Never more than one request
// outstanding; intermediate texts are skipped, the latest always wins.
import type { CompileOutput, Diag, Note, Page } from '@/lib/typst-types'
import type { ExportFormat, Exported, TypstDocRpc } from './rpc'

export const DEBOUNCE_MS = 150

/** A newer (or different) version of the document than the one being edited, waiting for the user. */
export type PendingVersion = { callId: string; version: number; agent: boolean }

export type DocView = {
  status: 'opening' | 'ready' | 'failed'
  /** Why `typst_doc_open` failed. */
  openError: string | null
  name: string
  version: number
  /** The editor's text. */
  source: string
  /** The text as last opened or saved: `source !== base` is an unsaved edit. */
  base: string
  /** The last good compile's pages; a failing compile leaves them in place. */
  pages: Page[]
  diagnostics: Diag[]
  /** Whether the newest compile succeeded. */
  ok: boolean
  /** A transport failure of the newest update (the pages stay). */
  updateError: string | null
  millis: number
  slides: boolean
  notes: Note[]
  compiling: boolean
  saving: boolean
  pending: PendingVersion | null
}

/**
 * The newest pages, reusing the previous `Page` object wherever the hash is unchanged (so a memoised page does not
 * re-render) and filling `svg: ""` — the engine's "you already have this one" — from the previous copy.
 */
export function mergePages(prev: readonly Page[], next: readonly Page[]): Page[] {
  const byHash = new Map(prev.map((p) => [p.hash, p]))
  return next.map((p) => {
    const old = byHash.get(p.hash)
    if (!old || (p.svg !== '' && p.svg !== old.svg)) return p
    return old.index === p.index && old.widthPt === p.widthPt && old.heightPt === p.heightPt ? old : { ...p, svg: old.svg }
  })
}

const message = (e: unknown) => (e instanceof Error ? e.message : String(e))

export class TypstDoc {
  #rpc: TypstDocRpc
  #view: DocView
  #listeners = new Set<() => void>()
  #session: string | null = null
  /** The text the engine last received. */
  #sent: string | null = null
  #timer: ReturnType<typeof setTimeout> | undefined
  #inFlight: Promise<void> | null = null
  /** Bumped by every open and by `dispose`: replies of an older generation are dropped. */
  #gen = 0
  /** The version being opened, so a second notice of it does not reopen. */
  #opening: number | null = null
  #disposed = false

  constructor(rpc: TypstDocRpc, init: { name: string; version: number }) {
    this.#rpc = rpc
    this.#view = {
      status: 'opening', openError: null, name: init.name, version: init.version, source: '', base: '', pages: [],
      diagnostics: [], ok: true, updateError: null, millis: 0, slides: false, notes: [], compiling: false, saving: false,
      pending: null,
    }
  }

  get view(): DocView {
    return this.#view
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener)
    return () => this.#listeners.delete(listener)
  }

  getSnapshot = (): DocView => this.#view

  #set(patch: Partial<DocView>) {
    if (this.#disposed) return
    this.#view = { ...this.#view, ...patch }
    for (const l of this.#listeners) l()
  }

  /** The compile result over the current view: pages only from a successful compile. */
  #apply(out: CompileOutput): Partial<DocView> {
    const good = out.ok ? { pages: mergePages(this.#view.pages, out.pages), slides: out.slides, notes: out.notes } : {}
    return { ...good, ok: out.ok, diagnostics: out.diagnostics, millis: out.millis, updateError: null }
  }

  /** Open `callId` (an artifact record) in a fresh engine session, closing the current one. */
  async open(callId: string, version?: number): Promise<void> {
    const gen = ++this.#gen
    this.#opening = version ?? null
    this.#clearTimer()
    this.#closeSession()
    this.#set({ status: 'opening', openError: null, pending: null })
    let r
    try {
      r = await this.#rpc.open(callId)
    } catch (e) {
      if (gen === this.#gen) this.#set({ status: 'failed', openError: message(e) })
      return
    } finally {
      if (gen === this.#gen) this.#opening = null
    }
    if (gen !== this.#gen) {
      void this.#rpc.close(r.session).catch(() => {})
      return
    }
    this.#session = r.session
    this.#sent = r.source
    this.#set({ status: 'ready', name: r.name, version: r.version, source: r.source, base: r.source, ...this.#apply(r.output) })
  }

  /** The user typed: the text is the editor's now, the engine's after the debounce. */
  edit(source: string) {
    if (source === this.#view.source) return
    this.#set({ source })
    this.#clearTimer()
    this.#timer = setTimeout(() => {
      this.#timer = undefined
      this.#pump()
    }, DEBOUNCE_MS)
  }

  #clearTimer() {
    clearTimeout(this.#timer)
    this.#timer = undefined
  }

  /** Send the newest text unless it is already the engine's or a request is outstanding. */
  #pump() {
    const session = this.#session
    if (this.#inFlight || !session) return
    const text = this.#view.source
    if (text === this.#sent) return
    this.#sent = text
    const gen = this.#gen
    this.#set({ compiling: true })
    this.#inFlight = this.#rpc.update(session, text).then(
      (out) => {
        if (gen === this.#gen) this.#set(this.#apply(out))
      },
      (e) => {
        if (gen === this.#gen) this.#set({ updateError: message(e) })
      },
    ).finally(() => {
      this.#inFlight = null
      if (gen !== this.#gen) return
      // Edits made while it was out: their timer already fired (or is still running and will pump itself).
      if (this.#timer === undefined && this.#view.source !== this.#sent) this.#pump()
      else if (!this.#inFlight) this.#set({ compiling: false })
    })
  }

  /** Every edit delivered: no timer armed, nothing in flight, the engine holds the editor's text. */
  async #drain() {
    this.#clearTimer()
    for (;;) {
      if (!this.#inFlight) this.#pump()
      const pending = this.#inFlight
      if (!pending) return
      await pending
    }
  }

  /** `typst_doc_save`: the engine's text becomes a new version; the editor is clean at that text. */
  async save(): Promise<void> {
    const session = this.#session
    if (!session) return
    this.#set({ saving: true })
    try {
      await this.#drain()
      const saved = this.#sent ?? this.#view.source
      const r = await this.#rpc.save(session)
      this.#set({ base: saved, version: r.version })
    } finally {
      this.#set({ saving: false })
    }
  }

  /** `typst_export` of the current text; `page` (0-based) picks one page of a PNG/SVG export. */
  async export(format: ExportFormat, page?: number): Promise<Exported | null> {
    const session = this.#session
    if (!session) return null
    await this.#drain()
    return this.#rpc.export(session, format, page)
  }

  /** Source position under a point of a page (pt from its top-left), or `null` where nothing maps. */
  async jump(page: number, xPt: number, yPt: number): Promise<{ line: number; col: number } | null> {
    const session = this.#session
    if (!session) return null
    return this.#rpc.jump(session, page, xPt, yPt)
  }

  /**
   * Another version of this document exists (the agent showed one, or the host switched versions): taken at once when
   * the editor is clean, else held as `pending` for the user's Reload. The version already open or opening is ignored.
   */
  offer(next: PendingVersion) {
    if (next.version === this.#view.version || next.version === this.#opening) return
    if (this.#view.pending?.version === next.version) return
    if (next.agent && next.version < this.#view.version) return
    if (this.#view.status === 'ready' && this.#view.source !== this.#view.base) this.#set({ pending: next })
    else void this.open(next.callId, next.version)
  }

  /** Take the pending version, dropping the unsaved edit. */
  reload() {
    const p = this.#view.pending
    if (p) void this.open(p.callId, p.version)
  }

  /** Keep editing; the pending version stays available from the version list. */
  dismissPending() {
    this.#set({ pending: null })
  }

  #closeSession() {
    const session = this.#session
    this.#session = null
    this.#sent = null
    if (session) void this.#rpc.close(session).catch(() => {})
  }

  dispose() {
    this.#gen++
    this.#clearTimer()
    this.#closeSession()
    this.#disposed = true
    this.#listeners.clear()
  }
}
