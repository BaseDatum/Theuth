import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import { receiveComponent } from '@/rpc/bindings/receive'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { openDraftSession, useDraftTarget, useDrafts } from '@/lib/drafts'
import type * as Rpc from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { CreateSessionOptions } from '@/rpc/bindings/method.sessionsync.input'
import type { EngineStats } from "@/rpc/bindings/method.nodes.output"
import type { Peer } from "@/rpc/bindings/method.nodes.output"
import type { PeerSync } from '@/rpc/bindings/method.sessionsync.receiver'
import { peerSyncById } from '@/lib/peer-sync'
import { keys as taskKeys } from '@/components/tasks/queries'
import { PLAIN_DRAFT, createOptions } from './Composer'
import { CreateOptions, HarnessBar, MachineBar, MeshBar, activeMeshIdOf, harnessRows, machineRows, pairedMeshesOf, pickHarness, pickMachine, profileChipLabel, resolveLocalMeshId, syncingTargetNote, toggleProfileSelection, vanishedTarget } from './NewChatPane'
import { type Engine, LOCAL, useEngines } from '@/link/engines'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({ list_sessions: async () => [], title_model: async () => null }),
}))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})

const render = (props: Partial<Parameters<typeof CreateOptions>[0]>) =>
  renderToStaticMarkup(
    createElement(QueryClientProvider, {
      client: new QueryClient(),
      children: createElement(
        TooltipProvider,
        null,
        createElement(CreateOptions, {
          priv: false,
          onPriv() {},
          project: null,
          onProject() {},
          memory: 'epochs',
          onMemory() {},
          settings: undefined,
          ...props,
        }) as ReactNode,
      ),
    }),
  )

test('the flat 3-way ModePicker sits in the options row after Private and before the icon-only Project picker; Epochs shows collapsed ModeInfo', () => {
  const html = render({})
  expect(html).toMatch(
    /aria-label="Private session".*data-variant="flat"[^>]*aria-label="Context mode".*>Epochs<\/button>.*>Fractal<\/button>.*>Log<\/button>.*data-variant="ghost"[^>]*aria-label="Project: None"[^>]*>.*lucide-pyramid.*lucide-chevron-down/s,
  )
  expect(html).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Epochs<\/button>/)
  expect(html).not.toMatch(/>Project</)
  expect(html).not.toMatch(/>None</)
  expect(html).not.toContain('∞')
  expect(html).toMatch(/aria-expanded="false"[^>]*>.*Classic context windows, folded into a summary when full\.<\/span>/s)
  expect(html).toContain('Best for short, focused chats.')
  expect(html).not.toContain('Switch to epochs')

  const picked = render({ project: 'theuth' })
  expect(picked).toContain('aria-label="Project: theuth"')
  expect(picked).toContain('data-active-dot=""')
  expect(picked).toContain('pointer-coarse:min-h-10')
  expect(picked).not.toMatch(/>theuth</)
})

test('the Private switch is icon-only: the incognito hat-and-glasses glyph, no visible word', () => {
  const html = render({})
  expect(html).toMatch(/aria-label="Private session"[^]*?lucide-hat-glasses/)
  expect(html).not.toMatch(/<span>Private<\/span>/)
})

test('Fractal selected: collapsed ModeInfo with summary, explanation, diagram, and compactor line; the model name when one is set', () => {
  const html = render({ memory: 'endless' })
  expect(html).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Fractal<\/button>/)
  expect(html).toMatch(/aria-expanded="false"[^>]*>.*Older turns summarised into a zoomable tree\.<\/span>/s)
  expect(html).toContain('border-border-subtle bg-muted/40')
  expect(html).not.toMatch(/bg-warning-bg.*Fractal/s)
  expect(html).not.toMatch(/endless|memory/i)
  expect(html).toContain('starts every turn from a compressed view of the whole chat.')
  expect(html).toContain('Best for long-running work. Compactor: Same as the session')
  const named = render({
    memory: 'endless',
    settings: receiveComponent('method.agent.output.EndlessConfig', { default_chat: true, default_desk: true, default_meeting: false, view_bytes: 128000, meeting_view_bytes: 32000, node_bytes: 512, slack: 0.125, settle_secs: 45, jobs: 8, tries: 5, retry_secs: 10, cap_chars: 30000, backfill_max_units: 2000, model: 'anthropic/claude-haiku-4-5' }),
  })
  expect(named).toContain('Best for long-running work. Compactor: anthropic/claude-haiku-4-5')
})

