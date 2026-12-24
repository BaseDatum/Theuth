// Frozen contract for Lane A3 (design 255 §3.4): dynamic plugin Settings tabs & inline secret cards.
// Strictly generic and licence-neutral — never names any specific external plugin.

import type { PlacementInfo, PluginInfo, SurfaceSnapshot } from '@/rpc/bindings/method.plugins.output'
import type { SecretRequested } from '@/store/approvals'

/** URL tab id prefix for every plugin-provided Settings tab: `/settings/plugin-<plugin-name>`. */
export const PLUGIN_SETTINGS_TAB_PREFIX = 'plugin-' as const

/** Matches `/settings/plugin-<name>` where `<name>` obeys `plugin.yaml`'s `^[a-z][a-z0-9-]{0,31}$`. */
export const PLUGIN_SETTINGS_TAB_RE = /^plugin-[a-z][a-z0-9-]{0,31}$/

/** Build the Settings tab id for a plugin name. */
export const pluginSettingsTabId = (plugin: string): string => `${PLUGIN_SETTINGS_TAB_PREFIX}${plugin}`

/** True when `tab` is a valid dynamic plugin settings tab id (`plugin-<name>`). */
export const isPluginSettingsTab = (tab: string): boolean => PLUGIN_SETTINGS_TAB_RE.test(tab)

/** Extract the plugin name from a dynamic tab id, or `null` when not a plugin settings tab. */
export const pluginNameFromTab = (tab: string): string | null =>
  isPluginSettingsTab(tab) ? tab.slice(PLUGIN_SETTINGS_TAB_PREFIX.length) : null

/** Vault secret namespace prefix owned by `plugin` (design 255 §3.3). */
export const pluginSecretPrefix = (plugin: string): string => `plugin.${plugin}.`

/** True when a pending `SecretRequested` belongs to `plugin`'s namespace (`plugin.<name>.*`). */
export function isPluginSecretRequest(req: SecretRequested, plugin: string): boolean {
  const prefix = pluginSecretPrefix(plugin)
  if (req.name.startsWith(prefix)) return true
  return req.fields.some((f) => f.name.startsWith(prefix))
}

/** Which Settings category hosts a `kind: 'settings'` placement. */
export type PluginSettingsSection = 'channels' | 'plugins'

/** Read a placement's `section` (defaults to `'plugins'` when absent). */
export function placementSection(placement: PlacementInfo & { section?: PluginSettingsSection | null }): PluginSettingsSection {
  return placement.section === 'channels' ? 'channels' : 'plugins'
}

/** Props for `PluginSettingsTab`. */
export type PluginSettingsTabProps = {
  plugin: PluginInfo
  placement: PlacementInfo
  status: SurfaceSnapshot | undefined
}

/** Frozen UI copy literals (design 255 §3.4). */
export const PLUGIN_SETTINGS_STRINGS = {
  notFound: 'This plugin settings panel is not available. Enable or install the plugin under Settings › Plugins.',
  pendingSecretsHeading: 'Credentials requested',
  placementKindLabel: 'settings panel',
} as const
