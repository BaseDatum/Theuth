import { useEffect, useId, useMemo, useState, type ReactNode } from 'react'
import { ChevronLeft, Copy } from 'lucide-react'
import { cn } from 'cn'
import { Empty, errorText } from '@/components/settings/shared'
import { GroupStateControl } from '@/components/profiles/GroupStateControl'
import { GROUP_STATES, STATE_HELP, formatTokenDelta, formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import { McpServerPicker, SkillPicker, ToolPicker } from '@/components/profiles/pickers'
import { canonical, draftFromProfile, draftFromSummary, draftToProfile, emptyDraft, nameProblem, NAME_MAX, type Draft } from '@/components/profiles/draft'
import { useDeleteProfile, useProfileMeasure, useProfileMeasureSupported, usePutProfile, type GroupMeta } from '@/components/profiles/queries'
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
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileSummary } from '@/rpc/bindings/method.agent.output'

export type DraftEditConfig = {
  /** Target agent for `Save and assign to <agent>` when the draft suggested one. */
  assignTo?: string | null
  /** Engine-measured token size of the original draft card, used as the delta baseline. */
  baselineTokens?: number
  /** Engine-measured Everything token size of the original draft card. */
  everythingTokens?: number
  pending?: boolean
  error?: unknown
  onSave: (edited: Profile) => void
  onSaveAndAssign?: (edited: Profile) => void
  onCancel: () => void
}

/**
 * Shared profile editor used by Settings › Agent › Profiles (create, edit, duplicate, template)
 * and by `ProfileDraftCard`'s Edit action (prefilled from a drafted profile, sending `edited`).
 *
 * Token sizes and deltas come strictly from the engine (`profiles_list` and `profile_measure`),
 * never estimated in the UI.
 */
