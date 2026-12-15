import { useNavigate } from '@tanstack/react-router'
import { Bot, Check, Layers, Pencil, Trash2 } from 'lucide-react'
import { useId, useMemo, type ReactNode } from 'react'
import { cn } from 'cn'
import { ToolSpinner } from '@/components/chat/Indicators'
import { toolCardFill } from '@/components/chat/tool-card'
import { formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import {
  draftFromParsed,
  outcomeLabel,
  parseProfileDraft,
  useDecideProfileDraft,
  useProfileDraftStore,
  type ProfileDraftOutcome,
} from '@/components/profiles/profile-draft'
import { useGroupMeta } from '@/components/profiles/queries'
import { errorText } from '@/components/settings/shared'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import type { Entry } from '@/store/sessions'

type Tool = Extract<Entry, { kind: 'tool' }>

/** Same semantic state colours used by `GroupStateControl` and `OfferCard`. */
const GROUP_CHIP: Record<GroupState, string> = {
  included: 'bg-fg-accent text-primary-foreground',
  on_request: 'bg-info-bg text-fg-primary ring-1 ring-inset ring-info-border',
  off: 'bg-layer-3 text-fg-secondary',
}

const STATE_RANK: Record<GroupState, number> = { included: 0, on_request: 1, off: 2 }

const PLAIN_CHIP = 'max-w-full truncate rounded-md border border-border-subtle bg-layer-2 px-2 py-0.5 font-mono text-xs text-fg-secondary'

function ChipRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <h5 className="text-[11px] font-medium tracking-wide text-fg-tertiary uppercase">{label}</h5>
      <ul aria-label={label} className="flex min-w-0 flex-wrap gap-1.5">
        {children}
      </ul>
    </div>
  )
}

function StatusBadge({
  running,
  failed,
  outcome,
}: {
  running: boolean
  failed: boolean
  outcome: ProfileDraftOutcome | undefined
}) {
  if (outcome?.kind === 'saved') {
    return (
      <Badge variant="outline" className="border-success-border bg-success-bg text-[11px] font-medium text-success">
        Saved
      </Badge>
    )
  }
  if (outcome?.kind === 'saved_and_assigned') {
    return (
      <Badge variant="outline" className="border-success-border bg-success-bg text-[11px] font-medium text-success">
        Saved &amp; assigned
      </Badge>
    )
  }
  if (outcome?.kind === 'discarded') {
    return (
      <Badge variant="outline" className="text-[11px] font-medium text-fg-tertiary">
        Discarded
      </Badge>
    )
  }
  if (failed) {
    return (
      <Badge variant="outline" className="border-danger-border bg-danger-bg text-[11px] font-medium text-danger">
        Failed
      </Badge>
    )
  }
  if (running) {
    return (
      <Badge variant="outline" className="text-[11px] font-normal text-fg-secondary">
        Measuring…
      </Badge>
    )
  }
  return (
    <Badge variant="outline" className="text-[11px] font-normal text-fg-secondary">
      Draft · awaiting decision
    </Badge>
  )
}

/**
 * Deliverable chat card for `profile_draft` tool calls: renders the drafted tool profile's
 * name, description, state-coloured group chips, skills, MCP servers, single tools, and the
 * engine-measured token size compared with `Everything`. Nothing is written until the owner
 * presses Save, Save and assign, Edit, or Discard.
 */
