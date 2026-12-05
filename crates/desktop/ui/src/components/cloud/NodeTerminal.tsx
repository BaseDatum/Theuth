import { useNavigate, useRouter } from '@tanstack/react-router'
import { RotateCcw, WifiOff, X } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { NodeTerminalPoppedStub } from '@/components/chat/PoppedTerminalStub'
import { SidebarToggle } from '@/components/chat/SidebarToggle'
import { Terminal, useNodeTerminalPoppedElsewhere } from '@/components/chat/TerminalViewer'
import { useInsideTile, useTileClose } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import { useOptionalSidebar } from '@/components/ui/sidebar'
import { useEngineLabel } from '@/lib/owner'
import { closePopout, isPopout, popoutLabel, registerNodeTerminalPopout, takeNodeTerminalPopout } from '@/lib/popout'
import { useApi } from '@/lib/rpc'
import { libraryReturnSearch, useLibraryOrigin } from '@/components/library/origin'
import { headerToggle } from '@/lib/sidebar-corner'
import { isTauri } from '@/lib/tauri'
import { useConnection } from '@/store/connection'
import { nodeTerminalRequirements } from './requirements'
import { TerminalComposer } from './TerminalComposer'

export { nodeTerminalRequirements }

/**
 * `/terminal/$engine/$shell`: a standalone login shell on a mesh/cloud node in its own OS window
 * (popout: frameless, full height), inside a Trellis tile pane, or full-page on a phone (with a
 * header to navigate back while keeping the shell alive). Closing a popout window ends the remote
 * shell (`shell_close`, SIGHUPing its process group). A mid-stream drop stays inside this view as a
 * disconnected state with a Reconnect action.
 */
export function NodeTerminal({ engine, shell, name }: { engine: string; shell: string; name?: string }) {
  const api = useApi()
  const connState = useConnection((s) => s.state)
  const engineLabel = useEngineLabel(engine)
  const title = name?.trim() || engineLabel || engine
  const popped = isPopout()
  const elsewhere = useNodeTerminalPoppedElsewhere(popped ? null : { shell, engine })
  const inTile = useInsideTile()
  const tileClose = useTileClose()
  const sidebar = useOptionalSidebar()
  const router = useRouter()
  const navigate = useNavigate()
  // Opened from the Library: the shell's Library band is above this header (with the sidebar toggle); x returns there.
  const fromLibrary = useLibraryOrigin()

  const [attempt, setAttempt] = useState(0)
  const [exited, setExited] = useState(false)
  const [disconnected, setDisconnected] = useState<string | null>(null)
  const [reconnecting, setReconnecting] = useState(false)
  const closedRef = useRef(false)

  useEffect(() => {
    if (!inTile) document.title = title
  }, [inTile, title])

  // Record this window for the main window's `popout-closed` handler (Tauri desktop), and also
  // close the remote shell on `pagehide`/`beforeunload` when running in a browser tab/window.
  useEffect(() => {
    if (!popped) return
    closedRef.current = false
    const label = popoutLabel({ kind: 'node-terminal', engine, shell })
    registerNodeTerminalPopout(label, { engine, shell })
    if (isTauri()) return
    const end = () => {
      if (closedRef.current) return
      closedRef.current = true
      const target = takeNodeTerminalPopout(label)
      if (target?.ownsShell) {
        void api.shell_close(shell, engine).catch(() => undefined)
      }
    }
    window.addEventListener('pagehide', end)
    window.addEventListener('beforeunload', end)
    return () => {
      window.removeEventListener('pagehide', end)
      window.removeEventListener('beforeunload', end)
    }
  }, [api, engine, popped, shell])

  const handleClose = () => {
    if (popped) {
      closePopout()
      return
    }
    if (tileClose) {
      tileClose()
      return
    }
    if (fromLibrary) {
      void navigate({ to: '/library', search: libraryReturnSearch() })
    } else if (window.history.length > 1) {
      router.history.back()
    } else {
      void navigate({ to: '/new' })
    }
  }

  const reconnect = async () => {
    setReconnecting(true)
    try {
      await api.engine_shell(engine, shell)
      setDisconnected(null)
      setExited(false)
      setAttempt((n) => n + 1)
    } catch (e: unknown) {
      setDisconnected(e instanceof Error ? e.message : String(e))
    } finally {
      setReconnecting(false)
    }
  }

  const connLost = connState !== 'open'
  const banner = disconnected ?? (connLost ? 'Disconnected from engine' : null)

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col bg-[#12100e]">
      {!popped && !inTile && (
        <header data-terminal-header="" className="flex h-[52px] shrink-0 items-center gap-1 border-b bg-background px-2 text-foreground">
          {sidebar && !fromLibrary && headerToggle(sidebar) && <SidebarToggle />}
          <div className="flex min-w-0 flex-1 flex-col justify-center px-1">
            <span className="truncate text-sm font-medium" title={title}>
              {title}
            </span>
          </div>
          <Button variant="ghost" size="icon-sm" className="shrink-0 rounded-lg text-fg-secondary" aria-label="Close terminal" onClick={handleClose}>
            <X className="size-5" />
          </Button>
        </header>
      )}
      {banner && (
        <div role="alert" className="flex shrink-0 items-center gap-2 border-b border-danger-border/40 bg-danger-bg px-3 py-2 text-xs text-danger">
          <WifiOff className="size-3.5 shrink-0" />
          <span className="min-w-0 flex-1 truncate">Disconnected: {banner}</span>
          <Button size="xs" variant="outline" disabled={reconnecting || connLost} onClick={() => void reconnect()}>
            <RotateCcw className={reconnecting ? 'animate-spin' : undefined} />
            {reconnecting ? 'Reconnecting…' : 'Reconnect'}
          </Button>
        </div>
      )}
      {!banner && exited && (
        <div role="status" className="flex shrink-0 items-center gap-2 border-b border-border/50 bg-elevated px-3 py-1.5 text-xs text-fg-secondary">
          <span className="min-w-0 flex-1 truncate">Shell exited.</span>
          <Button size="xs" variant="outline" disabled={reconnecting} onClick={() => void reconnect()}>
            <RotateCcw className={reconnecting ? 'animate-spin' : undefined} />
            Restart
          </Button>
          <Button size="xs" variant="ghost" onClick={handleClose}>
            Close
          </Button>
        </div>
      )}
      <div className="relative flex min-h-0 flex-1 flex-col gap-1 p-1">
        {elsewhere ? (
          <NodeTerminalPoppedStub label={title} engine={elsewhere.engine} shell={elsewhere.shell} />
        ) : (
          <>
            <Terminal
              key={attempt}
              source={{ kind: 'shell', shell, engine }}
              label={title}
              popped={popped}
              onExit={() => setExited(true)}
              onDisconnect={(reason) => setDisconnected(reason)}
              className="rounded-none"
            />
            <TerminalComposer engine={engine} shell={shell} title={title} popped={popped} inTile={inTile} />
          </>
        )}
      </div>
    </div>
  )
}
