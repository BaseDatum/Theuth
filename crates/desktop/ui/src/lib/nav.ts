import type { Requirements } from '@/rpc/discovery'
import { ARTIFACTS_LIBRARY } from '@/components/library/origin'
import { requirements as agentsRequirements } from '@/components/agents/requirements'
import { requirements as attentionRequirements } from '@/components/attention/requirements'
import { requirements as costsRequirements } from '@/components/costs/requirements'
import { requirements as tasksRequirements } from '@/components/tasks/requirements'
import { requirements as routinesRequirements } from '@/components/routines/requirements'
import { requirements as graphsRequirements } from '@/components/graphs/requirements'
import { requirements as autoresearchRequirements } from '@/components/autoresearch/requirements'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { requirements as knowledgeRequirements } from '@/components/knowledge/requirements'
import { requirements as notesRequirements } from '@/components/notes/requirements'
import { requirements as whiteboardRequirements } from '@/components/whiteboard/requirements'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { requirements as meetingRequirements } from '@/components/meeting/requirements'
import { nodeTerminalRequirements } from '@/components/cloud/requirements'
import { skillsRequirements } from '@/components/library/requirements'
import { requirements as projectsRequirements } from '@/components/projects/requirements'
// 97: the sidebar's grouped buttons (Agents, Projects, Library) and the route-backed tab rows under their pages.
// URLs do not change; a tab IS a navigation to its route. Sky (2026-11-11): Skills is a Library tab and Tools is
// Settings › Tools › MCP (143 R1 had both under Agents); Agents keeps the work, Library the content.
// 223: the task board left Agents for Projects; `/tasks` URLs stay, now under the Projects row and band.
// T-814 (Sky, 2026-12-16): Activity and Costs live as tabs inside Agents, without standalone sidebar rows; `/activity` and `/costs` URLs stay.

import { BookOpen, CalendarClock, Feather, FlaskConical, FolderOpen, Hourglass, Layers, type LucideIcon, Mic, Notebook, Orbit, Presentation, Pyramid, Scale, Sparkles, StickyNote, Terminal, Workflow } from 'lucide-react'

export type Group = 'agents' | 'projects' | 'library'

/** A tab's route, as a literal so `navigate({ to })` type-checks. */
export type Tab = '/agents' | '/projects' | '/tasks' | '/routines' | '/graphs' | '/activity' | '/costs' | '/artifacts' | '/knowledge' | '/notes' | '/whiteboards' | '/decks' | '/terminals' | '/notebooks' | '/meetings' | '/skills' | '/autoresearch'

export const GROUPS: Record<Group, readonly { to: Tab; label: string; icon: LucideIcon; required: Requirements }[]> = {
  agents: [
    { get required() { return agentsRequirements }, to: '/agents', label: 'Agents', icon: Feather },
    { get required() { return routinesRequirements }, to: '/routines', label: 'Routines', icon: CalendarClock },
    // 243 D18: Execution graphs sit beside Routines.
    { get required() { return graphsRequirements }, to: '/graphs', label: 'Graphs', icon: Workflow },
    // 140 (Sky, 2026-10-08 23:58): the Study view sits next to Routines — a study is a routine-driven loop.
    { get required() { return autoresearchRequirements }, to: '/autoresearch', label: 'Autoresearch', icon: FlaskConical },
    // T-814 (Sky, 2026-12-16): Activity and Costs are tabs inside Agents.
    { get required() { return attentionRequirements }, to: '/activity', label: 'Activity', icon: Orbit },
    { get required() { return costsRequirements }, to: '/costs', label: 'Costs', icon: Scale },
  ],
  projects: [
    { get required() { return projectsRequirements }, to: '/projects', label: 'Projects', icon: Pyramid },
    { get required() { return tasksRequirements }, to: '/tasks', label: 'Tasks', icon: Hourglass },
  ],
  // Artifacts first (Sky, 2026-09-27): the most-opened entry.
  library: [
    { get required() { return artifactsRequirements }, to: '/artifacts', label: 'Artifacts', icon: FolderOpen },
    { get required() { return knowledgeRequirements }, to: '/knowledge', label: 'Knowledge', icon: BookOpen },
    { get required() { return skillsRequirements }, to: '/skills', label: 'Skills', icon: Sparkles },
    { get required() { return notesRequirements }, to: '/notes', label: 'Notes', icon: StickyNote },
    // 218: a canvas for thinking with the agent (mocks, diagrams, notes, Pencil marks); its own `whiteboard` doc kind.
    { get required() { return whiteboardRequirements }, to: '/whiteboards', label: 'Boards', icon: Presentation },
    // 229: collaborative live Decks with review-gated Monty streams & interactive sections.
    { get required() { return deckRequirements }, to: '/decks', label: 'Decks', icon: Layers },
    { get required() { return nodeTerminalRequirements }, to: '/terminals', label: 'Terminals', icon: Terminal },
    { get required() { return notebooksRequirements }, to: '/notebooks', label: 'Notebooks', icon: Notebook },
    { get required() { return meetingRequirements }, to: '/meetings', label: 'Meetings', icon: Mic },
  ],
}