test('createOptions: passes explicit memory mode (epochs | endless | log), downgrades private+log to epochs, and keeps private/project unchanged', () => {
  expect(createOptions({ private: false, project: null, memory: 'endless' })).toMatchObject({ retention: 'durable', project: null, view: null, memory: 'endless' })
  expect(createOptions({ private: false, project: null, memory: 'log' })).toMatchObject({ retention: 'durable', project: null, view: null, memory: 'log' })
  expect(createOptions({ private: false, project: null, memory: 'epochs' })).toMatchObject({ retention: 'durable', project: null, view: null, memory: 'epochs' })
  expect(createOptions({ private: true, project: 'lab', memory: 'log' })).toMatchObject({ retention: 'private', project: 'lab', memory: 'epochs' })
  expect(createOptions({ private: true, project: 'lab' })).toMatchObject({ retention: 'private', project: 'lab', memory: undefined })
  expect(createOptions({ private: true, project: null }).view).not.toBeNull()
})

test('148 R1: the draft pick rides into create_session as this session\'s model/effort; without one both stay null (the engine default)', () => {
  expect(createOptions(PLAIN_DRAFT)).toMatchObject({ retention: 'durable', model: null, effort: null, memory: undefined })
  expect(createOptions(PLAIN_DRAFT, { model: 'openai/gpt-5.4', effort: 'high' })).toMatchObject({ model: 'openai/gpt-5.4', effort: 'high' })
  expect(createOptions({ private: true, project: 'lab' }, { model: null, effort: 'low' })).toMatchObject({ retention: 'private', project: 'lab', model: null, effort: 'low' })
})

const H = 3_600_000
const NOW = Date.UTC(2026, 10, 8, 12)
const stat = (id: string, os_name: string, cls: EngineStats['class'], repos: string[] = []): EngineStats =>
  ({ id, uptime_since_ms: 0, class: cls, class_pinned: false, hub_pref: 'eligible', availability_30d: 1, harnesses: [], repos, display: false, gpu: false, os: '', os_name, arch: '', host: '' })
const peer = (id: string, name: string, reachable: boolean, path: Peer['path'], last_seen_ms = NOW): Peer => ({ id, name, addrs: [], reachable, last_seen_ms, hub_pref: 'eligible', path, rtt_ms: null })
const MESH = {
  self_id: 'mac',
  self_name: "Sky's MacBook",
  peers: [peer('xeus', 'xeus', true, 'lan'), peer('cloud', 'cloud-1', true, 'relay'), peer('studio', 'studio', false, 'offline', NOW - 3 * H)],
  stats: [stat('mac', 'macOS', 'laptop'), stat('xeus', 'Arch Linux', 'desktop', ['/home/sky/Develop/theuth']), stat('cloud', 'Ubuntu', 'server')],
}

test('183 mock panel 5: this machine first; LAN / via relay / offline with its age, an offline one not pickable', () => {
  expect(machineRows(MESH, NOW)).toEqual([
    { id: null, name: "Sky's MacBook", detail: 'macOS · laptop', status: 'this machine', online: true, repos: [] },
    { id: 'xeus', name: 'xeus', detail: 'Arch Linux · desktop', status: 'LAN', online: true, repos: ['/home/sky/Develop/theuth'] },
    { id: 'cloud', name: 'cloud-1', detail: 'Ubuntu · server', status: 'via relay', online: true, repos: [] },
    { id: 'studio', name: 'studio', detail: '', status: 'offline 3h', online: false, repos: [] },
  ])
  // A lone engine (or one whose only peer row is itself) shows no picker.
  expect(machineRows({ ...MESH, peers: [] }, NOW)).toEqual([])
  expect(machineRows(undefined, NOW)).toEqual([])
})

// The P50 case: a peer's stats row whose newer columns never replicated (all empty) says nothing about its version.
const EMPTY_XEUS = { ...MESH, stats: [...MESH.stats.filter((s) => s.id !== 'xeus'), { ...stat('xeus', '', 'desktop'), class: '' as EngineStats['class'] }] }

test('a peer whose stats row is empty is an ordinary, pickable machine with what is known as its line', () => {
  const rows = machineRows(EMPTY_XEUS, NOW)
  expect(rows[1]).toEqual({ id: 'xeus', name: 'xeus', detail: '', status: 'LAN', online: true, repos: [] })
  expect(machineRows({ ...MESH, stats: [...MESH.stats.filter((s) => s.id !== 'xeus'), stat('xeus', '', 'desktop')] }, NOW)[1]?.detail).toBe('desktop')
})

