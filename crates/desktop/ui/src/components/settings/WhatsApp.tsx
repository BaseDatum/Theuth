import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { Copy } from 'lucide-react'
import { QRCodeSVG } from 'qrcode.react'
import { notify as toast } from '@/lib/notify'
import { AllowList, ChannelStatusRow, useChannelEvents } from '@/components/settings/Channels'
import { Dot, Row, Section, useAction } from '@/components/settings/shared'
import { OwnerRow } from '@/components/settings/OwnerRow'
import { WHATSAPP_OWNER_SET, ownerSetApi } from '@/components/settings/owner-set'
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
import type { WhatsAppStatus } from "@/rpc/bindings/method.whatsapp.output"

export const DEFAULT_WHATSAPP_DEVICE_NAME = 'theuth'

export function whatsappDeviceName(s: WhatsAppStatus): string {
  const name = (s as WhatsAppStatus & { device_name?: string | null }).device_name
  return name && name.trim().length > 0 ? name : DEFAULT_WHATSAPP_DEVICE_NAME
}

/** Live link: Linked/Connected are linked; LinkUrl/Unlinked/NotLinked/LinkExpired/LinkRefused are not (even if an old engine says registered). Anything else (no state, Disconnected, DaemonOnly) follows `registered`: a transient drop on a linked device keeps Unlink and hides Link. */
export function whatsappLinked(s: WhatsAppStatus): boolean {
  switch (s.state?.type) {
    case 'LinkUrl':
    case 'Unlinked':
    case 'NotLinked':
    case 'LinkExpired':
    case 'LinkRefused':
      return false
    case 'Linked':
    case 'Connected':
      return true
    default:
      return s.registered
  }
}

export function whatsappState(s: WhatsAppStatus): string {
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
    case 'LinkRefused':
      return `Link refused: ${e.reason}`
  }
}

/** Channels › WhatsApp: the linked account, linking this device, the owner and allowed numbers. */
export function WhatsApp() {
  const canQuery1 = useQuerySupport(["whatsapp_status"])
  const canSetOwner = useQuerySupport([WHATSAPP_OWNER_SET])
  const api = useApi()
  useChannelEvents('whatsapp.events@1', queryKeys.whatsapp)
  const status = useQuery({ enabled: canQuery1, queryKey: queryKeys.whatsapp, queryFn: () => api.whatsapp_status() })
  const keys = [queryKeys.whatsapp]
  const link = useAction((_: void) => api.whatsapp_link(), { keys })
  const unlink = useAction((_: void) => api.whatsapp_unlink(), { keys, onSuccess: () => link.reset() })
  const allow = useAction((n: string) => api.whatsapp_allow(n), { keys })
  const remove = useAction((n: string) => api.whatsapp_remove_allowed(n), { keys })
  // The owner row shows its own error inline, not as a toast.
  const ownerSet = useAction((owner: string) => ownerSetApi(api).whatsapp_owner_set({ owner }), { keys, onError: () => undefined })
  const s = status.data
  // The QR is the live status, never the Link call's own answer: a renewal replaces it and any other state drops it.
  const linkUrl = s?.state?.type === 'LinkUrl' ? s.state.url : null
  const linked = s ? whatsappLinked(s) : false
  const inLinkUrl = linkUrl !== null
  const wasLinkUrl = useRef(false)
  useEffect(() => {
    if (wasLinkUrl.current && !inLinkUrl) link.reset()
    wasLinkUrl.current = inLinkUrl
  }, [inLinkUrl, link.reset])
  // Lease rule: hold it while a QR is on screen (state LinkUrl), or the Link call is pending, or it has answered and
  // the status refetch that will show its QR is in flight; never when Linked/Connected, nor idle in
  // NotLinked/LinkExpired/LinkRefused. Opening the page never pairs: only the Link button does.
  useLinkWatch((watching) => api.whatsapp_link_watch(watching), !linked && (inLinkUrl || link.isPending || (link.isSuccess && status.isFetching)))
  const deviceName = s ? whatsappDeviceName(s) : DEFAULT_WHATSAPP_DEVICE_NAME

  return (
    <Section title="WhatsApp">
      <ChannelStatusRow label="Account" status={status} />
      {s && (
        <>
          <Row
            label="Account"
            description={
              <span className="flex items-center gap-1.5">
                <Dot on={s.state?.type === 'Connected' || s.state?.type === 'Linked'} />
                {s.number ? `${s.number} · ${whatsappState(s)}` : whatsappState(s)}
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
                    <AlertDialogTitle>Unlink WhatsApp?</AlertDialogTitle>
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
          <Row label="Device" description="Shown in WhatsApp › Linked devices (whatsapp.device_name).">
            <span className="font-mono text-sm">{deviceName}</span>
          </Row>
          {linkUrl && (s.state?.type === 'LinkUrl' || !linked) && (
            <Row
              label="Link this device"
              description={
                <>
                  Open WhatsApp › Linked devices › Link a device, and scan this code (appears as {deviceName}):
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
