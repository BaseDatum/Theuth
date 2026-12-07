import { useEffect } from 'react'
import { cleanupNodeTerminalPopout } from '@/lib/popout'
import { endPoppedShell } from '@/lib/tile-shell'
import { onPopoutClosed } from '@/lib/tauri'

type ShellApi = { shell_close(shell: string, engine: string): Promise<unknown> }

/** When a standalone node-terminal popout OS window closes, end its shell (and drop the sidebar record) from the live
 * main window, only if that popout owned the shell (`ownsShell`). `connection` is the engine's connection store. */
export function useNodeTerminalPopoutCleanup(enabled: boolean, connection: { getState(): { api: ShellApi | null | undefined } }): void {
  useEffect(() => {
    if (!enabled) return
    const off = onPopoutClosed((label) => {
      const api = connection.getState().api
      cleanupNodeTerminalPopout(label, api ? (shell, engine) => endPoppedShell(api, shell, engine) : undefined)
    })
    return () => {
      void off.then((u) => u())
    }
  }, [enabled, connection])
}
