import { Archive, Check, Globe, KeyRound, Lock, Shield, ShieldCheck, X } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { cn } from '@/lib/utils'
import {
  ENV_COLOR_DOT,
  FENCE_META,
  GUARD_MODE_LABEL,
  GUARD_MODE_SHORT,
  POLICY_RULES_LABEL,
  resolveFence,
} from './helpers'
import type { EnvColor, EnvStatus, Fence, GuardMode, LoginStatus, PolicyRules } from './types'

/** Orange accent classes for `ask_all` environments (232 §10 + mock §1/§4). */
export const ASK_ALL_BADGE_CLASS =
  'border-orange-600/60 bg-orange-500/10 text-orange-800 dark:border-orange-500/60 dark:bg-orange-500/15 dark:text-orange-300'

export const ASK_ALL_CHIP_CLASS =
  'border-orange-600/70 bg-orange-500/10 text-orange-800 hover:bg-orange-500/15 dark:border-orange-500/70 dark:bg-orange-500/15 dark:text-orange-300 dark:hover:bg-orange-500/20'

/** Amber accent classes for environments needing sign-in (232 §16.3). */
export const NEEDS_LOGIN_CHIP_CLASS =
  'border-amber-600/75 bg-amber-500/15 text-amber-900 hover:bg-amber-500/20 dark:border-amber-500/75 dark:bg-amber-500/15 dark:text-amber-200 dark:hover:bg-amber-500/25'

export const NEEDS_LOGIN_BADGE_CLASS =
  'border-amber-600/65 bg-amber-500/12 text-amber-900 dark:border-amber-500/65 dark:bg-amber-500/15 dark:text-amber-300'

/** Red/danger accent classes for paused chips (active environment archived or deleted; §21.3). */
export const PAUSED_CHIP_CLASS =
  'border-danger-border bg-danger-bg text-danger hover:bg-danger-bg/90'

export const ASK_ALL_BAND_CLASS =
  'border-b border-orange-600/40 bg-orange-500/12 text-orange-900 dark:border-orange-500/40 dark:bg-orange-500/15 dark:text-orange-200'

export function EnvColorDot({ color, className }: { color: EnvColor; className?: string }) {
  return <span aria-hidden="true" className={cn('inline-block size-2 shrink-0 rounded-full', ENV_COLOR_DOT[color], className)} />
}

export function EnvStatusBadge({ status, className }: { status: EnvStatus; className?: string }) {
  return (
    <Badge
      variant="outline"
      className={cn(
        'gap-1 text-[11px] font-medium',
        status === 'approved'
          ? 'border-success-border bg-success-bg text-success'
          : status === 'archived'
            ? 'border-border-subtle bg-layer-2/70 text-fg-tertiary'
            : 'border-border-strong bg-layer-2 text-fg-secondary',
        className,
      )}
    >
      {status === 'archived' && <Archive className="size-3" />}
      {status}
    </Badge>
  )
}

/** 232 §20.2: Network fence badge (normal / public only / listed hosts only) shown everywhere badges appear. */
export function EnvFenceBadge({
  fence,
  full = false,
  className,
}: {
  fence: Fence | null | undefined
  full?: boolean
  className?: string
}) {
  const resolved = resolveFence(fence)
  const meta = FENCE_META[resolved]
  const Icon = resolved === 'strict' ? Lock : resolved === 'standard' ? ShieldCheck : Globe
  return (
    <Badge
      variant="outline"
      title={meta.description}
      className={cn(
        'gap-1 text-[11px] font-medium',
        resolved === 'strict'
          ? 'border-purple-600/60 bg-purple-500/10 text-purple-800 dark:border-purple-500/60 dark:bg-purple-500/15 dark:text-purple-300'
          : resolved === 'standard'
            ? 'border-info-border bg-info-bg text-info'
            : 'border-border-subtle bg-transparent text-fg-secondary',
        className,
      )}
    >
      <Icon className="size-3" />
      {full ? meta.dialLabel : meta.shortLabel}
    </Badge>
  )
}

