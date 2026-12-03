import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { ChevronRight } from 'lucide-react'
import { Fragment, useEffect, useState } from 'react'
import { ModelCombobox } from '@/components/chat/ModelCombobox'
import { copyField, fromGetter } from '@/components/settings/copy/fields'
import { LedgerSection, type SharedMemoryProps, TailSection } from '@/components/settings/MemoryShared'
import { Count, Range, Row, Section } from '@/components/settings/shared'
import { SummaryTestCall } from '@/components/settings/SummaryTestCall'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { ENDLESS_DEFAULTS, autoProfile, tokenEstimate, useCompactorLabel } from '@/lib/endless'
import { queryKeys, useApi } from '@/lib/rpc'
import type { CompactorProfile } from '@/rpc/bindings/method.agent.output'

/** The numeric keys of `ENDLESS_DEFAULTS`: the Advanced rows' fields. */
type Key = { [K in keyof typeof ENDLESS_DEFAULTS]: (typeof ENDLESS_DEFAULTS)[K] extends number ? K : never }[keyof typeof ENDLESS_DEFAULTS]

const PROFILES: [CompactorProfile, string][] = [
  ['auto', 'Automatic'],
  ['standard', 'Standard'],
  ['small', 'Small'],
]

/** The Advanced rows by group: key, label, help, the engine's validated range, and the step (1 = whole numbers). The engine default is the placeholder while the key is absent. */
export const ADVANCED: readonly (readonly [string | null, readonly (readonly [Key, string, string, number, number, number])[]])[] = [
  [
    null,
    [
      ['attempt_secs', 'Attempt seconds', 'Cloud attempt limit: how long one summary call to a cloud model may run before it is cancelled and retried. 10–3600, default 120.', 10, 3600, 1],
      ['local_attempt_secs', 'Local attempt seconds', 'Local attempt limit: the same for a local model, which is slower to load and to answer. 30–7200, default 600.', 30, 7200, 1],
      ['local_ctx_bytes', 'Local context bytes', 'Local prompt history size: how much of the chat a local model reads per summary call. 4000–256000, default 24000.', 4_000, 256_000, 1],
      ['local_jobs', 'Local jobs', 'Local summaries at once: calls a local model runs in parallel. 1–16, default 1.', 1, 16, 1],
    ],
  ],
  [
    'Request size',
    [
      ['raw_bytes', 'Unsummarized lines in full', 'Newest waiting lines sent verbatim, in bytes; older ones fold to one line. 4000–128000, default 32000.', 4_000, 128_000, 1],
      ['compactor_ctx_bytes', 'Summary context', 'Chat history sent with each summary call, in bytes, any model. Standard profile only. 8000–256000, default 48000.', 8_000, 256_000, 1],
    ],
  ],
  [
    'Speed & spend',
    [
      ['batch_units', 'Lines per summary call', 'Waiting lines summarized together in one call. Standard profile only. 1–64, default 16.', 1, 64, 1],
      ['jobs', 'Summaries at once (cloud)', 'Parallel summary calls per chat. Standard profile only. 1–32, default 8.', 1, 32, 1],
      ['max_usd_per_call', 'Spend per call (USD)', 'The most one summary call may cost. 0.001–10, default 0.10.', 0.001, 10, 0.001],
      ['max_usd_per_session_day', 'Daily spend per chat (USD)', "Settling pauses for the rest of the UTC day once a chat's summaries cost this much; 0 = no cap. 0–1000, default 5.", 0, 1000, 0.01],
    ],
  ],
]

export interface MemoryFractalProps extends SharedMemoryProps {
  focus: string | null
  settingsError: Error | null
}

