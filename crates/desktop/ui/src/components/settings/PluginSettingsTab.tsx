import { SecretRequestCard, eventFields } from '@/components/chat/SecretRequestCard'
import { PluginDot } from '@/components/plugins/PluginDot'
import { PluginSurface } from '@/components/plugins/PluginSurface'
import {
  PLUGIN_SETTINGS_STRINGS,
  type PluginSettingsTabProps,
  isPluginSecretRequest,
} from '@/components/settings/plugin-settings-contract'
import { Empty, Section } from '@/components/settings/shared'
import { entryDot, entryTip, usePluginSurface } from '@/lib/plugins'
import { useSecretRequests } from '@/store/approvals'

/** Dynamic Settings tab backed by an external plugin's `kind: 'settings'` placement (design 257 §3.4). */
export function PluginSettingsTab({ plugin, placement, status }: PluginSettingsTabProps) {
  const { content } = usePluginSurface(plugin.name, placement.id, null)
  const pending = useSecretRequests((s) => s.pending)
  const secretRequests = pending.filter((r) => isPluginSecretRequest(r, plugin.name))
  const entry = { plugin, placement, status }
  const dot = entryDot(entry)
  const tip = entryTip(entry)

  return (
    <Section title={placement.label}>
      {placement.status && (
        <div className="mb-3 flex items-center gap-2 text-[13px] text-fg-secondary">
          <PluginDot dot={dot} className="size-2" />
          <span className="min-w-0 truncate">{tip}</span>
        </div>
      )}
      {secretRequests.length > 0 && (
        <div role="region" aria-label={PLUGIN_SETTINGS_STRINGS.pendingSecretsHeading} className="mb-4 flex flex-col gap-2">
          <h4 className="text-xs font-semibold tracking-wide text-fg-tertiary uppercase">
            {PLUGIN_SETTINGS_STRINGS.pendingSecretsHeading}
          </h4>
          {secretRequests.map((req) => (
            <SecretRequestCard
              key={req.id}
              id={req.id}
              title={req.title}
              note={req.note}
              fields={eventFields(req)}
              expires={req.expires}
              destination={req.destination}
            />
          ))}
        </div>
      )}
      <PluginSurface
        plugin={plugin.name}
        placement={placement.id}
        session={null}
        content={content}
        icon={placement.icon}
        className="px-0 py-3"
      />
    </Section>
  )
}

/** Fallback view when navigating directly to `/settings/plugin-<name>` for a disabled or uninstalled plugin. */
export function PluginSettingsFallback({ pluginName }: { pluginName: string }) {
  return (
    <Section title={pluginName}>
      <Empty>{PLUGIN_SETTINGS_STRINGS.notFound}</Empty>
    </Section>
  )
}
