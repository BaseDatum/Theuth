import { createFileRoute } from '@tanstack/react-router'
import { nodeTerminalRequirements } from '@/components/cloud/requirements'
import { TerminalsList } from '@/components/cloud/TerminalsList'
import { withCapability } from '@/rpc/capabilities'

/** `/terminals`: Library tab listing nodes to launch a shell on and active session terminals. */
export const Route = createFileRoute('/terminals')({
  component: withCapability(TerminalsList, nodeTerminalRequirements),
})
