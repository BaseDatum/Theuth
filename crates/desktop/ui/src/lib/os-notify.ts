import { getCurrentWindow } from '@tauri-apps/api/window'
import { Importance, createChannel, isPermissionGranted, requestPermission, sendNotification } from '@tauri-apps/plugin-notification'
import { isAndroid, isMobile } from '@/lib/platform'
import { usePush } from '@/lib/push'
import { isTauri } from '@/lib/tauri'
import { LOCAL, useEngines } from '@/link/engines'

/** 25 §4.5, 42 §8.2: a system notification only when the user is not looking at the window, retiring per active push-enabled remote engine on mobile. */
export async function notifyIfHidden(title: string, body: string): Promise<void> {
  if (!isTauri()) return
  const active = useEngines.getState().active
  const push = usePush.getState()
  const engineState = push.states[active]
  if (
    isMobile() &&
    active !== LOCAL &&
    !push.off &&
    push.reg &&
    engineState &&
    engineState !== 'unsupported' &&
    engineState.enabled &&
    engineState.relay_push
  ) {
    return
  }
  if (document.hasFocus() && (await getCurrentWindow().isVisible())) return
  const granted = (await isPermissionGranted()) || (await requestPermission()) === 'granted'
  if (granted) sendNotification({ title, body })
}

/**
 * Mobile shows the permission prompt only while the app is on screen, and the first
 * `notifyIfHidden` runs precisely when it is not (31 §8, 42 §8.2): ask once when paired
 * or opted in, and create Android notification channels (`needs_you`, `turns`).
 */
export async function primeNotifications(): Promise<void> {
  if (!isMobile()) return
  if (!(await isPermissionGranted())) {
    await requestPermission()
  }
  if (isAndroid()) {
    try {
      await createChannel({ id: 'needs_you', name: 'Needs you', importance: Importance.High })
      await createChannel({ id: 'turns', name: 'Finished', importance: Importance.Default })
    } catch {
      // Safe fallback in browser/test environments or unsupported OS versions.
    }
  }
}
