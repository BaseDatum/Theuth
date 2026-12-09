import { type FormEvent, useEffect, useId, useState } from 'react'
import { type Action, Row, errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'

/** Strip spaces, dashes, dots and parentheses, then accept only `+` and 8-15 digits (E.164); null when it is not one. */
export function normalizeOwner(raw: string): string | null {
  const v = raw.replace(/[\s\-().]/g, '')
  return /^\+\d{8,15}$/.test(v) ? v : null
}

const unset = (owner: string) => owner.trim() === '' || owner.trim() === '-'

/**
 * Channels › WhatsApp / Signal: the owner number, whose messages always reach the agent. With `canSet` (the engine
 * has the owner-set method) it is an editable field saved through `save`; without, the read-only value. Saving never
 * touches the link: it works linked or not.
 */
export function OwnerRow({ owner, canSet, save }: { owner: string; canSet: boolean; save: Action<string, { owner: string }> }) {
  const [saved, setSaved] = useState<string | null>(null)
  const [draft, setDraft] = useState<string | null>(null)
  const [invalid, setInvalid] = useState(false)
  const errorId = useId()
  // The saved answer stands in until the refetched status carries a new owner.
  useEffect(() => setSaved(null), [owner])
  const shown = saved ?? owner
  const value = draft ?? (unset(shown) ? '' : shown)
  const current = <span className="font-mono text-sm">{unset(shown) ? <span className="font-sans text-fg-tertiary">Not set</span> : shown}</span>
  const description = 'Messages from this number always reach the agent.'
  if (!canSet)
    return (
      <Row label="Owner number" description={description}>
        {current}
      </Row>
    )
  const normalized = normalizeOwner(value)
  const unchanged = draft === null || (normalized ?? value.trim()) === (unset(shown) ? '' : shown)
  const error = invalid ? 'Use international format, e.g. +15551234567' : save.isError ? errorText(save.error) : null
  const edit = (v: string) => {
    setDraft(v)
    setInvalid(false)
    if (save.isError) save.reset()
  }
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (unchanged || save.isPending) return
    if (!normalized) return setInvalid(true)
    save.mutate(normalized, {
      onSuccess: (r) => {
        setSaved(r.owner)
        setDraft(null)
      },
    })
  }
  return (
    <Row label="Owner number" description={description} wide>
      <div>
        <div className="mb-2">{current}</div>
        <form className="flex gap-2" onSubmit={submit}>
          <Input
            type="tel"
            value={value}
            onChange={(e) => edit(e.target.value)}
            placeholder="+15551234567"
            aria-label="Owner number"
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
            autoComplete="off"
            className="w-64 max-w-full font-mono"
            spellCheck={false}
          />
          <Button type="submit" variant="outline" disabled={unchanged || save.isPending}>
            Save
          </Button>
        </form>
        {error && (
          <p id={errorId} role="alert" className="mt-2 text-sm text-danger">
            {error}
          </p>
        )}
      </div>
    </Row>
  )
}
