// Secret display card for the `secret_show` deliverable tool (Plan §2.4, mock docs/mocks/secret-cards-mock.html §1).
// SECURITY (non-negotiable):
// - Never log or display a secret value's length (fixed-width mask always).
// - Values are fetched ONLY via owner-only `secret_show_reveal` RPC on explicit press.
// - Values live strictly in local component state — NEVER in TanStack Query cache, Zustand stores, or storage.
// - Mobile (`isMobile()`) is copy-only (no Reveal button).
// - Reveal auto re-hides after `reveal_timeout_secs` (default 15 s); Copy clears clipboard via `copySecret` after `clipboard_clear_secs` (default 30 s).

import { Check, Cloud, Copy, Eye, EyeOff, KeyRound, Lock, RotateCw, Shield } from 'lucide-react'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import { errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { notify } from '@/lib/notify'
import { isMobile } from '@/lib/platform'
import { copySecret } from '@/lib/secret-clipboard'
import {
  parseSecretShowReceipt,
  SECRET_UX_DEFAULTS,
  type SecretShowApi,
  type SecretShowCardView,
  type SecretShowField,
  type SecretSourceKind,
  useSecretShowApi,
} from '@/lib/secret-show-wire'
import { cn } from '@/lib/utils'
import type { Entry } from '@/store/sessions'
import { ToolSpinner } from './Indicators'
import { useNextPick } from './NextSteps'
import { toolCardFill } from './tool-card'

type Tool = Extract<Entry, { kind: 'tool' }>

/** Fixed-width mask that NEVER reflects the secret value's length. */
export const FIXED_SECRET_MASK = '••••••••••••••••'
/** Fixed-width mask for an unrevealed TOTP field. */
export const FIXED_TOTP_MASK = '••• •••'
/** SVG circle circumference for r=8 (`2 * Math.PI * 8`). */
export const TOTP_CIRCUMFERENCE = 2 * Math.PI * 8
// Read at use time, not module init: `SECRET_UX_DEFAULTS` is an imported const (release chunk order).
export const defaultRevealTimeoutSecs = () => SECRET_UX_DEFAULTS.reveal_timeout_secs
export const defaultClipboardClearSecs = () => SECRET_UX_DEFAULTS.clipboard_clear_secs
export const defaultCardTtlSecs = () => SECRET_UX_DEFAULTS.card_ttl_secs
export const DEFAULT_TOTP_PERIOD_SECS = 30
/** Countdown ring turns red strictly below 6 seconds. */
export const TOTP_URGENT_SECS = 6

/** Format milliseconds as `m:ss` / `mm:ss` (e.g., `10:00`, `0:05`). */
export function formatCountdown(ms: number): string {
  const secs = Math.max(0, Math.ceil(ms / 1000))
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

/** Format a numeric TOTP code with a midpoint space (`482 913` for 6 digits, `1234 5678` for 8 digits). */
export function formatTotpCode(code: string): string {
  const clean = code.replace(/\s+/g, '')
  if (clean.length === 6) return `${clean.slice(0, 3)} ${clean.slice(3)}`
  if (clean.length === 8) return `${clean.slice(0, 4)} ${clean.slice(4)}`
  return code
}

/** Stroke dashoffset for the TOTP SVG ring given remaining and total period seconds. */
export function totpDashOffset(remainingSecs: number, periodSecs: number): number {
  const period = periodSecs > 0 ? periodSecs : DEFAULT_TOTP_PERIOD_SECS
  const clamped = Math.max(0, Math.min(period, remainingSecs))
  return TOTP_CIRCUMFERENCE * (1 - clamped / period)
}

/** True when the TOTP ring should switch to urgent red (< 6 s). */
export function isTotpUrgent(remainingSecs: number): boolean {
  return remainingSecs < TOTP_URGENT_SECS
}

function sourceBadgeClass(kind: SecretSourceKind): string {
  switch (kind) {
    case 'vault':
      return 'text-[#7c3aed] border-[#c4b5fd] dark:text-[#a78bfa] dark:border-[#7c3aed]/50'
    case 'bw':
      return 'text-[#175ddc] border-[#93c5fd] dark:text-[#60a5fa] dark:border-[#175ddc]/50'
    case 'aws':
      return 'text-[#c2410c] border-[#fdba74] dark:text-[#fb923c] dark:border-[#c2410c]/50'
    default:
      return 'text-fg-secondary border-border-subtle'
  }
}

function SourceIcon({ kind }: { kind: SecretSourceKind }) {
  if (kind === 'bw') return <Shield className="size-4 text-[#175ddc] dark:text-[#60a5fa]" aria-hidden="true" />
  if (kind === 'aws') return <Cloud className="size-4 text-[#c2410c] dark:text-[#fb923c]" aria-hidden="true" />
  return <KeyRound className="size-4 text-[#7c3aed] dark:text-[#a78bfa]" aria-hidden="true" />
}

/** Infer source kind & badge for an expired fallback card constructed from `tool.args` after an engine restart. */
function inferSourceFromRef(ref: string): { kind: SecretSourceKind; badge: string; subtitle: string; fieldLabel: string } {
  if (ref.startsWith('bw/')) {
    const parts = ref.split('/')
    const conn = parts[1] ?? 'bitwarden'
    return { kind: 'bw', badge: `Bitwarden · ${conn}`, subtitle: ref, fieldLabel: 'Password' }
  }
  if (ref.startsWith('aws/')) {
    const parts = ref.split('/')
    const conn = parts[1] ?? 'aws'
    const hash = ref.indexOf('#')
    const key = hash >= 0 ? ref.slice(hash + 1) : 'Value'
    return { kind: 'aws', badge: `AWS · ${conn}`, subtitle: `AWS Secrets Manager · ${conn}`, fieldLabel: key || 'Value' }
  }
  return { kind: 'vault', badge: 'Vault', subtitle: 'Local vault secret', fieldLabel: 'Secret' }
}

/** Fallback expired card view when the engine no longer holds the in-memory grant (e.g. after restart). */
export function fallbackCardFromTool(tool: Tool, session: string, cardId: string | null): SecretShowCardView {
  const args = typeof tool.args === 'object' && tool.args !== null ? (tool.args as Record<string, unknown>) : {}
  const ref = typeof args.ref === 'string' && args.ref.trim() ? args.ref.trim() : 'secret'
  const reason = typeof args.reason === 'string' ? args.reason : ''
  const inferred = inferSourceFromRef(ref)
  const rawFields = Array.isArray(args.fields) ? args.fields.filter((f): f is string => typeof f === 'string') : []
  const fields: SecretShowField[] =
    rawFields.length > 0
      ? rawFields.map((k) => ({
          key: k,
          label: k === 'totp' ? 'TOTP' : k.charAt(0).toUpperCase() + k.slice(1),
          kind: k === 'totp' ? 'totp' : k === 'username' || k === 'uri' ? 'plain' : 'secret',
        }))
      : [{ key: 'value', label: inferred.fieldLabel, kind: 'secret' }]
  const createdMs = tool.finishedAt ?? tool.at ?? Date.now()
  return {
    id: cardId ?? tool.callId,
    session,
    title: ref,
    subtitle: inferred.subtitle,
    source_kind: inferred.kind,
    source_badge: inferred.badge,
    reason,
    fields,
    created_ms: createdMs,
    expires_ms: createdMs,
    expired: true,
    approved_by_you: true,
    allow_reveal: false,
    reveal_timeout_secs: defaultRevealTimeoutSecs(),
    clipboard_clear_secs: defaultClipboardClearSecs(),
  }
}

interface TotpWindow {
  periodSecs: number
  expiresAtMs: number
}

function FieldRow({
  card,
  field,
  expired,
  api,
  mobile,
}: {
  card: SecretShowCardView
  field: SecretShowField
  expired: boolean
  api: SecretShowApi | null
  mobile: boolean
}) {
  // Value lives strictly in component state; never persisted or placed in TanStack Query / stores.
  const [revealedValue, setRevealedValue] = useState<string | null>(null)
  const [totpWindow, setTotpWindow] = useState<TotpWindow | null>(null)
  const [totpRemaining, setTotpRemaining] = useState<number>(DEFAULT_TOTP_PERIOD_SECS)
  const [busyReveal, setBusyReveal] = useState(false)
  const [busyCopy, setBusyCopy] = useState(false)
  const [copied, setCopied] = useState(false)

  const hideTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const copyFeedbackTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const refreshingTotp = useRef(false)
  const mounted = useRef(true)

  const revealTimeoutMs = Math.max(1, card.reveal_timeout_secs || defaultRevealTimeoutSecs()) * 1000
  const clipboardClearSecs = Math.max(1, card.clipboard_clear_secs || defaultClipboardClearSecs())
  const canReveal = !expired && !mobile && card.allow_reveal
  const canCopy = !expired && card.allow_reveal

  const hide = useCallback(() => {
    clearTimeout(hideTimer.current)
    hideTimer.current = undefined
    setRevealedValue(null)
    setTotpWindow(null)
  }, [])

  // Cleanup on unmount: immediately drop timers and sensitive value state.
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      clearTimeout(hideTimer.current)
      clearTimeout(copyFeedbackTimer.current)
    }
  }, [])

  // Drop revealed value immediately if card expires or allow_reveal turns off.
  useEffect(() => {
    if (expired || !card.allow_reveal) hide()
  }, [expired, card.allow_reveal, hide])

  const fetchTotp = useCallback(async () => {
    if (!api || expired || refreshingTotp.current) return
    refreshingTotp.current = true
    try {
      const res = await api.secretShowReveal(card.id, field.key, 'totp')
      if (!mounted.current) return
      const period = res.totp && res.totp.period_secs > 0 ? res.totp.period_secs : DEFAULT_TOTP_PERIOD_SECS
      const remaining = res.totp && res.totp.remaining_secs > 0 ? res.totp.remaining_secs : period
      setRevealedValue(res.value)
      setTotpWindow({ periodSecs: period, expiresAtMs: Date.now() + remaining * 1000 })
      setTotpRemaining(remaining)
    } catch (e) {
      if (mounted.current) {
        hide()
        notify.error(errorText(e))
      }
    } finally {
      refreshingTotp.current = false
    }
  }, [api, card.id, expired, field.key, hide])

  // Live TOTP ticker + automatic rollover refresh while revealed & card unexpired.
  useEffect(() => {
    if (field.kind !== 'totp' || revealedValue === null || !totpWindow || expired) return
    const tick = () => {
      const left = Math.max(0, Math.ceil((totpWindow.expiresAtMs - Date.now()) / 1000))
      setTotpRemaining(left)
      if (left <= 0) void fetchTotp()
    }
    const timer = window.setInterval(tick, 1000)
    return () => window.clearInterval(timer)
  }, [field.kind, revealedValue, totpWindow, expired, fetchTotp])

  const onRevealToggle = async () => {
    if (revealedValue !== null) {
      hide()
      return
    }
    if (!api || !canReveal || busyReveal) return
    setBusyReveal(true)
    try {
      const purpose = field.kind === 'totp' ? 'totp' : 'reveal'
      const res = await api.secretShowReveal(card.id, field.key, purpose)
      if (!mounted.current) return
      setRevealedValue(res.value)
      if (field.kind === 'totp') {
        const period = res.totp && res.totp.period_secs > 0 ? res.totp.period_secs : DEFAULT_TOTP_PERIOD_SECS
        const remaining = res.totp && res.totp.remaining_secs > 0 ? res.totp.remaining_secs : period
        setTotpWindow({ periodSecs: period, expiresAtMs: Date.now() + remaining * 1000 })
        setTotpRemaining(remaining)
      }
      clearTimeout(hideTimer.current)
      hideTimer.current = setTimeout(() => {
        if (mounted.current) hide()
      }, revealTimeoutMs)
    } catch (e) {
      if (mounted.current) notify.error(errorText(e))
    } finally {
      if (mounted.current) setBusyReveal(false)
    }
  }

  const onCopy = async () => {
    if (!api || !canCopy || busyCopy) return
    setBusyCopy(true)
    try {
      const purpose = field.kind === 'totp' ? 'totp' : 'copy'
      const res = await api.secretShowReveal(card.id, field.key, purpose)
      await copySecret(res.value, clipboardClearSecs * 1000)
      if (!mounted.current) return
      setCopied(true)
      notify.success(`Copied — clipboard clears in ${clipboardClearSecs} s`)
      clearTimeout(copyFeedbackTimer.current)
      copyFeedbackTimer.current = setTimeout(() => {
        if (mounted.current) setCopied(false)
      }, 1800)
    } catch (e) {
      if (mounted.current) notify.error(errorText(e))
    } finally {
      if (mounted.current) setBusyCopy(false)
    }
  }

  const isRevealed = revealedValue !== null && !expired
  const periodSecs = totpWindow?.periodSecs ?? DEFAULT_TOTP_PERIOD_SECS
  const urgent = isTotpUrgent(totpRemaining)

  return (
    <div
      data-secret-field={field.key}
      className="mt-1.5 flex items-center gap-2 rounded-lg border border-border-subtle py-1.5 pr-1.5 pl-2.5"
    >
      <span className="w-16 shrink-0 truncate text-[11px] text-fg-secondary">{field.label}</span>
      <span
        data-secret-value=""
        className="min-w-0 flex-1 truncate font-mono text-[13px] select-all"
      >
        {field.kind === 'totp' ? (
          <span className="inline-flex items-center gap-1.5">
            <svg className="size-4 shrink-0" viewBox="0 0 20 20" aria-hidden="true">
              <circle cx="10" cy="10" r="8" fill="none" stroke="currentColor" strokeOpacity="0.2" strokeWidth="3" />
              <circle
                data-totp-arc=""
                cx="10"
                cy="10"
                r="8"
                fill="none"
                stroke={isRevealed ? (urgent ? '#dc2626' : '#16a34a') : 'currentColor'}
                strokeOpacity={isRevealed ? 1 : 0.25}
                strokeWidth="3"
                strokeDasharray={TOTP_CIRCUMFERENCE.toFixed(1)}
                strokeDashoffset={isRevealed ? totpDashOffset(totpRemaining, periodSecs).toFixed(2) : '0'}
                transform="rotate(-90 10 10)"
              />
            </svg>
            <span data-totp-code="" className="tabular-nums">
              {isRevealed ? formatTotpCode(revealedValue) : FIXED_TOTP_MASK}
            </span>
          </span>
        ) : isRevealed ? (
          revealedValue
        ) : (
          FIXED_SECRET_MASK
        )}
      </span>
      {expired ? (
        <Button variant="outline" size="xs" disabled>
          Expired
        </Button>
      ) : (
        <div className="flex shrink-0 items-center gap-1">
          {canReveal && (
            <Button
              type="button"
              variant="outline"
              size="xs"
              disabled={busyReveal}
              aria-label={isRevealed ? `Hide ${field.label}` : `Reveal ${field.label}`}
              onClick={() => void onRevealToggle()}
            >
              {isRevealed ? <EyeOff className="size-3" /> : <Eye className="size-3" />}
              {isRevealed ? 'Hide' : 'Reveal'}
            </Button>
          )}
          <Button
            type="button"
            variant="outline"
            size="xs"
            disabled={busyCopy || !card.allow_reveal}
            aria-label={`Copy ${field.label}`}
            className={cn(copied && 'border-success/60 text-success')}
            onClick={() => void onCopy()}
          >
            {copied ? <Check className="size-3" /> : <Copy className="size-3" />}
            {copied ? 'Copied' : 'Copy'}
          </Button>
        </div>
      )}
    </div>
  )
}

