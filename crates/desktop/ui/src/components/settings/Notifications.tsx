import { useState } from 'react'
import { Dot, Empty, Row, Section, errorText } from '@/components/settings/shared'
import { Switch } from '@/components/ui/switch'
import { notify as toast } from '@/lib/notify'
import { isIos } from '@/lib/platform'
import { type PushRegistration, type PushState, setPushEnabled, usePush } from '@/lib/push'
import { LOCAL_NAME, useEngines } from '@/link/engines'

export const PUSH_DISCLOSURE =
  'When a turn finishes or something needs you on a paired node, its relay asks Apple or Google to wake this device. They and the relay learn that, and when — not what.'

export function enginePushStatus(
  off: boolean,
  reg: PushRegistration | null | undefined,
  state: PushState | 'unsupported' | undefined,
): { label: string; active: boolean } {
  if (off) return { label: 'Off on this device', active: false }
  if (state === 'unsupported') return { label: 'Update engine for push notifications', active: false }
  if (state && !state.relay_push) return { label: "This relay can't send notifications", active: false }
  if (state && !state.enabled) return { label: 'Off on this node', active: false }
  if (reg === null) return { label: 'Notifications unavailable or permission denied', active: false }
  if (state && state.relay_push && reg) return { label: 'Active', active: true }
  return { label: 'Waiting for connection', active: false }
}

/** 42 §8.3: mobile-only `scope: 'device'` Notifications tab under "This <device>". */
export function Notifications() {
  const off = usePush((s) => s.off)
  const reg = usePush((s) => s.reg)
  const states = usePush((s) => s.states)
  const engines = useEngines((s) => s.engines)
  const [busy, setBusy] = useState(false)

  const paired = engines.filter((h) => h.pairedAt > 0)

  const toggle = async (on: boolean) => {
    setBusy(true)
    try {
      await setPushEnabled(on)
    } catch (e) {
      toast.error(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <Section title="Notifications">
        <Row
          label="Push notifications"
          description="Wake this device when a turn finishes or something needs you on a paired node."
        >
          <Switch
            aria-label="Push notifications"
            checked={!off}
            disabled={busy}
            onCheckedChange={(v) => void toggle(v)}
          />
        </Row>
        <p className="pt-3 text-[13px] text-fg-tertiary">{PUSH_DISCLOSURE}</p>
      </Section>

      <Section title="Paired nodes">
        {paired.length === 0 && (
          <Empty>Pair with a mesh or cloud node to receive push notifications.</Empty>
        )}
        {paired.map((h) => {
          const st = enginePushStatus(off, reg, states[h.id])
          return (
            <Row
              key={h.id}
              label={h.name}
              description={
                <span className="flex items-center gap-1.5">
                  <Dot on={st.active} />
                  {st.label}
                </span>
              }
            />
          )
        })}
        {isIos() && (
          <p className="pt-3 text-[13px] text-fg-tertiary">
            {LOCAL_NAME} runs locally on this device and only posts local notifications while awake or finishing a background drain.
          </p>
        )}
      </Section>
    </>
  )
}