export function ProfileDraftCard({
  tool,
  session: _session,
  readOnly = false,
}: {
  tool: Tool
  session: string
  readOnly?: boolean
}) {
  const uid = useId()
  const navigate = useNavigate()
  const meta = useGroupMeta()
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const failed = tool.result?.isError === true

  const parsed = useMemo(
    () => parseProfileDraft(tool.args, failed ? undefined : tool.result?.output),
    [tool.args, tool.result?.output, failed],
  )

  const cardKey = parsed.draftId ?? tool.callId
  const outcome = useProfileDraftStore((s) => s.outcomes[cardKey] ?? (parsed.draftId ? s.outcomes[parsed.draftId] : undefined))
  const decide = useDecideProfileDraft()

  const sortedGroups = useMemo(() => {
    const catalogRank = (id: string) => {
      const idx = meta.order.indexOf(id)
      return idx < 0 ? meta.order.length : idx
    }
    return Object.entries(parsed.groups).sort(([aId, aState], [bId, bState]) => {
      return STATE_RANK[aState] - STATE_RANK[bState] || catalogRank(aId) - catalogRank(bId) || aId.localeCompare(bId)
    })
  }, [parsed.groups, meta.order])

  const hasMeasurement = parsed.tokenSize !== null && parsed.everythingTokenSize !== null
  const fillPct =
    hasMeasurement && parsed.everythingTokenSize! > 0
      ? Math.min(100, Math.max(2, Math.round((parsed.tokenSize! / parsed.everythingTokenSize!) * 100)))
      : 0

  const decided = outcome !== undefined
  const busy = decide.isPending
  const actionsDisabled = running || busy || decided || !parsed.draftId

  const pendingChoice = decide.isPending ? decide.variables?.choice : undefined

  const sizeTooltip = useMemo(() => {
    if (!hasMeasurement) return undefined
    const parts = [
      `${parsed.tokenSize!.toLocaleString()} tokens vs ${parsed.everythingTokenSize!.toLocaleString()} for Everything`,
    ]
    if (parsed.measuredBytes !== null && parsed.everythingMeasuredBytes !== null) {
      parts.push(`${parsed.measuredBytes.toLocaleString()} B vs ${parsed.everythingMeasuredBytes.toLocaleString()} B`)
    }
    if (parsed.tokenModel) parts.push(`measured for ${parsed.tokenModel}`)
    return parts.join(' · ')
  }, [hasMeasurement, parsed.tokenSize, parsed.everythingTokenSize, parsed.measuredBytes, parsed.everythingMeasuredBytes, parsed.tokenModel])

  function onSave() {
    if (!parsed.draftId || actionsDisabled) return
    decide.mutate({ draftId: parsed.draftId, choice: 'save', cardKey })
  }

  function onSaveAndAssign() {
    if (!parsed.draftId || !parsed.assignTo || actionsDisabled) return
    decide.mutate({ draftId: parsed.draftId, choice: 'save_and_assign', assignTo: parsed.assignTo, cardKey })
  }

  function onDiscard() {
    if (!parsed.draftId || actionsDisabled) return
    decide.mutate({ draftId: parsed.draftId, choice: 'discard', cardKey })
  }

  function onEdit() {
    if (!parsed.draftId || actionsDisabled) return
    useProfileDraftStore.getState().startEdit({
      draftId: parsed.draftId,
      draft: draftFromParsed(parsed),
      assignTo: parsed.assignTo,
      cardKey,
    })
    void navigate({ to: '/settings/$tab', params: { tab: 'profiles' } })
  }

  return (
    <article
      aria-labelledby={`${uid}-title`}
      data-profile-draft-card={parsed.draftId ?? tool.callId}
      className={cn('@container my-2 flex min-w-0 flex-col overflow-hidden rounded-xl border border-border-subtle text-sm', toolCardFill)}
    >
      {/* Header */}
      <header className="flex min-w-0 flex-col gap-1.5 border-b border-border-subtle px-4 py-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span className="inline-flex items-center gap-1.5 text-xs font-medium text-fg-secondary">
            <Layers aria-hidden className="size-3.5 shrink-0" />
            Profile draft
          </span>
          {running && <ToolSpinner />}
          <div className="ml-auto flex shrink-0 items-center gap-1.5">
            <StatusBadge running={running} failed={failed} outcome={outcome} />
          </div>
        </div>

        <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
          <h4 id={`${uid}-title`} className="min-w-0 truncate font-mono text-base font-semibold text-foreground" title={parsed.name || 'Unnamed profile'}>
            {parsed.name || 'Unnamed profile'}
          </h4>
          {parsed.assignTo && (
            <span className="inline-flex max-w-full items-center gap-1 rounded-full border border-border-subtle bg-layer-2 px-2 py-0.5 text-xs text-fg-secondary">
              <Bot aria-hidden className="size-3 shrink-0" />
              <span className="truncate">
                For <span className="font-mono font-medium text-foreground">{parsed.assignTo}</span>
              </span>
            </span>
          )}
        </div>

        {parsed.description && <p className="text-[13px] leading-relaxed text-fg-secondary">{parsed.description}</p>}
      </header>

      {/* Failed tool output */}
      {failed && tool.result && (
        <div role="alert" className="px-4 py-3 font-mono text-xs leading-relaxed wrap-anywhere whitespace-pre-wrap text-danger">
          {tool.result.output}
        </div>
      )}

      {/* Draft details */}
      {!failed && (
        <div className="flex min-w-0 flex-col gap-3.5 px-4 py-3.5">
          {/* Measured prompt size vs Everything (engine numbers only) */}
          {hasMeasurement && (
            <div
              data-profile-size
              title={sizeTooltip}
              className="flex min-w-0 flex-col gap-1.5 rounded-lg border border-border-subtle bg-layer-2/60 px-3 py-2.5"
            >
              <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5 text-xs">
                <span className="font-medium text-fg-secondary">Measured prompt size</span>
                <span className="tabular-nums text-fg-secondary">
                  <strong className="font-semibold text-foreground">{formatTokens(parsed.tokenSize!)}</strong>
                  {' vs '}
                  <span className="font-medium text-fg-primary">{formatTokens(parsed.everythingTokenSize!)}</span>
                  {' Everything'}
                </span>
              </div>
              <div aria-hidden className="h-1.5 w-full overflow-hidden rounded-full bg-layer-3">
                <div className="h-full rounded-full bg-fg-accent transition-all" style={{ width: `${fillPct}%` }} />
              </div>
            </div>
          )}

          {/* Tool groups */}
          {sortedGroups.length > 0 && (
            <ChipRow label="Groups">
              {sortedGroups.map(([id, state]) => (
                <li
                  key={id}
                  data-group={id}
                  data-state={state}
                  className={cn('inline-flex max-w-full items-center gap-1 rounded-full px-2.5 py-0.5 text-xs font-medium', GROUP_CHIP[state])}
                >
                  <span className="truncate">{groupLabel(id, meta.labels[id])}</span>
                  <span className="shrink-0 opacity-80">· {stateLabel(state)}</span>
                </li>
              ))}
            </ChipRow>
          )}

          {/* Skills, MCP servers, and Single tools */}
          {(parsed.skills.length > 0 || parsed.mcp.length > 0 || parsed.tools.length > 0) && (
            <div className="flex min-w-0 flex-wrap gap-x-6 gap-y-3">
              {parsed.skills.length > 0 && (
                <ChipRow label="Skills">
                  {parsed.skills.map((s) => (
                    <li key={s} title={s} className={PLAIN_CHIP}>
                      {s === '*' ? 'All skills' : s}
                    </li>
                  ))}
                </ChipRow>
              )}

              {parsed.mcp.length > 0 && (
                <ChipRow label="MCP servers">
                  {parsed.mcp.map((s) => (
                    <li key={s} title={s} className={PLAIN_CHIP}>
                      {s === '*' ? 'All servers' : s.replace(/^mcp:/, '')}
                    </li>
                  ))}
                </ChipRow>
              )}

              {parsed.tools.length > 0 && (
                <ChipRow label="Single tools">
                  {parsed.tools.map((s) => (
                    <li key={s} title={s} className={PLAIN_CHIP}>
                      {s}
                    </li>
                  ))}
                </ChipRow>
              )}
            </div>
          )}

          {/* Name clash advisory before decision */}
          {!decided && (parsed.exists || parsed.builtinClash) && (
            <p className="text-[13px] text-fg-tertiary">
              {parsed.builtinClash
                ? `“${parsed.name}” matches a built-in profile — click Edit to choose another name before saving.`
                : `A profile named “${parsed.name}” already exists — click Edit to rename before saving.`}
            </p>
          )}

          {/* RPC failure */}
          {decide.error && (
            <p role="alert" className="rounded-md border border-danger-border/60 bg-danger-bg px-3 py-2 text-[13px] wrap-anywhere text-fg-primary">
              {errorText(decide.error)}
            </p>
          )}
        </div>
      )}

      {/* Footer actions + outcome */}
      {!failed && !readOnly && (
        <footer className="flex min-w-0 flex-col gap-2.5 border-t border-border-subtle px-4 py-3">
          {outcome && (
            <div
              role="status"
              data-profile-draft-outcome={outcome.kind}
              className={cn(
                'flex items-center gap-1.5 text-xs font-medium',
                outcome.kind === 'discarded' ? 'text-fg-tertiary' : 'text-success',
              )}
            >
              {outcome.kind !== 'discarded' && <Check aria-hidden className="size-3.5 shrink-0" />}
              <span>{outcomeLabel(outcome, parsed.name)}</span>
            </div>
          )}

          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {parsed.assignTo && (
              <Button
                size="sm"
                disabled={actionsDisabled}
                aria-describedby={`${uid}-title`}
                onClick={onSaveAndAssign}
                className="w-full pointer-coarse:min-h-11 @sm:w-auto"
              >
                {pendingChoice === 'save_and_assign' ? 'Saving…' : `Save and assign to ${parsed.assignTo}`}
              </Button>
            )}
            <Button
              size="sm"
              variant={parsed.assignTo ? 'outline' : 'default'}
              disabled={actionsDisabled}
              aria-describedby={`${uid}-title`}
              onClick={onSave}
              className={cn('pointer-coarse:min-h-11', parsed.assignTo ? 'flex-1 @sm:flex-none' : 'w-full @sm:w-auto')}
            >
              {pendingChoice === 'save' ? 'Saving…' : 'Save'}
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={actionsDisabled}
              aria-describedby={`${uid}-title`}
              onClick={onEdit}
              className="flex-1 pointer-coarse:min-h-11 @sm:flex-none"
            >
              <Pencil aria-hidden className="size-3.5" />
              Edit
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={actionsDisabled}
              aria-describedby={`${uid}-title`}
              onClick={onDiscard}
              className="flex-1 text-fg-secondary pointer-coarse:min-h-11 @sm:ml-auto @sm:flex-none"
            >
              <Trash2 aria-hidden className="size-3.5" />
              {pendingChoice === 'discard' ? 'Discarding…' : 'Discard'}
            </Button>
          </div>
        </footer>
      )}
    </article>
  )
}
