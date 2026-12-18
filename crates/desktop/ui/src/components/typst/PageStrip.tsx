// Design 250 §7: the page thumbnails beside the preview (and under present mode, lane 4): the current page ringed, a
// click scrolls the preview to that page.
import type { Page } from '@/lib/typst-types'
import { cn } from '@/lib/utils'
import { TypstPage } from './TypstPage'

type Props = {
  pages: readonly Page[]
  current: number
  onSelect: (index: number) => void
  orientation?: 'vertical' | 'horizontal'
  className?: string
}

export function PageStrip({ pages, current, onSelect, orientation = 'vertical', className }: Props) {
  return (
    <nav
      aria-label="Pages"
      className={cn(
        'flex shrink-0 gap-3 overflow-auto p-3',
        orientation === 'vertical' ? 'w-[104px] flex-col' : 'h-[112px] flex-row items-start',
        className,
      )}
    >
      {pages.map((p) => (
        <button
          key={p.index}
          type="button"
          aria-label={`Page ${p.index + 1}`}
          aria-current={p.index === current ? 'page' : undefined}
          onClick={() => onSelect(p.index)}
          className={cn(
            'flex shrink-0 flex-col items-center gap-1 rounded-md p-1 text-[11px] text-fg-tertiary outline-none',
            'hover:bg-layer-2 focus-visible:ring-2 focus-visible:ring-fg-accent',
            orientation === 'horizontal' && 'w-[72px]',
            p.index === current && 'text-fg-primary',
          )}
        >
          <TypstPage page={p} maxWidth={72} className={cn(p.index === current && 'ring-2 ring-fg-accent')} />
          <span className="tabular-nums">{p.index + 1}</span>
        </button>
      ))}
    </nav>
  )
}
