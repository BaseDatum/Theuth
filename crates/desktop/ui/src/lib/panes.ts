// Tiled panes on Trellis (`@danfessler/trellis`): the `Workspace` that `Panes` mounts owns the layout — splits,
// dividers, drag and drop, tabs, persistence — and this module is the facade the rest of the app calls. Every pane is a
// Trellis view whose id is its leaf: a session id, a draft (`draft:<uuid>[?project=<label>]`, 25 §12.3: a new chat whose
// session does not exist until its first send), a web frame (`web:<id>`, 205 D5, `lib/web-views.ts`) or a generic
// tile (`tile:<id>`, `lib/tiles.ts`). Web frames and tiles are frames: never focused, never in the URL.
// The store mirrors the workspace's document (`leaves`, `views`); it keeps the last document while no workspace is
// mounted (a phone, another page), and removals then edit the persisted copy.

import { useEffect } from 'react'
import { create } from 'zustand'
import { emptyDocument, type LayoutDocument, type LayoutNode, type PanelNode, type Placement, sanitize, type SplitNode, type ViewInfo, type ViewRecord, type WorkspaceHandle } from '@danfessler/trellis'
import { useEngines } from '@/link/engines'
import { usePeek } from '@/lib/peek-store'
import { openPopout, POPOUT } from '@/lib/popout'
import { leafLabel, trace, traceVia } from '@/lib/trace'
import { bgColorFor, PROJECT_COLOR_KEYS, type ProjectColorKey, resolveColorKey } from '@/lib/project-style'
import { availableViews, normalizeViewPath, parseSessionViewPath, validateViewPath, type ViewCatalogEntry, viewTitle } from '@/lib/view-title'
import { isWeb, type WebView, useWebViews, webId, webLeaf } from '@/lib/web-views'
import type { Workspace, WorkspaceEnvEntry } from '@/lib/workspaces-api'

/** Where a view lands beside `target`: one of its panel's edges (a split), `tab` (a tab of its panel, made active) or
 * `center` (it takes `target`'s place, `target` closes). */
export type Edge = 'left' | 'right' | 'top' | 'bottom' | 'center' | 'tab'
/** Sentinel drop target when no Trellis workspace is mounted (`ws === null`, e.g. dragging from the sidebar onto a full-screen view). */
export const INSET_TARGET = '__inset__'
/** What is being dragged from the sidebar or a section band onto the panes. */
export type DragPayload =
  | { kind: 'chat'; session: string }
  /** `endsOnClose`: closing the tile ends the terminal's shell it shows (`lib/tile-shell`); only Open in CLI sets it. */
  | { kind: 'view'; path: string; title: string; endsOnClose?: true }
  /** `session`: the chat the tile belongs to (an artifact, a terminal, …: `openTile`'s owner); none for a sidebar tile. */
  | { kind: 'tile'; tileKind: string; props: unknown; key?: string; title: string; session?: string }
/** A pane drop target and edge returned by a deferred-creation drag (`startDeferredDrag`/`endDeferredDrag`). */
export type DropPlacement = { target: string; edge: Edge }
/** The pane under the pointer and which of its edges (or its panel's tabs) the drop snaps to. */
export type Target = { session: string; edge: Edge; rect: DOMRect }
/** A sidebar row (a session, a draft for New chat, an app view or a tile) dragged onto the panes. */
export type Drag = { session: string; payload?: DragPayload; title: string; x: number; y: number; target: Target | null }

