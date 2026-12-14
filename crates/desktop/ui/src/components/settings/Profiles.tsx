import { useEffect, useMemo, useRef, useState } from 'react'
import { useRouter } from '@tanstack/react-router'
import { BookTemplate, ChevronDown, Plus, Sparkles } from 'lucide-react'
import { cn } from 'cn'
import { Empty, errorText } from '@/components/settings/shared'
import { SuggestedProfiles } from '@/components/profiles/SuggestedProfiles'
import { GROUP_CHIP_STYLE, formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import { ProfileEditor } from '@/components/profiles/ProfileEditor'
import { draftFromSummary, type Draft } from '@/components/profiles/draft'
import { freeName } from '@/components/profiles/offers'
import {
  groupIds,
  useGroupMeta,
  useProfileAgents,
  useProfileDraftSupported,
  useProfiles,
  useProfilesSupported,
  useSkillOptions,
  type GroupMeta,
} from '@/components/profiles/queries'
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
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { MobileScreen } from '@/components/ui/safe-chrome'
import { useIsMobile } from '@/hooks/use-mobile'
import { useDrafts } from '@/lib/drafts'
import type { ProfileSummary } from '@/rpc/bindings/method.agent.output'

/** Prompt seeded into a new chat when the owner clicks "Describe it and let theuth draft it". */
export const DRAFT_PROFILE_PROMPT = 'Draft a tool profile for me using profile_draft: '

/** What is open on the right (or in the phone sheet): a saved profile, or a new one (blank, duplicated, or from a template). `null` = nothing. */
type Sel =
  | { kind: 'profile'; name: string }
  | { kind: 'new'; key: string; initial?: Draft; baselineTokens?: number }
  | null

const sameSel = (a: Sel, b: Sel) =>
  a === b ||
  (a?.kind === b?.kind &&
    (a?.kind === 'profile'
      ? b?.kind === 'profile' && a.name === b.name
      : a?.kind === 'new' && b?.kind === 'new' && a.key === b.key))

/** Settings › Agent › Profiles: bundles of prompts, tools and skills an agent starts a session with (fixed for that whole session). */
export function Profiles() {
  if (!useProfilesSupported()) return <Empty>Profiles need a newer engine. Update the engine this app is connected to.</Empty>
  return <ProfilesPanel />
}

function ProfilesPanel() {
  const profiles = useProfiles()
  const meta = useGroupMeta()
  const skills = useSkillOptions()
  const usedBy = useProfileAgents()
  const draftSupported = useProfileDraftSupported()
  const router = useRouter({ warn: false })
  const mobile = useIsMobile()
  const [sel, setSel] = useState<Sel>(null)
  const [dirty, setDirty] = useState(false)
  const [asking, setAsking] = useState<{ to: Sel } | null>(null)
  const opener = useRef<HTMLElement | null>(null)
  const seq = useRef(0)

  const list = profiles.data
  // Wide layouts always show an editor: the first profile until the owner picks another.
  const open: Sel = sel ?? (!mobile && list?.[0] ? { kind: 'profile', name: list[0].name } : null)
  const summary = open?.kind === 'profile' ? list?.find((p) => p.name === open.name) : undefined
  const ids = useMemo(() => groupIds(list?.flatMap((p) => Object.keys(p.groups)) ?? [], meta), [list, meta])
  const existing = useMemo(() => list?.map((p) => p.name) ?? [], [list])
  const templates = useMemo(() => (list ?? []).filter((p) => p.builtin), [list])

  function go(to: Sel) {
    if (sameSel(to, open)) return
    if (dirty) return setAsking({ to })
    opener.current = to ? (document.activeElement as HTMLElement | null) : opener.current
    setSel(to)
  }

  function openNew(initial?: Draft, baselineTokens?: number) {
    seq.current += 1
    go({ kind: 'new', key: `new-${seq.current}`, initial, baselineTokens })
  }

  const suggestFree = (candidate: string) => (existing.includes(candidate) ? freeName(candidate, existing) : candidate)

  function startFromTemplate(tpl: ProfileSummary) {
    const base = draftFromSummary(tpl, skills.names)
    openNew({ ...base, name: suggestFree(`${tpl.name}-custom`) }, tpl.token_size)
  }

  function duplicateProfile(draft: Draft, tokenSize: number) {
    openNew({ ...draft, name: suggestFree(`${draft.name}-copy`) }, tokenSize)
  }

  function openDraftChat() {
    useDrafts.getState().setText('', DRAFT_PROFILE_PROMPT)
    void router?.navigate({ to: '/' })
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
        key={open.kind === 'profile' ? `p:${open.name}` : open.key}
        summary={summary}
        initialDraft={open.kind === 'new' ? open.initial : undefined}
        baselineTokens={open.kind === 'new' ? open.baselineTokens : undefined}
        ids={ids}
        meta={meta}
        existing={existing}
        installedSkills={skills.names}
        sheet={mobile}
        measuring={profiles.isFetching}
        onBack={() => go(null)}
        onDirty={setDirty}
        onSaved={(name) => {
          setDirty(false)
          setSel({ kind: 'profile', name })
        }}
        onDeleted={() => {
          setDirty(false)
          setSel(null)
        }}
        onDuplicate={duplicateProfile}
      />
    ) : null

  return (
    <div className="@container flex min-w-0 flex-col gap-4">
      <SuggestedProfiles existing={existing} />
      <p className="max-w-prose text-[13px] text-fg-secondary">
        A profile is a bundle of tool groups, skills and MCP servers. A session gets its profiles when it starts and keeps them until it ends: a change here applies from the next session, not to chats that are already running.
      </p>
      <div className="flex min-w-0 flex-col gap-6 @xl:flex-row @xl:items-start" inert={mobile && open !== null ? true : undefined}>
        <aside aria-label="Profiles" className="w-full min-w-0 @xl:sticky @xl:top-0 @xl:w-72 @xl:shrink-0">
          <div className="mb-3 flex flex-col gap-2">
            <Button variant="outline" size="sm" className="w-full pointer-coarse:min-h-11" onClick={() => openNew()}>
              <Plus />
              New profile
            </Button>
            {templates.length > 0 && (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button variant="outline" size="sm" className="w-full justify-between pointer-coarse:min-h-11">
                    <span className="inline-flex min-w-0 items-center gap-1.5 truncate">
                      <BookTemplate aria-hidden className="size-3.5 shrink-0" />
                      <span className="truncate">Start from a template</span>
                    </span>
                    <ChevronDown aria-hidden className="size-3.5 shrink-0 text-fg-tertiary" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="start" className="w-64">
                  {templates.map((tpl) => (
                    <DropdownMenuItem key={tpl.name} onSelect={() => startFromTemplate(tpl)} className="flex flex-col items-start gap-0.5">
                      <span className="flex w-full items-baseline justify-between gap-2">
                        <span className="truncate font-mono text-xs font-medium">{tpl.name}</span>
                        <span className="shrink-0 text-[11px] text-fg-tertiary tabular-nums">{formatTokens(tpl.token_size)}</span>
                      </span>
                      {tpl.description && <span className="line-clamp-2 text-xs text-fg-secondary">{tpl.description}</span>}
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            )}
            {draftSupported && (
              <Button variant="secondary" size="sm" className="w-full pointer-coarse:min-h-11" onClick={openDraftChat}>
                <Sparkles aria-hidden className="size-3.5 shrink-0" />
                <span className="truncate">Describe it and let theuth draft it</span>
              </Button>
            )}
          </div>
          <div className={cn(!mobile && 'max-h-72 overflow-y-auto @xl:max-h-none')}>
            <ProfileList list={list ?? []} open={open} ids={ids} meta={meta} usedBy={usedBy} onOpen={go} />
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

function ProfileList({
  list,
  open,
  ids,
  meta,
  usedBy,
  onOpen,
}: {
  list: ProfileSummary[]
  open: Sel
  ids: readonly string[]
  meta: GroupMeta
  usedBy: ReadonlyMap<string, readonly string[]>
  onOpen: (to: Sel) => void
}) {
  return (
    <ul className="flex flex-col gap-1.5">
      {open?.kind === 'new' && (
        <li>
          <div aria-current="true" className="rounded-md border border-border-strong bg-layer-1 px-3 py-2 text-sm text-fg-secondary">
            New profile <span className="text-fg-tertiary">(not saved)</span>
          </div>
        </li>
      )}
      {list.map((p) => {
        const current = open?.kind === 'profile' && open.name === p.name
        const agents = usedBy.get(p.name) ?? []
        const groupEntries = ids.filter((id) => id in p.groups).map((id) => [id, p.groups[id]!] as const)
        const included = groupEntries.filter(([, s]) => s === 'included')
        const onRequest = groupEntries.filter(([, s]) => s === 'on_request')
        const off = groupEntries.filter(([, s]) => s === 'off')
        return (
          <li key={p.name}>
            <button
              type="button"
              aria-current={current ? 'true' : undefined}
              onClick={() => onOpen({ kind: 'profile', name: p.name })}
              className={cn(
                'flex w-full min-w-0 flex-col gap-1.5 rounded-md border px-3 py-2 text-left outline-none transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11',
                current ? 'border-border-strong bg-layer-1' : 'border-border-subtle/70 hover:bg-layer-1',
              )}
            >
              <span className="flex min-w-0 items-baseline justify-between gap-2">
                <span className="min-w-0 truncate font-mono text-sm font-medium" title={p.name}>
                  {p.name}
                </span>
                <span className="shrink-0 text-xs text-fg-secondary tabular-nums" title={`${p.measured_bytes.toLocaleString()} bytes · measured for ${p.token_model}`}>
                  {formatTokens(p.token_size)}
                </span>
              </span>
              {(p.builtin || p.description) && (
                <span className="flex min-w-0 items-start gap-1.5">
                  {p.builtin && <BuiltinBadge edited={p.source === 'user'} />}
                  {p.description && <span className="line-clamp-2 min-w-0 text-[13px] text-fg-secondary">{p.description}</span>}
                </span>
              )}
              {groupEntries.length > 0 && (
                <span className="flex min-w-0 flex-wrap gap-1" aria-label={`Groups in ${p.name}`}>
                  {included.map(([id]) => (
                    <span
                      key={id}
                      data-chip-group={id}
                      data-state="included"
                      title={`${groupLabel(id, meta.labels[id])}: ${stateLabel('included')}`}
                      className={cn('max-w-full truncate rounded-full px-1.5 py-0.5 text-[10px] leading-tight font-medium', GROUP_CHIP_STYLE.included)}
                    >
                      {groupLabel(id, meta.labels[id])}
                    </span>
                  ))}
                  {onRequest.map(([id]) => (
                    <span
                      key={id}
                      data-chip-group={id}
                      data-state="on_request"
                      title={`${groupLabel(id, meta.labels[id])}: ${stateLabel('on_request')}`}
                      className={cn('max-w-full truncate rounded-full px-1.5 py-0.5 text-[10px] leading-tight font-medium', GROUP_CHIP_STYLE.on_request)}
                    >
                      {groupLabel(id, meta.labels[id])}
                    </span>
                  ))}
                  {off.length > 0 && (
                    <span
                      data-state="off"
                      title={`Off: ${off.map(([id]) => groupLabel(id, meta.labels[id])).join(', ')}`}
                      className={cn('rounded-full px-1.5 py-0.5 text-[10px] leading-tight font-medium', GROUP_CHIP_STYLE.off)}
                    >
                      {off.length} off
                    </span>
                  )}
                </span>
              )}
              {agents.length > 0 && (
                <span data-used-by={agents.join(',')} className="truncate text-[11px] text-fg-tertiary" title={`Used by: ${agents.join(', ')}`}>
                  Used by {agents.join(', ')}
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
