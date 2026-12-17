// The Hex tab: the whole file as 16-byte rows, virtualised; only the 4 KiB chunks on screen are fetched
// (`hexdump` with `format: "rows"`, at most 64 KiB per call by contract).

import { useQueries } from '@tanstack/react-query'
import { useVirtualizer } from '@tanstack/react-virtual'
import { useEffect, useMemo, useRef } from 'react'
import { cn } from '@/lib/utils'
import type { BinaryClient, HexRow } from './api'
import { binaryKey, fetchHexChunk, HEX_CHUNK } from './hooks'

const ROW = 20
const PER_CHUNK = HEX_CHUNK / 16

export function HexPane({
  scope,
  client,
  focus,
  mark,
}: {
  scope: string
  client: BinaryClient
  /** File offset to scroll to. */
  focus: number | null
  /** File byte range `[start, end)` to tint (the selected instruction or string). */
  mark: [number, number] | null
}) {
  const box = useRef<HTMLDivElement>(null)
  const first = Math.floor((focus ?? 0) / HEX_CHUNK)
  const firstQ = useQueries({
    queries: [{ queryKey: [...binaryKey(scope, client.path, client.arch), 'hex', first], queryFn: () => fetchHexChunk(client, first), staleTime: Infinity, retry: false }],
  })[0]!
  const size = firstQ.data?.file_size ?? 0
  const count = Math.ceil(size / 16)
  const v = useVirtualizer({ count, getScrollElement: () => box.current, estimateSize: () => ROW, overscan: 24, initialRect: { width: 900, height: 600 } })
  const items = v.getVirtualItems()
  const lo = items.length ? Math.floor(items[0]!.index / PER_CHUNK) : first
  const hi = items.length ? Math.floor(items.at(-1)!.index / PER_CHUNK) : first
  const chunks = useMemo(() => Array.from({ length: hi - lo + 1 }, (_, i) => lo + i), [lo, hi])
  const qs = useQueries({
    queries: chunks.map((c) => ({
      queryKey: [...binaryKey(scope, client.path, client.arch), 'hex', c],
      queryFn: () => fetchHexChunk(client, c),
      staleTime: Infinity,
      retry: false,
      enabled: count > 0,
    })),
  })
  const rows = new Map<number, HexRow>()
  for (const q of [firstQ, ...qs]) for (const r of q.data?.rows ?? []) rows.set(Number(BigInt(r.offset)) / 16, r)
  useEffect(() => {
    if (focus !== null && count > 0) v.scrollToIndex(Math.floor(focus / 16), { align: 'center' })
  }, [v, focus, count])
  if (firstQ.error) return <p className="p-4 font-mono text-xs text-danger">{firstQ.error instanceof Error ? firstQ.error.message : String(firstQ.error)}</p>
  const width = Math.max(8, size.toString(16).length)
  return (
    <div ref={box} className="min-h-0 flex-1 overflow-auto font-mono text-xs leading-5" data-disasm-hex="">
      <div className="relative min-w-max" style={{ height: v.getTotalSize() }}>
        {items.map((it) => {
          const r = rows.get(it.index)
          const off = it.index * 16
          const cells = r ? r.hex.split(/\s+/).filter(Boolean) : []
          return (
            <div key={it.key} className="absolute left-0 flex h-5 w-full gap-4 px-3" style={{ top: it.start }} data-offset={off}>
              <span className="text-fg-tertiary tabular-nums">{off.toString(16).padStart(width, '0')}</span>
              <span className="flex gap-[0.6ch]">
                {r
                  ? cells.map((b, j) => {
                      const at = off + j
                      const lit = mark !== null && at >= mark[0] && at < mark[1]
                      return (
                        <span key={j} data-mark={lit || undefined} className={cn(j === 8 && 'ml-[0.6ch]', lit && 'rounded-sm bg-fg-accent/30 font-medium text-foreground', b === '00' && !lit && 'text-fg-tertiary')}>
                          {b}
                        </span>
                      )
                    })
                  : <span className="text-fg-tertiary">{'·· '.repeat(16)}</span>}
              </span>
              <span className="whitespace-pre text-fg-secondary">{r ? r.ascii : ''}</span>
              {r?.addr && <span className="text-fg-tertiary">{r.addr}</span>}
            </div>
          )
        })}
      </div>
    </div>
  )
}