test('183 W-10: the chosen machine and folder ride into create_session as engine / cwd, then reset to this machine', async () => {
  const calls: CreateSessionOptions[] = []
  const api = { create_session: async (o: CreateSessionOptions) => (calls.push(o), { session: 'new' }), new_session: async () => 'plain' } as unknown as Api
  useDraftTarget.getState().set({ engine: 'xeus', cwd: '/home/sky/Develop/theuth' })
  expect((await openDraftSession(api)).id).toBe('new')
  expect(calls[0]).toMatchObject({ engine: 'xeus', cwd: '/home/sky/Develop/theuth', model: null })
  expect(useDraftTarget.getState()).toMatchObject({ engine: null, cwd: null })
  // This machine, nothing picked: still the plain `new_session()`.
  expect((await openDraftSession(api)).id).toBe('plain')
  // A New Chat switch builds the options; the machine joins them.
  useDraftTarget.getState().set({ engine: 'cloud' })
  await openDraftSession(api, createOptions({ private: false, project: 'lab' }))
  expect(calls[1]).toMatchObject({ project: 'lab', engine: 'cloud', cwd: null })
})

test('183 R1: picking another machine drops the draft\'s model/effort pick (its models differ); re-picking the same keeps it', () => {
  useDraftTarget.getState().set({ engine: null, cwd: '~/x' })
  useDrafts.getState().setPick({ model: 'local/m', effort: 'high' })
  pickMachine(null)
  expect(useDrafts.getState().pick).toMatchObject({ model: 'local/m', effort: 'high' })
  pickMachine('peer-b')
  expect(useDrafts.getState().pick.model ?? null).toBeNull()
  expect(useDrafts.getState().pick.effort ?? null).toBeNull()
  expect(useDraftTarget.getState()).toMatchObject({ engine: 'peer-b', cwd: null })
})

test('183 R1: a target that left the mesh is cleared back to this machine; a present one, this machine and an unloaded roster are kept', () => {
  const mesh = { self_id: 'me', self_name: 'mac', peers: [peer('b', 'b', true, 'lan')], stats: [] }
  const rows = machineRows(mesh)
  expect(vanishedTarget(rows, true, 'b')).toBe(false)
  expect(vanishedTarget(rows, true, null)).toBe(false)
  expect(vanishedTarget(rows, true, 'gone')).toBe(true)
  // The last peer unpaired: no rows at all, the pick would fail the first send.
  expect(vanishedTarget(machineRows({ ...mesh, peers: [] }), true, 'b')).toBe(true)
  // The roster has not loaded yet: nothing is known to have vanished.
  expect(vanishedTarget([], false, 'b')).toBe(false)
})

const meshRow = (id: string, name: string, meshName?: string, pairedAt = 1): Engine => ({
  id,
  name,
  kind: 'mesh',
  meshName,
  relayHost: 'relay.test',
  secure: true,
  pairedAt,
  lastSeen: pairedAt,
  order: 0,
})

function withViewport(mobile: boolean, fn: () => void): void {
  const prevWindow = globalThis.window
  const matchMedia = () => ({
    matches: mobile,
    media: '(max-width: 767px)',
    addEventListener() {},
    removeEventListener() {},
  })
  vi.stubGlobal('window', { ...(prevWindow ?? {}), matchMedia })
  try {
    fn()
  } finally {
    vi.unstubAllGlobals()
  }
}

