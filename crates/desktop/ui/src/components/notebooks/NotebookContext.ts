import { useQuerySupport } from '@/rpc/capabilities'
import { createContext, useContext } from 'react'
import { create } from 'zustand'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useMemoryDefaults } from '@/lib/memoryDefaults'
import { useNotebook, useNotebookChats } from '@/components/notebooks/useNotebook'
import { resolveDefaultProject } from '@/lib/cross-space'
import { type DraftPick, PLAIN_OPTIONS, useDrafts } from '@/lib/drafts'
import { lastProject, useActiveLens } from '@/lib/lens'
import { remembered, useContextDefaults } from '@/lib/notebook-context'
import { type ContextApi, notebookKeys, useContextApi } from '@/lib/notebooks-rpc'
import { queryKeys, useApi } from '@/lib/rpc'
import type { CreateSessionOptions } from '@/rpc/bindings/method.sessionsync.input'
import type { DocSummary, EndlessConfig, MemoryMode } from "@/rpc/bindings/method.agent.output"

/**
 * 144 §8: provided by a notebook's chat column around its transcript so each assistant message can offer
 * **Save answer as note** / **Promote into "<note>" ▾**. `notes` = the notebook's notes (titles for the menu);
 * `onChanged` = the Notes column refreshes after a save/promote. `null` outside a notebook.
 */
export type NotebookChat = { notebook: string; notes: readonly DocSummary[]; onChanged(): void }

export const NotebookContext = createContext<NotebookChat | null>(null)

export const useNotebookChat = (): NotebookChat | null => useContext(NotebookContext)

// 144 §8: the server lists a notebook's chats; this device remembers only which thread is open per notebook.
const KEY = 'notebook-chat'
type Saved = Record<string, string | null | undefined>

function load(): Saved {
  try {
    return JSON.parse(globalThis.localStorage?.getItem(KEY) ?? '{}') as Saved
  } catch {
    return {}
  }
}

/**
 * `open`: the thread shown per notebook (persisted). `memory` (157 D3): the context-mode choice of the notebook's
 * *new* chat, NewChatPane's semantics — `undefined` = the engine chat default (`memory_defaults_get().chat`, fallback
 * legacy `default_chat`), remembered for that draft only: `set` (a thread opened, created, or **New chat**) forgets
 * it. Memory only, never stored.
 */
export const useOpenThread = create<{
  open: Saved
  memory: Record<string, MemoryMode | undefined>
  set(notebook: string, session: string | null): void
  setMemory(notebook: string, mode: MemoryMode): void
}>()((set, get) => ({
  open: load(),
  memory: {},
  set(notebook, session) {
    const open = { ...get().open, [notebook]: session }
    localStorage.setItem(KEY, JSON.stringify(open))
    const { [notebook]: _, ...memory } = get().memory
    set({ open, memory })
  },
  setMemory(notebook, mode) {
    set({ memory: { ...get().memory, [notebook]: mode } })
  },
}))

/**
 * 144 wave 2 §5.1: the notebook chat's current session — what the dial writes to and the estimate reads. The
 * sources and notes columns are the chat column's siblings (not its children), so they derive it the same way the
 * chat column does: the remembered thread, else the newest chat; `null` = a new thread not yet started.
 */
export function useNotebookSession(notebook: string): string | null {
  const remembered = useOpenThread((s) => s.open[notebook])
  const chats = useNotebookChats(notebook).data
  return remembered === undefined ? (chats?.[0]?.id ?? null) : remembered
}

/** §5.1 W-g: this device's remembered dial positions become `session`'s rows (a new thread, however it was created). */
export const applyContextDefaults = (ctx: ContextApi, session: string, notebook: string): Promise<unknown> =>
  Promise.all(remembered(useContextDefaults.getState().defaults, notebook).map((r) => ctx.notebook_context_set(session, r.item, r.kind, r.level)))

/**
 * 157 D2: the `create_session` arguments of a notebook thread the dial creates before the first send — the draft's
 * model and effort pick (148 R1, the same pick the composer's path spends) and the chosen context `memory` mode,
 * bound to the notebook. Pure, so both creation paths are provable.
 */
export function ensureCreateOptions(
  notebook: string,
  pick: DraftPick,
  memory: MemoryMode,
  project?: string | null,
): CreateSessionOptions & { notebook: string } {
  return {
    ...PLAIN_OPTIONS,
    notebook,
    ...(project !== undefined ? { project } : {}),
    model: pick.model,
    effort: pick.effort,
    memory,
  }
}

/**
 * 144 wave 2 §5.1 (Z2): a dial touched before the first message needs a thread to write to, or the first turn would
 * run on the default rule. Creates the notebook-bound durable session (`create_session { notebook }` — the same
 * binding the composer's first send gets through `session_set_notebook`) with the draft's model, effort and context
 * mode choice (157 D2), titles it like the composer does, remembers it as the open thread (the composer re-keys onto
 * it, so the first message lands there), spends the pick, writes the device defaults to it and refreshes the chat list.
 * Answers the existing thread when there is one.
 */
export function useEnsureNotebookSession(notebook: string): () => Promise<string> {
  const api = useApi()
  const ctx = useContextApi()
  const qc = useQueryClient()
  const activeLens = useActiveLens()
  const session = useNotebookSession(notebook)
  const nbData = useNotebook(notebook).data
  const title = nbData?.doc.title
  const hostProject = nbData?.project ?? nbData?.doc.project ?? null
  const remember = useOpenThread((s) => s.set)
  const defaults = useMemoryDefaults()
  const settings = useEndlessSettings()
  return async () => {
    if (session) return session
    const targetProject = resolveDefaultProject(activeLens, {
      hostProject,
      lastProject: lastProject(activeLens.id),
    })
    // The context mode choice as it stands when the dial is touched (the picker may have moved since this render).
    const defaultMode: MemoryMode = defaults.data?.chat ?? (settings?.default_chat ? 'endless' : 'epochs')
    const chosen: MemoryMode = useOpenThread.getState().memory[notebook] ?? defaultMode
    const open = await api.create_session(ensureCreateOptions(notebook, useDrafts.getState().pick, chosen, targetProject))
    useDrafts.getState().resetPick()
    remember(notebook, open.session)
    if (title) await api.rename_session(open.session, title)
    await applyContextDefaults(ctx, open.session, notebook)
    void qc.invalidateQueries({ queryKey: notebookKeys.chats(notebook) })
    return open.session
  }
}

/** 157 D3: `agent.endless` (NewChatPane's read): `default_chat` is what a new chat's ∞ switch starts at, `model` the compactor line; `undefined` until read. */
export function useEndlessSettings(): EndlessConfig | undefined {
  const canQuery1 = useQuerySupport(["endless_settings_get"])
  const api = useApi()
  return useQuery({ enabled: canQuery1, queryKey: queryKeys.endlessSettings, queryFn: () => api.endless_settings_get() }).data
}
