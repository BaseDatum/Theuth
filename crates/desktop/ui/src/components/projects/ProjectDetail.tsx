import { useQuery } from '@tanstack/react-query'
import { isRootChat } from '@/lib/remote-roots'
import { Link, useNavigate } from '@tanstack/react-router'
import { Archive, ArchiveRestore, Hourglass, MessageSquare, Network, Palette, StickyNote, Trash2 } from 'lucide-react'
import { type ReactNode, useState } from 'react'
import { SectionBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { useNotes } from '@/components/notes/useNotes'
import { ProjectIcon, ProjectStyleDialog } from '@/components/sidebar/ProjectStyle'
import { useTasks } from '@/components/tasks/queries'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { errorText } from '@/components/settings/shared'
import { queryKeys, useApi } from '@/lib/rpc'
import { validateProjectKey } from '@/lib/task-keys'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Project } from '@/rpc/bindings/method.agent.output'
import { DeleteProjectDialog } from './DeleteProjectDialog'
import { MetadataEditor, type Pair, sameMetadata, toMetadata, toPairs } from './MetadataEditor'
import { type ProjectCounts, useLiveProjects, useProject, useUpdateProject } from './queries'
import { ProjectEnvironmentsSection } from '@/components/environments/ProjectEnvironmentsSection'

/**
 * 223 `/projects/$name`: one project — description and metadata editors, icon & colour, archive, delete — and what
 * it groups: its task board, notes and chats. An implicit label shows the same page; the first save creates the row.
 */
export function ProjectDetail({ name }: { name: string }) {
  const navigate = useNavigate()
  const { project, isPending, error } = useProject(name)
  const update = useUpdateProject(name)
  useLiveProjects()
  const can = useQuerySupport(['list_sessions'])
  const api = useApi()
  const sessions = useQuery({ enabled: can, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const tasks = useTasks().data?.filter((t) => t.project === name) ?? []
  const notes = useNotes().data?.filter((d) => d.project === name) ?? []
  const chats = sessions.data?.filter((s, _, all) => isRootChat(s, all) && s.project === name) ?? []
  const counts: ProjectCounts = { chats: chats.length, tasks: tasks.length, notes: notes.length }
  const [styling, setStyling] = useState(false)
  const [deleting, setDeleting] = useState(false)
  const archived = project?.status === 'archived'

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="projects" />
      <SectionRow
        back={{ to: '/projects', label: 'All projects' }}
        title={
          <span className="flex min-w-0 items-center gap-2">
            <ProjectIcon project={name} className="size-4" />
            <span className="truncate">{name}</span>
            {project?.key && (
              <Badge variant="outline" className="shrink-0 font-mono text-[11px]" data-slot="project-key">
                {project.key}
              </Badge>
            )}
            {archived && <Badge variant="outline">Archived</Badge>}
          </span>
        }
      >
        <Button variant="ghost" size="sm" className="ml-auto" disabled={!project} onClick={() => setStyling(true)}>
          <Palette /> Icon & colour
        </Button>
        <Button variant="ghost" size="sm" disabled={!project || update.isPending} onClick={() => update.mutate({ status: archived ? 'active' : 'archived' })}>
          {archived ? <ArchiveRestore /> : <Archive />} {archived ? 'Unarchive' : 'Archive'}
        </Button>
        <Button variant="ghost" size="sm" className="text-danger" disabled={!project} onClick={() => setDeleting(true)}>
          <Trash2 /> Delete
        </Button>
      </SectionRow>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex w-full max-w-[768px] flex-col gap-6 p-4">
          {isPending && <Skeleton className="h-24 w-full" />}
          {error && <p className="text-sm text-danger">{error.message}</p>}
          {!isPending && !error && !project && <p className="text-sm text-fg-tertiary">No project named {name}.</p>}
          {project && (
            <>
              {project.implicit && (
                <p className="rounded-md border border-border-subtle p-3 text-xs text-fg-secondary">
                  Found on chats, tasks or notes but not created as a project yet. Saving a description or metadata creates it.
                </p>
              )}
              <ProjectKeyField key={project.key ?? ''} project={project} />
              <Description key={project.description ?? ''} project={project} />
              <Metadata key={JSON.stringify(project.metadata)} project={project} />
              <ProjectEnvironmentsSection project={name} />
            </>
          )}
          <Section icon={<Hourglass />} title="Tasks" count={tasks.length}>
            <p className="text-sm text-fg-secondary">
              {tasks.filter((t) => t.state !== 'done' && t.state !== 'cancelled').length} open of {tasks.length}.
            </p>
            <div className="flex gap-2">
              <Button asChild variant="outline" size="sm">
                <Link to="/tasks" search={{ project: name }}>
                  <Hourglass /> Task board
                </Link>
              </Button>
              <Button asChild variant="ghost" size="sm">
                <Link to="/tasks/graph" search={{ project: name }}>
                  <Network /> Graph
                </Link>
              </Button>
            </div>
          </Section>
          <Section icon={<StickyNote />} title="Notes" count={notes.length}>
            <ul>
              {notes.map((d) => (
                <li key={d.id}>
                  <Link to="/notes/$id" params={{ id: d.id }} className="block truncate rounded-md px-2 py-1.5 text-sm hover:bg-layer-2">
                    {d.title || 'Untitled'}
                  </Link>
                </li>
              ))}
            </ul>
          </Section>
          <Section icon={<MessageSquare />} title="Chats" count={chats.length}>
            <ul>
              {chats.map((s) => (
                <li key={s.id}>
                  <Link to="/c/$session" params={{ session: s.id }} className="block truncate rounded-md px-2 py-1.5 text-sm hover:bg-layer-2">
                    {s.title || 'Untitled chat'}
                  </Link>
                </li>
              ))}
            </ul>
          </Section>
        </div>
      </div>
      {project && <ProjectStyleDialog project={name} open={styling} onOpenChange={setStyling} />}
      <DeleteProjectDialog name={name} counts={counts} open={deleting} onOpenChange={setDeleting} onDeleted={() => void navigate({ to: '/projects' })} />
    </article>
  )
}

function Section({ icon, title, count, children }: { icon: ReactNode; title: string; count: number; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <h2 className="flex items-center gap-2 text-sm font-semibold [&>svg]:size-4 [&>svg]:text-fg-tertiary">
        {icon}
        {title}
        <span className="font-normal text-fg-tertiary">{count}</span>
      </h2>
      {children}
    </section>
  )
}

/** Short project key (`[A-Z][A-Z0-9]{0,5}`, e.g. `T`), used as prefix for new tasks and items (`T-412`, `T-7`). */
export function ProjectKeyField({ project }: { project: Project }) {
  const update = useUpdateProject(project.name)
  const initial = project.key ?? ''
  const [raw, setRaw] = useState(initial)
  const [serverError, setServerError] = useState<string | null>(null)
  const normalized = raw.trim().toUpperCase()
  const clientError = validateProjectKey(normalized)
  const dirty = normalized !== initial
  const save = () => {
    if (clientError || !dirty) return
    setServerError(null)
    update.mutate(
      { key: normalized },
      {
        onSuccess: () => setServerError(null),
        onError: (e) => setServerError(errorText(e)),
      },
    )
  }
  const error = clientError && dirty ? clientError : serverError
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor="project-key" className="text-sm font-semibold">
        Task key
      </label>
      <p className="text-xs text-fg-secondary">
        Prefix for tasks and items in this project (e.g. <span className="font-mono">{normalized || initial || 'T'}-1</span>). Existing tasks keep their keys.
      </p>
      <div className="flex items-center gap-2">
        <Input
          id="project-key"
          value={raw}
          maxLength={6}
          disabled={update.isPending}
          aria-invalid={error !== null}
          aria-describedby={error ? 'project-key-error' : undefined}
          placeholder="T"
          className="w-32 font-mono uppercase pointer-coarse:min-h-11"
          onChange={(e) => {
            setRaw(e.target.value.toUpperCase())
            setServerError(null)
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault()
              save()
            }
          }}
        />
        <Button
          size="sm"
          variant="outline"
          className="pointer-coarse:min-h-11"
          disabled={update.isPending || !dirty || clientError !== null}
          onClick={save}
        >
          Save key
        </Button>
      </div>
      {error && (
        <p id="project-key-error" role="alert" className="text-xs text-danger">
          {error}
        </p>
      )}
    </div>
  )
}