test('Shape A multi-mesh on LOCAL: phone hides MeshBar and defaults silently to active mesh; 0 meshes is device-only; desktop/iPad is preselected and never unset', () => {
  const m1 = meshRow('m1', 'Work Hub', 'Work')
  const m2 = meshRow('m2', 'Home Hub', 'Home')
  const unpaired = meshRow('m3', 'Pending', 'Pending', 0)
  const singleEngine: Engine = { ...m1, id: 'e1', kind: 'engine', meshName: undefined }

  expect(pairedMeshesOf([m1, unpaired, singleEngine])).toEqual([m1])

  // 0 paired meshes: device-only (null), no MeshBar row on phone or desktop/iPad.
  expect(activeMeshIdOf([], LOCAL, null)).toBeNull()
  expect(resolveLocalMeshId(LOCAL, [], false, undefined, null)).toBeNull()
  useEngines.setState({ active: LOCAL, engines: [] })
  useDrafts.getState().spend()
  withViewport(true, () => {
    expect(render({ target: createElement(MeshBar, { priv: false }) })).not.toContain('Mesh:')
  })
  withViewport(false, () => {
    expect(render({ target: createElement(MeshBar, { priv: false }) })).not.toContain('Mesh:')
  })

  // 1 paired mesh: silently defaults to it, no MeshBar row on phone or desktop/iPad.
  expect(resolveLocalMeshId(LOCAL, [m1], false, undefined, null)).toBe('m1')
  useEngines.setState({ active: LOCAL, engines: [m1] })
  withViewport(true, () => {
    expect(render({ target: createElement(MeshBar, { priv: false }) })).not.toContain('Mesh:')
  })
  withViewport(false, () => {
    expect(render({ target: createElement(MeshBar, { priv: false }) })).not.toContain('Mesh:')
  })

  // 2+ paired meshes on LOCAL: resolves to last active mesh (or first paired mesh), never unset.
  expect(activeMeshIdOf([m1, m2], LOCAL, 'm2')).toBe('m2')
  expect(activeMeshIdOf([m1, m2], LOCAL, null)).toBe('m1')
  expect(activeMeshIdOf([m1, m2], LOCAL, 'removed')).toBe('m1')
  expect(resolveLocalMeshId(LOCAL, [m1, m2], false, undefined, 'm2')).toBe('m2')
  expect(resolveLocalMeshId(LOCAL, [m1, m2], false, undefined, null)).toBe('m1')
  expect(resolveLocalMeshId(LOCAL, [m1, m2], false, 'removed', 'm2')).toBe('m2')
  expect(resolveLocalMeshId(LOCAL, [m1, m2], false, 'm1', 'm2')).toBe('m1')
  expect(resolveLocalMeshId(LOCAL, [m1, m2], false, null, 'm2')).toBeNull()
  // Private chats or remote active engines stay unscoped (remote engine behavior unchanged).
  expect(resolveLocalMeshId(LOCAL, [m1, m2], true, undefined, 'm2')).toBeUndefined()
  expect(resolveLocalMeshId('m1', [m1, m2], false, undefined, 'm1')).toBeUndefined()

  // Phone layout (390px / mobile): no "Choose mesh" UI and no MeshBar row even with 2+ paired meshes.
  withViewport(true, () => {
    const phoneHtml = render({ target: createElement(MeshBar, { priv: false, active: LOCAL, engines: [m1, m2], lastMesh: 'm2' }) })
    expect(phoneHtml).not.toContain('Choose mesh')
    expect(phoneHtml).not.toContain('Mesh:')
  })

  // Desktop / iPad layout: MeshBar is preselected with the active mesh, never blank or "Choose mesh…".
  withViewport(false, () => {
    const defaultHtml = render({ target: createElement(MeshBar, { priv: false, active: LOCAL, engines: [m1, m2] }) })
    expect(defaultHtml).not.toContain('Choose mesh')
    expect(defaultHtml).toContain('aria-label="Mesh: Work"')

    const lastMeshHtml = render({ target: createElement(MeshBar, { priv: false, active: LOCAL, engines: [m1, m2], lastMesh: 'm2' }) })
    expect(lastMeshHtml).not.toContain('Choose mesh')
    expect(lastMeshHtml).toContain('aria-label="Mesh: Home"')

    const staleHtml = render({ target: createElement(MeshBar, { priv: false, active: LOCAL, engines: [m1, m2], meshId: 'removed', lastMesh: 'm2' }) })
    expect(staleHtml).not.toContain('Choose mesh')
    expect(staleHtml).toContain('aria-label="Mesh: Home"')

    expect(render({ target: createElement(MeshBar, { priv: false, active: LOCAL, engines: [m1, m2], meshId: 'm1' }) })).toContain('aria-label="Mesh: Work"')
    expect(render({ target: createElement(MeshBar, { priv: false, active: LOCAL, engines: [m1, m2], meshId: null }) })).toContain('aria-label="Mesh: This device only"')
    expect(render({ target: createElement(MeshBar, { priv: true, active: LOCAL, engines: [m1, m2], lastMesh: 'm2' }) })).toContain('aria-label="Mesh: This device only"')
    expect(render({ target: createElement(MeshBar, { priv: false, active: 'm1', engines: [m1, m2] }) })).not.toContain('Mesh:')
  })
})

