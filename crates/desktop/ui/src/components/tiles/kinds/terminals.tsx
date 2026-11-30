import { Square } from 'lucide-react'
import { useContext, useState } from 'react'
import {
  FocusWindowButton,
  Terminal,
  TerminalScreen,
  TerminalSelect,
  useNodeTerminalPoppedElsewhere,
  usePoppedElsewhere,
  useTerminals,
} from '@/components/chat/TerminalViewer'
import type { JobRef, JobTerminalProps, TerminalsProps } from '@/components/tiles/open'
import { TileAlone, TileFrame } from '@/components/tiles/TileFrame'
import type { TileKind, TileRender } from '@/components/tiles/types'
import { Button } from '@/components/ui/button'
import { openPopout } from '@/lib/popout'
import { useApi } from '@/lib/rpc'
import { setTileProps } from '@/lib/tiles'

/** The session's terminals (`TerminalViewer`'s dialog) beside the chat; the picker, stop, and pop-out sit in the header. */
function Terminals({ tile, first, close }: TileRender) {
  const api = useApi()
  const { job: picked } = tile.props as TerminalsProps
  const terminals = useTerminals(tile.session)
  const head = terminals[0]
  const alone = useContext(TileAlone)
  const job = picked ?? (head ? { session: head.session, job: head.id } : null)
  const elsewhere = usePoppedElsewhere(alone ? null : job)
  const [closing, setClosing] = useState(false)
  // Trellis remembers the pick (the view's params), so a restored layout shows the same terminal.
  const pick = (j: JobRef) => setTileProps(tile.id, { job: j } satisfies TerminalsProps)
  const stopCurrent = async () => {
    if (!job || closing) return
    setClosing(true)
    try {
      await api.cancel_job(job.session, job.job)
    } catch {
      // Ignore already-exited errors.
    } finally {
      setClosing(false)
    }
  }
  return (
    <TileFrame
      first={first}
      onClose={close}
      title="Terminals"
      chat={tile.session}
      controls={
        <>
          <TerminalSelect session={tile.session} terminals={terminals} job={job} onPick={pick} className="w-48 max-w-[45%] shrink" />
          {job && (
            <Button
              variant="ghost"
              size="xs"
              disabled={closing}
              title="Close terminal process"
              aria-label="Close terminal"
              onClick={() => void stopCurrent()}
            >
              <Square className="size-3" />
              Stop
            </Button>
          )}
          {job && elsewhere && <FocusWindowButton {...job} />}
        </>
      }
      popOut={job ? () => openPopout({ kind: 'pty', ...job }) : undefined}
      className="gap-2 p-2"
    >
      <TerminalScreen terminals={terminals} job={job} focus={false} checkPopout={!alone} />
    </TileFrame>
  )
}

export const terminalsTile: TileKind = {
  title: () => 'Terminals',
  render: (p) => <Terminals {...p} />,
}

function JobTerminal({ tile, first, close }: TileRender) {
  const api = useApi()
  const { session, job, label, engine, ownerTerminal } = tile.props as JobTerminalProps
  const alone = useContext(TileAlone)
  const unified = Boolean(ownerTerminal || engine)
  const ptyElsewhere = usePoppedElsewhere(alone || unified ? null : { session, job })
  const nodeElsewhere = useNodeTerminalPoppedElsewhere(alone || !unified ? null : { shell: job, engine })
  const elsewhere = ptyElsewhere || nodeElsewhere !== null
  const [closing, setClosing] = useState(false)
  const stopTerminal = async () => {
    if (closing) return
    setClosing(true)
    try {
      if (unified) {
        await api.terminal_cancel(session, job, engine ?? null)
      } else {
        await api.cancel_job(session, job)
      }
      close()
    } catch {
      // Already exited or closed; still close the tile on owner request.
      close()
    } finally {
      setClosing(false)
    }
  }
  const source = unified
    ? ({ kind: 'shell', shell: job, engine } as const)
    : ({ kind: 'pty', session, job } as const)
  const popOutTarget = unified
    ? ({ kind: 'node-terminal', engine: engine || 'local', shell: job, name: label } as const)
    : ({ kind: 'pty', session, job } as const)
  return (
    <TileFrame
      first={first}
      onClose={close}
      title={`Terminal · ${job}`}
      tab={label || undefined}
      meta={engine ? `${label} · ${engine}` : label}
      controls={
        <Button
          variant="ghost"
          size="xs"
          disabled={closing}
          title="Stop and close this terminal"
          aria-label="Close terminal"
          onClick={() => void stopTerminal()}
        >
          <Square className="size-3" />
          Stop
        </Button>
      }
      popOut={() => openPopout(popOutTarget)}
      className="gap-2 p-2"
    >
      {elsewhere ? (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 rounded-md p-4 text-sm" style={{ backgroundColor: '#12100e', color: '#e8dcc8' }}>
          <p>{label} · opened in its own window</p>
          {nodeElsewhere ? (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void openPopout({ kind: 'node-terminal', engine: nodeElsewhere.engine, shell: nodeElsewhere.shell, name: label })}
            >
              Focus window
            </Button>
          ) : (
            <FocusWindowButton session={session} job={job} />
          )}
        </div>
      ) : (
        <Terminal source={source} label={label} />
      )}
    </TileFrame>
  )
}

export const jobTerminalTile: TileKind = {
  title: (tile) => `Terminal · ${(tile.props as JobTerminalProps).job}`,
  render: (p) => <JobTerminal {...p} />,
}
