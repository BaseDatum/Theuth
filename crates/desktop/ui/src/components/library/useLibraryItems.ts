import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { useArtifactList } from '@/components/artifacts/List'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { useProjects } from '@/components/chat/ProjectPicker'
import { nodeTerminalRequirements } from '@/components/cloud/requirements'
import { formatLivePillLabel, mapRuntimeStateToSummary } from '@/components/decks/deck-format'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import type { DeckSummary } from '@/components/decks/types'
import { useDecksList } from '@/components/decks/useDeckLive'
import { requirements as knowledgeRequirements } from '@/components/knowledge/requirements'
import { changedByDreaming } from '@/components/knowledge/status'
import { useKnowledgeList } from '@/components/knowledge/Tree'
import { secretsRequirements, skillsRequirements } from '@/components/library/requirements'
import { duration, stateLabel } from '@/components/meeting/MeetingList'
import { requirements as meetingRequirements } from '@/components/meeting/requirements'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { useNotebooks } from '@/components/notebooks/useNotebooks'
import { requirements as notesRequirements } from '@/components/notes/requirements'
import { useNotes } from '@/components/notes/useNotes'
import { type TerminalNode, terminalNodes } from '@/components/sidebar/CreateTerminal'
import { keys as taskKeys } from '@/components/tasks/queries'
import { requirements as whiteboardRequirements } from '@/components/whiteboard/requirements'
import { useWhiteboards } from '@/components/whiteboard/useWhiteboards'
import { useAskList } from '@/lib/ask-rpc'
import { fmtBytes } from '@/lib/files'
import { meetingsQuery, projectChoices } from '@/lib/meeting-project'
import { useProjectStyles } from '@/lib/project-style'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { AskSummary, DocSummary, Notebook, SkillMeta } from '@/rpc/bindings/method.agent.output'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import type { Meta as KnowledgeMeta } from '@/rpc/bindings/method.knowledge.output'
import type { CachedBrief, MeetingSummary } from '@/rpc/bindings/method.meeting.output'
import { useConnection } from '@/store/connection'
import { terminalKey, useUserTerminals, type UserTerminal } from '@/store/terminals'
import { LIBRARY_TYPES, type LibraryItem, type LibraryItemType } from './libraryFilter'

export type LibraryRawPayload =
  | { kind: 'artifact'; artifact: Artifact }
  | { kind: 'knowledge'; meta: KnowledgeMeta }
  | { kind: 'skill'; skill: SkillMeta }
  | { kind: 'note'; doc: DocSummary }
  | { kind: 'board'; doc: DocSummary }
  | { kind: 'whiteboard'; doc: DocSummary }
  | { kind: 'deck'; deck: DeckSummary }
  | { kind: 'terminal-session'; terminal: UserTerminal }
  | { kind: 'terminal-node'; node: TerminalNode }
  | { kind: 'notebook'; notebook: Notebook }
  | { kind: 'ask'; ask: AskSummary }
  | { kind: 'meeting'; meeting: MeetingSummary }
  | { kind: 'brief'; brief: CachedBrief }

/** Track first-seen timestamps for active session terminals so their sort order stays stable. */
const terminalSeenAt = new Map<string, number>()
function terminalSortMs(t: UserTerminal, index: number): number {
  const k = terminalKey(t)
  let ms = terminalSeenAt.get(k)
  if (ms === undefined) {
    ms = Date.now() - index
    terminalSeenAt.set(k, ms)
  }
  return ms
}

function parseDateMs(value: string | null | undefined): number {
  if (!value) return 0
  const parsed = Date.parse(value)
  return Number.isFinite(parsed) ? parsed : 0
}