test('Shape A: default active mesh_id (and device-only null when 0 meshes or explicit) rides through createOptions and openDraftSession into create_session', async () => {
  useDraftTarget.setState({ engine: null, cwd: null, reuse: null })
  useDrafts.getState().spend()
  const m1 = meshRow('m1', 'Work Hub', 'Work')
  const m2 = meshRow('m2', 'Home Hub', 'Home')
  const calls: CreateSessionOptions[] = []
  const api = { create_session: async (o: CreateSessionOptions) => (calls.push(o), { session: 's-mesh' }), new_session: async () => 'plain' } as unknown as Api

  // 0 paired meshes: device-only, plain draft keeps using new_session() (no mesh_id).
  expect(resolveLocalMeshId(LOCAL, [], false, undefined, null)).toBeNull()
  expect('mesh_id' in createOptions(PLAIN_DRAFT)).toBe(false)
  expect((await openDraftSession(api)).id).toBe('plain')

  // 2+ paired meshes on LOCAL with no explicit draft override: carries active mesh_id automatically.
  const autoMeshId = resolveLocalMeshId(LOCAL, [m1, m2], false, undefined, 'm2')
  expect(autoMeshId).toBe('m2')
  await openDraftSession(api, createOptions({ ...PLAIN_DRAFT, meshId: autoMeshId }))
  expect(calls[0]).toMatchObject({ mesh_id: 'm2' })

  // Explicitly scoped to another paired mesh.
  expect(createOptions({ ...PLAIN_DRAFT, meshId: 'm1' })).toMatchObject({ mesh_id: 'm1' })
  useDrafts.getState().setCreate({ mesh_id: 'm1' })
  await openDraftSession(api, createOptions({ ...PLAIN_DRAFT, meshId: 'm1' }))
  expect(calls[1]).toMatchObject({ mesh_id: 'm1' })
  expect(useDrafts.getState().settings.create?.mesh_id).toBeUndefined()

  // Explicitly scoped to "This device only" (`mesh_id: null`).
  useDrafts.getState().setCreate({ mesh_id: null })
  await openDraftSession(api, createOptions({ ...PLAIN_DRAFT, meshId: null }))
  expect(calls[2]).toMatchObject({ mesh_id: null })
})

const syncRow = (peer: string, over: Partial<PeerSync> = {}): PeerSync => ({
  peer,
  up: true,
  head: 1000,
  acked: 0,
  behind_out: 1000,
  held: false,
  held_by_peer: false,
  ...over,
})

test('bootstrapping peers in machineRows: unready while acked === 0 / null, ready once acked > 0, held peers unaffected', () => {
  const bootstrapping = peerSyncById([
    syncRow('cloud', { acked: 0, head: 1000 }),
    syncRow('xeus', { acked: 0, head: 1000, held: true }),
    syncRow('studio', { acked: 0, head: 1000 }), // unreachable — stays offline
  ])
  const rows = machineRows(MESH, NOW, bootstrapping)
  // Cloud node is bootstrapping: disabled (`online: false`), marked `syncing: true`.
  expect(rows.find((r) => r.id === 'cloud')).toEqual({
    id: 'cloud',
    name: 'cloud-1',
    detail: 'Ubuntu · server',
    status: 'Syncing mesh history…',
    online: false,
    syncing: true,
    repos: [],
  })
  // Held older-schema peer is NOT marked syncing.
  expect(rows.find((r) => r.id === 'xeus')).toEqual({
    id: 'xeus',
    name: 'xeus',
    detail: 'Arch Linux · desktop',
    status: 'LAN',
    online: true,
    repos: ['/home/sky/Develop/theuth'],
  })
  // Unreachable peer stays offline (not syncing).
  expect(rows.find((r) => r.id === 'studio')).toEqual({
    id: 'studio',
    name: 'studio',
    detail: '',
    status: 'offline 3h',
    online: false,
    repos: [],
  })

  // Inline note for a draft targeting the syncing node.
  const note = syncingTargetNote(rows, 'cloud', false)
  expect(note).toBe('Waiting for cloud-1 to finish syncing mesh history…')
  expect(syncingTargetNote(rows, 'cloud', true)).toBeNull()
  expect(syncingTargetNote(rows, 'xeus', false)).toBeNull()
  expect(render({ syncingNote: note })).toContain('Waiting for cloud-1 to finish syncing mesh history…')

  // Once initial snapshot lands (`acked > 0`), flips back to online + via relay.
  const synced = peerSyncById([syncRow('cloud', { acked: 1000, head: 1000, behind_out: 0 })])
  const after = machineRows(MESH, NOW, synced)
  expect(after.find((r) => r.id === 'cloud')).toEqual({
    id: 'cloud',
    name: 'cloud-1',
    detail: 'Ubuntu · server',
    status: 'via relay',
    online: true,
    repos: [],
  })
  expect(syncingTargetNote(after, 'cloud', false)).toBeNull()
})


