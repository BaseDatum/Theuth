// Pure state-to-view mapper for pop-out window loading/connecting/error states, matching the
// main startup screen's `LaunchCard` / `StepRow` structure (`startup-progress.ts`).

import { type PopoutTarget, popoutTitle } from '@/lib/popout'
import type { ConnState } from '@/rpc/transport'
import type { LaunchStep } from './LaunchCard'

/** How long a pop-out waits to connect to the engine before surfacing a timeout error with Retry. */
export const POPOUT_CONNECT_TIMEOUT_MS = 15_000

/** How long a pop-out waits for its route chunk / content to load before surfacing a timeout error with Retry. */
export const POPOUT_LOAD_TIMEOUT_MS = 20_000

export type PopoutPhase = 'connecting' | 'loading'

const TILE_SUBJECT: Record<string, string> = {
  artifact: 'artifact',
  browser: 'browser',
  codemap: 'CodeMap',
  context: 'context view',
  diagram: 'diagram',
  diff: 'diff',
  file: 'file',
  jobs: 'jobs',
  'job-log': 'job log',
  'job-terminal': 'terminal',
  media: 'media',
  memory: 'context',
  'new-task': 'new task',
  note: 'note',
  plugin: 'plugin',
  prompt: 'system prompt',
  skill: 'skill',
  'tasks-graph': 'task graph',
  terminals: 'terminal',
  view: 'view',
  vm: 'VM desktop',
  whiteboard: 'whiteboard',
}

/** Human-readable subject for a pop-out target (used in "Opening …", "Loading …", "Could not open …"). */
export function popoutSubject(target: PopoutTarget | null): string {
  if (!target) return 'window'
  switch (target.kind) {
    case 'tile':
      return TILE_SUBJECT[target.tile] ?? (target.tile || 'window')
    case 'artifact':
      return 'artifact'
    case 'chat':
      return 'chat'
    case 'note':
      return 'note'
    case 'notebook':
      return 'notebook'
    case 'meeting':
      return 'meeting'
    case 'meeting-note':
      return 'meeting note'
    case 'pty':
    case 'node-terminal':
      return 'terminal'
    case 'codemap':
      return 'CodeMap'
    case 'talk':
      return 'talk'
    case 'vm':
      return 'VM desktop'
    case 'web':
      return 'web view'
    case 'file':
      return 'file'
    case 'diff':
      return 'diff'
    case 'deck':
      return 'deck'
    case 'page':
      return popoutTitle(target) || 'window'
  }
}

export type PopoutLoadingInput = {
  phase: PopoutPhase
  target: PopoutTarget | null
  /** Optional subject override (e.g. a mermaid artifact once its kind is known -> "diagram"). */
  subject?: string
  /** Remote paired engine/mesh display name; omitted for the local engine ("theuth"). */
  engineName?: string
  /** Socket state while `phase === 'connecting'`. */
  state?: ConnState
  /** True once `info()` has answered at least once (so `reconnecting` means a drop, not initial boot). */
  hadInfo?: boolean
  /** Error message from connection, discovery, chunk load, or content fetch. */
  error?: string
  /** True when a structured remote link failure (`FailureText`) is shown inside the connect step. */
  hasLinkFailure?: boolean
  /** True when the active phase exceeded its timeout without completing. */
  timedOut?: boolean
}

export type PopoutLoadingView = {
  title: string
  failed: boolean
  steps: LaunchStep[]
  /** Show a Retry action: failed, timed out, or actively reconnecting. */
  retry: boolean
}

/** Map a pop-out window's connection/loading status into `LaunchCard` title and steps. */
export function popoutLoadingView(i: PopoutLoadingInput): PopoutLoadingView {
  const subject = i.subject?.trim() || popoutSubject(i.target)
  const host = i.engineName?.trim() || 'theuth'
  const reconnecting = i.phase === 'connecting' && i.state === 'reconnecting' && Boolean(i.hadInfo)
  const timeoutDetail =
    i.timedOut && !i.error && !i.hasLinkFailure
      ? i.phase === 'connecting'
        ? `Timed out connecting to ${host}. Check that ${host === 'theuth' ? 'theuth is running' : `${host} is online`} and try again.`
        : `Timed out loading ${subject}. Try again.`
      : undefined
  const detail = i.error || timeoutDetail
  const failed = Boolean(detail || i.hasLinkFailure)

  const connectStep: LaunchStep =
    i.phase === 'connecting'
      ? {
          id: 'connect',
          label: failed ? (reconnecting ? `Reconnecting to ${host}` : `Connecting to ${host}`) : reconnecting ? `Reconnecting to ${host}…` : `Connecting to ${host}…`,
          status: failed ? 'failed' : 'active',
          detail: i.hasLinkFailure ? undefined : detail,
        }
      : {
          id: 'connect',
          label: `Connected to ${host}`,
          status: 'done',
        }

  const loadStep: LaunchStep =
    i.phase === 'connecting'
      ? {
          id: 'load',
          label: `Loading ${subject}…`,
          status: 'pending',
        }
      : {
          id: 'load',
          label: failed ? `Loading ${subject}` : `Loading ${subject}…`,
          status: failed ? 'failed' : 'active',
          detail,
        }

  const title = failed ? `Could not open ${subject}` : reconnecting ? `Reconnecting to ${host}` : `Opening ${subject}`
  return {
    title,
    failed,
    steps: [connectStep, loadStep],
    retry: failed || (i.phase === 'connecting' && i.state === 'reconnecting'),
  }
}
