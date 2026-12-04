import { useQuerySupport, useSupported } from '@/rpc/capabilities'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useMemo, useState } from 'react'
import { projectsKey, useProjectRows } from '@/components/projects/list'
import { errorText } from '@/components/settings/shared'
import { ProjectIcon } from '@/components/sidebar/ProjectStyle'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectSeparator, SelectTrigger, SelectValue } from '@/components/ui/select'
import { MAIN_ID, rememberProject, setSpaceProjects, useActiveLens } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Project } from '@/rpc/bindings/method.agent.output'

/** Merge active project rows with extra labels while excluding archived project names so pickers never resurrect them. */
export function mergeActiveProjectNames(
  projectRows: readonly Pick<Project, 'name' | 'status'>[],
  extraLabels: readonly (string | null | undefined)[] = [],
): string[] {
  const archived = new Set<string>()
  const names = new Set<string>()
  for (const p of projectRows) {
    if (p.status === 'archived') archived.add(p.name)
    else names.add(p.name)
  }
  for (const raw of extraLabels) {
    const label = raw?.trim()
    if (label && !archived.has(label)) names.add(label)
  }
  return [...names].sort()
}

/** Set of archived project names from `projects_list` (for subtracting archived labels in pickers and defaults). */
export function useArchivedProjectNames(): ReadonlySet<string> {
  const rows = useProjectRows().data
  return useMemo(() => {
    const out = new Set<string>()
    for (const p of rows ?? []) if (p.status === 'archived') out.add(p.name)
    return out
  }, [rows])
}

/** Project labels, sorted: every active project (223 `projects_list`) plus non-archived labels from sessions (51 §3). */
export function useProjects(): string[] {
  const canQuery1 = useQuerySupport(["list_sessions"])
  const api = useApi()
  const { data } = useQuery({ enabled: canQuery1, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const rows = useProjectRows().data ?? []
  return useMemo(
    () => mergeActiveProjectNames(rows, data?.map((s) => s.project) ?? []),
    [rows, data],
  )
}

// Radix Select refuses '' as an item value, so labels are prefixed and the two commands get their own values.
const NONE = 'none'
const NEW = 'new'
const item = (label: string) => `p:${label}`

/**
 * Existing project, none, or a new label typed inline. `value` is the label as typed (untrimmed) or `null`.
 * `extra`: labels known only outside the sessions (the notes list's), offered beside theirs (archived excluded).
 * 223: a typed new name becomes a project (`project_create`) when the field is left or Enter is pressed, on an engine
 * that has the method; elsewhere it stays a bare label, as before.
 * 233: inside a non-Main Space, newly created projects default to joining the Space, and choosing None shows "Files to Main".
 */
export function ProjectPicker({
  id,
  value,
  onChange,
  extra = [],
}: {
  id?: string
  value: string | null
  onChange(v: string | null): void
  extra?: readonly string[]
}) {
  const activeLens = useActiveLens()
  const inCustomSpace = activeLens.id !== MAIN_ID
  const sessions = useProjects()
  const archived = useArchivedProjectNames()
  const projects = useMemo(() => {
    const cleanExtra = extra.filter((name) => name && !archived.has(name))
    return cleanExtra.length ? [...new Set([...sessions, ...cleanExtra])].sort() : sessions
  }, [sessions, extra, archived])
  const [creating, setCreating] = useState(false)
  const [addToSpace, setAddToSpace] = useState(true)
  const selected = creating ? NEW : value === null ? NONE : item(value)
  // Strict (not `useQuerySupport`): a legacy engine without the method must not toast a refusal on every new label.
  const canCreate = useSupported({ methods: ['project_create'] })
  const api = useApi()
  const qc = useQueryClient()
  const create = useMutation({
    mutationFn: (name: string) => api.project_create(name, null, null, null, null),
    onSuccess: (p) => {
      qc.setQueryData<Project[]>(projectsKey, (rows) => (rows ? [...rows.filter((r) => r.name !== p.name), p] : rows))
      void qc.invalidateQueries({ queryKey: projectsKey })
      if (inCustomSpace && addToSpace) {
        void setSpaceProjects(activeLens.id, { add: [p.name] }).catch(() => undefined)
      }
      rememberProject(activeLens.id, p.name)
      onChange(p.name)
      setCreating(false)
    },
    onError: (e) => notify.error(errorText(e)),
  })
  const commit = () => {
    const name = value?.trim()
    if (canCreate && name && !projects.includes(name) && !create.isPending) create.mutate(name)
  }
  return (
    <div className="flex flex-wrap items-center gap-2">
      <Select
        value={selected}
        onValueChange={(v) => {
          setCreating(v === NEW)
          if (v.startsWith('p:')) {
            const picked = v.slice(2)
            rememberProject(activeLens.id, picked)
            onChange(picked)
          } else {
            onChange(null)
          }
        }}
      >
        <SelectTrigger id={id} size="sm" className="w-48" aria-label="Project">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={NONE}>None</SelectItem>
          {projects.map((p) => (
            <SelectItem key={p} value={item(p)}>
              <ProjectIcon project={p} className="size-3.5" />
              {p}
            </SelectItem>
          ))}
          <SelectSeparator />
          <SelectItem value={NEW}>New project…</SelectItem>
        </SelectContent>
      </Select>
      {creating && (
        <div className="flex flex-wrap items-center gap-2">
          <Input
            autoFocus
            className="h-8 w-48"
            placeholder="Project name"
            maxLength={128}
            value={value ?? ''}
            onChange={(e) => onChange(e.target.value || null)}
            onBlur={commit}
            onKeyDown={(e) => e.key === 'Enter' && commit()}
          />
          {inCustomSpace && (
            <label className="flex items-center gap-1.5 text-xs text-fg-secondary">
              <input
                type="checkbox"
                checked={addToSpace}
                onChange={(e) => setAddToSpace(e.target.checked)}
              />
              <span>Add to {activeLens.name}</span>
            </label>
          )}
        </div>
      )}
      {!creating && value === null && inCustomSpace && (
        <span className="text-[11px] text-fg-tertiary" data-testid="files-to-main-hint">
          Files to Main
        </span>
      )}
    </div>
  )
}
