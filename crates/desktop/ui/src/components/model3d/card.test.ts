import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import { ArtifactCard } from '@/components/chat/ArtifactCard'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { active } from '@/store/engine-scope'
import { type Entry, useSessions } from '@/store/sessions'
import { Model3DView } from './Model3DView'
import { resetWebGL2ProbeCache } from './fallback'

const api = vi.hoisted(() => ({
  get_artifact: vi.fn(),
  get_attachment: vi.fn(),
  list_secret_connections: vi.fn(async () => []),
}))
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
const resolveFileMock = vi.hoisted(() => vi.fn((_api: unknown, path: string) => `asset://local${path}`))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  useNavigate: () => vi.fn(),
}))
vi.mock('@/lib/notify', () => ({ notify: toast }))
vi.mock('@/components/hud/queries', () => ({ useMarkShown: () => {} }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/files', async (original) => ({
  ...(await original<typeof import('@/lib/files')>()),
  resolveFile: resolveFileMock,
}))

afterEach(() => {
  vi.clearAllMocks()
  resetWebGL2ProbeCache()
})

type Tool = Extract<Entry, { kind: 'tool' }>
const S = 'sess-3d'

function modelArtifact(overrides: Partial<Omit<Artifact, 'kind'>> = {}): Artifact {
  return {
    id: 'm1',
    session: S,
    call_id: 'call-m1',
    name: 'flange.glb',
    title: 'Flange',
    // 236-MIRROR(P1): wire kind "model" before bindings regenerate
    kind: 'model' as unknown as Artifact['kind'],
    mime: 'model/gltf-binary',
    bytes: 36696,
    version: 1,
    path: '/data/artifacts/flange.glb',
    source: '/data/artifacts/flange.source.forma',
    preview: '/data/artifacts/flange.preview.png',
    pages: null,
    origin: null,
    created_at: 0,
    ...overrides,
  }
}

const showTool: Tool = {
  id: 'e-m1',
  kind: 'tool',
  callId: 'call-m1',
  name: 'show',
  args: { path: '/tmp/forma-scout/out/flange.glb' },
  pending: false,
  child: false,
  result: { output: 'shown flange.glb', isError: false, files: [] },
}

function renderCard(artifact: Artifact): string {
  const st = useSessions.getState()
  st.setArtifacts(S, [artifact])
  // Server rendering reads Zustand's getInitialState; mirror live state (same pattern as ArtifactCard.private.test.ts).
  const store = active().sessions
  Object.assign(store, { getInitialState: store.getState })
  const qc = new QueryClient()
  return renderToStaticMarkup(
    createElement(
      QueryClientProvider,
      { client: qc },
      createElement(TooltipProvider, null, createElement(ArtifactCard, { tool: showTool, session: S })),
    ),
  )
}

test('ArtifactCard renders preview.png thumbnail for a model artifact', () => {
  const html = renderCard(modelArtifact())
  expect(html).toContain('<img src="asset://local/data/artifacts/flange.preview.png"')
  expect(html).toContain('Flange')
  expect(html).toContain('flange.glb · MODEL')
})

test('ArtifactCard derives <stem>.preview.png sidecar when Artifact.preview is null', () => {
  const html = renderCard(modelArtifact({ preview: null }))
  expect(html).toContain('<img src="asset://local/data/artifacts/flange.preview.png"')
})

test('Model3DView renders the preview.png fallback with reason when WebGL2 is unavailable', () => {
  resetWebGL2ProbeCache()
  const html = renderToStaticMarkup(
    createElement(Model3DView, {
      artifact: '/data/artifacts/flange.glb',
      name: 'flange.glb',
    }),
  )
  expect(html).toContain('WebGL2 is unavailable')
  expect(html).toContain('<img src="asset://local/data/artifacts/flange.preview.png"')
})
