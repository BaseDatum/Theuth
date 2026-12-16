import { requirements as agentsRequirements } from '@/components/agents/requirements'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { requirements as attentionRequirements } from '@/components/attention/requirements'
import { requirements as autoresearchRequirements } from '@/components/autoresearch/requirements'
import { requirements as costsRequirements } from '@/components/costs/requirements'
import { requirements as knowledgeRequirements } from '@/components/knowledge/requirements'
import { secretsRequirements, skillsRequirements } from '@/components/library/requirements'
import { requirements as meetingRequirements } from '@/components/meeting/requirements'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { requirements as notesRequirements } from '@/components/notes/requirements'
import { requirements as routinesRequirements } from '@/components/routines/requirements'
import { requirements as graphsRequirements } from '@/components/graphs/requirements'
import { requirements as tasksRequirements } from '@/components/tasks/requirements'
import { requirements as projectsRequirements } from '@/components/projects/requirements'
import { requirements as whiteboardRequirements } from '@/components/whiteboard/requirements'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import { environmentsRequirements } from '@/components/environments/requirements'
import { nodeTerminalRequirements } from '@/components/cloud/requirements'
import { searchRequirements } from '@/components/sidebar/requirements'
import { placementsOf, pluginStore } from '@/lib/plugins'
import { type Requirements, supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

export type ViewCatalogEntry = {
  path: string
  title: string
  group: string
  description: string
  detail_template?: string
}

type BuiltinViewSpec = ViewCatalogEntry & { required?: Requirements }

const BUILTIN_VIEWS: readonly BuiltinViewSpec[] = [
  {
    path: '/c/<session_id>',
    title: 'Chat session',
    group: 'chats',
    description: 'Open an existing chat session by id in a pane beside the current chat (aliases: /sessions/<id>, /session/<id>; ids from search() or session_read())',
    detail_template: '/c/<session_id>',
  },
  {
    path: '/attention',
    title: 'Inbox',
    group: 'inbox',
    description: 'Pending approvals, questions, and attention items across sessions',
    detail_template: '/attention/<id>',
    get required() { return attentionRequirements },
  },
  {
    path: '/activity',
    title: 'Activity',
    group: 'activity',
    description: 'Live agent activity graph showing running and waiting sessions',
    get required() { return attentionRequirements },
  },
  {
    path: '/agents',
    title: 'Agents',
    group: 'agents',
    description: 'Roster of configured agents, roles, and desks',
    detail_template: '/agents/<name>',
    get required() { return agentsRequirements },
  },
  {
    path: '/projects',
    title: 'Projects',
    group: 'projects',
    description: 'Projects grouping chats, tasks, and notes, with description and metadata',
    detail_template: '/projects/<name>',
    get required() { return projectsRequirements },
  },
  {
    path: '/tasks',
    title: 'Tasks',
    group: 'projects',
    description: 'Task board of a project tracking backlog, active work, and reviews (?project=<name>)',
    detail_template: '/tasks/<id>',
    get required() { return tasksRequirements },
  },
  {
    path: '/tasks/graph',
    title: 'Task graph',
    group: 'projects',
    description: 'Dependency graph view of project tasks',
    get required() { return tasksRequirements },
  },
  {
    path: '/routines',
    title: 'Routines',
    group: 'agents',
    description: 'Scheduled prompts, watchers, and recurring loops',
    detail_template: '/routines/<name>',
    get required() { return routinesRequirements },
  },
  {
    path: '/graphs',
    title: 'Graphs',
    group: 'agents',
    description: 'Task execution graphs, stage diagrams, drafts, and approvals',
    detail_template: '/graphs/<name>',
    get required() { return graphsRequirements },
  },
  {
    path: '/autoresearch',
    title: 'Autoresearch',
    group: 'agents',
    description: 'Automated benchmark experiment studies and results',
    detail_template: '/autoresearch/<slug>',
    get required() { return autoresearchRequirements },
  },
  {
    path: '/library?type=artifact',
    title: 'Artifacts',
    group: 'library',
    description: 'Saved files, pages, PDFs, charts, and interactive apps',
    detail_template: '/artifacts/<callId>',
    get required() { return artifactsRequirements },
  },
  {
    path: '/knowledge',
    title: 'Knowledge',
    group: 'library',
    description: 'Durable knowledge base concepts and revision history',
    detail_template: '/knowledge/<concept>',
    get required() { return knowledgeRequirements },
  },
  {
    path: '/skills',
    title: 'Skills',
    group: 'library',
    description: 'Installed reusable skills and skill repositories',
    detail_template: '/skills/<name>',
    get required() { return skillsRequirements },
  },
  {
    path: '/notes',
    title: 'Notes',
    group: 'library',
    description: 'Notes, boards, and collaborative block documents',
    detail_template: '/notes/<id>',
    get required() { return notesRequirements },
  },
  {
    path: '/whiteboards',
    title: 'Whiteboards',
    group: 'library',
    description: 'Visual whiteboards with cards, frames, links, and marks',
    detail_template: '/whiteboards/<id>',
    get required() { return whiteboardRequirements },
  },
  {
    path: '/decks',
    title: 'Decks',
    group: 'library',
    description: 'Collaborative live Decks with review-gated Monty streams and interactive sections',
    detail_template: '/decks/<id>',
    get required() { return deckRequirements },
  },
  {
    path: '/terminals',
    title: 'Terminals',
    group: 'library',
    description: 'Standalone login shells across connected machines and active session terminals',
    detail_template: '/terminal/<engine>/<shell>',
    get required() { return nodeTerminalRequirements },
  },
  {
    path: '/notebooks',
    title: 'Notebooks',
    group: 'library',
    description: 'Research notebooks over sources, notes, and overviews',
    detail_template: '/notebooks/<id>',
    get required() { return notebooksRequirements },
  },
  {
    path: '/meetings',
    title: 'Meetings',
    group: 'library',
    description: 'Recorded meetings, transcripts, notes, and cached briefs',
    detail_template: '/meetings/<id>',
    get required() { return meetingRequirements },
  },
  {
    path: '/meetings/new',
    title: 'New meeting',
    group: 'library',
    description: 'Start a new live meeting recording',
    get required() { return meetingRequirements },
  },
  {
    path: '/secrets',
    title: 'Vault',
    group: 'vault',
    description: 'Encrypted secrets vault entries and versions',
    get required() { return secretsRequirements },
  },
  {
    path: '/costs',
    title: 'Costs',
    group: 'costs',
    description: 'Token usage and cost breakdown dashboard',
    get required() { return costsRequirements },
  },
  {
    path: '/search',
    title: 'Search',
    group: 'search',
    description: 'Search across sessions, artifacts, knowledge, notes, meetings, sources, and notebooks',
    get required() { return searchRequirements },
  },
  {
    path: '/settings/appearance',
    title: 'Settings',
    group: 'settings',
    description: 'Application, model, provider, tool, and mesh settings',
    detail_template: '/settings/<tab>',
  },
  {
    path: '/vault/environments',
    title: 'Environments',
    group: 'vault',
    description: 'Toggleable access bundles (variables, secrets, files, paths, hosts, MCP servers, and guard policy)',
    detail_template: '/vault/environments/<name>',
    get required() { return environmentsRequirements },
  },
]

function stripRequired({ required: _required, ...entry }: BuiltinViewSpec): ViewCatalogEntry {
  return entry
}

/**
 * Live catalog of app views an agent may open with `show_view`.
 * Filters built-in views by engine capabilities when discovery is ready; falls back to all built-in entries when
 * discovery is not yet ready/connected (e.g. unit tests). Appends active plugin sidebar views when loaded.
 */
export function availableViews(): ViewCatalogEntry[] {
  const discovery = useConnection.getState().discovery
  const filterByCap = discovery?.phase === 'ready'
  const out: ViewCatalogEntry[] = []

  for (const spec of BUILTIN_VIEWS) {
    if (filterByCap && spec.required && !supports(discovery, spec.required)) continue
    out.push(stripRequired(spec))
  }

  try {
    const { plugins, status } = pluginStore().getState()
    const entries = placementsOf(plugins, status, 'sidebar')
    for (const e of entries) {
      const surface = (e.placement.open === 'tile' && e.plugin.placements.find((p) => p.kind === 'tile')) || e.placement
      const props = JSON.stringify({ plugin: e.plugin.name, placement: surface.id })
      out.push({
        path: `/tile/plugin/_?props=${encodeURIComponent(props)}`,
        title: e.placement.label,
        group: 'plugins',
        description: `Plugin ${e.plugin.name}: ${e.placement.label}`,
      })
    }
  } catch {
    // Plugin store unavailable or uninitialised: skip gracefully.
  }

  return out
}

export { parseSessionViewPath, validateViewPath } from '@/lib/deep-links'
