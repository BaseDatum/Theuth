// 251 §0/§2: "Share chat…" — mode, expiry, access key, the interact share's tool ceiling and a label; then the link and
// the key, each once, with copy buttons. The owner's press here is the consent (`OwnerPress`); a setup refusal
// (sharing off, no edge, terms) says so in the engine's words with the way to Settings › Sharing. A dialog on desktop,
// a bottom sheet on the phone.

import { useMutation, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { KeyRound, Link2, TriangleAlert } from 'lucide-react'
import { type ReactNode, useId, useState } from 'react'
import { Button } from '@/components/ui/button'
import { CopyButton } from '@/components/ui/copy-button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenuItem } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'
import { Switch } from '@/components/ui/switch'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { useIsMobile } from '@/hooks/use-mobile'
import { queryKeys } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { ChatSharesList } from './ChatSharesList'
import {
  CEILING_LABEL,
  type ChatShareCeiling,
  type ChatShareCreated,
  type ChatShareExpiry,
  type ChatShareMode,
  DEFAULT_EXPIRY,
  EXPIRIES,
  chatShareKeys,
  setupRefusal,
  useChatShareApi,
  useChatShareSupported,
} from './chatshare-wire'

export const LABEL_MAX = 60

const MODE_HELP: Record<ChatShareMode, string> = {
  observe: 'They watch the chat live: history and replies as they stream. They cannot type.',
  interact: 'They watch and can type into the chat. Their messages show their name; tool approvals still come to you.',
}

const CEILING_HELP: Record<ChatShareCeiling, string> = {
  read_only: 'Turns they start may only read: search, open files, look things up.',
  mutating: 'Turns they start may also change things: write files, send messages.',
  destructive: 'Turns they start may run anything you could, including deleting. Approvals still come to you.',
}

/** What `chat_share_create` is called with. */
export type ShareForm = { mode: ChatShareMode; expiry: ChatShareExpiry; key: boolean; ceiling: ChatShareCeiling; label: string }
export const DEFAULT_FORM: ShareForm = { mode: 'observe', expiry: DEFAULT_EXPIRY, key: true, ceiling: 'read_only', label: '' }

/** The positional params of `chat_share_create`: the ceiling only for interact (§2: `null` when observe). */
export function createParams(session: string, f: ShareForm) {
  const label = f.label.trim().slice(0, LABEL_MAX)
  return [session, f.mode, f.expiry, f.key, f.mode === 'interact' ? f.ceiling : null, label || null] as const
}

export function ShareChatDialog({ session, title, open, onOpenChange }: { session: string; title: string; open: boolean; onOpenChange: (open: boolean) => void }) {
  const mobile = useIsMobile()
  const body = <ShareChatBody session={session} title={title} onDone={() => onOpenChange(false)} />
  if (mobile) {
    return (
      <Sheet open={open} onOpenChange={onOpenChange}>
        <SheetContent side="bottom" data-chatshare-dialog="" className="max-h-[92dvh] gap-0 overflow-y-auto rounded-t-xl px-4 pt-4 pb-[max(var(--safe-bottom),1rem)]" onOpenAutoFocus={(e) => e.preventDefault()}>
          <SheetTitle className="pr-8 text-lg font-semibold">Share this chat by link</SheetTitle>
          <SheetDescription className="sr-only">Create a link to “{title}” that works in any browser.</SheetDescription>
          {open && body}
        </SheetContent>
      </Sheet>
    )
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {/* No control takes focus on open, so Enter never shares by accident. */}
      <DialogContent
        data-chatshare-dialog=""
        className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg"
        onOpenAutoFocus={(e) => {
          e.preventDefault()
          ;(e.currentTarget as HTMLElement).focus()
        }}
      >
        <DialogTitle className="pr-6 text-lg font-semibold">Share this chat by link</DialogTitle>
        <DialogDescription className="sr-only">Create a link to “{title}” that works in any browser.</DialogDescription>
        {open && body}
      </DialogContent>
    </Dialog>
  )
}

/** The ⋯ menu's "Share chat…": on an engine offering `chat_share_create`, for a chat that runs here (§10 Q10). */
export function ShareChatItem({ here, onSelect }: { here: boolean; onSelect: () => void }) {
  if (!useChatShareSupported() || !here) return null
  return (
    <DropdownMenuItem data-trace="share-chat-link" onSelect={onSelect}>
      <Link2 className="size-4" aria-hidden />
      Share chat…
    </DropdownMenuItem>
  )
}

/** The form, then the result; mounted per opening so a closed dialog forgets the key. */
export function ShareChatBody({ session, title, onDone }: { session: string; title: string; onDone: () => void }) {
  const api = useChatShareApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const [form, setForm] = useState<ShareForm>(DEFAULT_FORM)
  const [created, setCreated] = useState<ChatShareCreated | null>(null)
  const create = useMutation({
    mutationFn: (f: ShareForm) => api.chat_share_create(...createParams(session, f)),
    onSuccess: (r) => {
      setCreated(r)
      void qc.invalidateQueries({ queryKey: chatShareKeys.all })
      void qc.invalidateQueries({ queryKey: queryKeys.sharing })
    },
  })
  if (created) return <Created created={created} onDone={onDone} />
  const set = (patch: Partial<ShareForm>) => setForm((f) => ({ ...f, ...patch }))
  const error = create.error ? (create.error instanceof Error ? create.error.message : String(create.error)) : null
  return (
    <div className="flex flex-col gap-4 pt-1">
      <p className="text-[13px] text-fg-secondary">
        Anyone with the link can open “{title}” in a browser, with no account. They never see your other chats, settings or secrets.
      </p>
      <Field label="Mode" help={MODE_HELP[form.mode]}>
        <Choice<ChatShareMode> label="Mode" value={form.mode} onChange={(mode) => set({ mode })} options={[['observe', 'Observe'], ['interact', 'Interact']]} />
      </Field>
      {form.mode === 'interact' && (
        <Field label="What their turns may do" help={CEILING_HELP[form.ceiling]} warn={form.ceiling === 'destructive'}>
          <Choice<ChatShareCeiling>
            label="Tool ceiling"
            value={form.ceiling}
            onChange={(ceiling) => set({ ceiling })}
            options={(['read_only', 'mutating', 'destructive'] as const).map((c) => [c, CEILING_LABEL[c]])}
          />
        </Field>
      )}
      <Field label="Expires">
        <Choice<ChatShareExpiry> label="Expires" value={form.expiry} onChange={(expiry) => set({ expiry })} options={EXPIRIES.map((e) => [e, e])} />
      </Field>
      <KeyToggle on={form.key} onChange={(key) => set({ key })} />
      <LabelInput value={form.label} onChange={(label) => set({ label })} />
      {error && <Refusal message={error} onSettings={() => void navigate({ to: '/settings/$tab', params: { tab: 'sharing' } })} />}
      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        <Button variant="outline" className="pointer-coarse:min-h-11" onClick={onDone}>
          Cancel
        </Button>
        <Button className="pointer-coarse:min-h-11" disabled={create.isPending} onClick={() => create.mutate(form)}>
          <Link2 /> {create.isPending ? 'Creating…' : 'Create link'}
        </Button>
      </div>
      <ChatSharesList session={session} heading="Links to this chat" />
    </div>
  )
}

function Field({ label, help, warn, children }: { label: string; help?: string; warn?: boolean; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-sm font-medium">{label}</span>
      {children}
      {help && (
        <p role={warn ? 'alert' : undefined} className={cn('flex items-start gap-1.5 text-[13px]', warn ? 'text-danger' : 'text-fg-secondary')}>
          {warn && <TriangleAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden />}
          {help}
        </p>
      )}
    </div>
  )
}

function Choice<T extends string>({ label, value, onChange, options }: { label: string; value: T; onChange: (v: T) => void; options: readonly (readonly [T, string])[] }) {
  return (
    <ToggleGroup type="single" variant="outline" size="sm" aria-label={label} value={value} onValueChange={(v) => v && onChange(v as T)} className="w-full">
      {options.map(([v, text]) => (
        <ToggleGroupItem key={v} value={v} className="flex-1 pointer-coarse:min-h-11 data-[state=on]:bg-layer-3 data-[state=on]:font-medium">
          {text}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  )
}

function KeyToggle({ on, onChange }: { on: boolean; onChange: (on: boolean) => void }) {
  const id = useId()
  return (
    <div className="flex items-start gap-3">
      <div className="min-w-0 flex-1">
        <label htmlFor={id} className="text-sm font-medium">
          Access key
        </label>
        <p className="text-[13px] text-fg-secondary">{on ? 'Guests type an 8-character key you send them separately.' : 'Off: anyone who has the link can open the chat.'}</p>
      </div>
      <Switch id={id} checked={on} onCheckedChange={onChange} className="mt-1" />
    </div>
  )
}

function LabelInput({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const id = useId()
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor={id} className="text-sm font-medium">
        Note <span className="font-normal text-fg-tertiary">(optional, only you see it)</span>
      </label>
      <Input id={id} value={value} maxLength={LABEL_MAX} placeholder="For Ana" onChange={(e) => onChange(e.target.value)} />
    </div>
  )
}

/** The engine's refusal; a setup one gets the way to Settings › Sharing. */
function Refusal({ message, onSettings }: { message: string; onSettings: () => void }) {
  const setup = setupRefusal(message)
  return (
    <div role="alert" className="flex flex-col gap-2 rounded-lg border border-warning-border bg-warning-bg px-3 py-2 text-[13px] text-warning">
      <span>{setup ? `${message}. Sharing a chat uses your public sharing edge; set it up first.` : message}</span>
      {setup && (
        <Button variant="outline" size="sm" className="self-start pointer-coarse:min-h-11" onClick={onSettings}>
          Open Settings › Sharing
        </Button>
      )}
    </div>
  )
}

/** The result: the link and the key, once. */
export function Created({ created, onDone }: { created: ChatShareCreated; onDone: () => void }) {
  const s = created.share
  return (
    <div data-chatshare-created="" className="flex flex-col gap-4 pt-1">
      <p className="text-[13px] text-fg-secondary">
        {s.mode === 'interact' ? `Interact · ${CEILING_LABEL[s.ceiling ?? 'read_only'].toLowerCase()}` : 'Observe'} · expires{' '}
        {new Date(s.expires_ms).toLocaleString(undefined, { weekday: 'short', hour: '2-digit', minute: '2-digit' })}
        {s.label ? ` · ${s.label}` : ''}
      </p>
      <Secret icon={<Link2 className="size-4" aria-hidden />} label="Link" value={created.url} copyLabel="Copy link" />
      {created.key ? (
        <>
          <Secret icon={<KeyRound className="size-4" aria-hidden />} label="Access key" value={created.key} copyLabel="Copy key" big />
          <p role="note" className="text-[13px] font-medium text-warning">
            You won’t see the key again. Send it separately from the link; rotate it from this chat’s links if it is lost.
          </p>
        </>
      ) : (
        <p className="text-[13px] text-fg-secondary">No access key: anyone with this link can open the chat until it expires or you stop sharing.</p>
      )}
      <div className="flex justify-end">
        <Button className="pointer-coarse:min-h-11" onClick={onDone}>
          Done
        </Button>
      </div>
    </div>
  )
}

function Secret({ icon, label, value, copyLabel, big }: { icon: ReactNode; label: string; value: string; copyLabel: string; big?: boolean }) {
  return (
    <div className="flex flex-col gap-1">
      <span className="flex items-center gap-1.5 text-sm font-medium text-fg-secondary">
        {icon}
        {label}
      </span>
      <div className="flex items-center gap-1 rounded-lg border border-border-subtle bg-layer-1 py-1 pr-1 pl-3">
        <code data-chatshare-value={label} className={cn('min-w-0 flex-1 font-mono select-all', big ? 'text-xl tracking-[0.2em]' : 'truncate text-[13px]')} title={value}>
          {value}
        </code>
        <CopyButton text={value} label={copyLabel} title={copyLabel} className="size-9 text-fg-secondary pointer-coarse:size-11" />
      </div>
    </div>
  )
}
