import {
  AppWindow,
  Archive,
  BookOpen,
  Brain,
  FileDiff,
  FileText,
  Image,
  Layers,
  ListChecks,
  ListTodo,
  Logs,
  type LucideIcon,
  Map as MapIcon,
  Monitor,
  MousePointer2,
  Network,
  NotebookText,
  PanelsTopLeft,
  Presentation,
  Puzzle,
  ScrollText,
  Sparkles,
  SquareTerminal,
  Terminal,
  Workflow,
} from 'lucide-react'
import { lazy, Suspense, useContext, useEffect, useMemo } from 'react'
import { PopoutErrorBoundary, PopoutLoadingPhase } from '@/components/launch/PopoutLoadingScreen'
import { POPOUT, closePopout } from '@/lib/popout'
import { closeTile, type Tile, tileId, useTile } from '@/lib/tiles'
import { viewTitle } from '@/lib/view-title'
import { useSessions } from '@/store/sessions'
import type {
  ArchiveProps,
  ArtifactProps,
  DiagramProps,
  DiffProps,
  FileProps,
  JobLogProps,
  JobTerminalProps,
  MediaProps,
  NoteProps,
  PluginTileProps,
  SkillProps,
  TasksGraphProps,
  ViewProps,
  VmProps,
  WhiteboardProps,
  WindowProps,
} from './open'
import { TileAlone, TileFrame } from './TileFrame'
import type { TileKind, TileRender } from './types'

function TileLoading({ tile, title, first, onClose }: { tile: Tile; title: string; first: boolean; onClose(): void }) {
  if (useContext(TileAlone)) {
    return (
      <PopoutLoadingPhase
        target={POPOUT ?? { kind: 'tile', tile: tile.kind, session: tile.session, props: tile.props }}
        titleAttr={title}
        onClose={onClose}
      />
    )
  }
  return (
    <TileFrame title={title} first={first} onClose={onClose}>
      <div className="flex flex-1 items-center justify-center text-xs text-fg-tertiary">Loading…</div>
    </TileFrame>
  )
}

function lazyTile<K extends string>(
  title: TileKind['title'],
  load: () => Promise<Record<K, TileKind>>,
  exportName: K,
): TileKind {
  const LazyBody = lazy(() =>
    load().then((m) => ({
      default: function TileKindBody(p: TileRender) {
        return <>{m[exportName].render(p)}</>
      },
    })),
  )
  return {
    title,
    render: (p) => (
      <Suspense fallback={<TileLoading tile={p.tile} title={title(p.tile)} first={p.first} onClose={p.close} />}>
        <LazyBody {...p} />
      </Suspense>
    ),
  }
}

/** Every generic tile kind, by the `kind` its opener passes to `openTile`. */
export const TILE_KINDS: Record<string, TileKind> = {
  archive: lazyTile(
    (tile) => (tile.props as ArchiveProps).title || 'Web archive',
    () => import('./kinds/archive'),
    'archiveTile',
  ),
  artifact: lazyTile(
    (tile) => {
      const { callId } = tile.props as ArtifactProps
      const s = useSessions.getState().sessions[tile.session]
      return s?.artifacts.get(callId)?.title ?? s?.appDrafts.get(callId)?.title ?? 'Artifact'
    },
    () => import('./kinds/artifact'),
    'artifactTile',
  ),
  browser: lazyTile(() => 'Live browser', () => import('./kinds/browser'), 'browserTile'),
  codemap: lazyTile(() => 'CodeMap', () => import('./kinds/codemap'), 'codemapTile'),
  context: lazyTile(() => 'Context', () => import('./kinds/context'), 'contextTile'),
  diagram: lazyTile((tile) => `Diagram · ${(tile.props as DiagramProps).label}`, () => import('./kinds/diagram'), 'diagramTile'),
  diff: lazyTile((tile) => (tile.props as DiffProps).title, () => import('./kinds/diff'), 'diffTile'),
  file: lazyTile((tile) => (tile.props as FileProps).title, () => import('./kinds/file'), 'fileTile'),
  jobs: lazyTile(() => 'Jobs', () => import('./kinds/jobs'), 'jobsTile'),
  'job-log': lazyTile((tile) => `Job · ${(tile.props as JobLogProps).job}`, () => import('./kinds/jobs'), 'jobLogTile'),
  'job-terminal': lazyTile((tile) => `Terminal · ${(tile.props as JobTerminalProps).job}`, () => import('./kinds/terminals'), 'jobTerminalTile'),
  media: lazyTile((tile) => (tile.props as MediaProps).item.name, () => import('./kinds/media'), 'mediaTile'),
  memory: lazyTile(() => 'Context', () => import('./kinds/memory'), 'memoryTile'),
  'new-task': lazyTile(() => 'New task', () => import('./kinds/newTask'), 'newTaskTile'),
  note: lazyTile((tile) => (tile.props as NoteProps).title || 'Note', () => import('./kinds/note'), 'noteTile'),
  plugin: lazyTile(
    (tile) => {
      const p = tile.props as PluginTileProps
      return `${p.placement} · plugin ${p.plugin}`
    },
    () => import('./kinds/plugin'),
    'pluginTile',
  ),
  prompt: lazyTile(() => 'System prompt', () => import('./kinds/prompt'), 'promptTile'),
  skill: lazyTile((tile) => (tile.props as SkillProps).name, () => import('./kinds/skill'), 'skillTile'),
  'tasks-graph': lazyTile((tile) => `Task graph · ${(tile.props as TasksGraphProps).project ?? 'All projects'}`, () => import('./kinds/tasksGraph'), 'tasksGraphTile'),
  terminals: lazyTile(() => 'Terminals', () => import('./kinds/terminals'), 'terminalsTile'),
  view: lazyTile(
    (tile) => {
      const p = (tile.props ?? { path: '/' }) as ViewProps
      return viewTitle(p.path || '/', p.title)
    },
    () => import('./kinds/view'),
    'viewTile',
  ),
  vm: lazyTile((tile) => (tile.props as VmProps).name, () => import('./kinds/vm'), 'vmTile'),
  whiteboard: lazyTile((tile) => (tile.props as WhiteboardProps).title || 'Whiteboard', () => import('./kinds/whiteboard'), 'whiteboardTile'),
  window: lazyTile(
    (tile) => (tile.props as WindowProps).title || (tile.props as WindowProps).app || 'Window',
    () => import('./kinds/window'),
    'windowTile',
  ),
}