test('createOptions with a harness sets harness and drops native-only private retention, context memory, and native model/effort', () => {
  const withHarness = createOptions(
    { ...PLAIN_DRAFT, harness: 'omp', private: true, memory: 'log', project: 'lab' },
    { model: 'anthropic/claude-sonnet', effort: 'high' },
  )
  expect(withHarness).toMatchObject({
    retention: 'durable',
    project: 'lab',
    view: null,
    model: null,
    effort: null,
    harness: 'omp',
  })
  expect(withHarness.memory).toBeUndefined()
  const native = createOptions({ ...PLAIN_DRAFT, harness: null })
  expect(native.harness).toBeUndefined()
})

const REPORTS = { permission: true, session_load: true, turn_end: true }

test('harnessRows puts native theuth first followed by list_acp entries with description and status', () => {
  const rows = harnessRows([
    { name: 'omp', description: 'Oh My Pi', command: 'omp', args: [], auth_methods: [], reports: REPORTS, status: 'ok' },
    { name: 'antigravity', description: 'Antigravity ACP', command: 'antigravity-acp', args: [], auth_methods: [], reports: REPORTS, status: 'spawn failed: binary missing' },
  ])
  expect(rows).toEqual([
    { id: null, name: 'theuth', description: 'Native theuth session', status: null },
    { id: 'omp', name: 'omp', description: 'Oh My Pi', status: 'ok' },
    { id: 'antigravity', name: 'antigravity', description: 'Antigravity ACP', status: 'spawn failed: binary missing' },
  ])
})

test('pickHarness updates draft harness and clears native-only draft options; pickMachine resets harness', () => {
  useDraftTarget.setState({ engine: null, cwd: null, reuse: null })
  useDrafts.setState({
    pick: { model: 'anthropic/claude-sonnet', effort: 'high' },
    settings: { create: { retention: 'private', memory: 'endless', advisor: ['openai/o3', null], project: 'lab' } },
  })
  pickHarness('omp')
  expect(useDrafts.getState().settings.create).toMatchObject({ project: 'lab', harness: 'omp', retention: 'durable', view: null, advisor: null })
  expect(useDrafts.getState().settings.create?.memory).toBeUndefined()
  expect(useDrafts.getState().pick).toEqual({ model: null, effort: null })

  pickMachine('xeus')
  expect(useDrafts.getState().settings.create?.harness).toBeNull()

  pickHarness('claude-acp')
  expect(useDrafts.getState().settings.create?.harness).toBe('claude-acp')
  pickHarness(null)
  expect(useDrafts.getState().settings.create?.harness).toBeNull()
})

test('CreateOptions hides Private and Context mode picker and notices when a harness is chosen', () => {
  const html = render({ harness: 'omp', priv: true, memory: 'endless' })
  expect(html).not.toContain('aria-label="Private session"')
  expect(html).not.toContain('aria-label="Context mode"')
  expect(html).not.toContain('Older turns summarised into a zoomable tree.')
  expect(html).not.toContain('mode details')
  expect(html).not.toContain('Not stored on this machine')
  expect(html).toContain('aria-label="Project: None"')
})

