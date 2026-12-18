// Settings › Compute › Updates: what one node's row says. Pure: the node's `NodeUpdateStatus`, the update window this
// device opened for it, the stage the node reported through the relay and who is looking go in; the row goes out.
//
// Rules the row keeps:
//  - Inside an open window a node that stops answering is "Restarting", never "Offline" and never an error.
//  - The stepper is Downloading → Verifying → Installing → Restarting → Rejoined. The stage feed has no separate
//    "verifying" (the engine verifies before it installs), so it is shown done as soon as "installing" is reached and
//    current only while nothing past "downloading" is known. Sources are merged and the step never goes backwards:
//    the stage feed (downloading, installing, restarting|starting, ready), `node_update_status` 'updating' (at least
//    installing), `update_apply` answering `restarting` (at least restarting), an unreachable node (restarting).
//  - Rejoined = the node answers on the target version. Failed = a stage record of this attempt says 'failed' and the
//    node is not on the target version. Neither depends on the window's clock; only "No word" does.

import type { NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import { type NodeStage, STAGE_LABEL, type StageRec } from '@/lib/node-stage'
import { RESULT_TTL_MS, type UpdateWindow } from '@/store/update-window'

export const STEPS = ['downloading', 'verifying', 'installing', 'restarting', 'rejoined'] as const
export type Step = (typeof STEPS)[number]
export const STEP_LABEL: Record<Step, string> = {
  downloading: 'Downloading',
  verifying: 'Verifying',
  installing: 'Installing',
  restarting: 'Restarting',
  rejoined: 'Rejoined',
}

export type RowKind =
  | 'available'
  | 'applied'
  | 'up_to_date'
  | 'blocked'
  | 'store'
  | 'offline'
  | 'updating'
  | 'restarting'
  | 'rejoined'
  | 'failed'
  | 'timeout'

export type Tone = 'info' | 'ok' | 'warn' | 'bad' | 'plain'
export type RowAction = 'update' | 'restart' | 'retry' | 'again' | 'wait'

/** Clock skew allowed between this device and the node when matching a stage record to this attempt. */
const SKEW_MS = 120_000

export const OWNER_ONLY = 'Only the owner can update nodes.'
export const STORE_TEXT = 'Updates through the App Store / TestFlight.'

export type RowInput = {
  status: NodeUpdateStatus
  /** `EngineStats.os` / `os_name` of the node, when the mesh status lists it. */
  os?: string
  /** The node is the engine this device's mesh view runs on. */
  isSelf: boolean
  /** An iOS/iPadOS node by other means (this very device's own engine). */
  ios?: boolean
  win?: UpdateWindow
  stage?: NodeStage
  now: number
  /** `false` once the engine has refused an owner-only call from this viewer. */
  owner: boolean
  /** The text after a failed `update_apply` call that never started an update. */
  startError?: string | null
  /** The latest release anywhere in the mesh (the newest `latest_version` any node's updater saw); a node behind it is not up to date. */
  latest?: string | null
  /** `hh:mm` for a Unix ms; injectable so tests do not depend on the zone. */
  fmtTime?: (ms: number) => string
}

export type RowModel = {
  peer: string
  name: string
  kind: RowKind
  /** `v2.44.1`, or `v2.44.1 → v2.44.2` while a window is open. */
  version: string | null
  chip: { text: string; tone: Tone } | null
  /** The second line: why it cannot update, where it updates, what it is waiting for. */
  note: string | null
  /** Short helper under the primary button. */
  helper: string | null
  step: Step | null
  actions: RowAction[]
  /** The viewer may not act: buttons are absent and the section says who can. */
  ownerOnly: boolean
  /** The row is a live region (a window is open or just finished). */
  live: boolean
}

export const hhmm = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false })

const stripV = (v: string) => v.trim().replace(/^v/i, '')
export const vee = (v: string | null | undefined): string | null => (v ? `v${stripV(v)}` : null)
export const sameVersion = (a: string | null | undefined, b: string | null | undefined): boolean => !!a && !!b && stripV(a) === stripV(b)

/** iOS and iPadOS nodes, from `EngineStats.os` (`ios`) or the display name (`iOS`, `iPadOS`, `iPhone`). */
export const isIosNode = (os?: string | null): boolean => /^(ios|ipados)$|iphone|ipad|^ios\b/i.test((os ?? '').trim())

/** The newest record of this attempt, or none when the feed is `unknown` or still shows an earlier attempt. */
export function currentRec(stage: NodeStage | undefined, win: UpdateWindow | undefined): StageRec | null {
  if (!stage || stage.state !== 'known' || !win) return null
  const rec = stage.last
  if (rec.at_ms < win.startedAt - SKEW_MS) return null
  if (rec.target_version && win.to && !sameVersion(rec.target_version, win.to)) return null
  return rec
}

const stageStep = (s: StageRec['stage']): Step | null =>
  s === 'downloading' ? 'downloading' : s === 'installing' ? 'installing' : s === 'restarting' || s === 'starting' ? 'restarting' : s === 'ready' ? 'rejoined' : null

