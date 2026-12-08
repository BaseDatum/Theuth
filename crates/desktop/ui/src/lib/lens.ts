import { useEffect, useMemo } from 'react'
import { create } from 'zustand'
import { useEngines } from '@/link/engines'
import { notify } from '@/lib/notify'
import {
  activeSpacesOf,
  applyServerWorkspaces,
  commitEngineMigration,
  DEFAULT_WORKSPACE_NAME,
  getSpaceLastProject,
  isEngineMigrated,
  normalizeWorkspaceColor,
  readLayoutsV2,
  readLegacyWorkspaces,
  setSpaceLastProject,
  type SpaceSwitchOpts,
  upsertServerWorkspace,
  usePanes,
  type DeviceSpaceState,
  type WorkspaceRecord,
} from '@/lib/panes'
import {
  createWorkspacesApi,
  getActiveWorkspacesApi,
  onWorkspacesChanged,
  supportsWorkspaces,
  type RpcCaller,
  type Workspace,
  type WorkspaceArchived,
  type WorkspaceEnvironments,
  type WorkspacesApi,
} from '@/lib/workspaces-api'
import { useConnection } from '@/store/connection'

// Literals mirroring panes.ts `DEFAULT_WORKSPACE_ID` / `DEFAULT_WORKSPACE_NAME` (pinned equal by lens.test.ts): a module-level
// read of those imports can see them uninitialised in a release chunk graph.
/** Stable id of the built-in Main space (everything: all active projects + Unfiled). Never a server row. */
export const MAIN_ID = 'main'

/** A Space lens over the user's projects (`projects === null` means Main: everything). */
export type Lens = {
  id: string
  name: string
  status: 'active' | 'archived'
  /** `null` for Main (everything); otherwise the sorted list of project labels in this space. */
  projects: string[] | null
  color?: string | null
  icon?: string | null
}

/** Synthesized Main lens — always first, always active, never a server row. */
export const MAIN_LENS: Lens = {
  id: MAIN_ID,
  name: 'Main',
  status: 'active',
  projects: null,
  color: null,
  icon: null,
}

type SpacesUiState = {
  /** Non-null when the currently active space was archived remotely; cleared when the user switches away or restores it. */
  remoteArchivedSpace: { id: string; name: string } | null
  setRemoteArchivedSpace(space: { id: string; name: string } | null): void
}

export const useSpacesUi = create<SpacesUiState>()((set) => ({
  remoteArchivedSpace: null,
  setRemoteArchivedSpace: (remoteArchivedSpace) => set({ remoteArchivedSpace }),
}))

function recordToLens(w: WorkspaceRecord): Lens {
  if (w.id === MAIN_ID) {
    return {
      id: MAIN_ID,
      name: DEFAULT_WORKSPACE_NAME,
      status: 'active',
      projects: null,
      color: w.color ?? null,
      icon: null,
    }
  }
  return {
    id: w.id,
    name: w.name,
    status: w.status === 'archived' ? 'archived' : 'active',
    projects: Array.isArray(w.projects) ? w.projects : [],
    color: w.color ?? null,
    icon: w.icon ?? null,
  }
}

/** Convert `WorkspaceRecord[]` into ordered `Lens[]`: Main first, then active by `sort_key`, then archived. */
export function toOrderedLenses(workspaces: readonly WorkspaceRecord[]): Lens[] {
  const mainRec = workspaces.find((w) => w.id === MAIN_ID)
  const main: Lens = mainRec ? recordToLens(mainRec) : MAIN_LENS
  const active: Lens[] = []
  const archived: Lens[] = []
  for (const w of workspaces) {
    if (w.id === MAIN_ID) continue
    const lens = recordToLens(w)
    if (lens.status === 'archived') archived.push(lens)
    else active.push(lens)
  }
  return [main, ...active, ...archived]
}

