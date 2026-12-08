import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Check, CircleAlert, CircleCheck, LoaderCircle, PackageX, Play, RefreshCw, TriangleAlert, Turtle } from 'lucide-react'
import type { ReactNode } from 'react'
import { Section, errorText } from '@/components/settings/shared'
import {
  BENCH_COMPONENTS,
  SPEECH_MODEL_TAB,
  VERDICT_HELP,
  VERDICT_LABEL,
  VOICE_BENCH_REQUIRED,
  cloudTarget,
  msText,
  speedText,
  voiceBenchKey,
  type VoiceBenchApi,
  type VoiceBenchComponent,
  type VoiceBenchRun,
  type VoiceBenchVerdict,
} from '@/components/settings/voice-bench'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { ago } from '@/lib/codemap/map'
import { useApi } from '@/lib/rpc'
import { Capability } from '@/rpc/capabilities'
import { cn } from '@/lib/utils'

const VERDICT_STYLE: Record<VoiceBenchVerdict, { icon: typeof Check; className: string }> = {
  fast: { icon: CircleCheck, className: 'border-success-border bg-success-bg text-success' },
  ok: { icon: Check, className: 'border-border text-fg-secondary' },
  slow: { icon: Turtle, className: 'border-danger-border bg-danger-bg text-danger' },
  missing: { icon: PackageX, className: 'border-warning-border bg-warning-bg text-warning' },
}

/** Settings › Voice › Test this machine: runs `voice_bench` only on press and shows the stored last run (`voice_bench_last`) on open. Hidden on an engine without both methods. */
export function VoiceBench() {
  return (
    <Capability required={VOICE_BENCH_REQUIRED} hide>
      <VoiceBenchPanel />
    </Capability>
  )
}

function VoiceBenchPanel() {
  const api = useApi() as unknown as VoiceBenchApi
  const qc = useQueryClient()
  const last = useQuery({ queryKey: voiceBenchKey, queryFn: () => api.voice_bench_last() })
  const bench = useMutation({
    mutationFn: () => api.voice_bench(),
    onSuccess: (run) => qc.setQueryData(voiceBenchKey, run),
  })
  const run = last.data ?? null
  const running = bench.isPending

  const announce = running
    ? ''
    : bench.isError
      ? `The test failed: ${errorText(bench.error)}`
      : bench.isSuccess
        ? `Test finished. ${bench.data.summary.text}`
        : ''

  return (
    <Section title="Test this machine">
      <div className="rounded-lg border border-border-subtle p-4" aria-busy={running}>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <p className="min-w-0 flex-1 basis-64 text-[13px] text-fg-secondary">
            Measures how fast speech runs on this computer. Runs only when you press the button; takes up to a minute and a half.
          </p>
          <Button size="sm" aria-busy={running} disabled={running} onClick={() => bench.mutate()}>
            {running ? <LoaderCircle className="animate-spin" aria-hidden /> : run ? <RefreshCw aria-hidden /> : <Play aria-hidden />}
            {running ? 'Measuring…' : run ? 'Run again' : 'Run test'}
          </Button>
        </div>
        <p role="status" aria-live="polite" className="sr-only">
          {announce}
        </p>
        {bench.isError && !running && (
          <div role="alert" className="mt-3 flex flex-wrap items-center gap-3 rounded-md border border-danger-border bg-danger-bg px-3 py-2 text-[13px]">
            <TriangleAlert className="size-4 shrink-0 text-danger" aria-hidden />
            <span className="min-w-0 flex-1 basis-48 break-words">The test could not finish: {errorText(bench.error)}</span>
            <Button variant="outline" size="sm" onClick={() => bench.mutate()}>
              Retry
            </Button>
          </div>
        )}
        {last.isError && !run && <p className="mt-3 text-xs text-fg-tertiary break-words">The last run could not be read: {errorText(last.error)}</p>}
        {running ? <Measuring /> : run && <Result run={run} />}
      </div>
    </Section>
  )
}

function Measuring() {
  return (
    <ul className="mt-4 divide-y divide-border-subtle border-t border-border-subtle text-sm" aria-label="Measuring">
      {BENCH_COMPONENTS.map((c) => (
        <li key={c.id} className="flex items-center justify-between gap-3 py-2.5">
          <span>{c.label}</span>
          <span className="flex shrink-0 items-center gap-1.5 whitespace-nowrap text-fg-tertiary">
            <LoaderCircle className="size-3.5 animate-spin" aria-hidden />
            measuring…
          </span>
        </li>
      ))}
    </ul>
  )
}