/** Each kind's Trellis tab icon (the tab bar shows while views share a panel, e.g. tiles of one kind). */
export const TILE_ICONS: Record<string, LucideIcon> = {
  archive: Archive,
  artifact: Sparkles,
  browser: MousePointer2,
  codemap: MapIcon,
  context: Layers,
  diagram: Workflow,
  diff: FileDiff,
  file: FileText,
  jobs: ListChecks,
  'job-log': Logs,
  'job-terminal': Terminal,
  media: Image,
  memory: Brain,
  'new-task': ListTodo,
  note: NotebookText,
  plugin: Puzzle,
  prompt: ScrollText,
  skill: BookOpen,
  'tasks-graph': Network,
  terminals: SquareTerminal,
  view: PanelsTopLeft,
  vm: Monitor,
  whiteboard: Presentation,
  window: AppWindow,
}

/** The `tile:<id>` leaf's body: its kind draws it; a tile whose payload is gone (or whose kind this build lacks) says so
 * and can still be closed. */
export function TileLeaf({ id, first }: { id: string; first: boolean }) {
  const tile = useTile(id)
  const kind = tile && TILE_KINDS[tile.kind]
  const close = () => closeTile(id)
  if (!tile || !kind) {
    return (
      <TileFrame title="Closed" first={first} onClose={close}>
        <div className="flex flex-1 items-center justify-center text-sm text-fg-secondary">This tile is closed.</div>
      </TileFrame>
    )
  }
  return <>{kind.render({ tile, first, close })}</>
}

/** A tile alone in its own window (`routes/tile.$kind.$session`): the kind's renderer over `props`, outside the tiles
 * store (the main window owns that); its Close closes the window. `props` is `undefined` when they are gone. */
export function PoppedTile({ kind: name, session, props }: { kind: string; session: string; props: unknown }) {
  const kind = TILE_KINDS[name]
  const tile = useMemo<Tile>(() => ({ id: tileId(name, session), kind: name, session, props }), [name, session, props])
  const title = kind && props !== undefined ? kind.title(tile) : 'Closed'
  useEffect(() => {
    document.title = title
  }, [title])
  if (!kind || props === undefined) {
    return (
      <TileAlone value>
        <TileFrame title="Closed" first onClose={closePopout}>
          <div className="flex flex-1 items-center justify-center text-sm text-fg-secondary">This tile is no longer available.</div>
        </TileFrame>
      </TileAlone>
    )
  }
  const target = POPOUT ?? { kind: 'tile' as const, tile: name, session, props }
  return (
    <TileAlone value>
      <PopoutErrorBoundary target={target} onClose={closePopout}>
        {kind.render({ tile, first: true, close: closePopout })}
      </PopoutErrorBoundary>
    </TileAlone>
  )
}
