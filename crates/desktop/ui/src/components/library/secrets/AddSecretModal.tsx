import { useEffect, useRef, useState } from 'react'
import { useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import type { SecretInfo } from '@/rpc/bindings/method.secrets.output'
import { AddConnection } from './AddConnection'
import { keyStoreLabel, validateSecretName } from './vaultFilter'

/**
 * Add a local vault secret via `set_secret(name, value, note)`.
 * The value lives in component state only, is masked, and is cleared on submit or close.
 * Note: `set_secret` supports `(name, value, note)` only (no expiry or external destination).
 */
export function AddSecretModal({
  open,
  onOpenChange,
  existingNames,
  keyStore,
  onCreated,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  existingNames: readonly string[]
  keyStore?: string
  onCreated?: (name: string) => void
}) {
  const api = useApi()
  const [name, setName] = useState('')
  const [value, setValue] = useState('')
  const [note, setNote] = useState('')
  const [touched, setTouched] = useState(false)
  const nameRef = useRef<HTMLInputElement>(null)

  const reset = () => {
    setName('')
    setValue('')
    setNote('')
    setTouched(false)
  }

  useEffect(() => {
    if (!open) {
      setValue('')
      return
    }
    const t = setTimeout(() => nameRef.current?.focus(), 40)
    return () => clearTimeout(t)
  }, [open])

  const validation = validateSecretName(name, existingNames)
  const save = useAction(
    (v: { name: string; value: string; note: string }) => api.set_secret(v.name, v.value, v.note || null),
    {
      keys: [queryKeys.secrets],
      onSuccess: (s) => {
        reset()
        toast.success(`Stored ${s.name} v${s.current}`)
        onCreated?.(s.name)
        onOpenChange(false)
      },
    },
  )

  const ready = validation.ok && value.length > 0 && !save.isPending

  const handleOpenChange = (next: boolean) => {
    if (!next) reset()
    onOpenChange(next)
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Add secret to local vault</DialogTitle>
          <DialogDescription>
            Stored in {keyStoreLabel(keyStore)}. Values are write-only and never echoed back; the agent references them by placeholder.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-3.5"
          onSubmit={(e) => {
            e.preventDefault()
            setTouched(true)
            if (!validation.ok || !value) return
            save.mutate({ name: validation.name, value, note: note.trim() })
          }}
        >
          <div className="flex flex-col gap-1.5">
            <label htmlFor="vault-add-name" className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              Secret name
            </label>
            <Input
              id="vault-add-name"
              ref={nameRef}
              value={name}
              onChange={(e) => setName(e.target.value)}
              onBlur={() => setTouched(true)}
              placeholder="e.g. porkbun.dns.api_key"
              aria-label="Secret name"
              aria-invalid={(touched || name.length > 0) && !validation.ok ? true : undefined}
              className="font-mono text-[13px]"
              spellCheck={false}
              autoComplete="off"
            />
            {(touched || name.length > 0) && !validation.ok && (
              <p role="alert" className="text-xs text-danger">
                {validation.error}
              </p>
            )}
            {validation.ok && validation.exists && (
              <p className="text-xs text-fg-secondary">
                A secret named <span className="font-mono">{validation.name}</span> already exists — saving will store a new version.
              </p>
            )}
          </div>

          <div className="flex flex-col gap-1.5">
            <label htmlFor="vault-add-value" className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              Value (masked · write-only)
            </label>
            <Input
              id="vault-add-value"
              type="password"
              value={value}
              onChange={(e) => setValue(e.target.value)}
              placeholder="Paste or type secret value"
              aria-label="Secret value"
              className="font-mono text-[13px]"
              autoComplete="off"
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <label htmlFor="vault-add-note" className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              Note
            </label>
            <Input
              id="vault-add-note"
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder="What service or routine uses this?"
              aria-label="Note"
              className="text-[13px]"
            />
          </div>

          <DialogFooter className="pt-1">
            <Button type="button" variant="outline" size="sm" disabled={save.isPending} onClick={() => handleOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" size="sm" disabled={!ready}>
              {save.isPending ? 'Storing…' : validation.ok && validation.exists ? 'Store new version' : `Store in ${keyStoreLabel(keyStore)}`}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/**
 * Clearly labelled modal for rotating / replacing an existing local secret (`set_secret(name, value, note)`).
 * Creates version `v{current + 1}` and keeps previous versions restorable.
 */
export function RotateSecretModal({
  secret,
  open,
  onOpenChange,
}: {
  secret: SecretInfo
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const api = useApi()
  const [value, setValue] = useState('')
  const [note, setNote] = useState(secret.note)
  const valueRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (open) {
      setValue('')
      setNote(secret.note)
      const t = setTimeout(() => valueRef.current?.focus(), 40)
      return () => clearTimeout(t)
    }
    setValue('')
  }, [open, secret.name, secret.note])

  const rotate = useAction(
    (v: { value: string; note: string }) => api.set_secret(secret.name, v.value, v.note || null),
    {
      keys: [queryKeys.secrets],
      onSuccess: (s) => {
        setValue('')
        toast.success(`Rotated ${s.name} -> v${s.current}`)
        onOpenChange(false)
      },
    },
  )

  const handleOpenChange = (next: boolean) => {
    if (!next) setValue('')
    onOpenChange(next)
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>
            Rotate <span className="font-mono">{secret.name}</span>
          </DialogTitle>
          <DialogDescription>
            Stores version <span className="font-mono">v{secret.current + 1}</span>. Previous versions stay in the timeline so you can restore anytime.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-3.5"
          onSubmit={(e) => {
            e.preventDefault()
            if (!value) return
            rotate.mutate({ value, note: note.trim() })
          }}
        >
          <div className="flex flex-col gap-1.5">
            <label htmlFor="vault-rotate-value" className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              New secret value (masked)
            </label>
            <Input
              id="vault-rotate-value"
              ref={valueRef}
              type="password"
              value={value}
              onChange={(e) => setValue(e.target.value)}
              placeholder="Paste or type replacement value"
              aria-label="New secret value"
              className="font-mono text-[13px]"
              autoComplete="off"
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <label htmlFor="vault-rotate-note" className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              Note
            </label>
            <Input
              id="vault-rotate-note"
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder="What service or routine uses this?"
              aria-label="Note"
              className="text-[13px]"
            />
          </div>

          <DialogFooter className="pt-1">
            <Button type="button" variant="outline" size="sm" disabled={rotate.isPending} onClick={() => handleOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" size="sm" disabled={!value || rotate.isPending}>
              {rotate.isPending ? 'Saving…' : `Save v${secret.current + 1}`}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** Modal wrapper around the existing `AddConnection` wizard (Bitwarden / AWS Secrets Manager). */
export function AddConnectionModal({
  open,
  onOpenChange,
  existing,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  existing: readonly string[]
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[min(88dvh,calc(var(--visible-band,100dvh)-var(--safe-top,0px)-1.5rem))] overflow-y-auto overscroll-contain sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Add external connection</DialogTitle>
          <DialogDescription>
            Connect Bitwarden or AWS Secrets Manager to use their secrets by reference; the agent never sees a value.
          </DialogDescription>
        </DialogHeader>
        {open && <AddConnection existing={existing} onDone={() => onOpenChange(false)} />}
      </DialogContent>
    </Dialog>
  )
}