/** All spaces (Main first, then active by sort_key, then archived), plus the active id and lens. */
export function useSpaces(): { spaces: Lens[]; activeId: string; active: Lens } {
  const workspaces = usePanes((s) => s.workspaces)
  const activeId = usePanes((s) => s.activeWorkspaceId)

  const spaces = useMemo(() => toOrderedLenses(workspaces), [workspaces])
  const active = useMemo(
    () => spaces.find((s) => s.id === activeId) ?? spaces[0] ?? MAIN_LENS,
    [spaces, activeId],
  )

  return useMemo(() => ({ spaces, activeId: active.id, active }), [spaces, active])
}

/** The currently active space lens. */
export function useActiveLens(): Lens {
  return useSpaces().active
}

/** Whether `project` belongs to `lens`. Main includes everything (including `null` / `undefined` Unfiled). */
export function inLens(lens: Lens, project: string | null | undefined): boolean {
  if (lens.projects === null || lens.id === MAIN_ID) return true
  return project != null && lens.projects.includes(project)
}

/** Most recently used project in `lensId` on this device for the active engine. */
export function lastProject(lensId: string): string | null {
  return getSpaceLastProject(lensId)
}

/** Fire-and-forget workspace focus hint to the engine (used by meeting filing step 4). */
function reportWorkspaceFocus(activeId: string, api?: WorkspacesApi | null): void {
  const target = api ?? getActiveWorkspacesApi()
  if (!target) return
  void target
    .workspace_focus(activeId === MAIN_ID ? null : activeId, lastProject(activeId))
    .catch(() => undefined)
}

/** Remember the most recently used project in `lensId` on this device for the active engine. */
export function rememberProject(lensId: string, project: string | null): void {
  setSpaceLastProject(lensId, project)
  if (usePanes.getState().activeWorkspaceId === lensId) {
    reportWorkspaceFocus(lensId)
  }
}

/** Clear the remote-archived banner once leaving its space and tell the engine which space is focused. */
function afterSwitch(target: WorkspaceRecord): void {
  const banner = useSpacesUi.getState().remoteArchivedSpace
  if (banner && banner.id !== target.id) {
    useSpacesUi.getState().setRemoteArchivedSpace(null)
  }
  reportWorkspaceFocus(target.id)
}

/**
 * The one way to change the Space: switch to space `id` on this device AND move the view to it (the Space's saved
 * route, else its focused or first chat, else `/workspace`) in the same step, through the router navigate registered
 * at the app root (`registerSpaceNavigate`). `opts.ignoreRoute` re-enters the Space at its chat/empty state instead of
 * its saved route; `opts.open` replaces the move with the caller's own (a link that names the destination).
 */
export function switchSpace(id: string, opts?: SpaceSwitchOpts): void {
  const switched = usePanes.getState().switchWorkspace(id, opts)
  if (switched) afterSwitch(switched)
}

/** Switch to active space at shortcut index `0..8` (`0` = Main, `1..8` = active custom spaces); the view follows as in `switchSpace`. */
export function switchSpaceByIndex(index: number, opts?: SpaceSwitchOpts): WorkspaceRecord | null {
  const target = usePanes.getState().switchWorkspaceByIndex(index, opts)
  if (target) afterSwitch(target)
  return target
}

/** Active spaces in `⌘1`…`⌘9` order (Main first, then active custom spaces; archived skipped). */
export function activeLenses(spaces: readonly Lens[]): Lens[] {
  return spaces.filter((s) => s.id === MAIN_ID || s.status === 'active')
}

/** Names of other active spaces that also contain `project` (for the `"also in <space>"` badge). */
export function otherSpacesForProject(
  spaces: readonly Pick<Lens, 'id' | 'name' | 'status' | 'projects'>[],
  project: string,
  excludeSpaceId?: string,
): string[] {
  const out: string[] = []
  for (const s of spaces) {
    if (s.id === MAIN_ID || s.id === excludeSpaceId || s.status === 'archived') continue
    if (s.projects?.includes(project)) out.push(s.name)
  }
  return out
}

/** Active custom spaces in space order: Main (it shows everything) and archived spaces are not a place to move a chat to. */
export function customSpaces<T extends Pick<Lens, 'id' | 'status'>>(spaces: readonly T[]): T[] {
  return spaces.filter((s) => s.id !== MAIN_ID && s.status !== 'archived')
}

