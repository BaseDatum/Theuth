import { useMutation, useQueryClient } from '@tanstack/react-query'
import { ShieldCheck } from 'lucide-react'
import { approvedByLabel } from '@/components/knowledge/status'
import { StatusBadge } from '@/components/knowledge/Tree'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Meta } from '@/rpc/bindings/method.knowledge.output'

/**
 * The owner's one press on a team-shared `procedure` or `warning` the engine landed as `proposed`: the badge, an
 * Approve button (`knowledge_approve`), and, for any concept somebody approved, who. Nothing for an ordinary concept.
 */
export function Approval({ meta }: { meta: Meta }) {
  const api = useApi()
  const qc = useQueryClient()
  const id = meta.id
  const proposed = meta.status === 'proposed'
  const by = approvedByLabel(meta.approved_by)
  const approve = useMutation({
    mutationFn: () => api.knowledge_approve(id),
    // Returned, so the button stays disabled until the refetched list and concept have replaced the proposed one.
    onSuccess: () =>
      Promise.all([
        qc.invalidateQueries({ queryKey: queryKeys.knowledgeList }),
        qc.invalidateQueries({ queryKey: queryKeys.knowledgeDoc(id) }),
      ]),
    onError: (e) => toast.error(e.message),
  })
  if (!proposed && by === null) return null
  return (
    <div className="mx-auto flex w-full max-w-[768px] flex-wrap items-center gap-x-3 gap-y-1 px-4 pt-2 text-sm">
      {proposed && (
        <>
          <StatusBadge meta={meta} />
          <span className="text-fg-secondary">Awaiting approval</span>
          <Button size="sm" className="pointer-coarse:min-h-11" disabled={approve.isPending} onClick={() => approve.mutate()}>
            <ShieldCheck />
            Approve
          </Button>
        </>
      )}
      {by !== null && <span className="text-fg-tertiary">Approved by {by}</span>}
    </div>
  )
}