/** Settings › Context › Fractal sub-tab: View, shared Tail, Compactor, shared Ledger (+ suggestions), Recall. */
export function MemoryFractal({ s, busy, savePending, saveError, patch, models, info, focus, settingsError }: MemoryFractalProps) {
  const canTitle = useQuerySupport(['title_model'])
  const api = useApi()
  // Live preview while the slider moves: the label and the token estimate follow the thumb before the write.
  const [viewKb, setViewKb] = useState<number | null>(null)
  const [slackPct, setSlackPct] = useState<number | null>(null)
  const kb = viewKb ?? (s ? s.view_bytes / 1000 : 128)
  const pct = slackPct ?? (s ? s.slack * 100 : 12.5)
  const [mergePct, setMergePct] = useState<number | null>(null)
  const merge = mergePct ?? Math.round((s?.merge_at ?? ENDLESS_DEFAULTS.merge_at) * 100)
  // 177 U5: the model a summary call would use now — the compactor model, else the title model; else each chat's own.
  const title = useQuery({ queryKey: queryKeys.titleModel, queryFn: () => api.title_model(), enabled: canTitle && (!!s && !s.model) })
  const testModel = s?.model ?? title.data?.id
  // R1-D3: `null` resolves to the title model when one is set; the picker's first row names what that is right now.
  const resolved = useCompactorLabel(null)
  // 194: the picked compactor model's effort chips (none while unset: the fallback chain has no effort).
  const compactor = models?.find((m) => m.id === s?.model)
  // 201 §7.1: what Automatic resolves to for the model a summary call would use now.
  const profile = s?.profile ?? ENDLESS_DEFAULTS.profile
  const resolvedProfile = autoProfile(models?.find((m) => m.id === testModel))

  // The control is disabled until the settings load, and a disabled control takes no focus.
  useEffect(() => {
    if (busy) return
    if (focus === 'model') document.getElementById('compactor-model')?.focus()
    if (focus === 'spend') document.querySelector<HTMLInputElement>('input[aria-label="Daily spend per chat (USD)"]')?.focus()
  }, [focus, busy])

  return (
    <>
      <p className="mb-6 text-[13px] text-fg-secondary">Older turns are summarised into a tree the model can zoom into.</p>
      <Section
        title="View"
        // 227: the fractal-context settings copy as one (`endless_settings_set`).
        copy={
          s
            ? copyField({
                id: 'endless',
                label: 'Context settings',
                value: s,
                format: (v) => `fractal context ${v.default_chat ? 'on' : 'off'} for new chats, with this machine’s tail, compactor and recall settings`,
                plan: (v) => ({ kind: 'calls', calls: [{ method: 'endless_settings_set', args: [v] }] }),
                read: fromGetter('endless_settings_get', (raw) => raw as typeof s),
              })
            : undefined
        }
      >
        <Row
          stack
          label={
            <>
              View size · <span className="tabular-nums">{kb} KB</span>
            </>
          }
          description={
            settingsError
              ? `Could not read the context settings: ${settingsError.message}`
              : `${tokenEstimate(kb * 1000)} of the whole chat the model reads every turn; the distant past gets coarser to fit. 16–256 KB.`
          }
        >
          <Range
            aria-label="View size in KB"
            value={kb}
            min={16}
            max={256}
            step={8}
            disabled={busy}
            onChange={setViewKb}
            onCommit={(v) => {
              setViewKb(null)
              patch({ view_bytes: v * 1000 })
            }}
          />
        </Row>
        <Row
          stack
          label={
            <>
              Slack · <span className="tabular-nums">{pct} %</span>
            </>
          }
          description="The view folds only once it outgrows the size by this much, then merges down to as far below it: fewer, larger rewrites and more of the view cached turn to turn."
        >
          <Range
            aria-label="Slack in percent"
            value={pct}
            min={0}
            max={50}
            step={2.5}
            disabled={busy}
            onChange={setSlackPct}
            onCommit={(v) => {
              setSlackPct(null)
              patch({ slack: v / 100 })
            }}
          />
        </Row>
        <Row
          stack
          label={
            <>
              Start merging at · <span className="tabular-nums">{merge} %</span>
            </>
          }
          description="Summary lines start merging into coarser ones once the view reaches this share of its size, so the merges are ready before they are needed. 50–100 %, default 75 %."
        >
          <Range
            aria-label="Start merging at in percent"
            value={merge}
            min={50}
            max={100}
            step={5}
            disabled={busy}
            onChange={setMergePct}
            onCommit={(v) => {
              setMergePct(null)
              patch({ merge_at: v / 100 })
            }}
          />
        </Row>
      </Section>
      <TailSection s={s} busy={busy} savePending={savePending} saveError={saveError} patch={patch} models={models} info={info} sharedWith="Log" />
      <Section title="Compactor">
        <Row
          stack
          label="Compactor model"
          description="Writes the one-line summaries in the background. Unset, it follows the title model (your cheap side-call choice) when one is set, else the session's own model. A change applies to the next summary call, and calls still running on the previous model are cancelled; no restart. Local models summarise one call at a time with a longer timeout: slower, but they finish. Its effort chips set how hard it thinks; Default keeps thinking off."
        >
          <ModelCombobox
            id="compactor-model"
            aria-label="Compactor model"
            className="max-w-64 max-md:w-full max-md:max-w-none"
            models={models ?? []}
            value={s?.model}
            none={{ label: resolved }}
            disabled={busy}
            onChange={(id) => patch({ model: id })}
            effort={compactor && compactor.efforts.length > 0 ? { levels: compactor.efforts, current: s?.effort, onSelect: (effort) => patch({ effort }) } : undefined}
          />
        </Row>
        <Row
          wide
          label="Test summary call"
          description={testModel ? `Sends one summary of a fixed sample to ${testModel}, as the summariser would, and shows what came back.` : "Unset with no title model, each chat summarises with its own model: pick a compactor model to test it."}
        >
          <SummaryTestCall model={testModel} />
        </Row>
        <Row
          label="Profile"
          description={
            <>
              How the summariser works. Standard batches lines with a long chat context; Small sends one message per call with a short prompt, for tiny or local models. Automatic picks Small for a local model or one that reads 32 k tokens or less. Default Automatic.
              {profile === 'auto' && <span className="block pt-1 text-fg-tertiary">{resolvedProfile ? `Automatic · ${resolvedProfile.profile}, because ${resolvedProfile.reason}` : 'Automatic · decided per chat from its summary model'}</span>}
            </>
          }
        >
          <Select name="profile" value={profile} disabled={busy} onValueChange={(v) => patch({ profile: v as CompactorProfile })}>
            <SelectTrigger className="w-40" aria-label="Compactor profile">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {PROFILES.map(([id, label]) => (
                <SelectItem key={id} value={id}>
                  {label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Row>
        <Row label="Describe images" description="When an image leaves the word-for-word part, the summariser writes a one-line description of it; zoom brings the original back. Default on.">
          <Switch aria-label="Describe images" checked={(s?.describe_images ?? ENDLESS_DEFAULTS.describe_images) !== 'off'} disabled={busy} onCheckedChange={(v) => patch({ describe_images: v ? 'auto' : 'off' })} />
        </Row>
        <Row stack label="Guards" description="Every summary line is checked before it is kept: no copied text, nothing the message does not say, no status words, one line in the format. Failures retry with the correction named.">
          <span className="text-sm text-fg-secondary">copy · grounding · status · format — always on</span>
        </Row>
        <Collapsible defaultOpen={focus === 'spend'}>
          <CollapsibleTrigger className="mt-3 flex items-center gap-1 text-[13px] text-fg-secondary [&[data-state=open]>svg]:rotate-90">
            <ChevronRight className="size-3.5 transition-transform" /> Advanced
          </CollapsibleTrigger>
          {/* Mounted while closed (hidden by `data-state`, as `forceMount` keeps Radix from hiding it), so the fields render statically. */}
          <CollapsibleContent forceMount className="pt-1 data-[state=closed]:hidden">
            {ADVANCED.map(([group, rows]) => (
              <Fragment key={group ?? ''}>
                {group && <h4 className="mt-4 text-[13px] font-semibold">{group}</h4>}
                {rows.map(([key, label, help, min, max, step]) => (
                  <Row key={key} label={label} description={help}>
                    <Count aria-label={label} value={s?.[key]} min={min} max={max} step={step < 1 ? step : undefined} placeholder={s && ENDLESS_DEFAULTS[key]} action={{ mutate: (n) => patch({ [key]: n }), isPending: savePending }} />
                  </Row>
                ))}
              </Fragment>
            ))}
          </CollapsibleContent>
        </Collapsible>
      </Section>
      <LedgerSection s={s} busy={busy} savePending={savePending} patch={patch} sharedWith="Log" showSuggestions />
      <Section title="Recall">
        <Row label="Prefetch size" description="Recall hits for the new message, in bytes, added after the newest messages so the model sees relevant older detail without asking; 0 turns it off. 0–8000, default 2000.">
          <Count aria-label="Prefetch size in bytes" value={s?.prefetch_bytes} placeholder={s && ENDLESS_DEFAULTS.prefetch_bytes} min={0} max={8_000} action={{ mutate: (n) => patch({ prefetch_bytes: n }), isPending: savePending }} />
        </Row>
        <Row label="Keep zoomed lines unmerged" description="A summary line the model zoomed into keeps its detail through the next trim instead of merging into a coarser one. Default on.">
          <Switch aria-label="Keep zoomed lines unmerged" checked={s?.age_by_use ?? ENDLESS_DEFAULTS.age_by_use} disabled={busy} onCheckedChange={(v) => patch({ age_by_use: v })} />
        </Row>
      </Section>
    </>
  )
}
