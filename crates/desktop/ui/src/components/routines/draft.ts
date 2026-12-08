import { FRESH } from '@/components/chat/slash'
import { activeSpaceDefaultProject } from '@/lib/cross-space'
import { PLAIN_OPTIONS } from '@/lib/drafts'
import type { Api } from '@/rpc/bindings/client'
import type { OnEventConfig, ScheduleFile } from "@/rpc/bindings/method.schedule.output"
import type { ScheduleFile as InputFile } from "@/rpc/bindings/method.schedule.input"
import { type Entry, useSessions } from '@/store/sessions'

/** Editable file: preserve omitted form fields instead of applying received-data defaults. */
export type Form = Omit<ScheduleFile, 'effort' | 'engine' | 'cap'> & Pick<InputFile, 'effort' | 'engine' | 'cap'>

/** 108 §8.1 `RoutineDraft`: the fields of `schedules/<name>.md` as `ScheduleArgs` names them; the card's `args.routines[i]`. */
export type RoutineDraft = {
  name: string
  sentence: string
  cron?: string | null
  every?: string | null
  at?: string | null
  on?: OnEventConfig | null
  prompt: string
  quiet?: boolean
  model?: string | null
  effort?: string | null
  until?: string | null
  max_runs?: number | null
  run_timeout?: string | null
  cwd?: string | null
  approvals?: boolean | null
  agent?: string | null
  project?: string | null
  when?: string | null
  fire?: string | null
  for?: string | null
  cooldown?: string | null
  mode?: string | null
  memory?: string | null
  expires?: string | null
  timeout?: string | null
  engine?: string | null
}

export type RoutineDraftArgs = { routines: RoutineDraft[] }

/** An empty `/routines/new` form: weekday 09:00 clock, enabled, approvals on. */
export const NEW: Form = {
  name: '',
  cron: '0 9 * * 1-5',
  every: null,
  at: null,
  on: null,
  quiet: false,
  missed_run: false,
  model: null,
  enabled: true,
  until: null,
  max_runs: null,
  cwd: null,
  approvals: true,
  agent: null,
  project: null,
  when: null,
  fire: null,
  for: null,
  cooldown: null,
  mode: null,
  memory: null,
  expires: null,
  timeout: null,
  created: null,
  run_timeout: null,
  runtime: null,
  budget: null,
  prompt: '',
}

/** §6.4: a card's draft as the form's state; the draft never says `enabled` / `missed` / `created`, so those keep `NEW`'s. */
export function draftToFile(d: RoutineDraft): Form {
  return {
    ...NEW,
    name: d.name,
    cron: d.cron ?? null,
    every: d.every ?? null,
    at: d.at ?? null,
    on: d.on ?? null,
    quiet: d.quiet ?? false,
    model: d.model ?? null,
    effort: d.effort ?? undefined,
    until: d.until ?? null,
    max_runs: d.max_runs ?? null,
    run_timeout: d.run_timeout ?? null,
    cwd: d.cwd ?? null,
    approvals: d.approvals ?? true,
    agent: d.agent ?? null,
    project: d.project ?? null,
    when: d.when ?? null,
    fire: d.fire ?? null,
    for: d.for ?? null,
    cooldown: d.cooldown ?? null,
    mode: d.mode ?? null,
    memory: d.memory ?? null,
    expires: d.expires ?? null,
    timeout: d.timeout ?? null,
    engine: d.engine ?? null,
    prompt: d.prompt,
  }
}

/** A card's draft and the tool call it came from (§6.4). */
export type Draft = { draft: RoutineDraft; callId: string }

/** The newest `routine_draft` call with args in a session's entries (§6.4), or `null`. */
export function latestDraft(entries: readonly Entry[]): Draft | null {
  for (let i = entries.length - 1; i >= 0; i--) {
    const e = entries[i]
    if (e?.kind !== 'tool' || e.name !== 'routine_draft') continue
    const d = (e.args as Partial<RoutineDraftArgs> | undefined)?.routines?.[0]
    if (d) return { draft: d, callId: e.callId }
  }
  return null
}

/** A `ScheduleFile` back as the markdown the engine wrote (front matter + body), for Edit by chat (§6.6). */
export function fileText(f: Form): string {
  const keys: (keyof Form)[] = ['cron', 'every', 'at', 'when', 'fire', 'for', 'cooldown', 'mode', 'memory', 'timeout', 'until', 'max_runs', 'expires', 'quiet', 'approvals', 'agent', 'project', 'model', 'effort', 'cwd', 'run_timeout', 'engine', 'enabled', 'created']
  const lines: string[] = []
  if (f.on) {
    lines.push('on:')
    lines.push(`  event: ${f.on.event}`)
    if (f.on.type !== undefined && f.on.type !== null) {
      lines.push(`  type: ${Array.isArray(f.on.type) ? JSON.stringify(f.on.type) : f.on.type}`)
    }
    if (f.on.match && Object.keys(f.on.match).length > 0) {
      lines.push('  match:')
      for (const [mk, mv] of Object.entries(f.on.match)) lines.push(`    ${mk}: ${JSON.stringify(mv)}`)
    }
    if (f.on.pass && f.on.pass.length > 0) lines.push(`  pass: ${JSON.stringify(f.on.pass)}`)
    if (f.on.debounce) lines.push(`  debounce: ${f.on.debounce}`)
    if (f.on.key) lines.push(`  key: ${f.on.key}`)
    if (f.on.max_per_hour != null) lines.push(`  max_per_hour: ${f.on.max_per_hour}`)
  }
  for (const k of keys) {
    const v = f[k]
    if (v === null || v === undefined || v === '' || (k === 'quiet' && v === false) || (k === 'approvals' && v === true) || (k === 'enabled' && v === true)) continue
    lines.push(`${k}: ${typeof v === 'string' && /[:#]/.test(v) ? JSON.stringify(v) : String(v)}`)
  }
  if (f.missed_run) lines.push('missed: run')
  return `---\n${lines.join('\n')}\n---\n\n${f.prompt}\n`
}

/** §6.6: the first send of an Edit-by-chat pane. */
export const editSeed = (name: string, text: string, words: string) =>
  `Edit the existing routine \`${name}\`. Current file:\n\n\`\`\`markdown\n${text}\n\`\`\`\n\nChange: ${words}`

/**
 * §6.2 — the first send, in this order: a fresh root, its title, the slice seeded with `FRESH`, the page told (it
 * writes `?chat=<id>` and mounts `LiveSession`), then `use_skill` with the user's words. Nothing is marked sent
 * locally: `TurnStarted` echoes the skill card.
 */
export async function startRoutineChat(
  api: Pick<Api, 'new_session' | 'rename_session' | 'use_skill'> & Partial<Pick<Api, 'create_session'>>,
  text: string,
  seed: { name: string; text: string } | undefined,
  onSession: (id: string) => void,
): Promise<string> {
  const project = activeSpaceDefaultProject()
  const id =
    project && typeof api.create_session === 'function'
      ? (await api.create_session({ ...PLAIN_OPTIONS, project })).session
      : await api.new_session()
  await api.rename_session(id, seed ? `Routine ${seed.name}` : 'New routine')
  useSessions.getState().loadHistory(id, FRESH, 'replace')
  onSession(id)
  await api.use_skill(id, 'routines', seed ? editSeed(seed.name, seed.text, text) : text)
  return id
}
