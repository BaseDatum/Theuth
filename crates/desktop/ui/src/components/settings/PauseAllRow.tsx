import { useEffect } from 'react'
import { Row, Section } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { usePauseAll } from '@/store/pause-all'

/**
 * Settings › Agent › Loop › Master switch: the owner's kill switch. A deliberate place, so the switch writes at once
 * with no confirm. It shows the engine's state (reply or `PauseAllChanged`), never the click: a refused write leaves it
 * where it was and says why. While its last read failed the state is unknown: the switch stays pressable, drawn off
 * (`role=switch` has no mixed state), and can only pause (pausing is idempotent; resuming blind is not), beside a
 * Retry. Absent on an engine without `pause_all_get` / `pause_all_set`.
 */
export function PauseAllSection() {
  const p = usePauseAll()
  const { clearError } = p
  // An old refusal from another control is not this row's news.
  useEffect(() => clearError(), [clearError])
  if (!p.available) return null
  return (
    <Section title="Master switch">
      <Row
        label="Pause everything"
        description={
          <>
            Stops every running agent, subagent and agent job on all your machines, and holds agent wakes, reminders and routines, until you resume. Your own terminals keep running, and so do chats you start or message yourself.
            {p.unknown && (
              <span className="mt-1 block text-fg-secondary">
                State unknown. The engine did not answer.{' '}
                <Button type="button" variant="link" size="xs" className="h-auto p-0" disabled={p.retrying} aria-busy={p.retrying} onClick={() => void p.retry()}>
                  Retry
                </Button>
              </span>
            )}
            {p.error && (
              <span role="alert" className="mt-1 block text-destructive">
                {p.error}
              </span>
            )}
          </>
        }
      >
        <Switch
          aria-label="Pause everything"
          checked={p.paused && !p.unknown}
          data-unknown={p.unknown || undefined}
          disabled={p.pending}
          onCheckedChange={(on) => {
            // Unknown renders off, so a click is always "on"; never write set(false) without knowing the state.
            if (on || !p.unknown) void p.set(on)
          }}
        />
      </Row>
    </Section>
  )
}
