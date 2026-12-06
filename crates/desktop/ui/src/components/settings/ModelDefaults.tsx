import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { useModels } from '@/components/agents/queries'
import { ModelCombobox } from '@/components/chat/ModelCombobox'
import { fromGetter, fromInfo, setterField } from '@/components/settings/copy/fields'
import type { CopyField } from '@/components/settings/copy/set-on-all'
import { Row, Section, useAction } from '@/components/settings/shared'
import { queryKeys, useApi } from '@/lib/rpc'
import { useConnection } from '@/store/connection'

/** `none` of the pickers that fall back to the new-sessions model (148 R2/R3): Subagents and theuth agent here, the Agents page and Meetings › Defaults. */
export const SAME_AS_NEW = { label: 'Same as new sessions' }

/** 188 A4: Settings › Models › Defaults — the model defaults (148, engine settings): new sessions, native subagents, the theuth agent. */
export function ModelDefaults() {
  const canQuery1 = useQuerySupport(["subagent_model"])
  const canQuery1_2 = useQuerySupport(["subagent_effort"])
  const canQuery1_3 = useQuerySupport(["theuth_agent_model"])
  const canQuery1_4 = useQuerySupport(["theuth_agent_effort"])
  const api = useApi()
  const info = useConnection((s) => s.info)
  const models = useModels()
  const subagentModel = useQuery({ enabled: canQuery1, queryKey: queryKeys.subagentModel, queryFn: () => api.subagent_model() })
  const subagentEffort = useQuery({ enabled: canQuery1_2, queryKey: queryKeys.subagentEffort, queryFn: () => api.subagent_effort() })
  const theuthModel = useQuery({ enabled: canQuery1_3, queryKey: queryKeys.theuthAgentModel, queryFn: () => api.theuth_agent_model() })
  const theuthEffort = useQuery({ enabled: canQuery1_4, queryKey: queryKeys.theuthAgentEffort, queryFn: () => api.theuth_agent_effort() })
  // R1: `session: null` + `manual` sets the default; `info` follows through `DefaultModelChanged` / `DefaultEffortChanged`.
  const setDefaultModel = useAction((id: string) => api.set_model(null, id, true))
  const setDefaultEffort = useAction((level: string | null) => api.set_effort(null, level, true))
  // 194 D4c: a model change may drop the stored effort, so its query refetches too.
  const setSubagentModel = useAction((id: string | null) => api.set_subagent_model(id), { keys: [queryKeys.subagentModel, queryKeys.subagentEffort] })
  const setSubagentEffort = useAction((level: string | null) => api.set_subagent_effort(level), { keys: [queryKeys.subagentEffort] })
  // R3: the roster synthesises theuth's `AgentFile.model` (194: and `effort`) from these, so the Agents page refetches too.
  const setTheuthModel = useAction((id: string | null) => api.set_theuth_agent_model(id), { keys: [queryKeys.theuthAgentModel, queryKeys.theuthAgentEffort, queryKeys.roster] })
  const setTheuthEffort = useAction((level: string | null) => api.set_theuth_agent_effort(level), { keys: [queryKeys.theuthAgentEffort, queryKeys.roster] })
  const current = models.data?.find((m) => m.id === info?.default_model)
  const subagent = models.data?.find((m) => m.id === subagentModel.data?.id)
  const theuth = models.data?.find((m) => m.id === theuthModel.data?.id)
  const modelName = (id: string | null | undefined) => (id ? (models.data?.find((m) => m.id === id)?.name ?? id) : SAME_AS_NEW.label)
  // 227: copyable to the other machines (a model id they do not have comes back "failed" or "skipped" there).
  const copyDefault: CopyField<{ model: string; effort: string | null }> | undefined = info
    ? {
        id: 'default-model',
        label: 'Default model',
        value: { model: info.default_model, effort: info.default_effort ?? null },
        format: (v) => [modelName(v.model), v.effort].filter(Boolean).join(' · '),
        plan: (v) => ({ kind: 'calls', calls: [{ method: 'set_model', args: [null, v.model, true] }, { method: 'set_effort', args: [null, v.effort, true] }] }),
        read: fromInfo((i) => ({ model: i.default_model, effort: i.default_effort ?? null })),
      }
    : undefined
  const copySubagent = setterField('subagent-model', 'Subagent model', subagentModel.isSuccess ? (subagentModel.data?.id ?? null) : undefined, 'set_subagent_model', {
    format: modelName,
    read: fromGetter('subagent_model', (raw) => (raw as { id?: string } | null)?.id ?? null),
  })
  const copyTheuth = setterField('theuth-agent-model', 'theuth agent model', theuthModel.isSuccess ? (theuthModel.data?.id ?? null) : undefined, 'set_theuth_agent_model', {
    format: modelName,
    read: fromGetter('theuth_agent_model', (raw) => (raw as { id?: string } | null)?.id ?? null),
  })
  return (
    <Section title="Models">
      <Row stack label="New sessions" description="The model every new chat starts on. Picking a model inside a chat changes only that chat." copy={copyDefault}>
        <ModelCombobox
          aria-label="New sessions model"
          className="max-w-64 max-md:w-full max-md:max-w-none"
          models={models.data ?? []}
          value={info?.default_model}
          effort={current && current.efforts.length > 0 ? { levels: current.efforts, current: info?.default_effort, onSelect: (level) => setDefaultEffort.mutate(level) } : undefined}
          disabled={!info || setDefaultModel.isPending || setDefaultEffort.isPending}
          onChange={(v) => v && setDefaultModel.mutate(v)}
        />
      </Row>
      <Row
        stack
        label="Subagents"
        copy={copySubagent}
        description="What theuth subagents start on unless you ask the agent for a specific model. External harnesses (omp, OpenCode) keep their own model."
      >
        <ModelCombobox
          aria-label="Subagent model"
          className="max-w-64 max-md:w-full max-md:max-w-none"
          models={models.data ?? []}
          value={subagentModel.data?.id}
          none={SAME_AS_NEW}
          effort={subagent && subagent.efforts.length > 0 ? { levels: subagent.efforts, current: subagentEffort.data, onSelect: (level) => setSubagentEffort.mutate(level) } : undefined}
          disabled={subagentModel.isPending || setSubagentModel.isPending || setSubagentEffort.isPending}
          onChange={(v) => setSubagentModel.mutate(v)}
        />
      </Row>
      {canQuery1_3 && (
        <Row stack label="theuth agent" description="The built-in root: its desk and the work it starts for tasks. Its tools, MCP servers, budget and streams are set on its page under Agents." copy={copyTheuth}>
          <ModelCombobox
            aria-label="theuth agent model"
            className="max-w-64 max-md:w-full max-md:max-w-none"
            models={models.data ?? []}
            value={theuthModel.data?.id}
            none={SAME_AS_NEW}
            effort={theuth && theuth.efforts.length > 0 ? { levels: theuth.efforts, current: theuthEffort.data, onSelect: (level) => setTheuthEffort.mutate(level) } : undefined}
            disabled={theuthModel.isPending || setTheuthModel.isPending || setTheuthEffort.isPending}
            onChange={(v) => setTheuthModel.mutate(v)}
          />
        </Row>
      )}
    </Section>
  )
}
