// Every tile kind's opener and props, apart from its renderer (`kinds/*`, loaded only by `registry.tsx`): triggers all
// over the chat import these without pulling a kind's body (a VNC client, xterm, the CodeMap) into their module graph.

import type { Item } from '@/components/chat/Attachments'
import { isMobileLayout } from '@/hooks/use-mobile'
import { notify } from '@/lib/notify'
import { isPopout, openPopout, routeWindow } from '@/lib/popout'
import { applyLayoutOp, type Edge, groupView, isFrame, type PanePlacement, placeView, revealView, tileLeaf, tileSpec, usePanes } from '@/lib/panes'
import { openTile, setTileProps, type Tile, tileable, tileId } from '@/lib/tiles'
import { parseSessionViewPath, validateViewPath } from '@/lib/view-catalog'
import { normalizeViewPath } from '@/lib/view-title'
import type { DiffSpec } from '@/rpc/bindings/method.artifact.input'
import { useSessions } from '@/store/sessions'

/** A tile kind's Open in new window when it has no window of its own (`TileFrame`'s `popOut`): the tile alone in
 * the generic tile window (`lib/popout.ts` kind `tile`), drawn by the same kind over the same props. */
export const popOutTile = (tile: Tile) => (): Promise<void> => openPopout({ kind: 'tile', tile: tile.kind, session: tile.session, props: tile.props })

/** The artifact (or app draft) the session's one artifact tile shows. */
export type ArtifactProps = { callId: string }

/** Open the session's artifact tile beside `host`, or retarget the open one, on `callId`. */
export const openArtifactTile = (host: string, callId: string): string | null =>
  openTile({ kind: 'artifact', host, props: { callId } satisfies ArtifactProps })

/** A saved web archive viewer tile (`kind: 'archive'`, design doc 252 §8.2). */
export type ArchiveProps = { archiveId: string; snapshotId?: string; title?: string }

/** Open (or retarget) a web archive viewer tile beside `host`; on mobile falls back to route navigation. */
export const openArchiveTile = (host: string, props: ArchiveProps): string | null =>
  openTile({ kind: 'archive', host, key: props.archiveId, props })

/** Show `callId`: a tile where `session`'s chat is in a pane of a tiling layout, else the artifact sheet. */
export function showArtifact(session: string, callId: string): void {
  if (tileable(session)) openArtifactTile(session, callId)
  else useSessions.getState().setArtifactPanel(session, callId)
}

/** The session's live headless browser; one per chat. */
export type BrowserProps = Record<string, never>
export const openBrowserTile = (host: string): string | null => openTile({ kind: 'browser', host, props: {} satisfies BrowserProps })

/** The chat's CodeMap (73 §6.7), one per chat; `root` is the code root it shows. */
export type CodemapProps = { root: string }
export const openCodemapTile = (host: string, root: string): string | null =>
  openTile({ kind: 'codemap', host, props: { root } satisfies CodemapProps })

/** A diagram's fullscreen: the svg markup (mermaid's, or the mounted React svg), the export stem (a content hash, so
 * also the tile key), the card's label, and the opaque page colour the svg was painted for (so a popped-out tile stays
 * legible and exports with matching contrast if the theme later flips). */
export type DiagramProps = { svg: string; name: string; label: string; background?: string }
/** `refresh`: only an open diagram tile takes the new markup (a redraw), staying behind its panel's active tab. */
export const openDiagramTile = (host: string, props: DiagramProps, refresh = false): string | null =>
  openTile({ kind: 'diagram', host, key: props.name, props, refresh })

/** An attachment's image or PDF (the desktop lightbox): the item, its chat, and the owning row's membership. */
export type MediaProps = { item: Item; session?: string; active: boolean }

/** One tile per removal target (two attachments of one path stay two), else per path. */
const mediaKey = (item: Item): string => (item.occurrence ? JSON.stringify(item.occurrence.target) : (item.path ?? item.name))

export const openMediaTile = (host: string, item: Item, session: string | undefined, active: boolean): string | null =>
  openTile({ kind: 'media', host, key: mediaKey(item), props: { item, session, active } satisfies MediaProps })

/** Items whose tile is open beside `host` take their current state (an occurrence removed since, the row folded); none
 * comes to the front of its panel. */
export function refreshMediaTiles(host: string, items: Item[], session: string | undefined, active: boolean): void {
  for (const item of items) openTile({ kind: 'media', host, key: mediaKey(item), props: { item, session, active } satisfies MediaProps, refresh: true })
}

