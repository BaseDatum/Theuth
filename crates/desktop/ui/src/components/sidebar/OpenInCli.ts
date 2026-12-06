import { invoke } from '@tauri-apps/api/core'
import { notify as toast } from '@/lib/notify'
import { trace } from '@/lib/trace'
import { isMobileLayout, useIsMobile } from '@/hooks/use-mobile'
import { LOCAL, useEngines } from '@/link/engines'
import { clearPendingDrop, hasPendingDrop, openStandalonePayload, payloadLeafAndSpec, usePanes } from '@/lib/panes'
import { container, isDesktop } from '@/lib/platform'
import type { RpcClient } from '@/rpc/client'
import { terminalPath, type UserTerminal } from '@/store/terminals'
// Registers the close hook that ends the shell of the tile opened here (`endsOnClose`).
import '@/lib/tile-shell'
import { createUserTerminal, type EngineShellApi, type TerminalNavigate } from './CreateTerminal'

/** The longest a fresh shell is waited on for its first output before the command is typed anyway. */
export const SHELL_READY_MS = 3000

/** The longest a tile queued for a workspace that is not mounted yet (`pendingDrop`) is waited on to be laid out. */
export const TILE_READY_MS = 2000

/** Ids the engine mints are UUIDs or `[A-Za-z0-9_-]` words; the id is typed into a shell, so nothing else gets through. */
const SAFE_ID = /^[A-Za-z0-9_-]+$/

/**
 * The line typed into the new terminal: `<cli> --resume <id>` opens that session in the TUI, plain `<cli>` a new one.
 * `null` for an id that could carry shell syntax. `bin` is the CLI the app bundles (`cliPath`), single-quoted for a
 * POSIX shell (a path may hold spaces or a `'`); without it the CLI's own name `t` (`crates/theuth`
 * `#[command(name = "t")]`) is looked up on the shell's PATH, which may be an older install.
 */
export function cliCommand(sessionId?: string, bin?: string): string | null {
  if (sessionId !== undefined && !SAFE_ID.test(sessionId)) return null
  const exe = bin ? `'${bin.replaceAll("'", "'\\''")}'` : 't'
  return sessionId === undefined ? exe : `${exe} --resume ${sessionId}`
}

/**
 * The bundled CLI's absolute path from the desktop shell's `cli_path` command; `undefined` (bare `t`) on Windows (the
 * shell is PowerShell or cmd, whose quoting differs and is not known here), without the command, or without the file.
 */
async function cliPath(): Promise<string | undefined> {
  if (container() === 'windows') return undefined
  try {
    const path = await invoke<string | null>('cli_path')
    return typeof path === 'string' && path !== '' ? path : undefined
  } catch {
    return undefined
  }
}

/** This device runs its own engine in a desktop shell and that engine is the one in use: the shell opens beside the app. */
export const canOpenInCli = (): boolean => isDesktop() && !isMobileLayout() && useEngines.getState().active === LOCAL

/** `canOpenInCli`, reactive: the chat menu's items. */
export function useCanOpenInCli(): boolean {
  const mobile = useIsMobile()
  const active = useEngines((s) => s.active)
  return isDesktop() && !mobile && active === LOCAL
}

/**
 * `term`'s tile is laid out, or `term` has its own page: `createUserTerminal` normally did that. A tile still queued for
 * a workspace that is not mounted gets `TILE_READY_MS` for the route to land; one that is missing from a mounted
 * workspace is opened directly. `false` when none of that worked (the queue is then dropped, so no tile appears later).
 */
async function tileOpened(term: UserTerminal): Promise<boolean> {
  const payload = { kind: 'view', path: terminalPath(term), title: term.name, endsOnClose: true } as const
  const { leaf } = payloadLeafAndSpec(payload)
  const laid = () => usePanes.getState().leaves.includes(leaf)
  const deadline = Date.now() + TILE_READY_MS
  while (usePanes.getState().ws === null && hasPendingDrop() && !laid() && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 50))
  }
  if (laid()) return true
  // No workspace and nothing queued: the terminal's own page took over (no chat to tile beside).
  if (usePanes.getState().ws === null && !hasPendingDrop()) return true
  clearPendingDrop()
  return openStandalonePayload(payload, { select: true }) !== null && laid()
}

