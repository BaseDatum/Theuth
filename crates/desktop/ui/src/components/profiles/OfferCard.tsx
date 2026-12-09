import { useEffect, useId, useRef, useState, type FormEvent, type KeyboardEvent, type ReactNode } from 'react'
import { Puzzle, Server } from 'lucide-react'
import { cn } from 'cn'
import { errorText } from '@/components/settings/shared'
import { formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import { nameProblem, NAME_MAX } from '@/components/profiles/draft'
import { freeName, isNameClash, offerName, parseSource, type OfferMeasure } from '@/components/profiles/offers'
import { useAcceptOffer, useDismissOffer, useGroupMeta } from '@/components/profiles/queries'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import type { ProfileOffer } from '@/rpc/bindings/method.agent.output'

/** The same colours the group state control gives each state. */
const CHIP: Record<GroupState, string> = {
  included: 'bg-fg-accent text-primary-foreground',
  on_request: 'bg-info-bg text-fg-primary ring-1 ring-inset ring-info-border',
  off: 'bg-layer-3 text-fg-secondary',
}
const PLAIN_CHIP = 'rounded-md border border-border-subtle bg-layer-2 px-2 py-0.5 font-mono text-xs text-fg-secondary'

/** A labelled row of chips; `inline` puts the label beside them (the compact card in the Inbox). */
function Chips({ label, inline, children }: { label: string; inline: boolean; children: ReactNode }) {
  return (
    <div className={cn('flex min-w-0 gap-1', inline ? 'items-baseline gap-2' : 'flex-col')}>
      <h5 className={cn('text-xs font-medium text-fg-tertiary', inline && 'w-20 shrink-0')}>{label}</h5>
      <ul aria-label={label} className="flex min-w-0 flex-1 flex-wrap gap-1.5">
        {children}
      </ul>
    </div>
  )
}

/**
 * One suggested profile a plugin or MCP server offers (`profile_offers_list`): who proposed it, what it would turn on,
 * and three actions: Accept (creates it), Accept as… (creates it under a name you type) and Dismiss. Nothing is applied
 * before one of them. Failures show inside the card; a refused name opens the rename field with a free suggestion.
 * `existing` is every profile name `profiles_list` returned (built-ins included), to flag and avoid a clash.
 * `measure` is the engine's token measure when it reports one for the offer; without it nothing about size is shown.
 */
export function OfferCard({ offer, existing, compact = false, measure }: { offer: ProfileOffer; existing: readonly string[]; compact?: boolean; measure?: OfferMeasure }) {
  const uid = useId()
  const meta = useGroupMeta()
  const accept = useAcceptOffer()
  const dismiss = useDismissOffer()
  const base = offerName(offer)
  const { kind, name: sourceName } = parseSource(offer.source)
  const SourceIcon = kind === 'mcp' ? Server : Puzzle

  const [renaming, setRenaming] = useState(false)
  const [name, setName] = useState(base)
  const [focusTick, setFocusTick] = useState(0)
  const input = useRef<HTMLInputElement>(null)
  const opener = useRef<HTMLButtonElement>(null)
  useEffect(() => {
    if (focusTick === 0) return
    input.current?.focus()
    input.current?.select()
  }, [focusTick])

  const busy = accept.isPending || dismiss.isPending
  const error = accept.error ?? dismiss.error
  const taken = existing.includes(base)
  const problem = renaming ? nameProblem(name, existing) : null

  function openRename(to: string) {
    setName(to)
    setRenaming(true)
    setFocusTick((t) => t + 1)
  }
  function send(chosen: string | undefined) {
    dismiss.reset()
    accept.mutate(
      { id: offer.id, name: chosen },
      // The engine keeps the offer pending on a refused name: offer the rename path with a name that is free now.
      { onError: (e) => isNameClash(errorText(e)) && openRename(freeName(chosen ?? base, existing)) },
    )
  }
  function submit(e?: FormEvent) {
    e?.preventDefault()
    if (busy || problem) return
    send(name.trim())
  }
  function cancel() {
    setRenaming(false)
    opener.current?.focus()
  }
  function onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'Enter') submit(e)
    else if (e.key === 'Escape') {
      e.preventDefault()
      e.stopPropagation()
      cancel()
    }
  }

  const groups = Object.entries(offer.profile.groups).sort(([a], [b]) => {
    const rank = (id: string) => (meta.order.includes(id) ? meta.order.indexOf(id) : meta.order.length)
    return rank(a) - rank(b) || a.localeCompare(b)
  })
  const { skills, mcp, tools } = offer.profile
  const measured = measure && Number.isFinite(measure.token_size) ? measure : undefined

  return (
    <article aria-labelledby={`${uid}-title`} className={cn('@container flex min-w-0 flex-col rounded-lg border border-border-subtle bg-layer-1', compact ? 'gap-2 p-3' : 'gap-3 p-4')}>
      <header className="flex min-w-0 flex-col gap-1">
        <p className="flex min-w-0 items-center gap-1.5 text-xs text-fg-secondary">
          <SourceIcon aria-hidden className="size-3.5 shrink-0" />
          {compact && <span className="shrink-0 font-medium text-fg-primary">Suggested profile ·</span>}
          <span className="shrink-0">{kind === 'mcp' ? 'MCP server' : kind === 'plugin' ? 'Plugin' : 'Source'}</span>
          <span className="min-w-0 truncate font-mono font-medium text-fg-primary" title={offer.source}>
            {sourceName}
          </span>
        </p>
        <div className="flex min-w-0 items-baseline justify-between gap-2">
          <h4 id={`${uid}-title`} className="min-w-0 truncate font-mono text-sm font-semibold" title={base}>
            {base}
          </h4>
          {measured && (
            <span className="shrink-0 text-xs text-fg-secondary tabular-nums" title={`${measured.measured_bytes.toLocaleString()} bytes · measured for ${measured.token_model}`}>
              {formatTokens(measured.token_size)}
            </span>
          )}
        </div>
        {offer.profile.description && <p className={cn('text-[13px] text-fg-secondary', compact && 'line-clamp-2')}>{offer.profile.description}</p>}
      </header>

      <div className={cn('flex min-w-0 flex-col', compact ? 'gap-1.5' : 'gap-2.5')}>
        {groups.length > 0 && (
          <Chips inline={compact} label="Groups">
            {groups.map(([id, state]) => (
              <li key={id} data-group={id} data-state={state} className={cn('inline-flex max-w-full items-center gap-1 rounded-full px-2 py-0.5 text-xs font-medium', CHIP[state])}>
                <span className="truncate">{groupLabel(id, meta.labels[id])}</span>
                <span className="shrink-0 opacity-80">· {stateLabel(state)}</span>
              </li>
            ))}
          </Chips>
        )}
        {skills.length > 0 && (
          <Chips inline={compact} label="Skills">
            {skills.map((s) => (
              <li key={s} title={s} className={cn(PLAIN_CHIP, 'max-w-full truncate')}>
                {s === '*' ? 'All skills' : s}
              </li>
            ))}
          </Chips>
        )}
        {mcp.length > 0 && (
          <Chips inline={compact} label="MCP servers">
            {mcp.map((s) => (
              <li key={s} title={s} className={cn(PLAIN_CHIP, 'max-w-full truncate')}>
                {s === '*' ? 'All servers' : s.replace(/^mcp:/, '')}
              </li>
            ))}
          </Chips>
        )}
        {tools.length > 0 && (
          <Chips inline={compact} label="Single tools">
            {tools.map((s) => (
              <li key={s} title={s} className={cn(PLAIN_CHIP, 'max-w-full truncate')}>
                {s}
              </li>
            ))}
          </Chips>
        )}
      </div>

      {taken && !renaming && <p className="text-[13px] text-fg-tertiary">Name already in use — Accept as… to rename.</p>}

      {renaming && (
        <form onSubmit={submit} className="flex min-w-0 flex-col gap-1.5" aria-label={`Accept ${base} under another name`}>
          <label htmlFor={`${uid}-name`} className="text-sm font-medium">
            Profile name
          </label>
          <div className="flex min-w-0 flex-col gap-2 @sm:flex-row @sm:items-start">
            <div className="flex min-w-0 flex-1 flex-col gap-1.5">
              <Input
                id={`${uid}-name`}
                ref={input}
                dictate={false}
                value={name}
                maxLength={NAME_MAX}
                disabled={busy}
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                aria-invalid={problem !== null}
                aria-describedby={problem ? `${uid}-problem` : undefined}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={onKeyDown}
                className="font-mono pointer-coarse:h-11"
              />
              {problem && (
                <p id={`${uid}-problem`} role="alert" className="text-[13px] text-danger">
                  {problem}
                </p>
              )}
            </div>
            <div className="flex gap-2">
              <Button type="submit" disabled={busy || problem !== null} className="pointer-coarse:min-h-11">
                {accept.isPending ? 'Accepting…' : 'Accept with this name'}
              </Button>
              <Button type="button" variant="ghost" disabled={busy} onClick={cancel} className="pointer-coarse:min-h-11">
                Cancel
              </Button>
            </div>
          </div>
        </form>
      )}

      {error && (
        <p role="alert" className="rounded-md border border-danger-border/60 bg-danger-bg px-3 py-2 text-[13px] break-words text-fg-primary">
          {errorText(error)}
        </p>
      )}

      <div className="flex min-w-0 flex-col gap-2 @sm:flex-row @sm:flex-wrap @sm:items-center">
        <Button size={compact ? 'sm' : 'default'} disabled={busy} aria-describedby={`${uid}-title`} onClick={() => send(undefined)} className="pointer-coarse:min-h-11">
          {accept.isPending && !renaming ? 'Accepting…' : 'Accept'}
        </Button>
        <Button
          ref={opener}
          size={compact ? 'sm' : 'default'}
          variant="outline"
          disabled={busy}
          aria-describedby={`${uid}-title`}
          aria-expanded={renaming}
          onClick={() => (renaming ? input.current?.focus() : openRename(taken ? freeName(base, existing) : base))}
          className="pointer-coarse:min-h-11"
        >
          Accept as…
        </Button>
        <Button size={compact ? 'sm' : 'default'} variant="ghost" disabled={busy} aria-describedby={`${uid}-title`} onClick={() => (accept.reset(), dismiss.mutate(offer.id))} className="text-fg-secondary pointer-coarse:min-h-11 @sm:ml-auto">
          {dismiss.isPending ? 'Dismissing…' : 'Dismiss'}
        </Button>
      </div>
    </article>
  )
}
