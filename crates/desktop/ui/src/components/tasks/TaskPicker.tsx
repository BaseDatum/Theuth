import { CommandDialog, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command'
import type { Task, TaskState } from "@/rpc/bindings/method.roster.output"
import { ownerLabel, shortId } from './helpers'
import { useTasks } from './queries'

const OPEN: TaskState[] = ['backlog', 'todo', 'doing', 'review', 'blocked']

/** Pick one task of `project` (`null` = every project) by title — open ones unless `states` says otherwise (blocked by /
 * blocks / parent / under); `exclude` hides ids already chosen or refused; `item` keeps only the tasks of that item. */
export function TaskPicker({
  open,
  onOpenChange,
  title,
  project,
  exclude,
  item,
  onPick,
  states = OPEN,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  title: string
  project: string | null
  exclude: readonly string[]
  item?: string
  onPick(task: Task): void
  states?: TaskState[]
}) {
  const tasks = useTasks({ owner: null, state: states, engine: null, project })
  return (
    <CommandDialog open={open} onOpenChange={onOpenChange} title={title} description="Pick a task">
      <CommandInput placeholder="Search tasks by title…" autoFocus />
      <CommandList>
        <CommandEmpty>{tasks.isPending ? 'Loading…' : tasks.isError ? tasks.error.message : 'No matching task'}</CommandEmpty>
        <CommandGroup>
          {tasks.data
            ?.filter((t) => !exclude.includes(t.id) && (item === undefined || t.item === item))
            .map((t) => (
              <CommandItem
                key={t.id}
                value={`${t.key ?? ''} ${t.title} ${t.id}`}
                onSelect={() => {
                  onPick(t)
                  onOpenChange(false)
                }}
              >
                {t.key && <span className="shrink-0 font-mono text-xs text-fg-secondary">{t.key}</span>}
                <span className="flex-1 truncate">{t.title}</span>
                <span className="text-xs text-fg-tertiary">
                  {t.state} · {ownerLabel(t.owner)} · {t.key ?? shortId(t.id)}
                </span>
              </CommandItem>
            ))}
        </CommandGroup>
      </CommandList>
    </CommandDialog>
  )
}
