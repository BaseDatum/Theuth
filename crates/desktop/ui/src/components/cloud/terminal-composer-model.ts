// Pure logic for the NodeTerminal floating composer: filtering sessions owned by the terminal's
// machine, resolving shell cwd with graceful fallback, and delivering new/existing session messages.

import { isRootChat } from '@/lib/remote-roots'
import type { FloatingSessionItem } from '@/components/chat/floating/SessionChip'
import { type AttachRef, compose, parse } from '@/lib/attach'
import { harnessGroups, resolveHarnessOptionValue } from '@/lib/harness-options'
import { isHarnessSession } from '@/lib/sessionCaps'
import type { ConfigOption, SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { CreateSessionOptions } from '@/rpc/bindings/method.sessionsync.input'

/** Details appended to every `[attached terminal …]` line sent from a terminal's own composer. */
export const TERMINAL_COMPOSER_META = 'sent from this terminal; read with screen() for context'

function sanitizeSingleLine(s?: string | null): string {
  return (s ?? '').replace(/[\r\n]+/g, ' ').trim()
}

function sanitizeMeta(s?: string | null): string {
  return (s ?? '').replace(/[\r\n]+/g, ' ').replaceAll(']', '').trim()
}

/** Canonical terminal attachment id (`<engine>:<shell>`, or bare `<shell>` when local/unqualified). */
export function terminalAttachmentId(engine: string, shell: string): string {
  const cleanShell = shell.trim().replace(/\s+/g, '_')
  if (!cleanShell) return ''
  if (cleanShell.includes(':')) return cleanShell
  const cleanEngine = engine.trim().replace(/\s+/g, '_')
  return cleanEngine && cleanEngine.toLowerCase() !== 'local' ? `${cleanEngine}:${cleanShell}` : cleanShell
}

function normalizeTerminalId(id: string, selfId?: string | null): { engine: string; shell: string } {
  const trimmed = id.trim()
  const sep = trimmed.indexOf(':')
  let engine = ''
  let shell = trimmed
  if (sep > 0 && sep < trimmed.length - 1) {
    engine = trimmed.slice(0, sep).trim()
    shell = trimmed.slice(sep + 1).trim()
  }
  if (engine.toLowerCase() === 'local' || (selfId && engine === selfId)) {
    engine = ''
  }
  return { engine, shell }
}

/** Whether two terminal attachment ids refer to the same terminal (normalizing local/selfId spellings). */
export function sameTerminalAttachmentId(a: string, b: string, selfId?: string | null): boolean {
  const na = normalizeTerminalId(a, selfId)
  const nb = normalizeTerminalId(b, selfId)
  return na.shell !== '' && na.engine === nb.engine && na.shell === nb.shell
}

/** Build the `[attached terminal …]` reference carried by messages sent from a terminal's composer. */
export function terminalComposerRef(terminal: {
  engine: string
  shell: string
  title?: string
  node?: string
}): AttachRef {
  const id = terminalAttachmentId(terminal.engine, terminal.shell)
  const cleanEngine = sanitizeSingleLine(terminal.engine)
  const cleanNode = sanitizeMeta(terminal.node)
  const resolvedTitle =
    sanitizeSingleLine(terminal.title) ||
    (cleanNode ? `${cleanNode} terminal` : '') ||
    (cleanEngine && cleanEngine.toLowerCase() !== 'local' ? `${cleanEngine} terminal` : terminal.shell.trim())
  const meta =
    cleanNode && cleanNode.toLowerCase() !== resolvedTitle.toLowerCase()
      ? `${cleanNode} · ${TERMINAL_COMPOSER_META}`
      : TERMINAL_COMPOSER_META
  return {
    kind: 'terminal',
    id,
    title: resolvedTitle,
    meta,
  }
}

/**
 * Prepend this terminal's `[attached terminal …]` line to `text`, unless `text` already leads with
 * a terminal marker referring to the same terminal.
 */
export function withTerminalAttachment(
  text: string,
  terminal: {
    engine: string
    shell?: string
    title?: string
    node?: string
    selfId?: string | null
  },
): string {
  if (!terminal.shell?.trim()) return text
  const ref = terminalComposerRef({
    engine: terminal.engine,
    shell: terminal.shell,
    title: terminal.title,
    node: terminal.node,
  })
  if (!ref.id) return text
  const { refs } = parse(text)
  if (refs.some((r) => r.kind === 'terminal' && sameTerminalAttachmentId(r.id, ref.id, terminal.selfId))) {
    return text
  }
  return compose([ref], text)
}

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
    .filter((s) => !s.archived && isRootChat(s, sessions) && s.kind !== 'observed' && !s.desk && isSessionOnEngine(s, engine, selfId))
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
  shell: string
  title?: string
  node?: string
  selfId?: string | null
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
 * - Always leads with this terminal's `[attached terminal …]` marker (unless already attached on the message).
 * - On "New session" (`session === null`): resolves the shell's cwd (falling back silently to `null` = home),
 *   creates a durable session on `engine` (native or ACP harness), applies draft model/effort, and sends the message.
 * - On an existing session on that machine: `steer` if running, else `send_input`.
 */
export async function sendTerminalMessage(
  deps: TerminalSendDeps,
  args: TerminalSendArgs,
): Promise<{ session: string; created: boolean }> {
  const body = withTerminalAttachment(args.text, {
    engine: args.engine,
    shell: args.shell,
    title: args.title,
    node: args.node,
    selfId: args.selfId,
  })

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
    await deps.sendInput(id, body, args.files, args.clientId)
    return { session: id, created: true }
  }

  if (args.running) {
    await deps.steer(args.session, body, args.clientId, args.files)
  } else {
    await deps.sendInput(args.session, body, args.files, args.clientId)
  }
  return { session: args.session, created: false }
}

/** Idle textarea placeholder for the terminal composer. */
export function terminalComposerPlaceholder(session: string | null, machineLabel: string): string {
  if (session) return 'Message session…'
  return machineLabel ? `Start a session on ${machineLabel}…` : 'Start a session here…'
}