/** The Context panel beside the chat (or draft) in leaf `host`; one per chat. */
export const openMemoryTile = (host: string): string | null => openTile({ kind: 'memory', host, props: {} })

/** The system prompt beside the chat in leaf `host`; one per chat. */
export const openPromptTile = (host: string): string | null => openTile({ kind: 'prompt', host, props: {} })

/** The model's-eye Context View beside the chat in leaf `host`; one per chat. */
export const openContextTile = (host: string): string | null => openTile({ kind: 'context', host, props: {} })

/** The background jobs beside the chat in leaf `host`; one per chat. */
export const openJobsTile = (host: string): string | null => openTile({ kind: 'jobs', host, props: {} })

export type SkillProps = { name: string }
/** Skill `name` beside the chat in leaf `host`; one tile per skill. */
export const openSkillTile = (host: string, name: string): string | null => openTile({ kind: 'skill', host, key: name, props: { name } satisfies SkillProps })

export type JobRef = { session: string; job: string }

/** The `terminals` tile: the picked terminal, until one is picked the session's first. */
export type TerminalsProps = { job?: JobRef }
/** The terminals beside the chat in leaf `host`; one per chat. */
export const openTerminalsTile = (host: string): string | null => openTile({ kind: 'terminals', host, props: {} satisfies TerminalsProps })

/** A `job-terminal` tile: one terminal (`JobCard`'s Open terminal, a `show_pty` call for an agent or owner terminal) and its label. */
export type JobTerminalProps = JobRef & { label: string; engine?: string; ownerTerminal?: boolean }
/** `job`'s terminal beside the chat in leaf `host`, labelled `label` (its name, command or `show_pty` title); each
 * job its own tile, so the same job again retargets the open one. */
export const openJobTerminalTile = (
  host: string,
  job: JobRef,
  label: string,
  opts?: { engine?: string; ownerTerminal?: boolean },
): string | null =>
  openTile({
    kind: 'job-terminal',
    host,
    key: opts?.engine ? `${opts.engine}:${job.job}` : `${job.session}/${job.job}`,
    props: {
      session: job.session,
      job: job.job,
      label,
      ...(opts?.engine ? { engine: opts.engine } : {}),
      ...(opts?.ownerTerminal ? { ownerTerminal: true } : {}),
    } satisfies JobTerminalProps,
  })

/** A `job-log` tile (211 §5): a background (`shell()`) job's live output, read-only, and its label. */
export type JobLogProps = JobRef & { label: string }
/** `job`'s live log beside the chat in leaf `host`; each job its own tile. */
export const openJobLogTile = (host: string, job: JobRef, label: string): string | null =>
  openTile({ kind: 'job-log', host, key: `${job.session}/${job.job}`, props: { session: job.session, job: job.job, label } satisfies JobLogProps })

/** A `note` tile (211 §3): document `doc` (a note, board, knowledge page or meeting note) live in its editor; `block`
 * is scrolled into view, `title` (the `show_note` title) names the tile where its body is not drawn. */
export type NoteProps = { doc: string; block?: string; title?: string; isNew?: boolean }
/** Document `doc` beside the chat in leaf `host`; one tile per document, so the same one again retargets it. */
export const openNoteTile = (host: string, note: NoteProps): string | null => openTile({ kind: 'note', host, key: note.doc, props: note })

/** A standalone `new-task` tile: inline task creation form inside a pane. */
export type NewTaskProps = { project?: string | null }

/** A `whiteboard` tile (218 §8.8): document `doc` live on its canvas, bound to the tile's session; `title` names the tile. */
export type WhiteboardProps = { doc: string; title?: string }
/** Whiteboard `doc` beside the chat in leaf `host`; one tile per whiteboard, so the same one again retargets it. */
export const openWhiteboardTile = (host: string, props: WhiteboardProps): string | null =>
  openTile({ kind: 'whiteboard', host, key: props.doc, props })

/** A `file` tile (212 §4): `show_file`'s file `path` (absolute) of `session`, fetched by the tile with
 * `file_view_read`; `line..end_line` scrolled to and marked; `id` is the tool's descriptor id. */
export type FileProps = { session: string; path: string; id: string; title: string; lang?: string; line?: number; end_line?: number }
/** The file beside the chat in leaf `host`; one tile per `id` (session + path), so the same file again retargets it. */
export const openFileTile = (host: string, file: FileProps): string | null => openTile({ kind: 'file', host, key: file.id, props: file })

