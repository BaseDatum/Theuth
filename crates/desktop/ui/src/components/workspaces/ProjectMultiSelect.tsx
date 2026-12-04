import { QueryClientContext } from '@tanstack/react-query'
import { Folder, Search } from 'lucide-react'
import { useContext, useEffect, useMemo, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { otherSpacesForProject, useSpaces } from '@/lib/lens'
import { colorFor, iconFor } from '@/lib/project-style'
import { cn } from '@/lib/utils'
import { supports } from '@/rpc/discovery'
import type { Project } from '@/rpc/bindings/method.agent.output'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'
import { projectsKey } from '@/components/projects/list'

/** Safe project list hook that works both in the live app and in headless unit tests without a QueryClient/open socket. */
export function useAvailableProjects(override?: readonly Project[]): Project[] {
  const qc = useContext(QueryClientContext)
  const api = useConnection((s) => s.api)
  const connState = useConnection((s) => s.state)
  const discovery = useConnection((s) => s.discovery)

  const cached = qc?.getQueryData<Project[]>(projectsKey)
  const [fetched, setFetched] = useState<Project[]>(() => cached ?? [])

  const canFetch =
    !override &&
    connState === 'open' &&
    api !== null &&
    typeof api.projects_list === 'function' &&
    supports(discovery, { methods: ['projects_list'] })

  useEffect(() => {
    if (override) return
    if (cached) setFetched(cached)
  }, [override, cached])

  useEffect(() => {
    if (!canFetch || !api) return
    let cancelled = false
    const load = () => {
      void api
        .projects_list()
        .then((rows) => {
          if (cancelled) return
          setFetched(rows)
          qc?.setQueryData(projectsKey, rows)
        })
        .catch(() => undefined)
    }
    load()
    const off = onTopic('agent.projects@1', load)
    return () => {
      cancelled = true
      off()
    }
  }, [canFetch, api, qc])

  return useMemo(() => {
    const source = override ? [...override] : (cached ?? fetched)
    return source
      .filter((p) => p.status !== 'archived')
      .sort((a, b) => a.name.localeCompare(b.name))
  }, [override, cached, fetched])
}

export function ProjectMultiSelect({
  selected,
  spaceId,
  projects: projectsProp,
  disabled = false,
  compact = false,
  onToggle,
}: {
  selected: readonly string[]
  spaceId?: string
  projects?: readonly Project[]
  disabled?: boolean
  compact?: boolean
  onToggle(projectName: string, nextSelected: boolean): void
}) {
  const available = useAvailableProjects(projectsProp)
  const { spaces } = useSpaces()
  const [query, setQuery] = useState('')

  const selectedSet = useMemo(() => new Set(selected), [selected])

  // Include any already-attached project names even if projects_list has not loaded yet.
  const allItems = useMemo(() => {
    const byName = new Map<string, { name: string; icon?: string | null; color?: string | null }>()
    for (const p of available) {
      byName.set(p.name, { name: p.name, icon: p.icon, color: p.color })
    }
    for (const name of selected) {
      if (!byName.has(name)) byName.set(name, { name })
    }
    const list = [...byName.values()].sort((a, b) => a.name.localeCompare(b.name))
    const q = query.trim().toLowerCase()
    if (!q) return list
    return list.filter((p) => p.name.toLowerCase().includes(q))
  }, [available, selected, query])

  return (
    <div className="flex flex-col gap-1.5" data-project-multi-select="">
      {allItems.length > 5 && (
        <div className="flex items-center gap-1.5 rounded-md border border-border bg-background px-2 py-1">
          <Search className="size-3.5 shrink-0 text-fg-tertiary" aria-hidden />
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter projects…"
            aria-label="Filter projects"
            className="w-full bg-transparent text-xs text-fg-primary outline-none placeholder:text-fg-tertiary"
          />
        </div>
      )}
      {allItems.length === 0 ? (
        <p className="rounded-lg border border-dashed border-border px-3 py-3 text-center text-xs text-fg-tertiary">
          No projects yet. Create a project to add it to this space.
        </p>
      ) : (
        <ul
          role="group"
          aria-label="Projects"
          className={cn(
            'flex flex-col gap-0.5 overflow-y-auto rounded-lg border border-border bg-background/50 p-1',
            compact ? 'max-h-40' : 'max-h-52',
          )}
        >
          {allItems.map((p) => {
            const checked = selectedSet.has(p.name)
            const alsoIn = otherSpacesForProject(spaces, p.name, spaceId)
            const Icon = p.icon ? iconFor(p.icon) : Folder
            return (
              <li key={p.name}>
                <label
                  data-project-option={p.name}
                  className={cn(
                    'flex cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-xs transition-colors hover:bg-accent/70',
                    disabled && 'pointer-events-none opacity-60',
                  )}
                >
                  <input
                    type="checkbox"
                    checked={checked}
                    disabled={disabled}
                    onChange={(e) => onToggle(p.name, e.target.checked)}
                    className="size-3.5 shrink-0 rounded border-border accent-primary"
                  />
                  <Icon className={cn('size-3.5 shrink-0', colorFor(p.color))} aria-hidden />
                  <span className="min-w-0 flex-1 truncate font-medium text-fg-primary">{p.name}</span>
                  {alsoIn.length > 0 && (
                    <Badge
                      variant="outline"
                      data-also-in={alsoIn.join(', ')}
                      className="max-w-36 shrink-0 truncate px-1.5 py-0 text-[10px] font-normal text-fg-tertiary"
                      title={`Also in ${alsoIn.join(', ')}`}
                    >
                      also in {alsoIn.join(', ')}
                    </Badge>
                  )}
                </label>
              </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}