/** Presentational + interactive body for a resolved `SecretShowCardView`. */
export function SecretShowCardBody({
  card,
  session,
  refForRetry,
  api,
  mobile = isMobile(),
}: {
  card: SecretShowCardView
  session: string
  refForRetry?: string
  api: SecretShowApi | null
  mobile?: boolean
}) {
  const [now, setNow] = useState(() => Date.now())
  const expired = card.expired || now >= card.expires_ms

  useEffect(() => {
    if (expired) return
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [expired])

  const totalMs = Math.max(1000, card.expires_ms - card.created_ms)
  const leftMs = Math.max(0, card.expires_ms - now)
  const pct = expired ? 0 : Math.max(0, Math.min(100, (leftMs / totalMs) * 100))
  const clearSecs = card.clipboard_clear_secs || defaultClipboardClearSecs()
  const ttlMins = Math.max(1, Math.round(totalMs / 60_000) || Math.round(defaultCardTtlSecs() / 60))
  const shownTime = new Date(card.created_ms).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })

  const askAgain = () => {
    const target = refForRetry || card.title
    useNextPick.getState().pick(session, `Please show ${target} again.`)
  }

  return (
    <section
      data-secret-show-card={card.id}
      aria-label={`Secret card for ${card.title}`}
      className={cn(
        'my-2 min-w-0 max-w-[520px] rounded-xl border border-border-subtle px-4 py-3.5 text-sm',
        toolCardFill,
        expired && 'opacity-55',
      )}
    >
      <div className="mb-2.5 flex items-center gap-2.5">
        <div className="grid size-[30px] shrink-0 place-items-center rounded-lg bg-layer-2">
          <SourceIcon kind={card.source_kind} />
        </div>
        <div className="min-w-0 flex-1">
          <div className={cn('truncate font-semibold', (card.source_kind === 'vault' || card.source_kind === 'aws') && 'font-mono')}>
            {card.title}
          </div>
          {card.subtitle && (
            <div className={cn('truncate text-xs text-fg-secondary', card.source_kind === 'bw' && 'font-mono')}>
              {card.subtitle}
            </div>
          )}
        </div>
        <span
          data-source-badge=""
          className={cn('shrink-0 rounded-full border px-2 py-0.5 text-[11px] font-medium whitespace-nowrap', sourceBadgeClass(card.source_kind))}
        >
          {card.source_badge}
        </span>
      </div>

      {!expired && card.reason && (
        <div className="mb-2.5 rounded-lg bg-layer-2 px-2.5 py-2 text-[13px] wrap-anywhere">
          {card.reason}
        </div>
      )}

      <div>
        {card.fields.map((field) => (
          <FieldRow key={field.key} card={card} field={field} expired={expired} api={api} mobile={mobile} />
        ))}
      </div>

      {!expired && (
        <div className="mt-2.5 h-[3px] overflow-hidden rounded-full bg-layer-2">
          <div
            data-expiry-bar=""
            className="h-full bg-primary transition-[width] duration-1000 ease-linear"
            style={{ width: `${pct.toFixed(2)}%` }}
          />
        </div>
      )}

      {expired ? (
        <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2 text-[11.5px] text-fg-secondary">
          <span>Hidden after {ttlMins} min — value never kept in the transcript</span>
          <Button type="button" variant="ghost" size="xs" onClick={askAgain}>
            <RotateCw className="size-3" />
            Ask to show again
          </Button>
        </div>
      ) : (
        <div className="mt-2.5 flex flex-col gap-1 text-[11.5px] text-fg-secondary">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1">
              <Lock className="size-3 shrink-0" aria-hidden="true" />
              The agent never sees this value
            </span>
            <span data-expiry-text="" className="tabular-nums">
              Card expires in {formatCountdown(leftMs)}
            </span>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-2 opacity-75">
            <span>Clipboard clears after {clearSecs} s</span>
            <span>
              Shown {shownTime}
              {card.approved_by_you ? ' · read approved by you' : ''}
            </span>
          </div>
        </div>
      )}
    </section>
  )
}

