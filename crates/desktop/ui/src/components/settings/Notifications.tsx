import { useState } from 'react'
import { Dot, Empty, Row, Section, errorText } from '@/components/settings/shared'
import { Switch } from '@/components/ui/switch'
import { notify as toast } from '@/lib/notify'
import { type PushRegistration, type PushState, setPushEnabled, setPushTurns, usePush } from '@/lib/push'
import { useEngines } from '@/link/engines'

export const PUSH_DISCLOSURE =
  'Notifications on this device come only from your paired engines through their relay. When something needs you or a turn finishes, the relay asks Apple or Google to wake this device — they learn that and when, not what.'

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
  const turns = usePush((s) => s.turns)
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

  const toggleTurns = async (on: boolean) => {
    setBusy(true)
    try {
      await setPushTurns(on)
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
        <Row
          label="Turn finished"
          description="Notify when a turn finishes on a paired node. Approvals and questions always notify while push is on."
        >
          <Switch
            aria-label="Turn finished"
            checked={turns}
            disabled={busy || off}
            onCheckedChange={(v) => void toggleTurns(v)}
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
      </Section>
    </>
  )
}
