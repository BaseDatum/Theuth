// show_time card live proof, dev only: `bunx vite` then open `/src/dev/show-time-fixture.html?scene=<three|mixed|running|settings>`
// (`&theme=dark`, `&zones=Europe/Paris,America/Chicago`). The real card and the real Settings block over canned receipts; instants are
// taken relative to now so the relative times read like a fresh call.
import '@/styles.css'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { ShowTimeCard } from '@/components/chat/ShowTimeCard'
import { Appearance } from '@/components/settings/Appearance'
import { TooltipProvider } from '@/components/ui/tooltip'
import { setZones } from '@/lib/timezones'
import type { Entry } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
const scene = query.get('scene') ?? 'three'
setZones((query.get('zones') ?? 'UTC,Europe/Paris,America/Chicago').split(',').filter(Boolean))

type Tool = Extract<Entry, { kind: 'tool' }>
const tool = (over: Partial<Tool>): Tool => ({ id: 'e1', kind: 'tool', callId: 'c1', name: 'show_time', args: {}, pending: false, child: false, ...over })
const iso = (ms: number) => new Date(ms).toISOString()
const base = Math.floor(Date.now() / 1000) * 1000 - 14 * 60_000
const ok = (output: string) => ({ output, isError: false, files: [] })

const three = ok(`show_time v1 | t1=${iso(base)} | t2=${iso(base)} | t3=${iso(base)}
t1: ${iso(base).replace('.000', '')} → ${iso(base)} (rfc3339)
t2: ${base / 1000} → ${iso(base)} (epoch_s)
t3: 05/Dec/2026:18:09:01 +0000 → ${iso(base)} (clf)`)

const syslogAt = base - 106 * 60_000
const mixed = ok(`show_time v1 | deploy=${iso(syslogAt)} | error=${iso(syslogAt + 3200)} | t3=ERR
deploy: Dec  5 16:02:11 → ${iso(syslogAt)} (syslog; assumed year ${new Date(syslogAt).getUTCFullYear()}, zone UTC)
error: ${syslogAt + 3200} → ${iso(syslogAt + 3200)} (epoch_ms)
t3: last tuesday-ish → error: could not parse as RFC 3339, epoch, syslog or CLF`)

const tools: Tool[] = [
  tool({ result: scene === 'mixed' ? mixed : three }),
  ...(scene === 'running' ? [tool({ callId: 'c2', pending: true, args: { times: ['1764958141', { value: 'x', label: 'deploy' }] } })] : []),
]

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <TooltipProvider>
      <div className="mx-auto min-w-0 max-w-2xl bg-background p-3 text-foreground">
        {scene === 'settings' ? <Appearance /> : tools.slice(scene === 'running' ? 1 : 0).map((t) => <ShowTimeCard key={t.callId} tool={t} />)}
      </div>
    </TooltipProvider>
  </StrictMode>,
)