/** Names of every active custom space (not Main, not archived) that contains `project`, in space order. */
export function spacesOfProject(spaces: readonly Pick<Lens, 'id' | 'name' | 'status' | 'projects'>[], project: string): string[] {
  return customSpaces(spaces)
    .filter((s) => s.projects?.includes(project))
    .map((s) => s.name)
}

const inFlightMigration = new Map<string, Promise<Workspace[]>>()

/**
 * Per-engine monotonic epoch bumped on every `syncSpacesForEngine` start and every
 * local space mutation. Any fetch whose epoch is superseded before `applyServerWorkspaces`
 * is dropped so an older `workspaces_list` response cannot overwrite a newer local
 * create/switch or emit a false "deleted on another device" notice.
 */
const syncEpochByEngine = new Map<string, number>()

function bumpSyncEpoch(engineId: string): number {
  const next = (syncEpochByEngine.get(engineId) ?? 0) + 1
  syncEpochByEngine.set(engineId, next)
  return next
}

function isSyncEpochCurrent(engineId: string, epoch: number): boolean {
  return syncEpochByEngine.get(engineId) === epoch
}

/**
 * One-time per-engine migration from legacy `theuth.workspaces` (and `theuth.panes`) into server-replicated Spaces
 * and `theuth.workspaceLayouts.v2[engineId]`:
 * - Legacy `'main'` layout → Main.
 * - Each legacy non-`'main'` record → if a server space with the same normalized name exists, reuse its id (merge by
 *   name) and move the local layout under that id; otherwise `workspace_create` and move the layout under the new id.
 */
export async function migrateLegacyWorkspacesForEngine(
  engineId: string,
  api: WorkspacesApi,
  serverSpaces: readonly Workspace[],
): Promise<Workspace[]> {
  if (isEngineMigrated(engineId)) return [...serverSpaces]
  const existingPromise = inFlightMigration.get(engineId)
  if (existingPromise) return existingPromise

  const run = (async (): Promise<Workspace[]> => {
    const legacy = readLegacyWorkspaces()
    const allSpaces: Workspace[] = [...serverSpaces]
    const byNormName = new Map<string, Workspace>()
    for (const s of allSpaces) {
      const key = s.name.trim().toLowerCase()
      const prev = byNormName.get(key)
      if (!prev || (prev.status === 'archived' && s.status !== 'archived')) {
        byNormName.set(key, s)
      }
    }

    const v2Spaces = readLayoutsV2().byEngine[engineId]?.spaces ?? {}
    const migratedSpaces: Record<string, DeviceSpaceState> = {}
    const idMap = new Map<string, string>()

    for (const rec of legacy.records) {
      const existingV2 = v2Spaces[rec.id]
      const route = existingV2?.route ?? rec.route
      const device: DeviceSpaceState = {
        layout: existingV2?.layout ?? rec.layout,
        ...(route ? { route } : {}),
        ...(existingV2?.lastProject ? { lastProject: existingV2.lastProject } : {}),
      }
      if (rec.id === MAIN_ID) {
        migratedSpaces[MAIN_ID] = device
        idMap.set(rec.id, MAIN_ID)
        continue
      }
      const normName = rec.name.trim().toLowerCase()
      if (!normName || normName === DEFAULT_WORKSPACE_NAME.toLowerCase()) {
        if (!migratedSpaces[MAIN_ID]) migratedSpaces[MAIN_ID] = device
        idMap.set(rec.id, MAIN_ID)
        continue
      }
      let target = byNormName.get(normName)
      if (!target) {
        target = await api.workspace_create(
          rec.name.trim(),
          [],
          normalizeWorkspaceColor(rec.color) ?? null,
          null,
          null,
          null,
        )
        allSpaces.push(target)
        byNormName.set(normName, target)
      }
      if (!migratedSpaces[target.id]) {
        migratedSpaces[target.id] = device
      }
      idMap.set(rec.id, target.id)
    }

    const currentActiveId = usePanes.getState().activeWorkspaceId
    const remappedActive = idMap.get(currentActiveId) ?? idMap.get(legacy.activeId)
    const supersededIds = [...idMap.entries()].filter(([oldId, newId]) => oldId !== newId).map(([oldId]) => oldId)
    commitEngineMigration(engineId, migratedSpaces, remappedActive, supersededIds, idMap)
    return allSpaces
  })()

  inFlightMigration.set(engineId, run)
  try {
    return await run
  } finally {
    inFlightMigration.delete(engineId)
  }
}

