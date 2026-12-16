import { useState } from 'react'
import { Count, Range, Row, Section } from '@/components/settings/shared'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { ENDLESS_DEFAULTS, scaledMarks, tailPairError, tokenEstimate } from '@/lib/endless'
import type { EndlessConfig, ModelInfo, TailCacheTtl, TailMode } from '@/rpc/bindings/method.agent.output'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'

export interface SharedMemoryProps {
  s: EndlessConfig | undefined
  busy: boolean
  savePending: boolean
  saveError: Error | null
  patch: (p: Partial<EndlessConfig>) => void
  models: ModelInfo[] | undefined
  info: Info | null
}

/**
 * Shared verbatim tail controls (`agent.endless.tail_*`, `cold_after_secs`).
 * Rendered in both Fractal and Log sub-tabs with a subtle note naming the other mode.
 */
export function TailSection({ s, busy, savePending, saveError, patch, models, info, sharedWith }: SharedMemoryProps & { sharedWith: 'Fractal' | 'Log' }) {
  const mode: TailMode = s?.tail_mode ?? ENDLESS_DEFAULTS.tail_mode
  const fixed = mode === 'fixed'
  const toUi = (v: number) => (fixed ? v / 1000 : Math.round(v * 100))
  const toWire = (v: number) => (fixed ? v * 1000 : v / 100)
  const [tailLow, setTailLow] = useState<number | null>(null)
  const [tailHigh, setTailHigh] = useState<number | null>(null)
  const [tailRefused, setTailRefused] = useState<string | null>(null)
  const lowUi = tailLow ?? toUi(fixed ? (s?.tail_low_bytes ?? ENDLESS_DEFAULTS.tail_low_bytes) : (s?.tail_low_share ?? ENDLESS_DEFAULTS.tail_low_share))
  const highUi = tailHigh ?? toUi(fixed ? (s?.tail_high_bytes ?? ENDLESS_DEFAULTS.tail_high_bytes) : (s?.tail_high_share ?? ENDLESS_DEFAULTS.tail_high_share))
  const tailLive = tailLow !== null || tailHigh !== null ? tailPairError(mode, toWire(lowUi), toWire(highUi)) : null
  const commitTail = (low: number, high: number) => {
    setTailLow(null)
    setTailHigh(null)
    const err = tailPairError(mode, toWire(low), toWire(high))
    setTailRefused(err)
    if (err) return
    patch(fixed ? { tail_low_bytes: toWire(low), tail_high_bytes: toWire(high) } : { tail_low_share: toWire(low), tail_high_share: toWire(high) })
  }
  const tailServer = saveError && /tail_/.test(saveError.message) ? saveError.message : null
  const tailProblem = tailLive ?? tailRefused ?? tailServer
  const defaultModel = models?.find((m) => m.id === info?.default_model)
  const resolvedTail = fixed ? null : scaledMarks(toWire(lowUi), toWire(highUi), defaultModel?.context ?? 0)
  const onModel = resolvedTail ? ` on ${defaultModel?.name ?? info?.default_model}` : ''

  return (
    <Section title="Tail" actions={<span className="text-xs text-fg-tertiary">Shared with {sharedWith}</span>}>
      <Row label="Tail sizing" description="How much of the newest chat the model reads word for word. Fixed size keeps the same bytes on every model; Scaled to the model takes a share of each model's window. Default Fixed size.">
        <Select
          name="tail_mode"
          value={mode}
          disabled={busy}
          onValueChange={(v) => {
            setTailRefused(null)
            patch({ tail_mode: v as TailMode })
          }}
        >
          <SelectTrigger className="w-48" aria-label="Tail sizing">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="fixed">Fixed size</SelectItem>
            <SelectItem value="scaled">Scaled to the model</SelectItem>
          </SelectContent>
        </Select>
      </Row>
      <Row
        stack
        label={
          <>
            Kept after a trim · <span className="tabular-nums">{fixed ? `${lowUi} KB` : `${lowUi} %`}</span>
            {resolvedTail && <span className="text-fg-tertiary tabular-nums">{` · about ${Math.round(resolvedTail.low / 1000)} KB`}</span>}
          </>
        }
        description={
          fixed
            ? `${tokenEstimate(lowUi * 1000)} of the newest messages stay word for word after a trim. 8–256 KB, default 24 KB.`
            : `The share of the model's turn allowance that stays word for word after a trim${onModel}${resolvedTail ? '' : '; resolved per chat from its model'}. 2–40 %, default 10 %.`
        }
      >
        <Range
          aria-label={fixed ? 'Kept after a trim in KB' : 'Kept after a trim in percent'}
          value={lowUi}
          min={fixed ? 8 : 2}
          max={fixed ? 256 : 40}
          step={fixed ? 4 : 1}
          disabled={busy}
          onChange={setTailLow}
          onCommit={(v) => commitTail(v, highUi)}
        />
      </Row>
      <Row
        stack
        label={
          <>
            Trim at · <span className="tabular-nums">{fixed ? `${highUi} KB` : `${highUi} %`}</span>
            {resolvedTail && <span className="text-fg-tertiary tabular-nums">{` · about ${Math.round(resolvedTail.high / 1000)} KB`}</span>}
          </>
        }
        description={
          fixed
            ? `${tokenEstimate(highUi * 1000)}: once the word-for-word part grows past this, its oldest turns move out of the verbatim tail in one cache rewrite. Above Kept after a trim. 16–512 KB, default 64 KB.`
            : `The share at which a trim is due${onModel}; above Kept after a trim. 5–60 %, default 25 %.`
        }
      >
        <Range
          aria-label={fixed ? 'Trim at in KB' : 'Trim at in percent'}
          value={highUi}
          min={fixed ? 16 : 5}
          max={fixed ? 512 : 60}
          step={fixed ? 8 : 1}
          disabled={busy}
          onChange={setTailHigh}
          onCommit={(v) => commitTail(lowUi, v)}
        />
      </Row>
      {tailProblem && (
        <p role="alert" className="pt-2 text-xs text-danger">
          {tailProblem}
        </p>
      )}
      <Row label="Trim early when idle" description="After this many idle seconds the provider's cache has expired anyway, so the next turn trims down to Kept after a trim at no extra cost. Empty = automatic: the provider's active cache lifetime (5 min or 1 hour on Anthropic). 0–86400 seconds.">
        <Count aria-label="Trim early when idle in seconds" value={s ? s.cold_after_secs || undefined : undefined} placeholder={s ? 'automatic' : undefined} blank={0} min={0} max={86_400} action={{ mutate: (n) => patch({ cold_after_secs: n }), isPending: savePending }} />
      </Row>
      <Row
        label="Anthropic tail cache"
        description="Prompt cache TTL on the conversation tail for Anthropic models. Auto stays on 5 minutes until the first real expiry after 5 minutes, then switches to 1 hour (subagents stay on 5 minutes). Default Auto."
      >
        <Select
          name="tail_cache_ttl"
          value={s?.tail_cache_ttl ?? ENDLESS_DEFAULTS.tail_cache_ttl}
          disabled={busy}
          onValueChange={(v) => patch({ tail_cache_ttl: v as TailCacheTtl })}
        >
          <SelectTrigger className="w-48" aria-label="Anthropic tail cache">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="auto">Auto (5m → 1h)</SelectItem>
            <SelectItem value="5m">5 minutes</SelectItem>
            <SelectItem value="1h">1 hour</SelectItem>
          </SelectContent>
        </Select>
      </Row>
      <Row
        label="Anthropic keep-warm pings"
        description="Send silent keep-warm pings at 50 and 100 min while idle with a pending wake on the 1-hour tail (at most 2 per idle stretch; turns off after 2 misses in a row). Default: off on Claude subscription, on for API-key routes."
      >
        <Switch
          aria-label="Anthropic keep-warm pings"
          checked={s?.keep_warm_pings ?? s?.keep_warm_pings_default ?? true}
          disabled={busy}
          onCheckedChange={(v) => patch({ keep_warm_pings: v })}
        />
      </Row>
    </Section>
  )
}

