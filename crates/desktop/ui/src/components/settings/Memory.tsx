import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { copyField, fromGetter } from '@/components/settings/copy/fields'
import { MemoryEpochs } from '@/components/settings/MemoryEpochs'
import { ADVANCED, MemoryFractal } from '@/components/settings/MemoryFractal'
import { logFields, MemoryLog } from '@/components/settings/MemoryLog'
import { Row, Section, useAction } from '@/components/settings/shared'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { useLogSettings } from '@/lib/logIndex'
import {
  MEMORY_MODES,
  MEMORY_MODE_LABELS,
  type MemoryDefaults,
  type MemoryMode,
  memoryDefaultsQueryKeys,
  setMemoryDefaults,
  useMemoryDefaults,
} from '@/lib/memoryDefaults'
import { queryKeys, useApi } from '@/lib/rpc'
import type { EndlessConfig } from '@/rpc/bindings/method.agent.output'
import { useConnection } from '@/store/connection'

export { ADVANCED, logFields }

const DEFAULT_ROWS: readonly (readonly [keyof MemoryDefaults, string, string])[] = [
  ['chat', 'Chats', "Default mode for new chats; each draft can still pick its own mode."],
  ['desk', 'Agents', "Default mode for agent desks whose agent file does not pick a mode; a running desk switches when idle."],
  ['meeting', 'Meetings', "Default mode for new meetings; the meeting start form can still pick its own mode."],
  ['subagent', 'Subagents', 'Default mode for subagents an agent or chat starts; Log becomes Epochs when the log index is off or the parent chat is private.'],
]

/** What the engine applies to a native subagent while `memory_defaults_get` leaves `subagent` unset. */
const SUBAGENT_UNSET: MemoryMode = 'epochs'

/**
 * Settings › Agent › Context (tab id `memory`):
 * - Top Defaults section: 3-way segmented pickers (`Epochs | Fractal | Log`) for Chats, Agents, Meetings, Subagents.
 * - Line sub-tabs: `Epochs | Fractal | Log` grouping each mode's settings, with shared Tail and Ledger in Fractal and Log.
 * `focus`: `model` focuses the compactor model; `spend` opens Advanced on the daily spend cap (both select Fractal).
 */