/**
 * Fetch spaces from the engine, run one-time per-engine migration if needed, and reconcile into `usePanes`.
 * Handles remote delete (switches to Main + toast) and remote archive (keeps active space + banner).
 */
export async function syncSpacesForEngine(
  engineId: string,
  caller: RpcCaller,
  opts?: { silent?: boolean },
): Promise<Workspace[]> {
  const epoch = bumpSyncEpoch(engineId)
  const api = createWorkspacesApi(caller)
  const listed = await api.workspaces_list(true)
  if (!isSyncEpochCurrent(engineId, epoch)) return listed
  const spaces = await migrateLegacyWorkspacesForEngine(engineId, api, listed)
  if (!isSyncEpochCurrent(engineId, epoch)) return spaces
  const outcome = applyServerWorkspaces(engineId, spaces)
  if (outcome.remoteDeleted) {
    useSpacesUi.getState().setRemoteArchivedSpace(null)
    if (!opts?.silent) {
      notify.info(`Space "${outcome.remoteDeleted.name}" was deleted on another device — switched to Main`)
    }
  } else if (outcome.remoteArchived) {
    useSpacesUi.getState().setRemoteArchivedSpace(outcome.remoteArchived)
  } else {
    // If the active space was restored remotely (or user switched away), clear any stale banner.
    const banner = useSpacesUi.getState().remoteArchivedSpace
    const activeId = usePanes.getState().activeWorkspaceId
    const activeRec = usePanes.getState().workspaces.find((w) => w.id === activeId)
    if (banner && (banner.id !== activeId || activeRec?.status !== 'archived')) {
      useSpacesUi.getState().setRemoteArchivedSpace(null)
    }
  }
  reportWorkspaceFocus(usePanes.getState().activeWorkspaceId, api)
  return spaces
}

/**
 * Subscribe to the connected engine's replicated Spaces: initial fetch (+ one-time migration),
 * refetch on `WorkspacesChanged` (`agent.workspaces@1`), and refetch on `visibilitychange`.
 * Mount once inside `WorkspaceHost`.
 */
export function useSpacesSync(): void {
  const engineId = useEngines((s) => s.active)
  const connState = useConnection((s) => s.state)
  const client = useConnection((s) => s.client)
  const discovery = useConnection((s) => s.discovery)

  const canSync =
    connState === 'open' &&
    client !== null &&
    typeof client.call === 'function' &&
    supportsWorkspaces(discovery)

  useEffect(() => {
    if (!canSync || !client) return
    let cancelled = false
    const refetch = () => {
      if (cancelled) return
      void syncSpacesForEngine(engineId, client).catch(() => undefined)
    }
    refetch()
    const offEvent = onWorkspacesChanged(refetch)
    const onVis = () => {
      if (document.visibilityState === 'visible') refetch()
    }
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVis)
    }
    return () => {
      cancelled = true
      offEvent()
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVis)
      }
    }
  }, [canSync, client, engineId])
}

/** Create a new space (server RPC when connected, local fallback otherwise). */
export async function createSpace(
  params: {
    name: string
    projects?: string[]
    color?: string | null
    icon?: string | null
    sort_key?: string | null
    activate?: boolean
  },
  caller?: RpcCaller | null,
): Promise<WorkspaceRecord> {
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  const color = normalizeWorkspaceColor(params.color) ?? null
  const icon = params.icon?.trim() || null
  const projects = params.projects ?? []

  if (api) {
    const created = await api.workspace_create(
      params.name.trim(),
      projects,
      color,
      icon,
      params.sort_key ?? null,
      null,
    )
    bumpSyncEpoch(engineId)
    const rec = upsertServerWorkspace(engineId, created)
    if (params.activate !== false) {
      switchSpace(rec.id)
    }
    return usePanes.getState().workspaces.find((w) => w.id === rec.id) ?? rec
  }

  return usePanes.getState().createWorkspace(params.name, {
    color: color ?? undefined,
    icon: icon ?? undefined,
    projects,
    activate: params.activate,
  })
}

