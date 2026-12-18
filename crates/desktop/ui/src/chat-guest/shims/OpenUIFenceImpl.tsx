// Guest shim for `components/chat/surface/OpenUIFenceImpl.tsx` (design 251 §7): the same inline OpenUI renderer
// without `Open as app` (publish_app is owner RPC). Queries, mutations and `@ToAssistant` stay inert, as in the
// owner's static fence; `@OpenUrl` follows the guest link rules.

import '@openuidev/react-ui/layered/styles/index.css'
import { check, library } from '@theuth/apps'
import { AppRenderer, type AppRendererProps } from '@theuth/apps/renderer'
import { useMemo } from 'react'
import type { CustomRendererProps } from 'streamdown'
import { copyToClipboard } from '@/components/apps/openui-actions'
import { OpenUITheme } from '@/components/apps/openui-theme'
import { RenderBoundary } from '@/components/apps/RenderBoundary'
import { useDark } from '@/components/apps/theme'
import { FenceScope, useScopedDisclosure } from '@/components/chat/disclosure'
import { registerDiagramHosts } from '@/components/chat/surface/diagram-hosts'
import { FenceFallback } from '@/components/chat/surface/FenceContext'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { openUrlAction } from '@/lib/open-link'

const INERT = 'Actions run only in the owner’s theuth'
const staticProvider: AppRendererProps['provider'] = () => Promise.reject(new Error(INERT))

const onAction: NonNullable<AppRendererProps['onAction']> = (ev) => {
  if (ev.type === 'open_url') {
    if (!openUrlAction(ev.params.url)) toast.error('Only https links open from a shared chat')
  } else if (ev.type === 'CopyToClipboard') copyToClipboard(ev.params)
  else if (ev.type === 'continue_conversation') toast(INERT)
}

export function OpenUIFenceImpl(props: CustomRendererProps) {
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
  const dark = useDark()
  const [source, setSource] = useScopedDisclosure('source')
  const error = useMemo(
    () => (isIncomplete ? undefined : check(code, []).diagnostics.find((d) => d.code !== 'tool-unknown')?.message),
    [code, isIncomplete],
  )
  if (error !== undefined) return <FenceFallback error={error} source={code} title="App unavailable" />
  return (
    <div className="group relative my-4 text-sm" data-streamdown="openui">
      <div className="absolute top-0 right-0 z-10 flex gap-1 rounded-lg bg-background/80 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
        <Button variant="ghost" size="sm" onClick={() => setSource((s) => !s)}>
          {source ? 'Hide source' : 'Show source'}
        </Button>
      </div>
      <div className="[&_a]:underline">
        <OpenUITheme mode={dark ? 'dark' : 'light'}>
          <AppRenderer response={code} library={library} isStreaming={isIncomplete} generation={0} provider={staticProvider} paused={false} onAction={onAction} />
        </OpenUITheme>
      </div>
      {source && <pre className="mt-2 max-h-56 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap">{code}</pre>}
    </div>
  )
}