test('HarnessBar renders a borderless Cpu + selected glyph icon button in new-chat and keeps the compact pill when compact', () => {
  const renderBar = (props: Parameters<typeof HarnessBar>[0]) =>
    renderToStaticMarkup(
      createElement(QueryClientProvider, {
        client: new QueryClient(),
        children: createElement(TooltipProvider, null, createElement(HarnessBar, props) as ReactNode),
      }),
    )
  expect(renderBar({ harness: null, entries: [] })).toBe('')
  const entries = [
    { name: 'omp', description: 'Oh My Pi', command: 'omp', args: [], auth_methods: [], reports: REPORTS, status: 'ok' },
  ]
  const theuthHtml = renderBar({ harness: null, entries })
  expect(theuthHtml).toContain('data-variant="ghost"')
  expect(theuthHtml).toContain('aria-label="Harness: theuth"')
  expect(theuthHtml).toContain('lucide-cpu')
  expect(theuthHtml).toContain('theta-glyph-rest')
  expect(theuthHtml).toContain('lucide-chevron-down')
  expect(theuthHtml).not.toContain('theta-glyph-eclipse')
  expect(theuthHtml).not.toContain('lucide-bot')
  expect(theuthHtml).not.toMatch(/>Harness</)
  expect(theuthHtml).not.toMatch(/>theuth</)

  const compactTheuth = renderBar({ harness: null, entries, compact: true })
  expect(compactTheuth).toContain('aria-label="Harness: theuth"')
  expect(compactTheuth).toContain('theta-glyph-rest')
  expect(compactTheuth).toContain('>theuth<')
  expect(compactTheuth).not.toContain('lucide-bot')

  const ompHtml = renderBar({ harness: 'omp', entries })
  expect(ompHtml).toContain('aria-label="Harness: omp"')
  expect(ompHtml).toContain('lucide-cpu')
  expect(ompHtml).not.toContain('theta-glyph')
  expect(ompHtml).not.toMatch(/>omp</)
})

test('MachineBar renders borderless icon-only Node (Box + chevron) and Folder (Folder + chevron) buttons', () => {
  const renderMachine = (props: Parameters<typeof MachineBar>[0]) => {
    const qc = new QueryClient()
    qc.setQueryData(taskKeys.mesh, MESH)
    return renderToStaticMarkup(
      createElement(QueryClientProvider, {
        client: qc,
        children: createElement(TooltipProvider, null, createElement(MachineBar, props) as ReactNode),
      }),
    )
  }
  const html = renderMachine({ priv: false, engine: null, cwd: null })
  expect(html).toMatch(/data-variant="ghost"[^>]*aria-label="Node: Sky&#x27;s MacBook"[^>]*>.*lucide-box.*lucide-chevron-down/s)
  expect(html).toMatch(/data-variant="ghost"[^>]*aria-label="Folder: default folder"[^>]*>.*lucide-folder.*lucide-chevron-down/s)
  expect(html).not.toMatch(/>Node</)
  expect(html).not.toMatch(/>Sky&#x27;s MacBook</)
  expect(html).not.toMatch(/>default folder</)

  const picked = renderMachine({ priv: false, engine: 'xeus', cwd: '/Users/sky/x' })
  expect(picked).toContain('aria-label="Node: xeus"')
  expect(picked).toContain('aria-label="Folder: ~/x"')
  expect(picked).not.toMatch(/>xeus</)
  expect(picked).not.toMatch(/>~\/x</)

  const privHtml = renderMachine({ priv: true, engine: 'xeus', cwd: null })
  expect(privHtml).toMatch(/disabled=""[^>]*aria-label="Node: xeus"/)
})

test('235 §D: CreateOptions shows Log ModeInfo when log is selected (without Switch to epochs), disables Log and falls back to Epochs when private', () => {
  const logHtml = render({ memory: 'log' })
  expect(logHtml).toContain('Older turns kept verbatim in a searchable local log.')
  expect(logHtml).toContain('Best when exact wording matters. Not available in private chats.')
  expect(logHtml).not.toContain('Switch to epochs')
  expect(logHtml).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Log<\/button>/)
  expect(logHtml).not.toMatch(/<button[^>]* disabled=""[^>]*>Log<\/button>/)

  const privLogHtml = render({ memory: 'log', priv: true })
  expect(privLogHtml).not.toContain('Older turns kept verbatim in a searchable local log.')
  expect(privLogHtml).toContain('Classic context windows, folded into a summary when full.')
  expect(privLogHtml).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Epochs<\/button>/)
  expect(privLogHtml).toMatch(/<button[^>]* disabled=""[^>]*title="Private sessions cannot use Log mode"[^>]*>Log<\/button>/)

  expect(render({ memory: 'log', harness: 'omp' })).not.toContain('Older turns kept verbatim in a searchable local log.')
  expect(render({ memory: 'epochs' })).not.toContain('Older turns kept verbatim in a searchable local log.')
})