/** Update a space's name, colour, icon, sort_key, or status. Rejects Main for name/status. */
export async function updateSpace(
  id: string,
  patch: {
    name?: string | null
    color?: string | null
    icon?: string | null
    sort_key?: string | null
    status?: 'active' | 'archived' | null
  },
  caller?: RpcCaller | null,
): Promise<WorkspaceRecord | null> {
  if (id === MAIN_ID) {
    if (patch.color !== undefined) {
      usePanes.getState().setWorkspaceColor(MAIN_ID, patch.color ?? undefined)
    }
    return usePanes.getState().workspaces.find((w) => w.id === MAIN_ID) ?? null
  }
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  if (api) {
    const colorParam = patch.color === undefined ? null : (patch.color === null ? '' : (normalizeWorkspaceColor(patch.color) ?? ''))
    const iconParam = patch.icon === undefined ? null : (patch.icon === null ? '' : patch.icon.trim())
    const updated = await api.workspace_update(
      id,
      patch.name ?? null,
      colorParam,
      iconParam,
      patch.sort_key ?? null,
      patch.status ?? null,
    )
    bumpSyncEpoch(engineId)
    return upsertServerWorkspace(engineId, updated)
  }

  if (patch.name) usePanes.getState().renameWorkspace(id, patch.name)
  if (patch.color !== undefined) usePanes.getState().setWorkspaceColor(id, patch.color ?? undefined)
  if (patch.icon !== undefined || patch.status !== undefined) {
    const { workspaces } = usePanes.getState()
    usePanes.setState({
      workspaces: workspaces.map((w) => {
        if (w.id !== id) return w
        const next = { ...w }
        if (patch.icon !== undefined) {
          if (patch.icon) next.icon = patch.icon
          else delete next.icon
        }
        if (patch.status) next.status = patch.status
        return next
      }),
    })
  }
  return usePanes.getState().workspaces.find((w) => w.id === id) ?? null
}

/** Add and/or remove projects from a space. */
export async function setSpaceProjects(
  id: string,
  diff: { add?: string[]; remove?: string[] },
  caller?: RpcCaller | null,
): Promise<WorkspaceRecord | null> {
  if (id === MAIN_ID) return null
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  if (api) {
    const updated = await api.workspace_set_projects(
      id,
      diff.add?.length ? diff.add : null,
      diff.remove?.length ? diff.remove : null,
    )
    bumpSyncEpoch(engineId)
    return upsertServerWorkspace(engineId, updated)
  }

  const { workspaces } = usePanes.getState()
  const next = workspaces.map((w) => {
    if (w.id !== id) return w
    const set = new Set(w.projects ?? [])
    for (const p of diff.add ?? []) set.add(p)
    for (const p of diff.remove ?? []) set.delete(p)
    return { ...w, projects: [...set].sort() }
  })
  usePanes.setState({ workspaces: next })
  return next.find((w) => w.id === id) ?? null
}

/** Compute active projects that belong ONLY to `id` (and no other active space) from current client state. */
export function soleProjectsOfSpace(spaces: readonly Lens[], id: string): string[] {
  const target = spaces.find((s) => s.id === id)
  if (!target || !target.projects) return []
  const elsewhere = new Set<string>()
  for (const s of spaces) {
    if (s.id === MAIN_ID || s.id === id || s.status === 'archived') continue
    for (const p of s.projects ?? []) elsewhere.add(p)
  }
  return target.projects.filter((p) => !elsewhere.has(p)).sort()
}