/** Resolves on the shell's first output (its prompt), or after `ms`; never rejects. */
function firstOutput(client: Pick<RpcClient, 'stream'>, shell: string, engine: string, ms: number): Promise<void> {
  return new Promise((resolve) => {
    let off: (() => Promise<void>) | undefined
    let done = false
    const finish = () => {
      if (done) return
      done = true
      clearTimeout(timer)
      void off?.().catch(() => undefined)
      resolve()
    }
    const timer = setTimeout(finish, ms)
    client
      .stream<{ type: string; data?: string }>('subscribe_shell', [shell, null, null, engine], 'unsubscribe_shell', (c) => {
        if ((c.type === 'data' || c.type === 'reset') && c.data) finish()
      })
      .then(
        (f) => {
          off = f
          if (done) void f().catch(() => undefined)
        },
        finish,
      )
  })
}

/**
 * Open a terminal on this machine beside the chat (the sidebar's New terminal, so it tiles and lists the same way) and
 * type the CLI into it: `t --resume <sessionId>` shows that session in the TUI, no id starts a new one. The command goes
 * out once the shell has printed (so a login shell's startup cannot eat it), capped at `SHELL_READY_MS`. Refusals and
 * failures toast and open nothing.
 */
export async function openInCli(o: {
  api: EngineShellApi & { shell_input(shell: string, text?: string | null, keys?: null, engine?: string | null): Promise<unknown> }
  client: Pick<RpcClient, 'stream'> | null
  navigate?: TerminalNavigate
  /** This machine's mesh name, for the terminal's label. */
  machine?: string
  sessionId?: string
}): Promise<UserTerminal | null> {
  trace('cli.enter', { session: o.sessionId ?? null, hasClient: o.client !== null })
  if (cliCommand(o.sessionId) === null) {
    trace('cli.exit', { reason: 'unsafe-id' })
    toast.error('Cannot open this session in the CLI: its id has unexpected characters.')
    return null
  }
  if (!canOpenInCli()) {
    trace('cli.exit', { reason: 'needs-local-engine', desktop: isDesktop(), mobile: isMobileLayout(), localActive: useEngines.getState().active === LOCAL })
    toast.error('Open in CLI needs this computer’s own engine; switch to This Mac (or PC) first.')
    return null
  }
  let term: UserTerminal
  try {
    // An empty node id is this engine: `engine_shell(null, …)`.
    term = await createUserTerminal(
      o.api,
      { id: '', name: o.machine ?? 'This machine', self: true, reachable: true, status: 'this machine' },
      o.navigate,
      { isMobile: false, endsOnClose: true },
    )
    trace('cli.shell', { shell: term.shell, engine: term.engine })
    if (!(await tileOpened(term))) {
      trace('cli.exit', { reason: 'tile-not-opened', shell: term.shell })
      toast.error('Could not open the terminal tile.')
      return null
    }
    trace('cli.tile', { shell: term.shell })
    const command = cliCommand(o.sessionId, await cliPath())
    if (o.client) await firstOutput(o.client, term.shell, term.engine, SHELL_READY_MS)
    trace('cli.typing', { shell: term.shell, waited: o.client !== null })
    await o.api.shell_input(term.shell, `${command}\r`, null, term.engine)
    trace('cli.done', { outcome: 'typed', shell: term.shell })
  } catch (e) {
    trace('cli.exit', { reason: 'exception', error: e instanceof Error ? e.name : typeof e })
    toast.error(e instanceof Error ? e.message : String(e))
    return null
  }
  return term
}
