import { useQuery } from '@tanstack/react-query'
import { useId, useRef, useState } from 'react'
import { fromGetter, setterField } from '@/components/settings/copy/fields'
import { Row, useAction } from '@/components/settings/shared'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { queryKeys, useApi } from '@/lib/rpc'

/** The engine refuses a non-zero limit below this (`set_peer_chain_limit`). */
const MIN = 16
const MAX = 4_294_967_295
const FALLBACK = 256

/** The typed text as a limit: a whole number from 16 up, or why not. */
function parse(raw: string): { ok: number } | { error: string } {
  const text = raw.trim()
  if (!/^\d+$/.test(text) || Number(text) < MIN) return { error: `Must be at least ${MIN}, or turn on Unlimited.` }
  if (Number(text) > MAX) return { error: `Must be at most ${MAX}, or turn on Unlimited.` }
  return { ok: Number(text) }
}

/**
 * Settings › Agent › Loop › Agent-to-agent: how many agent-to-agent hand-offs run before the user speaks again.
 * `peer_chain_limit()` is the live value (0 = no limit); it is not in `info`, so it has its own query.
 * Below 16 is refused inline and never sent; the number keeps its last value while Unlimited is on.
 */
export function PeerChainLimitRow() {
  const api = useApi()
  const id = useId()
  const limit = useQuery({ queryKey: queryKeys.peerChainLimit, queryFn: () => api.peer_chain_limit() })
  const [draft, setDraft] = useState<string | null>(null)
  const lastFinite = useRef(FALLBACK)
  const save = useAction((n: number) => api.set_peer_chain_limit(n), { keys: [queryKeys.peerChainLimit] })

  const stored = limit.data
  if (stored !== undefined && stored >= MIN) lastFinite.current = stored
  const unlimited = stored === 0
  const text = draft ?? String(lastFinite.current)
  const parsed = draft === null ? null : parse(draft)
  const error = parsed && 'error' in parsed ? parsed.error : null

  const write = (n: number) => save.mutate(n, { onSettled: () => setDraft(null) })
  const commit = () => {
    if (parsed && 'ok' in parsed && parsed.ok !== stored) write(parsed.ok)
  }
  const toggle = (on: boolean) => {
    if (on) return write(0)
    write(parsed && 'ok' in parsed ? parsed.ok : lastFinite.current)
  }

  return (
    <Row
      wide
      label="Peer chain limit"
      description="How many agent-to-agent hand-offs can run before you speak again. When it's reached, agents can't message each other until you send any message."
      copy={setterField('peer-chain-limit', 'Peer chain limit', stored, 'set_peer_chain_limit', {
        read: fromGetter('peer_chain_limit'),
        format: (v) => (v === 0 ? 'unlimited' : String(v)),
      })}
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-2">
        <Input
          type="number"
          inputMode="numeric"
          aria-label="Peer chain limit"
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? `${id}-error` : undefined}
          min={MIN}
          step={1}
          value={text}
          disabled={unlimited || stored === undefined}
          className="w-28 text-right"
          onChange={(e) => setDraft(e.currentTarget.value)}
          onBlur={commit}
          onKeyDown={(e) => {
            if (e.key === 'Enter') e.currentTarget.blur()
          }}
        />
        <label className="flex items-center gap-2 text-sm">
          <Switch aria-label="Unlimited" checked={unlimited} disabled={stored === undefined || save.isPending} onCheckedChange={toggle} />
          Unlimited
        </label>
        {error && (
          <p id={`${id}-error`} role="alert" className="basis-full text-[13px] text-destructive">
            {error}
          </p>
        )}
      </div>
    </Row>
  )
}
