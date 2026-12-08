import { Capability, useQuerySupport } from '@/rpc/capabilities'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Brain, ChevronLeft, ChevronRight, Eye, RotateCcw, Sparkles } from 'lucide-react'
import { type ReactElement, useEffect, useMemo, useRef, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { routed } from '@/lib/owner'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger } from '@/components/ui/dialog'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useDraftTarget, useDrafts } from '@/lib/drafts'
import { harnessCurrent, harnessGroups, harnessOptionsKey } from '@/lib/harness-options'
import { rememberHarnessOptions, useHarnessOptionsCache } from '@/lib/harness-options-cache'
import { isHarnessSession, sessionCaps } from '@/lib/sessionCaps'
import { useMesh } from '@/components/tasks/queries'
import { isMachineName, type Placement, placement, realModel } from '@/lib/remote-model'
import { useTouchLayout } from '@/lib/mobile'
import { usePanes } from '@/lib/panes'
import { cn } from '@/lib/utils'
import { queryKeys, useApi } from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { on, useSessionField, useSessions } from '@/store/sessions'
import type { ConfigOption } from "@/rpc/bindings/method.agent.output"
import type { ModelInfo } from "@/rpc/bindings/method.agent.output"
import { useAdvisor, useSetAdvisor } from './advisor'
import { useKnowledgeHarvester, useKnowledgeHarvesterDefault, useSetKnowledgeHarvester } from './knowledge-harvester'
import { ModelPicker, QuietModelTrigger, stubModel } from './ModelPicker'
import { LABEL_CHROME, modelLabels, modelStep, textWidth } from './model-label'
import { modelRequirements } from './requirements'
import { surfaceOf } from './slash'

export { harnessCurrent, harnessGroups } from '@/lib/harness-options'

/**
 * 127 §6: a phone's keyboard hides the lower half of a centred dialog (the search input focuses on open), so on
 * touch the dialog hugs the top of the visible band and its list fills the rest; the `--visible-band` variable is
 * the visual-viewport height `lib/viewport.ts` maintains (page scroll undone, so a top-anchored `fixed` element sits
 * at the top of the band). Desktop / iPad with a hardware keyboard stay centred.
 * 125 F2: the `Command` root is `h-full`, which inside the band-capped column claimed the whole band and pushed the
 * Advisor row under the keyboard; `picker` lets it shrink and `footer` pins the row as the band's last row.
 */
export function dialogPlacement(touch: boolean): { content: string; list: string; picker: string; footer: string } {
  if (!touch) return { content: '', list: '', picker: '', footer: '' }
  return {
    content: 'top-[max(0.5rem,env(safe-area-inset-top))] translate-y-0 flex max-h-[calc(var(--visible-band)-1rem)] flex-col',
    list: 'max-h-none min-h-0 flex-1',
    picker: 'h-auto min-h-0 flex-1',
    footer: 'shrink-0',
  }
}

