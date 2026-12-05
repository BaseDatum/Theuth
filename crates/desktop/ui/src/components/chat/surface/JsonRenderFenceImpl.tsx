import { JSONUIProvider, Renderer, type Spec } from '@json-render/react'
import { Component, type ReactNode, useContext, useMemo, useRef, useState } from 'react'
import { cn } from '@/lib/utils'
import { motionAllowed } from '@/lib/animations'
import { claimSurfaceEntrance } from '../entrance'
import { useSnapshot } from '@/lib/snapshot-mode'
import { DisclosureScope, FenceScope } from '../disclosure'
import { FenceContext, FenceFallback, type JsonRenderFenceProps } from './FenceContext'
import { type ParseResult, parseSpec } from './parse'
import { openSpec } from './streaming'
import { getRegistry } from './registry'
import { unwrapRoot, useBare } from './bare'

/**
 * Catches a throw inside a catalog component. Closed fence: `fallback(message)` replaces the surface. Open fence
 * (fence-skel D4): the children that last rendered stay up, and the next delta (a new `retry`) tries the live ones again.
 */
class Boundary extends Component<
  { open: boolean; retry: unknown; fallback: (message: string) => ReactNode; children: ReactNode },
  { error: string | null; retry: unknown }
> {
  state = { error: null as string | null, retry: this.props.retry }
  /** The children of the last commit without an error. */
  good: ReactNode = null
  static getDerivedStateFromError(e: unknown) {
    return { error: e instanceof Error ? e.message : String(e) }
  }
  static getDerivedStateFromProps(props: { retry: unknown }, state: { retry: unknown }) {
    return Object.is(props.retry, state.retry) ? null : { error: null, retry: props.retry }
  }
  componentDidMount() {
    this.componentDidUpdate()
  }
  componentDidUpdate() {
    if (this.state.error === null) this.good = this.props.children
  }
  render() {
    if (this.state.error === null) return this.props.children
    return this.props.open ? this.good : this.props.fallback(this.state.error)
  }
}

function Surface({ spec, loading, title }: { spec: Spec; loading: boolean; title?: string }) {
  const bare = useBare()
  const ctx = useContext(FenceContext)
  const snap = useSnapshot()
  const enterRef = useRef<boolean | null>(null)
  if (enterRef.current === null) {
    enterRef.current =
      motionAllowed() && !bare && !snap && !ctx.readOnly && ctx.running
        ? claimSurfaceEntrance(`jr:${ctx.session ?? ''}:${ctx.entry ?? ''}:${spec.root}`)
        : false
  }
  const registry = getRegistry()
  const shown = useMemo(() => (bare ? unwrapRoot(spec) : spec), [bare, spec])
  return (
    <div className={cn(bare ? 'flex h-full min-h-0 flex-col overflow-auto text-sm' : 'my-4 text-sm', enterRef.current && 'paper-surface-enter')} data-streamdown="json-render" data-bare={bare || undefined} title={title}>
      <JSONUIProvider registry={registry}>
        <Renderer spec={shown} registry={registry} loading={loading} />
      </JSONUIProvider>
    </div>
  )
}

export function JsonRenderFenceImpl({ code, isIncomplete, disclosureScope }: JsonRenderFenceProps) {
  const [kept, setKept] = useState<Spec | null>(null)
  // `kept` is read, not a dependency: a newly kept spec must not re-parse the same prefix.
  const parsed = useMemo<ParseResult | { spec: Spec | null }>(
    () => (isIncomplete ? { spec: openSpec(code, kept) } : parseSpec(code)),
    [code, isIncomplete],
  )
  if (isIncomplete && 'spec' in parsed && parsed.spec !== kept) setKept(parsed.spec)
  const wrapScope = (children: ReactNode) =>
    disclosureScope ? <DisclosureScope value={disclosureScope}>{children}</DisclosureScope> : <FenceScope code={code}>{children}</FenceScope>
  if ('error' in parsed)
    return wrapScope(<FenceFallback error={parsed.error} source={code} title="Interactive view unavailable" />)
  if (!parsed.spec) return null
  return wrapScope(
    // Mid-stream a component throw keeps the last surface that rendered and retries on the next spec; the boundary
    // remounts once, when the fence closes. Not keyed by `code`: a new key per delta would remount the surface (and
    // whatever the reader opened in it) each time.
    <Boundary key={isIncomplete ? 'open' : 'closed'} open={isIncomplete} retry={parsed.spec} fallback={(m) => <FenceFallback error={m} source={code} title="Interactive view unavailable" />}>
      <Surface spec={parsed.spec} loading={isIncomplete} title={'repaired' in parsed && parsed.repaired ? 'JSON repaired' : undefined} />
    </Boundary>,
  )
}

export default JsonRenderFenceImpl
