import { isMobile } from '@/lib/platform'
import { nativeWebViews } from '@/lib/web-view-native'

/** 188: every tab id (its URL), one line per category in column order: what `settings()` and links may name. `registry.test.ts` holds it to `CATEGORIES`. */
export const TAB_IDS = [
  'appearance', 'app', 'widgets', 'shortcuts', 'notifications',
  'models', 'helpers', 'providers',
  'loop', 'memory', 'approvals', 'advisor', 'autoresearch', 'harnesses', 'profiles',
  'prompts', 'system',
  'dreaming', 'double', 'decision',
  'voice', 'dictation', 'voice-dictionary', 'voice-key', 'voice-history',
  'meetings', 'detection', 'live', 'speakers', 'templates',
  'calendar', 'briefs', 'upcoming',
  'machine', 'mesh', 'devices', 'messaging',
  'vms', 'cloud-nodes', 'nodes', 'updates',
  'shared', 'contacts', 'shared-chats', 'shared-notes', 'sharing', 'domains', 'events',
  'vault', 'external-secrets', 'environment-settings',
  'signal', 'slack', 'telegram', 'whatsapp', 'imessage', 'mail',
  'microsoft-365',
  'categories', 'tools', 'builtins', 'search', 'mcp', 'computer', 'browser',
  'plugins',
] as const

export type SettingsTabId = (typeof TAB_IDS)[number]

/** Shared visibility predicates so `categories/*` and route-time `routeTarget` stay in lockstep without pulling Settings components into the boot bundle. */
// Function declarations (hoisted), so `categories/*` can name them in their tab literals at module init (release chunk order).
export function notificationsVisible(): boolean {
  return isMobile()
}
export function browserVisible(): boolean {
  return nativeWebViews()
}

export type TabMeta = {
  id: SettingsTabId
  visible?: () => boolean
}

export type CategoryMeta = {
  id: string
  tabs: readonly TabMeta[]
}

const tab = (id: SettingsTabId, visible?: () => boolean): TabMeta => (visible ? { id, visible } : { id })

/** Lightweight category/tab topology matching `CATEGORIES` in `registry.ts` (verified by `registry.test.ts`). */
export const CATEGORY_TABS: readonly CategoryMeta[] = [
  { id: 'general', tabs: [tab('appearance'), tab('app'), tab('widgets'), tab('shortcuts'), tab('notifications', notificationsVisible)] },
  { id: 'models', tabs: [tab('models'), tab('helpers'), tab('providers')] },
  { id: 'agent', tabs: [tab('loop'), tab('memory'), tab('approvals'), tab('advisor'), tab('autoresearch'), tab('harnesses'), tab('profiles')] },
  { id: 'prompt', tabs: [tab('prompts'), tab('system')] },
  { id: 'learning', tabs: [tab('dreaming'), tab('double'), tab('decision')] },
  { id: 'voice', tabs: [tab('voice'), tab('dictation'), tab('voice-dictionary'), tab('voice-key'), tab('voice-history')] },
  { id: 'meetings', tabs: [tab('meetings'), tab('detection'), tab('live'), tab('speakers'), tab('templates')] },
  { id: 'calendar', tabs: [tab('calendar'), tab('briefs'), tab('upcoming')] },
  { id: 'network', tabs: [tab('machine'), tab('mesh'), tab('devices'), tab('messaging')] },
  { id: 'compute', tabs: [tab('vms'), tab('cloud-nodes'), tab('nodes'), tab('updates')] },
  { id: 'sharing', tabs: [tab('shared'), tab('contacts'), tab('shared-chats'), tab('shared-notes'), tab('sharing'), tab('domains'), tab('events')] },
  { id: 'security', tabs: [tab('vault'), tab('external-secrets'), tab('environment-settings')] },
  { id: 'channels', tabs: [tab('signal'), tab('slack'), tab('telegram'), tab('whatsapp'), tab('imessage'), tab('mail')] },
  { id: 'integrations', tabs: [tab('microsoft-365')] },
  { id: 'tools', tabs: [tab('categories'), tab('tools'), tab('builtins'), tab('search'), tab('mcp'), tab('computer'), tab('browser', browserVisible)] },
  { id: 'plugins', tabs: [tab('plugins')] },
]

const META_BY_TAB: ReadonlyMap<string, { category: CategoryMeta; tab: TabMeta }> = new Map(
  CATEGORY_TABS.flatMap((category) => category.tabs.map((t) => [t.id, { category, tab: t }] as const)),
)

export function isTab(id: string): boolean {
  return META_BY_TAB.has(id)
}

/** Route-time fallback for `/settings/<id>` without importing Settings components: the tab itself when visible here, else its category's first visible tab, else Appearance. */
export function shownTabMeta(id: string): string {
  const placed = META_BY_TAB.get(id)
  if (!placed || (placed.tab.visible?.() ?? true)) return id
  return placed.category.tabs.find((t) => t.visible?.() ?? true)?.id ?? 'appearance'
}

/**
 * 188: ids of the old 24-tab modal that are no longer tabs, and the tab that holds most of what each one had.
 * `machines` (later Network › Mesh's machine list) is Compute › Nodes since 2026-12-17. Every other old id is still a tab id.
 */
export const MOVED_TABS: Readonly<Record<string, string>> = {
  general: 'appearance',
  chat: 'models',
  connections: 'providers',
  agents: 'harnesses',
  labs: 'decision',
  network: 'machine',
  machines: 'nodes',
  link: 'devices',
  channels: 'signal',
  communication: 'messaging',
  suffixes: 'prompts',
}
