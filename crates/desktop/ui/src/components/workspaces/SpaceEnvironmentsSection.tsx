import { Plus, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { getSpaceEnvironments, setSpaceEnvironment } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { cn } from '@/lib/utils'
import type { RpcCaller, WorkspaceEnvEntry } from '@/lib/workspaces-api'

const ENV_NAME_RE = /^[a-z0-9][a-z0-9-]{0,47}$/

/**
 * Environments section inside the Space editor: lists `get_workspace_environments`, toggles `on` / `available`
 * via `set_workspace_environments`, removes attached environments, and lets the user attach an environment by name.
 */
export function SpaceEnvironmentsSection({
  spaceId,
  initial,
  caller,
}: {
  spaceId: string
  initial?: readonly WorkspaceEnvEntry[]
  caller?: RpcCaller | null
}) {
  const [entries, setEntries] = useState<WorkspaceEnvEntry[]>(() => (initial ? [...initial] : []))
  const [envInput, setEnvInput] = useState('')
  const [newMode, setNewMode] = useState<'on' | 'available'>('on')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    void getSpaceEnvironments(spaceId, caller)
      .then((res) => {
        if (!cancelled) setEntries(res.environments)
      })
      .catch(() => {
        // Offline or older engine: keep initial list.
      })
    return () => {
      cancelled = true
    }
  }, [spaceId, caller])

  const applyEnv = async (env: string, on: boolean, mode?: 'on' | 'available') => {
    setBusy(true)
    setError(null)
    try {
      const res = await setSpaceEnvironment(spaceId, env, on, mode ?? null, caller)
      setEntries(res.environments)
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e)
      setError(msg)
      notify.error(msg)
    } finally {
      setBusy(false)
    }
  }

  const handleAdd = () => {
    const clean = envInput.trim().toLowerCase()
    if (!clean) return
    if (!ENV_NAME_RE.test(clean)) {
      setError('Environment names use lowercase letters, digits, and hyphens (1–48 chars).')
      return
    }
    setEnvInput('')
    void applyEnv(clean, true, newMode)
  }

  return (
    <div className="flex flex-col gap-2" data-space-environments="">
      <div className="flex items-baseline justify-between">
        <span className="text-xs font-medium text-fg-secondary">Environments</span>
        <span className="text-[11px] text-fg-tertiary">Defaults for new chats in this space</span>
      </div>

      {entries.length > 0 ? (
        <ul className="flex flex-col gap-1 rounded-lg border border-border bg-background/50 p-1">
          {entries.map((entry) => {
            const mode = entry.mode === 'available' ? 'available' : 'on'
            return (
              <li
                key={entry.env}
                data-space-env={entry.env}
                className="flex items-center gap-2 rounded-md px-2 py-1 text-xs"
              >
                <span className="min-w-0 flex-1 truncate font-mono text-fg-primary">{entry.env}</span>
                <div role="group" aria-label={`Mode for ${entry.env}`} className="inline-flex rounded-md border border-border bg-surface-muted p-0.5">
                  <button
                    type="button"
                    disabled={busy}
                    aria-pressed={mode === 'on'}
                    onClick={() => void applyEnv(entry.env, true, 'on')}
                    className={cn(
                      'rounded px-1.5 py-0.5 text-[11px] font-medium transition-colors',
                      mode === 'on' ? 'bg-background text-fg-primary shadow-2xs' : 'text-fg-tertiary hover:text-fg-primary',
                    )}
                  >
                    On
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    aria-pressed={mode === 'available'}
                    onClick={() => void applyEnv(entry.env, true, 'available')}
                    className={cn(
                      'rounded px-1.5 py-0.5 text-[11px] font-medium transition-colors',
                      mode === 'available' ? 'bg-background text-fg-primary shadow-2xs' : 'text-fg-tertiary hover:text-fg-primary',
                    )}
                  >
                    Available
                  </button>
                </div>
                <button
                  type="button"
                  disabled={busy}
                  aria-label={`Remove environment ${entry.env}`}
                  onClick={() => void applyEnv(entry.env, false)}
                  className="rounded p-1 text-fg-tertiary hover:bg-accent hover:text-danger"
                >
                  <X className="size-3.5" aria-hidden />
                </button>
              </li>
            )
          })}
        </ul>
      ) : (
        <p className="rounded-lg border border-dashed border-border px-3 py-2 text-xs text-fg-tertiary">
          No default environments attached.
        </p>
      )}

      <div className="flex items-center gap-1.5">
        <Input
          value={envInput}
          onChange={(e) => {
            setEnvInput(e.target.value)
            if (error) setError(null)
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault()
              handleAdd()
            }
          }}
          placeholder="Add environment name…"
          aria-label="Add environment"
          className="h-7 flex-1 text-xs"
          disabled={busy}
        />
        <select
          aria-label="Environment default mode"
          value={newMode}
          onChange={(e) => setNewMode(e.target.value === 'available' ? 'available' : 'on')}
          disabled={busy}
          className="h-7 rounded-md border border-border bg-background px-1.5 text-xs text-fg-primary outline-none"
        >
          <option value="on">On</option>
          <option value="available">Available</option>
        </select>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy || !envInput.trim()}
          onClick={handleAdd}
          className="h-7 px-2 text-xs"
        >
          <Plus className="size-3" /> Add
        </Button>
      </div>
      {error && <p className="text-[11px] text-danger">{error}</p>}
    </div>
  )
}
