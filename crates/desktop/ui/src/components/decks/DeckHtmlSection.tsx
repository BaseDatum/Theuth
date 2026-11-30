import { X } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useDark } from '@/components/apps/theme'
import type { InvokeActionOptions } from '@/components/chat/surface/deck-context'
import { pageDefaults, useHtmlPageTheme } from '@/lib/page-theme'
import { pageDrop, pagePut } from '@/lib/pages'
import { isTauri } from '@/lib/tauri'
import {
  buildDeckHtmlDocument,
  createGuestActionRateLimiter,
  DECK_BRIDGE_CHANNEL,
  DECK_HTML_SANDBOX,
  generateDeckNonce,
  handleDeckHtmlMessage,
  sanitizeDeckThemeVars,
} from './deck-html-bridge'
import type { InteractResponse } from './types'

export type DeckHtmlStatusPayload = {
  state: string
  last_frame_at: string | null
  error: string | null
}

type GuestErrorEntry = {
  message: string
  line?: number
  source?: string
}

type Props = {
  sectionId: string
  title: string
  html: string
  data: unknown
  /** Optional runtime status exposed as `window.theuthDeck.status` and via `onStatus`. */
  status?: DeckHtmlStatusPayload
  /** Optional explicit max height in px (80–2000). Defaults to 2000 px (420 px in compact mode). */
  maxHeight?: number | null
  compact?: boolean
  /** True when rendering a pinned historical snapshot (blocks all guest-initiated actions). */
  pinned?: boolean
  /** False when hosted in a non-interactive preview tile (blocks guest-initiated actions). */
  interactive?: boolean
  onAction?: (
    action: string,
    args: Record<string, unknown>,
    opts?: InvokeActionOptions,
  ) => Promise<InteractResponse | null> | void
}

type FrameSource =
  | { kind: 'loading' }
  | { kind: 'url'; url: string }
  | { kind: 'srcdoc'; html: string }
  | { kind: 'error' }

/**
 * Strictly sandboxed HTML section renderer for Decks.
 * - Uses `sandbox="allow-scripts"` ONLY (no `allow-same-origin`, no `allow-forms`, no popups, no top-nav).
 * - Injects `window.theuthDeck = { data, status, onData(fn)->unsub, onStatus(fn)->unsub, ... }` and
 *   host theme CSS variables into `:root` before author code runs, updating live on theme changes.
 * - Auto-sizes via ResizeObserver (`kind: "height"`) up to `maxHeight` (or 2000 px), then scrolls.
 * - Captures guest script exceptions, unhandled rejections, and `console.error` calls via
 *   `kind: "error"` and displays them as a readable inline alert inside the section.
 */
