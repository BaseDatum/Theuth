import { ArrowDown, ArrowUp, Plus, Trash2 } from 'lucide-react'
import { ModelCombobox } from '@/components/chat/ModelCombobox'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { cn } from '@/lib/utils'
import type { EntryInfo, ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { FallbackModel } from '@/rpc/bindings/method.roster.input'

// Radix Select refuses '' as a value; represents a native (no external harness) fallback entry.
const NATIVE = '__native__'

/** Validation error for a fallback list: empty list is valid, every entry must pick a model. */
export function fallbackError(list: readonly FallbackModel[] | undefined): string | null {
  if (!list || list.length === 0) return null
  if (list.some((item) => !item.model.trim())) return 'Pick a model for every fallback entry, or remove empty rows.'
  return null
}

/** Build one wire `FallbackModel`, omitting `harness` when unset (native). */
function entryOf(model: string, harness: string | null | undefined): FallbackModel {
  const h = harness?.trim()
  return h ? { harness: h, model } : { model }
}

export function addFallbackEntry(list: readonly FallbackModel[]): FallbackModel[] {
  return [...list, { model: '' }]
}

export function removeFallbackEntry(list: readonly FallbackModel[], index: number): FallbackModel[] {
  return list.filter((_, i) => i !== index)
}

export function moveFallbackEntry(list: readonly FallbackModel[], index: number, delta: -1 | 1): FallbackModel[] {
  const next = index + delta
  if (next < 0 || next >= list.length) return [...list]
  const copy = [...list]
  const [moved] = copy.splice(index, 1)
  copy.splice(next, 0, moved!)
  return copy
}

export function updateFallbackHarness(list: readonly FallbackModel[], index: number, harness: string | null): FallbackModel[] {
  return list.map((item, i) => (i === index ? entryOf(item.model, harness) : item))
}

export function updateFallbackModel(list: readonly FallbackModel[], index: number, model: string): FallbackModel[] {
  return list.map((item, i) => (i === index ? entryOf(model, item.harness) : item))
}

/**
 * Ordered list of usage-limit fallback `{harness?, model}` pairs for an agent.
 * Reuses `ModelCombobox` and engine-provided ACP harnesses (`useHarnesses()`).
 */
export function FallbackModelEditor({
  value,
  models,
  harnesses,
  onChange,
  error,
}: {
  value: readonly FallbackModel[]
  models: ModelInfo[]
  harnesses: EntryInfo[]
  onChange: (next: FallbackModel[]) => void
  error?: string
}) {
  const harnessNames = harnesses.map((h) => h.name)
  return (
    <div className="flex flex-col gap-2 sm:col-span-2">
      <div className="flex items-center justify-between gap-2">
        <Label className="text-[13px]">Fallback models</Label>
        <Button type="button" size="sm" variant="outline" onClick={() => onChange(addFallbackEntry(value))}>
          <Plus className="size-3.5" aria-hidden="true" />
          Add fallback
        </Button>
      </div>
      {value.length === 0 ? (
        <p className="text-xs text-fg-tertiary">
          When this agent hits a usage limit, its session tries each fallback pair in order before pausing.
        </p>
      ) : (
        <>
          <p className="text-xs text-fg-tertiary">
            Tried in order when this agent hits a usage limit. Leave harness on Native for a built-in theuth session.
          </p>
          <ol aria-label="Fallback models" className="flex flex-col gap-2">
            {value.map((entry, i) => {
              const selectedHarness = entry.harness?.trim() || null
              const extraHarness = selectedHarness && !harnessNames.includes(selectedHarness) ? selectedHarness : null
              const missingModel = !entry.model.trim()
              return (
                <li
                  key={i}
                  className={cn(
                    'flex flex-col gap-2 rounded-lg border border-border-subtle bg-layer-1/50 p-2 sm:flex-row sm:items-center',
                    missingModel && 'border-warning/60',
                  )}
                >
                  <div className="flex min-w-0 items-center gap-2 sm:contents">
                    <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-layer-2 text-[11px] font-medium text-fg-secondary tabular-nums">
                      {i + 1}
                    </span>
                    <div className="min-w-0 flex-1 sm:w-36 sm:flex-none">
                      <Select
                        value={selectedHarness ?? NATIVE}
                        onValueChange={(v) => onChange(updateFallbackHarness(value, i, v === NATIVE ? null : v))}
                      >
                        <SelectTrigger
                          id={`rt-fallback-harness-${i}`}
                          size="sm"
                          className="w-full"
                          aria-label={`Fallback ${i + 1} harness`}
                        >
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value={NATIVE}>Native</SelectItem>
                          {harnessNames.map((name) => (
                            <SelectItem key={name} value={name}>
                              {name}
                            </SelectItem>
                          ))}
                          {extraHarness && (
                            <SelectItem value={extraHarness}>
                              {extraHarness}
                            </SelectItem>
                          )}
                        </SelectContent>
                      </Select>
                    </div>
                    <div className="flex shrink-0 items-center gap-0.5 sm:order-last">
                      <Button
                        type="button"
                        size="icon-sm"
                        variant="ghost"
                        aria-label={`Move fallback ${i + 1} up`}
                        disabled={i === 0}
                        onClick={() => onChange(moveFallbackEntry(value, i, -1))}
                      >
                        <ArrowUp className="size-3.5" aria-hidden="true" />
                      </Button>
                      <Button
                        type="button"
                        size="icon-sm"
                        variant="ghost"
                        aria-label={`Move fallback ${i + 1} down`}
                        disabled={i === value.length - 1}
                        onClick={() => onChange(moveFallbackEntry(value, i, 1))}
                      >
                        <ArrowDown className="size-3.5" aria-hidden="true" />
                      </Button>
                      <Button
                        type="button"
                        size="icon-sm"
                        variant="ghost"
                        aria-label={`Remove fallback ${i + 1}`}
                        onClick={() => onChange(removeFallbackEntry(value, i))}
                      >
                        <Trash2 className="size-3.5" aria-hidden="true" />
                      </Button>
                    </div>
                  </div>
                  <div className="min-w-0 flex-1">
                    {/* Fallback wire entries carry `{harness?, model}` only; effort stays on the agent/session. */}
                    <ModelCombobox
                      id={`rt-fallback-model-${i}`}
                      aria-label={`Fallback ${i + 1} model`}
                      size="sm"
                      className={cn('w-full border border-border-subtle bg-background', !missingModel && 'text-foreground')}
                      models={models}
                      value={entry.model || null}
                      effort={undefined}
                      onChange={(id) => {
                        if (id) onChange(updateFallbackModel(value, i, id))
                      }}
                    />
                  </div>
                </li>
              )
            })}
          </ol>
        </>
      )}
      {error && <p className="text-xs text-danger">{error}</p>}
    </div>
  )
}
