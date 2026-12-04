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
import { openPopout, POPOUT } from '@/lib/popout'
import { bgColorFor, PROJECT_COLOR_KEYS, type ProjectColorKey, resolveColorKey } from '@/lib/project-style'
import { availableViews, normalizeViewPath, parseSessionViewPath, validateViewPath, type ViewCatalogEntry, viewTitle } from '@/lib/view-title'
import { isWeb, type WebView, useWebViews, webId, webLeaf } from '@/lib/web-views'

/** Where a view lands beside `target`: one of its panel's edges (a split), `tab` (a tab of its panel, made active) or
 * `center` (it takes `target`'s place, `target` closes). */
export type Edge = 'left' | 'right' | 'top' | 'bottom' | 'center' | 'tab'
/** Sentinel drop target when no Trellis workspace is mounted (`ws === null`, e.g. dragging from the sidebar onto a full-screen view). */
export const INSET_TARGET = '__inset__'
/** What is being dragged from the sidebar or a section band onto the panes. */
export type DragPayload =
  | { kind: 'chat'; session: string }
  | { kind: 'view'; path: string; title: string }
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
/** Named workspaces persisted per machine (`localStorage`): order is the ⌘1…⌘9 numbering; legacy `theuth.panes` migrates into "Main". */
export const WORKSPACES_STORAGE_KEY = 'theuth.workspaces'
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
  color?: string
  /** Saved Trellis layout document; `null` means an empty workspace (no panes). */
  layout: LayoutDocument | null
  /** Last non-pane full-screen route visited in this workspace (e.g. `/tasks`, `/attention`, `/notes/abc`). */
  route?: string
}

const IGNORED_WORKSPACE_ROUTE_PREFIXES = ['/link', '/share', '/pty', '/tile', '/web'] as const

/** Classify a router href for workspace route memory: pane routes clear it, transient/popout routes are ignored,
 * and normal full-screen routes are saved on the active workspace. */
