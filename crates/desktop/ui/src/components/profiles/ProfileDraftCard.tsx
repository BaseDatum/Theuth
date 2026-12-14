import { useId, useMemo, useState, type ReactNode } from 'react'
import { Check, Pencil, SlidersHorizontal, X } from 'lucide-react'
import { cn } from 'cn'
import { ToolSpinner } from '@/components/chat/Indicators'
import { errorText } from '@/components/settings/shared'
import { GROUP_CHIP_STYLE, formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import { ProfileEditor } from '@/components/profiles/ProfileEditor'
import { draftFromDraftCard, parseProfileDraftCard } from '@/components/profiles/profile-draft'
import { groupIds, useGroupMeta, useProfileDraftDecide, useProfiles, useSkillOptions } from '@/components/profiles/queries'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { MobileScreen } from '@/components/ui/safe-chrome'
import { useIsMobile } from '@/hooks/use-mobile'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileDraftCard as ProfileDraftPayload, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'
import type { Entry } from '@/store/sessions'

type Tool = Extract<Entry, { kind: 'tool' }>

const PLAIN_CHIP = 'rounded-md border border-border-subtle bg-layer-2 px-2 py-0.5 font-mono text-xs text-fg-secondary'

function Chips({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <h5 className="text-xs font-medium text-fg-tertiary">{label}</h5>
      <ul aria-label={label} className="flex min-w-0 flex-wrap gap-1.5">
        {children}
      </ul>
    </div>
  )
}

function outcomeSummary(result: ProfileDraftDecideResult): { badge: string; detail: string; tone: 'success' | 'neutral' } {
  if (result.choice === 'discard') {
    return { badge: 'Discarded', detail: `Draft “${result.card.name}” was discarded; nothing was saved.`, tone: 'neutral' }
  }
  const saved = result.saved_profile ?? result.card.name
  if (result.choice === 'save_and_assign' && result.assigned_to) {
    return {
      badge: 'Saved & assigned',
      detail: `Saved profile “${saved}” and assigned it to ${result.assigned_to}.`,
      tone: 'success',
    }
  }
  return { badge: 'Saved', detail: `Saved profile “${saved}”.`, tone: 'success' }
}

/**
 * Interactive deliverable card for `profile_draft` tool calls in chat (desktop, iPad and phone).
 * Displays the drafted profile's name, description, three-state group chips, skills, MCP servers,
 * single tools, and the engine-measured token size against `Everything`.
 *
 * Actions call `profile_draft_decide(draft_id, choice, assign_to, edited)` directly from the
 * generated bindings. `Edit` opens the reused Settings › Profiles editor prefilled with the draft
 * (inside `MobileScreen` safe-chrome on phone, a dialog on desktop/iPad) and submits `edited`.
 */
export function ProfileDraftCard({
  tool,
  card: directCard,
  readOnly,
}: {
  tool?: Tool
  session?: string
  /** Direct wire payload (optional override for callers/tests that already hold `ProfileDraftCard`). */
  card?: ProfileDraftPayload
  readOnly?: boolean
}) {
  const uid = useId()
  const meta = useGroupMeta()
  const profiles = useProfiles()
  const skillsOpt = useSkillOptions()
  const mobile = useIsMobile()

  const running = tool ? !tool.interrupted && (tool.pending || !tool.result) : false
  const failed = tool?.result?.isError === true

  const card = useMemo(
    () => directCard ?? (tool ? parseProfileDraftCard(tool.args, tool.result?.output, meta.order) : null),
    [directCard, tool, meta.order],
  )

  const [editing, setEditing] = useState(false)
  const [decided, setDecided] = useState<ProfileDraftDecideResult | null>(null)

  const decide = useProfileDraftDecide({
    onSuccess: (res) => {
      setDecided(res)
      setEditing(false)
    },
  })

  const ids = useMemo(() => groupIds(card ? Object.keys(card.groups) : [], meta), [card, meta])
  const existing = useMemo(() => (profiles.data ?? []).map((p) => p.name), [profiles.data])

  if (running) {
    return (
      <div className="my-2 flex min-w-0 items-center gap-2 rounded-xl border border-border-subtle bg-layer-1 px-3.5 py-3 text-sm">
        <SlidersHorizontal aria-hidden className="size-4 shrink-0 text-fg-secondary" />
        <span className="font-medium text-fg-primary">Drafting profile…</span>
        <ToolSpinner />
      </div>
    )
  }

  if (failed && tool?.result) {
    return (
      <div className="my-2 min-w-0 overflow-hidden rounded-xl border border-danger-border/60 bg-layer-1 text-sm">
        <div className="flex items-center gap-2 border-b border-border-subtle px-3.5 py-2.5">
          <SlidersHorizontal aria-hidden className="size-4 shrink-0 text-danger" />
          <span className="font-medium text-fg-primary">Draft profile</span>
          <Badge variant="outline" className="ml-auto border-danger-border bg-danger-bg text-[11px] font-medium text-danger">
            failed
          </Badge>
        </div>
        <div className="px-3.5 py-2.5 font-mono text-xs wrap-anywhere whitespace-pre-wrap text-danger">{tool.result.output}</div>
      </div>
    )
  }

  if (!card) {
    return (
      <div className="my-2 min-w-0 rounded-xl border border-border-subtle bg-layer-1 px-3.5 py-3 text-sm text-fg-secondary">
        {tool?.result?.output ?? 'Profile draft unavailable.'}
      </div>
    )
  }

  // After a decision lands, reflect the saved profile (if edited) while keeping the measured comparison.
  const displayName = decided?.saved_profile ?? card.name
  const displayDesc = decided?.profile ? (decided.profile.description ?? null) : (card.description ?? null)
  const displayGroups = decided?.profile?.groups ? { ...Object.fromEntries(ids.map((id) => [id, 'off' as const])), ...decided.profile.groups } : card.groups
  const displaySkills = decided?.profile?.skills ?? card.skills
  const displayMcp = decided?.profile?.mcp ?? card.mcp
  const displayTools = decided?.profile?.tools ?? card.tools

  const pct = card.everything_token_size > 0 ? Math.min(100, Math.round((card.token_size / card.everything_token_size) * 100)) : 0
  const outcome = decided ? outcomeSummary(decided) : null
  const disabled = Boolean(readOnly) || decide.isPending || decided !== null
  const assignTo = card.assign_to && card.assign_to.trim() ? card.assign_to.trim() : null

  const submitDirect = (choice: 'save' | 'save_and_assign' | 'discard') => {
    decide.reset()
    decide.mutate({
      draftId: card.draft_id,
      choice,
      assignTo: choice === 'save_and_assign' ? assignTo : null,
      edited: null,
    })
  }

  const submitEdited = (choice: 'save' | 'save_and_assign', edited: Profile) => {
    decide.reset()
    decide.mutate({
      draftId: card.draft_id,
      choice,
      assignTo: choice === 'save_and_assign' ? assignTo : null,
      edited,
    })
  }

  const editorNode = (
    <ProfileEditor
      summary={undefined}
      initialDraft={draftFromDraftCard(card)}
      ids={ids}
      meta={meta}
      existing={existing}
      installedSkills={skillsOpt.names}
      sheet={mobile}
      measuring={false}
      draftEdit={{
        assignTo,
        baselineTokens: card.token_size,
        everythingTokens: card.everything_token_size,
        pending: decide.isPending,
        error: decide.error,
        onSave: (edited) => submitEdited('save', edited),
        onSaveAndAssign: assignTo ? (edited) => submitEdited('save_and_assign', edited) : undefined,
        onCancel: () => {
          decide.reset()
          setEditing(false)
        },
      }}
      onBack={() => {
        decide.reset()
        setEditing(false)
      }}
    />
  )

  return (
    <>
      <article
        aria-labelledby={`${uid}-title`}
        data-profile-draft={card.draft_id}
        className="@container my-2 min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1 text-sm"
      >
        <header className="flex flex-wrap items-start gap-2 border-b border-border-subtle px-3.5 py-2.5">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <SlidersHorizontal aria-hidden className="size-4 shrink-0 text-fg-secondary" />
            <span className="shrink-0 text-xs font-medium text-fg-tertiary">Draft profile</span>
            <h4 id={`${uid}-title`} className="min-w-0 truncate font-mono text-sm font-semibold text-fg-primary" title={displayName}>
              {displayName}
            </h4>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            {outcome ? (
              <Badge
                variant="outline"
                data-draft-outcome={decided?.choice}
                className={cn(
                  'text-[11px] font-medium',
                  outcome.tone === 'success' ? 'border-success-border bg-success-bg text-success' : 'text-fg-secondary',
                )}
              >
                {outcome.tone === 'success' ? <Check aria-hidden className="size-3" /> : <X aria-hidden className="size-3" />}
                {outcome.badge}
              </Badge>
            ) : (
              <Badge variant="outline" className="text-[11px] font-normal text-fg-secondary">
                draft · awaiting decision
              </Badge>
            )}
          </div>
        </header>

        <div className="flex min-w-0 flex-col gap-3 px-3.5 py-3">
          {displayDesc && <p className="text-[13px] text-fg-secondary">{displayDesc}</p>}

          {/* Engine-measured token size against Everything (never computed in the UI). */}
          <div className="flex min-w-0 flex-col gap-1.5 rounded-lg border border-border-subtle bg-background px-3 py-2">
            <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs">
              <span className="font-medium text-fg-primary tabular-nums" title={card.token_model ? `${card.measured_bytes.toLocaleString()} bytes · measured for ${card.token_model}` : undefined}>
                {formatTokens(card.token_size)}
              </span>
              <span className="text-fg-secondary tabular-nums">
                vs {formatTokens(card.everything_token_size)} Everything{card.everything_token_size > 0 ? ` (${pct}%)` : ''}
              </span>
            </div>
            {card.everything_token_size > 0 && (
              <div
                role="meter"
                aria-label="Measured profile size vs Everything"
                aria-valuemin={0}
                aria-valuemax={card.everything_token_size}
                aria-valuenow={card.token_size}
                className="h-1.5 w-full overflow-hidden rounded-full bg-layer-3"
              >
                <div className="h-full rounded-full bg-fg-accent transition-all" style={{ width: `${pct}%` }} />
              </div>
            )}
          </div>

          {ids.length > 0 && (
            <Chips label="Groups">
              {ids.map((id) => {
                const state = displayGroups[id] ?? 'off'
                return (
                  <li
                    key={id}
                    data-group={id}
                    data-state={state}
                    className={cn('inline-flex max-w-full items-center gap-1 rounded-full px-2 py-0.5 text-xs font-medium', GROUP_CHIP_STYLE[state])}
                  >
                    <span className="truncate">{groupLabel(id, meta.labels[id])}</span>
                    <span className="shrink-0 opacity-80">· {stateLabel(state)}</span>
                  </li>
                )
              })}
            </Chips>
          )}

          {displaySkills.length > 0 && (
            <Chips label="Skills">
              {displaySkills.map((s) => (
                <li key={s} title={s} className={cn(PLAIN_CHIP, 'max-w-full truncate')}>
                  {s === '*' ? 'All skills' : s}
                </li>
              ))}
            </Chips>
          )}

          {displayMcp.length > 0 && (
            <Chips label="MCP servers">
              {displayMcp.map((s) => (
                <li key={s} title={s} className={cn(PLAIN_CHIP, 'max-w-full truncate')}>
                  {s === '*' ? 'All servers' : s.replace(/^mcp:/, '')}
                </li>
              ))}
            </Chips>
          )}

          {displayTools.length > 0 && (
            <Chips label="Single tools">
              {displayTools.map((s) => (
                <li key={s} title={s} className={cn(PLAIN_CHIP, 'max-w-full truncate')}>
                  {s}
                </li>
              ))}
            </Chips>
          )}

          {card.exists && !decided && (
            <p className="text-xs text-warning">A profile named “{card.name}” already exists. Use Edit to choose a different name before saving.</p>
          )}

          {outcome && (
            <p role="status" className="rounded-md border border-border-subtle bg-background px-3 py-2 text-[13px] text-fg-primary">
              {outcome.detail}
            </p>
          )}

          {decide.error != null && !editing && (
            <p role="alert" className="rounded-md border border-danger-border/60 bg-danger-bg px-3 py-2 text-[13px] break-words text-fg-primary">
              {errorText(decide.error)}
            </p>
          )}
        </div>

        <footer className="flex min-w-0 flex-col gap-2 border-t border-border-subtle px-3.5 py-2.5 @sm:flex-row @sm:flex-wrap @sm:items-center">
          <Button size="sm" disabled={disabled} onClick={() => submitDirect('save')} className="pointer-coarse:min-h-11">
            {decide.isPending ? 'Saving…' : 'Save'}
          </Button>
          {assignTo && (
            <Button size="sm" variant="outline" disabled={disabled} onClick={() => submitDirect('save_and_assign')} className="pointer-coarse:min-h-11">
              Save and assign to {assignTo}
            </Button>
          )}
          <Button
            size="sm"
            variant="outline"
            disabled={disabled}
            onClick={() => {
              decide.reset()
              setEditing(true)
            }}
            className="pointer-coarse:min-h-11"
          >
            <Pencil aria-hidden className="size-3.5" />
            Edit
          </Button>
          <Button size="sm" variant="ghost" disabled={disabled} onClick={() => submitDirect('discard')} className="text-fg-secondary pointer-coarse:min-h-11 @sm:ml-auto">
            Discard
          </Button>
        </footer>
      </article>

      {editing && mobile && (
        <MobileScreen
          role="dialog"
          aria-modal="true"
          aria-label={`Edit profile draft ${card.name}`}
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              decide.reset()
              setEditing(false)
            }
          }}
        >
          {editorNode}
        </MobileScreen>
      )}

      {editing && !mobile && (
        <Dialog
          open
          onOpenChange={(o) => {
            if (!o) {
              decide.reset()
              setEditing(false)
            }
          }}
        >
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
            <DialogHeader className="sr-only">
              <DialogTitle>Edit profile draft {card.name}</DialogTitle>
              <DialogDescription>Modify the drafted profile before saving.</DialogDescription>
            </DialogHeader>
            {editorNode}
          </DialogContent>
        </Dialog>
      )}
    </>
  )
}