/**
 * Shared state ledger controls (`agent.endless.ledger`, `ledger_bytes`, and Fractal-only `ledger_suggestions`).
 */
export function LedgerSection({
  s,
  busy,
  savePending,
  patch,
  sharedWith,
  showSuggestions,
}: Pick<SharedMemoryProps, 's' | 'busy' | 'savePending' | 'patch'> & {
  sharedWith: 'Fractal' | 'Log'
  showSuggestions: boolean
}) {
  return (
    <Section title="Ledger" actions={<span className="text-xs text-fg-tertiary">Shared with {sharedWith}</span>}>
      <Row label="Keep a state ledger" description="A short record of what is true now (goals, decisions, constraints, open tasks, files touched) that the model keeps current through a ledger tool and reads every turn. Default on.">
        <Switch aria-label="Keep a state ledger" checked={s?.ledger ?? ENDLESS_DEFAULTS.ledger} disabled={busy} onCheckedChange={(v) => patch({ ledger: v })} />
      </Row>
      <Row label="Ledger size" description="How much the ledger may take in each turn, in KB. 1–16, default 4.">
        <Count aria-label="Ledger size in KB" value={s ? (s.ledger_bytes ?? ENDLESS_DEFAULTS.ledger_bytes) / 1000 : undefined} min={1} max={16} action={{ mutate: (n) => patch({ ledger_bytes: n * 1000 }), isPending: savePending }} />
      </Row>
      {showSuggestions && (
        <Row label="Show summary-model suggestions" description="Phrases in your own messages that read as a decision or a constraint are offered in the ledger as unconfirmed suggestions, for the model to confirm or drop. Needs the ledger. Default on.">
          <Switch aria-label="Show summary-model suggestions" checked={s?.ledger_suggestions ?? ENDLESS_DEFAULTS.ledger_suggestions} disabled={busy || !(s?.ledger ?? ENDLESS_DEFAULTS.ledger)} onCheckedChange={(v) => patch({ ledger_suggestions: v })} />
        </Row>
      )}
    </Section>
  )
}