/**
 * Where a tab's list opens. Artifacts have no page of their own any more: their list is the Library behind its Artifacts
 * chip (`/artifacts` itself redirects there, and `/artifacts/$callId` stays the viewer). Every other tab is its route.
 */
export const tabTarget = (to: Tab): { to: Tab } | typeof ARTIFACTS_LIBRARY => (to === '/artifacts' ? ARTIFACTS_LIBRARY : { to })

/** The group's tab whose route is `pathname` or a prefix of it at a `/` boundary; null when none. */
export const tabOf = (group: Group, pathname: string): string | null =>
  GROUPS[group].find((t) => pathname === t.to || pathname.startsWith(`${t.to}/`))?.to ?? null

/** The tab the sidebar's Projects entry opens: Tasks when supported, else the first supported tab. The strip order stays as in GROUPS. */
export const projectsLandingTab = (supported: (tab: { required: Requirements }) => boolean) => {
  const tabs = GROUPS.projects.filter(supported)
  return tabs.find((t) => t.to === '/tasks') ?? tabs[0]
}

/** The group whose tab owns `pathname`; null outside every section. */
export const groupOf = (pathname: string): Group | null =>
  (['agents', 'projects', 'library'] as const).find((g) => tabOf(g, pathname)) ?? null

export type Section = 'talk' | 'workspace' | 'agents' | 'projects' | 'attention' | 'library' | 'vault' | 'meeting' | 'whiteboards' | 'decks' | 'settings' | null

/** Which sidebar row `pathname` lights up; null for chats and the rest. */
export const sectionOf = (pathname: string): Section => {
  if (pathname.startsWith('/talk/')) return 'talk'
  if (pathname === '/workspace') return 'workspace'
  if (tabOf('agents', pathname)) return 'agents'
  if (tabOf('projects', pathname)) return 'projects'
  if (pathname === '/attention' || pathname.startsWith('/attention/')) return 'attention'
  // The start form is the Meeting button's page, not a Library tab.
  if (pathname === '/meetings/new') return 'meeting'
  if (pathname === '/library' || pathname.startsWith('/library/')) return 'library'
  if (tabOf('library', pathname)) return 'library'
  if (pathname === '/secrets' || pathname.startsWith('/secrets/') || pathname === '/vault' || pathname.startsWith('/vault/')) return 'vault'
  // 188: Settings is a page now, its footer button lit like any row.
  if (pathname === '/settings' || pathname.startsWith('/settings/')) return 'settings'
  return null
}

/** A page window's title: the tab or page at exactly `pathname`; `undefined` on a detail page, which titles itself or keeps the last. */
export const pageTitle = (pathname: string): string | undefined => {
  if (pathname === '/search') return 'Search'
  if (pathname === '/library') return 'Library'
  const group = groupOf(pathname)
  if (group) return GROUPS[group].find((t) => t.to === pathname)?.label
  const section = sectionOf(pathname)
  return section === 'attention' ? 'Inbox' : section === 'workspace' ? 'Space' : section === 'vault' ? 'Vault' : section === 'settings' ? 'Settings' : section === 'meeting' ? 'Start meeting' : undefined
}
