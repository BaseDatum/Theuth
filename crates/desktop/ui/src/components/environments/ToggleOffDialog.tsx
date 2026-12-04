import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import type { ToggleOffWhen } from './types'

export interface ToggleOffPrompt {
  name: string
  title: string
  runningJobs: number
}

/**
 * 232 §17.4 L5 & §23.2: Confirmation dialog when turning off an environment that has running jobs/terminals.
 * Offers "Turn off now (stops N)" (`when: "now"`) or "After current job" (`when: "after_jobs"`).
 */
export function ToggleOffDialog({
  prompt,
  busy,
  onOpenChange,
  onConfirm,
}: {
  prompt: ToggleOffPrompt | null
  busy: boolean
  onOpenChange: (open: boolean) => void
  onConfirm: (when: ToggleOffWhen) => void
}) {
  const n = prompt?.runningJobs ?? 0
  return (
    <AlertDialog open={prompt !== null} onOpenChange={(open) => !open && onOpenChange(false)}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Turn off “{prompt?.title || prompt?.name}”?</AlertDialogTitle>
          <AlertDialogDescription>
            {n} running job{n === 1 ? '' : 's'} or terminal{n === 1 ? '' : 's'} currently use this environment. You can stop them immediately or wait until the current job finishes.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter className="flex-wrap gap-2">
          <AlertDialogCancel disabled={busy}>Cancel</AlertDialogCancel>
          <Button
            variant="outline"
            disabled={busy}
            onClick={() => onConfirm('after_jobs')}
          >
            After current job
          </Button>
          <Button
            disabled={busy}
            onClick={() => onConfirm('now')}
            className="bg-danger text-white hover:bg-danger/90"
          >
            Turn off now (stops {n})
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