export function DeckHtmlSection({
  sectionId,
  title,
  html,
  data,
  status,
  maxHeight = null,
  compact = false,
  pinned = false,
  interactive = true,
  onAction,
}: Props) {
  const iframeRef = useRef<HTMLIFrameElement | null>(null)
  const readyRef = useRef(false)
  const rateLimiterRef = useRef(createGuestActionRateLimiter())
  const dark = useDark()
  const pageTheme = useHtmlPageTheme()
  const theme: 'dark' | 'light' = dark ? 'dark' : 'light'

  const themeVars = useMemo(() => {
    const base = pageDefaults(theme)
    return sanitizeDeckThemeVars({
      ...base,
      ...(pageTheme.appearance === theme ? pageTheme.variables : {}),
    })
  }, [theme, pageTheme])

  const initialThemeVarsRef = useRef(themeVars)
  initialThemeVarsRef.current = themeVars

  // Fresh cryptographic nonce per (sectionId, html) revision prevents stale nonces and pageDrop/pagePut races.
  const nonce = useMemo(() => generateDeckNonce(), [sectionId, html])
  const docHtml = useMemo(
    () => buildDeckHtmlDocument(html, nonce, initialThemeVarsRef.current),
    [html, nonce],
  )

  const [frame, setFrame] = useState<FrameSource>(() =>
    isTauri() ? { kind: 'loading' } : { kind: 'srcdoc', html: docHtml },
  )
  const [height, setHeight] = useState<number | null>(null)
  const [guestErrors, setGuestErrors] = useState<GuestErrorEntry[]>([])

  const effectiveStatus: DeckHtmlStatusPayload = useMemo(
    () =>
      status ?? {
        state: 'stopped',
        last_frame_at: null,
        error: null,
      },
    [status],
  )

  const dataRef = useRef(data)
  dataRef.current = data
  const statusRef = useRef(effectiveStatus)
  statusRef.current = effectiveStatus
  const themeRef = useRef(theme)
  themeRef.current = theme
  const themeVarsRef = useRef(themeVars)
  themeVarsRef.current = themeVars
  const maxHeightRef = useRef(maxHeight)
  maxHeightRef.current = maxHeight
  const onActionRef = useRef(onAction)
  onActionRef.current = onAction
  const pinnedRef = useRef(pinned)
  pinnedRef.current = pinned
  const interactiveRef = useRef(interactive)
  interactiveRef.current = interactive
  const compactRef = useRef(compact)
  compactRef.current = compact

  const postToFrame = (msg: Record<string, unknown>) => {
    const win = iframeRef.current?.contentWindow
    if (!win) return
    win.postMessage({ channel: DECK_BRIDGE_CHANNEL, nonce, ...msg }, '*')
  }

  const postData = (payload: unknown) => {
    postToFrame({ kind: 'data', payload })
  }

  const postStatus = (st: DeckHtmlStatusPayload) => {
    postToFrame({ kind: 'status', status: st })
  }

  const postTheme = (mode: 'light' | 'dark') => {
    postToFrame({ kind: 'theme', theme: mode })
  }

  const postThemeVars = (vars: Record<string, string>) => {
    postToFrame({ kind: 'theme_vars', vars })
  }

  const postActionResult = (
    requestId: string,
    ok: boolean,
    result: unknown,
    error: string | null,
  ) => {
    postToFrame({ kind: 'action_result', requestId, ok, result: result ?? null, error })
  }

  // Register strict-profile page in Tauri (`theuth-page` custom protocol with `DeckStrict` HTTP CSP).
  // Never mount `srcDoc` in Tauri while pending or after failure.
  useEffect(() => {
    readyRef.current = false
    rateLimiterRef.current.reset()
    setHeight(null)
    setGuestErrors([])

    if (!isTauri()) {
      setFrame({ kind: 'srcdoc', html: docHtml })
      return
    }

    setFrame({ kind: 'loading' })
    let alive = true
    const key = `deck-sec-${sectionId}-${nonce}`
    void pagePut(key, docHtml, 'deck')
      .then((url) => {
        if (alive) setFrame({ kind: 'url', url })
      })
      .catch(() => {
        if (alive) setFrame({ kind: 'error' })
      })
    return () => {
      alive = false
      readyRef.current = false
      void pageDrop(key).catch(() => {})
    }
  }, [docHtml, nonce, sectionId])

  useEffect(() => {
    setHeight(null)
  }, [compact, maxHeight])

  // Receive host-validated intents from this exact iframe + opaque `'null'` origin + nonce only.
  useEffect(() => {
    let mounted = true
    const onMessage = (ev: MessageEvent) => {
      const ua =
        typeof navigator !== 'undefined'
          ? (navigator as Navigator & { userActivation?: { isActive?: boolean } }).userActivation
          : undefined
      handleDeckHtmlMessage(ev, {
        expectedSource: iframeRef.current?.contentWindow,
        expectedNonce: nonce,
        focused: typeof document !== 'undefined' && document.activeElement === iframeRef.current,
        userActivationActive: ua?.isActive === true,
        pinned: pinnedRef.current,
        interactive: interactiveRef.current,
        compact: compactRef.current,
        maxHeight: maxHeightRef.current,
        allowAction: () => rateLimiterRef.current.allow(),
        onReady: () => {
          readyRef.current = true
          postTheme(themeRef.current)
          postThemeVars(themeVarsRef.current)
          postStatus(statusRef.current)
          postData(dataRef.current)
        },
        onResize: (nextHeight) => {
          if (mounted) setHeight(nextHeight)
        },
        onError: (err) => {
          if (!mounted) return
          setGuestErrors((prev) => {
            if (prev.some((p) => p.message === err.message && p.line === err.line)) return prev
            return [...prev.slice(-4), err]
          })
        },
        onActionDenied: (requestId, reason) => {
          if (mounted) postActionResult(requestId, false, null, reason)
        },
        onAction: (action, args, requestId) => {
          const handler = onActionRef.current
          if (!handler) {
            if (requestId && mounted) {
              postActionResult(requestId, false, null, 'Deck actions are unavailable')
            }
            return
          }
          const callOpts: InvokeActionOptions | undefined = requestId
            ? {
                requestId,
                privateOnly: true,
                silent: true,
                throwOnError: true,
              }
            : undefined
          const maybePromise = handler(action, args, callOpts)
          if (!requestId) return
          void Promise.resolve(maybePromise).then(
            (res) => {
              if (!mounted) return
              if (res && typeof res === 'object' && 'ok' in res) {
                if (res.ok) {
                  postActionResult(requestId, true, res.result ?? null, null)
                } else {
                  postActionResult(requestId, false, null, res.error ?? 'Action failed')
                }
              } else {
                postActionResult(requestId, true, res ?? null, null)
              }
            },
            (err: unknown) => {
              if (!mounted) return
              const msg = err instanceof Error ? err.message : String(err)
              postActionResult(requestId, false, null, msg || 'Action failed')
            },
          )
        },
      })
    }
    window.addEventListener('message', onMessage)
    return () => {
      mounted = false
      window.removeEventListener('message', onMessage)
    }
  }, [nonce])

  // Push live snapshot / transient frame updates (including explicit `null` payloads) once ready.
  useEffect(() => {
    if (readyRef.current) {
      postData(data)
    }
  }, [data, nonce])

  // Push runtime status updates once ready.
  useEffect(() => {
    if (readyRef.current) {
      postStatus(effectiveStatus)
    }
  }, [effectiveStatus, nonce])

  // Forward host theme & `:root` CSS variable updates once ready.
  useEffect(() => {
    if (readyRef.current) {
      postTheme(theme)
      postThemeVars(themeVars)
    }
  }, [theme, themeVars, nonce])

  const heightClass = compact ? 'h-48' : 'h-64'

  if (frame.kind === 'loading') {
    return (
      <div
        className={`flex ${heightClass} w-full items-center justify-center rounded-md bg-layer-2/40 text-xs text-fg-tertiary`}
        data-deck-html-section={sectionId}
        data-deck-html-state="loading"
      >
        Loading sandboxed HTML…
      </div>
    )
  }

  if (frame.kind === 'error') {
    return (
      <div
        role="alert"
        className={`flex ${heightClass} w-full items-center justify-center rounded-md border border-danger/30 bg-danger/10 text-xs text-danger`}
        data-deck-html-section={sectionId}
        data-deck-html-state="error"
        data-deck-section-error
      >
        Unable to load sandboxed HTML section.
      </div>
    )
  }

  return (
    <div className="space-y-1.5">
      {guestErrors.length > 0 && (
        <div
          role="alert"
          data-deck-html-error
          data-deck-section-error
          className="rounded-md border border-danger/30 bg-danger/10 px-2.5 py-2 text-xs text-danger"
        >
          <div className="flex items-center justify-between gap-2 font-medium">
            <span>HTML script error</span>
            <button
              type="button"
              aria-label="Dismiss error"
              className="rounded p-0.5 hover:bg-danger/15"
              onClick={() => setGuestErrors([])}
            >
              <X className="size-3" />
            </button>
          </div>
          <ul className="mt-1 space-y-0.5 font-mono text-[11px]">
            {guestErrors.map((err, i) => (
              <li key={`${err.message}-${err.line ?? i}`} className="break-words">
                {err.line ? `Line ${err.line}: ` : ''}
                {err.message}
              </li>
            ))}
          </ul>
        </div>
      )}
      <iframe
        key={nonce}
        ref={iframeRef}
        title={title || 'Deck HTML section'}
        sandbox={DECK_HTML_SANDBOX}
        src={frame.kind === 'url' ? frame.url : undefined}
        srcDoc={frame.kind === 'srcdoc' ? frame.html : undefined}
        referrerPolicy="no-referrer"
        style={height !== null ? { height: `${height}px` } : undefined}
        className={`${height === null ? heightClass : ''} w-full rounded-md border-0 bg-transparent`}
        data-deck-html-section={sectionId}
        data-deck-html-state="ready"
        data-deck-html-height={height ?? undefined}
      />
    </div>
  )
}
