import { getCurrentWindow } from '@tauri-apps/api/window'
import { isPermissionGranted, requestPermission, sendNotification } from '@tauri-apps/plugin-notification'
import { container } from '@/lib/platform'
import { isTauri } from '@/lib/tauri'

function isDesktopContainer(): boolean {
  const c = container()
  return c === 'macos' || c === 'linux' || c === 'windows'
}

/**
 * Desktop-only local fallback notification: raises a system notification when the window is not focused/visible.
 * Mobile (`ios` | `android`) never raises local notifications — notifications come only from engines via push.
 */
export async function notifyIfHidden(title: string, body: string): Promise<void> {
  if (!isTauri() || !isDesktopContainer()) return
  if (document.hasFocus() && (await getCurrentWindow().isVisible())) return
  const granted = (await isPermissionGranted()) || (await requestPermission()) === 'granted'
  if (granted) sendNotification({ title, body })
}

/**
 * Prime desktop notification permission. Mobile never uses `@tauri-apps/plugin-notification`
 * (`tauri-plugin-push` requests OS permission and creates Android channels natively).
 */
export async function primeNotifications(): Promise<void> {
  if (!isTauri() || !isDesktopContainer()) return
  if (!(await isPermissionGranted())) {
    await requestPermission()
  }
}
