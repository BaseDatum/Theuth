import './lib/webcrypto-fallback'
import './openui-devtools-off'
/* OpenUI's typography (design 46): Inter with the full variable `wght` axis, bundled — no runtime font fetch; the
   app renderer is set in it through `font-variation-settings` (`components/apps/openui-theme.tsx`). */
import '@fontsource-variable/inter'
import '@/styles.css'
import { type ReactNode, StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { isGuest } from '@/link/guest'
import { notify } from '@/lib/notify'
import { installIosZoomGuard } from '@/lib/ios-zoom-guard'
import { installMacStrayKeyGuard } from '@/lib/mac-stray-key-text'
import { initHardwareKeyboard } from '@/lib/mobile'
import { container, isDesktop, isIos, markContainer, openSystemStrict } from '@/lib/platform'
import { connection, isOverlay, isTauri } from '@/lib/tauri'
import { initAnimations } from '@/lib/animations'
import { initLiquidGlass } from '@/lib/liquid-glass'
import { initTheme } from '@/lib/theme'
import { installTrace } from '@/lib/trace'
import { trackViewport } from '@/lib/viewport'

initTheme()
installTrace()
initAnimations()
initLiquidGlass()
trackViewport()
markContainer()
initHardwareKeyboard()
installMacStrayKeyGuard()
installIosZoomGuard()
// The webview has no popup handler, so `window.open` (Streamdown's link-safety modal, etc.) is a silent no-op; hand it to the system browser.
// Not a clicked link: the last-resort opener for code that calls `window.open` itself, so it stays system-only (`openLink` is for clicks).
if (container() !== 'web') {
  window.open = (url) => {
    if (url) openSystemStrict(String(url)).catch((err: unknown) => notify.error(String(err)))
    return null
  }
}

const root = document.getElementById('root')
if (!root) throw new Error('#root missing')

const mount = (element: ReactNode) => {
  delete document.documentElement.dataset.popoutBoot
  createRoot(root).render(<StrictMode>{element}</StrictMode>)
}

const handleBootError = (err: unknown) => {
  const boot = root.querySelector('.popout-boot')
  if (!boot || !document.documentElement.dataset.popoutBoot) {
    console.error('Failed to load application', err)
    return
  }
  const subject = document.documentElement.dataset.popoutSubject || 'window'
  boot.classList.add('popout-boot-failed')
  const titleEl = document.getElementById('popout-boot-title')
  if (titleEl) titleEl.textContent = `Could not open ${subject}`
  const detailEl = boot.querySelector('.popout-boot-step-detail')
  if (detailEl) detailEl.textContent = err instanceof Error ? err.message : String(err)
  const actionsEl = boot.querySelector('.popout-boot-actions')
  if (actionsEl) {
    const btn = document.createElement('button')
    btn.type = 'button'
    btn.className = 'popout-boot-btn'
    btn.textContent = 'Retry'
    btn.addEventListener('click', () => location.reload())
    actionsEl.replaceChildren(btn)
  }
}

// 59 §8.2: the relay serves this bundle at `/d` too; a share link boots the guest container instead of the app.
if (isGuest()) {
  void import('@/components/share/GuestApp').then(({ GuestApp }) => mount(<GuestApp />), handleBootError)
} else {
  // Overlap Tauri's `connection` IPC with loading/evaluating the App bundle on desktop and iOS.
  const initialConnection =
    isTauri() && !isOverlay() && (isDesktop() || isIos()) ? connection() : undefined
  // Prevent unhandled-rejection noise if the App import itself fails before consuming the promise.
  void initialConnection?.catch(() => undefined)
  void import('@/App').then(({ App }) => mount(<App initialConnection={initialConnection} />), handleBootError)
}
