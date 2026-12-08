import { Plus, X } from 'lucide-react'
import { useState } from 'react'
import { useEnvironmentsList, useEnvironmentsSupport } from '@/components/environments/api'
import { EnvColorDot, NEEDS_LOGIN_BADGE_CLASS } from '@/components/environments/Badges'
import { Button } from '@/components/ui/button'
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from '@/components/ui/command'
import { Label } from '@/components/ui/label'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { cn } from '@/lib/utils'
import { pickable, skipReason } from './environments-lock'

const LABEL_ID = 'ac-envs-label'

/**
 * The agent's `environments:` lock: chips for the approved environments auto-activated in every session it starts.
 * Setting the list is the owner's approval, so only the owner edits it, and only with approved environments. A chip the
 * engine would skip at session start (deleted, or no longer approved) is marked, never dropped, and stays removable.
 */
export function EnvironmentsField({ value, onChange, canEdit, error }: { value: readonly string[]; onChange: (next: string[]) => void; canEdit: boolean; error?: string }) {
  const supported = useEnvironmentsSupport()
  const list = useEnvironmentsList(supported)
  const rows = list.data
  const [open, setOpen] = useState(false)
  const editable = canEdit && supported
  const choices = pickable(rows, value)
  const hint = !canEdit
    ? "Only the owner can change an agent's environments."
    : !supported
      ? "This engine does not offer environments, so the list can't be changed here."
      : 'Auto-activated in every session this agent starts. Setting the list is your approval. The agent can still ask for others.'
  return (
    <div className="flex flex-col gap-1.5">
      <Label id={LABEL_ID} className="text-[13px]">
        Environments
      </Label>
      <div role="group" aria-labelledby={LABEL_ID} className="flex flex-wrap items-center gap-1.5">
        {value.length === 0 && <span className="text-sm text-fg-tertiary">None. Sessions start with no environment on.</span>}
        {value.map((name) => {
          const skip = skipReason(name, rows)
          const row = rows?.find((r) => r.name === name)
          return (
            <span
              key={name}
              data-env-chip={name}
              data-skipped={skip ?? undefined}
              title={skip ? 'Skipped when a session starts' : row?.title && row.title !== name ? `${row.title} (${name})` : name}
              className={cn(
                'inline-flex max-w-full items-center gap-1.5 rounded-full border py-1 pl-2.5 text-xs leading-none font-medium',
                editable ? 'pr-1' : 'pr-2.5',
                skip ? cn('border-dashed', NEEDS_LOGIN_BADGE_CLASS) : 'border-border-subtle bg-layer-1 text-fg-secondary',
              )}
            >
              {!skip && <EnvColorDot color={row?.color ?? 'neutral'} className="size-1.5" />}
              <span className="max-w-[200px] truncate">{name}</span>
              {skip && <span className="shrink-0 text-[11px] font-normal">skipped: {skip}</span>}
              {editable && (
                <button
                  type="button"
                  aria-label={`Remove ${name}`}
                  onClick={() => onChange(value.filter((v) => v !== name))}
                  className="inline-flex size-5 shrink-0 items-center justify-center rounded-full outline-none hover:bg-foreground/10 focus-visible:ring-2 focus-visible:ring-ring/50"
                >
                  <X className="size-3" aria-hidden="true" />
                </button>
              )}
            </span>
          )
        })}
        {editable && (
          <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger asChild>
              <Button type="button" variant="outline" size="sm" className="h-7 rounded-full px-2.5 text-xs">
                <Plus /> Add environment
              </Button>
            </PopoverTrigger>
            <PopoverContent align="start" className="w-64 p-0">
              {choices.length === 0 ? (
                <p className="px-3 py-3 text-sm text-fg-tertiary">{list.isPending ? 'Loading environments…' : 'No other approved environments'}</p>
              ) : (
                <Command>
                  <CommandInput placeholder="Find an environment…" aria-label="Find an environment" />
                  <CommandList>
                    <CommandEmpty>No match</CommandEmpty>
                    {choices.map((env) => (
                      <CommandItem
                        key={env.name}
                        value={`${env.title} ${env.name}`}
                        onSelect={() => {
                          onChange([...value, env.name])
                          setOpen(false)
                        }}
                      >
                        <EnvColorDot color={env.color} className="size-2" />
                        <span className="min-w-0 flex-1 truncate">{env.name}</span>
                        {env.title !== env.name && <span className="truncate text-xs text-fg-tertiary">{env.title}</span>}
                      </CommandItem>
                    ))}
                  </CommandList>
                </Command>
              )}
            </PopoverContent>
          </Popover>
        )}
      </div>
      {error ? (
        <p role="alert" className="break-words text-xs text-danger">
          {error}
        </p>
      ) : (
        <p className="text-xs text-fg-tertiary">{hint}</p>
      )}
    </div>
  )
}
