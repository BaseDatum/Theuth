// Guest shim for the 3D model views (design 251 §7): they load model files through owner RPC, which a guest never
// has. The shared view shows where the model is instead.

import { Box } from 'lucide-react'

export function Model3DView(_props: unknown) {
  return (
    <div className="my-2 flex items-center gap-2 rounded-xl border border-border-subtle bg-layer-1 px-4 py-3 text-sm text-fg-secondary">
      <Box className="size-4 shrink-0" aria-hidden />
      3D model · open in theuth to view
    </div>
  )
}

export const Scene3DView = Model3DView
export default Model3DView
