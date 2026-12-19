import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react'
import { useRouter } from '@tanstack/react-router'
import { ChevronDown, ChevronLeft, Copy, LayoutTemplate, Plus, Sparkles, Users } from 'lucide-react'
import { cn } from 'cn'
import { Empty, errorText } from '@/components/settings/shared'
import { SuggestedProfiles } from '@/components/profiles/SuggestedProfiles'
import { HarnessSubagentExceed } from '@/components/profiles/SubagentExceed'
import { GroupStateControl } from '@/components/profiles/GroupStateControl'
import { GROUP_STATES, STATE_HELP, formatTokenDelta, formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import { McpServerPicker, SkillPicker, ToolPicker } from '@/components/profiles/pickers'
import { canonical, draftFromProfile, draftFromSummary, draftToProfile, duplicateDraft, emptyDraft, nameProblem, NAME_MAX, type Draft } from '@/components/profiles/draft'
import { useDecideProfileDraft, useProfileDraftStore, type PendingProfileDraftEdit } from '@/components/profiles/profile-draft'
import { groupIds, useDebouncedProfileMeasure, useDeleteProfile, useGroupMeta, useProfileDraftSupported, useProfileHolders, useProfiles, useProfilesSupported, usePutProfile, useSkillOptions, type GroupMeta, type ProfileHolder } from '@/components/profiles/queries'
import { EMPTY as EMPTY_CHAT_DRAFT, useDrafts } from '@/lib/drafts'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { MobileScreen } from '@/components/ui/safe-chrome'
import { useIsMobile } from '@/hooks/use-mobile'
import type { ProfileSummary } from '@/rpc/bindings/method.agent.output'

/** Prompt pre-filled into a new chat when the user asks theuth to draft a profile. */
export const PROFILE_DRAFT_PROMPT = 'Draft a tool profile for me with profile_draft. Here is what I want this workflow to do: '

type NewSeed = { draft: Draft; from: string; kind: 'duplicate' | 'template'; baseTokens: number }

/** What is open on the right (or in the phone sheet): a saved profile, or a new one (blank, duplicated, or from a built-in template). `null` = nothing. */
type Sel = { kind: 'profile'; name: string } | { kind: 'new'; seed?: NewSeed; seq?: number } | null

const sameSel = (a: Sel, b: Sel) =>
  a === b ||
  (a?.kind === b?.kind &&
    (a?.kind === 'profile'
      ? b?.kind === 'profile' && a.name === b.name
      : a?.kind === 'new' && b?.kind === 'new' && a.seq === b.seq && a.seed?.from === b.seed?.from && a.seed?.kind === b.seed?.kind))

/** Settings › Agent › Profiles: bundles of prompts, tools and skills an agent starts a session with (fixed for that whole session). */
export function Profiles() {
  if (!useProfilesSupported()) return <Empty>Profiles need a newer engine. Update the engine this app is connected to.</Empty>
  return <ProfilesPanel />
}

function ProfilesPanel() {
  const profiles = useProfiles()
  const meta = useGroupMeta()
  const skills = useSkillOptions()
  const holders = useProfileHolders()
  const canDraftWithTheuth = useProfileDraftSupported()
  const router = useRouter({ warn: false })
  const mobile = useIsMobile()
  const pendingEdit = useProfileDraftStore((s) => s.pendingEdit)
  const clearEdit = useProfileDraftStore((s) => s.clearEdit)
  const [sel, setSel] = useState<Sel>(null)
  const [dirty, setDirty] = useState(false)
  const [asking, setAsking] = useState<{ to: Sel } | null>(null)
  const [templatesOpen, setTemplatesOpen] = useState(false)
  const seq = useRef(0)
  const opener = useRef<HTMLElement | null>(null)

  const list = profiles.data
  // Wide layouts always show an editor: the first profile until the owner picks another (or a pending draft Edit).
  const open: Sel = sel ?? (pendingEdit ? { kind: 'new' } : !mobile && list?.[0] ? { kind: 'profile', name: list[0].name } : null)
  const summary = open?.kind === 'profile' ? list?.find((p) => p.name === open.name) : undefined
  const ids = useMemo(() => groupIds(list?.flatMap((p) => Object.keys(p.groups)) ?? [], meta), [list, meta])
  const existing = useMemo(() => list?.map((p) => p.name) ?? [], [list])
  const templates = useMemo(() => (list ?? []).filter((p) => p.builtin), [list])

  function startFrom(source: ProfileSummary, kind: 'duplicate' | 'template') {
    const suffix = kind === 'template' ? 'custom' : 'copy'
    const nextSeed: NewSeed = { draft: duplicateDraft(source, existing, skills.names, suffix), from: source.name, kind, baseTokens: source.token_size }
    setTemplatesOpen(false)
    go({ kind: 'new', seed: nextSeed, seq: ++seq.current })
  }

  function draftWithTheuth() {
    useDrafts.getState().set('', { ...EMPTY_CHAT_DRAFT, text: PROFILE_DRAFT_PROMPT })
    void router?.navigate({ to: '/new' })
  }

  function go(to: Sel) {
    if (sameSel(to, open)) return
    if (dirty) return setAsking({ to })
    if (pendingEdit) clearEdit()
    opener.current = to ? (document.activeElement as HTMLElement | null) : opener.current
    setSel(to)
  }

  // Back from the phone sheet returns to the row that opened it.
  const wasOpen = useRef(false)
  useEffect(() => {
    if (wasOpen.current && !open && mobile) opener.current?.focus()
    wasOpen.current = open !== null
  }, [open, mobile])

  if (profiles.isPending) return <p role="status" className="py-4 text-sm text-fg-tertiary">Loading profiles…</p>
  if (profiles.isError)
    return (
      <div role="alert" className="flex flex-col items-start gap-3 py-4 text-sm">
        <p className="text-danger">Could not load profiles: {errorText(profiles.error)}</p>
        <Button variant="outline" size="sm" onClick={() => void profiles.refetch()}>
          Try again
        </Button>
      </div>
    )

  // Opened from a link or just saved: the list refetch has not shown it yet.
  const waiting = open?.kind === 'profile' && !summary
  const skillsReady = !skills.loading
  const editor =
    open && !waiting && skillsReady ? (
      <ProfileEditor
        key={open.kind === 'profile' ? `p:${open.name}` : pendingEdit && !open.seed ? `draft:${pendingEdit.draftId}` : `new:${open.seq ?? 0}`}
        summary={summary}
        seed={open.kind === 'new' ? open.seed : undefined}
        pendingDraft={open.kind === 'new' && !open.seed ? pendingEdit : null}
        templates={templates}
        ids={ids}
        meta={meta}
        existing={existing}
        installedSkills={skills.names}
        sheet={mobile}
        measuring={profiles.isFetching}
        onBack={() => go(null)}
        onDirty={setDirty}
        onDuplicate={summary ? () => startFrom(summary, 'duplicate') : undefined}
        onUseTemplate={(tpl) => startFrom(tpl, 'template')}
        onSaved={(name) => {
          if (pendingEdit) clearEdit()
          setDirty(false)
          setSel({ kind: 'profile', name })
        }}
        onDeleted={() => {
          setDirty(false)
          setSel(null)
        }}
      />
    ) : null

  return (
    <div className="@container flex min-w-0 flex-col gap-4">
      <SuggestedProfiles existing={existing} />
      <p className="max-w-prose text-[13px] text-fg-secondary">
        A profile is a bundle of tool groups, skills and MCP servers. A session gets its profiles when it starts and keeps them until it ends: a change here applies from the next session, not to chats that are already running.
      </p>
      <HarnessSubagentExceed />
      <div className="flex min-w-0 flex-col gap-6 @xl:flex-row @xl:items-start" inert={mobile && open !== null ? true : undefined}>
        <aside aria-label="Profiles" className="w-full min-w-0 @xl:sticky @xl:top-0 @xl:w-72 @xl:shrink-0 @3xl:w-80">
          <div className="mb-3 flex flex-col gap-1.5">
            <Button variant="outline" size="sm" className="w-full pointer-coarse:min-h-11" onClick={() => go({ kind: 'new', seq: ++seq.current })}>
              <Plus />
              New profile
            </Button>
            {canDraftWithTheuth && (
              <Button variant="outline" size="sm" className="w-full justify-start text-fg-primary pointer-coarse:min-h-11" onClick={draftWithTheuth}>
                <Sparkles className="size-3.5 shrink-0 text-fg-accent" aria-hidden />
                <span className="truncate">Describe it and let theuth draft it</span>
              </Button>
            )}
            {templates.length > 0 && (
              <div className="flex flex-col gap-1.5">
                <Button
                  variant="ghost"
                  size="sm"
                  aria-expanded={templatesOpen}
                  className="w-full justify-between text-fg-secondary pointer-coarse:min-h-11"
                  onClick={() => setTemplatesOpen((o) => !o)}
                >
                  <span className="inline-flex items-center gap-1.5">
                    <LayoutTemplate className="size-3.5" aria-hidden />
                    Start from a template
                  </span>
                  <ChevronDown aria-hidden className={cn('size-3.5 transition-transform', templatesOpen && 'rotate-180')} />
                </Button>
                {templatesOpen && (
                  <div role="region" aria-label="Built-in templates" className="flex flex-col gap-1 rounded-lg border border-border-subtle bg-layer-1 p-1.5">
                    {templates.map((tpl) => (
                      <button
                        key={tpl.name}
                        type="button"
                        onClick={() => startFrom(tpl, 'template')}
                        className="flex w-full min-w-0 flex-col gap-0.5 rounded-md px-2.5 py-2 text-left transition-colors hover:bg-layer-2 focus-visible:outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11"
                      >
                        <span className="flex min-w-0 items-baseline justify-between gap-2">
                          <span className="truncate font-mono text-xs font-medium text-fg-primary">{tpl.name}</span>
                          <span className="shrink-0 text-[11px] text-fg-tertiary tabular-nums">{formatTokens(tpl.token_size)}</span>
                        </span>
                        {tpl.description && <span className="line-clamp-2 text-xs text-fg-secondary">{tpl.description}</span>}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
          <div className={cn(!mobile && 'max-h-72 overflow-y-auto @xl:max-h-none')}>
            <ProfileList list={list ?? []} ids={ids} meta={meta} holders={holders.byProfile} holdersLoaded={holders.loaded} open={open} onOpen={go} />
          </div>
          {list?.length === 0 && <Empty>No profiles yet. Create one to give an agent a smaller, cheaper set of tools.</Empty>}
        </aside>
        {!mobile && (
          <section aria-label="Profile editor" className="min-w-0 flex-1 border-t border-border-subtle pt-5 @xl:border-t-0 @xl:pt-0">
            {waiting || !skillsReady ? <p role="status" className="py-4 text-sm text-fg-tertiary">Loading…</p> : editor ?? <Empty>Pick a profile, or create one.</Empty>}
          </section>
        )}
      </div>
      {mobile && editor && (
        <MobileScreen
          role="dialog"
          aria-modal="true"
          aria-label={open?.kind === 'profile' ? `Edit profile ${open.name}` : 'New profile'}
          // A confirm dialog inside the sheet bubbles its own Escape through React: only the sheet's own closes it.
          onKeyDown={(e) => e.key === 'Escape' && !(e.target as Element).closest('[role="alertdialog"]') && go(null)}
        >
          {editor}
        </MobileScreen>
      )}
      <AlertDialog open={asking !== null} onOpenChange={(o) => !o && setAsking(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Discard unsaved changes?</AlertDialogTitle>
            <AlertDialogDescription>The changes to {open?.kind === 'profile' ? `“${open.name}”` : 'this new profile'} have not been saved and will be lost.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Keep editing</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                if (pendingEdit) clearEdit()
                setDirty(false)
                setSel(asking?.to ?? null)
                setAsking(null)
              }}
            >
              Discard changes
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}

const CARD_CHIP: Record<GroupState, string> = {
  included: 'border-fg-accent/35 bg-fg-accent/15 text-fg-accent',
  on_request: 'border-info-border bg-info-bg text-fg-primary',
  off: 'border-border-subtle bg-layer-2 text-fg-tertiary',
}

const CARD_DOT: Record<GroupState, string> = {
  included: 'bg-fg-accent',
  on_request: 'border border-info-border bg-background',
  off: 'bg-fg-tertiary/40',
}

const STATE_ORDER: Record<GroupState, number> = { included: 0, on_request: 1, off: 2 }

function ProfileList({
  list,
  ids,
  meta,
  holders,
  holdersLoaded,
  open,
  onOpen,
}: {
  list: ProfileSummary[]
  ids: readonly string[]
  meta: GroupMeta
  holders: ReadonlyMap<string, ProfileHolder[]>
  holdersLoaded: boolean
  open: Sel
  onOpen: (to: Sel) => void
}) {
  return (
    <ul className="flex flex-col gap-2">
      {open?.kind === 'new' && (
        <li>
          <div aria-current="true" className="rounded-lg border border-border-strong bg-layer-1 px-3 py-2.5 text-sm text-fg-secondary">
            New profile <span className="text-fg-tertiary">(not saved)</span>
          </div>
        </li>
      )}
      {list.map((p) => {
        const current = open?.kind === 'profile' && open.name === p.name
        const groupList = ids.length > 0 ? ids : Object.keys(p.groups)
        const ranked = [...groupList]
          .map((id) => ({ id, state: (p.groups[id] ?? 'off') as GroupState }))
          .sort((a, b) => STATE_ORDER[a.state] - STATE_ORDER[b.state])
        const active = ranked.filter((g) => g.state !== 'off')
        const off = ranked.filter((g) => g.state === 'off')
        const shownOff = off.length <= 6 ? off : off.slice(0, 3)
        const hiddenOff = off.length - shownOff.length
        const usedBy = holders.get(p.name) ?? []
        return (
          <li key={p.name}>
            <button
              type="button"
              aria-current={current ? 'true' : undefined}
              onClick={() => onOpen({ kind: 'profile', name: p.name })}
              className={cn(
                'flex w-full min-w-0 flex-col gap-2 rounded-lg border px-3 py-2.5 text-left outline-none transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11',
                current ? 'border-border-strong bg-layer-1' : 'border-border-subtle bg-background hover:bg-layer-1',
              )}
            >
              <span className="flex min-w-0 items-baseline gap-1.5">
                <span className="min-w-0 truncate font-mono text-sm font-medium" title={p.name}>{p.name}</span>
                {p.builtin && <BuiltinBadge edited={p.source === 'user'} />}
                <span className="ml-auto shrink-0 text-xs font-medium text-fg-secondary tabular-nums" title={`${p.measured_bytes.toLocaleString()} bytes · measured for ${p.token_model}`}>
                  {formatTokens(p.token_size)}
                </span>
              </span>
              {p.description && <span className="line-clamp-2 min-w-0 text-[13px] text-fg-secondary">{p.description}</span>}
              {ranked.length > 0 && (
                <span data-profile-groups="" className="flex flex-wrap gap-1">
                  {[...active, ...shownOff].map(({ id, state }) => {
                    const lbl = groupLabel(id, meta.labels[id])
                    return (
                      <span
                        key={id}
                        data-group={id}
                        data-state={state}
                        title={`${lbl}: ${stateLabel(state)} (${STATE_HELP[state]})`}
                        className={cn('inline-flex max-w-full items-center gap-1 rounded-full border px-1.5 py-0.5 text-[11px] leading-tight', CARD_CHIP[state])}
                      >
                        <span aria-hidden className={cn('size-1.5 shrink-0 rounded-full', CARD_DOT[state])} />
                        <span className="truncate">{lbl}</span>
                        <span className="sr-only"> ({stateLabel(state)})</span>
                      </span>
                    )
                  })}
                  {hiddenOff > 0 && (
                    <span
                      data-state="off"
                      title={off.slice(shownOff.length).map((g) => `${groupLabel(g.id, meta.labels[g.id])}: Off`).join(', ')}
                      className={cn('inline-flex items-center rounded-full border px-1.5 py-0.5 text-[11px] leading-tight', CARD_CHIP.off)}
                    >
                      +{hiddenOff} off
                    </span>
                  )}
                </span>
              )}
              {holdersLoaded && (
                <span data-profile-holders="" className="flex min-w-0 flex-wrap items-center gap-1 text-[11px] text-fg-tertiary">
                  <Users aria-hidden className="size-3 shrink-0" />
                  {usedBy.length > 0 ? (
                    <>
                      <span>Used by</span>
                      {usedBy.map((a) => (
                        <span key={a.name} title={a.title} className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary">
                          {a.name}
                        </span>
                      ))}
                    </>
                  ) : (
                    <span>Not assigned to any agent</span>
                  )}
                </span>
              )}
            </button>
          </li>
        )
      })}
    </ul>
  )
}

/** `ProfileSummary.builtin`: a profile that ships with the app. Once saved over, the listed one is the user's copy under the same name. */
function BuiltinBadge({ edited }: { edited: boolean }) {
  return (
    <span
      title={edited ? 'Ships with the app; you saved your own copy under this name' : 'Ships with the app'}
      className="mt-px shrink-0 rounded-full border border-border-subtle bg-layer-2 px-1.5 text-[11px] leading-4 font-medium text-fg-secondary"
    >
      Built-in
    </span>
  )
}

function ProfileEditor({
  summary,
  seed,
  pendingDraft,
  templates,
  ids,
  meta,
  existing,
  installedSkills,
  sheet,
  measuring,
  onBack,
  onDirty,
  onDuplicate,
  onUseTemplate,
  onSaved,
  onDeleted,
}: {
  /** The listed profile being edited; `undefined` creates a new one. */
  summary: ProfileSummary | undefined
  /** Initial values when duplicating a profile or starting from a built-in template. */
  seed?: NewSeed
  /** Optional prefilled draft from a chat `profile_draft` card (Edit flow). */
  pendingDraft?: PendingProfileDraftEdit | null
  templates: readonly ProfileSummary[]
  ids: string[]
  meta: GroupMeta
  existing: string[]
  installedSkills: string[] | undefined
  /** The phone's full-screen sheet: header and action bar stay put, the fields scroll. */
  sheet: boolean
  /** `profiles_list` is being refetched: the shown size is about to change. */
  measuring: boolean
  onBack: () => void
  onDirty: (dirty: boolean) => void
  onDuplicate?: () => void
  onUseTemplate?: (tpl: ProfileSummary) => void
  onSaved: (name: string) => void
  onDeleted: () => void
}) {
  const fresh = summary === undefined
  const uid = useId()
  const [base, setBase] = useState<Draft>(() => (summary ? draftFromSummary(summary, installedSkills) : emptyDraft()))
  const [draft, setDraft] = useState<Draft>(() => (seed ? seed.draft : pendingDraft ? pendingDraft.draft : base))
  const [touched, setTouched] = useState(false)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const measureBase = seed ? seed.draft : pendingDraft ? pendingDraft.draft : base
  const baseTokens = summary ? summary.token_size : seed?.baseTokens
  const liveMeasure = useDebouncedProfileMeasure(draft, measureBase, baseTokens)
  const deltaTokens = liveMeasure.result && baseTokens !== undefined ? liveMeasure.result.token_size - baseTokens : undefined
  const pctOfEverything = liveMeasure.result && liveMeasure.result.everything_size > 0 ? Math.round((liveMeasure.result.token_size / liveMeasure.result.everything_size) * 100) : undefined
  const put = usePutProfile({
    onSuccess: (saved) => {
      const next = draftFromProfile(saved)
      setBase(next)
      setDraft(next)
      onSaved(next.name)
    },
  })
  const decideDraft = useDecideProfileDraft({
    onSuccess: (res) => {
      const next = res.profile ? draftFromProfile(res.profile) : draft
      setBase(next)
      setDraft(next)
      onSaved(res.saved_profile ?? next.name)
    },
  })
  const del = useDeleteProfile({ onSuccess: onDeleted })

  const dirty = canonical(draft) !== canonical(base)
  useEffect(() => onDirty(dirty), [dirty, onDirty])
  useEffect(() => () => onDirty(false), [onDirty])
  const problem = fresh ? nameProblem(draft.name, existing) : null
  // Typed text is judged as it is typed; an empty field only after the owner leaves it.
  const showProblem = problem !== null && (touched || draft.name.trim() !== '')
  const busy = put.isPending || decideDraft.isPending || del.isPending
  const set = (patch: Partial<Draft>) => {
    put.reset()
    decideDraft.reset()
    setDraft((d) => ({ ...d, ...patch }))
  }
  const error = put.error ?? decideDraft.error ?? del.error
  const title = fresh ? (pendingDraft ? `Edit draft: ${draft.name || pendingDraft.draft.name}` : 'New profile') : draft.name

  const body = (
    <div className="@container flex min-w-0 flex-col gap-6">
      {fresh && !seed && !pendingDraft && templates.length > 0 && onUseTemplate && (
        <div className="flex flex-col gap-2 rounded-lg border border-border-subtle bg-layer-1 p-3">
          <span className="text-xs font-medium text-fg-secondary">Or start from a built-in template</span>
          <div className="flex flex-wrap gap-1.5">
            {templates.map((tpl) => (
              <button
                key={tpl.name}
                type="button"
                onClick={() => onUseTemplate(tpl)}
                className="inline-flex min-h-8 items-center gap-1.5 rounded-full border border-border bg-background px-2.5 py-1 text-xs transition-colors hover:bg-layer-2 focus-visible:outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50"
              >
                <span className="font-mono font-medium">{tpl.name}</span>
                <span className="text-fg-tertiary tabular-nums">{formatTokens(tpl.token_size)}</span>
              </button>
            ))}
          </div>
        </div>
      )}
      <div className="flex min-w-0 flex-col gap-4">
        <div className="flex flex-col gap-1.5">
          <label htmlFor={`${uid}-name`} className="text-sm font-medium">
            Name
          </label>
          <Input
            id={`${uid}-name`}
            dictate={false}
            value={draft.name}
            readOnly={!fresh}
            maxLength={NAME_MAX}
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={showProblem}
            aria-describedby={`${uid}-name-help`}
            onChange={(e) => set({ name: e.target.value })}
            onBlur={() => setTouched(true)}
            className={cn('font-mono pointer-coarse:h-11', !fresh && 'bg-layer-1 text-fg-secondary')}
          />
          <p id={`${uid}-name-help`} role={showProblem ? 'alert' : undefined} className={cn('text-[13px]', showProblem ? 'text-danger' : 'text-fg-tertiary')}>
            {fresh ? (showProblem ? problem : 'Lowercase letters, digits, - and _. It cannot be changed once saved.') : 'The name is fixed once a profile is saved.'}
          </p>
        </div>
        <div className="flex flex-col gap-1.5">
          <label htmlFor={`${uid}-desc`} className="text-sm font-medium">
            Description
          </label>
          <Input id={`${uid}-desc`} dictate={false} value={draft.description} placeholder="What this profile is for" onChange={(e) => set({ description: e.target.value })} className="pointer-coarse:h-11" />
        </div>
      </div>

      <section aria-labelledby={`${uid}-groups`} className="flex flex-col gap-2">
        <h4 id={`${uid}-groups`} className="text-sm font-semibold">
          Tool groups
        </h4>
        <p className="text-[13px] text-fg-secondary">
          {GROUP_STATES.map((s) => `${stateLabel(s)}: ${STATE_HELP[s]}`).join(' · ')}.
        </p>
        {ids.length === 0 && <Empty>The engine listed no tool groups.</Empty>}
        <ul className="flex flex-col">
          {ids.map((id) => (
            <li key={id} className="flex min-w-0 flex-col gap-2 border-b border-border-subtle py-3 last:border-0 @sm:flex-row @sm:items-center @sm:justify-between @sm:gap-4">
              <div className="min-w-0">
                <div className="text-sm">{groupLabel(id, meta.labels[id])}</div>
                {meta.descriptions[id] && <div className="text-[13px] text-fg-secondary">{meta.descriptions[id]}</div>}
              </div>
              <GroupStateControl
                group={id}
                label={groupLabel(id, meta.labels[id])}
                value={draft.groups[id] ?? 'off'}
                disabled={busy}
                onChange={(state) => set({ groups: { ...draft.groups, [id]: state } })}
                className="@sm:w-64 @sm:shrink-0"
              />
            </li>
          ))}
        </ul>
      </section>

      <section className="flex flex-col gap-3">
        <h4 className="text-sm font-semibold">Skills, MCP servers and single tools</h4>
        <Field label="Skills" help="Which installed skills the agent can read.">
          <SkillPicker values={draft.skills} disabled={busy} onChange={(skills) => set({ skills })} />
        </Field>
        <Field label="MCP servers" help="Which connected MCP servers the agent may use.">
          <McpServerPicker values={draft.mcp} disabled={busy} onChange={(mcp) => set({ mcp })} />
        </Field>
        <Field label="Single tools" help="Tools included whatever their group is set to.">
          <ToolPicker values={draft.tools} disabled={busy} onChange={(tools) => set({ tools })} />
        </Field>
      </section>
    </div>
  )

  const note = <p className="text-[13px] text-fg-tertiary">Applies from the next session; running chats keep the profile they started with.</p>
  const builtinNote = summary?.builtin ? (
    <p className="text-[13px] text-fg-secondary">
      {summary.source === 'user'
        ? `Built-in profile that you have edited: this is your copy, named “${summary.name}”. Deleting it restores the shipped one.`
        : `Built-in profile. Editing a built-in saves a copy named “${summary.name}”; the shipped one is never changed.`}
    </p>
  ) : null

  const actions = (
    <div className="flex min-w-0 flex-col gap-2">
      {error && (
        <p role="alert" className="rounded-md border border-danger-border/60 bg-danger-bg px-3 py-2 text-[13px] text-fg-primary">
          {put.error || decideDraft.error ? 'Could not save: ' : 'Could not delete: '}
          {errorText(error)}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          disabled={busy || !dirty || (fresh && problem !== null)}
          onClick={() => {
            if (fresh && problem) return setTouched(true)
            const payload = draftToProfile(draft)
            if (pendingDraft) {
              decideDraft.mutate({
                draftId: pendingDraft.draftId,
                choice: pendingDraft.assignTo ? 'save_and_assign' : 'save',
                assignTo: pendingDraft.assignTo,
                edited: payload,
                cardKey: pendingDraft.cardKey,
              })
            } else {
              put.mutate(payload)
            }
          }}
          className="pointer-coarse:min-h-11"
        >
          {put.isPending || decideDraft.isPending
            ? 'Saving…'
            : pendingDraft
              ? pendingDraft.assignTo
                ? `Save and assign to ${pendingDraft.assignTo}`
                : 'Save draft'
              : fresh
                ? 'Create profile'
                : 'Save'}
        </Button>
        {liveMeasure.active && (
          <span className="text-xs text-fg-secondary tabular-nums">
            {liveMeasure.pending ? (
              'Measuring…'
            ) : liveMeasure.result && deltaTokens !== undefined ? (
              <DeltaPill delta={deltaTokens} />
            ) : liveMeasure.result ? (
              formatTokens(liveMeasure.result.token_size)
            ) : null}
          </span>
        )}
        {dirty && (
          <Button variant="ghost" disabled={busy} onClick={() => (put.reset(), setDraft(base))} className="pointer-coarse:min-h-11">
            Discard changes
          </Button>
        )}
        {!fresh && onDuplicate && (
          <Button variant="outline" disabled={busy} onClick={onDuplicate} className="pointer-coarse:min-h-11">
            <Copy />
            Duplicate
          </Button>
        )}
        {!fresh && (
          <Button variant="outline" disabled={busy} onClick={() => setConfirmDelete(true)} className="ml-auto text-danger pointer-coarse:min-h-11">
            Delete
          </Button>
        )}
      </div>
      {!sheet && note}
    </div>
  )

  return (
    <div className={cn('flex min-w-0 flex-col', sheet && 'min-h-0 flex-1')}>
      <header className={cn('flex min-w-0 flex-col', sheet ? 'border-b border-border-subtle px-2 pt-1 pb-3' : 'mb-5')}>
        {sheet && (
          <Button variant="ghost" aria-label="Back to profiles" onClick={onBack} className="w-fit pointer-coarse:min-h-11">
            <ChevronLeft />
            Profiles
          </Button>
        )}
        <div className={cn('min-w-0', sheet && 'px-3')}>
          <h3 className="truncate font-mono text-base font-semibold">{title}</h3>
          {seed && (
            <p className="text-[13px] text-fg-secondary">
              {seed.kind === 'template' ? `Started from built-in template “${seed.from}”.` : `Duplicated from “${seed.from}”.`} Pick a name and save to create it.
            </p>
          )}
          <p className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[13px] text-fg-secondary" aria-busy={measuring || liveMeasure.pending}>
            {liveMeasure.active ? (
              liveMeasure.pending ? (
                <>
                  {baseTokens !== undefined && <span className="tabular-nums">{formatTokens(baseTokens)}</span>}
                  {baseTokens !== undefined && <span aria-hidden>→</span>}
                  <span data-token-delta="pending">Measuring…</span>
                </>
              ) : liveMeasure.result ? (
                <>
                  {baseTokens !== undefined && (
                    <>
                      <span className="text-fg-tertiary tabular-nums">{formatTokens(baseTokens)}</span>
                      <span aria-hidden>→</span>
                    </>
                  )}
                  <span
                    className="font-medium text-fg-primary tabular-nums"
                    title={`${liveMeasure.result.measured_bytes.toLocaleString()} bytes · measured for ${liveMeasure.result.token_model}`}
                  >
                    {formatTokens(liveMeasure.result.token_size)}
                  </span>
                  {deltaTokens !== undefined && <DeltaPill delta={deltaTokens} dataAttr />}
                  {liveMeasure.stepDelta !== null && deltaTokens !== undefined && liveMeasure.stepDelta !== deltaTokens && (
                    <span className="text-xs text-fg-tertiary tabular-nums">(last change {formatTokenDelta(liveMeasure.stepDelta)})</span>
                  )}
                  {pctOfEverything !== undefined && (
                    <span className="text-xs text-fg-tertiary tabular-nums">
                      · {pctOfEverything}% of Everything ({formatTokens(liveMeasure.result.everything_size)})
                    </span>
                  )}
                </>
              ) : liveMeasure.error ? (
                <>
                  {baseTokens !== undefined && <span className="font-medium text-fg-primary tabular-nums">{formatTokens(baseTokens)}</span>}
                  <span className="text-xs text-danger">Could not measure preview: {errorText(liveMeasure.error)}</span>
                </>
              ) : null
            ) : fresh ? (
              baseTokens !== undefined ? (
                <>
                  <span className="font-medium text-fg-primary tabular-nums">{formatTokens(baseTokens)}</span>
                  <span>· from {seed?.from}; edits measure live before save</span>
                </>
              ) : (
                'Its size is measured by the engine after the first save.'
              )
            ) : (
              <>
                <span className="font-medium text-fg-primary tabular-nums" title={`${summary.measured_bytes.toLocaleString()} bytes · measured for ${summary.token_model}`}>
                  {formatTokens(summary.token_size)}
                </span>{' '}
                · {measuring ? 'measuring again…' : 'measured by the engine from the real request; updates after save'}
              </>
            )}
          </p>
          {builtinNote}
        </div>
      </header>
      <div className={cn(sheet && 'min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 py-4')}>
        {body}
        {sheet && <div className="mt-6">{note}</div>}
      </div>
      <footer className={cn(sheet ? 'border-t border-border-subtle bg-background px-4 py-3' : 'mt-6 border-t border-border-subtle pt-4')}>{actions}</footer>
      <AlertDialog open={confirmDelete} onOpenChange={setConfirmDelete}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete “{draft.name}”?</AlertDialogTitle>
            <AlertDialogDescription>
              The profile is removed from this machine and cannot be undone. Agents that still name it cannot start a new session until you pick another profile; running chats are not affected.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => del.mutate(base.name)}>Delete profile</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}

function DeltaPill({ delta, dataAttr = false }: { delta: number; dataAttr?: boolean }) {
  const tone =
    delta > 0
      ? 'border-warning-border/60 bg-warning-bg text-fg-primary'
      : delta < 0
        ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
        : 'border-border-subtle bg-layer-2 text-fg-secondary'
  return (
    <span
      data-token-delta={dataAttr ? String(delta) : undefined}
      className={cn('inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium tabular-nums', tone)}
    >
      {formatTokenDelta(delta)}
    </span>
  )
}

function Field({ label, help, children }: { label: string; help: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5 rounded-lg border border-border-subtle p-3">
      <div className="text-sm font-medium">{label}</div>
      <div className="text-[13px] text-fg-secondary">{help}</div>
      {children}
    </div>
  )
}
