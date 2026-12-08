// Shared DeckView fixtures: a live deck with one note section, and a `DeckLiveState` stub around it.
import { vi } from 'vitest'
import type { DeckDetail, ScriptRevision } from './types'
import type { DeckLiveState } from './useDeckLive'

export const DECK_UUID = '550e8400-e29b-41d4-a716-446655440000'
export const SECTION_UUID = '11111111-2222-3333-4444-555555555555'
export const SESSION_UUID = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'
export const OWNER_UUID = '99999999-8888-7777-6666-555555555555'

export function makeScript(overrides: Partial<ScriptRevision> = {}): ScriptRevision {
  return {
    deck_id: DECK_UUID,
    rev: 3,
    code: 'async def on_step():\n    deck_emit({"ok": True})',
    code_sha256: 'codehash-3',
    revision_sha256: 'revhash-3',
    declared_actions: [],
    mode: 'streaming',
    interval_secs: 30,
    schedule_cron: null,
    status: 'approved',
    proposed_by: `owner:${OWNER_UUID}`,
    approved_by: `owner:${OWNER_UUID}`,
    approved_at: '2026-11-30T10:00:00Z',
    change_summary: 'Collect metrics every 30 s',
    created_at: '2026-11-30T09:59:00Z',
    ...overrides,
  }
}

export function makeDetail(overrides: Partial<DeckDetail> = {}): DeckDetail {
  return {
    doc: {
      doc_id: DECK_UUID,
      title: 'Production Health',
      description: 'Core API latency and error budget',
      layout: 'grid',
      columns: 12,
      focus: null,
      script_ref: { active_rev: 3, pending_rev: null, mode: 'streaming', schedule: null, updated_at: Date.now() - 15_000 },
      sections: [
        {
          id: SECTION_UUID,
          alias: 'a1b2c3d4',
          kind: 'note',
          title: 'Status Summary',
          content: 'State: **{{status|unknown}}**',
          col_span: 12,
          data_key: null,
          archived: false,
          rev: 2,
          rank: 1,
          created_at: Date.now() - 60_000,
          created_by: `owner:${OWNER_UUID}`,
          updated_at: Date.now() - 12_000,
          updated_by: `owner:${OWNER_UUID}`,
        },
      ],
      archived_sections: [
        {
          id: 'arch-sec-1',
          alias: 'deadbeef',
          kind: 'note',
          title: 'Legacy Notes',
          content: 'Old',
          col_span: 6,
          data_key: null,
          archived: true,
          rev: 4,
          rank: 2,
          created_at: Date.now() - 120_000,
          created_by: `owner:${OWNER_UUID}`,
          updated_at: Date.now() - 30_000,
          updated_by: `owner:${OWNER_UUID}`,
        },
      ],
    },
    runtime: {
      deck_id: DECK_UUID,
      session_id: SESSION_UUID,
      state: 'streaming',
      run_epoch: 1,
      active_rev: 3,
      pending_rev: null,
      stale: false,
      last_ok_snapshot_id: 'snap-1',
      last_ok_at: new Date(Date.now() - 10_000).toISOString(),
      last_error: null,
      last_error_at: null,
      consecutive_failures: 0,
      step_count: 12,
      checkout_alive: true,
    },
    active_script: makeScript(),
    pending_script: null,
    last_snapshot: null,
    live_frame: {
      deck_id: DECK_UUID,
      script_rev: 3,
      run_epoch: 1,
      seq: 5,
      data: { status: 'healthy' },
      emitted_at: new Date(Date.now() - 10_000).toISOString(),
    },
    ...overrides,
  }
}

export function makeStub(detail: DeckDetail, overrides: Partial<DeckLiveState> = {}): DeckLiveState {
  return {
    detail,
    isPending: false,
    isError: false,
    error: null,
    runtime: detail.runtime,
    lastSnapshot: detail.last_snapshot ?? null,
    liveFrame: detail.live_frame ?? null,
    activeData: detail.live_frame?.data ?? detail.last_snapshot?.data ?? null,
    pendingApproval: null,
    lastResult: null,
    actionBusy: false,
    controlBusy: false,
    refetch: vi.fn(),
    invokeAction: vi.fn(async () => null),
    controlRuntime: vi.fn(async () => {}),
    approveScript: vi.fn(async () => null),
    rejectScript: vi.fn(async () => null),
    setTrust: vi.fn(async () => null),
    resolveApproval: vi.fn(async () => {}),
    sectionAdd: vi.fn(async () => detail.doc.sections[0]!),
    sectionPatch: vi.fn(async () => detail.doc.sections[0]!),
    sectionMove: vi.fn(async () => []),
    sectionArchive: vi.fn(async () => detail.doc.sections[0]!),
    sectionHistory: vi.fn(async () => []),
    focusSection: vi.fn(async () => {}),
    setSchedule: vi.fn(async () => true),
    sectionDelete: vi.fn(async () => true),
    archivedPurge: vi.fn(async () => true),
    renameDeck: vi.fn(async () => {}),
    capabilities: { scheduleSet: true, sectionDelete: true, archivedPurge: true },
    ...overrides,
  }
}