/** 127 §4: the engine-wide favorites and the toggle every picker surface shares (composer, dialog, forms). */
export function useFavorites(): { favorites: string[]; toggleFavorite(id: string): Promise<void> } {
  const api = useApi()
  const info = useConnection((s) => s.info)
  const favorites = info?.favorite_models ?? []
  const toggleFavorite = async (id: string) => {
    try {
      const models = await api.set_model_favorite(id, !favorites.includes(id))
      const conn = useConnection.getState()
      if (conn.info) conn.setInfo({ ...conn.info, favorite_models: models })
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  return { favorites, toggleFavorite }
}

/**
 * Where this chat runs (`placement`): a chat homed on another engine, or a helper spawned on a node. The engine whose
 * catalog its models come from, the machine to name beside the model, and the names that are never a model.
 */
export function usePlacement(session: string | null): Placement & { settled: boolean } {
  const canQuery = useQuerySupport(["list_sessions"])
  const api = useApi()
  const sessions = useQuery({ queryKey: queryKeys.sessions, queryFn: () => api.list_sessions(), enabled: canQuery && (!!session) })
  const mesh = useMesh()
  const agent = useSessionField(session ?? '', 'agent')
  const row = session ? sessions.data?.find((r) => r.id === session) : undefined
  // Answered (or never asked: disabled): until then a node child is indistinguishable from a harness one.
  const answered = (q: { status: string; fetchStatus: string }) => q.status !== 'pending' || q.fetchStatus === 'idle'
  const settled = answered(sessions) && answered(mesh)
  return useMemo(() => ({ ...placement(row, agent ?? row?.agent, mesh.data), settled }), [row, agent, mesh.data, settled])
}

/** 183 §12.2 / §5.6: the catalog of the engine that would run this chat — a remote session's owner, a node child's machine,
 * or the new chat's machine — via `list_models(engine)`; this engine's own list otherwise (the shared `queryKeys.models`
 * entry). A machine's name is never a model in it: a stray entry named after one is dropped. */
export function useModels(session: string | null, enabled = true, targetEngine?: string | null): ModelInfo[] {
  const canQuery1_2 = useQuerySupport(["list_models"])
  const api = useApi()
  const where = usePlacement(session)
  const draft = useDraftTarget((s) => s.engine)
  const engine = session ? where.engine : (targetEngine !== undefined ? targetEngine : draft)
  const { data = [] } = useQuery({ queryKey: engine ? [...queryKeys.models, engine] : queryKeys.models, queryFn: () => api.list_models(engine), enabled: canQuery1_2 && (enabled) })
  return useMemo(() => data.filter((m) => !isMachineName(m.id, where.names) && !isMachineName(m.name, where.names)), [data, where.names])
}

type Props = {
  session: string | null
  /** 157 D1: this picker's pane is the page's own (a notebook's chat column) — `/model` opens it whatever `usePanes` focuses. */
  own?: boolean
  /** `false`: `/model` never opens this one (a second picker of a draft another picker already answers for). */
  slash?: boolean
  /** The px the composer bar leaves the label (its slot, measured); the label shortens in steps to fit. Unset: full. */
  room?: number
  /** Explicit target engine for a draft (`session === null`), overriding `useDraftTarget` (e.g. a node terminal composer). */
  targetEngine?: string | null
}

/** The picker's state shared by the composer's label, its popover and its touch dialog. */
export type Model = {
  agent: string | null | undefined
  /** 141: a watch-only harness subagent — the label is the harness's model (or `—`), nothing opens. */
  watching: boolean
  harnessModel: string | null | undefined
  model: string | undefined
  effort: string | null | undefined
  models: ModelInfo[]
  current: ModelInfo | undefined
  /** The shown name: the model's, else its id. */
  name: string
  setModel(id: string): Promise<void>
  setEffort(level: string | null): Promise<void>
  favorites: string[]
  /** Star / unstar `id` (127); the menu stays open, the list re-renders from the reply and the event. */
  toggleFavorite(id: string): Promise<void>
  /**
   * An ACP child's harness options (75 §8); `undefined` until loaded. A refetch that fails (the process is parked or gone)
   * keeps the last options, so the picker stays; `null` only when they never loaded and the process is gone.
   */
  harness: ConfigOption[] | null | undefined
  /** Option id → value queued for the turn's end (`set_harness_option` answered `pending`). */
  pending: Record<string, string>
  setHarnessOption(configId: string, value: string): Promise<void>
  /** `resume_child` (75 §10): set only while an idle ACP child's harness process is not answering; restarts it in the stored session context. */
  resume: (() => Promise<void>) | null
  /** Closes whichever surface showed the picker: the picker's `onClose` (an effort chip, or a model without levels). */
  done(): void
}

/** Reads of `harness_options` after a successful `resume_child` (the harness process connects a moment later). */
const RESUME_READ_RETRIES = 8
const RESUME_READ_DELAY = 500

/** The px the Resume button beside the picker takes from the label's room (icon, gap, text, padding). */
const RESUME_ROOM = 84

/** `done` closes whichever surface showed the picker; the picker calls it once the choice is complete. */
function useModel({ session, targetEngine }: Props, done: () => void): Model {
  const canQuery2 = useQuerySupport(["harness_options"])
  const api = useApi()
  const qc = useQueryClient()
  const info = useConnection((s) => s.info)
  const sessionModel = useSessionField(session ?? '', 'model')
  const sessionEffort = useSessionField(session ?? '', 'effort')
  const sliceAgent = useSessionField(session ?? '', 'agent')
  const draftHarness = useDrafts((s) => s.settings.create?.harness ?? null)
  const agent = session ? sliceAgent : draftHarness
  const harnessModel = useSessionField(session ?? '', 'harnessModel')
  const running = useSessionField(session ?? '', 'running')
  // 141 §9.2(d): a watch-only child is the harness's — its model is shown, never picked; no `harness_options`/`resume_child` calls.
  const watching = useSessionField(session ?? '', 'kind') === 'observed'
  // 148 R1: the draft shows its own pick, else the engine's live defaults (`DefaultModelChanged` / `DefaultEffortChanged` keep them current).
  const pick = useDrafts((s) => s.pick)
  const where = usePlacement(session)
  const node = where.node
  // A chat on another machine shows what that machine runs: a node child's `harness_model`, else the row's own `model` —
  // never this engine's default, never a machine's name (stored rows hold the node's name in `agent` and `model`).
  const model = session && where.machine ? realModel(node ? harnessModel : sessionModel, where.names) : (session ? sessionModel : pick.model) ?? info?.default_model
  const effort = session ? sessionEffort : (pick.effort ?? info?.default_effort)
  const models = useModels(session, (!agent && !watching) || node, targetEngine)
  const current = models.find((m) => m.id === model)
  const acp = !!agent && !!session && !watching
  // A node child has no harness options to read or set: its row's `agent` is the node's name, not a harness.
  const harnessLive = acp && !node && where.settled
  const draftAcp = !session && isHarnessSession(agent)
  const cachedHarness = useHarnessOptionsCache((s) => (draftAcp ? (s.by[agent.trim()] ?? null) : null))
  const loadOptions = async () => {
    const options = await api.harness_options(session ?? '')
    if (agent) rememberHarnessOptions(agent, options)
    return options
  }
  const { data: liveHarness, isError } = useQuery({
    queryKey: harnessOptionsKey(session ?? ''),
    queryFn: loadOptions,
    enabled: canQuery2 && (harnessLive),
    retry: false,
  })
  useEffect(() => {
    if (harnessLive && agent && liveHarness && liveHarness.length > 0) rememberHarnessOptions(agent, liveHarness)
  }, [harnessLive, agent, liveHarness])
  const draftHarnessOptions = useMemo(() => {
    if (!draftAcp || !cachedHarness) return null
    const { model: modelOpt, effort: effortOpt } = harnessGroups(cachedHarness)
    const pickedModel = pick.model && modelOpt?.options.some((v) => v.value === pick.model) ? pick.model : null
    const pickedEffort = pick.effort && effortOpt?.options.some((v) => v.value === pick.effort) ? pick.effort : null
    if (!pickedModel && !pickedEffort) return cachedHarness
    return cachedHarness.map((opt) => {
      if (modelOpt && opt.id === modelOpt.id && pickedModel) return { ...opt, current: pickedModel }
      if (effortOpt && opt.id === effortOpt.id && pickedEffort) return { ...opt, current: pickedEffort }
      return opt
    })
  }, [draftAcp, cachedHarness, pick.model, pick.effort])
  const [pending, setPending] = useState<Record<string, string>>({})
  useEffect(() => {
    if (!harnessLive) return
    const refresh = (e: { session: string }) => {
      if (e.session !== session) return
      void qc.invalidateQueries({ queryKey: harnessOptionsKey(session) })
    }
    const offs = [on("agent.events@1", 'HarnessModelChanged', refresh), on("agent.events@1", 'TurnFinished', (e) => (refresh(e), setPending({})))]
    return () => offs.forEach((off) => off())
  }, [harnessLive, session, qc])
  // 148 R1: a pick applies to this chat only. In a session the engine switches that session (`set_model` with a
  // session never touches the default); in the draft it is kept locally until the first send creates the session.
  const setModel = async (id: string) => {
    if (!session) {
      // An effort the new model does not offer would reject the create: fall back to the default.
      const effort = pick.effort && models.find((m) => m.id === id)?.efforts.includes(pick.effort) ? pick.effort : null
      return useDrafts.getState().setPick({ model: id, effort })
    }
    try {
      await routed(session, async () => {
        const info = await api.set_model(session, id, true)
        if (info?.id) {
          // A node child's `model` column holds the node's name: the node's answer is its `harness_model`.
          const event = node ? ({ type: 'HarnessModelChanged', session, model: info.id } as const) : ({ type: 'ModelChanged', session, model: info.id } as const)
          useSessions.getState().applyEvents([event])
        }
        void qc.invalidateQueries({ queryKey: queryKeys.sessions })
      })
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  const setEffort = async (level: string | null) => {
    if (!session) return useDrafts.getState().setPick({ effort: level })
    try {
      await routed(session, async () => {
        await api.set_effort(session, level, true)
        useSessions.getState().applyEvents([{ type: 'EffortChanged', session, effort: level }])
      })
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  const setHarnessOption = async (configId: string, value: string) => {
    if (!session) {
      if (!cachedHarness) return
      const { model: modelOpt, effort: effortOpt } = harnessGroups(cachedHarness)
      if (modelOpt && configId === modelOpt.id) {
        const currentEffort = useDrafts.getState().pick.effort
        const nextEffort = currentEffort && effortOpt?.options.some((v) => v.value === currentEffort) ? currentEffort : null
        useDrafts.getState().setPick({ model: value, effort: nextEffort })
      } else if (effortOpt && configId === effortOpt.id) {
        useDrafts.getState().setPick({ effort: value })
      }
      return
    }
    try {
      const r = await api.set_harness_option(session, configId, value)
      qc.setQueryData(harnessOptionsKey(session), r.options)
      if (agent) rememberHarnessOptions(agent, r.options)
      if (r.pending) {
        setPending((p) => ({ ...p, [configId]: value }))
        toast(`${configId} → ${value} after this turn`)
      }
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  const resume = async () => {
    if (!session) return
    try {
      const r = await api.resume_child(session)
      // The relaunched harness connects after `resume_child` answers: read the options until it does, so a press that
      // succeeded never leaves the options unread (and the Resume button up).
      const key = harnessOptionsKey(session)
      await qc.cancelQueries({ queryKey: key })
      // A read that never succeeds stays in the query's error state: the Resume button remains for another press.
      void qc.fetchQuery({ queryKey: key, queryFn: loadOptions, staleTime: 0, retry: RESUME_READ_RETRIES, retryDelay: RESUME_READ_DELAY }).catch(() => {})
      // 146 D8: the engine says whether there was interrupted work to continue.
      toast(r === 'prompted' ? 'resuming the interrupted task' : 'reconnected; the harness was idle, nothing to continue')
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  const { favorites, toggleFavorite } = useFavorites()
  return {
    favorites,
    toggleFavorite,
    // A node child's `agent` is the node's name, not a harness: it is switched like a native session (the node owns it).
    agent: node ? null : agent,
    watching,
    harnessModel,
    model,
    effort,
    models,
    current,
    setModel,
    setEffort,
    name: current?.name ?? model ?? (where.machine ? '—' : 'Model'),
    // A failed refetch keeps the query's last data: the picker stays on the options it had.
    harness: draftAcp ? draftHarnessOptions : (liveHarness ?? (isError ? null : undefined)),
    pending,
    setHarnessOption,
    resume: harnessLive && !running && isError ? resume : null,
    done,
  }
}

/**
 * 75 §8 through the standard picker: the harness's model options are the rows (provider = the value's `provider/`
 * prefix, else the harness) and its thought_level option the chips under the current one — every value verbatim, no
 * Default chip. A value queued for the turn's end reads `<name> · after this turn`. A harness with no model select gets
 * one row for whatever it runs, so its chips still have a home. Every row carries the thought_level values as its levels,
 * so a pick keeps the picker open on the chips (a queued model counts as the picked one).
 */
export function HarnessPicker({ m, className, listClassName, resumeRow }: { m: Model; className?: string; listClassName?: string; resumeRow?: boolean }) {
  const { model, effort } = harnessGroups(m.harness ?? [])
  const agent = m.agent ?? 'harness'
  const named = (option: ConfigOption, v: { name: string; value: string }) => (v.value === m.pending[option.id] ? `${v.name} · after this turn` : v.name)
  const levels = effort ? effort.options.map((v) => v.value) : []
  const models = (model ? model.options.map((v) => stubModel(v.value, named(model, v), v.value.includes('/') ? v.value.split('/')[0]! : agent)) : [stubModel(agent, m.harnessModel ?? agent, agent)]).map((r) => ({ ...r, efforts: levels }))
  const picker = (
    <ModelPicker
      models={models}
      model={model ? (m.pending[model.id] ?? model.current) : agent}
      onSelect={(v) => model && void m.setHarnessOption(model.id, v)}
      onClose={m.done}
      effort={
        effort && {
          levels,
          labels: Object.fromEntries(effort.options.map((v) => [v.value, named(effort, v)])),
          current: effort.current,
          required: true,
          onSelect: (v) => v !== null && void m.setHarnessOption(effort.id, v),
        }
      }
      className={className}
      listClassName={listClassName}
    />
  )
  // The icon step has no room beside the trigger: Resume is the picker's own last row there.
  if (!resumeRow || !m.resume) return picker
  return (
    <>
      {picker}
      <button type="button" className={`${LEAD_ROW} border-t border-border-subtle text-fg-tertiary`} title="restart the harness process in this session's stored context (session/load)" onClick={() => void m.resume?.()}>
        <RotateCcw className="size-4 opacity-70" />
        Resume
      </button>
    </>
  )
}

/** `agent · <current model>` for the label; a queued model shows as `→ value (after this turn)`. */
function harnessLabel(m: Model): string {
  const { model } = harnessGroups(m.harness ?? [])
  const current = harnessCurrent(model, model && m.pending[model.id]) ?? m.harnessModel
  return current ? `${m.agent} · ${current}` : (m.agent ?? '')
}

/**
 * Pure: does `/model` (`theuth:open`) address this picker? The focused pane's (a draft pane counts as focused when it
 * is the route's own), or (157 D1) one that is its page's own — a notebook's chat column, which no split pane focuses.
 */
export const slashTarget = (session: string | null, focused: string | null, own: boolean): boolean => own || session === null || focused === session

/** `/model` opens the focused pane's picker (`slashTarget`). */
function useOpenOnSlash({ session, own = false, slash = true }: Props, open: () => void) {
  const focused = usePanes((s) => slash && slashTarget(session, s.focused, own))
  const latest = useRef(open)
  latest.current = open
  useEffect(() => {
    if (!focused) return
    const on = (e: Event) => surfaceOf(e) === 'model' && latest.current()
    window.addEventListener('theuth:open', on)
    return () => window.removeEventListener('theuth:open', on)
  }, [focused])
}

/** 125 §8.2: the pill's `Change model…` opens this session's picker on the Advisor level. */
export const openAdvisorPicker = (session: string) => window.dispatchEvent(new CustomEvent('theuth:open-advisor', { detail: { session } }))

function useOpenAdvisor(session: string | null, open: () => void) {
  const latest = useRef(open)
  latest.current = open
  useEffect(() => {
    if (!session) return
    const on = (e: Event) => (e as CustomEvent<{ session: string }>).detail.session === session && latest.current()
    window.addEventListener('theuth:open-advisor', on)
    return () => window.removeEventListener('theuth:open-advisor', on)
  }, [session])
}

/** The plain-button look of 124's lead rows, for the rows outside the picker's own `Command`. */
const LEAD_ROW = 'flex w-full cursor-default items-center gap-2 px-3 py-2 text-sm outline-hidden select-none hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent pointer-coarse:min-h-11'

/**
 * 125 §8.1: the Advisor level — 124's picker over the same catalog with `Off` as the lead row and the advisor model's
 * effort levels; a pick calls `set_advisor` (never `set_model`, so the session's own default is untouched).
 */
export function AdvisorCommand({ session, m, onBack, className, listClassName }: { session: string; m: Model; onBack(): void; className?: string; listClassName?: string }) {
  const status = useAdvisor(session)
  const set = useSetAdvisor(session)
  const pending = useDrafts((s) => s.settings.create?.advisor)
  const effort = session ? status?.effort : pending?.[1]
  const model = session ? (status && status.state !== 'off' ? (status.model ?? undefined) : undefined) : pending?.[0]
  const current = m.models.find((x) => x.id === model)
  const pick = (vars: { model: string | null; effort: string | null }) => {
    if (!session) useDrafts.getState().setCreate({ advisor: vars.model ? [vars.model, vars.effort] : null })
    else set.mutate(vars)
  }
  return (
    <div className="flex min-h-0 flex-col">
      <button type="button" className={`${LEAD_ROW} border-b border-border-subtle`} onClick={onBack}>
        <ChevronLeft className="size-4 opacity-70" />
        Back
        <span className="ml-auto text-xs text-fg-tertiary">Advisor</span>
      </button>
      <ModelPicker
        models={m.models}
        model={model}
        none={{ value: 'off', label: 'Off' }}
        extra={model && !current ? [model] : undefined}
        onSelect={(id) => pick({ model: id === 'off' ? null : id, effort: id === model ? effort ?? null : null })}
        onClose={m.done}
        effort={current && current.efforts.length > 0 ? { levels: current.efforts, current: effort, onSelect: (lvl) => pick({ model: model ?? null, effort: lvl }) } : undefined}
        favorites={m.favorites}
        onToggleFavorite={(id) => void m.toggleFavorite(id)}
        className={className}
        listClassName={listClassName}
      />
    </div>
  )
}

/** `Advisor · <model name | Off> ›` under the picker; draft choices ride in `create_session`. */
function AdvisorRow({ session, models, onOpen, className }: { session: string; models: ModelInfo[]; onOpen(): void; className?: string }) {
  const status = useAdvisor(session)
  const pending = useDrafts((s) => s.settings.create?.advisor)
  const draftHarness = useDrafts((s) => s.settings.create?.harness ?? null)
  const locked = useDrafts((s) => s.opening !== null || s.settings.create?.retention === 'private')
  if (session && !status) return null
  if (!session && !sessionCaps(draftHarness).can('advisor')) return null
  const model = session ? (status?.state === 'off' ? null : status?.model) : pending?.[0]
  const name = model ? models.find((x) => x.id === model)?.name ?? model : 'Off'
  return (
    <button type="button" disabled={!session && locked} className={cn(LEAD_ROW, 'border-t border-border-subtle disabled:opacity-50', className)} onClick={onOpen}>
      <Eye className="size-4 opacity-70" />
      <span className="truncate">Advisor · {name}</span>
      <ChevronRight className="ml-auto size-4 opacity-70" />
    </button>
  )
}

/**
 * The Knowledge harvester level: the model the knowledge harvest writes memories with. `Default · <name>` (Settings ›
 * Models › Helpers, else the chat's own model) leads; a pick is this chat's own (`set_session_knowledge_harvester`),
 * the lead row resets it. Chips only beside the chat's own pick. The draft keeps its pick for creation.
 */
export function KnowledgeHarvesterCommand({ session, m, onBack, className, listClassName }: { session: string; m: Model; onBack(): void; className?: string; listClassName?: string }) {
  const own = useKnowledgeHarvester(session || null)
  const fallback = useKnowledgeHarvesterDefault()
  const set = useSetKnowledgeHarvester(session)
  const pending = useDrafts((s) => s.settings.knowledgeHarvester)
  const model = session ? (own?.model ?? undefined) : pending?.[0]
  const effort = session ? own?.effort : pending?.[1]
  const current = m.models.find((x) => x.id === model)
  const pick = (vars: { model: string | null; effort: string | null }) => {
    if (!session) useDrafts.getState().setSettings({ knowledgeHarvester: vars.model ? [vars.model, vars.effort] : null })
    else set.mutate(vars)
  }
  return (
    <div className="flex min-h-0 flex-col">
      <button type="button" className={`${LEAD_ROW} border-b border-border-subtle`} onClick={onBack}>
        <ChevronLeft className="size-4 opacity-70" />
        Back
        <span className="ml-auto text-xs text-fg-tertiary">Knowledge harvester</span>
      </button>
      <ModelPicker
        models={m.models}
        model={model}
        none={{ value: 'default', label: `Default · ${knowledgeHarvesterDefaultName(fallback, m.models)}` }}
        extra={model && !current ? [model] : undefined}
        onSelect={(id) => pick({ model: id === 'default' ? null : id, effort: id === model ? (effort ?? null) : null })}
        onClose={m.done}
        effort={current && current.efforts.length > 0 ? { levels: current.efforts, current: effort, onSelect: (lvl) => pick({ model: model ?? null, effort: lvl }) } : undefined}
        favorites={m.favorites}
        onToggleFavorite={(id) => void m.toggleFavorite(id)}
        className={className}
        listClassName={listClassName}
      />
    </div>
  )
}

/** The default's shown name, the same in the row and the level: the Helpers pick, else the chat's own model. */
const knowledgeHarvesterDefaultName = (fallback: ModelInfo | null | undefined, models: ModelInfo[]): string =>
  fallback ? (models.find((x) => x.id === fallback.id)?.name ?? fallback.name ?? fallback.id) : 'chat model'

/** `Knowledge harvester · <name>` under the picker, `default` when the chat has no pick of its own. */
function KnowledgeHarvesterRow({ session, models, onOpen, className }: { session: string; models: ModelInfo[]; onOpen(): void; className?: string }) {
  const supported = useQuerySupport(['session_knowledge_harvester', 'set_session_knowledge_harvester', 'knowledge_harvester_model'])
  const own = useKnowledgeHarvester(session || null)
  const fallback = useKnowledgeHarvesterDefault()
  const pending = useDrafts((s) => s.settings.knowledgeHarvester)
  if (!supported || (session && !own)) return null
  const model = session ? own?.model : pending?.[0]
  const name = model ? (models.find((x) => x.id === model)?.name ?? model) : knowledgeHarvesterDefaultName(fallback, models)
  return (
    <button type="button" className={cn(LEAD_ROW, 'border-t border-border-subtle', className)} onClick={onOpen}>
      <Brain className="size-4 opacity-70" />
      <span className="truncate">Knowledge harvester · {name}</span>
      {!model && <span className="shrink-0 text-xs text-fg-tertiary">default</span>}
      <ChevronRight className="ml-auto size-4 opacity-70" />
    </button>
  )
}

/** The cmdk body: providers → models, word search, the current model's effort chips under its row (124 §3); the Advisor (125 §8.1) and Knowledge harvester rows below. */
function ModelCommand({ m, session, advisor, className, listClassName, footerClassName }: { m: Model; session: string | null; advisor: boolean; className?: string; listClassName?: string; footerClassName?: string }) {
  const [level, setLevel] = useState<'model' | 'advisor' | 'knowledgeHarvester'>(advisor ? 'advisor' : 'model')
  if (level === 'advisor') return <AdvisorCommand session={session ?? ''} m={m} onBack={() => setLevel('model')} className={className} listClassName={listClassName} />
  if (level === 'knowledgeHarvester') return <KnowledgeHarvesterCommand session={session ?? ''} m={m} onBack={() => setLevel('model')} className={className} listClassName={listClassName} />
  return (
    <>
      <ModelPicker
        models={m.models}
        model={m.model}
        onSelect={(id) => void m.setModel(id)}
        onClose={m.done}
        effort={m.current && m.current.efforts.length > 0 ? { levels: m.current.efforts, current: m.effort, onSelect: (lvl) => void m.setEffort(lvl) } : undefined}
        favorites={m.favorites}
        onToggleFavorite={(id) => void m.toggleFavorite(id)}
        className={className}
        listClassName={listClassName}
      />
      <AdvisorRow session={session ?? ''} models={m.models} onOpen={() => setLevel('advisor')} className={footerClassName} />
      <KnowledgeHarvesterRow session={session ?? ''} models={m.models} onOpen={() => setLevel('knowledgeHarvester')} className={footerClassName} />
    </>
  )
}

/** The picker in 127 §6's dialog (top of the band): `ComposerModel`'s on touch or mobile (194 D1). */
function PickerDialogContent({ m, session, advisor, resumeRow }: { m: Model; session: string | null; advisor: boolean; resumeRow: boolean }) {
  const compactModal = useTouchLayout()
  const place = dialogPlacement(compactModal)
  const picker = cn('[&_[cmdk-input]]:h-12 **:data-[slot=command-input-wrapper]:h-12', place.picker)
  return (
    <DialogContent showCloseButton={false} className={cn('max-w-sm overflow-hidden p-0 pb-[var(--safe-bottom)]', place.content)}>
      <DialogHeader className="sr-only">
        <DialogTitle>{m.agent ? 'Harness' : 'Model'}</DialogTitle>
        <DialogDescription>{m.agent ? "Pick from the harness's options" : 'Pick the model and effort'}</DialogDescription>
      </DialogHeader>
      {m.agent ? <HarnessPicker m={m} className={picker} listClassName={place.list} resumeRow={resumeRow} /> : <ModelCommand m={m} session={session} advisor={advisor} className={picker} listClassName={place.list} footerClassName={place.footer} />}
    </DialogContent>
  )
}

/** 215 C1: the label's box, shared by the plain-text states so the toolbar never jumps when the harness comes and goes. */
const QUIET = 'h-8 max-w-full min-w-0'

/**
 * 215 C1: the chat model picker — a quiet "Model · effort ⌄" label on the composer's bar, left of talk/mic/send (every
 * `<Composer>` host, the new-chat draft too). As the bar narrows the label shortens in steps (`modelLabels`,
 * `modelStep`: `Opus 5.5`, `Opus`, then a sparkle icon with the full label in its tooltip), opening the cmdk picker upward (desktop popover above the input; on touch 127 §6's top-of-band dialog, 194 D1).
 * The model name with a cmdk-filtered list from `list_models`, the selected model's effort levels as chips under its
 * row, the Advisor and Knowledge harvester rows under the list. A fresh chat keeps its model and effort pick in the UI
 * until submit creates the session (148 R1: never the default). An ACP child (75 §8) gets the same picker over its
 * harness's own options (`HarnessPicker`), which stay after a failed refetch; only a harness whose options never loaded shows `omp · <model>` as plain text, and `Resume` (beside the picker) appears while its process is not answering.
 * `/model`, `/effort` and the ⋯ menu's `Model: …` row open it (`useOpenOnSlash`); the advisor pill opens its Advisor
 * level. Hidden where the engine lacks the model methods, so hosts need no `Capability` of their own.
 */
export function ComposerModel(props: Props) {
  return (
    <Capability required={modelRequirements} hide>
      <ComposerModelBody {...props} />
    </Capability>
  )
}

/** The local tag beside the full label (`LocalTag`: 10 px text, padding and border, the gap). */
const LOCAL_TAG = 36

/** The step for `room` px: the label widths measured in the app's own font (once per label change), then `modelStep`. */
function useLabelStep(room: number | undefined, labels: { full: string; short: string; family: string }, local: boolean) {
  const widths = useMemo((): [number, number, number] => {
    const family = typeof document === 'undefined' ? 'system-ui' : getComputedStyle(document.body).fontFamily || 'system-ui'
    const w = (t: string) => textWidth(t, `13px ${family}`) + LABEL_CHROME
    return [w(labels.full) + (local ? LOCAL_TAG : 0), w(labels.short), w(labels.family)]
  }, [labels.full, labels.short, labels.family, local])
  return room === undefined ? 0 : modelStep(room, widths)
}

function ComposerModelBody(props: Props) {
  const compactModal = useTouchLayout()
  const [open, setOpen] = useState(false)
  // 125 §8.2: opened from the pill → the Advisor level first; a normal open starts on the models level.
  const [advisor, setAdvisor] = useState(false)
  const draftPick = useDrafts((s) => s.pick)
  const m = useModel(props, () => setOpen(false))
  useOpenOnSlash(props, () => setOpen(true))
  useOpenAdvisor(props.session, () => (setAdvisor(true), setOpen(true)))
  const resumeButton = m.resume && (
    <Button variant="ghost" size="sm" className="h-7 shrink-0 gap-1 px-2 text-xs text-fg-tertiary" title="restart the harness process in this session's stored context (session/load)" onClick={() => void m.resume?.()}>
      <RotateCcw className="size-3.5" /> Resume
    </Button>
  )
  const { effort: harnessEffort } = harnessGroups(m.harness ?? [])
  const effortLabel = m.agent ? harnessCurrent(harnessEffort, harnessEffort && m.pending[harnessEffort.id]) : m.effort
  // Every hook before the plain-text returns below.
  const local = !m.agent && !!m.current?.local
  const labels = modelLabels(m.agent ? harnessLabel(m) : m.name, effortLabel)
  // Resume beside the picker takes its room off the label's; when only the icon fits, it moves into the picker.
  const step = useLabelStep(props.room === undefined || !m.resume ? props.room : props.room - RESUME_ROOM, labels, local)
  const resumeRow = !!m.resume && step === 3
  const resume = resumeRow ? null : resumeButton
  if (m.watching) {
    return (
      <span className={cn(QUIET, 'flex items-center px-2 text-[13px] text-fg-tertiary')} title="the harness runs this subagent; its model is not yours to pick" aria-disabled>
        <span className="min-w-0 truncate">{m.harnessModel ?? '—'}</span>
      </span>
    )
  }
  if (!props.session && isHarnessSession(m.agent) && !m.harness) {
    const modelText = draftPick.model ?? 'harness default'
    const labelText = draftPick.effort ? `${m.agent} · ${modelText} · ${draftPick.effort}` : `${m.agent} · ${modelText}`
    return (
      <span
        data-tour="chat-model"
        className={cn(QUIET, 'flex items-center gap-1 px-2 text-[13px] text-fg-tertiary')}
        title="Harness default — model and effort options load once the session opens"
      >
        <span className="min-w-0 truncate">{labelText}</span>
      </span>
    )
  }
  if (m.agent && !m.harness) {
    return (
      <span className={cn(QUIET, 'flex items-center gap-1 px-2 text-[13px] text-fg-tertiary')} title={m.harness === null ? 'harness process not running' : 'External harness'}>
        <span className="min-w-0 truncate">{harnessLabel(m)}</span>
        {resumeButton}
      </span>
    )
  }
  const onOpenChange = (o: boolean) => (setOpen(o), !o && setAdvisor(false))
  const trigger =
    step === 3 ? (
      <Button variant="ghost" data-tour="chat-model" data-step={step} aria-label={labels.full} className="size-9 shrink-0 rounded-full text-fg-tertiary hover:text-fg-secondary data-[state=open]:bg-layer-2">
        <Sparkles className="size-4" />
      </Button>
    ) : (
      <QuietModelTrigger
        data-tour="chat-model"
        data-step={step}
        size="sm"
        className={QUIET}
        name={step === 0 ? m.agent ? harnessLabel(m) : m.name : step === 1 ? labels.short : labels.family}
        effort={step === 0 ? effortLabel : null}
        local={step === 0 && local}
        title={step === 0 ? undefined : labels.full}
      />
    )
  // The icon step's name is only in its tooltip (and its aria-label). The Tooltip wraps the Popover/Dialog trigger,
  // never the reverse: an `asChild` trigger merges its props into its child, and a `Tooltip` root renders no element,
  // so a trigger around it would drop its `onClick` and the icon would open nothing.
  const shown = (t: ReactElement) =>
    step === 3 ? (
      <Tooltip>
        <TooltipTrigger asChild>{t}</TooltipTrigger>
        <TooltipContent>{labels.full}</TooltipContent>
      </Tooltip>
    ) : (
      t
    )
  // Above the input the list is capped by the visible band (a short window, the keyboard), reserving room for search + footers.
  const list = 'max-h-[min(24rem,calc(var(--visible-band,100dvh)-10rem))]'
  return (
    <>
      {compactModal ? (
        <Dialog open={open} onOpenChange={onOpenChange}>
          {shown(<DialogTrigger asChild>{trigger}</DialogTrigger>)}
          <PickerDialogContent m={m} session={props.session} advisor={advisor} resumeRow={resumeRow} />
        </Dialog>
      ) : (
        <Popover open={open} onOpenChange={onOpenChange}>
          {shown(<PopoverTrigger asChild>{trigger}</PopoverTrigger>)}
          <PopoverContent side="top" align="end" sideOffset={8} collisionPadding={8} className="w-80 max-w-[calc(100vw-1rem)] p-0">
            {m.agent ? <HarnessPicker m={m} listClassName={list} resumeRow={resumeRow} /> : <ModelCommand m={m} session={props.session} advisor={advisor} listClassName={list} />}
          </PopoverContent>
        </Popover>
      )}
      {resume}
    </>
  )
}