/** A `diff` tile (212 §4): `show_diff`'s `spec` of `session`, fetched by the tile with `diff_view_read`. */
export type DiffProps = { session: string; id: string; title: string; spec: DiffSpec }
/** The diff beside the chat in leaf `host`; one tile per `id` (session + spec). */
export const openDiffTile = (host: string, diff: DiffProps): string | null => openTile({ kind: 'diff', host, key: diff.id, props: diff })

/** A sandbox VM's live desktop; one tile per VM name. */
export type VmProps = { name: string }
export const openVmTile = (host: string, name: string): string | null => openTile({ kind: 'vm', host, key: name, props: { name } satisfies VmProps })

/** A live native desktop window (`show_window`, 240 §4.1); one tile per `(engine, windowId)`. */
export type WindowProps = {
  windowId: string
  title: string
  app: string
  engine?: string
  interactive?: boolean
}
export const openWindowTile = (host: string, props: WindowProps): string | null =>
  openTile({ kind: 'window', host, key: props.engine ? `${props.engine}:${props.windowId}` : props.windowId, props })

/** 214 D6: a project's live task graph (`null` = every project); one per chat, so opening it again retargets it. */
export type TasksGraphProps = { project: string | null }
export const openTasksGraphTile = (host: string, project: string | null): string | null =>
  openTile({ kind: 'tasks-graph', host, props: { project } satisfies TasksGraphProps })

/** 216 §9.1: an external plugin's `tile` placement. */
export type PluginTileProps = { plugin: string; placement: string }
/** The plugin's tile beside the chat in leaf `host`; one tile per placement, so opening it again focuses it. */
export const openPluginTile = (host: string, p: PluginTileProps): string | null =>
  openTile({ kind: 'plugin', host, key: `${p.plugin}/${p.placement}`, props: p satisfies PluginTileProps })

/** A standalone `view` tile: any app route (`/tasks`, `/notebooks`, `/costs`, …) rendered inside a pane. */
export type ViewProps = {
  path: string
  title?: string
  /** A terminal opened by Open in CLI: closing its tile ends the shell (`lib/tile-shell`). Persisted with the layout. */
  endsOnClose?: boolean
}
/** Open (or focus/retarget) a standalone `view` tile at `path`. Works without requiring a chat session owner (`session: ''`). */
export function openViewTile(
  props: ViewProps,
  opts?: { target?: string; edge?: Edge; host?: string },
): string | null {
  const path = normalizeViewPath(props.path)
  const clean: ViewProps = { path, ...(props.title ? { title: props.title } : {}), ...(props.endsOnClose ? { endsOnClose: true } : {}) }
  const { ws, leaves, focused, selected } = usePanes.getState()
  if (!ws) return null
  const id = tileId('view', '', path)
  const leaf = tileLeaf(id)
  if (leaves.includes(leaf)) {
    setTileProps(id, clean)
    if (opts?.target && opts?.edge && opts.target !== leaf) {
      placeView(opts.target, leaf, opts.edge, tileSpec('view', '', clean))
    } else {
      revealView(leaf)
    }
    return id
  }
  const spec = tileSpec('view', '', clean)
  if (!opts?.target && !opts?.edge && groupView(leaf, spec)) return id
  const anchor =
    opts?.target ??
    opts?.host ??
    (selected && isFrame(selected) && leaves.includes(selected) ? selected : null) ??
    focused ??
    selected ??
    leaves[0] ??
    ''
  const edge: Edge = opts?.edge ?? (opts?.target ? 'right' : isFrame(anchor) ? 'tab' : 'right')
  placeView(anchor, leaf, edge, spec)
  return id
}

/**
 * The composer's Talk (76 §0.12): `session`'s talk view (`/talk/$session`) in a pane titled Talk, split right of the
 * chat in leaf `host`, so the chat stays on screen; a talk pane already open for that session is revealed and selected
 * instead of a second one. A popped window (no workspace) opens the talk window instead (`paneless`). Where nothing
 * else tiles (a phone, no pane `host`, no workspace) it `navigate`s to the talk view as the whole page, as before.
 * Returns the tile's leaf, or `null` when it opened a window or navigated.
 */
