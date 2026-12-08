import { create } from 'zustand'
import type { RelaunchHow } from '@/components/launch/StartupScreen'

/**
 * How the app relaunches or re-joins its own engine (`Main`'s `onRelaunch`, what the startup screen's buttons call),
 * for the status line's Relaunch once the local daemon has been down a while (217). Set by `Main` while it is mounted;
 * `null` before and in windows that have no local engine to restart.
 */
export const useRelaunch = create<{ run: ((how: RelaunchHow) => void) | null }>()(() => ({ run: null }))
