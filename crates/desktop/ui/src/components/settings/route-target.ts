import { type LibraryRoute, movedTab } from '@/components/library/moved'
import { movedSettingsTab } from '@/components/routines/helpers'
import { isPluginSettingsTab } from '@/components/settings/plugin-settings-contract'
import { MOVED_TABS, isTab, shownTabMeta } from '@/components/settings/tab-meta'

/** `/settings/$tab`'s search: `focus` names a control the tab focuses (Memory: `model` | `spend`); `progress` names a cloud node whose status dialog Compute › Cloud nodes opens; `session` scopes MCP's (`tools`) per-chat rows, and `peer` comes only on legacy links to the per-chat rows. */
export type SettingsSearch = { session?: string; peer?: string; focus?: string; progress?: string }

/** What `/settings/<tab>` does: render the tab, or redirect (replacing the entry) to another page, a chat or a tab. */
export type RouteTarget =
  | { kind: 'render' }
  | { kind: 'page'; to: LibraryRoute | '/routines'; search: { session?: string } }
  | { kind: 'chat'; session: string; search: { messaging: '1'; peer?: string } }
  | { kind: 'tab'; tab: string; search: { focus?: string; progress?: string } }

const toTab = (tab: string, focus: string | undefined): RouteTarget => ({ kind: 'tab', tab, search: focus ? { focus } : {} })

/** `/settings/mesh?focus=<section>` of a section that left the Mesh tab: the tab that holds it now. */
const MESH_SECTIONS: Readonly<Record<string, string>> = { updates: 'updates', machines: 'nodes', nodes: 'nodes' }

/** 188 S5: where `/settings/<tab>` lands. `beforeLoad` acts on it; every redirect replaces, so Back skips the old URL. */
export function routeTarget(tab: string, search: SettingsSearch): RouteTarget {
  // Skills and Secrets became Library pages, and Schedules became Routines; old links and bookmarks follow.
  const moved = movedTab(tab) ?? movedSettingsTab(tab)
  if (moved) return { kind: 'page', to: moved, search: search.session ? { session: search.session } : {} }
  // The per-chat rows left Settings: an old link that named a chat opens that chat's Messaging… sheet.
  if (tab === 'communication' && search.session) return { kind: 'chat', session: search.session, search: { messaging: '1', ...(search.peer && { peer: search.peer }) } }
  // Cloud nodes moved from Network › Mesh (formerly Machines) to Compute › Cloud nodes: follow legacy `?progress=` links.
  if ((tab === 'mesh' || tab === 'machines') && search.progress) {
    return { kind: 'tab', tab: shownTabMeta('cloud-nodes'), search: { progress: search.progress } }
  }
  // Network › Mesh's machine list and its Updates section moved to Compute › Nodes and Updates (2026-12-17): an old link
  // aimed at either section (`?focus=updates`, `?focus=machines`) lands on its tab.
  const section = tab === 'mesh' && search.focus && Object.hasOwn(MESH_SECTIONS, search.focus) ? MESH_SECTIONS[search.focus] : undefined
  if (section) return toTab(shownTabMeta(section), undefined)
  // Tabs of the old modal that were renamed or split (and 183's `mesh`); `hasOwn`, so `constructor` is no old tab.
  const renamed = Object.hasOwn(MOVED_TABS, tab) ? MOVED_TABS[tab] : undefined
  if (renamed) return toTab(shownTabMeta(renamed), search.focus)
  if (isPluginSettingsTab(tab)) return { kind: 'render' }
  if (!isTab(tab)) return toTab('appearance', search.focus)
  // S4: a tab that cannot work here (no local node) gives way to the next one that can.
  const shown = shownTabMeta(tab)
  return shown === tab ? { kind: 'render' } : toTab(shown, search.focus)
}