/** Collapse artifact versions by `(session, name)` keeping the latest version head (mirrors `artifacts/List.tsx`). */
function latestArtifacts(all: readonly Artifact[]): Artifact[] {
  const byLineage = new Map<string, Artifact>()
  for (const a of all) {
    const key = `${a.session}\0${a.name}`
    const prev = byLineage.get(key)
    if (!prev || a.version > prev.version || (a.version === prev.version && a.created_at > prev.created_at)) {
      byLineage.set(key, a)
    }
  }
  return [...byLineage.values()]
}

export type UseLibraryItemsOptions = {
  /**
   * Mesh terminal launch nodes are loaded lazily only when the `terminal` chip/token is active,
   * avoiding an eager `mesh_status` RPC across peers during default Library browsing.
   * Active session terminals (from the local store) are always included.
   */
  loadMeshTerminals: boolean
}

export type UseLibraryItemsResult = {
  items: LibraryItem[]
  availableTypes: LibraryItemType[]
  projects: string[]
  canSecrets: boolean
  capabilities: {
    note: boolean
    whiteboard: boolean
    deck: boolean
    notebook: boolean
    skill: boolean
    meeting: boolean
    terminal: boolean
    brief: boolean
  }
  isLoading: boolean
  isFetching: boolean
  meshTerminalsLoading: boolean
}

/**
 * Aggregates every non-secret Library source into one normalized `LibraryItem[]` using the existing
 * per-type queries and cache keys. Never fetches or exposes local or external secrets.
 */
