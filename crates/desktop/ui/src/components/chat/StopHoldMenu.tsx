// The second way to stop (design 50 §6.3 stays the default: a Stop lets the queue drain): a chevron beside the Stop
// button, shown while steers are queued, whose one item stops the turn and keeps the queue out of that drain.

import { ChevronDown } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'

export function StopHoldMenu({ onHold }: { onHold: () => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-xs" className="shrink-0 rounded-full text-fg-secondary" aria-label="More stop options">
          <ChevronDown />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="end">
        <DropdownMenuItem onSelect={onHold}>Stop and hold queue</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
