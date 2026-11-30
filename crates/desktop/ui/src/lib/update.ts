// 39 §4.2: the pending app update. Rust emits `update-ready { version }` once the bundle is
// verified and `update-check-state` while a check is in flight; the sidebar dot and
// Settings › General › App read it. Nothing here pops anything.

import { create } from 'zustand'
import { type UpdateCheckState, onUpdateCheckState, onUpdateReady } from '@/lib/tauri'

export type { UpdateCheckState }

type UpdateStore = {
  /** Version that installs at quit; `null` until `update-ready` fires. */
  pending: string | null
  /** Live phase of an in-flight desktop update check (manual or background). */
  checkState: UpdateCheckState
}

export const useUpdate = create<UpdateStore>()(() => ({
  pending: null,
  checkState: { phase: 'idle' },
}))

let started = false

/** Subscribe to `update-ready` and `update-check-state` once for the app's lifetime (39 §4.2). */
export function startUpdateListener(): void {
  if (started) return
  started = true
  void onUpdateReady((p) => useUpdate.setState({ pending: p.version }))
  void onUpdateCheckState((checkState) => useUpdate.setState({ checkState }))
}