function Result({ run }: { run: VoiceBenchRun }) {
  return (
    <div className="mt-4">
      <p className="text-[13px] text-fg-secondary">
        <span className="text-foreground">{run.machine.label}</span> · {run.machine.accelerator.toUpperCase()} · Last run {ago(run.atMs)}
      </p>
      <table className="mt-2 w-full text-left text-sm max-md:block">
        <caption className="sr-only">Speech speed on this machine, one row per component</caption>
        <thead className="max-md:sr-only">
          <tr className="border-b border-border-subtle text-xs text-fg-tertiary">
            <th scope="col" className="py-2 pr-3 font-medium">Component</th>
            <th scope="col" className="py-2 pr-3 font-medium">Model tier</th>
            <th scope="col" className="py-2 pr-3 font-medium">Speed</th>
            <th scope="col" className="py-2 pr-3 font-medium">First audio</th>
            <th scope="col" className="py-2 font-medium">Verdict</th>
          </tr>
        </thead>
        {run.components.map((c) => (
          <ComponentRows key={c.id} c={c} />
        ))}
      </table>
      <p
        className={cn(
          'mt-3 flex items-start gap-2 rounded-md border px-3 py-2 text-[13px]',
          run.summary.ok ? 'border-success-border bg-success-bg' : 'border-warning-border bg-warning-bg',
        )}
      >
        {run.summary.ok ? <CircleCheck className="mt-0.5 size-4 shrink-0 text-success" aria-hidden /> : <CircleAlert className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden />}
        <span className="min-w-0 break-words">{run.summary.text}</span>
      </p>
    </div>
  )
}

/** A cell: a labelled line in the stacked phone layout, a plain table cell from `md`. */
const cell = 'py-2.5 pr-3 align-middle max-md:flex max-md:items-center max-md:justify-between max-md:gap-3 max-md:py-1 max-md:pr-0 max-md:before:text-xs max-md:before:text-fg-tertiary max-md:before:content-[attr(data-label)]'
const nowrap = 'whitespace-nowrap max-md:whitespace-normal'

function ComponentRows({ c }: { c: VoiceBenchComponent }) {
  const v = VERDICT_STYLE[c.verdict]
  const label = BENCH_COMPONENTS.find((b) => b.id === c.id)?.label ?? c.label
  const advice = c.verdict === 'slow' || c.verdict === 'missing' || c.switch !== null
  return (
    <tbody data-component={c.id} className="border-b border-border-subtle md:last:border-0 max-md:mb-3 max-md:block max-md:rounded-lg max-md:border max-md:px-3 max-md:py-2">
      <tr className="max-md:block">
        <th scope="row" className={cn(cell, 'font-medium max-md:justify-start max-md:py-1 max-md:text-[15px] max-md:before:hidden')}>
          {label}
        </th>
        <td data-label="Model tier" className={cell}>
          {c.tier}
        </td>
        <td data-label="Speed" className={cn(cell, nowrap, 'tabular-nums')}>
          {speedText(c.rtf)}
        </td>
        <td data-label="First audio" className={cn(cell, nowrap, 'tabular-nums')}>
          {msText(c.ttfaMs)}
        </td>
        <td data-label="Verdict" className={cn(cell, 'pr-0')}>
          <Badge variant="outline" className={v.className} title={VERDICT_HELP[c.verdict]}>
            <v.icon aria-hidden />
            {VERDICT_LABEL[c.verdict]}
          </Badge>
        </td>
      </tr>
      {advice && (
        <tr className="max-md:block">
          <td colSpan={5} className="pb-3 text-[13px] text-fg-secondary max-md:block max-md:pb-1 max-md:pt-1">
            <Advice c={c} />
          </td>
        </tr>
      )}
    </tbody>
  )
}

const linkClass = 'font-medium text-foreground underline underline-offset-2 hover:text-primary'

/** What to do about a slow or missing component: the engine's own words (they name the config key) and the settings that hold it. */
function Advice({ c }: { c: VoiceBenchComponent }) {
  const sw = c.switch
  const lines: ReactNode[] = []
  if (c.detail && (c.verdict === 'missing' || c.verdict === 'slow')) lines.push(<p key="detail">{c.detail}</p>)
  if (sw) {
    const cloud = cloudTarget(sw.cloudSettings)
    const stt = c.id !== 'tts'
    lines.push(
      <p key="switch" className="break-words">
        <strong className="font-medium text-foreground">
          {sw.kind === 'mlx' ? (
            'Switch to MLX: '
          ) : sw.kind === 'cloud' ? (
            'Use the cloud: '
          ) : sw.tier ? (
            <>
              Use a smaller tier: <code className="break-all font-mono text-[0.92em]">{sw.tier}</code>.{' '}
            </>
          ) : (
            'Use a smaller tier: '
          )}
        </strong>
        {sw.text}{' '}
        {sw.kind === 'cloud' && (
          <Link to="/settings/$tab" params={{ tab: cloud.tab }} search={cloud.focus ? { focus: cloud.focus } : {}} hash={cloud.hash} className={linkClass}>
            Open cloud settings
          </Link>
        )}
        {sw.kind === 'mlx' && stt && (
          <Link to="/settings/$tab" params={{ tab: SPEECH_MODEL_TAB }} className={linkClass}>
            Open the speech model setting
          </Link>
        )}
      </p>,
    )
  }
  return <div className="space-y-1">{lines}</div>
}
