import { useState } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import type { AgentFile, AgentLimits, AgentSummary } from '@/rpc/bindings/method.roster.output'
import { agentPutPayload } from './RuntimeAccessFields'
import { useAgentActions } from './queries'

type Key = keyof AgentLimits

/** The four limits, in the order the engine documents them: its field name, what it counts. */
const FIELDS: readonly { key: Key; label: string; hint: string }[] = [
  { key: 'max_live_children', label: 'Live children per session', hint: 'Unfinished subagent sessions, in one session.' },
  { key: 'max_live_children_agent', label: 'Live children per agent', hint: 'Unfinished subagent sessions, across all its sessions.' },
  { key: 'max_spawns_per_hour', label: 'Spawns per hour', hint: 'spawn_subagent calls in a rolling 60 minutes.' },
  { key: 'max_model_calls_per_hour', label: 'Model calls per hour', hint: 'Model calls in a rolling 60 minutes, streams and subagents included.' },
]

/** The engine's `u32`: the largest value it accepts. */
const MAX = 4_294_967_295

const EMPTY: Record<Key, string> = { max_live_children: '', max_live_children_agent: '', max_spawns_per_hour: '', max_model_calls_per_hour: '' }

const draftOf = (limits: AgentLimits | null | undefined): Record<Key, string> =>
  Object.fromEntries(FIELDS.map(({ key }) => [key, limits?.[key] == null ? '' : String(limits[key])])) as Record<Key, string>

/** `undefined` when `text` is acceptable (empty = unset), else what is wrong with it. */
export function limitError(text: string): string | undefined {
  const t = text.trim()
  if (t === '') return undefined
  return /^\d+$/.test(t) && Number(t) >= 1 && Number(t) <= MAX ? undefined : 'Enter a whole number, 1 or more, or leave it empty for the default.'
}

/** The overrides a draft sets (empty fields are left out), or `null` when it sets none. */
const limitsOf = (draft: Record<Key, string>): AgentLimits | null => {
  const set = FIELDS.filter(({ key }) => draft[key].trim() !== '')
  return set.length === 0 ? null : (Object.fromEntries(set.map(({ key }) => [key, Number(draft[key].trim())])) as AgentLimits)
}

/** What the engine applies for `key`, and whether the file sets it: "Effective 30 · default" / "Effective 12 · set here". */
function effectiveNote(file: AgentFile, summary: AgentSummary | undefined, key: Key): string {
  const value = summary?.effective_limits?.[key]
  const source = file.limits?.[key] == null ? 'default' : 'set here'
  return value === undefined ? `Effective value not reported · ${source}` : `Effective ${value} · ${source}`
}

/**
 * The agent's engine-enforced limits (`limits:` in its file): live subagents and the hourly spawn and model-call rates.
 * `editable` is the owner's `agent_put`; without it the effective values show read-only. Saving writes the whole file back
 * with only `limits` changed (empty fields are unset, so the engine default applies) and refetches the roster.
 */
export function LimitsForm({ file: f, summary: s, editable }: { file: AgentFile; summary: AgentSummary | undefined; editable: boolean }) {
  const { put } = useAgentActions()
  const [draft, setDraft] = useState(() => draftOf(f.limits))
  const errors = Object.fromEntries(FIELDS.map(({ key }) => [key, limitError(draft[key])])) as Record<Key, string | undefined>
  const invalid = FIELDS.some(({ key }) => errors[key] !== undefined)
  const dirty = JSON.stringify(limitsOf(draft)) !== JSON.stringify(limitsOf(draftOf(f.limits)))
  const edit = (next: Record<Key, string>) => {
    put.reset()
    setDraft(next)
  }
  const id = (key: Key, part: string) => `lim-${f.name}-${key}-${part}`
  return (
    <form
      className="flex flex-col gap-3"
      aria-label="Limits"
      onSubmit={(e) => {
        e.preventDefault()
        if (!editable || invalid || !dirty || put.isPending) return
        put.mutate(agentPutPayload({ ...f, limits: limitsOf(draft) }))
      }}
    >
      <p className="text-xs text-fg-tertiary">Caps the engine enforces on this agent and the subagents it spawns. Leave a field empty to use the engine default.</p>
      <div className="grid gap-x-8 gap-y-4 lg:grid-cols-2">
        {FIELDS.map(({ key, label, hint }) => {
          const error = errors[key]
          return (
            <div key={key} className="grid gap-x-4 gap-y-1.5 sm:grid-cols-[minmax(0,1fr)_9rem] sm:items-start">
              <div className="min-w-0">
                <Label htmlFor={id(key, 'input')} className="text-[13px]">
                  {label}
                </Label>
                <code className="block truncate font-mono text-[11px] text-fg-tertiary">{key}</code>
                <p className="text-xs text-fg-tertiary">{hint}</p>
                <p id={id(key, 'note')} className="text-xs tabular-nums text-fg-secondary">
                  {effectiveNote(f, s, key)}
                </p>
                {error && (
                  <p id={id(key, 'error')} className="text-xs text-danger">
                    {error}
                  </p>
                )}
              </div>
              {editable && (
                <Input
                  id={id(key, 'input')}
                  dictate={false}
                  inputMode="numeric"
                  autoComplete="off"
                  className="tabular-nums"
                  placeholder="default"
                  value={draft[key]}
                  disabled={put.isPending}
                  aria-invalid={error ? true : undefined}
                  aria-describedby={[id(key, 'note'), error && id(key, 'error')].filter(Boolean).join(' ')}
                  onChange={(e) => edit({ ...draft, [key]: e.target.value })}
                />
              )}
            </div>
          )
        })}
      </div>
      {editable ? (
        <div className="flex flex-wrap items-center gap-2">
          <Button type="submit" size="sm" disabled={!dirty || invalid || put.isPending}>
            {put.isPending ? 'Saving…' : 'Save limits'}
          </Button>
          <Button type="button" size="sm" variant="ghost" disabled={put.isPending || FIELDS.every(({ key }) => draft[key] === '')} onClick={() => edit(EMPTY)}>
            Reset to defaults
          </Button>
          {put.isError && (
            <p role="alert" className="min-w-0 basis-full break-words text-xs text-danger">
              {put.error.message}
            </p>
          )}
        </div>
      ) : (
        <p className="text-xs text-fg-tertiary">Only the owner can change limits.</p>
      )}
    </form>
  )
}
