import { describe, expect, test } from 'vitest'
import type { NodeStage, StageId, StageRec } from '@/lib/node-stage'
import type { NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import type { UpdateWindow } from '@/store/update-window'
import { OWNER_ONLY, type RowInput, STORE_TEXT, compareVersions, deriveRow, howItUpdates, isIosNode, newestVersion, pullCommand } from './node-update'

const NOW = 1_700_000_000_000
const MIN = 60_000

const status = (o: Partial<NodeUpdateStatus> = {}): NodeUpdateStatus => ({
  peer: 'mac',
  name: 'mac-studio',
  state: 'up_to_date',
  current_version: '2.44.1',
  latest_version: null,
  applied: false,
  install_kind: 'macos_app',
  can_update: true,
  ...o,
})
const win = (o: Partial<UpdateWindow> = {}): UpdateWindow => ({
  peer: 'mac',
  name: 'mac-studio',
  from: '2.44.1',
  to: '2.44.2',
  startedAt: NOW,
  deadline: NOW + 10 * MIN,
  engine: null,
  acked: false,
  ...o,
})
const rec = (stage: StageId, o: Partial<StageRec> = {}): StageRec => ({ stage, version: '2.44.1', target_version: '2.44.2', error: null, at_ms: NOW + 1_000, ...o })
const known = (last: StageRec): NodeStage => ({ state: 'known', stage_id: 'u1', last, history: [last], updated_ms: last.at_ms })
const row = (o: Partial<RowInput> = {}) => deriveRow({ status: status(), isSelf: false, now: NOW, owner: true, fmtTime: (ms) => `@${ms - NOW}`, ...o })

describe('a node outside any update window', () => {
  test('available: one primary Update with the helper line', () => {
    const m = row({ status: status({ state: 'available', latest_version: '2.44.2' }) })
    expect(m.kind).toBe('available')
    expect(m.version).toBe('v2.44.1')
    expect(m.chip).toEqual({ text: 'v2.44.2 available', tone: 'info' })
    expect(m.actions).toEqual(['update'])
    expect(m.helper).toBe('Installs v2.44.2 and restarts the node.')
  })

  test('applied (staged, awaiting restart): Restart now, the same verb, no second install call', () => {
    const m = row({ status: status({ state: 'applied', applied: true, latest_version: '2.44.2' }) })
    expect(m.kind).toBe('applied')
    expect(m.actions).toEqual(['restart'])
    expect(m.chip?.text).toContain('v2.44.2')
  })

  test('up to date: ok chip, no action', () => {
    const m = row({ status: status({ current_version: '2.44.2', latest_version: '2.44.2' }) })
    expect(m).toMatchObject({ kind: 'up_to_date', chip: { text: 'Up to date', tone: 'ok' }, actions: [] })
  })

  test("can't update: the engine's reason is the note, there are no buttons, the newer version is still shown", () => {
    const reason = "Can't update remotely: it runs in a container; pull the new image and recreate it."
    const m = row({ status: status({ state: 'available', latest_version: '2.44.2', can_update: false, reason, install_kind: 'container' }) })
    expect(m).toMatchObject({ kind: 'blocked', note: reason, actions: [] })
    expect(m.chip?.text).toBe('v2.44.2 available')
  })

  test("can't update without a reason still says so", () => {
    expect(row({ status: status({ can_update: false }) }).note).toBe("This node can't be updated remotely.")
  })

  test('offline is a warning, not an error, and offers nothing', () => {
    const m = row({ status: status({ state: 'unreachable', can_update: false, reason: 'unreachable: peer is offline' }) })
    expect(m).toMatchObject({ kind: 'offline', chip: { text: 'Offline', tone: 'warn' }, actions: [] })
    expect(m.note).not.toContain('unreachable:')
  })

  test('an iOS or iPadOS node updates through the store; the device can still trigger the others', () => {
    for (const os of ['ios', 'iOS', 'iPadOS']) {
      expect(row({ status: status({ state: 'available', latest_version: '2.44.2', can_update: false }), os })).toMatchObject({ kind: 'store', note: STORE_TEXT, actions: [] })
    }
    // This device's own engine, when the mesh stats do not name its OS.
    expect(row({ status: status(), isSelf: true, ios: true }).note).toBe(STORE_TEXT)
    expect(isIosNode('macOS')).toBe(false)
    expect(isIosNode('')).toBe(false)
  })

  test('non-owner: version and badge shown, buttons withheld, the row says who can', () => {
    const m = row({ status: status({ state: 'available', latest_version: '2.44.2' }), owner: false })
    expect(m).toMatchObject({ kind: 'available', version: 'v2.44.1', actions: [], ownerOnly: true })
    expect(m.chip?.text).toBe('v2.44.2 available')
    expect(OWNER_ONLY).toBe('Only the owner can update nodes.')
    // Nothing to withhold on a row that has no action.
    expect(row({ owner: false }).ownerOnly).toBe(false)
  })

  test('a status that says updating (someone else pressed it) shows progress without a window', () => {
    expect(row({ status: status({ state: 'updating' }) })).toMatchObject({ kind: 'updating', step: 'installing', live: true })
  })
})

describe('inside an update window', () => {
  test('in progress: Updating, the stepper follows the stage feed and never goes back', () => {
    const w = win()
    expect(row({ win: w }).step).toBe('downloading')
    const walk: [StageId, string][] = [
      ['downloading', 'downloading'],
      ['installing', 'installing'],
      ['restarting', 'restarting'],
      ['starting', 'restarting'],
    ]
    for (const [stage, step] of walk) expect(row({ win: w, stage: known(rec(stage)) }).step).toBe(step)
    const m = row({ win: w, stage: known(rec('installing')) })
    expect(m).toMatchObject({ kind: 'updating', chip: { text: 'Updating', tone: 'info' }, live: true, version: 'v2.44.1 → v2.44.2', actions: [] })
    // The status saying 'updating' alone reaches Installing (Verifying is passed on the way); an older stage does not pull it back.
    expect(row({ win: w, status: status({ state: 'updating' }), stage: known(rec('downloading')) }).step).toBe('installing')
  })

  test('an engine that acked its restart is Restarting', () => {
    expect(row({ win: win({ acked: true }) })).toMatchObject({ kind: 'restarting', step: 'restarting', chip: { text: 'Restarting' } })
  })

  test('restarting while unreachable: Restarting, never Offline, never an error', () => {
    const m = row({ win: win({ acked: true }), status: status({ state: 'unreachable', can_update: false, reason: 'unreachable: peer is offline' }) })
    expect(m).toMatchObject({ kind: 'restarting', chip: { text: 'Restarting', tone: 'info' }, step: 'restarting' })
    expect(m.note).toContain('Not an error')
    expect(JSON.stringify(m)).not.toMatch(/Offline|unreachable|"bad"/)
    // Even before the node acked: a node that went quiet inside its window is restarting.
    expect(row({ win: win(), status: status({ state: 'unreachable', can_update: false }) }).kind).toBe('restarting')
  })

  test('the stage feed saying ready is not enough: the node must answer on the target version', () => {
    const m = row({ win: win({ acked: true }), status: status({ state: 'unreachable' }), stage: known(rec('ready')) })
    expect(m.kind).toBe('restarting')
  })

  test('success: answering on the target version is Rejoined, in the ok tone', () => {
    const m = row({ win: win({ acked: true }), status: status({ current_version: '2.44.2', latest_version: '2.44.2' }) })
    expect(m).toMatchObject({ kind: 'rejoined', chip: { text: 'Rejoined on v2.44.2', tone: 'ok' }, step: 'rejoined', note: 'Updated at @0.' })
  })

  test('a settled window keeps showing its result for a while, then the row is an ordinary one again', () => {
    const settled = win({ settled: { kind: 'rejoined', at: NOW, version: '2.44.2' } })
    const after = status({ current_version: '2.44.2', latest_version: '2.44.2' })
    expect(row({ win: settled, status: after, now: NOW + MIN }).kind).toBe('rejoined')
    expect(row({ win: settled, status: after, now: NOW + 6 * MIN }).kind).toBe('up_to_date')
  })

  test('failed: the old version answers and the stage says failed; the stage error is the text, Try again the action', () => {
    const m = row({ win: win({ acked: true }), stage: known(rec('failed', { error: 'Signature check failed for the downloaded release.' })) })
    expect(m).toMatchObject({ kind: 'failed', chip: { text: 'Update failed', tone: 'bad' }, note: 'Signature check failed for the downloaded release.', actions: ['again'] })
  })

  test('failed without an error text still explains itself', () => {
    expect(row({ win: win(), stage: known(rec('failed')) }).note).toMatch(/old version is still running/)
  })

  test("a failed record of an earlier attempt, or for another version, is not this attempt's", () => {
    const earlier = rec('failed', { at_ms: NOW - 3_600_000, error: 'old news' })
    expect(row({ win: win(), stage: known(earlier) }).kind).toBe('updating')
    const other = rec('failed', { target_version: '2.40.0', error: 'another release' })
    expect(row({ win: win(), stage: known(other) }).kind).toBe('updating')
  })

  test('a failed record does not outvote a node that is on the target version', () => {
    expect(row({ win: win(), status: status({ current_version: '2.44.2' }), stage: known(rec('failed')) }).kind).toBe('rejoined')
  })

  test('timeout names the last stage the node reported and when', () => {
    const m = row({ win: win({ acked: true }), now: NOW + 10 * MIN, status: status({ state: 'unreachable' }), stage: known(rec('installing', { at_ms: NOW + 3_000 })) })
    expect(m).toMatchObject({ kind: 'timeout', chip: { text: 'No word', tone: 'warn' }, actions: ['retry', 'wait'] })
    expect(m.note).toBe('No word since Installing at @3000. It may still be starting.')
  })

  test('timeout with no stage feed counts from the press, as Restarting', () => {
    const m = row({ win: win({ acked: true }), now: NOW + 11 * MIN, status: status({ state: 'unreachable' }) })
    expect(m.kind).toBe('timeout')
    expect(m.note).toBe('No word since Restarting at @0. It may still be starting.')
  })

  test('a node that comes back after the window ran out is still a success', () => {
    expect(row({ win: win({ acked: true }), now: NOW + 30 * MIN, status: status({ current_version: '2.44.2' }) }).kind).toBe('rejoined')
  })

  test('timeout and failure give the owner buttons and a non-owner none', () => {
    expect(row({ win: win(), now: NOW + 11 * MIN, owner: false })).toMatchObject({ kind: 'timeout', actions: [], ownerOnly: true })
    expect(row({ win: win(), stage: known(rec('failed')), owner: false })).toMatchObject({ kind: 'failed', actions: [], ownerOnly: true })
  })

  test('the only node this device talks to, restarting: no error state at any point of the walk, and it ends Rejoined', () => {
    // The phone's one engine: its socket is down for the restart, so the poll cannot answer; the window and the relay's stage say where it is.
    const w = win({ engine: 'engine-1', peer: '' })
    const acked = { ...w, acked: true }
    const down = status({ peer: '', state: 'available', latest_version: '2.44.2' })
    const seen = [
      row({ win: w, status: down }),
      row({ win: w, status: down, stage: known(rec('installing')) }),
      row({ win: acked, status: down, stage: known(rec('restarting')) }),
      row({ win: acked, status: down, stage: known(rec('starting')) }),
      row({ win: acked, status: down, stage: known(rec('ready')) }),
      row({ win: acked, status: status({ peer: '', current_version: '2.44.2' }) }),
    ]
    expect(seen.map((m) => m.kind)).toEqual(['updating', 'updating', 'restarting', 'restarting', 'restarting', 'rejoined'])
    for (const m of seen) expect(['bad', 'warn']).not.toContain(m.chip?.tone)
  })
})

describe('status against the latest release, not against the other nodes', () => {
  test('compareVersions: numeric parts, optional v, a pre-release before its release', () => {
    expect(compareVersions('2.49.1', '2.48.0')).toBe(1)
    expect(compareVersions('v2.48.0', '2.48.0')).toBe(0)
    expect(compareVersions('2.10.0', '2.9.9')).toBe(1)
    expect(compareVersions('2.49.0-rc.1', '2.49.0')).toBe(-1)
    expect(compareVersions('2.49.0-rc.10', '2.49.0-rc.2')).toBe(1)
    expect(newestVersion([null, '2.48.0', undefined, ' ', '2.49.1', '2.10.0'])).toBe('2.49.1')
    expect(newestVersion([null, undefined])).toBeNull()
  })

  test('a node whose own check says up to date is not green when the mesh has seen a newer release', () => {
    // The whole mesh agrees on 2.48.0, but one updater saw 2.49.1: every node is behind.
    const m = row({ status: status({ state: 'up_to_date', current_version: '2.48.0' }), latest: '2.49.1' })
    expect(m.kind).toBe('available')
    expect(m.chip).toEqual({ text: 'v2.49.1 available', tone: 'info' })
    expect(m.actions).toEqual(['update'])
    // Without a latest anywhere, or already on it, it stays up to date.
    expect(row({ status: status({ current_version: '2.48.0' }) }).chip).toEqual({ text: 'Up to date', tone: 'ok' })
    expect(row({ status: status({ current_version: '2.49.1' }), latest: '2.49.1' }).chip).toEqual({ text: 'Up to date', tone: 'ok' })
    // A node ahead of what the others saw is not "behind".
    expect(row({ status: status({ current_version: '2.50.0' }), latest: '2.49.1' }).kind).toBe('up_to_date')
  })

  test('a node that cannot update itself remotely still says it is behind (no action)', () => {
    const blocked = status({ current_version: '2.48.0', can_update: false, reason: 'managed by its image: redeploy the container', install_kind: 'container' })
    expect(row({ status: blocked, latest: '2.49.1' })).toMatchObject({ kind: 'blocked', chip: { text: 'v2.49.1 available', tone: 'info' }, actions: [] })
    expect(row({ status: blocked, latest: '2.48.0' }).chip).toEqual({ text: 'Up to date', tone: 'ok' })
  })

  test('how it updates, in plain words', () => {
    const tauri = 'update_apply is disabled in the desktop app bundle (Tauri owns updates)'
    const how = (o: Partial<NodeUpdateStatus>, isSelf = false, ios = false) => howItUpdates(status(o), { isSelf, ios }).text
    expect(how({ can_update: true })).toBe('Updates from here, then restarts')
    expect(how({ can_update: false, reason: tauri }, true)).toBe('In-app updater')
    expect(how({ can_update: false, reason: tauri, name: 'P50', install_kind: 'windows' })).toBe('The desktop app updates itself on P50')
    expect(how({ can_update: false, install_kind: 'container', reason: 'managed by its image: redeploy the container' })).toBe('Container image: redeploy it')
    expect(how({ state: 'unreachable', can_update: false })).toBe("Checks when it's back")
    expect(how({ can_update: false, install_kind: null }, false, true)).toBe(STORE_TEXT)
    expect(how({ can_update: false, reason: 'Homebrew Cellar is not writable; run `brew upgrade theuth` manually' })).toBe('Homebrew Cellar is not writable; run `brew upgrade theuth` manually')
    expect(pullCommand('v2.49.1')).toBe('docker pull ghcr.io/basedatum/theuth/engine:2.49.1')
  })
})
