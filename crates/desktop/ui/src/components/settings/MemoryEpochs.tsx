import { useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { copyField, fromGetter, fromInfo, setterField } from '@/components/settings/copy/fields'
import { Count, Row, Section, refreshInfo, useAction } from '@/components/settings/shared'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import {
  EPOCHS_DEFAULTS,
  EPOCHS_RANGES,
  type EpochsSettings,
  compactAtPercentError,
  compactAtToPercent,
  epochsQueryKeys,
  epochsSettingsSet,
  percentToCompactAt,
  useEpochsSettings,
} from '@/lib/epochsSettings'
import { useApi } from '@/lib/rpc'
import type { CompactStyle } from '@/rpc/bindings/method.agent.output'
import { useConnection } from '@/store/connection'

const COMPACT: [CompactStyle, string][] = [
  ['summary', 'Summary'],
  ['cut', 'Cut'],
  ['snap', 'Snap'],
]

/** Settings › Context › Epochs sub-tab: compact style (`set_compact_style`) and `epochs_settings_get/set`. */
export function MemoryEpochs() {
  const api = useApi()
  const qc = useQueryClient()
  const info = useConnection((s) => s.info)
  const setCompact = useAction((style: CompactStyle) => api.set_compact_style(style).then(() => refreshInfo(api)))
  const epochs = useEpochsSettings()
  const saveEpochs = useAction((next: EpochsSettings) => epochsSettingsSet(api, next), {
    keys: [epochsQueryKeys.settings],
    onSuccess: (next) => {
      qc.setQueryData(epochsQueryKeys.settings, next)
    },
  })
  const [compactAtError, setCompactAtError] = useState<string | null>(null)
  const cfg = epochs.data
  const showBudgets = epochs.supported || cfg !== undefined
  const busy = !cfg || saveEpochs.isPending
  const patch = (p: Partial<EpochsSettings>) => cfg && saveEpochs.mutate({ ...cfg, ...p })
  const compactAtServer = saveEpochs.error && /compact_at/.test(saveEpochs.error.message) ? saveEpochs.error.message : null
  const compactAtProblem = compactAtError ?? compactAtServer

  return (
    <>
      <p className="mb-6 text-[13px] text-fg-secondary">Classic windows: when the window fills, older turns are folded into a summary head.</p>
      <Section
        title="Compaction"
        copy={
          cfg
            ? copyField({
                id: 'epochs',
                label: 'Epochs settings',
                value: cfg,
                format: (v) => `compact at ${v.compact_at === 0 ? 'off' : `${compactAtToPercent(v.compact_at)} %`}, tail ${v.tail_tokens.toLocaleString('en-US')} tokens`,
                plan: (v) => ({ kind: 'calls', calls: [{ method: 'epochs_settings_set', args: [v] }] }),
                read: fromGetter('epochs_settings_get', (raw) => raw as EpochsSettings),
              })
            : undefined
        }
      >
        <Row
          label="Compact style"
          description="How a compaction builds the new context head."
          copy={setterField('compact-style', 'Compact style', info?.compact_style, 'set_compact_style', { read: fromInfo((i) => i.compact_style) })}
        >
          <Select name="compact_style" value={info?.compact_style} disabled={!info || setCompact.isPending} onValueChange={(v) => setCompact.mutate(v as CompactStyle)}>
            <SelectTrigger className="w-40" aria-label="Compact style">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {COMPACT.map(([id, label]) => (
                <SelectItem key={id} value={id}>
                  {label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Row>
        {showBudgets ? (
          <>
            <Row
              label="Compact at"
              description={
                epochs.isError
                  ? `Could not read epochs settings: ${epochs.error.message}`
                  : "Percentage of the model's context window that triggers an automatic fold; 0 turns auto-compaction off. 0 or 30–98 %, default 80 %."
              }
            >
              <Count
                aria-label="Compact at (% of window)"
                value={cfg ? compactAtToPercent(cfg.compact_at) : undefined}
                placeholder={cfg ? compactAtToPercent(EPOCHS_DEFAULTS.compact_at) : undefined}
                min={0}
                max={EPOCHS_RANGES.compact_at_pct[1]}
                disabled={busy}
                action={{
                  mutate: (pct) => {
                    const wire = percentToCompactAt(pct)
                    if (wire === null) {
                      setCompactAtError(compactAtPercentError(pct))
                      return
                    }
                    setCompactAtError(null)
                    patch({ compact_at: wire })
                  },
                  isPending: saveEpochs.isPending,
                }}
              />
              <span className="text-xs text-fg-tertiary">%</span>
            </Row>
            {compactAtProblem && (
              <p role="alert" className="pt-2 text-xs text-danger">
                {compactAtProblem}
              </p>
            )}
            <Row label="Tail kept after a fold" description="Verbatim tail token ceiling kept after a fold (capped at 35 % of headroom). 2000–200000 tokens, default 40000.">
              <Count
                aria-label="Tail kept after a fold (tokens)"
                value={cfg?.tail_tokens}
                placeholder={cfg ? EPOCHS_DEFAULTS.tail_tokens : undefined}
                min={EPOCHS_RANGES.tail_tokens[0]}
                max={EPOCHS_RANGES.tail_tokens[1]}
                disabled={busy}
                action={{ mutate: (n) => patch({ tail_tokens: n }), isPending: saveEpochs.isPending }}
              />
            </Row>
            <Row label="Image budget" description="Archive image token ceiling kept in a snap head (capped at 25 % of headroom); 0 drops images. 0–200000 tokens, default 30000.">
              <Count
                aria-label="Image budget (tokens)"
                value={cfg?.image_tokens}
                placeholder={cfg ? EPOCHS_DEFAULTS.image_tokens : undefined}
                min={EPOCHS_RANGES.image_tokens[0]}
                max={EPOCHS_RANGES.image_tokens[1]}
                disabled={busy}
                action={{ mutate: (n) => patch({ image_tokens: n }), isPending: saveEpochs.isPending }}
              />
            </Row>
            <Row label="Head + tail ceiling" description="Absolute token ceiling on the summary head plus verbatim tail after a fold. 20000–1000000 tokens, default 120000.">
              <Count
                aria-label="Head + tail ceiling (tokens)"
                value={cfg?.target_tokens}
                placeholder={cfg ? EPOCHS_DEFAULTS.target_tokens : undefined}
                min={EPOCHS_RANGES.target_tokens[0]}
                max={EPOCHS_RANGES.target_tokens[1]}
                disabled={busy}
                action={{ mutate: (n) => patch({ target_tokens: n }), isPending: saveEpochs.isPending }}
              />
            </Row>
          </>
        ) : (
          <p className="pt-3 text-[13px] text-fg-tertiary">Threshold and token budget settings require a newer engine.</p>
        )}
      </Section>
    </>
  )
}
