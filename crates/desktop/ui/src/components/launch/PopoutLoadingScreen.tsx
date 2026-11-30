import { Component, type ErrorInfo, type ReactNode, useEffect, useId, useState } from 'react'
import { FailureText, useLinkFailure } from '@/components/link/LinkFailure'
import { PairScreen } from '@/components/link/PairScreen'
import { Button } from '@/components/ui/button'
import { isMacDesktop } from '@/lib/hotkeys'
import { POPOUT, type PopoutTarget, closePopout } from '@/lib/popout'
import { cn } from '@/lib/utils'
import { LOCAL, useEngines } from '@/link/engines'
import { useConnection } from '@/store/connection'
import { LaunchCard, StepList, StepRow } from './LaunchCard'
import {
  POPOUT_CONNECT_TIMEOUT_MS,
  POPOUT_LOAD_TIMEOUT_MS,
  type PopoutLoadingView,
  popoutLoadingView,
} from './popout-loading'

/**
 * Pure presentation of a pop-out window's connecting / loading / error state, reusing the
 * exact `LaunchCard` + `StepList` + `StepRow` components from the main startup screen.
 */
export function PopoutLoadingCard({
  view,
  onRetry,
  onClose,
  connectExtra,
  fullScreen = true,
  titleAttr,
}: {
  view: PopoutLoadingView
  onRetry?: () => void
  onClose?: () => void
  connectExtra?: ReactNode
  /** `true` when filling the whole window (`h-dvh`), `false` when nested inside a frame/inset. */
  fullScreen?: boolean
  /** Optional `data-title` attribute for tests/tooling that inspect the popped tile fallback. */
  titleAttr?: string
}) {
  const titleId = useId()
  return (
    <div
      data-popout-loading=""
      data-title={titleAttr}
      className={cn(
        'flex w-full items-center justify-center bg-background p-4 text-foreground',
        fullScreen ? 'h-dvh' : 'h-full min-h-0 flex-1',
      )}
      data-tauri-drag-region={isMacDesktop() || undefined}
    >
      <LaunchCard role="region" aria-labelledby={titleId} title={view.title} titleId={titleId} failed={view.failed}>
        <StepList>
          {view.steps.map((step) => (
            <StepRow key={step.id} step={step}>
              {step.id === 'connect' ? connectExtra : undefined}
            </StepRow>
          ))}
        </StepList>
        {(onClose || (view.retry && onRetry)) && (
          <div className="flex items-center justify-end gap-2">
            {onClose && (
              <Button variant="ghost" onClick={onClose}>
                Close window
              </Button>
            )}
            {view.retry && onRetry && <Button onClick={onRetry}>Retry</Button>}
          </div>
        )}
      </LaunchCard>
    </div>
  )
}

/** Display name of engine `id` for the connecting/connected step (`undefined` for the local engine -> "theuth"). */
function useEngineDisplayName(id: string | null): string | undefined {
  const engines = useEngines((s) => s.engines)
  const active = useEngines((s) => s.active)
  const targetId = id ?? active
  if (targetId === LOCAL) return undefined
  const row = engines.find((h) => h.id === targetId)
  if (!row) return targetId
  return (row.kind === 'mesh' && row.meshName) || row.name || targetId
}

/**
 * Shown in a pop-out window (`App.tsx` `Shell`) until the engine socket is open and `info()` has
 * answered: displays "Connecting to theuth…" (or the active remote engine) and "Loading <subject>…"
 * in the startup `LaunchCard`, times out cleanly with Retry, and offers Close window (never Quit).
 */
