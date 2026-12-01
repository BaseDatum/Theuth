import { agent } from '@/components/settings/categories/agent'
import { calendar } from '@/components/settings/categories/calendar'
import { channels } from '@/components/settings/categories/channels'
import { compute } from '@/components/settings/categories/compute'
import { general } from '@/components/settings/categories/general'
import { learning } from '@/components/settings/categories/learning'
import { meetings } from '@/components/settings/categories/meetings'
import { models } from '@/components/settings/categories/models'
import { network } from '@/components/settings/categories/network'
import { plugins } from '@/components/settings/categories/plugins'
import { prompt } from '@/components/settings/categories/prompt'
import { security } from '@/components/settings/categories/security'
import { sharing } from '@/components/settings/categories/sharing'
import { tools } from '@/components/settings/categories/tools'
import { voice } from '@/components/settings/categories/voice'
import { isHubFallbackCategory } from '@/components/settings/scope'
import type { SettingsCategory, SettingsTab } from '@/components/settings/types'
import { supports, type Discovery } from '@/rpc/discovery'

/** 188: the categories column, top to bottom. Compute (Sandbox VMs) after Network; 210: Sharing after Compute (public web sharing, §7.4 item 4); 213: its hub. 225: Security (vault + external secrets) after Sharing. 216: Plugins last. */
export const CATEGORIES: readonly SettingsCategory[] = [general, models, agent, prompt, learning, voice, meetings, calendar, network, compute, sharing, security, channels, tools, plugins]

/** A tab id and the category it belongs to. */
export type Placed = { category: SettingsCategory; tab: SettingsTab }

const BY_TAB: ReadonlyMap<string, Placed> = new Map(CATEGORIES.flatMap((category) => category.tabs.map((tab) => [tab.id, { category, tab }] as const)))

/** The tab with this URL id and its category, or `undefined`. */
export function placeOf(id: string): Placed | undefined {
  return BY_TAB.get(id)
}

export function isTab(id: string): boolean {
  return BY_TAB.has(id)
}

/** 188: every tab id (its URL), one line per category in column order: what `settings()` and links may name. `registry.test.ts` holds it to `CATEGORIES`. */
export const TAB_IDS = [
  'appearance', 'app', 'shortcuts', 'notifications',
  'models', 'helpers', 'providers',
  'loop', 'memory', 'approvals', 'advisor', 'autoresearch', 'harnesses',
  'prompts', 'system',
  'dreaming', 'double', 'decision',
  'voice', 'dictation', 'voice-dictionary', 'voice-key', 'voice-history',
  'meetings', 'detection', 'live', 'speakers', 'templates',
  'calendar', 'briefs', 'upcoming',
  'machine', 'mesh', 'devices', 'messaging',
  'vms',
  'shared', 'contacts', 'shared-chats', 'shared-notes', 'sharing', 'domains', 'events',
  'vault', 'external-secrets',
  'signal', 'slack', 'telegram',
  'categories', 'tools', 'builtins', 'search', 'mcp', 'computer', 'browser',
  'plugins',
] as const

export type SettingsTabId = (typeof TAB_IDS)[number]

/** 188 S4: whether the tab can work here (no `visible`: everywhere). */
export const isShown = (tab: SettingsTab): boolean => tab.visible?.() ?? true

/** Whether a connection's discovery is still in flight (connecting or discovering). */
export const discoveryPending = (d: Discovery): boolean => d.phase === 'connecting' || d.phase === 'discovering'

/**
 * Whether `tab` in `category` is shown for `discovery` — and for Network and Compute tabs when a paired hub differs from
 * the active engine, also when `hubDiscovery` supports it or is still loading (so Network and Compute tabs stay visible
 * while the hub connects, and their body can show a loading state).
 */
export function tabShown(category: SettingsCategory, tab: SettingsTab, discovery?: Discovery, hubDiscovery?: Discovery): boolean {
  if (!isShown(tab)) return false
  if (!discovery || !tab.required) return true
  if (supports(discovery, tab.required)) return true
  if (!isHubFallbackCategory(category.id) || !hubDiscovery) return false
  return discoveryPending(hubDiscovery) || supports(hubDiscovery, tab.required)
}

/** The category's tabs shown here, in band order; empty when the whole category is hidden. */
export const shownTabs = (category: SettingsCategory, discovery?: Discovery, hubDiscovery?: Discovery): SettingsTab[] =>
  category.tabs.filter((tab) => tabShown(category, tab, discovery, hubDiscovery))

/** The categories with at least one shown tab, in column order. */
export const shownCategories = (discovery?: Discovery, hubDiscovery?: Discovery): SettingsCategory[] =>
  CATEGORIES.filter((category) => shownTabs(category, discovery, hubDiscovery).length > 0)

/** Per-machine Settings: a `device` tab is this client's, so the nav lists it under "This <device>", not its category. */
export const isDeviceTab = (tab: SettingsTab): boolean => tab.scope === 'device'

/** The category's shown tabs the nav lists under it: the device tabs sit in their own group. */
export const navTabs = (category: SettingsCategory, discovery?: Discovery, hubDiscovery?: Discovery): SettingsTab[] =>
  shownTabs(category, discovery, hubDiscovery).filter((tab) => !isDeviceTab(tab))

/** The categories column without the device tabs, in column order; a category left with none leaves the column. */
export const navCategories = (discovery?: Discovery, hubDiscovery?: Discovery): SettingsCategory[] =>
  CATEGORIES.filter((category) => navTabs(category, discovery, hubDiscovery).length > 0)

/** The "This <device>" group: every shown device tab, in column order. */
export const deviceTabs = (discovery?: Discovery): SettingsTab[] => CATEGORIES.flatMap((category) => shownTabs(category, discovery).filter(isDeviceTab))

/** The tabs of the band over `tab`: the device group for a device tab, else its category's nav tabs. */
export const bandTabs = ({ category, tab }: Placed, discovery?: Discovery, hubDiscovery?: Discovery): SettingsTab[] =>
  isDeviceTab(tab) ? deviceTabs(discovery) : navTabs(category, discovery, hubDiscovery)

/** Where `/settings/<id>` of a known tab lands: the tab itself when shown, else its category's first shown tab, else Appearance. */
export function shownTab(id: string, discovery?: Discovery, hubDiscovery?: Discovery): string {
  const placed = placeOf(id)
  if (!placed || tabShown(placed.category, placed.tab, discovery, hubDiscovery)) return id
  return shownTabs(placed.category, discovery, hubDiscovery)[0]?.id ?? 'appearance'
}

/**
 * 188: ids of the old 24-tab modal that are no longer tabs, and the tab that holds most of what each one had.
 * `machines` moved to `mesh` when the Mesh settings tab replaced Machines. Every other old id is still a tab id.
 */
export const MOVED_TABS: Readonly<Record<string, string>> = {
  general: 'appearance',
  chat: 'models',
  connections: 'providers',
  agents: 'harnesses',
  labs: 'decision',
  network: 'machine',
  machines: 'mesh',
  link: 'devices',
  channels: 'signal',
  communication: 'messaging',
  suffixes: 'prompts',
}
