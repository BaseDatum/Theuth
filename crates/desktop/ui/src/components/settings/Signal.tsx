import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { Copy } from 'lucide-react'
import { QRCodeSVG } from 'qrcode.react'
import { notify as toast } from '@/lib/notify'
import { AllowList, ChannelStatusRow, useChannelEvents } from '@/components/settings/Channels'
import { Dot, Row, Section, useAction } from '@/components/settings/shared'
import { OwnerRow } from '@/components/settings/OwnerRow'
import { SIGNAL_OWNER_SET, ownerSetApi } from '@/components/settings/owner-set'
import { useLinkWatch } from '@/components/settings/useLinkWatch'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { queryKeys, useApi } from '@/lib/rpc'
import type { SignalStatus } from "@/rpc/bindings/method.signal.output"

/** Live link: Linked/Connected are linked; LinkUrl/Unlinked/NotLinked/LinkExpired are not (even if an old engine says registered). Anything else (no state, Disconnected, DaemonOnly) follows `registered`. */
export function signalLinked(s: SignalStatus): boolean {
  const t = s.state?.type
  if (t === 'LinkUrl' || t === 'Unlinked' || t === 'NotLinked' || t === 'LinkExpired') return false
  if (t === 'Linked' || t === 'Connected') return true
  return s.registered
}

export function signalState(s: SignalStatus): string {
  const e = s.state
  if (!e) return s.registered ? 'registered' : 'not linked'
  switch (e.type) {
    case 'LinkUrl':
      return 'waiting for the link'
    case 'Linked':
      return `linked as ${e.number}`
    case 'Connected':
      return 'connected'
    case 'Disconnected':
      return `disconnected, retrying in ${e.retry_in_secs}s`
    case 'Unlinked':
      return 'unlinked'
    case 'DaemonOnly':
      return 'daemon only'
    case 'NotLinked':
      return 'Not linked — press Link'
    case 'LinkExpired':
      return 'Code expired — press Link for a new one'
  }
}

/** 188: Channels › Signal: the linked account, linking this device, the owner and allowed numbers. */
export function Signal() {
  const canQuery1 = useQuerySupport(["signal_status"])
  const canSetOwner = useQuerySupport([SIGNAL_OWNER_SET])
  const api = useApi()
  useChannelEvents('signal.events@1', queryKeys.signal)
  const status = useQuery({ enabled: canQuery1, queryKey: queryKeys.signal, queryFn: () => api.signal_status() })
  const keys = [queryKeys.signal]
  const link = useAction((_: void) => api.signal_link(), { keys })
  const unlink = useAction((_: void) => api.signal_unlink(), { keys, onSuccess: () => link.reset() })
  const allow = useAction((n: string) => api.signal_allow(n), { keys })
  const remove = useAction((n: string) => api.signal_remove_allowed(n), { keys })
  // The owner row shows its own error inline, not as a toast.
  const ownerSet = useAction((owner: string) => ownerSetApi(api).signal_owner_set({ owner }), { keys, onError: () => undefined })
  const s = status.data
  // The QR is the live status, never the Link call's own answer: a renewal replaces it and any other state drops it.
  const linkUrl = s?.state?.type === 'LinkUrl' ? s.state.url : null
  const linked = s ? signalLinked(s) : false
  const inLinkUrl = linkUrl !== null
  const wasLinkUrl = useRef(false)
  useEffect(() => {
    if (wasLinkUrl.current && !inLinkUrl) link.reset()
    wasLinkUrl.current = inLinkUrl
  }, [inLinkUrl, link.reset])
  // Lease rule: hold it while a QR is on screen (state LinkUrl), or the Link call is pending, or it has answered and
  // the status refetch that will show its QR is in flight; never when Linked/Connected, nor idle in
  // NotLinked/LinkExpired. Opening the page never pairs: only the Link button does.
  useLinkWatch((watching) => api.signal_link_watch(watching), !linked && (inLinkUrl || link.isPending || (link.isSuccess && status.isFetching)))

  return (
    <Section title="Signal">
      <ChannelStatusRow label="Account" status={status} />
      {s && (
        <>
          <Row
            label="Account"
            description={
              <span className="flex items-center gap-1.5">
                <Dot on={s.state?.type === 'Connected' || s.state?.type === 'Linked'} />
                {s.number ? `${s.number} · ${signalState(s)}` : signalState(s)}
              </span>
            }
          >
            {linked ? (
              <AlertDialog>
                <AlertDialogTrigger asChild>
                  <Button variant="outline" size="sm">
                    Unlink
                  </Button>
                </AlertDialogTrigger>
                <AlertDialogContent>
                  <AlertDialogHeader>
                    <AlertDialogTitle>Unlink Signal?</AlertDialogTitle>
                    <AlertDialogDescription>
                      This device is removed from the account; linking again needs a new QR scan.
                    </AlertDialogDescription>
                  </AlertDialogHeader>
                  <AlertDialogFooter>
                    <AlertDialogCancel>Cancel</AlertDialogCancel>
                    <AlertDialogAction onClick={() => unlink.mutate(undefined)}>Unlink</AlertDialogAction>
                  </AlertDialogFooter>
                </AlertDialogContent>
              </AlertDialog>
            ) : (
              <Button variant="outline" size="sm" disabled={link.isPending} onClick={() => link.mutate(undefined)}>
                Link
              </Button>
            )}
          </Row>
          {linkUrl && (s.state?.type === 'LinkUrl' || !linked) && (
            <Row
              label="Link this device"
              description={
                <>
                  Open Signal › Linked devices › Link new device, and scan this code:
                  <div className="mt-3 inline-block rounded-lg bg-white p-3">
                    <QRCodeSVG value={linkUrl} size={192} marginSize={0} />
                  </div>
                  <code className="mt-2 block break-all font-mono text-xs text-fg-tertiary">{linkUrl}</code>
                </>
              }
            >
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Copy link"
                onClick={() => navigator.clipboard.writeText(linkUrl).then(() => toast.message('Copied'))}
              >
                <Copy />
              </Button>
            </Row>
          )}
          <OwnerRow owner={s.owner} canSet={canSetOwner} save={ownerSet} />
          <AllowList
            label="Allowed numbers"
            items={s.allowed}
            placeholder="+15551234567"
            allow={allow}
            remove={remove}
          />
        </>
      )}
    </Section>
  )
}
