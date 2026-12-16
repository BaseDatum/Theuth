// `/agent-graph`: the Inbox's agent graph alone in its own window (opened from the graph's "Open in new window").
// While this window is open the Inbox hides its graph; closing the window brings it back (`./popout`).
import { useCallback, useEffect, useMemo, useState } from 'react'
import { lane1Count, type SubtreeFilter } from '@/components/attention/model'
import { useAttention } from '@/components/hud/queries'
import { openPopout } from '@/lib/popout'
import { useGraphWindowMark } from './popout'
import { GraphRegion } from './Region'

export default function GraphWindow() {
  useGraphWindowMark()
  useEffect(() => {
    document.title = 'Agent graph'
  }, [])
  const items = useAttention().data
  const live = useMemo(() => {
    const now = Date.now()
    const active = (items ?? []).filter((i) => typeof i.expires_ms !== 'number' || i.expires_ms > now)
    return lane1Count(active)
  }, [items])
  // The window has no list to filter: the selection only scopes the graph's own highlight.
  const [subtree, setSubtree] = useState<string | null>(null)
  const onSubtree = useCallback((f: SubtreeFilter | null) => setSubtree(f?.session ?? null), [])
  const openSession = useCallback((session: string) => void openPopout({ kind: 'chat', session }), [])
  return (
    <div className="relative flex h-full min-h-0 flex-col overflow-hidden">
      <GraphRegion items={items} live={live} highlight={subtree} focus={null} subtree={subtree} onSubtree={onSubtree} onOpenSession={openSession} standalone />
    </div>
  )
}
