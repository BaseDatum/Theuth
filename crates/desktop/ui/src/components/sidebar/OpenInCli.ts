import { notify as toast } from '@/lib/notify'
import { isMobileLayout, useIsMobile } from '@/hooks/use-mobile'
import { LOCAL, useEngines } from '@/link/engines'
import { isDesktop } from '@/lib/platform'
import type { RpcClient } from '@/rpc/client'
import type { UserTerminal } from '@/store/terminals'
import { createUserTerminal, type EngineShellApi, type TerminalNavigate } from './CreateTerminal'

/** The longest a fresh shell is waited on for its first output before the command is typed anyway. */
export const SHELL_READY_MS = 3000

/** Ids the engine mints are UUIDs or `[A-Za-z0-9_-]` words; the id is typed into a shell, so nothing else gets through. */
const SAFE_ID = /^[A-Za-z0-9_-]+$/

/**
 * The line typed into the new terminal: `t --resume <id>` opens that session in the TUI, plain `t` a new one.
 * `null` for an id that could carry shell syntax. `t` is the CLI's own name (`crates/theuth` `#[command(name = "t")]`);
 * no RPC reports the engine's executable path to the UI, so it is looked up on the shell's PATH.
 */
export function cliCommand(sessionId?: string): string | null {
  if (sessionId === undefined) return 't'
  return SAFE_ID.test(sessionId) ? `t --resume ${sessionId}` : null
}

/** This device runs its own engine in a desktop shell and that engine is the one in use: the shell opens beside the app. */
export const canOpenInCli = (): boolean => isDesktop() && !isMobileLayout() && useEngines.getState().active === LOCAL

/** `canOpenInCli`, reactive: the chat menu's items. */
export function useCanOpenInCli(): boolean {
  const mobile = useIsMobile()
  const active = useEngines((s) => s.active)
  return isDesktop() && !mobile && active === LOCAL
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
  const command = cliCommand(o.sessionId)
  if (command === null) {
    toast.error('Cannot open this session in the CLI: its id has unexpected characters.')
    return null
  }
  if (!canOpenInCli()) {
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
      { isMobile: false },
    )
    if (o.client) await firstOutput(o.client, term.shell, term.engine, SHELL_READY_MS)
    await o.api.shell_input(term.shell, `${command}\r`, null, term.engine)
  } catch (e) {
    toast.error(e instanceof Error ? e.message : String(e))
    return null
  }
  return term
}
