// `-` prefix: the router plugin skips it (not a route), vitest still runs it.
import '../components/settings/test-dom'
import { describe, expect, it } from 'vitest'
import { type Lens, MAIN_LENS } from '@/lib/lens'
import { classifySessionRoute } from './c.$session'

const ALPHA: Lens = { id: 'ws-alpha', name: 'Alpha', status: 'active', projects: ['Client A'] }

describe('classifySessionRoute (233 m12b)', () => {
  it('mounts immediately in Main, for drafts, or when session is already a leaf', () => {
    expect(
      classifySessionRoute({
        activeLens: MAIN_LENS,
        session: 's-unknown',
        leaves: [],
        sessions: [],
        rpcPending: false,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'mount' })

    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 'draft:123',
        leaves: [],
        sessions: [],
        rpcPending: false,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'mount' })

    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-open',
        leaves: ['s-open'],
        sessions: [],
        rpcPending: false,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'mount' })
  })

  it('waits while sessions list is unloaded, and routes cross-space when cached project is outside active Space', () => {
    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-1',
        leaves: ['s-a'],
        sessions: undefined,
        rpcPending: false,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'wait' })

    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-1',
        leaves: ['s-a'],
        sessions: [{ id: 's-1', parent: null, project: 'Client A' }],
        rpcPending: false,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'mount' })

    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-2',
        leaves: ['s-a'],
        sessions: [{ id: 's-2', parent: null, project: 'Client B' }],
        rpcPending: false,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'cross-space', project: 'Client B' })
  })

  it('when absent from loaded sessions cache, waits for session RPC instead of mutating active Space, then mounts/switches/peeks', () => {
    // 1. Loaded sessions list does not include `s-missing`, RPC not yet settled -> MUST wait (never mount).
    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-missing',
        leaves: ['s-a'],
        sessions: [{ id: 's-a', parent: null, project: 'Client A' }],
        rpcPending: true,
        rpcSettled: false,
        rpcProject: undefined,
      }),
    ).toEqual({ kind: 'wait' })

    // 2. RPC resolves to a project inside active Space -> mounts cleanly.
    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-missing',
        leaves: ['s-a'],
        sessions: [{ id: 's-a', parent: null, project: 'Client A' }],
        rpcPending: false,
        rpcSettled: true,
        rpcProject: 'Client A',
      }),
    ).toEqual({ kind: 'mount' })

    // 3. RPC resolves to a project outside active Space -> cross-space with that project.
    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-missing',
        leaves: ['s-a'],
        sessions: [{ id: 's-a', parent: null, project: 'Client A' }],
        rpcPending: false,
        rpcSettled: true,
        rpcProject: 'Client B',
      }),
    ).toEqual({ kind: 'cross-space', project: 'Client B' })

    // 4. RPC fails or returns null project (unknown/Unfiled) -> cross-space with null (opens as Peek).
    expect(
      classifySessionRoute({
        activeLens: ALPHA,
        session: 's-missing',
        leaves: ['s-a'],
        sessions: [{ id: 's-a', parent: null, project: 'Client A' }],
        rpcPending: false,
        rpcSettled: true,
        rpcProject: null,
      }),
    ).toEqual({ kind: 'cross-space', project: null })
  })
})
