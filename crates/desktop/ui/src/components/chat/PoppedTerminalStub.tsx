import { Button } from '@/components/ui/button'
import { openPopout } from '@/lib/popout'
import { cn } from '@/lib/utils'

const BG = '#12100e'
const FG = '#e8dcc8'

/** Stub shown in place of `<Terminal>` while a node/owner terminal is open in its own popout window. */
export function NodeTerminalPoppedStub({
  label,
  engine,
  shell,
  className,
}: {
  label: string
  engine: string
  shell: string
  className?: string
}) {
  return (
    <div
      className={cn('flex min-h-0 flex-1 flex-col items-center justify-center gap-3 rounded-md p-4 text-sm', className)}
      style={{ backgroundColor: BG, color: FG }}
    >
      <p>{label} · opened in its own window</p>
      <Button
        variant="secondary"
        size="sm"
        onClick={() => void openPopout({ kind: 'node-terminal', engine, shell, name: label })}
      >
        Focus window
      </Button>
    </div>
  )
}