export function EnvRulesBadge({ rules, className }: { rules: PolicyRules; className?: string }) {
  return (
    <Badge
      variant="outline"
      className={cn(
        'text-[11px] font-medium',
        rules === 'ask_all'
          ? ASK_ALL_BADGE_CLASS
          : rules === 'read_only'
            ? 'border-warning-border bg-warning-bg text-warning'
            : rules === 'ask_writes'
              ? 'border-border-strong bg-layer-2 text-foreground'
              : 'border-border-subtle bg-transparent text-fg-secondary',
        className,
      )}
    >
      {POLICY_RULES_LABEL[rules]}
    </Badge>
  )
}

/** Effective confinement badge driven by the derived `guard` field (never stored `policy.guard`). Renders nothing for `off` / Machine. */
export function EnvSandboxedBadge({
  guard,
  compact = false,
  className,
}: {
  guard: GuardMode | null | undefined
  compact?: boolean
  className?: string
}) {
  if (guard !== 'sandboxed' && guard !== 'vm') return null
  const label = GUARD_MODE_SHORT[guard]
  const title = GUARD_MODE_LABEL[guard]
  if (compact) {
    return (
      <span
        data-env-sandboxed-badge=""
        title={title}
        className={cn(
          'inline-flex items-center gap-0.5 rounded-full border border-info-border bg-info-bg px-1.5 py-0 text-[10px] font-medium text-info',
          className,
        )}
      >
        <Shield className="size-2.5 shrink-0" />
        {label}
      </span>
    )
  }
  return (
    <Badge
      variant="outline"
      data-env-sandboxed-badge=""
      title={title}
      className={cn('gap-1 border-info-border bg-info-bg text-[11px] font-medium text-info', className)}
    >
      <Shield className="size-3" />
      {label}
    </Badge>
  )
}

export function EnvGuardBadge({ guard, full = false, className }: { guard: GuardMode; full?: boolean; className?: string }) {
  if (guard === 'off') return null
  return (
    <Badge
      variant="outline"
      data-env-sandboxed-badge=""
      title={GUARD_MODE_LABEL[guard]}
      className={cn('gap-1 border-info-border bg-info-bg text-[11px] font-medium text-info', className)}
    >
      <Shield className="size-3" />
      {full ? GUARD_MODE_LABEL[guard] : GUARD_MODE_SHORT[guard]}
    </Badge>
  )
}

export function EnvChecksBadge({ passed, className }: { passed: boolean | null; className?: string }) {
  if (passed === null) {
    return (
      <span className={cn('text-xs text-fg-tertiary', className)}>
        untested
      </span>
    )
  }
  return passed ? (
    <span className={cn('inline-flex items-center gap-1 text-xs font-medium text-success', className)}>
      <Check className="size-3.5" /> checks passed
    </span>
  ) : (
    <span className={cn('inline-flex items-center gap-1 text-xs font-medium text-danger', className)}>
      <X className="size-3.5" /> checks failed
    </span>
  )
}

export function LoginStatusBadge({ state, className }: { state: LoginStatus; className?: string }) {
  const label =
    state === 'ok'
      ? 'signed in'
      : state === 'expired'
        ? 'sign-in required'
        : state === 'running'
          ? 'signing in…'
          : 'unchecked'
  return (
    <Badge
      variant="outline"
      className={cn(
        'gap-1 text-[11px] font-medium',
        state === 'ok'
          ? 'border-success-border bg-success-bg text-success'
          : state === 'expired'
            ? NEEDS_LOGIN_BADGE_CLASS
            : state === 'running'
              ? 'border-info-border bg-info-bg text-info'
              : 'border-border-subtle bg-layer-2/60 text-fg-secondary',
        className,
      )}
    >
      <KeyRound className="size-3" />
      {label}
    </Badge>
  )
}