export function openTalkView(session: string, host: string | null, navigate: (session: string) => void): string | null {
  if (paneless()) {
    void openPopout({ kind: 'talk', session })
    return null
  }
  const id = host && !isMobileLayout() ? openViewTile({ path: `/talk/${encodeURIComponent(session)}`, title: 'Talk' }, { host }) : null
  if (id === null) {
    navigate(session)
    return null
  }
  const leaf = tileLeaf(id)
  usePanes.getState().select(leaf)
  return leaf
}

/**
 * Crossing into the phone layout, before the tiles close: `live` (the running talk's session, `null` when none) when
 * its talk pane is open, else `null`. The caller then shows that talk view full screen: the pane goes with the other
 * tiles, the talk keeps running (`closeAllTiles` is no deliberate close).
 */
export function talkPaneToKeep(live: string | null): string | null {
  if (live === null) return null
  return usePanes.getState().leaves.includes(tileLeaf(tileId('view', '', `/talk/${encodeURIComponent(live)}`))) ? live : null
}

/**
 * A window with no pane workspace that must not navigate itself away: a popped window (a whiteboard, a chat, a page
 * alone). Mounting the Trellis workspace there is not an option — it is the main window's chat layout, persisted
 * under one storage key and driving one global `usePanes` store — so what would open in a pane opens in a window of
 * its own (`routeWindow`) beside it instead. Checked before the phone layout: a narrow popped window is no phone.
 */
export const paneless = (): boolean => isPopout() && !usePanes.getState().ws

/**
 * Leave for app route `href` (a chat, New chat) from inside a pane or card: `navigate` there, except from a popped
 * window (`paneless`), where the route opens in its own window and this one keeps what it shows.
 */
export function openRoute(href: string, navigate: (href: string) => unknown): unknown {
  if (paneless()) return openPopout(routeWindow(href))
  return navigate(href)
}

/**
 * A chat card's Open for a `show_view` call: an open `view` tile for `props.path` is revealed and selected; else it opens
 * with `show_view`'s placement (`applyLayoutOp` `open_view`): default `beside` joins the panel holding view tiles, else
 * right of `session`'s chat (default: the focused one); `replace` alone takes over `target`. Never closes another tile.
 * Returns the tile's leaf, or `null` when nothing opened. A popped window (`paneless`) opens the route in a window of
 * its own instead; on a phone (no tiles) it navigates to the route through `navigate`. Both return `null`. A route
 * that does not resolve opens nothing and says why in the status bar, never landing anywhere else.
 */
export function openViewFromCard(
  props: ViewProps,
  opts?: { placement?: PanePlacement; target?: string; session?: string; navigate?: (href: string) => void },
): string | null {
  const checked = validateViewPath(normalizeViewPath(props.path))
  if (!checked.ok) {
    notify.error(`Can't open ${props.path}`, { description: checked.reason })
    return null
  }
  if (paneless()) {
    void openPopout(routeWindow(checked.normalized))
    return null
  }
  if (isMobileLayout()) {
    opts?.navigate?.(checked.normalized)
    return null
  }
  const { focused, leaves } = usePanes.getState()
  // A card outlives its call's layout: a target since closed leaves the default placement, and `replace` never falls
  // back to taking over the chat.
  const target = opts?.target && leaves.includes(opts.target) ? opts.target : undefined
  const placement = !target && opts?.placement === 'replace' ? undefined : opts?.placement
  const answer = applyLayoutOp(
    { op: 'open_view', path: checked.normalized, title: props.title, placement, target, focus: true },
    opts?.session ?? focused ?? '',
    opts?.navigate,
  )
  if (answer.kind === 'failed') {
    notify.error(`Can't open ${props.path}`, { description: answer.reason })
    return null
  }
  const r = answer.kind === 'done' ? answer.result : null
  return r && typeof r === 'object' && 'pane' in r && typeof r.pane === 'string' ? r.pane : null
}

/** Reactive: the pane `leafOrPath` names is laid out — a frame (`tile:…`, `web:…`), a chat leaf, a `/c/<id>` route,
 * else a `view` tile's route path. */
export function useTileOpen(leafOrPath: string): boolean {
  const leaf = !leafOrPath
    ? ''
    : leafOrPath.startsWith('/')
      ? (parseSessionViewPath(leafOrPath) ?? tileLeaf(tileId('view', '', normalizeViewPath(leafOrPath))))
      : leafOrPath
  return usePanes((s) => leaf !== '' && s.leaves.includes(leaf))
}