export function Memory({ focus = null, initialTab }: { focus?: string | null; initialTab?: MemoryMode }) {
  const canEndless = useQuerySupport(['endless_settings_get'])
  const canModels = useQuerySupport(['list_models'])
  const canLog = useQuerySupport(['log_settings_get', 'log_index_status'])
  const api = useApi()
  const qc = useQueryClient()
  const info = useConnection((s) => s.info)

  const settings = useQuery({ enabled: canEndless, queryKey: queryKeys.endlessSettings, queryFn: () => api.endless_settings_get() })
  const models = useQuery({ enabled: canModels, queryKey: queryKeys.models, queryFn: () => api.list_models() })
  const saveEndless = useAction((next: EndlessConfig) => api.endless_settings_set(next), {
    keys: [queryKeys.endlessSettings, memoryDefaultsQueryKeys.legacy],
  })

  const defaultsQuery = useMemoryDefaults()
  const logSettings = useLogSettings(canLog)
  const saveDefaults = useAction(
    (next: MemoryDefaults) =>
      setMemoryDefaults(next, {
        api,
        legacy: defaultsQuery.legacy,
        currentEndless: settings.data,
      }),
    {
      keys: [memoryDefaultsQueryKeys.defaults, queryKeys.endlessSettings],
      onSuccess: (next) => {
        if (!defaultsQuery.legacy) qc.setQueryData(memoryDefaultsQueryKeys.defaults, next)
      },
    },
  )

  const s = settings.data
  const endlessBusy = !s || saveEndless.isPending
  const patchEndless = (p: Partial<EndlessConfig>) => s && saveEndless.mutate({ ...s, ...p })

  const defaults = defaultsQuery.data
  const defaultsBusy = !defaults || saveDefaults.isPending
  const logIndexOff = canLog && logSettings.data?.index === false
  const logDisabled = defaultsQuery.legacy || !canLog || logIndexOff
  const logTitle = defaultsQuery.legacy || !canLog ? 'Needs a newer engine' : logIndexOff ? 'Log index is off — enable it in the Log tab' : undefined

  const updateDefaults = (patch: Partial<MemoryDefaults>) => {
    if (!defaults) return
    saveDefaults.mutate({ ...defaults, ...patch })
  }

  const [pickedTab, setPickedTab] = useState<MemoryMode | null>(initialTab ?? null)
  useEffect(() => {
    if (focus === 'model' || focus === 'spend') setPickedTab('endless')
  }, [focus])

  const defaultTab: MemoryMode =
    focus === 'model' || focus === 'spend'
      ? 'endless'
      : defaults?.chat && (defaults.chat !== 'log' || canLog)
        ? defaults.chat
        : 'epochs'
  const activeTab: MemoryMode = pickedTab && (pickedTab !== 'log' || canLog) ? pickedTab : defaultTab

  return (
    <>
      <Section
        title="Defaults"
        copy={
          !defaultsQuery.legacy && defaults
            ? copyField({
                id: 'memory-defaults',
                label: 'Context defaults',
                value: defaults,
                format: (v) => `chats ${MEMORY_MODE_LABELS[v.chat]}, agents ${MEMORY_MODE_LABELS[v.desk]}, meetings ${MEMORY_MODE_LABELS[v.meeting]}, subagents ${MEMORY_MODE_LABELS[v.subagent ?? SUBAGENT_UNSET]}`,
                plan: (v) => ({ kind: 'calls', calls: [{ method: 'memory_defaults_set', args: [v] }] }),
                read: fromGetter('memory_defaults_get', (raw) => raw as MemoryDefaults),
              })
            : undefined
        }
      >
        {DEFAULT_ROWS.map(([kind, label, description]) => {
          // Legacy engines keep no subagent default: the row is shown, not editable.
          const unsupported = kind === 'subagent' && defaultsQuery.legacy
          return (
            <Row key={kind} label={label} description={description}>
              <ToggleGroup
                type="single"
                variant="outline"
                size="sm"
                aria-label={label}
                title={unsupported ? 'Needs a newer engine' : undefined}
                value={defaults ? (defaults[kind] ?? SUBAGENT_UNSET) : ''}
                disabled={defaultsBusy || unsupported}
                onValueChange={(v) => v && updateDefaults({ [kind]: v as MemoryMode })}
              >
                {MEMORY_MODES.map(([mode, modeLabel]) => {
                  const disabled = mode === 'log' && logDisabled
                  return (
                    <ToggleGroupItem key={mode} value={mode} disabled={disabled} title={mode === 'log' ? logTitle : undefined}>
                      {modeLabel}
                    </ToggleGroupItem>
                  )
                })}
              </ToggleGroup>
            </Row>
          )
        })}
        <p className="mt-2 text-[13px] text-fg-tertiary">Used when a chat, agent or meeting doesn&apos;t pick its own mode.</p>
        {logIndexOff && (
          <p className="mt-1.5 text-[13px] text-fg-secondary">
            Log mode is disabled while the log index is off.{' '}
            <button type="button" className="underline underline-offset-2 hover:text-fg" onClick={() => setPickedTab('log')}>
              Open Log tab
            </button>
          </p>
        )}
      </Section>

      <Tabs value={activeTab} onValueChange={(v) => setPickedTab(v as MemoryMode)}>
        <TabsList variant="line" className="mb-6 w-full justify-start border-b border-border-subtle">
          <TabsTrigger value="epochs" className="flex-none px-3">
            Epochs
          </TabsTrigger>
          <TabsTrigger value="endless" className="flex-none px-3">
            Fractal
          </TabsTrigger>
          {canLog && (
            <TabsTrigger value="log" className="flex-none px-3">
              Log
            </TabsTrigger>
          )}
        </TabsList>
        <TabsContent value="epochs">
          <MemoryEpochs />
        </TabsContent>
        <TabsContent value="endless">
          <MemoryFractal
            s={s}
            busy={endlessBusy}
            savePending={saveEndless.isPending}
            saveError={saveEndless.error}
            patch={patchEndless}
            models={models.data}
            info={info}
            focus={focus}
            settingsError={settings.isError ? settings.error : null}
          />
        </TabsContent>
        {canLog && (
          <TabsContent value="log">
            <MemoryLog
              s={s}
              busy={endlessBusy}
              savePending={saveEndless.isPending}
              saveError={saveEndless.error}
              patch={patchEndless}
              models={models.data}
              info={info}
            />
          </TabsContent>
        )}
      </Tabs>
    </>
  )
}