/** Deliverable transcript card for `secret_show`. */
export const SecretShowCard = memo(function SecretShowCard({ tool, session }: { tool: Tool; session: string }) {
  const api = useSecretShowApi()
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const output = tool.result?.output ?? ''
  const cardId = tool.result && !tool.result.isError ? parseSecretShowReceipt(output) : null
  const args = typeof tool.args === 'object' && tool.args !== null ? (tool.args as Record<string, unknown>) : {}
  const refForRetry = typeof args.ref === 'string' ? args.ref : undefined

  const [card, setCard] = useState<SecretShowCardView | null>(null)
  const [loaded, setLoaded] = useState(false)

  useEffect(() => {
    if (!cardId || !api) {
      setLoaded(true)
      return
    }
    let live = true
    setLoaded(false)
    void api
      .secretShowCard(cardId)
      .then((view) => {
        if (!live) return
        setCard(view)
        setLoaded(true)
      })
      .catch(() => {
        if (!live) return
        setCard(null)
        setLoaded(true)
      })
    return () => {
      live = false
    }
  }, [api, cardId])

  if (running) {
    return (
      <div className={cn('my-2 flex max-w-[520px] items-center gap-2 rounded-xl border border-border-subtle px-4 py-3 text-sm text-fg-secondary', toolCardFill)}>
        <KeyRound className="size-4 shrink-0" aria-hidden="true" />
        <span>Preparing secret card…</span>
        <ToolSpinner />
      </div>
    )
  }

  if (tool.result?.isError) {
    return (
      <div className={cn('my-2 max-w-[520px] rounded-xl border border-danger-border px-4 py-3 text-sm', toolCardFill)}>
        <div className="flex items-center gap-2 font-medium text-danger">
          <KeyRound className="size-4 shrink-0" aria-hidden="true" />
          <span>Could not show secret</span>
        </div>
        <p className="mt-1 font-mono text-xs text-fg-secondary wrap-anywhere">{tool.result.output}</p>
      </div>
    )
  }

  if (!loaded && cardId && api) {
    return (
      <div className={cn('my-2 flex max-w-[520px] items-center gap-2 rounded-xl border border-border-subtle px-4 py-3 text-sm text-fg-secondary', toolCardFill)}>
        <KeyRound className="size-4 shrink-0" aria-hidden="true" />
        <span>Loading secret card…</span>
        <ToolSpinner />
      </div>
    )
  }

  const view = card ?? fallbackCardFromTool(tool, session, cardId)
  return <SecretShowCardBody card={view} session={session} refForRetry={refForRetry} api={api} />
})
