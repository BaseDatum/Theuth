import { ArrowLeftRight } from 'lucide-react'
import { memo } from 'react'

export interface ParsedFallbackNotice {
  /** Subagent name when relayed (`↳ name error: model fallback: …` or `child` prop). */
  child?: string
  /** Previous model that hit the usage limit, when parsed. */
  from?: string
  /** Target model/harness switched to, when parsed. */
  to?: string
  /** Fallback step indicator (e.g. `1 of 2`), when present. */
  step?: string
  /** Remainder after `model fallback:` for messages that do not match the standard sentence. */
  detail: string
  /** Trimmed original message. */
  raw: string
}

const RELAY_PREFIX = /^↳\s*(\S+)\s+error:\s*/
const FALLBACK_PREFIX = /^model fallback:\s*/
const SWITCH_SENTENCE = /^(.+?)\s+hit a usage limit;\s*continuing on\s+(.+?)(?:\s*\(fallback\s+(\d+\s+of\s+\d+)\))?\.?$/i

/** Parse an `AgentEvent::Error` whose message starts with `model fallback:` (including a child-relayed prefix). */
export function parseFallbackNotice(text: string, child?: string): ParsedFallbackNotice | null {
  const raw = text.trim()
  let rest = raw
  let relayChild: string | undefined
  const relay = RELAY_PREFIX.exec(rest)
  if (relay) {
    relayChild = relay[1]
    rest = rest.slice(relay[0].length)
  }
  const prefix = FALLBACK_PREFIX.exec(rest)
  if (!prefix) return null
  const detail = rest.slice(prefix[0].length).trim()
  const match = SWITCH_SENTENCE.exec(detail)
  return {
    child: child ?? relayChild,
    from: match?.[1]?.trim(),
    to: match?.[2]?.trim(),
    step: match?.[3]?.trim(),
    detail,
    raw,
  }
}

/** Calm info row for a usage-limit model fallback switch (never a red error card). */
export const FallbackNotice = memo(function FallbackNotice({ notice }: { notice: ParsedFallbackNotice }) {
  return (
    <div
      role="status"
      data-notice="model-fallback"
      className="my-2 flex min-w-0 items-start gap-2 rounded-lg border border-border-subtle bg-layer-1/70 px-3 py-2 text-xs text-fg-secondary"
    >
      <ArrowLeftRight className="mt-0.5 size-3.5 shrink-0 text-fg-tertiary" aria-hidden="true" />
      <div className="min-w-0 flex-1 leading-5 wrap-anywhere">
        {notice.child && <span className="mr-1.5 text-fg-tertiary">↳ {notice.child}</span>}
        {notice.to && notice.from ? (
          <>
            Switched to <code className="font-mono text-foreground">{notice.to}</code> — usage limit on{' '}
            <code className="font-mono text-fg-secondary">{notice.from}</code>
            {notice.step && <span className="ml-1 text-fg-tertiary">({notice.step})</span>}
          </>
        ) : (
          <>
            Model fallback — <span className="text-foreground">{notice.detail || notice.raw}</span>
          </>
        )}
      </div>
    </div>
  )
})