export function useLibraryItems({ loadMeshTerminals }: UseLibraryItemsOptions): UseLibraryItemsResult {
  const api = useApi()
  const discovery = useConnection((s) => s.discovery)

  const canArtifacts = supports(discovery, artifactsRequirements)
  const canKnowledge = supports(discovery, knowledgeRequirements)
  const canSkills = supports(discovery, skillsRequirements) && useQuerySupport(['list_skills'])
  const canNotes = supports(discovery, notesRequirements)
  const canWhiteboards = supports(discovery, whiteboardRequirements)
  const canDecks = supports(discovery, deckRequirements) && useQuerySupport(['deck_list'])
  const canTerminals = supports(discovery, nodeTerminalRequirements)
  const canNotebooks = supports(discovery, notebooksRequirements)
  const canMeetings = supports(discovery, meetingRequirements) && useQuerySupport(['meeting_list'])
  const canBriefs = supports(discovery, meetingRequirements) && useQuerySupport(['brief_list'])
  const canAsks = canNotebooks && useQuerySupport(['notebook_ask_list'])
  const canSessions = useQuerySupport(['list_sessions'])
  const canMesh = canTerminals && useQuerySupport(['mesh_status'])
  const canSecrets = supports(discovery, secretsRequirements)

  const artifactsQ = useArtifactList()
  const sessionsQ = useQuery({
    enabled: canSessions && canArtifacts,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
  })
  const knowledgeQ = useKnowledgeList()
  const skillsQ = useQuery({
    enabled: canSkills,
    queryKey: queryKeys.skills,
    queryFn: () => api.list_skills(),
  })
  const notesQ = useNotes(canNotes)
  const whiteboardsQ = useWhiteboards(500, canWhiteboards)
  const decksQ = useDecksList(50, canDecks)
  const userTerminals = useUserTerminals((s) => s.terminals)
  const meshQ = useQuery({
    enabled: canMesh && loadMeshTerminals,
    queryKey: taskKeys.mesh,
    queryFn: () => api.mesh_status(),
  })
  const notebooksQ = useNotebooks(false, canNotebooks)
  const asksQ = useAskList()
  const meetingsQ = useQuery({
    ...meetingsQuery(api, null),
    enabled: canMeetings,
  })
  const briefsQ = useQuery({
    enabled: canBriefs,
    queryKey: queryKeys.briefsList(null),
    queryFn: () => api.brief_list(null, 50),
  })

  const sessionProjectById = useMemo(() => {
    const map = new Map<string, string>()
    for (const s of sessionsQ.data ?? []) {
      if (s.project?.trim()) map.set(s.id, s.project.trim())
    }
    return map
  }, [sessionsQ.data])

  const availableTypes = useMemo<LibraryItemType[]>(() => {
    const map: Record<LibraryItemType, boolean> = {
      artifact: canArtifacts,
      knowledge: canKnowledge,
      skill: canSkills,
      note: canNotes,
      board: canNotes,
      whiteboard: canWhiteboards,
      deck: canDecks,
      terminal: canTerminals,
      notebook: canNotebooks,
      ask: canAsks,
      meeting: canMeetings,
      brief: canBriefs,
    }
    return LIBRARY_TYPES.filter((t) => map[t])
  }, [
    canArtifacts,
    canKnowledge,
    canSkills,
    canNotes,
    canWhiteboards,
    canDecks,
    canTerminals,
    canNotebooks,
    canAsks,
    canMeetings,
    canBriefs,
  ])

  const items = useMemo<LibraryItem[]>(() => {
    const out: LibraryItem[] = []

    if (canArtifacts) {
      for (const a of latestArtifacts(artifactsQ.data ?? [])) {
        const metaParts = [
          a.name !== a.title ? a.name : null,
          a.pages ? `${a.pages} ${a.pages === 1 ? 'page' : 'pages'}` : null,
          fmtBytes(a.bytes),
          a.version > 1 ? `v${a.version}` : null,
        ].filter(Boolean)
        out.push({
          key: `artifact:${a.call_id}`,
          id: a.call_id,
          type: 'artifact',
          title: a.title || a.name || 'Untitled artifact',
          subLabel: a.kind,
          meta: metaParts.join(' · ') || null,
          project: sessionProjectById.get(a.session) ?? null,
          updatedMs: a.created_at > 1_000_000_000_000 ? a.created_at : a.created_at * 1000,
          raw: { kind: 'artifact', artifact: a } satisfies LibraryRawPayload,
        })
      }
    }

    if (canKnowledge) {
      for (const m of knowledgeQ.data ?? []) {
        const dreaming = changedByDreaming(m)
        const statusText = m.status && m.status !== 'tidy' ? m.status : null
        const metaParts = [m.id, statusText].filter(Boolean)
        out.push({
          key: `knowledge:${m.id}`,
          id: m.id,
          type: 'knowledge',
          title: m.title || m.id,
          subLabel: m.type || 'concept',
          meta: metaParts.join(' · ') || null,
          project: null,
          updatedMs: parseDateMs(m.consolidated_at) || parseDateMs(m.timestamp) || parseDateMs(m.verified),
          statusTone: dreaming ? 'warn' : null,
          statusLabel: statusText,
          tags: m.tags,
          raw: { kind: 'knowledge', meta: m } satisfies LibraryRawPayload,
        })
      }
    }

    if (canSkills) {
      for (const s of skillsQ.data ?? []) {
        out.push({
          key: `skill:${s.name}`,
          id: s.name,
          type: 'skill',
          title: s.name,
          subLabel: s.repo ? s.repo : 'local',
          meta: s.description || null,
          project: null,
          updatedMs: 0,
          statusTone: null,
          statusLabel: s.always ? 'always' : null,
          raw: { kind: 'skill', skill: s } satisfies LibraryRawPayload,
        })
      }
    }

    if (canNotes) {
      for (const n of notesQ.data ?? []) {
        const isBoard = n.kind === 'board'
        out.push({
          key: `${isBoard ? 'board' : 'note'}:${n.id}`,
          id: n.id,
          type: isBoard ? 'board' : 'note',
          title: n.title || (isBoard ? 'Untitled board' : 'Untitled'),
          subLabel: isBoard ? 'board' : null,
          meta: n.bytes > 0 ? fmtBytes(n.bytes) : null,
          project: n.project,
          updatedMs: Number(n.updated_ms) || 0,
          raw: { kind: isBoard ? 'board' : 'note', doc: n } satisfies LibraryRawPayload,
        })
      }
    }

    if (canWhiteboards) {
      for (const w of whiteboardsQ.data ?? []) {
        out.push({
          key: `whiteboard:${w.id}`,
          id: w.id,
          type: 'whiteboard',
          title: w.title || 'Untitled whiteboard',
          subLabel: null,
          meta: null,
          project: w.project,
          updatedMs: Number(w.updated_ms) || 0,
          raw: { kind: 'whiteboard', doc: w } satisfies LibraryRawPayload,
        })
      }
    }

    if (canDecks) {
      for (const d of decksQ.data ?? []) {
        const summaryState = mapRuntimeStateToSummary(d.state, Boolean(d.pending_rev && !d.active_rev))
        const pill = formatLivePillLabel({
          state: summaryState,
          interval_secs: d.interval_secs ?? null,
          cron: d.cron ?? null,
        })
        const tone =
          summaryState === 'live'
            ? 'live'
            : summaryState === 'error'
              ? 'error'
              : summaryState === 'paused' || summaryState === 'pending_review' || d.stale
                ? 'warn'
                : null
        const metaParts = [
          `${d.section_count} ${d.section_count === 1 ? 'section' : 'sections'}`,
          d.description?.trim() || null,
        ].filter(Boolean)
        out.push({
          key: `deck:${d.id}`,
          id: d.id,
          type: 'deck',
          title: d.title || 'Untitled Deck',
          subLabel: null,
          meta: metaParts.join(' · ') || null,
          project: null,
          updatedMs: parseDateMs(d.last_frame_at) || Number(d.updated_ms) || 0,
          statusTone: tone,
          statusLabel: d.stale ? `${pill} · stale` : pill,
          raw: { kind: 'deck', deck: d } satisfies LibraryRawPayload,
        })
      }
    }

    if (canTerminals) {
      userTerminals.forEach((t, idx) => {
        out.push({
          key: `terminal:session:${terminalKey(t)}`,
          id: terminalKey(t),
          type: 'terminal',
          title: t.name,
          subLabel: 'session',
          meta: t.node || 'local',
          project: null,
          updatedMs: terminalSortMs(t, idx),
          statusTone: 'live',
          statusLabel: 'active',
          raw: { kind: 'terminal-session', terminal: t } satisfies LibraryRawPayload,
        })
      })
      if (loadMeshTerminals && meshQ.data) {
        for (const node of terminalNodes(meshQ.data)) {
          out.push({
            key: `terminal:node:${node.id || 'self'}`,
            id: node.id || 'self',
            type: 'terminal',
            title: node.name,
            subLabel: 'node',
            meta: node.status || (node.reachable ? 'Launch shell' : 'unreachable'),
            project: null,
            updatedMs: 0,
            statusTone: node.reachable ? 'live' : null,
            statusLabel: node.reachable ? 'reachable' : 'offline',
            raw: { kind: 'terminal-node', node } satisfies LibraryRawPayload,
          })
        }
      }
    }

    if (canNotebooks) {
      for (const nb of notebooksQ.data ?? []) {
        out.push({
          key: `notebook:${nb.doc.id}`,
          id: nb.doc.id,
          type: 'notebook',
          title: nb.doc.title || 'Untitled notebook',
          subLabel: null,
          meta: `${nb.sources} ${nb.sources === 1 ? 'source' : 'sources'} · ${nb.notes} ${nb.notes === 1 ? 'note' : 'notes'}`,
          project: nb.project ?? nb.doc.project,
          updatedMs: Number(nb.doc.updated_ms) || 0,
          raw: { kind: 'notebook', notebook: nb } satisfies LibraryRawPayload,
        })
      }
    }

    if (canAsks) {
      for (const a of asksQ.data ?? []) {
        out.push({
          key: `ask:${a.session}`,
          id: a.session,
          type: 'ask',
          title: a.question || 'Untitled ask',
          subLabel: null,
          meta: `${a.scope.length} ${a.scope.length === 1 ? 'notebook' : 'notebooks'}`,
          project: null,
          updatedMs: Number(a.created_ms) || 0,
          statusTone: a.done ? null : 'live',
          statusLabel: a.done ? 'done' : 'running',
          raw: { kind: 'ask', ask: a } satisfies LibraryRawPayload,
        })
      }
    }

    if (canMeetings) {
      for (const m of meetingsQ.data ?? []) {
        const st = stateLabel(m.state)
        const metaParts = [
          m.process_name || null,
          m.duration_ms ? duration(m.duration_ms) : null,
        ].filter(Boolean)
        out.push({
          key: `meeting:${m.id}`,
          id: m.id,
          type: 'meeting',
          title: m.title || m.process_name || 'Untitled meeting',
          subLabel: null,
          meta: metaParts.join(' · ') || null,
          project: m.project,
          updatedMs: parseDateMs(m.ended_at) || parseDateMs(m.started_at),
          statusTone: st === 'Recording' ? 'live' : null,
          statusLabel: st !== 'Done' ? st : null,
          raw: { kind: 'meeting', meeting: m } satisfies LibraryRawPayload,
        })
      }
    }

    if (canBriefs) {
      for (const b of briefsQ.data ?? []) {
        const metaParts = [
          b.uses > 0 ? `used ${b.uses}x` : null,
          b.bullets[0] ?? null,
        ].filter(Boolean)
        out.push({
          key: `brief:${b.id}`,
          id: b.id,
          type: 'brief',
          title: b.title || 'Untitled brief',
          subLabel: b.source || null,
          meta: metaParts.join(' · ') || null,
          project: null,
          updatedMs: parseDateMs(b.updated_at) || parseDateMs(b.created_at),
          tags: b.tags,
          raw: { kind: 'brief', brief: b } satisfies LibraryRawPayload,
        })
      }
    }

    return out
  }, [
    canArtifacts,
    artifactsQ.data,
    sessionProjectById,
    canKnowledge,
    knowledgeQ.data,
    canSkills,
    skillsQ.data,
    canNotes,
    notesQ.data,
    canWhiteboards,
    whiteboardsQ.data,
    canDecks,
    decksQ.data,
    canTerminals,
    userTerminals,
    loadMeshTerminals,
    meshQ.data,
    canNotebooks,
    notebooksQ.data,
    canAsks,
    asksQ.data,
    canMeetings,
    meetingsQ.data,
    canBriefs,
    briefsQ.data,
  ])

  const knownProjects = useProjects()
  const styledProjects = useProjectStyles()
  const projects = useMemo(
    () =>
      projectChoices(
        knownProjects,
        Object.keys(styledProjects),
        items.map((it) => it.project),
      ),
    [knownProjects, styledProjects, items],
  )

  const queries = [
    canArtifacts ? artifactsQ : null,
    canKnowledge ? knowledgeQ : null,
    canSkills ? skillsQ : null,
    canNotes ? notesQ : null,
    canWhiteboards ? whiteboardsQ : null,
    canDecks ? decksQ : null,
    canNotebooks ? notebooksQ : null,
    canAsks ? asksQ : null,
    canMeetings ? meetingsQ : null,
    canBriefs ? briefsQ : null,
  ].filter((q): q is NonNullable<typeof q> => q !== null)

  const isLoading = items.length === 0 && queries.some((q) => q.isPending)
  const isFetching = queries.some((q) => q.isFetching) || (loadMeshTerminals && meshQ.isFetching)

  return {
    items,
    availableTypes,
    projects,
    canSecrets,
    capabilities: {
      note: canNotes,
      whiteboard: canWhiteboards,
      deck: canDecks,
      notebook: canNotebooks,
      skill: canSkills,
      meeting: canMeetings,
      terminal: canTerminals,
      brief: canBriefs,
    },
    isLoading,
    isFetching,
    meshTerminalsLoading: loadMeshTerminals && canMesh && meshQ.isPending,
  }
}