const furthest = (a: Step, b: Step | null): Step => (b && STEPS.indexOf(b) > STEPS.indexOf(a) ? b : a)

function stepOf(i: RowInput, win: UpdateWindow, rec: StageRec | null): Step {
  let step: Step = 'downloading'
  if (rec) step = furthest(step, stageStep(rec.stage))
  if (i.status.state === 'updating') step = furthest(step, 'installing')
  if (i.status.state === 'unreachable' || win.acked) step = furthest(step, 'restarting')
  // A node that answers again on the target version is the Rejoined step; the stage feed's `ready` alone is not
  // enough (the node may still be starting), so it is capped one step short until the status agrees.
  return step === 'rejoined' && !sameVersion(i.status.current_version, win.to) ? 'restarting' : step
}

/** The stage in words for the banner and the "No word" line: the feed's own word when it has one. */
export function stageWord(i: Pick<RowInput, 'stage' | 'win'>, step: Step): string {
  const rec = currentRec(i.stage, i.win)
  return rec ? STAGE_LABEL[rec.stage] : STEP_LABEL[step]
}

const FAILED_FALLBACK = 'The update did not finish; the old version is still running.'

export function deriveRow(i: RowInput): RowModel {
  const { status, win, now } = i
  const fmt = i.fmtTime ?? hhmm
  const name = status.name || (status.peer ? status.peer : 'This machine')
  const base: RowModel = {
    peer: status.peer,
    name,
    kind: 'up_to_date',
    version: vee(status.current_version),
    chip: null,
    note: null,
    helper: null,
    step: null,
    actions: [],
    ownerOnly: false,
    live: false,
  }
  // The newer of the node's own check and the mesh's latest release: a node whose own check is stale or off is not green.
  const newest = newestVersion([status.latest_version, i.latest])
  const latest = vee(newest)
  const behind = !!newest && !!status.current_version && compareVersions(newest, status.current_version) > 0
  const gate = (actions: RowAction[]): Pick<RowModel, 'actions' | 'ownerOnly'> =>
    i.owner ? { actions, ownerOnly: false } : { actions: [], ownerOnly: actions.length > 0 }

  // A window this device opened for the node: finished (and recent), or open.
  const w = win && (!win.settled || now - win.settled.at < RESULT_TTL_MS) ? win : undefined
  if (w) {
    const target = vee(w.to)
    const versions = target && base.version ? `${base.version} → ${target}` : (target ?? base.version)
    const rec = currentRec(i.stage, w)
    const onTarget = status.state !== 'unreachable' && (w.to ? sameVersion(status.current_version, w.to) : !!status.current_version && !sameVersion(status.current_version, w.from))
    const outcome = w.settled ?? (onTarget ? ({ kind: 'rejoined', at: now, version: status.current_version ?? w.to } as const) : rec?.stage === 'failed' ? ({ kind: 'failed', at: now, error: rec.error } as const) : null)

    if (outcome?.kind === 'rejoined') {
      const at = w.settled ? outcome.at : now
      return { ...base, kind: 'rejoined', version: vee(outcome.version ?? w.to) ?? base.version, chip: { text: `Rejoined on ${vee(outcome.version ?? w.to) ?? 'the new version'}`, tone: 'ok' }, note: `Updated at ${fmt(at)}.`, step: 'rejoined', live: true }
    }
    if (outcome?.kind === 'failed') {
      return {
        ...base,
        kind: 'failed',
        version: base.version ?? vee(w.from),
        chip: { text: 'Update failed', tone: 'bad' },
        note: outcome.error || i.startError || FAILED_FALLBACK,
        ...gate(['again']),
        live: true,
      }
    }
    const step = stepOf(i, w, rec)
    if (now >= w.deadline) {
      const lastAt = rec ? rec.at_ms : w.startedAt
      const last = rec ? STAGE_LABEL[rec.stage] : STEP_LABEL.restarting
      return {
        ...base,
        kind: 'timeout',
        version: versions,
        chip: { text: 'No word', tone: 'warn' },
        note: `No word since ${last} at ${fmt(lastAt)}. It may still be starting.`,
        step,
        ...gate(['retry', 'wait']),
        live: true,
      }
    }
    const restarting = step === 'restarting' || step === 'rejoined'
    return {
      ...base,
      kind: restarting ? 'restarting' : 'updating',
      version: versions,
      chip: { text: restarting ? 'Restarting' : 'Updating', tone: 'info' },
      note: restarting ? 'Waiting for the node to come back. Not an error while it restarts.' : null,
      step,
      live: true,
    }
  }

  if (i.startError) {
    return { ...base, kind: 'failed', chip: { text: 'Update failed', tone: 'bad' }, note: i.startError, ...gate(['again']), live: true }
  }
  if (status.state === 'unreachable') {
    return {
      ...base,
      kind: 'offline',
      chip: { text: 'Offline', tone: 'warn' },
      note: 'Not reachable right now. Not an error: the row comes back when the node does.',
    }
  }
  if (i.ios || isIosNode(i.os)) return { ...base, kind: 'store', note: STORE_TEXT }
  if (!status.can_update) {
    return {
      ...base,
      kind: 'blocked',
      chip: behind ? { text: `${latest} available`, tone: 'info' } : status.state === 'up_to_date' || status.current_version ? { text: 'Up to date', tone: 'ok' } : null,
      note: status.reason?.trim() || "This node can't be updated remotely.",
    }
  }
  if (status.state === 'updating') {
    return { ...base, kind: 'updating', chip: { text: 'Updating', tone: 'info' }, step: 'installing', live: true }
  }
  if (status.state === 'applied') {
    const ready = vee(status.latest_version) ?? latest
    return {
      ...base,
      kind: 'applied',
      chip: { text: `${ready ?? 'New version'} ready`, tone: 'info' },
      helper: `${ready ?? 'The new version'} is installed; restarting the node finishes the update.`,
      ...gate(['restart']),
    }
  }
  // `available` by the node's own check, or behind the mesh's latest release when its own check has not seen it yet:
  // `update_apply` installs the latest release either way.
  if (status.state === 'available' || behind) {
    return {
      ...base,
      kind: 'available',
      chip: { text: `${latest ?? 'New version'} available`, tone: 'info' },
      helper: `Installs ${latest ?? 'the new version'} and restarts the node.`,
      ...gate(['update']),
    }
  }
  return { ...base, chip: { text: 'Up to date', tone: 'ok' } }
}