/** The description, saved on blur when it changed (`''` clears it). */
function Description({ project }: { project: Project }) {
  const update = useUpdateProject(project.name)
  const [text, setText] = useState(project.description ?? '')
  const save = () => {
    const next = text.trim()
    if (next !== (project.description ?? '')) update.mutate({ description: next })
  }
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor="project-description" className="text-sm font-semibold">
        Description
      </label>
      <Textarea
        id="project-description"
        rows={3}
        placeholder="What this project is for"
        value={text}
        disabled={update.isPending}
        onChange={(e) => setText(e.target.value)}
        onBlur={save}
      />
    </div>
  )
}

/** The metadata rows; Save sends the whole map, Revert drops the edits. */
function Metadata({ project }: { project: Project }) {
  const update = useUpdateProject(project.name)
  const [pairs, setPairs] = useState<Pair[]>(() => toPairs(project.metadata))
  const dirty = !sameMetadata(toMetadata(pairs), project.metadata ?? {}) || pairs.some((p) => !p.key.trim())
  return (
    <div className="flex flex-col gap-1.5">
      <h2 className="text-sm font-semibold">Metadata</h2>
      <MetadataEditor value={pairs} onChange={setPairs} disabled={update.isPending} />
      {dirty && (
        <div className="flex gap-2">
          <Button size="sm" disabled={update.isPending} onClick={() => update.mutate({ metadata: toMetadata(pairs) })}>
            Save metadata
          </Button>
          <Button variant="ghost" size="sm" onClick={() => setPairs(toPairs(project.metadata))}>
            Revert
          </Button>
        </div>
      )}
    </div>
  )
}
