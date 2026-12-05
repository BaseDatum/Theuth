import '@openuidev/react-ui/layered/styles/index.css'
import { check, library } from '@theuth/apps'
import { AppRenderer, type AppRendererProps } from '@theuth/apps/renderer'
import { useContext, useMemo, useRef, useState } from 'react'
import { cn } from '@/lib/utils'
import { motionAllowed } from '@/lib/animations'
import { claimSurfaceEntrance } from '../entrance'
import { notify as toast } from '@/lib/notify'
import type { CustomRendererProps } from 'streamdown'
import { copyToClipboard } from '@/components/apps/openui-actions'
import { OpenUITheme } from '@/components/apps/openui-theme'
import { useDark } from '@/components/apps/theme'
import { RenderBoundary } from '@/components/apps/RenderBoundary'
import { Button } from '@/components/ui/button'
import { useApi } from '@/lib/rpc'
import { useSnapshot } from '@/lib/snapshot-mode'
import { FenceScope, useScopedDisclosure } from '../disclosure'
import { FenceContext, FenceFallback } from './FenceContext'
import { registerDiagramHosts } from './diagram-hosts'
import { useBare } from './bare'
import { INERT, openAsApp, staticProvider } from './OpenUIFenceShared'

const onAction: NonNullable<AppRendererProps['onAction']> = (ev) => {
  if (ev.type === 'open_url') {
    const url = ev.params.url
    if (typeof url === 'string' && /^https?:\/\//i.test(url)) window.open(url, '_blank', 'noopener')
    else toast.error('Only http(s) links open from an app')
  } else if (ev.type === 'CopyToClipboard') copyToClipboard(ev.params)
  else if (ev.type === 'continue_conversation') toast(INERT)
}

/**
 * The fence's disclosures (`Show source`) are scoped by the fence (`FenceScope`, 171F B13). A render failure stays
 * inside the block (`RenderBoundary`); the next source delta retries it.
 */
export function OpenUIFenceImpl(props: CustomRendererProps) {
  // 123 §6: a static openui fence draws its diagrams with the chat's renderers, as `AppHost` does (idempotent; on render, not at module init).
  registerDiagramHosts()
  return (
    <FenceScope code={props.code}>
      <RenderBoundary resetKey={props.code}>
        <OpenUI {...props} />
      </RenderBoundary>
    </FenceScope>
  )
}

export default OpenUIFenceImpl

function OpenUI({ code, isIncomplete }: CustomRendererProps) {
  const ctx = useContext(FenceContext)
  const { session } = ctx
  const api = useApi()
  const dark = useDark()
  // 164 D3: a channel picture: no toolbar, the requested palette.
  const snap = useSnapshot()
  const bare = useBare()
  const [busy, setBusy] = useState(false)
  const [source, setSource] = useScopedDisclosure('source')
  // The closed program's first failure; tool availability is the engine's business (the transcript has no snapshot).
  const error = useMemo(
    () => (isIncomplete ? undefined : check(code, []).diagnostics.find((d) => d.code !== 'tool-unknown')?.message),
    [code, isIncomplete],
  )
  // Every hook runs before the fallback return: a fence that streamed (no check) and then closed on a program that
  // fails the check must render the same hooks, or React throws #300 ("Rendered fewer hooks than expected").
  const enterRef = useRef<boolean | null>(null)
  if (error !== undefined) return <FenceFallback error={error} source={code} title="App unavailable" />
  if (enterRef.current === null) {
    enterRef.current =
      motionAllowed() && !bare && !snap && !ctx.readOnly && ctx.running
        ? claimSurfaceEntrance(`ou:${ctx.session ?? ''}:${ctx.entry ?? ''}:${code.slice(0, 64)}`)
        : false
  }
  const publish = async () => {
    setBusy(true)
    try {
      await openAsApp(api, session ?? '', code)
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className={cn(bare ? 'group relative h-full overflow-auto text-sm' : 'group relative my-4 text-sm', enterRef.current && 'paper-surface-enter')} data-streamdown="openui" data-bare={bare || undefined}>
      {!snap && (
        <div className="absolute top-0 right-0 z-10 flex gap-1 rounded-lg bg-background/80 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
          {session !== undefined && (
            <Button variant="ghost" size="sm" disabled={isIncomplete || busy} onClick={() => void publish()}>
              Open as app
            </Button>
          )}
          <Button variant="ghost" size="sm" onClick={() => setSource((s) => !s)}>
            {source ? 'Hide source' : 'Show source'}
          </Button>
        </div>
      )}
      <div className="[&_a]:underline">
        <OpenUITheme mode={snap ? snap.appearance : dark ? 'dark' : 'light'}>
          <AppRenderer response={code} library={library} isStreaming={isIncomplete} generation={0} provider={staticProvider} paused={false} onAction={onAction} />
        </OpenUITheme>
      </div>
      {source && <pre className="mt-2 max-h-56 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap">{code}</pre>}
    </div>
  )
}
