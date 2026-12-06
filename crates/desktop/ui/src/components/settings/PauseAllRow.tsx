import { useEffect } from 'react'
import { Row, Section } from '@/components/settings/shared'
import { Switch } from '@/components/ui/switch'
import { usePauseAll } from '@/store/pause-all'

/**
 * Settings › Agent › Loop › Master switch: the owner's kill switch. A deliberate place, so the switch writes at once
 * with no confirm. It shows the engine's state (reply or `PauseAllChanged`), never the click: a refused write leaves it
 * where it was and says why. Absent on an engine without `pause_all_get` / `pause_all_set`.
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
            Stops every agent, subagent and agent job on all your machines until you resume. Your own terminals keep running, and messages you send wait.
            {p.error && (
              <span role="alert" className="mt-1 block text-destructive">
                {p.error}
              </span>
            )}
          </>
        }
      >
        <Switch aria-label="Pause everything" checked={p.paused} disabled={p.pending} onCheckedChange={(on) => void p.set(on)} />
      </Row>
    </Section>
  )
}