function parseWorkspaceHref(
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

type PersistedWorkspaces = {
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

function defaultWorkspaceState(layout: LayoutDocument | null = null): { workspaces: WorkspaceRecord[]; activeId: string } {
  return {
    workspaces: [{ id: DEFAULT_WORKSPACE_ID, name: DEFAULT_WORKSPACE_NAME, layout }],
    activeId: DEFAULT_WORKSPACE_ID,
  }
}

function persistWorkspaces(workspaces: readonly WorkspaceRecord[], activeId: string): void {
  if (!PERSIST) return
  const payload: PersistedWorkspaces = { version: VERSION, activeId, workspaces: [...workspaces] }
  safeSetItem(WORKSPACES_STORAGE_KEY, JSON.stringify(payload))
}

function syncLegacyStorage(layout: LayoutDocument | null): void {
  if (!PERSIST) return
  if (layout && Object.keys(layout.views).length > 0) {
    safeSetItem(STORAGE_KEY, JSON.stringify({ ...layout, version: VERSION }))
  } else {
    safeRemoveItem(STORAGE_KEY)
  }
}

function loadWorkspaces(): { workspaces: WorkspaceRecord[]; activeId: string } {
  if (!PERSIST) return defaultWorkspaceState(null)
  const raw = safeGetItem(WORKSPACES_STORAGE_KEY)
  if (raw) {
    try {
      const parsed = JSON.parse(raw) as Partial<PersistedWorkspaces>
      if (parsed?.version === VERSION && Array.isArray(parsed.workspaces) && parsed.workspaces.length > 0) {
        const seen = new Set<string>()
        const workspaces: WorkspaceRecord[] = []
        let colorMigrated = false
        for (const item of parsed.workspaces) {
          if (!item || typeof item !== 'object') continue
          const id = typeof item.id === 'string' && item.id.trim() ? item.id : safeRandomId()
          if (seen.has(id)) continue
          seen.add(id)
          const name = typeof item.name === 'string' && item.name.trim() ? item.name.trim() : DEFAULT_WORKSPACE_NAME
          const color = normalizeWorkspaceColor(typeof item.color === 'string' ? item.color : undefined)
          if (item.color !== color) colorMigrated = true
          const parsedRoute = parseWorkspaceHref(typeof item.route === 'string' ? item.route : undefined)
          const route = parsedRoute.kind === 'route' ? parsedRoute.href : undefined
          const layout = normalizeDoc(item.layout)
          workspaces.push({ id, name, ...(color ? { color } : {}), ...(route ? { route } : {}), layout })
        }
        if (workspaces.length > 0) {
          const activeId =
            typeof parsed.activeId === 'string' && workspaces.some((w) => w.id === parsed.activeId)
              ? parsed.activeId
              : workspaces[0]!.id
          if (colorMigrated) persistWorkspaces(workspaces, activeId)
          const active = workspaces.find((w) => w.id === activeId)
          syncLegacyStorage(active?.layout ?? null)
          return { workspaces, activeId }
        }
      }
    } catch {
      // Corrupt workspace store: fall through to migrate from legacy storage or start fresh.
    }
  }
  const migrated = defaultWorkspaceState(parseLegacyLayout())
  persistWorkspaces(migrated.workspaces, migrated.activeId)
  syncLegacyStorage(migrated.workspaces[0]?.layout ?? null)
  return migrated
}

/** Next default name for a new workspace (`Workspace N`), avoiding collisions with existing names. */
export function nextWorkspaceName(workspaces: readonly Pick<WorkspaceRecord, 'name'>[]): string {
  const taken = new Set(workspaces.map((w) => w.name.trim().toLowerCase()))
  let n = workspaces.length + 1
  while (taken.has(`workspace ${n}`)) n++
  return `Workspace ${n}`
}

/** Number of panes in workspace `record` (uses the live Trellis document when `record` is active and mounted). */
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

/** Real (non-draft) chat leaves inside a workspace document, in layout order. */
export function workspaceChatLeaves(record: WorkspaceRecord): string[] {
  if (!record.layout) return []
  return chatLeaves(order(record.layout)).filter((id) => !isDraft(id))
}

const initialWorkspaces = loadWorkspaces()
/** True while `switchWorkspace` is swapping Trellis's document so `sync` does not double-save mid-transition. */
let switchingWorkspace = false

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
  /** Create a new EMPTY workspace (no panes); activates it by default and persists. */
  createWorkspace(name?: string, opts?: { color?: string; activate?: boolean }): WorkspaceRecord
  /** Save the outgoing workspace's layout and swap to workspace `id`. Returns the target record or `null` if unknown. */
  switchWorkspace(id: string): WorkspaceRecord | null
  /** Switch by 0-based index (⌘1 = 0 … ⌘9 = 8). Returns the target record or `null` if out of range. */
  switchWorkspaceByIndex(index: number): WorkspaceRecord | null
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
/** Moves the URL to a chat the user picked or closed into (`Panes` wires the router). */
let go: ((session: string) => void) | null = null
/** A drag dropped onto the main inset while `ws === null`: flushed as soon as `attachWorkspace` mounts. */
let pendingDrop: { payload: DragPayload; edge: Edge; select?: boolean; preserveFocus?: boolean } | null = null
export const hasPendingDrop = (): boolean => pendingDrop !== null
export function clearPendingDrop(): void {
  pendingDrop = null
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
    const props = payload.title ? { path, title: payload.title } : { path }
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
}

export const usePanes = create<PanesStore>()((set, get) => ({
  ws: null,
  leaves: [],
  views: {},
  first: null,
  dragging: false,
  zooming: false,
  focused: null,
  selected: null,
  closed: [],
  drag: null,
  focus(session) {
    if (get().focused !== session && !isFrame(session)) set({ focused: session })
  },
  select(leaf) {
    touch(leaf)
    if (get().selected !== leaf) set({ selected: leaf })
  },
  show(session) {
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
    return draft
  },
  close(session) {
    const panel = get().ws?.view(session)?.panelId
    closeLeaves([session])
    return refocus(session, panel)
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
    const record: WorkspaceRecord = {
      id: safeRandomId(),
      name: trimmed || nextWorkspaceName(workspaces),
      ...(color ? { color } : {}),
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
  switchWorkspace(id) {
    const state = get()
    const target = state.workspaces.find((w) => w.id === id)
    if (!target) return null
    if (id === state.activeWorkspaceId) return target

    const { ws } = state
    const outgoingLayout = ws ? normalizeDoc(ws.getDocument()) : state.workspaces.find((w) => w.id === state.activeWorkspaceId)?.layout ?? null
    const updatedWorkspaces = state.workspaces.map((w) =>
      w.id === state.activeWorkspaceId ? { ...w, layout: outgoingLayout } : w,
    )
    const nextRecord = updatedWorkspaces.find((w) => w.id === id)!
    const nextLayout = nextRecord.layout ? normalizeDoc(nextRecord.layout) : null
    const nextDoc = nextLayout ?? emptyDocument()

    wanted = null
    used.clear()
    unrecorded.clear()

    const nextLeaves = order(nextDoc)
    const nextChats = chatLeaves(nextLeaves)
    const nextFocused = nextChats.find((l) => !isDraft(l)) ?? nextChats[0] ?? null
    const nextSelected = nextFocused ?? nextLeaves[0] ?? null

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
        op(() => ws.setDocument(nextDoc, { animate: false }))
        mirror(ws.getDocument())
      } else {
        mirror(nextDoc)
      }
      set({ focused: nextFocused, selected: nextSelected })
    } finally {
      switchingWorkspace = false
    }
    return nextRecord
  },
  switchWorkspaceByIndex(index) {
    if (!Number.isInteger(index) || index < 0) return null
    const target = get().workspaces[index]
    return target ? get().switchWorkspace(target.id) : null
  },
  renameWorkspace(id, name) {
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
    const { workspaces, activeWorkspaceId } = get()
    if (workspaces.length <= 1) return false
    const idx = workspaces.findIndex((w) => w.id === id)
    if (idx < 0) return false
    if (id === activeWorkspaceId) {
      const fallback = workspaces[idx > 0 ? idx - 1 : 1]!
      get().switchWorkspace(fallback.id)
    }
    const latest = get()
    const next = latest.workspaces.filter((w) => w.id !== id)
    set({ workspaces: next })
    persistWorkspaces(next, latest.activeWorkspaceId)
    return true
  },
  reorderWorkspace(fromIndex, toIndex) {
    const { workspaces, activeWorkspaceId } = get()
    if (
      fromIndex < 0 ||
      toIndex < 0 ||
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
  if (target === leaf) {
    if (!isFrame(leaf)) usePanes.setState({ focused: leaf })
    return true
  }
  const panel = panelOf(ws.getDocument().root, target)
  op(() => put(ws, target, leaf, edge, spec))
  touch(leaf)
  const over = selected !== null && (edge === 'center' ? selected === target : edge === 'tab' && !!panel?.views.includes(selected))
  // `replace` already dropped focus off a taken-over chat; a chat split beside (or tabbed behind) keeps it.
  const kept = usePanes.getState().focused ?? (isFrame(target) || edge === 'center' ? null : target)
  usePanes.setState({ focused: isFrame(leaf) ? kept : leaf, selected: !isFrame(leaf) || over ? leaf : usePanes.getState().selected })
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
  op(() => {
    openView(ws, leaf, spec, { into: panel.id })
    ws.select(leaf)
  })
  touch(leaf)
  if (selected !== null && panel.views.includes(selected)) usePanes.setState({ selected: leaf })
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
  if (selected !== null && selected !== leaf && panel.views.includes(selected)) usePanes.setState({ selected: leaf })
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
      if (internal || id === null || !ws.getDocument().views[id]) return
      if (pressing?.closest('[data-pane]')) return
      picked(id)
    }),
    // Trellis emits `close` before its change, so `homes` and `slots` still hold where the view sat.
    ws.on('close', (v: ViewInfo) => {
      const panel = homes.get(v.id)
      const slot = slots.get(v.id)
      homes.delete(v.id)
      slots.delete(v.id)
      used.delete(v.id)
      if (switchingWorkspace) return
      if (isWeb(v.id) && !useWebViews.getState().views[webId(v.id)]?.popped) useWebViews.getState().close(webId(v.id))
      const remember = !unrecorded.delete(v.id)
      if (remember && isTile(v.id) && panel && slot) {
        const entry: ClosedTile = { leaf: v.id, spec: { type: v.type, params: v.params }, title: slot.title, panelId: panel, index: slot.index }
        const { closed } = usePanes.getState()
        usePanes.setState({ closed: [...closed.filter((c) => c.leaf !== v.id), entry].slice(-CLOSED_MAX) })
      }
      if (internal) return
      const to = refocus(v.id, panel)
      if (to) go?.(to)
    }),
  ]
  usePanes.setState({ ws })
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

/** Save `layout` onto the active workspace in store + `WORKSPACES_STORAGE_KEY`. */
function saveActiveWorkspaceLayout(layout: LayoutDocument | null): void {
  const { workspaces, activeWorkspaceId } = usePanes.getState()
  const idx = workspaces.findIndex((w) => w.id === activeWorkspaceId)
  if (idx < 0) return
  const next = workspaces.map((w, i) => (i === idx ? { ...w, layout } : w))
  usePanes.setState({ workspaces: next })
  persistWorkspaces(next, activeWorkspaceId)
}

/** Reload workspaces from `localStorage` (migrating legacy `theuth.panes` into "Main" when absent). */
export function hydrateWorkspaces(): { workspaces: WorkspaceRecord[]; activeId: string } {
  const loaded = loadWorkspaces()
  const active = loaded.workspaces.find((w) => w.id === loaded.activeId)
  const doc = active?.layout ?? null
  syncLegacyStorage(doc)
  usePanes.setState({ workspaces: loaded.workspaces, activeWorkspaceId: loaded.activeId })
  if (usePanes.getState().ws === null) {
    if (doc) mirror(doc)
    else usePanes.setState({ leaves: [], views: {}, first: null })
  }
  return loaded
}

/** The engine was switched or the app forgot its panes: nothing focused, nothing selected, no drag. */
export function resetPanes(): void {
  wanted = null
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
}

/** `fn` applied to the persisted document; a garbled one is removed. */
function editStored(fn: (doc: LayoutDocument) => LayoutDocument): void {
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
    saveActiveWorkspaceLayout(normalized)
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
 * that no longer exist are dropped (a draft's and `keep`'s are kept). A garbled or stale document is removed, so the
 * workspace starts from its default: the route's single chat.
 */
export function prepareStored(o: {
  engine: string
  sessions: ReadonlySet<string> | null
  types: ReadonlySet<string>
  keep?: string | null
}): void {
  if (PERSIST && !safeGetItem(STORAGE_KEY)) {
    const active = activeWorkspaceLayout()
    if (active) syncLegacyStorage(active)
  }
  editStored((doc) => {
    for (const [id, record] of Object.entries(doc.views)) {
      const owner = ownerOf(id, record)
      const standalone = isTile(id) && owner === ''
      const kept = Boolean(o.keep) && owner === o.keep
      const gone =
        record.params?.engine !== o.engine ||
        !o.types.has(record.type) ||
        (isWeb(id) && !useWebViews.getState().views[webId(id)]) ||
        (!standalone && !kept && o.sessions !== null && !isDraft(owner) && !o.sessions.has(owner))
      if (gone) delete doc.views[id]
    }
    return doc
  })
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
    usePanes.getState().show(session)
  }, [session])
  useEffect(() => {
    if (!stranded) return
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
        pendingDrop = { payload: { kind: 'view', path, title }, edge }
        navigate(session ? `/c/${encodeURIComponent(session)}` : '/new')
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
