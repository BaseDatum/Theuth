// Disassembly tile live proof, dev only: `bunx vite` then open `/src/dev/disasm-fixture.html`
// (`?file=libdemo|exe|fat|a64|obj|wasm|com`, `&tab=listing|graph|hex|strings|info`, `&goto=<symbol or address>`,
// `&theme=dark`). The REAL `DisasmView` over replies captured from the `binary` format on
// crates/formats-binary/tests/fixtures (`components/disasm/__fixtures__`), served by the fixture engine.
import '@/styles.css'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Cpu } from 'lucide-react'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { type Captured, fakeEngine } from '@/components/disasm/__fixtures__/engine'
import { DisasmView } from '@/components/disasm/DisasmView'
import { TooltipProvider } from '@/components/ui/tooltip'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const FILES: Record<string, { name: string; load: () => Promise<{ default: unknown }> }> = {
  libdemo: { name: 'libdemo-x64.so', load: () => import('@/components/disasm/__fixtures__/libdemo-x64_so.json') },
  exe: { name: 'demo.exe', load: () => import('@/components/disasm/__fixtures__/demo_exe.json') },
  fat: { name: 'demo-fat', load: () => import('@/components/disasm/__fixtures__/demo-fat.json') },
  a64: { name: 'libdemo-a64.so', load: () => import('@/components/disasm/__fixtures__/libdemo-a64_so.json') },
  obj: { name: 'demo-x64.o', load: () => import('@/components/disasm/__fixtures__/demo-x64_o.json') },
  wasm: { name: 'demo.wasm', load: () => import('@/components/disasm/__fixtures__/demo_wasm.json') },
  com: { name: 'hello.com', load: () => import('@/components/disasm/__fixtures__/hello_com.json') },
}
const file = FILES[query.get('file') ?? 'libdemo'] ?? FILES.libdemo!
const tab = (query.get('tab') ?? 'listing') as 'listing' | 'graph' | 'hex' | 'strings' | 'info'
const captured = (await file.load()).default as Captured[]
const engine = fakeEngine(captured, { delay: 30 })
Object.assign(window, { disasmEngine: engine })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={new QueryClient()}>
      <TooltipProvider>
        <div className="flex h-dvh flex-col bg-background text-foreground">
          <header className="flex h-11 shrink-0 items-center gap-2 border-b border-border-subtle px-3">
            <Cpu className="size-4 text-fg-secondary" />
            <span className="text-sm font-medium">{file.name}</span>
            <span className="truncate text-xs text-fg-tertiary">/fixtures/{file.name}</span>
          </header>
          <DisasmView call={engine.call} scope="fixture" path={`/fixtures/${file.name}`} className="min-h-0 flex-1" initialTab={tab} initialGoto={query.get('goto') ?? undefined} />
        </div>
      </TooltipProvider>
    </QueryClientProvider>
  </StrictMode>,
)