/** Archive space `id` (rejects Main). Moves out of `⌘1–9`, switches to Main if it was active, and returns `projects_only_here`. */
export async function archiveSpace(id: string, caller?: RpcCaller | null): Promise<WorkspaceArchived> {
  if (id === MAIN_ID) throw new Error('Main cannot be archived')
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  let result: WorkspaceArchived
  if (api) {
    result = await api.workspace_archive(id)
    bumpSyncEpoch(engineId)
  } else {
    const lenses = toOrderedLenses(usePanes.getState().workspaces)
    result = { projects_only_here: soleProjectsOfSpace(lenses, id) }
  }
  const state = usePanes.getState()
  const nextWorkspaces = state.workspaces.map((w) => (w.id === id ? { ...w, status: 'archived' as const } : w))
  usePanes.setState({ workspaces: nextWorkspaces })
  if (state.activeWorkspaceId === id) {
    switchSpace(MAIN_ID)
  }
  const banner = useSpacesUi.getState().remoteArchivedSpace
  if (banner?.id === id) useSpacesUi.getState().setRemoteArchivedSpace(null)
  return result
}

/** Restore an archived space back to active. */
export async function restoreSpace(id: string, caller?: RpcCaller | null): Promise<WorkspaceRecord | null> {
  if (id === MAIN_ID) return null
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  let rec: WorkspaceRecord | null = null
  if (api) {
    const restored = await api.workspace_restore(id)
    bumpSyncEpoch(engineId)
    rec = upsertServerWorkspace(engineId, restored)
  } else {
    const next = usePanes.getState().workspaces.map((w) => (w.id === id ? { ...w, status: 'active' as const } : w))
    usePanes.setState({ workspaces: next })
    rec = next.find((w) => w.id === id) ?? null
  }
  const banner = useSpacesUi.getState().remoteArchivedSpace
  if (banner?.id === id) useSpacesUi.getState().setRemoteArchivedSpace(null)
  return rec
}

/** Delete space `id` (rejects Main; removes the space only — nothing inside it is deleted). */
export async function deleteSpace(id: string, caller?: RpcCaller | null): Promise<boolean> {
  if (id === MAIN_ID) return false
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  if (api) {
    await api.workspace_delete(id)
    bumpSyncEpoch(engineId)
  }
  const ok = usePanes.getState().deleteWorkspace(id)
  const banner = useSpacesUi.getState().remoteArchivedSpace
  if (banner?.id === id) useSpacesUi.getState().setRemoteArchivedSpace(null)
  return ok
}

/** Read attached environment defaults for space `id`. */
export async function getSpaceEnvironments(id: string, caller?: RpcCaller | null): Promise<WorkspaceEnvironments> {
  if (id === MAIN_ID) return { environments: [] }
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  if (api) return api.get_workspace_environments(id)
  const rec = usePanes.getState().workspaces.find((w) => w.id === id)
  return { environments: rec?.environments ?? [] }
}

/** Attach, detach, or change the mode (`"on"` | `"available"`) of an environment on space `id`. */
export async function setSpaceEnvironment(
  id: string,
  env: string,
  on: boolean,
  mode?: 'on' | 'available' | null,
  caller?: RpcCaller | null,
): Promise<WorkspaceEnvironments> {
  if (id === MAIN_ID) return { environments: [] }
  const engineId = useEngines.getState().active
  bumpSyncEpoch(engineId)
  const api = caller ? createWorkspacesApi(caller) : getActiveWorkspacesApi()
  let res: WorkspaceEnvironments
  if (api) {
    res = await api.set_workspace_environments(id, env, on, mode ?? null)
    bumpSyncEpoch(engineId)
  } else {
    const rec = usePanes.getState().workspaces.find((w) => w.id === id)
    const rest = (rec?.environments ?? []).filter((e) => e.env !== env)
    const next = on ? [...rest, { env, mode: mode ?? 'on' }].sort((a, b) => a.env.localeCompare(b.env)) : rest
    res = { environments: next }
  }
  usePanes.setState({
    workspaces: usePanes.getState().workspaces.map((w) =>
      w.id === id ? { ...w, environments: res.environments } : w,
    ),
  })
  return res
}

/** Helper to check which active space index (`0` = Main, `1..8` = active custom spaces) corresponds to `id`. */
export function activeSpaceShortcutIndex(workspaces: readonly WorkspaceRecord[], id: string): number {
  return activeSpacesOf(workspaces).findIndex((w) => w.id === id)
}