/** `-1`, `0` or `1` for two release versions (`v` optional): numeric core first, then a pre-release sorts before its release. */
export function compareVersions(a: string, b: string): number {
  const split = (v: string) => {
    const [core = '', pre] = stripV(v).split('+')[0]!.split(/-(.*)/s)
    return { core: core.split('.').map((n) => Number.parseInt(n, 10) || 0), pre: pre ?? null }
  }
  const x = split(a)
  const y = split(b)
  for (let n = 0; n < Math.max(x.core.length, y.core.length); n++) {
    const d = (x.core[n] ?? 0) - (y.core[n] ?? 0)
    if (d !== 0) return Math.sign(d)
  }
  if (x.pre === y.pre) return 0
  if (x.pre === null) return 1
  if (y.pre === null) return -1
  return Math.sign(x.pre.localeCompare(y.pre, undefined, { numeric: true }))
}

/** The newest of `versions` (blanks skipped), or `null`. */
export function newestVersion(versions: readonly (string | null | undefined)[]): string | null {
  let best: string | null = null
  for (const v of versions) if (v?.trim() && (best === null || compareVersions(v, best) > 0)) best = v.trim()
  return best
}

/** The engine image every published container runs (`crates/cloudnodes/src/providers/catalog.rs` `ENGINE_IMAGE`, `crates/sandbox/src/k8s.rs`). */
export const ENGINE_IMAGE = 'ghcr.io/basedatum/theuth/engine'

/** What a container node's owner runs to fetch `version`; recreating the container from it is theirs (its run options are not known here). */
export const pullCommand = (version: string): string => `docker pull ${ENGINE_IMAGE}:${stripV(version)}`

/** The desktop app owns this engine's updates (`detect.rs`: "update_apply is disabled in the desktop app bundle (Tauri owns updates)"). */
export const appOwnsUpdates = (s: Pick<NodeUpdateStatus, 'reason'>): boolean => /Tauri owns updates/i.test(s.reason ?? '')

export type HowKind = 'remote' | 'app-here' | 'app-there' | 'container' | 'offline' | 'store' | 'manual'

/** "How it updates", in plain words, for the Updates table; `detail` is the engine's own reason when it says more. */
export function howItUpdates(s: NodeUpdateStatus, o: { isSelf: boolean; ios: boolean }): { kind: HowKind; text: string; detail: string | null } {
  const name = s.name || 'that machine'
  const reason = s.reason?.trim() || null
  if (s.state === 'unreachable') return { kind: 'offline', text: "Checks when it's back", detail: reason }
  if (o.ios) return { kind: 'store', text: STORE_TEXT, detail: null }
  if (s.can_update) return { kind: 'remote', text: 'Updates from here, then restarts', detail: null }
  if (appOwnsUpdates(s)) return o.isSelf ? { kind: 'app-here', text: 'In-app updater', detail: reason } : { kind: 'app-there', text: `The desktop app updates itself on ${name}`, detail: reason }
  if (s.install_kind === 'container') return { kind: 'container', text: 'Container image: redeploy it', detail: reason }
  return { kind: 'manual', text: reason ?? "Can't be updated from here", detail: reason }
}

/** The chat-banner line while this device's only node updates. */
export function bannerLine(name: string, word: string, device: string): string {
  return `Updating ${name} · ${word}. ${device} reconnects by itself.`
}