export function ProfileEditor({
  summary,
  initialDraft,
  baselineTokens,
  ids,
  meta,
  existing,
  installedSkills,
  sheet,
  measuring,
  draftEdit,
  onBack,
  onDirty,
  onSaved,
  onDeleted,
  onDuplicate,
}: {
  /** The listed profile being edited; `undefined` creates a new one (or edits a draft). */
  summary: ProfileSummary | undefined
  /** Optional prefilled draft for a new profile (Duplicate, Start from a template, or ProfileDraftCard Edit). */
  initialDraft?: Draft
  /** Optional engine-measured baseline token size for a prefilled new profile (e.g. duplicated or templated). */
  baselineTokens?: number
  ids: string[]
  meta: GroupMeta
  existing: string[]
  installedSkills: string[] | undefined
  /** Full-screen phone sheet layout: header and action bar stay put, the fields scroll. */
  sheet: boolean
  /** `profiles_list` is being refetched: the shown size is about to change. */
  measuring: boolean
  /** When set, the editor submits an edited profile draft through `profile_draft_decide` instead of `profile_put`. */
  draftEdit?: DraftEditConfig
  onBack: () => void
  onDirty?: (dirty: boolean) => void
  onSaved?: (name: string) => void
  onDeleted?: () => void
  onDuplicate?: (draft: Draft, tokenSize: number) => void
}) {
  const fresh = summary === undefined
  const isDraftEdit = draftEdit !== undefined
  const uid = useId()
  const [base, setBase] = useState<Draft>(() =>
    summary ? draftFromSummary(summary, installedSkills) : initialDraft ? { ...initialDraft, groups: { ...initialDraft.groups }, skills: [...initialDraft.skills], mcp: [...initialDraft.mcp], tools: [...initialDraft.tools] } : emptyDraft(),
  )
  const [draft, setDraft] = useState<Draft>(base)
  const [touched, setTouched] = useState(false)
  const [confirmDelete, setConfirmDelete] = useState(false)

  const put = usePutProfile({
    onSuccess: (saved) => {
      const next = draftFromProfile(saved)
      setBase(next)
      setDraft(next)
      onSaved?.(next.name)
    },
  })
  const del = useDeleteProfile({ onSuccess: () => onDeleted?.() })

  const dirty = canonical(draft) !== canonical(base)
  useEffect(() => {
    onDirty?.(dirty)
  }, [dirty, onDirty])
  useEffect(() => () => onDirty?.(false), [onDirty])

  const problem = fresh ? nameProblem(draft.name, existing) : null
  // Typed text is judged as it is typed; an empty field only after the owner leaves it.
  const showProblem = problem !== null && (touched || draft.name.trim() !== '')
  const busy = isDraftEdit ? Boolean(draftEdit.pending) : put.isPending || del.isPending
  const set = (patch: Partial<Draft>) => {
    if (!isDraftEdit) put.reset()
    setDraft((d) => ({ ...d, ...patch }))
  }
  const error = isDraftEdit ? draftEdit.error : (put.error ?? del.error)
  const title = isDraftEdit ? `Edit draft: ${draft.name || base.name}` : fresh ? 'New profile' : draft.name

  // Live engine measurement (`profile_measure`) before Save whenever the profile changes (or for new/draft profiles).
  const measureSupported = useProfileMeasureSupported()
  const measureProfile = useMemo<Profile>(() => {
    const p = draftToProfile(draft)
    return { ...p, name: p.name || 'draft-preview' }
  }, [draft])
  const shouldMeasure = measureSupported && (dirty || fresh)
  const liveMeasure = useProfileMeasure(measureProfile, shouldMeasure)

  // Baseline for delta comparison: saved summary's size, draft card's size, template/duplicate source size, or initial fresh measure.
  const [freshBaseline, setFreshBaseline] = useState<number | undefined>(() => summary?.token_size ?? draftEdit?.baselineTokens ?? baselineTokens)
  useEffect(() => {
    if (summary) {
      setFreshBaseline(summary.token_size)
    } else if (draftEdit?.baselineTokens !== undefined) {
      setFreshBaseline(draftEdit.baselineTokens)
    } else if (baselineTokens !== undefined) {
      setFreshBaseline(baselineTokens)
    }
  }, [summary?.token_size, draftEdit?.baselineTokens, baselineTokens])
  useEffect(() => {
    if (freshBaseline === undefined && liveMeasure.data) {
      setFreshBaseline(liveMeasure.data.token_size)
    }
  }, [freshBaseline, liveMeasure.data])

  const effectiveBaseline = summary?.token_size ?? draftEdit?.baselineTokens ?? baselineTokens ?? freshBaseline
  const measured = liveMeasure.data
  const tokenDelta = measured !== undefined && effectiveBaseline !== undefined ? measured.token_size - effectiveBaseline : undefined

  const canSaveFresh = problem === null && (initialDraft !== undefined || isDraftEdit || dirty)

  const body = (
    <div className="@container flex min-w-0 flex-col gap-6">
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

  const actions = isDraftEdit ? (
    <div className="flex min-w-0 flex-col gap-2">
      {error != null && (
        <p role="alert" className="rounded-md border border-danger-border/60 bg-danger-bg px-3 py-2 text-[13px] text-fg-primary">
          Could not save draft: {errorText(error)}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          disabled={busy || problem !== null}
          onClick={() => (problem ? setTouched(true) : draftEdit.onSave(draftToProfile(draft)))}
          className="pointer-coarse:min-h-11"
        >
          {busy ? 'Saving…' : 'Save'}
        </Button>
        {draftEdit.assignTo && draftEdit.onSaveAndAssign && (
          <Button
            variant="outline"
            disabled={busy || problem !== null}
            onClick={() => (problem ? setTouched(true) : draftEdit.onSaveAndAssign?.(draftToProfile(draft)))}
            className="pointer-coarse:min-h-11"
          >
            Save and assign to {draftEdit.assignTo}
          </Button>
        )}
        <Button variant="ghost" disabled={busy} onClick={draftEdit.onCancel} className="ml-auto pointer-coarse:min-h-11">
          Cancel
        </Button>
      </div>
    </div>
  ) : (
    <div className="flex min-w-0 flex-col gap-2">
      {error != null && (
        <p role="alert" className="rounded-md border border-danger-border/60 bg-danger-bg px-3 py-2 text-[13px] text-fg-primary">
          {put.error ? 'Could not save: ' : 'Could not delete: '}
          {errorText(error)}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          disabled={busy || (fresh ? !canSaveFresh : !dirty)}
          onClick={() => (fresh && problem ? setTouched(true) : put.mutate(draftToProfile(draft)))}
          className="pointer-coarse:min-h-11"
        >
          {put.isPending ? 'Saving…' : fresh ? 'Create profile' : 'Save'}
        </Button>
        {dirty && (
          <Button variant="ghost" disabled={busy} onClick={() => (put.reset(), setDraft(base))} className="pointer-coarse:min-h-11">
            Discard changes
          </Button>
        )}
        {!fresh && onDuplicate && summary && (
          <Button variant="outline" disabled={busy} onClick={() => onDuplicate(draft, summary.token_size)} className="pointer-coarse:min-h-11">
            <Copy aria-hidden className="size-3.5" />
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
          <Button variant="ghost" aria-label={isDraftEdit ? 'Back to draft' : 'Back to profiles'} onClick={onBack} className="w-fit pointer-coarse:min-h-11">
            <ChevronLeft />
            {isDraftEdit ? 'Back' : 'Profiles'}
          </Button>
        )}
        <div className={cn('min-w-0', sheet && 'px-3')}>
          <h3 className="truncate font-mono text-base font-semibold">{title}</h3>
          <SizeLine
            fresh={fresh}
            dirty={dirty}
            summary={summary}
            measuring={measuring || liveMeasure.isFetching}
            measured={measured}
            baselineTokens={effectiveBaseline}
            tokenDelta={tokenDelta}
            fallbackEverything={draftEdit?.everythingTokens}
          />
          {builtinNote}
        </div>
      </header>
      <div className={cn(sheet && 'min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 py-4')}>
        {body}
        {sheet && !isDraftEdit && <div className="mt-6">{note}</div>}
      </div>
      <footer className={cn(sheet ? 'border-t border-border-subtle bg-background px-4 py-3' : 'mt-6 border-t border-border-subtle pt-4')}>{actions}</footer>
      {!isDraftEdit && (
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
      )}
    </div>
  )
}

function SizeLine({
  fresh,
  dirty,
  summary,
  measuring,
  measured,
  baselineTokens,
  tokenDelta,
  fallbackEverything,
}: {
  fresh: boolean
  dirty: boolean
  summary: ProfileSummary | undefined
  measuring: boolean
  measured: { token_size: number; everything_size: number; measured_bytes: number; token_model: string } | undefined
  baselineTokens: number | undefined
  tokenDelta: number | undefined
  fallbackEverything: number | undefined
}) {
  // When `profile_measure` has returned a live measurement for unsaved edits (or a new/draft profile), show it + the delta.
  if (measured && (dirty || fresh)) {
    const everything = measured.everything_size
    const deltaTone = tokenDelta === undefined || tokenDelta === 0 ? 'text-fg-secondary' : tokenDelta > 0 ? 'text-warning' : 'text-success'
    return (
      <p className="flex flex-wrap items-baseline gap-x-1.5 text-[13px] text-fg-secondary" aria-busy={measuring} data-testid="profile-size-line">
        <span className="font-medium text-fg-primary tabular-nums" title={`${measured.measured_bytes.toLocaleString()} bytes · measured for ${measured.token_model}`}>
          {formatTokens(measured.token_size)}
        </span>
        {tokenDelta !== undefined && (dirty || baselineTokens !== undefined) && (
          <span
            data-token-delta={tokenDelta}
            className={cn('rounded-full border border-border-subtle bg-layer-1 px-1.5 py-0.5 text-xs font-medium tabular-nums', deltaTone)}
          >
            {formatTokenDelta(tokenDelta)}
          </span>
        )}
        {everything > 0 && <span className="tabular-nums">vs {formatTokens(everything)} Everything</span>}
        {measuring && <span>· measuring…</span>}
      </p>
    )
  }

  if (fresh) {
    if (baselineTokens !== undefined) {
      return (
        <p className="text-[13px] text-fg-secondary" aria-busy={measuring} data-testid="profile-size-line">
          <span className="font-medium text-fg-primary tabular-nums">{formatTokens(baselineTokens)}</span>
          {fallbackEverything && fallbackEverything > 0 ? ` vs ${formatTokens(fallbackEverything)} Everything` : ''}
          {measuring ? ' · measuring…' : ' · measured by the engine'}
        </p>
      )
    }
    return (
      <p className="text-[13px] text-fg-secondary" aria-busy={measuring} data-testid="profile-size-line">
        {measuring ? 'Measuring size with the engine…' : 'Its size is measured by the engine after the first save.'}
      </p>
    )
  }

  return (
    <p className="text-[13px] text-fg-secondary" aria-busy={measuring} data-testid="profile-size-line">
      <span className="font-medium text-fg-primary tabular-nums" title={`${summary!.measured_bytes.toLocaleString()} bytes · measured for ${summary!.token_model}`}>
        {formatTokens(summary!.token_size)}
      </span>{' '}
      · {measuring ? 'measuring again…' : 'measured by the engine from the real request; updates after save'}
    </p>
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
