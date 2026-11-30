import { AppRenderer, type AppRendererProps } from '@theuth/apps/renderer'
import { Component, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { OpenUITheme } from '@/components/apps/openui-theme'
import { useDark } from '@/components/apps/theme'
import type { InvokeActionOptions } from '@/components/chat/surface/deck-context'
import { deckOpenUILibrary, handleDeckOpenUIAction } from './deck-openui-library'
import { analyzeDeckOpenUISource, createDeckOpenUIProvider } from './deck-openui-provider'
import type { DeckRuntimeStatus, InteractResponse, ScriptRevision } from './types'

class OpenUIRenderBoundary extends Component<
  { retryKey: string; children: ReactNode },
  { error: string | null; retryKey: string }
> {
  state = { error: null as string | null, retryKey: this.props.retryKey }

  static getDerivedStateFromError(e: unknown) {
    return { error: e instanceof Error ? e.message : String(e) }
  }

  static getDerivedStateFromProps(
    props: { retryKey: string },
    state: { retryKey: string },
  ) {
    return props.retryKey === state.retryKey
      ? null
      : { error: null, retryKey: props.retryKey }
  }

  render() {
    if (this.state.error !== null) {
      return (
        <div
          role="alert"
          data-deck-openui-runtime-error
          data-deck-section-error
          className="rounded-md border border-danger/30 bg-danger/10 px-2.5 py-2 text-xs text-danger"
        >
          OpenUI render error: {this.state.error}
        </div>
      )
    }
    return this.props.children
  }
}

export type DeckOpenUISectionProps = {
  deckId: string
  sectionId: string
  source: string
  dataKey?: string | null
  /** Section-scoped (and data_key-sliced) live/snapshot payload. */
  data: unknown
  /** Monotonic version counter bumped on live frames, snapshots, and runtime updates. */
  dataVersion?: number
  /** Timestamp of the latest frame/snapshot (exposed in `$deck_status.last_frame_at`). */
  lastFrameAt?: string | null
  runtime: DeckRuntimeStatus | null
  activeScript: ScriptRevision | null
  pinned?: boolean
  interactive?: boolean
  invokeAction: (
    action: string,
    args: Record<string, unknown>,
    opts?: InvokeActionOptions,
  ) => Promise<InteractResponse | null>
}

/**
 * First-class restricted OpenUI section renderer for Decks.
 * - Fails closed via static `check(source, tools)` against ONLY `deck_data`, `deck_status`,
 *   and declared actions of the approved `activeScript` (never session/MCP tools).
 * - Exposes live frame data as `$deck_data` (sliced by `data_key` when set) and runtime status
 *   as `$deck_status` (`{ state, last_frame_at, error }`) via `initialState`, overwriting any
 *   authored `$deck_data = {}` / `$deck_status = {}` default while preserving local `$state`.
 * - Keeps `generation` stable across live data frames — only bumps on `(source, dataKey, activeScript.rev)`.
 * - On live `dataVersion` / `data` / status changes, refreshes local `deck_data` / `deck_status` queries
 *   AND updates `$deck_data` / `$deck_status` state without remote Monty query spam.
 * - Surfaces static validation errors AND runtime/parse errors inline inside the section.
 */
export function DeckOpenUISection({
  deckId,
  sectionId,
  source,
  dataKey = null,
  data,
  dataVersion = 0,
  lastFrameAt = null,
  runtime,
  activeScript,
  pinned = false,
  interactive = true,
  invokeAction,
}: DeckOpenUISectionProps) {
  const dark = useDark()
  const approvedScript = activeScript?.status === 'approved' ? activeScript : null
  const approvedRev = approvedScript?.rev ?? null
  const [runtimeErrors, setRuntimeErrors] = useState<string[]>([])

  const analysis = useMemo(
    () => analyzeDeckOpenUISource(source, deckId, approvedScript),
    [source, deckId, approvedScript],
  )

  // Stable generation: bump ONLY when section content, data_key, or approved script rev changes.
  const genKey = `${source}\u0000${dataKey ?? ''}\u0000${approvedRev ?? ''}`
  const genRef = useRef({ key: genKey, generation: 0 })
  if (genRef.current.key !== genKey) {
    genRef.current = { key: genKey, generation: genRef.current.generation + 1 }
  }
  const generation = genRef.current.generation

  useEffect(() => {
    setRuntimeErrors([])
  }, [generation, dataVersion])

  // Keep refs synchronized so the memoized provider always observes fresh values without remounting.
  const dataRef = useRef(data)
  dataRef.current = data
  const runtimeStatusRef = useRef(runtime)
  runtimeStatusRef.current = runtime
  const activeScriptRef = useRef(approvedScript)
  activeScriptRef.current = approvedScript
  const pinnedRef = useRef(pinned)
  pinnedRef.current = pinned
  const interactiveRef = useRef(interactive)
  interactiveRef.current = interactive
  const invokeActionRef = useRef(invokeAction)
  invokeActionRef.current = invokeAction

  const provider = useMemo(
    () =>
      createDeckOpenUIProvider({
        deckId,
        sectionId,
        bindings: analysis.bindings,
        getSectionData: () => dataRef.current,
        getRuntime: () => runtimeStatusRef.current,
        getActiveScript: () => activeScriptRef.current,
        isPinned: () => pinnedRef.current,
        isInteractive: () => interactiveRef.current,
        invokeAction: (action, args, opts) => invokeActionRef.current(action, args, opts),
      }),
    [deckId, sectionId, analysis.bindings],
  )

  const effectiveLastFrameAt = lastFrameAt ?? runtime?.last_ok_at ?? null
  const liveInitialState = useMemo(
    () => ({
      $deck_data: data ?? {},
      $deck_status: {
        state: runtime?.state ?? 'stopped',
        last_frame_at: effectiveLastFrameAt,
        error: runtime?.last_error ?? null,
      },
    }),
    [data, runtime?.state, effectiveLastFrameAt, runtime?.last_error],
  )

  const appRuntimeRef = useRef<NonNullable<AppRendererProps['runtimeRef']>['current']>(null)

  const statusFingerprint = `${runtime?.state ?? ''}:${runtime?.stale ? 1 : 0}:${runtime?.run_epoch ?? 0}:${runtime?.step_count ?? 0}:${runtime?.last_error ?? ''}:${pinned ? 1 : 0}:${interactive ? 1 : 0}`
  const lastRefreshRef = useRef({
    generation,
    dataVersion,
    data,
    statusFingerprint,
  })

  // Refresh ONLY local `deck_data`/`deck_status` queries on live updates, preserving `$state`
  // and avoiding remote Monty queries on high-frequency frames.
  useEffect(() => {
    const prev = lastRefreshRef.current
    if (prev.generation !== generation) {
      lastRefreshRef.current = { generation, dataVersion, data, statusFingerprint }
      return
    }
    const changed =
      prev.dataVersion !== dataVersion ||
      prev.data !== data ||
      prev.statusFingerprint !== statusFingerprint
    if (!changed) return
    lastRefreshRef.current = { generation, dataVersion, data, statusFingerprint }
    if (analysis.ok && analysis.localQueryIds.length > 0) {
      appRuntimeRef.current?.refresh(analysis.localQueryIds)
    }
  }, [generation, dataVersion, data, statusFingerprint, analysis.ok, analysis.localQueryIds])

  const onAction = useCallback<NonNullable<AppRendererProps['onAction']>>((ev) => {
    handleDeckOpenUIAction(ev)
  }, [])

  const onError = useCallback<NonNullable<AppRendererProps['onError']>>((errors) => {
    if (!Array.isArray(errors) || errors.length === 0) {
      setRuntimeErrors([])
      return
    }
    const msgs = errors
      .map((e) => (e && typeof e.message === 'string' ? e.message : String(e)))
      .filter(Boolean)
    setRuntimeErrors(msgs.slice(0, 5))
  }, [])

  if (!analysis.ok) {
    return (
      <div
        role="alert"
        data-deck-openui-section={sectionId}
        data-deck-openui-error
        data-deck-section-error
        className="space-y-1 rounded-md border border-danger/30 bg-danger/10 px-2.5 py-2 text-xs text-danger"
      >
        <div className="font-medium">OpenUI section validation failed</div>
        <ul className="list-disc space-y-0.5 pl-4 text-[11px]">
          {analysis.diagnostics.slice(0, 5).map((d, i) => (
            <li key={`${d.at}-${d.code}-${i}`}>
              {d.at ? <code className="font-mono">{d.at}: </code> : null}
              {d.message}
            </li>
          ))}
        </ul>
      </div>
    )
  }

  return (
    <div
      data-deck-openui-section={sectionId}
      data-deck-openui-generation={generation}
      data-deck-openui-interactive={interactive || undefined}
      data-deck-openui-pinned={pinned || undefined}
      data-streamdown="openui"
      className="min-w-0 text-sm [&_a]:underline"
    >
      {runtimeErrors.length > 0 && (
        <div
          role="alert"
          data-deck-openui-runtime-error
          data-deck-section-error
          className="mb-2 space-y-0.5 rounded-md border border-danger/30 bg-danger/10 px-2.5 py-2 text-xs text-danger"
        >
          <div className="font-medium">OpenUI render warning</div>
          <ul className="list-disc space-y-0.5 pl-4 text-[11px]">
            {runtimeErrors.map((msg, i) => (
              <li key={i}>{msg}</li>
            ))}
          </ul>
        </div>
      )}
      <OpenUIRenderBoundary retryKey={`${sectionId}:${generation}`}>
        <OpenUITheme mode={dark ? 'dark' : 'light'}>
          <AppRenderer
            response={analysis.source}
            library={deckOpenUILibrary}
            isStreaming={false}
            generation={generation}
            provider={provider}
            initialState={liveInitialState}
            onAction={onAction}
            onError={onError}
            runtimeRef={appRuntimeRef}
          />
        </OpenUITheme>
      </OpenUIRenderBoundary>
    </div>
  )
}