let randomIdSeq = 0
/** UUID/random-id generator that works over plain LAN HTTP (e.g. iPad) where `crypto.randomUUID` may be absent. */
export function safeRandomId(): string {
  if (typeof globalThis !== 'undefined' && typeof globalThis.crypto?.randomUUID === 'function') {
    return globalThis.crypto.randomUUID()
  }
  return `${Date.now().toString(36)}-${(++randomIdSeq).toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

const DRAFT = 'draft:'
/** A pane id for a not-yet-created chat; `leaves` lists it beside real sessions, so check before an RPC. */
export const isDraft = (id: string | null | undefined): id is string => id?.startsWith(DRAFT) ?? false
/** A fresh draft id; `project` (the project header's "New chat in <project>") rides along for `draftProject`. */
export const newDraft = (project?: string | null): string =>
  `${DRAFT}${safeRandomId()}${project ? `?project=${encodeURIComponent(project)}` : ''}`
/** The picker preset a draft id carries, if any. */
export function draftProject(id: string): string | undefined {
  const q = id.indexOf('?')
  return q < 0 ? undefined : (new URLSearchParams(id.slice(q)).get('project') ?? undefined)
}

const TILE = 'tile:'
/** A pane leaf holding a generic tile (`lib/tiles.ts`), not a session; check before an RPC. */
export const isTile = (leaf: string | null | undefined): leaf is string => leaf?.startsWith(TILE) ?? false
export const tileLeaf = (id: string): string => `${TILE}${id}`
export const tileOf = (leaf: string): string => leaf.slice(TILE.length)
/** Deterministic tile id `(kind, session, key)` — shared with `lib/tiles.ts`. */
export const makeTileId = (kind: string, session: string, key = ''): string =>
  [kind, session, key].map(encodeURIComponent).join(':')
/** A leaf that is not a chat: a web frame or a generic tile. Never focused, never in the URL. */
export const isFrame = (leaf: string | null | undefined): leaf is string => isWeb(leaf) || isTile(leaf)

/** `leaves` without web frames and tiles: the chat panes (drafts included), for whatever expects a session id. */
export const chatLeaves = (leaves: readonly string[]): string[] => leaves.filter((l) => !isFrame(l))

/** The one leaf a phone shows (it does not tile, 25 §12.3): the route's `session` whenever there is one, else the
 * focused chat of the layout, else its first chat leaf. */
export const shown = (leaves: readonly string[], focused: string | null, session: string): string => {
  if (session) return session
  const all = chatLeaves(leaves)
  return focused !== null && all.includes(focused) ? focused : (all[0] ?? '')
}

/** Trellis view types: one per leaf kind; a tile's is `tile:<kind>`. */
export const CHAT = 'chat'
export const DRAFT_TYPE = 'draft'
export const WEB = 'web'
export const tileType = (kind: string): string => `${TILE}${kind}`
/** What `open()` needs for a leaf that is not open yet. Every view records the engine it belongs to (`prepareStored`). */
export type ViewSpec = { type: string; params: Record<string, unknown> }
const engine = (): string => useEngines.getState().active
export const chatSpec = (leaf: string): ViewSpec => ({ type: isDraft(leaf) ? DRAFT_TYPE : CHAT, params: { engine: engine() } })
const webSpec = (leaf: string): ViewSpec => ({ type: WEB, params: { engine: engine(), session: useWebViews.getState().views[webId(leaf)]?.session ?? '' } })
export const tileSpec = (kind: string, session: string, props: unknown): ViewSpec => ({ type: tileType(kind), params: { engine: engine(), session, props } })

/** The chat a view belongs to: a frame's `session` param, else the leaf itself. */
export function ownerOf(leaf: string, record: ViewRecord | undefined): string {
  if (!isFrame(leaf)) return leaf
  const s = record?.params?.session
  return typeof s === 'string' ? s : ''
}

/** Persisted per machine (localStorage) by Trellis itself; `VERSION` drops documents of an older shape. */
export const STORAGE_KEY = 'theuth.panes'
/** A pop-out window shows the one chat it was opened for: it neither reads nor writes the main window's layout. */
export const PERSIST = !POPOUT
export const VERSION = 1
/** Legacy single-engine localStorage key (`theuth.workspaces`): kept read-only for one-time per-engine migration. */
export const WORKSPACES_STORAGE_KEY = 'theuth.workspaces'
/** Per-device, per-engine workspace layouts, routes, lastProject and activeId (233 §9.2). */
export const WORKSPACE_LAYOUTS_V2_KEY = 'theuth.workspaceLayouts.v2'
export const DEFAULT_WORKSPACE_ID = 'main'
export const DEFAULT_WORKSPACE_NAME = 'Main'
export const WORKSPACE_COLORS = PROJECT_COLOR_KEYS

/** Legacy workspace hex swatches → their mineral palette replacements. */
const LEGACY_WORKSPACE_HEX: Record<string, ProjectColorKey> = {
  '#8f2f1f': 'carnelian',
  '#2563eb': 'lapis',
  '#16a34a': 'malachite',
  '#b7791f': 'sand',
  '#6b7280': 'slate',
}

/** Light-mode `:root` `--project-*` RGB values (from `src/styles.css`) for nearest-colour migration of arbitrary hexes. */
const MINERAL_LIGHT_RGB: readonly (readonly [ProjectColorKey, number, number, number])[] = [
  ['ochre', 0x1d, 0x5f, 0x82],
  ['carnelian', 0x8f, 0x2f, 0x1f],
  ['malachite', 0x26, 0x5c, 0x47],
  ['faience', 0x3d, 0x6b, 0x66],
  ['lapis', 0x3c, 0x5a, 0x86],
  ['nile', 0x6b, 0x7a, 0x24],
  ['umber', 0x7a, 0x4a, 0x2a],
  ['slate', 0x56, 0x64, 0x72],
  ['sand', 0x8a, 0x6f, 0x42],
  ['plum', 0x7d, 0x3f, 0x5c],
]

function parseHexRgb(hex: string): [number, number, number] | null {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/.exec(hex)
  if (!m) return null
  const digits = m[1]!
  if (digits.length === 3) {
    return [
      parseInt(digits[0]! + digits[0]!, 16),
      parseInt(digits[1]! + digits[1]!, 16),
      parseInt(digits[2]! + digits[2]!, 16),
    ]
  }
  return [
    parseInt(digits.slice(0, 2), 16),
    parseInt(digits.slice(2, 4), 16),
    parseInt(digits.slice(4, 6), 16),
  ]
}

/** Normalize a stored or user-supplied workspace colour to a canonical `ProjectColorKey`, or `undefined` when empty. */
export function normalizeWorkspaceColor(color: string | null | undefined): ProjectColorKey | undefined {
  if (!color) return undefined
  const trimmed = color.trim()
  if (!trimmed) return undefined
  const resolved = resolveColorKey(trimmed)
  if (resolved) return resolved
  const lower = trimmed.toLowerCase()
  if (Object.hasOwn(LEGACY_WORKSPACE_HEX, lower)) return LEGACY_WORKSPACE_HEX[lower]!
  const rgb = parseHexRgb(lower)
  if (rgb) {
    let bestKey: ProjectColorKey = 'slate'
    let bestDist = Infinity
    for (const [key, r, g, b] of MINERAL_LIGHT_RGB) {
      const dr = rgb[0] - r
      const dg = rgb[1] - g
      const db = rgb[2] - b
      const dist = dr * dr + dg * dg + db * db
      if (dist < bestDist) {
        bestDist = dist
        bestKey = key
      }
    }
    return bestKey
  }
  return 'slate'
}

/** Tailwind background class (`bg-project-<key>`) for a workspace colour, or `undefined` when unset. */
export const workspaceColorClass = (color: string | null | undefined): string | undefined =>
  bgColorFor(normalizeWorkspaceColor(color))

export type WorkspaceRecord = {
  id: string
  name: string
  status?: 'active' | 'archived'
  sort_key?: string
  color?: string
  icon?: string
  created_ms?: number | null
  /** `null` for Main (everything); sorted project labels for custom spaces. */
  projects?: string[] | null
  /** Attached environment defaults from the server. */
  environments?: WorkspaceEnvEntry[]
  /** Saved Trellis layout document; `null` means an empty space (no panes). */
  layout: LayoutDocument | null
  /** Last focused chat leaf in this space (never a frame). */
  focused?: string
  /** Last selected leaf (chat or frame) in this space. */
  selected?: string
  /** Last non-pane full-screen route visited in this space (never a harness-wide route). */
  route?: string
  /** Most recently used project in this space on this device. */
  lastProject?: string
}

/** Per-device, per-engine state for one space in `theuth.workspaceLayouts.v2`. */
export type DeviceSpaceState = {
  layout: LayoutDocument | null
  focused?: string
  selected?: string
  route?: string
  lastProject?: string
}

/** Local fallback metadata stored per engine when offline or before server sync. */
type LocalSpaceMeta = {
  name: string
  color?: string
  icon?: string
  status?: 'active' | 'archived'
  sort_key?: string
  projects?: string[]
}

export type EngineLayoutBucket = {
  activeId: string
  spaces: Record<string, DeviceSpaceState>
  migrated?: boolean
  localOrder?: string[]
  localMeta?: Record<string, LocalSpaceMeta>
}

export type PersistedLayoutsV2 = {
  version: 2
  byEngine: Record<string, EngineLayoutBucket>
}

export type LegacyWorkspaceRecord = {
  id: string
  name: string
  color?: string
  layout: LayoutDocument | null
  route?: string
}

/** Harness-wide and transient routes never saved as a space's remembered route (233 §9.2). */
export const IGNORED_WORKSPACE_ROUTE_PREFIXES = [
  '/link',
  '/share',
  '/pty',
  '/tile',
  '/web',
  '/attention',
  '/activity',
  '/costs',
  '/settings',
  '/projects',
  '/knowledge',
  '/agents',
  '/routines',
  '/graphs',
] as const

/** Classify a router href for space route memory: pane routes clear it, transient/popout/harness-wide routes are
 * ignored, and normal space-local full-screen routes are saved on the active space. */
export function parseWorkspaceHref(
  href: string | null | undefined,
): { kind: 'pane' } | { kind: 'ignored' } | { kind: 'route'; href: string } {
  if (POPOUT || !href || typeof href !== 'string') return { kind: 'ignored' }
  const trimmed = href.trim()
  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return { kind: 'ignored' }
  const q = trimmed.indexOf('?')
  const h = trimmed.indexOf('#')
  const pathEnd = q >= 0 && h >= 0 ? Math.min(q, h) : q >= 0 ? q : h
  const pathname = pathEnd >= 0 ? trimmed.slice(0, pathEnd) : trimmed
  const search = q >= 0 ? trimmed.slice(q, h >= 0 && h > q ? h : undefined) : ''
  if (search && new URLSearchParams(search).has('window')) return { kind: 'ignored' }
  if (pathname === '/workspace' || pathname.startsWith('/workspace/') || pathname === '/c' || pathname.startsWith('/c/')) {
    return { kind: 'pane' }
  }
  if (pathname === '/' || IGNORED_WORKSPACE_ROUTE_PREFIXES.some((p) => pathname === p || pathname.startsWith(`${p}/`))) {
    return { kind: 'ignored' }
  }
  return { kind: 'route', href: trimmed }
}

type PersistedLegacyWorkspaces = {
  version: number
  activeId: string
  workspaces: WorkspaceRecord[]
}

function safeGetItem(key: string): string | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage.getItem(key) : null
  } catch {
    return null
  }
}

function safeSetItem(key: string, value: string): void {
  try {
    if (typeof localStorage !== 'undefined') localStorage.setItem(key, value)
  } catch {
    // Storage full or unavailable.
  }
}

function safeRemoveItem(key: string): void {
  try {
    if (typeof localStorage !== 'undefined') localStorage.removeItem(key)
  } catch {
    // Storage unavailable.
  }
}

function normalizeDoc(raw: unknown): LayoutDocument | null {
  if (!raw || typeof raw !== 'object') return null
  const candidate = raw as Partial<LayoutDocument> & { version?: number }
  if (candidate.schema !== 1) return null
  if (candidate.version !== undefined && candidate.version !== VERSION) return null
  try {
    const clean = sanitize(candidate as LayoutDocument)
    return Object.keys(clean.views).length > 0 ? clean : null
  } catch {
    return null
  }
}

function parseLegacyLayout(): LayoutDocument | null {
  const raw = safeGetItem(STORAGE_KEY)
  if (!raw) return null
  try {
    const parsed = JSON.parse(raw) as Partial<LayoutDocument> & { version?: number }
    if (parsed?.schema !== 1 || parsed.version !== VERSION) return null
    return normalizeDoc(parsed)
  } catch {
    return null
  }
}

function sanitizeDeviceState(raw: unknown): DeviceSpaceState {
  if (!raw || typeof raw !== 'object') return { layout: null }
  const obj = raw as Record<string, unknown>
  const layout = normalizeDoc(obj.layout)
  const rawFocused = typeof obj.focused === 'string' && obj.focused.trim() ? obj.focused.trim() : undefined
  const rawSelected = typeof obj.selected === 'string' && obj.selected.trim() ? obj.selected.trim() : undefined
  const focused = layout && rawFocused && !isFrame(rawFocused) && layout.views[rawFocused] ? rawFocused : undefined
  const selected = layout && rawSelected && layout.views[rawSelected] ? rawSelected : undefined
  const parsedRoute = parseWorkspaceHref(typeof obj.route === 'string' ? obj.route : undefined)
  const route = parsedRoute.kind === 'route' ? parsedRoute.href : undefined
  const lastProject = typeof obj.lastProject === 'string' && obj.lastProject.trim() ? obj.lastProject.trim() : undefined
  return {
    layout,
    ...(focused ? { focused } : {}),
    ...(selected ? { selected } : {}),
    ...(route ? { route } : {}),
    ...(lastProject ? { lastProject } : {}),
  }
}

function sanitizeLocalMeta(raw: unknown): LocalSpaceMeta | null {
  if (!raw || typeof raw !== 'object') return null
  const obj = raw as Record<string, unknown>
  const name = typeof obj.name === 'string' && obj.name.trim() ? obj.name.trim() : ''
  if (!name) return null
  const color = normalizeWorkspaceColor(typeof obj.color === 'string' ? obj.color : undefined)
  const icon = typeof obj.icon === 'string' && obj.icon.trim() ? obj.icon.trim() : undefined
  const status = obj.status === 'archived' ? 'archived' : 'active'
  const sort_key = typeof obj.sort_key === 'string' ? obj.sort_key : undefined
  const projects = Array.isArray(obj.projects)
    ? obj.projects.filter((p): p is string => typeof p === 'string' && p.trim().length > 0)
    : undefined
  return {
    name,
    ...(color ? { color } : {}),
    ...(icon ? { icon } : {}),
    ...(status === 'archived' ? { status } : {}),
    ...(sort_key ? { sort_key } : {}),
    ...(projects ? { projects } : {}),
  }
}

/** Read the full `theuth.workspaceLayouts.v2` store from `localStorage`. */
export function readLayoutsV2(rawOverride?: string | null): PersistedLayoutsV2 {
  const raw = rawOverride !== undefined ? rawOverride : safeGetItem(WORKSPACE_LAYOUTS_V2_KEY)
  if (raw) {
    try {
      const parsed = JSON.parse(raw) as Partial<PersistedLayoutsV2>
      if (parsed?.version === 2 && parsed.byEngine && typeof parsed.byEngine === 'object') {
        const byEngine: Record<string, EngineLayoutBucket> = {}
        for (const [engId, rawBucket] of Object.entries(parsed.byEngine)) {
          if (!rawBucket || typeof rawBucket !== 'object') continue
          const b = rawBucket as Partial<EngineLayoutBucket>
          const spaces: Record<string, DeviceSpaceState> = {}
          if (b.spaces && typeof b.spaces === 'object') {
            for (const [wsId, entry] of Object.entries(b.spaces)) {
              if (wsId.trim()) spaces[wsId] = sanitizeDeviceState(entry)
            }
          }
          const localMeta: Record<string, LocalSpaceMeta> = {}
          if (b.localMeta && typeof b.localMeta === 'object') {
            for (const [wsId, meta] of Object.entries(b.localMeta)) {
              const clean = sanitizeLocalMeta(meta)
              if (wsId.trim() && clean) localMeta[wsId] = clean
            }
          }
          const localOrder = Array.isArray(b.localOrder)
            ? b.localOrder.filter((id): id is string => typeof id === 'string' && id.trim().length > 0)
            : undefined
          byEngine[engId] = {
            activeId: typeof b.activeId === 'string' && b.activeId.trim() ? b.activeId : DEFAULT_WORKSPACE_ID,
            spaces,
            ...(b.migrated ? { migrated: true } : {}),
            ...(localOrder ? { localOrder } : {}),
            ...(Object.keys(localMeta).length > 0 ? { localMeta } : {}),
          }
        }
        return { version: 2, byEngine }
      }
    } catch {
      // Corrupt v2 payload: start fresh.
    }
  }
  return { version: 2, byEngine: {} }
}

function writeLayoutsV2(doc: PersistedLayoutsV2): void {
  if (!PERSIST) return
  safeSetItem(WORKSPACE_LAYOUTS_V2_KEY, JSON.stringify(doc))
}

/** Read-modify-write one engine bucket in `theuth.workspaceLayouts.v2` so concurrent tabs never clobber sibling engines or spaces. */
function updateEngineBucket(engineId: string, mutate: (bucket: EngineLayoutBucket) => void): EngineLayoutBucket {
  const doc = readLayoutsV2()
  const existing = doc.byEngine[engineId]
  const bucket: EngineLayoutBucket = existing
    ? {
        activeId: existing.activeId,
        spaces: { ...existing.spaces },
        ...(existing.migrated ? { migrated: true } : {}),
        ...(existing.localOrder ? { localOrder: [...existing.localOrder] } : {}),
        ...(existing.localMeta ? { localMeta: { ...existing.localMeta } } : {}),
      }
    : { activeId: DEFAULT_WORKSPACE_ID, spaces: {} }
  mutate(bucket)
  doc.byEngine[engineId] = bucket
  writeLayoutsV2(doc)
  return bucket
}

/** Read legacy `theuth.workspaces` records (or fallback `theuth.panes` as Main) without mutating them. */
export function readLegacyWorkspaces(): { activeId: string; records: LegacyWorkspaceRecord[] } {
  const raw = safeGetItem(WORKSPACES_STORAGE_KEY)
  if (raw) {
    try {
      const parsed = JSON.parse(raw) as Partial<PersistedLegacyWorkspaces>
      if (parsed?.version === VERSION && Array.isArray(parsed.workspaces) && parsed.workspaces.length > 0) {
        const seen = new Set<string>()
        const records: LegacyWorkspaceRecord[] = []
        for (const item of parsed.workspaces) {
          if (!item || typeof item !== 'object') continue
          const id = typeof item.id === 'string' && item.id.trim() ? item.id.trim() : safeRandomId()
          if (seen.has(id)) continue
          seen.add(id)
          const name = typeof item.name === 'string' && item.name.trim() ? item.name.trim() : DEFAULT_WORKSPACE_NAME
          const color = normalizeWorkspaceColor(typeof item.color === 'string' ? item.color : undefined)
          const parsedRoute = parseWorkspaceHref(typeof item.route === 'string' ? item.route : undefined)
          const route = parsedRoute.kind === 'route' ? parsedRoute.href : undefined
          const layout = normalizeDoc(item.layout)
          records.push({ id, name, ...(color ? { color } : {}), ...(route ? { route } : {}), layout })
        }
        if (records.length > 0) {
          const activeId =
            typeof parsed.activeId === 'string' && records.some((r) => r.id === parsed.activeId)
              ? parsed.activeId
              : records[0]!.id
          return { activeId, records }
        }
      }
    } catch {
      // Corrupt legacy payload.
    }
  }
  const legacyDoc = parseLegacyLayout()
  if (legacyDoc) {
    return {
      activeId: DEFAULT_WORKSPACE_ID,
      records: [{ id: DEFAULT_WORKSPACE_ID, name: DEFAULT_WORKSPACE_NAME, layout: legacyDoc }],
    }
  }
  return { activeId: DEFAULT_WORKSPACE_ID, records: [] }
}

/** Whether one-time server migration from legacy `theuth.workspaces` has already run for `engineId`. */
export function isEngineMigrated(engineId = engine()): boolean {
  return Boolean(readLayoutsV2().byEngine[engineId]?.migrated)
}

/** Commit the result of one-time legacy migration into `theuth.workspaceLayouts.v2[engineId]`. */
export function commitEngineMigration(
  engineId: string,
  migratedSpaces: Record<string, DeviceSpaceState>,
  activeId?: string,
  supersededIds?: readonly string[],
  remappedIds?: ReadonlyMap<string, string>,
): void {
  updateEngineBucket(engineId, (bucket) => {
    const carriedByTarget = new Map<string, DeviceSpaceState>()
    if (remappedIds) {
      for (const [oldId, newId] of remappedIds) {
        const prev = bucket.spaces[oldId]
        if (prev && !carriedByTarget.has(newId)) carriedByTarget.set(newId, prev)
      }
    }
    if (supersededIds?.length) {
      for (const oldId of supersededIds) {
        if (oldId === DEFAULT_WORKSPACE_ID || Object.hasOwn(migratedSpaces, oldId)) continue
        delete bucket.spaces[oldId]
        if (bucket.localMeta) delete bucket.localMeta[oldId]
        if (bucket.localOrder) bucket.localOrder = bucket.localOrder.filter((id) => id !== oldId)
      }
    }
    for (const [id, entry] of Object.entries(migratedSpaces)) {
      const existing = bucket.spaces[id]
      const carried = carriedByTarget.get(id)
      const layout = existing?.layout ?? carried?.layout ?? entry.layout
      const focused = existing?.focused ?? carried?.focused ?? entry.focused
      const selected = existing?.selected ?? carried?.selected ?? entry.selected
      const route = existing?.route ?? carried?.route ?? entry.route
      const lastProject = existing?.lastProject ?? carried?.lastProject ?? entry.lastProject
      bucket.spaces[id] = {
        layout,
        ...(layout && focused && !isFrame(focused) && layout.views[focused] ? { focused } : {}),
        ...(layout && selected && layout.views[selected] ? { selected } : {}),
        ...(route ? { route } : {}),
        ...(lastProject ? { lastProject } : {}),
      }
    }
    if (activeId) bucket.activeId = activeId
    bucket.migrated = true
  })
  if (engineId === loadedEngineId && activeId) {
    usePanes.setState({ activeWorkspaceId: activeId })
  }
}

function makeMainRecord(state?: DeviceSpaceState, color?: string): WorkspaceRecord {
  const layout = state?.layout ?? null
  const focused = layout && state?.focused && !isFrame(state.focused) && layout.views[state.focused] ? state.focused : undefined
  const selected = layout && state?.selected && layout.views[state.selected] ? state.selected : undefined
  return {
    id: DEFAULT_WORKSPACE_ID,
    name: DEFAULT_WORKSPACE_NAME,
    status: 'active',
    projects: null,
    environments: [],
    ...(color ? { color } : {}),
    layout,
    ...(focused ? { focused } : {}),
    ...(selected ? { selected } : {}),
    ...(state?.route ? { route: state.route } : {}),
    ...(state?.lastProject ? { lastProject: state.lastProject } : {}),
  }
}

function defaultWorkspaceState(layout: LayoutDocument | null = null): { workspaces: WorkspaceRecord[]; activeId: string } {
  return {
    workspaces: [makeMainRecord({ layout })],
    activeId: DEFAULT_WORKSPACE_ID,
  }
}

/** Compare server spaces by `(sort_key, created_ms, id)` matching Rust `workspaces_list` order. */
export function compareServerWorkspaces(
  a: Pick<Workspace, 'id' | 'status' | 'sort_key' | 'created_ms'>,
  b: Pick<Workspace, 'id' | 'status' | 'sort_key' | 'created_ms'>,
): number {
  const aArch = a.status === 'archived' ? 1 : 0
  const bArch = b.status === 'archived' ? 1 : 0
  if (aArch !== bArch) return aArch - bArch
  if (a.sort_key !== b.sort_key) return a.sort_key < b.sort_key ? -1 : 1
  const aMs = a.created_ms ?? 0
  const bMs = b.created_ms ?? 0
  if (aMs !== bMs) return aMs - bMs
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0
}

/** Active spaces in shortcut order: Main (`⌘1`) followed by active custom spaces (`⌘2–9`), skipping archived. */
export function activeSpacesOf(workspaces: readonly WorkspaceRecord[]): WorkspaceRecord[] {
  const main = workspaces.find((w) => w.id === DEFAULT_WORKSPACE_ID)
  const rest = workspaces.filter((w) => w.id !== DEFAULT_WORKSPACE_ID && w.status !== 'archived')
  return main ? [main, ...rest] : rest
}

/** Track which engines have received authoritative server workspace metadata. */
const serverSyncedEngines = new Set<string>()
/** Which engine's bucket is currently loaded into `usePanes`. */
let loadedEngineId: string = engine()

function persistWorkspaces(workspaces: readonly WorkspaceRecord[], activeId: string, engineId = loadedEngineId): void {
  if (!PERSIST) return
  updateEngineBucket(engineId, (bucket) => {
    bucket.activeId = activeId
    for (const w of workspaces) {
      const prev = bucket.spaces[w.id]
      const focused = w.layout && w.focused && !isFrame(w.focused) && w.layout.views[w.focused] ? w.focused : undefined
      const selected = w.layout && w.selected && w.layout.views[w.selected] ? w.selected : undefined
      const nextEntry: DeviceSpaceState = {
        layout: w.layout,
        ...(focused ? { focused } : {}),
        ...(selected ? { selected } : {}),
        ...(w.route ? { route: w.route } : {}),
        ...(w.lastProject !== undefined ? (w.lastProject ? { lastProject: w.lastProject } : {}) : prev?.lastProject ? { lastProject: prev.lastProject } : {}),
      }
      bucket.spaces[w.id] = nextEntry
    }
    bucket.localOrder = workspaces.map((w) => w.id)
    const meta: Record<string, LocalSpaceMeta> = {}
    for (const w of workspaces) {
      meta[w.id] = {
        name: w.name,
        ...(w.color ? { color: w.color } : {}),
        ...(w.icon ? { icon: w.icon } : {}),
        ...(w.status === 'archived' ? { status: 'archived' } : {}),
        ...(w.sort_key ? { sort_key: w.sort_key } : {}),
        ...(Array.isArray(w.projects) ? { projects: w.projects } : {}),
      }
    }
    bucket.localMeta = meta
  })
}

function syncLegacyStorage(layout: LayoutDocument | null): void {
  if (!PERSIST) return
  if (layout && Object.keys(layout.views).length > 0) {
    safeSetItem(STORAGE_KEY, JSON.stringify({ ...layout, version: VERSION }))
  } else {
    safeRemoveItem(STORAGE_KEY)
  }
}

function loadWorkspaces(engineId = engine()): { workspaces: WorkspaceRecord[]; activeId: string } {
  loadedEngineId = engineId
  if (!PERSIST) return defaultWorkspaceState(null)
  const v2 = readLayoutsV2()
  const bucket = v2.byEngine[engineId]
  if (bucket) {
    const orderIds = [
      DEFAULT_WORKSPACE_ID,
      ...(bucket.localOrder ?? []),
      ...Object.keys(bucket.spaces),
    ]
    const seen = new Set<string>()
    const workspaces: WorkspaceRecord[] = []
    // Main is always first.
    const mainMeta = bucket.localMeta?.[DEFAULT_WORKSPACE_ID]
    const mainState = bucket.spaces[DEFAULT_WORKSPACE_ID]
    workspaces.push(makeMainRecord(mainState, normalizeWorkspaceColor(mainMeta?.color)))
    seen.add(DEFAULT_WORKSPACE_ID)

    for (const id of orderIds) {
      if (seen.has(id)) continue
      seen.add(id)
      const meta = bucket.localMeta?.[id]
      const state = bucket.spaces[id]
      if (!meta && !state) continue
      const layout = state?.layout ?? null
      const focused = layout && state?.focused && !isFrame(state.focused) && layout.views[state.focused] ? state.focused : undefined
      const selected = layout && state?.selected && layout.views[state.selected] ? state.selected : undefined
      workspaces.push({
        id,
        name: meta?.name ?? id,
        status: meta?.status ?? 'active',
        ...(meta?.sort_key ? { sort_key: meta.sort_key } : {}),
        ...(meta?.color ? { color: normalizeWorkspaceColor(meta.color) } : {}),
        ...(meta?.icon ? { icon: meta.icon } : {}),
        projects: meta?.projects ?? [],
        environments: [],
        layout,
        ...(focused ? { focused } : {}),
        ...(selected ? { selected } : {}),
        ...(state?.route ? { route: state.route } : {}),
        ...(state?.lastProject ? { lastProject: state.lastProject } : {}),
      })
    }
    const activeId = workspaces.some((w) => w.id === bucket.activeId) ? bucket.activeId : DEFAULT_WORKSPACE_ID
    const activeRec = workspaces.find((w) => w.id === activeId)
    syncLegacyStorage(activeRec?.layout ?? null)
    return { workspaces, activeId }
  }

  // First local boot for this engine: seed local state from legacy `theuth.workspaces` or `theuth.panes`
  // (keeping `migrated` unset until server sync runs its one-time upload / merge-by-name).
  const legacy = readLegacyWorkspaces()
  if (legacy.records.length > 0) {
    const mainLegacy = legacy.records.find((r) => r.id === DEFAULT_WORKSPACE_ID)
    const others = legacy.records.filter((r) => r.id !== DEFAULT_WORKSPACE_ID)
    const workspaces: WorkspaceRecord[] = [
      makeMainRecord(
        mainLegacy ? { layout: mainLegacy.layout, ...(mainLegacy.route ? { route: mainLegacy.route } : {}) } : undefined,
        mainLegacy?.color,
      ),
      ...others.map<WorkspaceRecord>((r) => ({
        id: r.id,
        name: r.name,
        status: 'active',
        ...(r.color ? { color: r.color } : {}),
        projects: [],
        environments: [],
        layout: r.layout,
        ...(r.route ? { route: r.route } : {}),
      })),
    ]
    const activeId = workspaces.some((w) => w.id === legacy.activeId) ? legacy.activeId : DEFAULT_WORKSPACE_ID
    persistWorkspaces(workspaces, activeId, engineId)
    const activeRec = workspaces.find((w) => w.id === activeId)
    syncLegacyStorage(activeRec?.layout ?? null)
    return { workspaces, activeId }
  }

  const fresh = defaultWorkspaceState(null)
  persistWorkspaces(fresh.workspaces, fresh.activeId, engineId)
  syncLegacyStorage(null)
  return fresh
}

/** Next default name for a new space (`Space N`), avoiding collisions with existing names. */
export function nextWorkspaceName(workspaces: readonly Pick<WorkspaceRecord, 'name'>[]): string {
  const taken = new Set(workspaces.map((w) => w.name.trim().toLowerCase()))
  let n = workspaces.length + 1
  while (taken.has(`space ${n}`)) n++
  return `Space ${n}`
}

/** Number of panes in space `record` (uses the live Trellis document when `record` is active and mounted). */
export function workspacePaneCount(
  record: WorkspaceRecord,
  liveWs?: WorkspaceHandle | null,
  activeWorkspaceId?: string,
): number {
  if (liveWs && activeWorkspaceId === record.id) {
    return Object.keys(liveWs.getDocument().views).length
  }
  return record.layout ? Object.keys(record.layout.views).length : 0
}

/** Real (non-draft) chat leaves inside a space document, in layout order. */
export function workspaceChatLeaves(record: WorkspaceRecord): string[] {
  if (!record.layout) return []
  return chatLeaves(order(record.layout)).filter((id) => !isDraft(id))
}

/** Real (non-draft) chat leaves ordered by preference for routing into a space: remembered `focused` first,
 * then active (visible) tabs of docked panels, then remaining chat leaves in layout order. */
export function workspacePreferredChatLeaves(record: WorkspaceRecord): string[] {
  const layout = record.layout
  if (!layout) return []
  const all = chatLeaves(order(layout)).filter((id) => !isDraft(id))
  if (all.length <= 1) return all
  const out: string[] = []
  const push = (id: string | null | undefined) => {
    if (id && !isFrame(id) && !isDraft(id) && layout.views[id] && !out.includes(id)) out.push(id)
  }
  push(record.focused)
  if (record.selected && !isFrame(record.selected)) push(record.selected)
  for (const p of panels(layout.root)) push(p.selected)
  for (const id of all) push(id)
  return out
}

/**
 * Resolve the restored `(focused, selected)` for a space from its persisted record and normalized document.
 * Prefers the space's remembered `focused` / `selected` when still present in `doc.views`, otherwise prefers active
 * (visible) tabs of docked panels before falling back to hidden tabs.
 */
function resolveSpaceFocus(
  record: Pick<WorkspaceRecord, 'focused' | 'selected'> | undefined,
  doc: LayoutDocument | null,
): { focused: string | null; selected: string | null } {
  if (!doc) return { focused: null, selected: null }
  const leaves = order(doc)
  if (leaves.length === 0) return { focused: null, selected: null }
  const activeTabs = panels(doc.root)
    .map((p) => p.selected)
    .filter((id): id is string => Boolean(id && doc.views[id]))
  const activeChats = chatLeaves(activeTabs)
  const allChats = chatLeaves(leaves)

  const savedSelected = record?.selected && doc.views[record.selected] ? record.selected : null
  const savedFocused = record?.focused && !isFrame(record.focused) && doc.views[record.focused] ? record.focused : null

  const focused =
    savedFocused ??
    (savedSelected && !isFrame(savedSelected) ? savedSelected : null) ??
    activeChats.find((l) => !isDraft(l)) ??
    activeChats[0] ??
    allChats.find((l) => !isDraft(l)) ??
    allChats[0] ??
    null

  const selected = savedSelected ?? focused ?? activeTabs[0] ?? leaves[0] ?? null
  return { focused, selected }
}

/** Per-device, per-engine `lastProject` getter (stored in `theuth.workspaceLayouts.v2`). */
export function getSpaceLastProject(workspaceId: string, engineId = engine()): string | null {
  const v2 = readLayoutsV2()
  const val = v2.byEngine[engineId]?.spaces[workspaceId]?.lastProject
  return typeof val === 'string' && val.trim() ? val.trim() : null
}

/** Per-device, per-engine `lastProject` setter (stored in `theuth.workspaceLayouts.v2` + store mirror). */
export function setSpaceLastProject(workspaceId: string, project: string | null, engineId = engine()): void {
  const trimmed = project?.trim() ?? ''
  updateEngineBucket(engineId, (bucket) => {
    const prev = bucket.spaces[workspaceId] ?? { layout: null }
    if (trimmed) {
      bucket.spaces[workspaceId] = { ...prev, lastProject: trimmed }
    } else {
      const next = { ...prev }
      delete next.lastProject
      bucket.spaces[workspaceId] = next
    }
  })
  if (engineId === loadedEngineId) {
    const { workspaces } = usePanes.getState()
    if (workspaces.some((w) => w.id === workspaceId)) {
      usePanes.setState({
        workspaces: workspaces.map((w) => {
          if (w.id !== workspaceId) return w
          if (trimmed) return { ...w, lastProject: trimmed }
          const { lastProject: _removed, ...rest } = w
          return rest
        }),
      })
    }
  }
}

const initialWorkspaces = loadWorkspaces()
/** True while `switchWorkspace` is swapping Trellis's document so `sync` does not double-save mid-transition. */
let switchingWorkspace = false

/** How the view follows a Space switch: by default to the target Space's own view (the registered navigator,
 * `lib/space-route.ts`); `open` runs the caller's own move instead (a link that already names where to go).
 * `ignoreRoute` skips the Space's saved route. */
export type SpaceSwitchOpts = { ignoreRoute?: boolean; open?: () => unknown }

let spaceNavigator: ((record: WorkspaceRecord, opts?: SpaceSwitchOpts) => unknown) | null = null
/** Install (or clear with `null`) how the view moves to a Space's own target after a switch. */
export function setSpaceNavigator(navigator: ((record: WorkspaceRecord, opts?: SpaceSwitchOpts) => unknown) | null): void {
  spaceNavigator = navigator
}

/** Number of Space switches whose view move is still in flight. */
const useSpaceSwitching = create<{ pending: number }>()(() => ({ pending: 0 }))
const bumpSpaceSwitching = (by: 1 | -1) => useSpaceSwitching.setState((s) => ({ pending: s.pending + by }))

/** True from a Space switch until the router has finished moving the view with it: the old route is about to go and
 * must not be read as a link into another Space. */
export function useSpaceSwitchInFlight(): boolean {
  return useSpaceSwitching((s) => s.pending > 0)
}

/** The view half of every Space switch, run synchronously after the Space changed. */
function followSpaceSwitch(record: WorkspaceRecord, opts?: SpaceSwitchOpts): void {
  const navigator = spaceNavigator
  const move = opts?.open ?? (navigator ? () => navigator(record, opts) : null)
  if (!move) return
  bumpSpaceSwitching(1)
  let moved: unknown
  try {
    moved = move()
  } catch (err) {
    bumpSpaceSwitching(-1)
    throw err
  }
  void Promise.resolve(moved).finally(() => bumpSpaceSwitching(-1))
}

type PanesStore = {
  /** The mounted workspace, `null` while none is (a phone, another page, tests that do not tile). */
  ws: WorkspaceHandle | null
  /** Every view, in layout order (left-to-right, top-to-bottom); a view mid-drag included. */
  leaves: string[]
  /** The document's view records: type and params, by leaf. */
  views: Record<string, ViewRecord>
  /** The top-left view: the one that carries the sidebar toggle and the traffic-light inset. */
  first: string | null
  /** A Trellis drag (a pane moved by its header or tab) is in flight. */
  dragging: boolean
  /** Trellis zoom navigation is moving the camera (a pane maximised or restored): the panes' content is CSS-scaled
   * meanwhile, so what cannot scale (a native web view) hides until it settles. */
  zooming: boolean
  /** Pane that window-level actions (hotkeys, `document.title`) address; the route keeps the URL on it. Always a chat
   * (or draft) — never a frame, so no RPC, composer or sidebar highlight ever sees a `tile:`/`web:` id. */
  focused: string | null
  /** The pane the user last picked, of any kind (a press inside it, its tab, a route landing): the one that is lit
   * while the others dim, and the panel a newly opened surface joins as a tab when it is a frame. A stale value (no
   * longer laid out) counts as none. */
  selected: string | null
  /** Tiles closed lately, oldest first (at most `CLOSED_MAX`): Reopen closed tab (⌘⇧T, the panel menu) pops them. */
  closed: ClosedTile[]
  drag: Drag | null
  focus(session: string): void
  select(leaf: string): void
  /** The route landed on `session`: focus its pane (the active tab of its panel, if it was a tab behind another), or
   * show it in the focused chat's pane (taking it over); a selected frame is never replaced: the chat splits left of
   * it. Only frames left: left of all of them. */
  show(session: string): void
  /** Show `session` at `edge` of the pane showing `target` (`center` replaces it, `tab` joins its panel). A pane already
   * showing `session` moves. */
  place(target: string, session: string, edge: Edge): void
  /** New chat where the user is looking: with ≥ 2 chat panes the focused one (fallback: the first) becomes a fresh
   * draft; a focused draft is kept, never stacked. Returns the draft to type into, or `null` for a single pane: go to `/`. */
  fresh(project?: string | null): string | null
  /** Close the pane showing `session`; returns the session the URL should move to, or `null` to stay. */
  close(session: string): string | null
  startDrag(session: string, title: string, x: number, y: number): void
  startPayloadDrag(payload: DragPayload, title: string, x: number, y: number): void
  startDeferredDrag(title: string, x: number, y: number): void
  moveDrag(x: number, y: number): void
  /** Drop (or cancel with `drop = false`); returns the dropped leaf id when a pane (or pending inset drop) took it. */
  endDrag(drop: boolean): string | null
  /** End a deferred-creation drag; returns the drop placement when dropped over a pane or inset, else `null`. */
  endDeferredDrag(drop: boolean): DropPlacement | null
  /** Named workspaces in ⌘1…⌘9 order. */
  workspaces: WorkspaceRecord[]
  /** Currently active workspace id. */
  activeWorkspaceId: string
  /** Create a new EMPTY space (no panes); activates it by default and persists. */
  createWorkspace(
    name?: string,
    opts?: {
      id?: string
      color?: string
      icon?: string
      projects?: string[]
      sort_key?: string
      status?: 'active' | 'archived'
      activate?: boolean
    },
  ): WorkspaceRecord
  /** Save the outgoing workspace's layout, swap to workspace `id` and move the view to it (one step: the router follows
   * through the installed switch handler). Returns the target record or `null` if unknown. */
  switchWorkspace(id: string, opts?: SpaceSwitchOpts): WorkspaceRecord | null
  /** Switch by 0-based index (⌘1 = 0 … ⌘9 = 8). Returns the target record or `null` if out of range. */
  switchWorkspaceByIndex(index: number, opts?: SpaceSwitchOpts): WorkspaceRecord | null
  /** Rename workspace `id`; blank names are rejected. */
  renameWorkspace(id: string, name: string): boolean
  /** Set or clear the optional colour dot on workspace `id`. */
  setWorkspaceColor(id: string, color?: string): boolean
  /** Delete workspace `id`; deleting the last remaining workspace is disallowed (returns `false`). */
  deleteWorkspace(id: string): boolean
  /** Reorder a workspace in the list (updates ⌘1…⌘9 numbering). */
  reorderWorkspace(fromIndex: number, toIndex: number): boolean
  /** Record (or clear, when `href` is `null` or a pane route) the last full-screen route on the active workspace. */
  setActiveWorkspaceRoute(href: string | null): void
}

/** Nested calls into the workspace made by this facade: Trellis's own focus events are not user picks then. */
let internal = 0
function op<T>(fn: () => T): T {
  internal++
  try {
    return fn()
  } finally {
    internal--
  }
}

/** The route's session, remembered for a workspace that mounts after the route landed (`attachWorkspace`). */
let wanted: string | null = null
/** Session that a Space restore (`switchWorkspace` without `opts.open`) or startup hydration just moved the router to:
 * `useRoutedPane` skips calling `show(session)` once for it so a restored active frame tab / selected pane is preserved. */
let restoredRouteSession: string | null = null
/** Moves the URL to a chat the user picked or closed into (`Panes` wires the router). */
let go: ((session: string) => void) | null = null
/** A drag dropped onto the main inset while `ws === null`: flushed as soon as `attachWorkspace` mounts. */
let pendingDrop: { payload: DragPayload; edge: Edge; select?: boolean; preserveFocus?: boolean } | null = null
export const hasPendingDrop = (): boolean => pendingDrop !== null
export function clearPendingDrop(): void {
  pendingDrop = null
}

/** The leaf of the currently active pane, or `null` when no workspace pane is open (`ws === null` or empty space). */
export function activePaneLeaf(): string | null {
  const { ws, selected, focused, leaves } = usePanes.getState()
  if (!ws || leaves.length === 0) return null
  if (selected && leaves.includes(selected)) return selected
  if (focused && leaves.includes(focused)) return focused
  return leaves[0] ?? null
}

/**
 * User sidebar pick: open `payload` (chat, view, or tile) as a NEW TAB in the active pane's panel instead of replacing
 * its content. If that leaf is already open as a tab in that panel (or elsewhere in this workspace), focus/reveal it
 * without duplicating. Returns `null` when no pane is open (`ws === null` or empty space) so callers keep today's
 * navigation behaviour. Never called by agents (chat tabbing remains user-only).
 */
export function openTabInActivePane(payload: DragPayload): string | null {
  const anchor = activePaneLeaf()
  if (!anchor) return null
  const { ws, leaves } = usePanes.getState()
  if (!ws) return null
  restoredRouteSession = null
  const { leaf, spec } = payloadLeafAndSpec(payload)
  const doc = ws.getDocument()
  const activePanel = panelOf(doc.root, anchor)
  if (leaves.includes(leaf)) {
    if (isTile(leaf)) ws.setParams(leaf, { props: spec.params.props })
    op(() => ws.select(leaf))
    touch(leaf)
    if (!activePanel?.views.includes(leaf)) revealView(leaf)
    usePanes.setState((s) => ({
      focused: isFrame(leaf) ? s.focused : leaf,
      selected: leaf,
    }))
    persistActiveWorkspaceFocus()
    return leaf
  }
  placeView(anchor, leaf, 'tab', spec)
  persistActiveWorkspaceFocus()
  return leaf
}

/** Resolve a `DragPayload` into its Trellis leaf id and `ViewSpec`. */
export function payloadLeafAndSpec(payload: DragPayload): { leaf: string; spec: ViewSpec } {
  if (payload.kind === 'chat') {
    const leaf = payload.session
    return { leaf, spec: isWeb(leaf) ? webSpec(leaf) : chatSpec(leaf) }
  }
  if (payload.kind === 'view') {
    const path = normalizeViewPath(payload.path)
    const leaf = tileLeaf(makeTileId('view', '', path))
    const props = { path, ...(payload.title ? { title: payload.title } : {}), ...(payload.endsOnClose ? { endsOnClose: true } : {}) }
    return { leaf, spec: tileSpec('view', '', props) }
  }
  const session = payload.session ?? ''
  const leaf = tileLeaf(makeTileId(payload.tileKind, session, payload.key ?? ''))
  return { leaf, spec: tileSpec(payload.tileKind, session, payload.props) }
}

/** Place any `DragPayload` (chat, standalone view, or standalone tile) at `edge` of `target`. */
export function placePayload(target: string, payload: DragPayload, edge: Edge): boolean {
  const { leaf, spec } = payloadLeafAndSpec(payload)
  const { ws, leaves } = usePanes.getState()
  if (!ws) return false
  if (leaves.includes(leaf) && isTile(leaf)) {
    ws.setParams(leaf, { props: spec.params.props })
  }
  return placeView(target, leaf, edge, spec)
}

/** Place `payload` at `placement` immediately when a workspace is mounted on a concrete target, or queue `pendingDrop`
 * for the next `attachWorkspace` when `ws === null` or `placement.target === INSET_TARGET`. */
export function placeOrQueuePayload(
  payload: DragPayload,
  placement: DropPlacement,
  opts?: { select?: boolean },
): { placed: boolean; leaf: string } {
  const { leaf } = payloadLeafAndSpec(payload)
  const { ws } = usePanes.getState()
  if (!ws || placement.target === INSET_TARGET) {
    pendingDrop = { payload, edge: placement.edge, select: opts?.select }
    return { placed: false, leaf }
  }
  const placed = placePayload(placement.target, payload, placement.edge)
  if (placed && opts?.select) usePanes.getState().select(leaf)
  return { placed, leaf }
}

/** Open a standalone payload (view or tile) in the mounted workspace: reveal if already open, else group as a sibling
 * tab with an existing panel of the same type (`groupView`), else tab onto the selected frame, else split right of
 * the focused/first pane. Selects the leaf unless `opts?.select === false`. Returns `null` when `ws === null`. */
export function openStandalonePayload(payload: DragPayload, opts?: { select?: boolean }): string | null {
  const { ws, leaves, focused, selected } = usePanes.getState()
  if (!ws) return null
  const { leaf, spec } = payloadLeafAndSpec(payload)
  if (leaves.includes(leaf)) {
    if (isTile(leaf)) ws.setParams(leaf, { props: spec.params.props })
    revealView(leaf)
  } else if (!groupView(leaf, spec)) {
    if (selected && isFrame(selected) && leaves.includes(selected)) {
      placeView(selected, leaf, 'tab', spec)
    } else {
      placeView(focused ?? leaves[0] ?? '', leaf, 'right', spec)
    }
  }
  if (opts?.select !== false) usePanes.getState().select(leaf)
  return leaf
}

function panelOf(root: LayoutNode | null | undefined, leaf: string): PanelNode | null {
  if (!root) return null
  if (root.kind === 'panel') return root.views.includes(leaf) ? root : null
  if (root.kind === 'stage') return panelOf(root.child, leaf)
  for (const c of root.children) {
    const p = panelOf(c, leaf)
    if (p) return p
  }
  return null
}
function firstPanel(root: LayoutNode | null | undefined): PanelNode | null {
  if (!root) return null
  if (root.kind === 'panel') return root
  if (root.kind === 'stage') return firstPanel(root.child)
  return firstPanel(root.children[0])
}
/** Every docked panel, in layout order. */
function panels(root: LayoutNode | null | undefined): PanelNode[] {
  if (!root) return []
  if (root.kind === 'panel') return [root]
  if (root.kind === 'stage') return panels(root.child)
  return root.children.flatMap(panels)
}

/** When each view was last used: picked, opened, revealed, or moved by the user (a tab dragged out of its panel). It
 * ranks the panels a new frame may join as a tab (`groupView`). */
const used = new Map<string, number>()
let clock = 0
const touch = (leaf: string): void => void used.set(leaf, ++clock)

/** The panel a new view of `type` joins: of the docked panels holding a view of that type, the one whose views were
 * used last (the first in layout order when none was); `null` when none holds one. */
function groupOf(doc: LayoutDocument, type: string): PanelNode | null {
  let best: PanelNode | null = null
  let rank = -1
  for (const p of panels(doc.root)) {
    if (!p.views.some((v) => doc.views[v]?.type === type)) continue
    const r = Math.max(0, ...p.views.map((v) => used.get(v) ?? 0))
    if (r > rank) {
      best = p
      rank = r
    }
  }
  return best
}
function order(doc: LayoutDocument, extra: readonly string[] = []): string[] {
  const out: string[] = []
  const walk = (n: LayoutNode | undefined) => {
    if (!n) return
    if (n.kind === 'panel') out.push(...n.views)
    else if (n.kind === 'stage') walk(n.child)
    else n.children.forEach(walk)
  }
  walk(doc.root ?? undefined)
  for (const f of doc.floating) out.push(...f.panel.views)
  for (const h of doc.hidden) out.push(...h.panel.views)
  for (const id of extra) if (!out.includes(id)) out.push(id)
  return out
}
const same = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((x, i) => x === b[i])

function nodeOf(root: LayoutNode | null | undefined, id: string): LayoutNode | null {
  if (!root) return null
  if (root.id === id) return root
  if (root.kind === 'panel') return null
  if (root.kind === 'stage') return nodeOf(root.child, id)
  for (const c of root.children) {
    const n = nodeOf(c, id)
    if (n) return n
  }
  return null
}

/** The store follows `doc` (and the views a drag is carrying). While zoom navigation frames a part of the layout
 * (`framed`), that part's top-left view is the one at the window's corner, so it is `first`. */
function mirror(doc: LayoutDocument, carried: readonly string[] = [], dragging = false, framed: string | null = null): void {
  const s = usePanes.getState()
  const leaves = order(doc, carried)
  usePanes.setState({
    leaves: same(s.leaves, leaves) ? s.leaves : leaves,
    views: doc.views,
    first: firstPanel((framed && nodeOf(doc.root, framed)) || doc.root)?.selected ?? null,
    dragging,
  })
}

/** Open `leaf` (not laid out yet) per `spec` at `placement`, unfocused: the caret stays where the user put it. */
function openView(ws: WorkspaceHandle, leaf: string, spec: ViewSpec, placement: Placement): void {
  ws.open(spec.type, { id: leaf, params: spec.params, placement, focus: false })
}

/** `leaf` takes `old`'s place: same panel, same tab position; `old` closes (a tile is remembered in `closed`, as by any
 * close through the workspace). An open `leaf` moves there. */
function replace(ws: WorkspaceHandle, old: string, leaf: string, spec: ViewSpec): void {
  const doc = ws.getDocument()
  const panel = panelOf(doc.root, old)
  if (!panel || old === leaf) return
  const index = panel.views.indexOf(old)
  if (doc.views[leaf]) ws.dock(leaf, { into: panel.id, index })
  else openView(ws, leaf, spec, { into: panel.id, index })
  void ws.close(old, { force: true })
  const { focused, selected } = usePanes.getState()
  usePanes.setState({ focused: focused === old ? null : focused, selected: selected === old ? leaf : selected })
}

/** `leaf` at `edge` of `target`'s panel (`center` takes it over, `tab` joins it as the active tab); beside the whole
 * layout when `target` is not laid out. */
function put(ws: WorkspaceHandle, target: string, leaf: string, edge: Edge, spec: ViewSpec): void {
  const doc = ws.getDocument()
  const panel = panelOf(doc.root, target)
  const open = doc.views[leaf] !== undefined
  if (!panel) {
    if (open) return
    if (doc.root) openView(ws, leaf, spec, { beside: doc.root.id, edge: edge === 'center' || edge === 'tab' ? 'right' : edge })
    else openView(ws, leaf, spec, 'side')
  } else if (edge === 'center') replace(ws, target, leaf, spec)
  else if (edge === 'tab') {
    if (!open) openView(ws, leaf, spec, { into: panel.id })
    else if (!panel.views.includes(leaf)) ws.dock(leaf, { into: panel.id })
    ws.select(leaf)
  } else if (open) ws.dock(leaf, { beside: panel.id, edge })
  else openView(ws, leaf, spec, { beside: panel.id, edge })
}

/** The focused pane `id` closed. When it was a tab, focus moves to the chat its panel (`panel`) shows now: a sibling
 * tab takes its place on screen, so the URL follows it (the return value; a draft has none). Else the URL moves to the
 * first real chat left, or focus stays on the first draft left. A selection on `id` follows focus. */
function refocus(id: string, panel?: string): string | null {
  const { ws, focused, selected, leaves } = usePanes.getState()
  if (focused !== id) return null
  const node = panel && ws ? nodeOf(ws.getDocument().root, panel) : null
  const sibling = node?.kind === 'panel' && node.selected !== id && !isFrame(node.selected) ? node.selected : null
  if (sibling) {
    usePanes.setState({ focused: sibling, selected: selected === id ? sibling : selected })
    return isDraft(sibling) ? null : sibling
  }
  const to = leaves.find((s) => !isDraft(s) && !isFrame(s)) ?? null
  usePanes.setState({ focused: to ?? chatLeaves(leaves)[0] ?? null })
  return to
}

/** Without a workspace: `ids` leave the persisted document (and the mirror). Layout-induced closes (`byLayout`,
 * e.g. `closeAllTiles` on a phone crossing) drop the in-memory mirror without wiping the saved workspace layout. */
function forget(ids: readonly string[], byLayout = false): void {
  const s = usePanes.getState()
  if (!ids.some((id) => s.views[id] || s.leaves.includes(id))) return
  const views = { ...s.views }
  for (const id of ids) delete views[id]
  usePanes.setState({ leaves: s.leaves.filter((l) => !ids.includes(l)), views })
  if (byLayout) return
  editStored((doc) => {
    for (const id of ids) delete doc.views[id]
    return doc
  })
}

/** Tiles closed lately (`closed`) keep at most this many, the oldest dropped first. */
export const CLOSED_MAX = 10
/** A tile closed for good, as Reopen closed tab needs it: how to open it again, and where it sat. */
export type ClosedTile = { leaf: string; spec: ViewSpec; title: string; panelId: string; index: number }
/** Leaves closing without a place in `closed`: a deleted chat's tiles, a draft renamed into its session. */
const unrecorded = new Set<string>()
/** True while the layout itself closes leaves (crossing into the phone layout), not the user: `onPaneClosed` stays
 * quiet. Trellis emits a forced close synchronously, so the flag spans exactly those closes. */
let relayout = false

/** Close `ids` for good: through the workspace when one is mounted, else in the persisted document. A tile closed
 * through the workspace is remembered (`closed`) unless `remember` is false; `byLayout` marks closes the user did not
 * ask for (the layout stopped tiling), which `onPaneClosed` hooks do not see and which do not wipe persisted tiles. */
export function closeLeaves(ids: readonly string[], remember = true, byLayout = false): void {
  trace('panes.closeLeaves', { tiles: ids.map(leafLabel).join(','), byLayout, via: traceVia() })
  const { ws } = usePanes.getState()
  if (!ws) return forget(ids, byLayout)
  if (!remember) for (const id of ids) unrecorded.add(id)
  relayout = byLayout
  try {
    op(() => {
      for (const id of ids) void ws.close(id, { force: true })
    })
  } finally {
    relayout = false
  }
}

/** ⌥⌘W from the native macOS menu (`crates/desktop/src/menu_tile.rs`, which takes the chord before the page's `keydown`
 * sees it): closes the focused pane through Trellis's own `view.close` command, the one its keymap runs elsewhere, so
 * every close hook (`onLeafClosed`: an Open in CLI tile's shell ends) runs as for its ×. Nothing under a dialog or
 * menu, as Trellis's key listener (on the workspace) would not see the key there. Returns whether it ran. */
export function closeFocusedView(): boolean {
  const { ws } = usePanes.getState()
  if (!ws || document.activeElement?.closest('[role="dialog"], [role="alertdialog"], [role="menu"]')) return false
  ws.run('view.close')
  return true
}

/** Remembered closed tiles that satisfy `drop` are forgotten (a deleted chat's). */
export function forgetClosed(drop: (c: ClosedTile) => boolean): void {
  const { closed } = usePanes.getState()
  if (closed.some(drop)) usePanes.setState({ closed: closed.filter((c) => !drop(c)) })
}

/**
 * Reopen closed tile `leaf` (default: the last one closed) where it was: its old panel at its old tab position while
 * that panel is still docked, else right of its chat (else of the focused one). It becomes its panel's active tab and
 * is selected. Returns the leaf, or `null` when there is nothing to reopen or no workspace.
 */
export function reopenClosed(leaf?: string): string | null {
  const { ws, closed, leaves, focused } = usePanes.getState()
  const entry = leaf === undefined ? closed.at(-1) : closed.find((c) => c.leaf === leaf)
  if (!ws || !entry) return null
  usePanes.setState({ closed: closed.filter((c) => c !== entry) })
  if (!leaves.includes(entry.leaf)) {
    const panel = nodeOf(ws.getDocument().root, entry.panelId)
    const owner = typeof entry.spec.params.session === 'string' ? entry.spec.params.session : ''
    const anchor = owner && leaves.includes(owner) ? owner : (focused ?? leaves[0] ?? '')
    op(() => {
      if (panel?.kind === 'panel') openView(ws, entry.leaf, entry.spec, { into: panel.id, index: Math.min(entry.index, panel.views.length) })
      else put(ws, anchor, entry.leaf, 'right', entry.spec)
    })
  }
  revealView(entry.leaf)
  usePanes.getState().select(entry.leaf)
  return entry.leaf
}

/** Relabel leaves in place (`from → to`): a draft becoming its session, its tiles retargeted. Each `to` takes its
 * `from`'s place; a `to` already laid out moves there. Focus and selection follow. */
export function rename(map: Record<string, { leaf: string; spec: ViewSpec }>): void {
  const { ws, focused, selected } = usePanes.getState()
  if (!ws) return
  for (const from of Object.keys(map)) unrecorded.add(from)
  op(() => {
    for (const [from, { leaf, spec }] of Object.entries(map)) replace(ws, from, leaf, spec)
  })
  const after = (id: string | null) => (id && map[id] ? map[id].leaf : id)
  usePanes.setState({ focused: after(focused), selected: after(selected) })
  persistActiveWorkspaceFocus()
}

const initialActiveRecord = initialWorkspaces.workspaces.find((w) => w.id === initialWorkspaces.activeId)
const initialFocus = resolveSpaceFocus(initialActiveRecord, initialActiveRecord?.layout ?? null)
if (initialFocus.focused && initialFocus.selected !== initialFocus.focused) {
  restoredRouteSession = initialFocus.focused
}

export const usePanes = create<PanesStore>()((set, get) => ({
  ws: null,
  leaves: [],
  views: {},
  first: null,
  dragging: false,
  zooming: false,
  focused: initialFocus.focused,
  selected: initialFocus.selected,
  closed: [],
  drag: null,
  focus(session) {
    restoredRouteSession = null
    if (get().focused !== session && !isFrame(session)) {
      set({ focused: session })
      persistActiveWorkspaceFocus()
    }
  },
  select(leaf) {
    restoredRouteSession = null
    touch(leaf)
    if (get().selected !== leaf) {
      set({ selected: leaf })
      persistActiveWorkspaceFocus()
    }
  },
  show(session) {
    restoredRouteSession = null
    wanted = session
    const { ws, leaves, focused, selected } = get()
    if (ws && !leaves.includes(session)) {
      const chats = chatLeaves(leaves)
      const target = focused && chats.includes(focused) ? focused : chats[0]
      op(() => {
        // The picked pane is a frame: the chat splits beside it, never replacing it (a chat pane is taken over).
        if (selected && isFrame(selected) && leaves.includes(selected)) put(ws, selected, session, 'left', chatSpec(session))
        else if (target) replace(ws, target, session, chatSpec(session))
        // Only frames left: the chat goes left of all of them, not into one corner.
        else put(ws, '', session, 'left', chatSpec(session))
      })
    } else if (ws) {
      const panel = panelOf(ws.getDocument().root, session)
      if (panel && panel.selected !== session) op(() => ws.select(session))
    }
    set({ focused: session, selected: session })
    persistActiveWorkspaceFocus()
  },
  place(target, session, edge) {
    placeView(target, session, edge, isWeb(session) ? webSpec(session) : chatSpec(session))
  },
  fresh(project) {
    const { ws, leaves, focused } = get()
    if (!ws) return null
    const all = chatLeaves(leaves)
    const target = focused && all.includes(focused) ? focused : all[0]
    if (target && isDraft(target)) return target
    if (all.length < 2 || !target) return null
    const draft = newDraft(project)
    op(() => replace(ws, target, draft, chatSpec(draft)))
    set({ focused: draft })
    persistActiveWorkspaceFocus()
    return draft
  },
  close(session) {
    restoredRouteSession = null
    const panel = get().ws?.view(session)?.panelId
    closeLeaves([session])
    const to = refocus(session, panel)
    persistActiveWorkspaceFocus()
    return to
  },
  startDrag(session, title, x, y) {
    get().startPayloadDrag({ kind: 'chat', session }, title, x, y)
  },
  startPayloadDrag(payload, title, x, y) {
    document.body.classList.add('select-none')
    const { leaf } = payloadLeafAndSpec(payload)
    set({ drag: { session: leaf, payload, title, x, y, target: null } })
  },
  startDeferredDrag(title, x, y) {
    document.body.classList.add('select-none')
    set({ drag: { session: '', title, x, y, target: null } })
  },
  moveDrag(x, y) {
    const { drag } = get()
    if (drag) set({ drag: { ...drag, x, y, target: targetAt(x, y) } })
  },
  endDrag(drop) {
    document.body.classList.remove('select-none')
    const { drag, ws } = get()
    set({ drag: null })
    if (!drop || !drag?.target) return null
    const payload: DragPayload = drag.payload ?? { kind: 'chat', session: drag.session }
    if (!ws) {
      pendingDrop = { payload, edge: drag.target.edge }
      return drag.session
    }
    if (drag.target.session === INSET_TARGET) {
      placePayload('', payload, drag.target.edge)
      return drag.session
    }
    placePayload(drag.target.session, payload, drag.target.edge)
    return drag.session
  },
  endDeferredDrag(drop) {
    document.body.classList.remove('select-none')
    const { drag } = get()
    set({ drag: null })
    if (!drop || !drag?.target) return null
    return { target: drag.target.session, edge: drag.target.edge }
  },
  workspaces: initialWorkspaces.workspaces,
  activeWorkspaceId: initialWorkspaces.activeId,
  createWorkspace(name, opts) {
    const { workspaces } = get()
    const trimmed = name?.trim() ?? ''
    const color = normalizeWorkspaceColor(opts?.color)
    const icon = opts?.icon?.trim() || undefined
    const record: WorkspaceRecord = {
      id: opts?.id && opts.id !== DEFAULT_WORKSPACE_ID ? opts.id : safeRandomId(),
      name: trimmed || nextWorkspaceName(workspaces),
      status: opts?.status ?? 'active',
      ...(opts?.sort_key ? { sort_key: opts.sort_key } : {}),
      ...(color ? { color } : {}),
      ...(icon ? { icon } : {}),
      projects: opts?.projects ? [...opts.projects] : [],
      environments: [],
      layout: null,
    }
    const next = [...workspaces, record]
    set({ workspaces: next })
    persistWorkspaces(next, get().activeWorkspaceId)
    if (opts?.activate !== false) {
      get().switchWorkspace(record.id)
    }
    return get().workspaces.find((w) => w.id === record.id) ?? record
  },
  switchWorkspace(id, opts) {
    const state = get()
    const target = state.workspaces.find((w) => w.id === id)
    if (!target) return null
    if (id === state.activeWorkspaceId) {
      followSpaceSwitch(target, opts)
      return target
    }

    const { ws } = state
    const outgoingCurrent = state.workspaces.find((w) => w.id === state.activeWorkspaceId)
    const outgoingLayout = ws ? normalizeDoc(ws.getDocument()) : outgoingCurrent?.layout ?? null
    const outgoingFocused = ws
      ? (outgoingLayout && state.focused && !isFrame(state.focused) && outgoingLayout.views[state.focused] ? state.focused : undefined)
      : (outgoingLayout && outgoingCurrent?.focused && !isFrame(outgoingCurrent.focused) && outgoingLayout.views[outgoingCurrent.focused] ? outgoingCurrent.focused : undefined)
    const outgoingSelected = ws
      ? (outgoingLayout && state.selected && outgoingLayout.views[state.selected] ? state.selected : undefined)
      : (outgoingLayout && outgoingCurrent?.selected && outgoingLayout.views[outgoingCurrent.selected] ? outgoingCurrent.selected : undefined)
    const updatedWorkspaces = state.workspaces.map((w) => {
      if (w.id !== state.activeWorkspaceId) return w
      const next: WorkspaceRecord = { ...w, layout: outgoingLayout }
      if (outgoingFocused) next.focused = outgoingFocused
      else delete next.focused
      if (outgoingSelected) next.selected = outgoingSelected
      else delete next.selected
      return next
    })
    const nextRecord = updatedWorkspaces.find((w) => w.id === id)!
    const nextLayout = nextRecord.layout ? normalizeDoc(nextRecord.layout) : null
    const nextDoc = nextLayout ?? emptyDocument()

    wanted = null
    restoredRouteSession = null
    used.clear()
    unrecorded.clear()

    const { focused: nextFocused, selected: nextSelected } = resolveSpaceFocus(nextRecord, nextLayout)
    if (!opts?.open && nextLayout && nextFocused) {
      restoredRouteSession = nextFocused
    }

    switchingWorkspace = true
    try {
      set({
        workspaces: updatedWorkspaces,
        activeWorkspaceId: id,
        closed: [],
        drag: null,
        focused: nextFocused,
        selected: nextSelected,
      })
      persistWorkspaces(updatedWorkspaces, id)
      syncLegacyStorage(nextLayout)
      if (ws) {
        op(() => {
          ws.setDocument(nextDoc, { animate: false })
          if (nextSelected && nextDoc.views[nextSelected]) {
            ws.select(nextSelected)
          }
        })
        mirror(ws.getDocument())
      } else {
        mirror(nextDoc)
      }
      set({ focused: nextFocused, selected: nextSelected })
    } finally {
      switchingWorkspace = false
    }
    followSpaceSwitch(nextRecord, opts)
    return nextRecord
  },
  switchWorkspaceByIndex(index, opts) {
    if (!Number.isInteger(index) || index < 0) return null
    const activeList = activeSpacesOf(get().workspaces)
    const target = activeList[index]
    return target ? get().switchWorkspace(target.id, opts) : null
  },
  renameWorkspace(id, name) {
    if (id === DEFAULT_WORKSPACE_ID) return false
    const trimmed = name.trim()
    if (!trimmed) return false
    const { workspaces, activeWorkspaceId } = get()
    if (!workspaces.some((w) => w.id === id)) return false
    const next = workspaces.map((w) => (w.id === id ? { ...w, name: trimmed } : w))
    set({ workspaces: next })
    persistWorkspaces(next, activeWorkspaceId)
    return true
  },
  setWorkspaceColor(id, color) {
    const { workspaces, activeWorkspaceId } = get()
    if (!workspaces.some((w) => w.id === id)) return false
    const clean = normalizeWorkspaceColor(color)
    const next = workspaces.map((w) => {
      if (w.id !== id) return w
      if (clean) return { ...w, color: clean }
      const { color: _removed, ...rest } = w
      return rest
    })
    set({ workspaces: next })
    persistWorkspaces(next, activeWorkspaceId)
    return true
  },
  deleteWorkspace(id) {
    if (id === DEFAULT_WORKSPACE_ID) return false
    const { workspaces, activeWorkspaceId } = get()
    if (workspaces.length <= 1) return false
    const idx = workspaces.findIndex((w) => w.id === id)
    if (idx < 0) return false
    if (id === activeWorkspaceId) {
      const actives = activeSpacesOf(workspaces).filter((w) => w.id !== id)
      const activeIdx = activeSpacesOf(workspaces).findIndex((w) => w.id === id)
      const fallback = (activeIdx > 0 ? actives[activeIdx - 1] : actives[0]) ?? workspaces.find((w) => w.id === DEFAULT_WORKSPACE_ID) ?? actives[0]
      if (fallback) get().switchWorkspace(fallback.id)
    }
    const latest = get()
    const next = latest.workspaces.filter((w) => w.id !== id)
    set({ workspaces: next })
    updateEngineBucket(loadedEngineId, (bucket) => {
      delete bucket.spaces[id]
      if (bucket.localMeta) delete bucket.localMeta[id]
      if (bucket.localOrder) bucket.localOrder = bucket.localOrder.filter((x) => x !== id)
    })
    persistWorkspaces(next, latest.activeWorkspaceId)
    return true
  },
  reorderWorkspace(fromIndex, toIndex) {
    const { workspaces, activeWorkspaceId } = get()
    if (
      fromIndex <= 0 ||
      toIndex <= 0 ||
      fromIndex >= workspaces.length ||
      toIndex >= workspaces.length ||
      fromIndex === toIndex
    ) {
      return false
    }
    const next = workspaces.slice()
    const [moved] = next.splice(fromIndex, 1)
    next.splice(toIndex, 0, moved!)
    set({ workspaces: next })
    persistWorkspaces(next, activeWorkspaceId)
    return true
  },
  setActiveWorkspaceRoute(href) {
    const { workspaces, activeWorkspaceId } = get()
    const idx = workspaces.findIndex((w) => w.id === activeWorkspaceId)
    if (idx < 0) return
    const current = workspaces[idx]!
    const parsed = href === null ? ({ kind: 'pane' } as const) : parseWorkspaceHref(href)
    if (parsed.kind === 'ignored') return
    const nextRoute = parsed.kind === 'route' ? parsed.href : undefined
    if (current.route === nextRoute) return
    let updated: WorkspaceRecord
    if (nextRoute) {
      updated = { ...current, route: nextRoute }
    } else {
      const { route: _removed, ...rest } = current
      updated = rest
    }
    const next = workspaces.map((w, i) => (i === idx ? updated : w))
    set({ workspaces: next })
    persistWorkspaces(next, activeWorkspaceId)
  },
}))

/**
 * `leaf` (opened per `spec` when new) at `edge` of `target` (`center` replaces it, `tab` joins its panel as the active
 * tab; an open `leaf` moves). A frame never takes focus (205 D5): the URL stays on the chat beside it, and it is
 * selected only when it took over the selected pane or covered it as a tab; a placed chat is focused and selected.
 * `false` without a workspace.
 */
export function placeView(target: string, leaf: string, edge: Edge, spec: ViewSpec): boolean {
  const { ws, selected } = usePanes.getState()
  if (!ws) return false
  restoredRouteSession = null
  if (target === leaf) {
    if (!isFrame(leaf)) {
      usePanes.setState({ focused: leaf })
      persistActiveWorkspaceFocus()
    }
    return true
  }
  const panel = panelOf(ws.getDocument().root, target)
  op(() => put(ws, target, leaf, edge, spec))
  touch(leaf)
  const over = selected !== null && (edge === 'center' ? selected === target : edge === 'tab' && !!panel?.views.includes(selected))
  // `replace` already dropped focus off a taken-over chat; a chat split beside (or tabbed behind) keeps it.
  const kept = usePanes.getState().focused ?? (isFrame(target) || edge === 'center' ? null : target)
  usePanes.setState({ focused: isFrame(leaf) ? kept : leaf, selected: !isFrame(leaf) || over ? leaf : usePanes.getState().selected })
  persistActiveWorkspaceFocus()
  return true
}

/**
 * Frame `leaf` (not laid out yet, opened per `spec`) joins as the active tab the panel that holds a view of its type —
 * of several, the one used last (`groupOf`): agent surfaces of one kind gather in one panel rather than splitting the
 * layout further. A selection in that panel moves to `leaf`, the view showing there now; focus stays. `false` (nothing
 * opened) when no panel holds that type, or without a workspace.
 */
export function groupView(leaf: string, spec: ViewSpec): boolean {
  const { ws, selected } = usePanes.getState()
  if (!ws || !isFrame(leaf)) return false
  const doc = ws.getDocument()
  const panel = doc.views[leaf] ? null : groupOf(doc, spec.type)
  if (!panel) return false
  restoredRouteSession = null
  op(() => {
    openView(ws, leaf, spec, { into: panel.id })
    ws.select(leaf)
  })
  touch(leaf)
  if (selected !== null && panel.views.includes(selected)) {
    usePanes.setState({ selected: leaf })
    persistActiveWorkspaceFocus()
  }
  return true
}

/** Laid-out `leaf` becomes its panel's active tab (a surface reopened on the same key); a selection in that panel
 * moves to it, as in `groupView`. */
export function revealView(leaf: string): void {
  const { ws, selected } = usePanes.getState()
  const panel = ws && panelOf(ws.getDocument().root, leaf)
  if (!ws || !panel) return
  if (panel.selected !== leaf) op(() => ws.select(leaf))
  touch(leaf)
  if (selected !== null && selected !== leaf && panel.views.includes(selected)) {
    usePanes.setState({ selected: leaf })
    persistActiveWorkspaceFocus()
  }
}

/** Runs for every view the user closes for good in the mounted workspace (the one removal point: a tile's ×, a tab's
 * close, ⌥⌘W, a pane closed by a layout op), with Trellis's record of it; never for the workspace unmounting, a
 * workspace switch, a move between panes, nor the layout closing it (`closeLeaves`' `byLayout`). Returning `true` says
 * the view is gone for good: it is not remembered in `closed` (Reopen closed tab would bring back a dead surface). */
type LeafClosedHook = (v: ViewInfo) => boolean | void
const leafClosedHooks = new Set<LeafClosedHook>()
export function onLeafClosed(hook: LeafClosedHook): () => void {
  leafClosedHooks.add(hook)
  return () => void leafClosedHooks.delete(hook)
}

/** `closed` runs when pane `leaf` is closed for good on purpose (its ×, ⌥⌘W, a layout op) in `ws` — never on the
 * workspace unmounting (another page), a workspace switch (`switchWorkspace`), nor the layout closing it
 * (`closeLeaves`' `byLayout`: the phone layout). Returns the unsubscribe. */
export function onPaneClosed(ws: WorkspaceHandle, leaf: string, closed: () => void): () => void {
  return ws.on('close', (v: ViewInfo) => {
    if (v.id === leaf && !relayout && !switchingWorkspace) closed()
  })
}

/** The user picked pane `id` (a press in it, its tab, the keyboard): it is selected; a chat is focused too and, unless
 * a draft, the URL moves to it. */
export function picked(id: string): void {
  const { focused, select, focus } = usePanes.getState()
  trace('panes.activate', { tile: leafLabel(id), via: traceVia(), alreadyFocused: focused === id, frame: isFrame(id) })
  select(id)
  if (focused === id || isFrame(id)) return
  focus(id)
  if (!isDraft(id)) go?.(id)
}

/** Edge bands are this share of the pane's width/height (a split); the rest, and the panel's tab bar, is `tab`. */
const BAND = 0.25

/** The Trellis panel element holding `leaf`, if it is laid out. */
function panelElement(leaf: string): Element | null {
  const { ws } = usePanes.getState()
  const id = ws?.view(leaf)?.panelId
  if (!ws || !id) return null
  return [...ws.element.querySelectorAll<HTMLElement>('[data-trellis-part="panel"]')].find((p) => p.dataset.panel === id) ?? null
}

/** The pane under (`x`, `y`) and the drop edge for that point; `null` off any pane. Over a panel's tab bar (shown while
 * it holds several views) the drop is a tab of that panel. A `tab` target's rect is its whole panel, tab bar included. */
export function targetAt(x: number, y: number): Target | null {
  const hit = document.elementFromPoint(x, y)
  const bar = hit?.closest<HTMLElement>('[data-trellis-part="tabbar"]')
  if (bar?.dataset.panel) {
    const node = nodeOf(usePanes.getState().ws?.getDocument().root, bar.dataset.panel)
    if (node?.kind !== 'panel') return null
    return { session: node.selected, edge: 'tab', rect: (panelElement(node.selected) ?? bar).getBoundingClientRect() }
  }
  const el = hit?.closest<HTMLElement>('[data-pane]')
  const session = el?.dataset.pane
  if (el && session) {
    const rect = el.getBoundingClientRect()
    const fx = (x - rect.left) / rect.width
    const fy = (y - rect.top) / rect.height
    const edge: Edge = fx < BAND ? 'left' : fx > 1 - BAND ? 'right' : fy < BAND ? 'top' : fy > 1 - BAND ? 'bottom' : 'tab'
    return { session, edge, rect: edge === 'tab' ? (panelElement(session)?.getBoundingClientRect() ?? rect) : rect }
  }
  const { ws: liveWs, leaves: liveLeaves } = usePanes.getState()
  if (liveWs === null || liveLeaves.length === 0) {
    const inset = hit?.closest<HTMLElement>('[data-slot="sidebar-inset"], main, .trellis')
    if (inset) {
      const rect = inset.getBoundingClientRect()
      if (rect.width > 0 && rect.height > 0) {
        if (liveWs !== null && liveLeaves.length === 0) {
          return { session: INSET_TARGET, edge: 'center', rect }
        }
        const fx = (x - rect.left) / rect.width
        const fy = (y - rect.top) / rect.height
        const edge: Edge = fx < BAND ? 'left' : fx > 1 - BAND ? 'right' : fy < BAND ? 'top' : fy > 1 - BAND ? 'bottom' : 'tab'
        return { session: INSET_TARGET, edge, rect }
      }
    }
  }
  return null
}

/** The region a drop at `t` would fill, in viewport px. */
export function zone({ edge, rect: r }: Target): { left: number; top: number; width: number; height: number } {
  const w = r.width / 2
  const h = r.height / 2
  switch (edge) {
    case 'left':
      return { left: r.left, top: r.top, width: w, height: r.height }
    case 'right':
      return { left: r.left + w, top: r.top, width: w, height: r.height }
    case 'top':
      return { left: r.left, top: r.top, width: r.width, height: h }
    case 'bottom':
      return { left: r.left, top: r.top + h, width: r.width, height: h }
    case 'center':
    case 'tab':
      return { left: r.left, top: r.top, width: r.width, height: r.height }
  }
}

/** The press being dispatched (cleared once it is done): a Trellis focus it causes inside a pane's content is that
 * pane's own pick (`ViewBody`), which may decline it (a control in a chat while a frame is selected). */
let pressing: Element | null = null

/** How long the camera must stay still before a zoom counts as settled (`zooming`): a few frames. */
const ZOOM_SETTLE_MS = 120

/**
 * `ws` is the layout now: the store follows its document; Trellis focus (a tab, the keyboard) is a user pick; a view
 * closed by Trellis (its tab's ×, ⌥⌘W) moves the URL off it; a web frame closed for good (not popped out) loses its
 * native view. Returns the detach, which flushes the document to storage and keeps the mirror.
 */
export function attachWorkspace(ws: WorkspaceHandle, navigate?: (session: string) => void): () => void {
  go = navigate ?? null
  // Each view's panel: a view the user moved to another one (a tab dragged out, or onto another panel) was just used.
  const homes = new Map<string, string>()
  // Each docked view's tab position and live title, as of the last change: where a closed tile reopens (`closed`).
  const slots = new Map<string, { index: number; title: string }>()
  const sync = () => {
    const snap = ws.getSnapshot()
    mirror(snap.document, snap.views.map((v) => v.id), snap.dragging, snap.framed)
    const index = new Map<string, number>()
    for (const p of panels(snap.document.root)) p.views.forEach((v, i) => index.set(v, i))
    for (const v of snap.views) {
      slots.set(v.id, { index: index.get(v.id) ?? 0, title: v.title })
      const was = homes.get(v.id)
      if (!v.panelId || was === v.panelId) continue
      if (was !== undefined && !internal) touch(v.id)
      homes.set(v.id, v.panelId)
    }
    const { closed } = usePanes.getState()
    if (closed.some((c) => snap.document.views[c.leaf])) usePanes.setState({ closed: closed.filter((c) => !snap.document.views[c.leaf]) })
    if (!switchingWorkspace && !relayout && !snap.dragging) {
      saveActiveWorkspaceLayout(normalizeDoc(snap.document))
    }
  }
  const down = (e: Event) => {
    pressing = e.target instanceof Element ? e.target : null
    setTimeout(() => (pressing = null), 0)
  }
  window.addEventListener('pointerdown', down, true)
  // A tab clicked is a pick even when Trellis's own focus does not move (it already sat on that view while the facade
  // focused another: a sidebar drop, a route), so no `focus` event comes. Trellis's handler on the tab runs first.
  const tabClick = (e: MouseEvent) => {
    const hit = e.target instanceof Element ? e.target : null
    const id = hit?.closest<HTMLElement>('[data-trellis-part="tab"]')?.dataset.view
    if (id) trace('panes.tabClick', { tile: leafLabel(id), onClose: !!hit?.closest('[data-trellis-part="tab-close"]'), known: !!ws.getDocument().views[id] })
    if (!id || hit?.closest('[data-trellis-part="tab-close"]') || !ws.getDocument().views[id]) return
    picked(id)
  }
  ws.element.addEventListener('click', tabClick)
  // The camera reports every frame it moves; it has settled once `ZOOM_SETTLE_MS` pass without one.
  let still = 0
  const settle = () => {
    still = 0
    usePanes.setState({ zooming: false })
  }
  const offs = [
    ws.subscribe(sync),
    ws.on('camera', () => {
      if (!usePanes.getState().zooming) usePanes.setState({ zooming: true })
      window.clearTimeout(still)
      still = window.setTimeout(settle, ZOOM_SETTLE_MS)
    }),
    // Framing a part of the layout moves `first` to its corner.
    ws.on('navigate', sync),
    ws.on('focus', (id) => {
      trace('panes.focus', { tile: id === null ? null : leafLabel(id), internal, pressedInPane: !!pressing?.closest('[data-pane]'), via: traceVia() })
      if (internal || id === null || !ws.getDocument().views[id]) return
      if (pressing?.closest('[data-pane]')) return
      picked(id)
    }),
    // Trellis emits `close` before its change, so `homes` and `slots` still hold where the view sat.
    ws.on('close', (v: ViewInfo) => {
      trace('panes.close', { tile: leafLabel(v.id), via: traceVia(), relayout, switching: switchingWorkspace })
      const panel = homes.get(v.id)
      const slot = slots.get(v.id)
      homes.delete(v.id)
      slots.delete(v.id)
      used.delete(v.id)
      if (switchingWorkspace) return
      if (isWeb(v.id) && !useWebViews.getState().views[webId(v.id)]?.popped) useWebViews.getState().close(webId(v.id))
      let spent = false
      if (!relayout) for (const hook of leafClosedHooks) spent = hook(v) === true || spent
      const remember = !unrecorded.delete(v.id) && !spent
      if (remember && isTile(v.id) && panel && slot) {
        const entry: ClosedTile = { leaf: v.id, spec: { type: v.type, params: v.params }, title: slot.title, panelId: panel, index: slot.index }
        const { closed } = usePanes.getState()
        usePanes.setState({ closed: [...closed.filter((c) => c.leaf !== v.id), entry].slice(-CLOSED_MAX) })
      }
      if (internal) return
      const to = refocus(v.id, panel)
      persistActiveWorkspaceFocus()
      if (to) go?.(to)
    }),
  ]
  usePanes.setState({ ws })
  // If attaching to a persisted layout with no live focus/selection yet (e.g. app restart or remount after resetPanes),
  // restore the space's remembered focused & selected panes before mirroring/syncing.
  const preState = usePanes.getState()
  const initialDoc = normalizeDoc(ws.getDocument())
  if (initialDoc && !wanted) {
    const activeRec = preState.workspaces.find((w) => w.id === preState.activeWorkspaceId)
    const validFocused = preState.focused && !isFrame(preState.focused) && initialDoc.views[preState.focused] ? preState.focused : null
    const validSelected = preState.selected && initialDoc.views[preState.selected] ? preState.selected : null
    const savedSelected = activeRec?.selected && initialDoc.views[activeRec.selected] ? activeRec.selected : null
    if (!validFocused && !validSelected) {
      const restored = resolveSpaceFocus(activeRec, initialDoc)
      usePanes.setState({ focused: restored.focused, selected: restored.selected })
      if (restored.selected && initialDoc.views[restored.selected]) {
        op(() => ws.select(restored.selected!))
      }
    } else if (!validSelected && savedSelected) {
      usePanes.setState({ selected: savedSelected })
      op(() => ws.select(savedSelected))
    } else if (validSelected) {
      op(() => ws.select(validSelected))
    }
  }
  sync()
  if (wanted) usePanes.getState().show(wanted)
  if (pendingDrop) {
    const { payload, edge, select, preserveFocus } = pendingDrop
    pendingDrop = null
    const { focused, selected, leaves } = usePanes.getState()
    const anchor = focused ?? leaves[0] ?? ''
    if (placePayload(anchor, payload, edge)) {
      const { leaf } = payloadLeafAndSpec(payload)
      if (preserveFocus) {
        const after = usePanes.getState()
        const nextFocused = focused && after.leaves.includes(focused) ? focused : after.focused
        const nextSelected = select ? leaf : (selected === null || after.leaves.includes(selected) ? selected : after.selected)
        usePanes.setState({ focused: nextFocused, selected: nextSelected })
      } else if (select) {
        usePanes.getState().select(leaf)
      }
    }
  }
  return () => {
    for (const off of offs) off()
    window.clearTimeout(still)
    window.removeEventListener('pointerdown', down, true)
    ws.element.removeEventListener('click', tabClick)
    if (usePanes.getState().ws !== ws) return
    wanted = null
    try {
      const doc = ws.getDocument()
      mirror(doc)
      const normalized = normalizeDoc(doc)
      if (PERSIST) {
        syncLegacyStorage(normalized)
        saveActiveWorkspaceLayout(normalized)
      }
    } catch {
      // Storage full or unavailable: Trellis's own debounced save is all there is.
    }
    usePanes.setState({ ws: null, dragging: false, zooming: false })
  }
}

/** Normalized saved layout of the active workspace, or `null` when empty. */
export function activeWorkspaceLayout(): LayoutDocument | null {
  const { workspaces, activeWorkspaceId } = usePanes.getState()
  const active = workspaces.find((w) => w.id === activeWorkspaceId)
  return active ? normalizeDoc(active.layout) : null
}

/** Write the active workspace's saved layout into Trellis's `STORAGE_KEY` (`theuth.panes`) before mount. */
export function syncActiveWorkspaceStorage(): void {
  syncLegacyStorage(activeWorkspaceLayout())
}

/** Save `layout` (plus valid live `focused`/`selected`) onto the active space in store + `theuth.workspaceLayouts.v2`. */
function saveActiveWorkspaceLayout(layout: LayoutDocument | null, engineId = loadedEngineId): void {
  const { workspaces, activeWorkspaceId, focused, selected } = usePanes.getState()
  const idx = workspaces.findIndex((w) => w.id === activeWorkspaceId)
  if (idx < 0) return
  const current = workspaces[idx]!
  const nextFocused = layout
    ? (focused && !isFrame(focused) && layout.views[focused]
        ? focused
        : !focused && !selected && current.focused && !isFrame(current.focused) && layout.views[current.focused]
          ? current.focused
          : undefined)
    : undefined
  const nextSelected = layout
    ? (selected && layout.views[selected]
        ? selected
        : !focused && !selected && current.selected && layout.views[current.selected]
          ? current.selected
          : undefined)
    : undefined
  const updated: WorkspaceRecord = { ...current, layout }
  if (nextFocused) updated.focused = nextFocused
  else delete updated.focused
  if (nextSelected) updated.selected = nextSelected
  else delete updated.selected
  const next = workspaces.map((w, i) => (i === idx ? updated : w))
  usePanes.setState({ workspaces: next })
  persistWorkspaces(next, activeWorkspaceId, engineId)
}

/** Persist the active workspace's current `focused` and `selected` leaves when they changed without a document mutation. */
function persistActiveWorkspaceFocus(engineId = loadedEngineId): void {
  if (switchingWorkspace || relayout) return
  const { ws, workspaces, activeWorkspaceId, focused, selected } = usePanes.getState()
  if (!ws) return
  const idx = workspaces.findIndex((w) => w.id === activeWorkspaceId)
  if (idx < 0) return
  const current = workspaces[idx]!
  const doc = normalizeDoc(ws.getDocument())
  const nextFocused = doc && focused && !isFrame(focused) && doc.views[focused] ? focused : undefined
  const nextSelected = doc && selected && doc.views[selected] ? selected : undefined
  if (current.focused === nextFocused && current.selected === nextSelected) return
  const updated: WorkspaceRecord = { ...current, layout: doc }
  if (nextFocused) updated.focused = nextFocused
  else delete updated.focused
  if (nextSelected) updated.selected = nextSelected
  else delete updated.selected
  const next = workspaces.map((w, i) => (i === idx ? updated : w))
  usePanes.setState({ workspaces: next })
  persistWorkspaces(next, activeWorkspaceId, engineId)
}

/** Reload spaces for `engineId` (default: active engine) from `theuth.workspaceLayouts.v2` (seeding from legacy keys when absent). */
export function hydrateWorkspaces(engineId?: string): { workspaces: WorkspaceRecord[]; activeId: string } {
  const targetEngine = engineId ?? engine()
  serverSyncedEngines.delete(targetEngine)
  const loaded = loadWorkspaces(targetEngine)
  const active = loaded.workspaces.find((w) => w.id === loaded.activeId)
  const doc = active?.layout ?? null
  const { focused, selected } = resolveSpaceFocus(active, doc)
  restoredRouteSession = focused && selected !== focused ? focused : null
  syncLegacyStorage(doc)
  usePanes.setState({ workspaces: loaded.workspaces, activeWorkspaceId: loaded.activeId, focused, selected })
  if (usePanes.getState().ws === null) {
    if (doc) mirror(doc)
    else usePanes.setState({ leaves: [], views: {}, first: null })
  }
  return loaded
}

/** The engine was switched or the app forgot its panes: nothing focused, nothing selected, no drag. */
export function resetPanes(): void {
  wanted = null
  restoredRouteSession = null
  pendingDrop = null
  used.clear()
  unrecorded.clear()
  const { ws } = usePanes.getState()
  usePanes.setState({
    focused: null,
    selected: null,
    closed: [],
    drag: null,
    ...(ws === null ? { leaves: [], views: {}, first: null } : {}),
  })
  const nextEngine = engine()
  if (nextEngine !== loadedEngineId) {
    hydrateWorkspaces(nextEngine)
  }
}

/** `fn` applied to the persisted document of the active space; a garbled one is removed. */
function editStored(fn: (doc: LayoutDocument) => LayoutDocument, engineId = loadedEngineId): void {
  if (!PERSIST || relayout) return
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return
    const parsed = JSON.parse(raw) as LayoutDocument
    if (parsed?.schema !== 1 || parsed.version !== VERSION) throw new Error('stale panes document')
    const next = sanitize(fn(sanitize(parsed)))
    // Nothing left: the workspace starts from its default (the route's chat), not from an empty layout.
    const normalized = Object.keys(next.views).length === 0 ? null : next
    syncLegacyStorage(normalized)
    saveActiveWorkspaceLayout(normalized, engineId)
  } catch {
    try {
      localStorage.removeItem(STORAGE_KEY)
    } catch {
      // No storage: nothing persisted either.
    }
  }
}

/**
 * Before a workspace mounts on the persisted layout: views of another engine, web frames whose page this window no
 * longer holds (a restart), and — once the engine's session list is known (`sessions`) — chats and frames of sessions
 * that no longer exist are dropped (a draft's and `keep`'s are kept). Operates strictly on `o.engine`'s bucket in
 * `theuth.workspaceLayouts.v2` so switching engines never wipes another engine's saved layout (233 §9.2).
 */
export function prepareStored(o: {
  engine: string
  sessions: ReadonlySet<string> | null
  types: ReadonlySet<string>
  keep?: string | null
}): void {
  if (!PERSIST || relayout) return
  if (loadedEngineId !== o.engine) {
    hydrateWorkspaces(o.engine)
  }
  const rawLegacy = safeGetItem(STORAGE_KEY)
  if (rawLegacy !== null && parseLegacyLayout() === null) {
    // T-768: a restore that fails says why rather than leave the space silently reset.
    console.warn('panes.restore: the stored layout is unreadable (garbled, another version, or empty); the space starts empty')
    trace('panes.restoreReset', { reason: 'unreadable' })
    syncLegacyStorage(null)
    saveActiveWorkspaceLayout(null, o.engine)
    return
  }
  const { workspaces, activeWorkspaceId } = usePanes.getState()
  const activeRec = workspaces.find((w) => w.id === activeWorkspaceId)
  let sourceDoc: LayoutDocument | null = activeRec ? normalizeDoc(activeRec.layout) : null
  if (!sourceDoc) {
    const legacy = parseLegacyLayout()
    if (legacy && Object.values(legacy.views).some((r) => r.params?.engine === o.engine)) {
      sourceDoc = legacy
    }
  }
  if (!sourceDoc) {
    syncLegacyStorage(null)
    return
  }
  const cloned = sanitize(structuredClone(sourceDoc))
  for (const [id, record] of Object.entries(cloned.views)) {
    const owner = ownerOf(id, record)
    const standalone = isTile(id) && owner === ''
    const kept = Boolean(o.keep) && owner === o.keep
    const reason =
      record.params?.engine !== o.engine
        ? 'another engine'
        : !o.types.has(record.type)
          ? `unknown view type ${record.type}`
          : isWeb(id) && !useWebViews.getState().views[webId(id)]
            ? 'this window no longer holds its page'
            : !standalone && !kept && o.sessions !== null && !isDraft(owner) && !o.sessions.has(owner)
              ? 'its session is gone'
              : null
    if (reason === null) continue
    // T-768: a pane dropped from the restored layout is logged with why, never silently.
    console.warn('panes.restore: dropped', leafLabel(id), reason)
    trace('panes.restoreDrop', { tile: leafLabel(id), reason })
    delete cloned.views[id]
  }
  const next = sanitize(cloned)
  const normalized = Object.keys(next.views).length === 0 ? null : next
  syncLegacyStorage(normalized)
  saveActiveWorkspaceLayout(normalized, o.engine)
}

/**
 * Prune a deleted session and all its dependent tiles/frames from EVERY space's stored layout for `engineId`,
 * not only the currently mounted space (233 §9.2).
 */
export function pruneSessionFromAllWorkspaces(sessionId: string, engineId = loadedEngineId): void {
  if (!sessionId) return
  const pruneDoc = (doc: LayoutDocument | null): { next: LayoutDocument | null; changed: boolean } => {
    if (!doc) return { next: null, changed: false }
    let changed = false
    const cloned = sanitize(structuredClone(doc))
    for (const [id, record] of Object.entries(cloned.views)) {
      if (ownerOf(id, record) === sessionId) {
        delete cloned.views[id]
        changed = true
      }
    }
    if (!changed) return { next: doc, changed: false }
    const cleaned = sanitize(cloned)
    return { next: Object.keys(cleaned.views).length > 0 ? cleaned : null, changed: true }
  }

  forgetClosed((c) => c.leaf === sessionId || c.spec.params.session === sessionId)

  if (PERSIST) {
    updateEngineBucket(engineId, (bucket) => {
      for (const [wsId, entry] of Object.entries(bucket.spaces)) {
        const res = pruneDoc(entry.layout)
        if (res.changed) {
          const nextEntry: DeviceSpaceState = { ...entry, layout: res.next }
          if (!res.next || !entry.focused || !res.next.views[entry.focused]) delete nextEntry.focused
          if (!res.next || !entry.selected || !res.next.views[entry.selected]) delete nextEntry.selected
          bucket.spaces[wsId] = nextEntry
        }
      }
    })
  }

  if (engineId === loadedEngineId) {
    const state = usePanes.getState()
    let anyChanged = false
    const nextWorkspaces = state.workspaces.map((w) => {
      const res = pruneDoc(w.layout)
      if (!res.changed) return w
      anyChanged = true
      const next: WorkspaceRecord = { ...w, layout: res.next }
      if (!res.next || !w.focused || !res.next.views[w.focused]) delete next.focused
      if (!res.next || !w.selected || !res.next.views[w.selected]) delete next.selected
      return next
    })
    if (anyChanged) {
      usePanes.setState({ workspaces: nextWorkspaces })
      if (!state.ws) {
        const activeRec = nextWorkspaces.find((w) => w.id === state.activeWorkspaceId)
        syncLegacyStorage(activeRec?.layout ?? null)
        if (activeRec?.layout) mirror(activeRec.layout)
        else usePanes.setState({ leaves: [], views: {}, first: null })
      }
    }
  }
}

export type ServerSyncOutcome = {
  remoteDeleted?: { id: string; name: string }
  remoteArchived?: { id: string; name: string }
}

function serverRowToRecord(row: Workspace, device: DeviceSpaceState | undefined): WorkspaceRecord {
  const color = normalizeWorkspaceColor(row.color)
  const icon = row.icon?.trim() || undefined
  const layout = device?.layout ?? null
  const focused = layout && device?.focused && !isFrame(device.focused) && layout.views[device.focused] ? device.focused : undefined
  const selected = layout && device?.selected && layout.views[device.selected] ? device.selected : undefined
  return {
    id: row.id,
    name: row.name,
    status: row.status === 'archived' ? 'archived' : 'active',
    sort_key: row.sort_key,
    ...(color ? { color } : {}),
    ...(icon ? { icon } : {}),
    created_ms: row.created_ms,
    projects: [...row.projects],
    environments: row.environments.map((e) => ({ env: e.env, mode: e.mode })),
    layout,
    ...(focused ? { focused } : {}),
    ...(selected ? { selected } : {}),
    ...(device?.route ? { route: device.route } : {}),
    ...(device?.lastProject ? { lastProject: device.lastProject } : {}),
  }
}

/** Merge live `draft:*` leaves from a remotely deleted Space into Main's layout so unsent drafts are never lost. */
function carryDraftsIntoLayout(
  base: LayoutDocument | null,
  drafts: readonly [string, ViewRecord][],
): LayoutDocument | null {
  if (drafts.length === 0) return base
  const doc: LayoutDocument = base ? sanitize(structuredClone(base)) : emptyDocument()
  const toAdd = drafts.filter(([id]) => !doc.views[id])
  if (toAdd.length === 0) return normalizeDoc(doc)
  for (const [id, rec] of toAdd) {
    doc.views[id] = rec
  }
  const draftPanels: PanelNode[] = toAdd.map(([id], idx) => ({
    kind: 'panel',
    id: `carried-draft-panel-${idx}-${id}`,
    views: [id],
    selected: id,
  }))
  if (doc.root) {
    const children: LayoutNode[] = [doc.root, ...draftPanels]
    const share = 1 / children.length
    doc.root = {
      kind: 'split',
      id: `carried-draft-split-${Date.now()}`,
      axis: 'x',
      weights: children.map(() => share),
      children,
    }
  } else if (draftPanels.length === 1) {
    doc.root = draftPanels[0]!
  } else {
    const share = 1 / draftPanels.length
    doc.root = {
      kind: 'split',
      id: `carried-draft-split-${Date.now()}`,
      axis: 'x',
      weights: draftPanels.map(() => share),
      children: draftPanels,
    }
  }
  return normalizeDoc(doc)
}

/**
 * Reconcile authoritative server `Workspace[]` rows into `usePanes` for `engineId`, preserving per-device layouts,
 * routes, and `lastProject` from `theuth.workspaceLayouts.v2`. Reports remote delete or remote archive of the active space.
 */
export function applyServerWorkspaces(engineId: string, rows: readonly Workspace[]): ServerSyncOutcome {
  serverSyncedEngines.add(engineId)
  if (engineId !== loadedEngineId) return {}

  const state = usePanes.getState()
  const v2 = readLayoutsV2()
  const bucket = v2.byEngine[engineId]
  const liveLayout = state.ws ? normalizeDoc(state.ws.getDocument()) : undefined
  const prevById = new Map(state.workspaces.map((w) => [w.id, w]))

  const deviceFor = (id: string): DeviceSpaceState => {
    const stored = bucket?.spaces[id]
    const prev = prevById.get(id)
    const isLive = id === state.activeWorkspaceId && liveLayout !== undefined
    const layout = isLive
      ? liveLayout
      : (stored?.layout ?? prev?.layout ?? null)
    const rawFocused = isLive ? (state.focused ?? undefined) : (stored?.focused ?? prev?.focused)
    const rawSelected = isLive ? (state.selected ?? undefined) : (stored?.selected ?? prev?.selected)
    const focused = layout && rawFocused && !isFrame(rawFocused) && layout.views[rawFocused] ? rawFocused : undefined
    const selected = layout && rawSelected && layout.views[rawSelected] ? rawSelected : undefined
    const route = stored?.route ?? prev?.route
    const lastProject = stored?.lastProject ?? prev?.lastProject
    return {
      layout,
      ...(focused ? { focused } : {}),
      ...(selected ? { selected } : {}),
      ...(route ? { route } : {}),
      ...(lastProject ? { lastProject } : {}),
    }
  }

  const prevMain = prevById.get(DEFAULT_WORKSPACE_ID)
  const mainRec = makeMainRecord(deviceFor(DEFAULT_WORKSPACE_ID), prevMain?.color)
  const sorted = [...rows].filter((r) => r.id !== DEFAULT_WORKSPACE_ID).sort(compareServerWorkspaces)
  const nextWorkspaces: WorkspaceRecord[] = [
    mainRec,
    ...sorted.map((r) => serverRowToRecord(r, deviceFor(r.id))),
  ]

  const prevActiveId = state.activeWorkspaceId
  const prevActive = prevById.get(prevActiveId)
  const nextActive = nextWorkspaces.find((w) => w.id === prevActiveId)

  if (prevActiveId !== DEFAULT_WORKSPACE_ID && !nextActive) {
    // Active space was deleted remotely: carry over any live `draft:*` leaves into Main's layout
    // before replacing the live document (233 §9.3, M7).
    const outgoingDoc = liveLayout ?? prevActive?.layout ?? null
    const liveDrafts: Array<[string, ViewRecord]> = []
    if (outgoingDoc) {
      for (const id of order(outgoingDoc)) {
        const rec = outgoingDoc.views[id]
        if (isDraft(id) && rec) liveDrafts.push([id, structuredClone(rec)])
      }
    }
    const baseMainLayout = mainRec.layout ? normalizeDoc(mainRec.layout) : null
    const nextMainLayout = carryDraftsIntoLayout(baseMainLayout, liveDrafts)
    if (nextMainLayout !== baseMainLayout) {
      nextWorkspaces[0] = { ...mainRec, layout: nextMainLayout }
    }
    const nextDoc = nextMainLayout ?? emptyDocument()
    const { focused: nextFocused, selected: nextSelected } = resolveSpaceFocus(nextWorkspaces[0], nextMainLayout)
    wanted = null
    restoredRouteSession = nextMainLayout && nextFocused ? nextFocused : null
    used.clear()
    unrecorded.clear()
    switchingWorkspace = true
    try {
      usePanes.setState({
        workspaces: nextWorkspaces,
        activeWorkspaceId: DEFAULT_WORKSPACE_ID,
        closed: [],
        drag: null,
        focused: nextFocused,
        selected: nextSelected,
      })
      persistWorkspaces(nextWorkspaces, DEFAULT_WORKSPACE_ID, engineId)
      syncLegacyStorage(nextMainLayout)
      if (state.ws) {
        op(() => {
          state.ws!.setDocument(nextDoc, { animate: false })
          if (nextSelected && nextDoc.views[nextSelected]) {
            state.ws!.select(nextSelected)
          }
        })
        mirror(state.ws.getDocument())
      } else {
        mirror(nextDoc)
      }
      usePanes.setState({ focused: nextFocused, selected: nextSelected })
    } finally {
      switchingWorkspace = false
    }
    followSpaceSwitch(nextWorkspaces[0]!)
    return { remoteDeleted: { id: prevActiveId, name: prevActive?.name ?? 'Space' } }
  }

  usePanes.setState({ workspaces: nextWorkspaces })
  persistWorkspaces(nextWorkspaces, prevActiveId, engineId)

  if (
    prevActiveId !== DEFAULT_WORKSPACE_ID &&
    nextActive &&
    nextActive.status === 'archived' &&
    prevActive?.status !== 'archived'
  ) {
    return { remoteArchived: { id: prevActiveId, name: nextActive.name } }
  }

  return {}
}

/** Upsert a single server-returned `Workspace` row into `usePanes` immediately after an RPC mutation. */
export function upsertServerWorkspace(engineId: string, row: Workspace): WorkspaceRecord {
  serverSyncedEngines.add(engineId)
  const state = usePanes.getState()
  const existing = state.workspaces.find((w) => w.id === row.id)
  const storedSpace = readLayoutsV2().byEngine[engineId]?.spaces[row.id]
  const device: DeviceSpaceState = {
    layout: existing?.layout ?? storedSpace?.layout ?? null,
    ...(existing?.focused ?? storedSpace?.focused ? { focused: existing?.focused ?? storedSpace?.focused } : {}),
    ...(existing?.selected ?? storedSpace?.selected ? { selected: existing?.selected ?? storedSpace?.selected } : {}),
    ...(existing?.route ? { route: existing.route } : {}),
    ...(existing?.lastProject ? { lastProject: existing.lastProject } : {}),
  }
  const rec = serverRowToRecord(row, device)
  if (engineId !== loadedEngineId) return rec

  const main = state.workspaces.find((w) => w.id === DEFAULT_WORKSPACE_ID) ?? makeMainRecord()
  const others = state.workspaces
    .filter((w) => w.id !== DEFAULT_WORKSPACE_ID && w.id !== row.id)
    .concat(rec)
    .sort((a, b) =>
      compareServerWorkspaces(
        { id: a.id, status: a.status ?? 'active', sort_key: a.sort_key ?? '', created_ms: a.created_ms ?? null },
        { id: b.id, status: b.status ?? 'active', sort_key: b.sort_key ?? '', created_ms: b.created_ms ?? null },
      ),
    )
  const nextWorkspaces = [main, ...others]
  usePanes.setState({ workspaces: nextWorkspaces })
  persistWorkspaces(nextWorkspaces, state.activeWorkspaceId, engineId)
  return rec
}

/** Handle cross-tab `localStorage` updates to `theuth.workspaceLayouts.v2` so two tabs never clobber each other. */
export function handleWorkspacesStorageEvent(e: Pick<StorageEvent, 'key' | 'newValue'>): void {
  if (!PERSIST || e.key !== WORKSPACE_LAYOUTS_V2_KEY || !e.newValue) return
  const v2 = readLayoutsV2(e.newValue)
  const bucket = v2.byEngine[loadedEngineId]
  if (!bucket) return
  const state = usePanes.getState()
  const nextWorkspaces = state.workspaces.map((w) => {
    const incoming = bucket.spaces[w.id]
    if (!incoming) return w
    // Never overwrite the live mounted active workspace's layout mid-session from another tab.
    const keepLive = w.id === state.activeWorkspaceId && state.ws !== null
    const layout = keepLive ? w.layout : incoming.layout
    const focused = keepLive ? w.focused : incoming.focused
    const selected = keepLive ? w.selected : incoming.selected
    const updated: WorkspaceRecord = {
      ...w,
      layout,
      ...(focused ? { focused } : {}),
      ...(selected ? { selected } : {}),
      ...(incoming.route ? { route: incoming.route } : {}),
      ...(incoming.lastProject ? { lastProject: incoming.lastProject } : {}),
    }
    if (!focused) delete updated.focused
    if (!selected) delete updated.selected
    if (!incoming.route) delete updated.route
    if (!incoming.lastProject) delete updated.lastProject
    return updated
  })
  usePanes.setState({ workspaces: nextWorkspaces })
}

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('storage', handleWorkspacesStorageEvent)
}

/**
 * 205 D5: web frame `id` opens as a tab of the panel holding the other web frames (`groupView`), else to the right of
 * `session`'s pane. An open frame is left where it is and becomes its panel's active tab. `false` when `session` has no
 * pane here: the frame then waits for its card.
 */
export function placeWeb(session: string, id: string): boolean {
  const { leaves } = usePanes.getState()
  const leaf = webLeaf(id)
  if (leaves.includes(leaf)) {
    revealView(leaf)
    return true
  }
  if (!leaves.includes(session)) return false
  return groupView(leaf, webSpec(leaf)) || placeView(session, leaf, 'right', webSpec(leaf))
}

/** Place an OAuth sign-in web tile beside the focused pane (or the first pane) when a workspace is mounted. */
export function placeOauthWeb(id: string): boolean {
  const { ws, leaves, focused } = usePanes.getState()
  if (ws === null) return false
  const leaf = webLeaf(id)
  if (leaves.includes(leaf)) {
    revealView(leaf)
    return true
  }
  const anchor = (focused !== null && leaves.includes(focused) ? focused : leaves[0]) ?? null
  if (anchor === null) return false
  return groupView(leaf, webSpec(leaf)) || placeView(anchor, leaf, 'right', webSpec(leaf))
}

/** Close web frame `id` for good: its tile, its store entry and its native web view. */
export function closeWeb(id: string): void {
  usePanes.getState().close(webLeaf(id))
  useWebViews.getState().close(id)
}

/**
 * 205 D6: frame `view.id` moves into its own window (or focuses the one that holds it). Only once the window opened is
 * the frame recorded (created first when the store lost it, e.g. after a restart) as popped and its tile closed; a
 * rejection leaves everything as it was.
 */
export async function popOutWeb(view: Pick<WebView, 'id' | 'session' | 'url' | 'title'>): Promise<void> {
  await openPopout({ kind: 'web', id: view.id, url: view.url, title: view.title })
  const store = useWebViews.getState()
  if (!store.views[view.id]) store.open(view)
  store.patch(view.id, { popped: true })
  usePanes.getState().close(webLeaf(view.id))
}

/** The route's chat is shown: on a URL change, and again when the layout is left holding only frames (or nothing)
 * while the URL stayed (the chat closed beside a web tile, so a sidebar click on that same URL changes nothing else). */
export function useRoutedPane(session: string): void {
  const stranded = usePanes((s) => s.ws !== null && s.leaves.every((l) => isFrame(l)))
  useEffect(() => {
    if (usePeek.getState().peek) return
    if (restoredRouteSession === session) {
      restoredRouteSession = null
      const { ws, leaves } = usePanes.getState()
      const hasSession = ws ? leaves.includes(session) : Boolean(activeWorkspaceLayout()?.views[session])
      if (hasSession) return
    }
    usePanes.getState().show(session)
  }, [session])
  useEffect(() => {
    if (!stranded || usePeek.getState().peek) return
    const { leaves, activeWorkspaceId } = usePanes.getState()
    // Only re-show when this workspace previously held the routed session (closing the last chat beside a web tile),
    // never right after switching to an empty or view-only workspace while navigating to `/workspace`.
    if (wanted === session && !leaves.includes(session) && activeWorkspaceId) {
      usePanes.getState().show(session)
    }
  }, [stranded, session])
}

/** Agent layout control wire types (matching `/tmp/universal-panes-contract.md` and `crates/artifact/src/layout.rs`). */
export type PaneEdge = Edge
export type PanePlacement = 'beside' | 'left' | 'right' | 'top' | 'bottom' | 'tab' | 'replace'
export type LayoutOp =
  | { op: 'list' }
  | { op: 'open_view'; path: string; title?: string; placement?: PanePlacement; target?: string; focus?: boolean }
  | { op: 'close'; pane: string }
  | { op: 'focus'; pane: string }
  | { op: 'move'; pane: string; target: string; edge: PaneEdge }
  | { op: 'resize'; pane: string; share: number }

export type LayoutCommandAnswer =
  | { kind: 'done'; result: unknown }
  | { kind: 'failed'; reason: string }

export type SerializedPane = {
  id: string
  kind: string
  title: string
  path?: string
  session: string
  panel_id: string | null
  active_in_panel: boolean
  tab_index: number
}

export type SerializedLayout = {
  active_route: string
  workspace_mounted: boolean
  focused: string | null
  selected: string | null
  panes: SerializedPane[]
  tree: LayoutNode | null
  available_views: ViewCatalogEntry[]
}

function paneTitleOf(id: string, record: ViewRecord | undefined, ws: WorkspaceHandle | null): string {
  const props = record?.params?.props as Record<string, unknown> | undefined
  if (record?.type === tileType('view')) {
    const path = typeof props?.path === 'string' ? props.path : '/'
    const title = typeof props?.title === 'string' ? props.title : undefined
    return viewTitle(path, title)
  }
  const liveTitle = ws?.view(id)?.title || record?.title
  if (liveTitle) return liveTitle
  if (isWeb(id)) return useWebViews.getState().views[webId(id)]?.title ?? ''
  if (isDraft(id)) return 'New chat'
  if (isTile(id)) {
    const label = props?.title ?? props?.label ?? props?.name
    if (typeof label === 'string' && label) return label
    return record?.type.startsWith(TILE) ? record.type.slice(TILE.length) : ''
  }
  return ''
}

/** Snapshot the current workspace layout for the `pane_list` / `list` layout command. */
export function serializeLayout(activeRoute: string): SerializedLayout {
  const { ws, leaves, views, focused, selected } = usePanes.getState()
  const doc = ws?.getDocument() ?? null
  const panelByLeaf = new Map<string, PanelNode>()
  if (doc) {
    for (const p of panels(doc.root)) {
      for (const v of p.views) panelByLeaf.set(v, p)
    }
  }
  const panes: SerializedPane[] = leaves.map((id) => {
    const record = doc?.views[id] ?? views[id]
    const panel = panelByLeaf.get(id) ?? null
    const kind = record?.type ?? (isWeb(id) ? WEB : isDraft(id) ? DRAFT_TYPE : CHAT)
    const entry: SerializedPane = {
      id,
      kind,
      title: paneTitleOf(id, record, ws),
      session: ownerOf(id, record),
      panel_id: panel?.id ?? null,
      active_in_panel: panel ? panel.selected === id : false,
      tab_index: panel ? panel.views.indexOf(id) : -1,
    }
    if (kind === tileType('view')) {
      const props = record?.params?.props as { path?: unknown } | undefined
      if (typeof props?.path === 'string') entry.path = props.path
    }
    return entry
  })
  return {
    active_route: activeRoute,
    workspace_mounted: ws !== null,
    focused,
    selected,
    panes,
    tree: doc?.root ?? null,
    available_views: availableViews(),
  }
}

function resizeInTree(node: LayoutNode, panelId: string, share: number): { node: LayoutNode; resized: boolean; found: boolean } {
  if (node.kind === 'panel') return { node, resized: false, found: node.id === panelId }
  if (node.kind === 'stage') {
    if (!node.child) return { node, resized: false, found: false }
    const inner = resizeInTree(node.child, panelId, share)
    if (!inner.resized) return { node, resized: false, found: inner.found }
    return { node: { ...node, child: inner.node as SplitNode | PanelNode }, resized: true, found: true }
  }
  for (let i = 0; i < node.children.length; i++) {
    const child = node.children[i]
    if (!child) continue
    const inner = resizeInTree(child, panelId, share)
    if (inner.resized) {
      const children = node.children.slice()
      children[i] = inner.node
      return { node: { ...node, children }, resized: true, found: true }
    }
    if (inner.found) {
      if (node.children.length < 2) return { node, resized: false, found: true }
      const old = node.weights.length === node.children.length ? node.weights : node.children.map(() => 1 / node.children.length)
      const otherSum = old.reduce((acc, w, j) => (j === i ? acc : acc + w), 0)
      const rest = 1 - share
      const weights = old.map((w, j) => (j === i ? share : otherSum > 0 ? (w / otherSum) * rest : rest / (node.children.length - 1)))
      return { node: { ...node, weights }, resized: true, found: true }
    }
  }
  return { node, resized: false, found: false }
}

function placementToEdge(placement: PanePlacement | undefined): Edge {
  switch (placement) {
    case 'left':
    case 'right':
    case 'top':
    case 'bottom':
    case 'tab':
      return placement
    case 'replace':
      return 'center'
    case 'beside':
    default:
      return 'right'
  }
}

// View path validation lives in `lib/view-catalog.ts` (`validateViewPath`).

/**
 * Execute an agent layout command (`list`, `open_view`, `close`, `focus`, `move`, `resize`).
 * Enforces standing invariants: chat tabs are user-only, `focused` stays a chat/draft leaf, and the last remaining pane
 * cannot be closed.
 */
export function applyLayoutOp(
  layoutOp: LayoutOp,
  session: string,
  navigate?: (href: string) => void,
  activeRoute = typeof window !== 'undefined' ? `${window.location.pathname}${window.location.search}` : '/',
): LayoutCommandAnswer {
  const { ws, leaves, views, focused, selected } = usePanes.getState()

  switch (layoutOp.op) {
    case 'list':
      return { kind: 'done', result: serializeLayout(activeRoute) }

    case 'open_view': {
      const checked = validateViewPath(layoutOp.path)
      if (!checked.ok) {
        return { kind: 'failed', reason: checked.reason }
      }
      const path = checked.normalized
      const chatSession = parseSessionViewPath(path)
      const edge = placementToEdge(layoutOp.placement)

      if (chatSession !== null) {
        const leaf = chatSession
        const spec = chatSpec(leaf)
        const liveTitle = paneTitleOf(leaf, ws?.getDocument().views[leaf] ?? views[leaf], ws)
        const title = layoutOp.title?.trim() || (liveTitle && liveTitle !== CHAT ? liveTitle : '') || viewTitle(path)

        if (!ws) {
          if (!navigate) return { kind: 'failed', reason: 'workspace is not mounted' }
          const dropEdge: Edge = edge === 'tab' ? 'right' : edge
          pendingDrop = {
            payload: { kind: 'chat', session: leaf },
            edge: dropEdge,
            select: Boolean(layoutOp.focus),
            preserveFocus: dropEdge !== 'center',
          }
          navigate(session ? `/c/${encodeURIComponent(session)}` : `/c/${encodeURIComponent(leaf)}`)
          return { kind: 'done', result: { pane: leaf, path, title, reused: false } }
        }

        if (layoutOp.target && !leaves.includes(layoutOp.target)) {
          return { kind: 'failed', reason: `target pane not found: ${layoutOp.target}` }
        }

        const reused = leaves.includes(leaf)
        const anchor = layoutOp.target ?? (session && leaves.includes(session) ? session : (focused ?? selected ?? leaves[0] ?? ''))
        if (edge === 'tab' && anchor && !isFrame(anchor)) {
          return { kind: 'failed', reason: 'chat tabs are user-only; split instead of tabbing chats together' }
        }

        const prevFocused = focused
        const prevSelected = selected

        if (reused) {
          if (layoutOp.target || (layoutOp.placement && layoutOp.placement !== 'beside')) {
            if (anchor !== leaf) placeView(anchor, leaf, edge, spec)
            else revealView(leaf)
          } else {
            revealView(leaf)
          }
        } else {
          placeView(anchor, leaf, layoutOp.placement ? edge : 'right', spec)
        }

        const after = usePanes.getState()
        const replacedFocused = edge === 'center' && prevFocused !== null && !after.leaves.includes(prevFocused)
        if (replacedFocused) {
          usePanes.setState({ focused: leaf, selected: leaf })
          if (!isDraft(leaf) && navigate) navigate(`/c/${encodeURIComponent(leaf)}`)
        } else {
          const nextFocused = prevFocused && after.leaves.includes(prevFocused) ? prevFocused : (after.focused ?? leaf)
          const nextSelected = layoutOp.focus
            ? leaf
            : (prevSelected === null || after.leaves.includes(prevSelected) ? prevSelected : after.selected)
          if (layoutOp.focus) revealView(leaf)
          usePanes.setState({ focused: nextFocused, selected: nextSelected })
        }

        return { kind: 'done', result: { pane: leaf, path, title, reused } }
      }

      const title = viewTitle(path, layoutOp.title)
      const props = layoutOp.title ? { path, title: layoutOp.title } : { path }
      const leaf = tileLeaf(makeTileId('view', '', path))
      const spec = tileSpec('view', '', props)

      if (!ws) {
        if (!navigate) return { kind: 'failed', reason: 'workspace is not mounted' }
        pendingDrop = { payload: { kind: 'view', path, title }, edge, select: Boolean(layoutOp.focus) }
        navigate(session ? `/c/${encodeURIComponent(session)}` : '/workspace')
        return { kind: 'done', result: { pane: leaf, path, title, reused: false } }
      }

      if (layoutOp.target && !leaves.includes(layoutOp.target)) {
        return { kind: 'failed', reason: `target pane not found: ${layoutOp.target}` }
      }

      const reused = leaves.includes(leaf)
      const anchor = layoutOp.target ?? (session && leaves.includes(session) ? session : (focused ?? selected ?? leaves[0] ?? ''))

      if (reused) {
        ws.setParams(leaf, { props })
        if (layoutOp.target || (layoutOp.placement && layoutOp.placement !== 'beside')) {
          placeView(anchor, leaf, edge, spec)
        } else {
          revealView(leaf)
        }
      } else if (!layoutOp.target && (!layoutOp.placement || layoutOp.placement === 'beside')) {
        if (!groupView(leaf, spec)) placeView(anchor, leaf, 'right', spec)
      } else {
        placeView(anchor, leaf, edge, spec)
      }

      if (layoutOp.focus) {
        // Frames are selected-only (`focused` always stays on a chat/draft leaf).
        revealView(leaf)
        usePanes.getState().select(leaf)
      }
      return { kind: 'done', result: { pane: leaf, path, title, reused } }
    }

    case 'close': {
      if (!ws) return { kind: 'failed', reason: 'workspace is not mounted' }
      if (!leaves.includes(layoutOp.pane)) return { kind: 'failed', reason: `pane not found: ${layoutOp.pane}` }
      if (leaves.length <= 1) return { kind: 'failed', reason: 'cannot close the last remaining pane' }
      const next = usePanes.getState().close(layoutOp.pane)
      if (next && navigate) navigate(`/c/${encodeURIComponent(next)}`)
      return { kind: 'done', result: { closed: layoutOp.pane } }
    }

    case 'focus': {
      if (!ws) return { kind: 'failed', reason: 'workspace is not mounted' }
      if (!leaves.includes(layoutOp.pane)) return { kind: 'failed', reason: `pane not found: ${layoutOp.pane}` }
      revealView(layoutOp.pane)
      usePanes.getState().select(layoutOp.pane)
      if (!isFrame(layoutOp.pane)) {
        usePanes.getState().focus(layoutOp.pane)
        if (!isDraft(layoutOp.pane) && navigate) navigate(`/c/${encodeURIComponent(layoutOp.pane)}`)
      }
      return { kind: 'done', result: { focused: layoutOp.pane } }
    }

    case 'move': {
      if (!ws) return { kind: 'failed', reason: 'workspace is not mounted' }
      if (!leaves.includes(layoutOp.pane)) return { kind: 'failed', reason: `pane not found: ${layoutOp.pane}` }
      if (!leaves.includes(layoutOp.target)) return { kind: 'failed', reason: `target pane not found: ${layoutOp.target}` }
      if (layoutOp.edge === 'tab' && !isFrame(layoutOp.pane) && !isFrame(layoutOp.target)) {
        return { kind: 'failed', reason: 'chat tabs are user-only; split instead of tabbing chats together' }
      }
      if (layoutOp.pane !== layoutOp.target) {
        const record = views[layoutOp.pane]
        const spec: ViewSpec = record ? { type: record.type, params: { ...(record.params ?? {}) } } : chatSpec(layoutOp.pane)
        placeView(layoutOp.target, layoutOp.pane, layoutOp.edge, spec)
      }
      return { kind: 'done', result: { moved: layoutOp.pane, target: layoutOp.target, edge: layoutOp.edge } }
    }

    case 'resize': {
      if (!ws) return { kind: 'failed', reason: 'workspace is not mounted' }
      if (!leaves.includes(layoutOp.pane)) return { kind: 'failed', reason: `pane not found: ${layoutOp.pane}` }
      if (!Number.isFinite(layoutOp.share) || layoutOp.share <= 0 || layoutOp.share >= 1) {
        return { kind: 'failed', reason: 'share must be between 0 and 1' }
      }
      const doc = ws.getDocument()
      const panel = panelOf(doc.root, layoutOp.pane)
      if (!panel || !doc.root) return { kind: 'failed', reason: `pane not laid out: ${layoutOp.pane}` }
      const updated = resizeInTree(doc.root, panel.id, layoutOp.share)
      if (!updated.resized) return { kind: 'failed', reason: 'pane is not in a split; nothing to resize' }
      op(() => ws.setDocument({ ...doc, root: updated.node }))
      return { kind: 'done', result: { resized: layoutOp.pane, share: layoutOp.share } }
    }
  }
}

/** Chat leaves persisted for the active workspace (or legacy `theuth.panes`), for routing back when `ws === null`. */
export function storedChatLeaves(): string[] {
  if (!PERSIST) return []
  const { workspaces, activeWorkspaceId } = usePanes.getState()
  const active = workspaces.find((w) => w.id === activeWorkspaceId)
  if (active?.layout) {
    return Object.entries(active.layout.views).flatMap(([id, v]) => (v?.type === CHAT ? [id] : []))
  }
  try {
    const doc = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null') as { views?: Record<string, { type?: string }> } | null
    return Object.entries(doc?.views ?? {}).flatMap(([id, v]) => (v?.type === CHAT ? [id] : []))
  } catch {
    return []
  }
}