test('CreateOptions centers its wrapping control row horizontally under the composer', () => {
  const html = render({})
  expect(html).toContain('class="mx-auto mt-2 w-full max-w-[768px] px-4 text-sm"')
  expect(html).toContain('class="flex min-h-7 flex-wrap items-center justify-center gap-1 text-fg-secondary"')
})

test('CreateOptions shows an icon-only Layers profile picker (IconPickerMenu) after target for theuth-harness chats and hides it for external harnesses', () => {
  const defaultHtml = render({ target: createElement('span', { 'data-test-target': '' }, 'target-chip') })
  expect(defaultHtml).toMatch(
    /data-test-target=""[^>]*>target-chip<\/span>.*data-variant="ghost"[^>]*aria-label="Profile: Everything"[^>]*>.*lucide-layers.*lucide-chevron-down/s,
  )
  expect(defaultHtml).not.toContain('data-active-dot=""')
  expect(defaultHtml).not.toMatch(/>Everything</)

  const pickedHtml = render({ profiles: ['coding'], onProfiles() {} })
  expect(pickedHtml).toMatch(/aria-label="Profile: Coding"[^>]*>.*lucide-layers[^"]*text-foreground.*data-active-dot=""/s)
  expect(pickedHtml).not.toMatch(/>Coding</)

  const stackedHtml = render({ profiles: ['coding', 'research'], onProfiles() {} })
  expect(stackedHtml).toContain('aria-label="Profile: Coding + Research"')
  expect(stackedHtml).toContain('data-active-dot=""')
  expect(stackedHtml).not.toMatch(/>Coding \+ Research</)

  const threeHtml = render({ profiles: ['coding', 'research', 'writing'], onProfiles() {} })
  expect(threeHtml).toContain('aria-label="Profile: Coding + Research + Writing"')
  expect(threeHtml).toContain('data-active-dot=""')
  expect(threeHtml).not.toMatch(/>3 profiles</)

  const harnessHtml = render({ harness: 'omp', profiles: ['coding'], onProfiles() {} })
  expect(harnessHtml).not.toContain('aria-label="Profile:')
})

test('profileChipLabel and toggleProfileSelection enforce the stacking rules', () => {
  expect(profileChipLabel([])).toBe('Everything')
  expect(profileChipLabel(['coding'])).toBe('Coding')
  expect(profileChipLabel(['coding', 'research'])).toBe('Coding + Research')
  expect(profileChipLabel(['coding', 'research', 'writing'])).toBe('3 profiles')
  expect(profileChipLabel(['coding', 'research', 'writing', 'minimal'])).toBe('4 profiles')

  // Ticking any profile unticks Everything; ticking another stacks.
  expect(toggleProfileSelection([], 'coding')).toEqual(['coding'])
  expect(toggleProfileSelection(['coding'], 'research')).toEqual(['coding', 'research'])
  // Unticking one keeps the other; clearing all returns to Everything (undefined).
  expect(toggleProfileSelection(['coding', 'research'], 'coding')).toEqual(['research'])
  expect(toggleProfileSelection(['research'], 'research')).toBeUndefined()
  // Ticking Everything clears all stacked profiles.
  expect(toggleProfileSelection(['coding', 'research'], 'everything')).toBeUndefined()
})

test('createOptions and openDraftSession forward chosen profiles into create_session, omit them for Everything, and drop them for external harnesses', async () => {
  expect('profiles' in createOptions(PLAIN_DRAFT)).toBe(false)
  expect('profiles' in createOptions({ ...PLAIN_DRAFT, profiles: [] })).toBe(false)
  expect(createOptions({ ...PLAIN_DRAFT, profiles: ['coding'] })).toMatchObject({ profiles: ['coding'] })
  expect(createOptions({ ...PLAIN_DRAFT, profiles: ['coding', 'research'] })).toMatchObject({ profiles: ['coding', 'research'] })
  expect('profiles' in createOptions({ ...PLAIN_DRAFT, harness: 'omp', profiles: ['coding'] })).toBe(false)

  const calls: CreateSessionOptions[] = []
  const api = { create_session: async (o: CreateSessionOptions) => (calls.push(o), { session: 's-prof' }), new_session: async () => 'plain' } as unknown as Api
  useDrafts.getState().setCreate({ profiles: ['coding'] })
  await openDraftSession(api, createOptions({ ...PLAIN_DRAFT, profiles: ['coding'] }))
  expect(calls[0]).toMatchObject({ profiles: ['coding'] })
  expect(useDrafts.getState().settings.create?.profiles).toBeUndefined()
})
