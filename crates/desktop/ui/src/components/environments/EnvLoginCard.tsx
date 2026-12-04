import { Link } from '@tanstack/react-router'
import { Check, Copy, ExternalLink, KeyRound, LogIn, RefreshCw, Terminal } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { ToolSpinner } from '@/components/chat/Indicators'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { usePickedMachine } from '@/components/settings/machine-target'
import { notify as toast } from '@/lib/notify'
import type { Entry } from '@/store/sessions'
import {
  formatEnvError,
  remotePressTooltip,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useRemoteMachineLabel,
  useSessionOwnerEngine,
} from './api'
import { LoginStatusBadge, NEEDS_LOGIN_BADGE_CLASS } from './Badges'
import { formatLoginRemaining, parseEnvLoginResult } from './helpers'
import type { LoginOutcome, LoginStatus } from './types'

type Tool = Extract<Entry, { kind: 'tool' }>

/**
 * 232 §16.3: Deliverable chat card for `env_login` tool calls.
 * Never executes the sign-in command automatically — the human owner presses **Sign in**
 * to invoke `run_environment_login` outside any sandbox. Displays live status, device-code
 * URL + verification code (when applicable), scrubbed output tail, and final state.
 */
export function EnvLoginCard({
  tool,
  session,
  readOnly,
}: {
  tool: Tool
  session: string
  readOnly?: boolean
}) {
  const ownerEngine = useSessionOwnerEngine(session)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const isRemoteOwner = ownerEngine !== null
  const remoteTip = isRemoteOwner ? remotePressTooltip(ownerLabel) : undefined
  const api = useOptionalEnvironmentsApi(ownerEngine)
  const invalidate = useInvalidateEnvironments()
  const pending = !tool.interrupted && (tool.pending || !tool.result)
  const failed = tool.result?.isError === true

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const receipt = useMemo(
    () => parseEnvLoginResult(tool.args, tool.result?.output),
    [tool.args, tool.result?.output],
  )

  const [signingIn, setSigningIn] = useState(false)
  const [outcome, setOutcome] = useState<LoginOutcome | null>(null)
  const [runError, setRunError] = useState<string | null>(null)
  const [copiedCode, setCopiedCode] = useState(false)
  const outputRef = useRef<HTMLPreElement | null>(null)

  useEffect(() => {
    if (outputRef.current) {
      outputRef.current.scrollTop = outputRef.current.scrollHeight
    }
  }, [outcome?.output_tail])

  const effectiveState: LoginStatus | null = signingIn
    ? 'running'
    : outcome
      ? outcome.state
      : null

  const triggerSignIn = async () => {
    if (!api || !receipt.env || !receipt.login || signingIn) return
    setSigningIn(true)
    setRunError(null)
    try {
      const res = await api.run_environment_login(receipt.env, receipt.login, session)
      setOutcome(res)
      invalidate(receipt.env, session)
      if (res.state === 'ok') {
        toast.success(`Signed in to ${receipt.env} (${receipt.login})`)
      } else {
        toast.error(`Sign-in finished with state: ${res.state}`)
      }
    } catch (e) {
      const msg = formatEnvError(e, ownerLabel)
      setRunError(msg)
      toast.error(msg)
    } finally {
      setSigningIn(false)
    }
  }

  const copyCode = async (code: string) => {
    try {
      await navigator.clipboard.writeText(code)
      setCopiedCode(true)
      setTimeout(() => setCopiedCode(false), 1800)
    } catch {
      toast.error('Could not copy device code')
    }
  }

  const remainingLabel =
    outcome?.state === 'ok' && outcome.expires_at_ms != null
      ? formatLoginRemaining(outcome.expires_at_ms, Date.now())
      : null

  return (
    <div
      data-env-login-card={receipt.card_id || undefined}
      className="my-2 min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1 text-sm"
    >
      {/* Header */}
      <div className="flex flex-wrap items-center gap-2 border-b border-border-subtle px-3.5 py-2.5">
        <KeyRound className="size-4 shrink-0 text-amber-600 dark:text-amber-400" />
        <span className="font-medium text-foreground">
          Sign in: {receipt.env || 'environment'}
          {receipt.login ? ` · ${receipt.login}` : ''}
        </span>
        {(pending || signingIn) && <ToolSpinner />}
        <div className="ml-auto flex items-center gap-1.5">
          {failed ? (
            <Badge variant="outline" className="border-danger-border bg-danger-bg text-[11px] font-medium text-danger">
              failed
            </Badge>
          ) : effectiveState ? (
            <LoginStatusBadge state={effectiveState} />
          ) : (
            <Badge variant="outline" className={NEEDS_LOGIN_BADGE_CLASS}>
              awaiting sign-in
            </Badge>
          )}
        </div>
      </div>

      {/* Reason */}
      {receipt.reason && (
        <p className="border-b border-border-subtle px-3.5 py-2 text-xs text-fg-secondary">
          {receipt.reason}
        </p>
      )}

      {/* Tool error */}
      {failed && tool.result && (
        <div className="px-3.5 py-2.5 font-mono text-xs text-danger wrap-anywhere whitespace-pre-wrap">
          {tool.result.output}
        </div>
      )}

      {/* RPC execution error */}
      {runError && (
        <div className="border-b border-border-subtle bg-danger-bg/40 px-3.5 py-2 font-mono text-xs text-danger wrap-anywhere whitespace-pre-wrap">
          {runError}
        </div>
      )}

      {/* Device-code verification URL + code */}
      {outcome?.device && (
        <div className="border-b border-border-subtle bg-amber-500/8 px-3.5 py-2.5 text-xs">
          <div className="mb-1 text-[11px] font-semibold tracking-wider text-amber-800 uppercase dark:text-amber-300">
            Device verification
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <a
              href={outcome.device.url}
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1 font-mono text-fg-accent hover:underline"
            >
              {outcome.device.url}
              <ExternalLink className="size-3" />
            </a>
            <div className="inline-flex items-center gap-1.5 rounded-md border border-amber-600/40 bg-layer-1 px-2.5 py-1">
              <span className="font-mono text-sm font-semibold tracking-wider text-foreground">
                {outcome.device.code}
              </span>
              <button
                type="button"
                aria-label="Copy device code"
                onClick={() => void copyCode(outcome.device!.code)}
                className="text-fg-tertiary hover:text-foreground"
              >
                {copiedCode ? <Check className="size-3.5 text-success" /> : <Copy className="size-3.5" />}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Interactive PTY indicator */}
      {outcome?.terminal_id && (
        <div className="flex items-center gap-2 border-b border-border-subtle px-3.5 py-2 text-xs text-fg-secondary">
          <Terminal className="size-3.5 shrink-0" />
          <span>
            Interactive terminal <span className="font-mono text-foreground">{outcome.terminal_id}</span>
          </span>
        </div>
      )}

      {/* Streamed / final scrubbed output tail */}
      {outcome?.output_tail && outcome.output_tail.trim().length > 0 && (
        <div className="border-b border-border-subtle px-3.5 py-2.5">
          <pre
            ref={outputRef}
            className="max-h-48 overflow-auto rounded-lg bg-layer-2 p-2.5 font-mono text-[11px] leading-5 text-fg-secondary wrap-anywhere whitespace-pre-wrap"
          >
            {outcome.output_tail}
          </pre>
        </div>
      )}

      {/* Remaining credential lifetime on success */}
      {remainingLabel && (
        <div className="border-b border-border-subtle bg-success-bg/40 px-3.5 py-2 text-xs text-success">
          Credentials valid · expires in <strong className="font-mono">{remainingLabel}</strong>
        </div>
      )}

      {/* Footer actions */}
      {!failed && !pending && (
        <div className="flex flex-wrap items-center gap-2 px-3.5 py-2.5">
          {!readOnly && receipt.env && receipt.login && outcome?.state !== 'ok' && (
            <Button
              size="sm"
              disabled={signingIn || isRemoteOwner || !api}
              title={remoteTip}
              onClick={() => void triggerSignIn()}
            >
              {signingIn ? (
                <>
                  <RefreshCw className="size-3.5 animate-spin" /> Signing in…
                </>
              ) : outcome ? (
                <>
                  <RefreshCw className="size-3.5" /> Retry sign in
                </>
              ) : (
                <>
                  <LogIn className="size-3.5" /> Sign in
                </>
              )}
            </Button>
          )}
          {receipt.env && (
            <Button size="sm" variant="outline" asChild>
              <Link to="/settings/environments/$name" params={{ name: receipt.env }} onClick={selectOwnerMachine}>
                <ExternalLink className="size-3" /> Inspect
              </Link>
            </Button>
          )}
          <span className="ml-auto text-[11px] text-fg-tertiary">
            agent: env_login
            {outcome?.state === 'ok'
              ? ' · signed in'
              : isRemoteOwner
                ? ` · open on ${ownerLabel} to sign in`
                : ' · human press required'}
          </span>
        </div>
      )}
    </div>
  )
}