export function PopoutConnectScreen({
  engine,
  target = POPOUT,
  onRetry,
  onClose = closePopout,
  timeoutMs = POPOUT_CONNECT_TIMEOUT_MS,
}: {
  engine: string
  target?: PopoutTarget | null
  onRetry: () => void
  onClose?: () => void
  timeoutMs?: number
}) {
  const state = useConnection((s) => s.state)
  const info = useConnection((s) => s.info)
  const error = useConnection((s) => s.error)
  const retryNow = useConnection((s) => s.retryNow)
  const engines = useEngines((s) => s.engines)
  const engineRow = engines.find((h) => h.id === engine)
  const engineName = useEngineDisplayName(engine)
  const linkFailure = useLinkFailure(engine)
  const remoteFailure = engine !== LOCAL ? linkFailure : null
  const [pairing, setPairing] = useState(false)
  const [timedOut, setTimedOut] = useState(false)
  const [attempt, setAttempt] = useState(0)

  const connected = state === 'open' && info !== null
  useEffect(() => {
    setTimedOut(false)
    if (connected || error || remoteFailure || timeoutMs <= 0) return
    const timer = window.setTimeout(() => setTimedOut(true), timeoutMs)
    return () => clearTimeout(timer)
  }, [connected, error, remoteFailure, timeoutMs, attempt, engine])

  if (pairing) {
    return <PairScreen replace={engineRow} onPaired={() => setPairing(false)} onBack={() => setPairing(false)} />
  }

  const handleRetry = () => {
    setTimedOut(false)
    setAttempt((n) => n + 1)
    retryNow()
    onRetry()
  }

  const view = popoutLoadingView({
    phase: 'connecting',
    target,
    engineName: engine !== LOCAL ? ((engineName ?? info?.name) || engine) : undefined,
    state,
    hadInfo: info !== null,
    error,
    hasLinkFailure: remoteFailure !== null,
    timedOut,
  })

  return (
    <PopoutLoadingCard
      view={view}
      onRetry={handleRetry}
      onClose={onClose}
      connectExtra={remoteFailure ? <FailureText failure={remoteFailure} onRepair={() => setPairing(true)} className="text-sm" /> : undefined}
    />
  )
}

/**
 * Shown in a pop-out window while waiting before an engine scope is mounted (e.g. engine hydration
 * or switch), so the window never paints blank between HTML splash and `Shell`.
 */
export function PopoutBootPlaceholder({ target = POPOUT, onClose = closePopout }: { target?: PopoutTarget | null; onClose?: () => void }) {
  const view = popoutLoadingView({ phase: 'connecting', target })
  return <PopoutLoadingCard view={view} onClose={onClose} />
}

/**
 * Shown in a pop-out window once connected to the engine, while its route chunk, lazy tile bundle,
 * or content query is loading — or when loading fails / times out, with Retry and Close window.
 */
export function PopoutLoadingPhase({
  target = POPOUT,
  subject,
  error,
  onRetry,
  onClose = closePopout,
  timeoutMs = POPOUT_LOAD_TIMEOUT_MS,
  fullScreen = false,
  titleAttr,
}: {
  target?: PopoutTarget | null
  subject?: string
  error?: string
  onRetry?: () => void
  onClose?: () => void
  timeoutMs?: number
  fullScreen?: boolean
  titleAttr?: string
}) {
  const engineName = useEngineDisplayName(null)
  const [timedOut, setTimedOut] = useState(false)
  const [attempt, setAttempt] = useState(0)

  useEffect(() => {
    setTimedOut(false)
    if (error || timeoutMs <= 0) return
    const timer = window.setTimeout(() => setTimedOut(true), timeoutMs)
    return () => clearTimeout(timer)
  }, [error, timeoutMs, attempt, subject])

  const handleRetry = () => {
    setTimedOut(false)
    setAttempt((n) => n + 1)
    if (onRetry) onRetry()
    else window.location.reload()
  }

  const view = popoutLoadingView({
    phase: 'loading',
    target,
    subject,
    engineName,
    error,
    timedOut,
  })

  return (
    <PopoutLoadingCard
      view={view}
      onRetry={handleRetry}
      onClose={onClose}
      fullScreen={fullScreen}
      titleAttr={titleAttr}
    />
  )
}

type BoundaryProps = {
  target?: PopoutTarget | null
  subject?: string
  onRetry?: () => void
  onClose?: () => void
  children: ReactNode
}

type BoundaryState = { error: string | null }

/** Catches lazy-chunk load or render failures in a pop-out window and shows the startup-style error card with Retry. */
export class PopoutErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null }

  static getDerivedStateFromError(error: unknown): BoundaryState {
    return { error: error instanceof Error ? error.message : String(error) }
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.warn('[popout] render failed', error, info.componentStack)
  }

  handleRetry = (): void => {
    this.setState({ error: null })
    this.props.onRetry?.()
  }

  render() {
    if (this.state.error !== null) {
      return (
        <PopoutLoadingPhase
          target={this.props.target}
          subject={this.props.subject}
          error={this.state.error}
          onRetry={this.handleRetry}
          onClose={this.props.onClose}
        />
      )
    }
    return this.props.children
  }
}
