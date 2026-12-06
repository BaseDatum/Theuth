import { useQueryClient } from '@tanstack/react-query'
import { useId, useState } from 'react'
import { errorText, useAction } from '@/components/settings/shared'
import { THEUTH } from '@/components/tasks/helpers'
import { keys } from '@/components/tasks/queries'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import type { AgentFile } from '@/lib/agent-memory'
import { useApi } from '@/lib/rpc'
import { agentPutPayload } from './RuntimeAccessFields'

/** The loaded value; a file that carries none follows the engine's default (on for the root `theuth`, off for hired agents). */
export const replySuggestions = (file: Pick<AgentFile, 'name' | 'suggestions'>): boolean => file.suggestions ?? file.name === THEUTH

/** Per-agent "Reply suggestions" (`AgentFile.suggestions`): the "Next:" row after a turn typed in this agent's chat. Unlike the
 * draft form around it this saves at once — the saved file, so unsaved form edits are not written with it — through the same
 * `agent_put` (the root's saver too; the engine applies it live). Pending disables it; a refused save reverts it with the reason inline. */
export function ReplySuggestionsSwitch({ file }: { file: AgentFile }) {
  const api = useApi()
  const qc = useQueryClient()
  const id = useId()
  const [error, setError] = useState<string>()
  const put = useAction((next: boolean) => api.agent_put(agentPutPayload({ ...file, suggestions: next })), {
    keys: [keys.agents, keys.tasks],
    onSuccess: (_, next) => qc.setQueryData([...keys.agents, file.name], { ...file, suggestions: next }),
    onError: (e) => setError(errorText(e)),
  })
  const checked = put.isPending ? put.variables : replySuggestions(file)
  return (
    <div>
      <div className="flex items-center justify-between gap-4 pointer-coarse:min-h-11">
        <div>
          <Label htmlFor={`${id}-switch`} className="text-[13px] pointer-coarse:min-h-11">
            Reply suggestions
          </Label>
          <p id={`${id}-hint`} className="mt-1 text-xs text-fg-secondary">
            Suggest replies at the end of a turn you typed in this agent's chat
          </p>
        </div>
        <Switch
          id={`${id}-switch`}
          checked={checked}
          disabled={put.isPending}
          aria-busy={put.isPending}
          aria-describedby={error ? `${id}-hint ${id}-error` : `${id}-hint`}
          aria-invalid={!!error}
          className="relative pointer-coarse:after:absolute pointer-coarse:after:-inset-x-2 pointer-coarse:after:-inset-y-3.5"
          onCheckedChange={(next) => {
            setError(undefined)
            put.mutate(next)
          }}
        />
      </div>
      {put.isPending && <p className="mt-1 text-xs text-fg-tertiary">Saving…</p>}
      {error && (
        <p id={`${id}-error`} role="alert" className="mt-2 text-xs text-danger">
          {error}
        </p>
      )}
    </div>
  )
}
