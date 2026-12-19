import { agent } from '@/components/settings/categories/agent'
import { calendar } from '@/components/settings/categories/calendar'
import { channels } from '@/components/settings/categories/channels'
import { compute } from '@/components/settings/categories/compute'
import { general } from '@/components/settings/categories/general'
import { integrations } from '@/components/settings/categories/integrations'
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
import { MOVED_TABS, TAB_IDS, type SettingsTabId, isTab } from '@/components/settings/tab-meta'
import type { SettingsCategory, SettingsTab } from '@/components/settings/types'
import { supports, type Discovery } from '@/rpc/discovery'

export { MOVED_TABS, TAB_IDS, type SettingsTabId, isTab }

/** 188: the categories column, top to bottom. Compute (Sandbox VMs, Cloud nodes) after Network; 210: Sharing after Compute (public web sharing, §7.4 item 4); 213: its hub. 225: Security (vault + external secrets) after Sharing. 255: Integrations (Microsoft 365) after Channels. 216: Plugins last. */
// Built on first use, not at module init: the categories are imported consts (release chunk order).
let categoriesCache: readonly SettingsCategory[] | undefined
export const categories = (): readonly SettingsCategory[] =>
  (categoriesCache ??= [general, models, agent, prompt, learning, voice, meetings, calendar, network, compute, sharing, security, channels, integrations, tools, plugins])

/** A tab id and the category it belongs to. */
export type Placed = { category: SettingsCategory; tab: SettingsTab }

let byTabCache: ReadonlyMap<string, Placed> | undefined
const byTab = (): ReadonlyMap<string, Placed> =>
  (byTabCache ??= new Map(categories().flatMap((category) => category.tabs.map((tab) => [tab.id, { category, tab }] as const))))

/** The tab with this URL id and its category, or `undefined`. */
export function placeOf(id: string): Placed | undefined {
  return byTab().get(id)
}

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
  categories().filter((category) => shownTabs(category, discovery, hubDiscovery).length > 0)

/** Per-machine Settings: a `device` tab is this client's, so the nav lists it under "This <device>", not its category. */
export const isDeviceTab = (tab: SettingsTab): boolean => tab.scope === 'device'

/** The category's shown tabs the nav lists under it: the device tabs sit in their own group. */
export const navTabs = (category: SettingsCategory, discovery?: Discovery, hubDiscovery?: Discovery): SettingsTab[] =>
  shownTabs(category, discovery, hubDiscovery).filter((tab) => !isDeviceTab(tab))

/** The categories column without the device tabs, in column order; a category left with none leaves the column. */
export const navCategories = (discovery?: Discovery, hubDiscovery?: Discovery): SettingsCategory[] =>
  categories().filter((category) => navTabs(category, discovery, hubDiscovery).length > 0)

/** The "This <device>" group: every shown device tab, in column order. */
export const deviceTabs = (discovery?: Discovery): SettingsTab[] => categories().flatMap((category) => shownTabs(category, discovery).filter(isDeviceTab))

/** The tabs of the band over `tab`: the device group for a device tab, else its category's nav tabs. */
export const bandTabs = ({ category, tab }: Placed, discovery?: Discovery, hubDiscovery?: Discovery): SettingsTab[] =>
  isDeviceTab(tab) ? deviceTabs(discovery) : navTabs(category, discovery, hubDiscovery)

/** Where `/settings/<id>` of a known tab lands: the tab itself when shown, else its category's first shown tab, else Appearance. */
export function shownTab(id: string, discovery?: Discovery, hubDiscovery?: Discovery): string {
  const placed = placeOf(id)
  if (!placed || tabShown(placed.category, placed.tab, discovery, hubDiscovery)) return id
  return shownTabs(placed.category, discovery, hubDiscovery)[0]?.id ?? 'appearance'
}
