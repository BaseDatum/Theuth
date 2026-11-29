// Pure logic for the NodeTerminal floating composer: filtering sessions owned by the terminal's
// machine, resolving shell cwd with graceful fallback, and delivering new/existing session messages.

import type { FloatingSessionItem } from '@/components/chat/floating/SessionChip'
import { harnessGroups, resolveHarnessOptionValue } from '@/lib/harness-options'
import { isHarnessSession } from '@/lib/sessionCaps'
import type { ConfigOption, SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { CreateSessionOptions } from '@/rpc/bindings/method.sessionsync.input'

const PLAIN_CREATE_OPTIONS: CreateSessionOptions = {
  retention: 'durable',
  project: null,
  notebook: null,
  view: null,
  cwd: null,
  model: null,
  effort: null,
  parent_session: null,
  parent_engine: null,
  harness: null,
}

/** Whether `s` is owned by the machine identified by `engine` (`selfId` is the attached engine's mesh id). */
export function isSessionOnEngine(s: Pick<SessionSummary, 'owner' | 'here'>, engine: string, selfId?: string | null): boolean {
  const isLocal = !engine || (Boolean(selfId) && engine === selfId)
  if (isLocal) return s.here || s.owner === engine || s.owner === ''
  return s.owner === engine
}

/** Unarchived, root, non-observed, non-desk sessions running on `engine`, newest first. */
export function sessionsForEngine(
  sessions: readonly SessionSummary[],
  engine: string,
  selfId?: string | null,
  limit = 12,
): FloatingSessionItem[] {
  return sessions
    .filter((s) => !s.archived && !s.parent && s.kind !== 'observed' && !s.desk && isSessionOnEngine(s, engine, selfId))
    .sort((a, b) => b.updated_at.localeCompare(a.updated_at))
    .slice(0, limit)
    .map((s) => ({ session: s.id, title: s.title || s.name }))
}

/** Fetch the shell's current working directory; silently returns `null` (target home) when unsupported or errored. */
export async function resolveShellCwd(fetchCwd: (() => Promise<string | null | undefined>) | undefined): Promise<string | null> {
  if (!fetchCwd) return null
  try {
    const cwd = await fetchCwd()
    const trimmed = typeof cwd === 'string' ? cwd.trim() : ''
    return trimmed.length > 0 ? trimmed : null
  } catch {
    return null
  }
}

export type TerminalSendDeps = {
  shellCwd?: () => Promise<string | null | undefined>
  createSession(opts: CreateSessionOptions): Promise<string>
  harnessOptions?: (session: string) => Promise<ConfigOption[]>
  setHarnessOption?: (session: string, configId: string, value: string) => Promise<unknown>
  sendInput(session: string, text: string, files: string[], clientId: string): Promise<unknown>
  steer(session: string, text: string, clientId: string, files: string[]): Promise<unknown>
}

export type TerminalSendArgs = {
  engine: string
  session: string | null
  running: boolean
  text: string
  files: string[]
  clientId: string
  pick?: { model: string | null; effort: string | null }
  harness?: string | null
}

/**
 * Deliver a message from a terminal's docked composer:
 * - On "New session" (`session === null`): resolves the shell's cwd (falling back silently to `null` = home),
 *   creates a durable session on `engine` (native or ACP harness), applies draft model/effort, and sends the message.
 * - On an existing session on that machine: `steer` if running, else `send_input`.
 */
export async function sendTerminalMessage(
  deps: TerminalSendDeps,
  args: TerminalSendArgs,
): Promise<{ session: string; created: boolean }> {
  if (args.session === null) {
    const cwd = await resolveShellCwd(deps.shellCwd)
    const rawHarness = isHarnessSession(args.harness) ? args.harness.trim() : null
    const engine = args.engine || null
    const opts: CreateSessionOptions = rawHarness
      ? {
          ...PLAIN_CREATE_OPTIONS,
          retention: 'durable',
          view: null,
          engine,
          cwd,
          model: null,
          effort: null,
          harness: rawHarness,
        }
      : {
          ...PLAIN_CREATE_OPTIONS,
          engine,
          cwd,
          model: args.pick?.model ?? null,
          effort: args.pick?.effort ?? null,
        }
    const id = await deps.createSession(opts)
    if (rawHarness && (args.pick?.model || args.pick?.effort) && deps.harnessOptions && deps.setHarnessOption) {
      try {
        const configOpts = await deps.harnessOptions(id)
        const { model: modelOpt, effort: effortOpt } = harnessGroups(configOpts ?? [])
        if (args.pick.model && modelOpt) {
          await deps.setHarnessOption(id, modelOpt.id, resolveHarnessOptionValue(modelOpt, args.pick.model))
        }
        if (args.pick.effort && effortOpt) {
          await deps.setHarnessOption(id, effortOpt.id, resolveHarnessOptionValue(effortOpt, args.pick.effort))
        }
      } catch {
        // Best-effort option handoff: still deliver the first message.
      }
    }
    await deps.sendInput(id, args.text, args.files, args.clientId)
    return { session: id, created: true }
  }

  if (args.running) {
    await deps.steer(args.session, args.text, args.clientId, args.files)
  } else {
    await deps.sendInput(args.session, args.text, args.files, args.clientId)
  }
  return { session: args.session, created: false }
}

/** Idle textarea placeholder for the terminal composer. */
export function terminalComposerPlaceholder(session: string | null, machineLabel: string): string {
  if (session) return 'Message session…'
  return machineLabel ? `Start a session on ${machineLabel}…` : 'Start a session here…'
}
